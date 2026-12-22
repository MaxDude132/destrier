//! The variants of enums that a program never makes.
//!
//! A library's enum has a variant for everything it can do (`ui`'s `Ui` has
//! drawings, videos, menus), and what handles it has an arm for each. In a
//! program that never makes a drawing, that arm never runs, so it need not
//! be compiled, nor the functions only it calls: a page of text and buttons
//! leaves the drawing engine out.
//!
//! This pass finds them by following the calls from the script: it reads the
//! arm of a variant only once something it has reached makes that variant. It
//! goes by names and is a guess (a method called through an operator could
//! escape it); the code generator checks it, as every object is made in one
//! place (`build_object`): when a variant thought unmade is made after all,
//! the program is generated again with its arms.

use super::lower::is_desktop_test;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;

/// Methods called without being named: by operators, strings, `with` and
/// conversions.
const UNNAMED_METHODS: [&str; 6] = ["to_string", "equals", "compare", "close", "from", "call"];

struct Finder<'p> {
    functions: HashMap<&'p str, &'p Function>,
    /// Methods, and functions of enums (`Shape.area`), by their own name.
    methods: HashMap<&'p str, Vec<&'p Function>>,
    classes: HashMap<&'p str, &'p Class>,
    /// The variants not reached yet, each with the arms that wait for it.
    unmade: HashMap<&'p str, Vec<&'p MatchArm>>,
    seen: HashSet<&'p str>,
    called: HashSet<&'p str>,
    /// Functions reached whose bodies are still to read.
    waiting: Vec<&'p Function>,
    arms: Vec<&'p MatchArm>,
    windowless: bool,
}

/// The names of the variants (`Shape.Circle`) that `program` never makes.
/// With `windowless`, the desktop part of `ui` is left out, as it is when
/// generating (`lower_if`).
pub fn unmade_variants(program: &Program, windowless: bool) -> HashSet<String> {
    let mut finder = Finder {
        functions: HashMap::default(),
        methods: HashMap::default(),
        classes: HashMap::default(),
        unmade: HashMap::default(),
        seen: HashSet::default(),
        called: HashSet::default(),
        waiting: Vec::new(),
        arms: Vec::new(),
        windowless,
    };
    let mut variants: HashSet<String> = HashSet::default();
    for item in &program.items {
        match item {
            Item::Function(function) => {
                let name = function.name.name.as_str();
                finder.functions.insert(name, function);
                if let Some((_, own)) = name.rsplit_once('.') {
                    finder.methods.entry(own).or_default().push(function);
                }
            }
            Item::Class(class) => {
                finder.classes.insert(&class.name.name, class);
                for method in &class.methods {
                    let name = method.name.name.as_str();
                    finder.methods.entry(name).or_default().push(method);
                }
            }
            Item::Enum(enumeration) => {
                for variant in &enumeration.variants {
                    variants.insert(format!("{}.{}", enumeration.name.name, variant.name));
                }
            }
            _ => {}
        }
    }
    for name in finder.classes.keys() {
        if variants.contains(*name) {
            finder.unmade.insert(name, Vec::new());
        }
    }
    for name in UNNAMED_METHODS {
        finder.call(name);
    }
    for item in &program.items {
        if let Item::Statement(statement) = item {
            finder.statement(statement);
        }
    }
    loop {
        if let Some(function) = finder.waiting.pop() {
            finder.function(function);
        } else if let Some(arm) = finder.arms.pop() {
            finder.arm(arm);
        } else {
            break;
        }
    }
    finder.unmade.keys().map(|name| name.to_string()).collect()
}

/// The variant an arm is for, when it is for one.
pub(super) fn variant_of(pattern: &Pattern) -> Option<&str> {
    match &pattern.kind {
        PatternKind::Destructure { class, .. } => Some(&class.name),
        _ => None,
    }
}

impl<'p> Finder<'p> {
    /// A name read or called: a function, or a class made.
    fn name(&mut self, name: &'p str) {
        if !self.seen.insert(name) {
            return;
        }
        if let Some(function) = self.functions.get(name) {
            self.waiting.push(function);
        }
        if let Some(class) = self.classes.get(name).copied() {
            if let Some(arms) = self.unmade.remove(name) {
                self.arms.extend(arms);
            }
            for field in &class.fields {
                if let Some(default) = &field.default {
                    self.expression(default);
                }
            }
        }
    }

    /// A method called, on a value of any class.
    fn call(&mut self, name: &'p str) {
        if self.called.insert(name)
            && let Some(methods) = self.methods.get(name)
        {
            self.waiting.extend(methods);
        }
    }

    fn function(&mut self, function: &'p Function) {
        for parameter in &function.parameters {
            if let Parameter::Named {
                default: Some(default),
                ..
            } = parameter
            {
                self.expression(default);
            }
        }
        self.block(&function.body);
    }

    fn arm(&mut self, arm: &'p MatchArm) {
        if let Some(guard) = &arm.guard {
            self.expression(guard);
        }
        self.expression(&arm.body);
    }

    fn block(&mut self, block: &'p Block) {
        for statement in &block.statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &'p Statement) {
        match statement {
            Statement::Binding { value, .. } => self.expression(value),
            Statement::Expression(expression) => self.expression(expression),
            Statement::Function(function) => self.function(function),
        }
    }

    fn expression(&mut self, expression: &'p Expression) {
        match &expression.kind {
            ExpressionKind::Name(name) => self.name(name),
            ExpressionKind::TypeApplied { name, .. } => self.name(&name.name),
            ExpressionKind::Partial { function, captured } => {
                self.name(function);
                captured.iter().for_each(|item| self.expression(item));
            }
            ExpressionKind::Field { object, field } => {
                self.expression(object);
                self.call(&field.name);
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject);
                for arm in arms {
                    match variant_of(&arm.pattern).and_then(|name| self.unmade.get_mut(name)) {
                        Some(waiting) => waiting.push(arm),
                        None => self.arm(arm),
                    }
                }
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                let desktop = self.windowless && is_desktop_test(condition);
                if !desktop || else_branch.is_none() {
                    self.expression(condition);
                    self.block(then_block);
                }
                if let Some(branch) = else_branch {
                    self.expression(branch);
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner);
                    }
                }
            }
            ExpressionKind::List(items) => items.iter().for_each(|item| self.expression(item)),
            ExpressionKind::Foreign(call) => {
                call.arguments.iter().for_each(|item| self.expression(item));
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Call { callee, arguments } => {
                self.expression(callee);
                for argument in arguments {
                    self.expression(&argument.value);
                }
            }
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner)
            | ExpressionKind::Is { value: inner, .. } => self.expression(inner),
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value);
                }
            }
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.expression(subject);
                self.block(then_block);
                if let Some(block) = else_block {
                    self.block(block);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                self.expression(subject);
                self.expression(when_present);
                self.expression(when_absent);
            }
            ExpressionKind::For { iterable, body, .. } => {
                self.expression(iterable);
                self.block(body);
            }
            ExpressionKind::Block(inner) | ExpressionKind::Atomic(inner) => self.block(inner),
            ExpressionKind::With { bindings, body } => {
                for binding in bindings {
                    self.expression(&binding.value);
                }
                self.block(body);
            }
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::SelfValue => {}
        }
    }
}
