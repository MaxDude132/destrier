//! Reusing a list in place when nothing else holds it (the spec's Memory
//! section: "in-place reuse when unique").
//!
//! `items.append(item)` makes a new list. When `items` is a binding the
//! function owns and this is the last time anything reads it, on every path,
//! the binding's reference can be handed to the runtime instead of being
//! released afterwards. The runtime then checks the reference count: when it
//! is 1, no other value can see the list, and the item is added in place, so
//! that building a list one item at a time takes linear time, not quadratic.
//! Otherwise it copies as before. Nothing a program can observe changes.
//!
//! This file finds those last uses, by syntax: a name is read for the last
//! time when no later statement of any enclosing block reads it, no other
//! part of the enclosing expressions does either (they may still hold it
//! borrowed), and the code around it is only blocks, calls, operators,
//! `if`, `match` and `return`. Inside loops, lazy `for`, `??`, `&&`, `||`,
//! presence checks and closures nothing counts, which keeps the analysis
//! simple and safe.
//!
//! A field of a binding counts too: in `Made(items = made.items.append(item),
//! count = made.count + 1)`, `made.items` is read for the last time, though
//! `made` is not. When nothing else holds the object `made` either, its
//! field is emptied just before the append (`destrier_give_up_field`), and
//! the list has one holder again. Nothing reads the empty field: the object
//! is only dropped after that, or read for its other fields.
//!
//! Handing a value on counts as well: `add(state, item)` reading `state` for
//! the last time gives the callee the caller's reference when the callee
//! owns that parameter (borrow.rs), instead of one more. The value then has
//! one holder in the callee too, however many functions it goes through. An
//! argument that is a field (`add(made.lines, item)`) is given up by its
//! object in the same way.

use crate::checker::Checked;
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::Type;

/// What code reads of a binding.
#[derive(Clone, PartialEq, Eq)]
enum Part {
    Whole,
    /// `made.items`
    Field(String),
    /// `made.with(items = ...)` copies the fields it is not given.
    AllBut(Vec<String>),
}

type Read = (String, Part);

/// What may be read after the code being looked at.
#[derive(Clone, Default)]
struct Live(Vec<Read>);

impl Live {
    fn with(&self, reads: &[Read]) -> Live {
        let mut all = self.0.clone();
        for read in reads {
            if !all.contains(read) {
                all.push(read.clone());
            }
        }
        Live(all)
    }

    /// Whether any part of the binding is read.
    fn reads(&self, name: &str) -> bool {
        self.0.iter().any(|(other, _)| other == name)
    }

    fn reads_field(&self, name: &str, field: &str) -> bool {
        self.0.iter().any(|(other, part)| {
            other == name
                && match part {
                    Part::Whole => true,
                    Part::Field(other) => other == field,
                    Part::AllBut(others) => !others.iter().any(|other| other == field),
                }
        })
    }
}

/// The names of every method: `made.items` reads all of `made` if `items` is
/// a method. A field with the name of some method is told from it by the
/// class of `made`.
pub struct Methods<'a> {
    names: HashSet<String>,
    checked: &'a Checked,
}

impl Methods<'_> {
    /// Whether `object.name` may be a method.
    fn may_be(&self, object: &Expression, name: &str) -> bool {
        self.names.contains(name)
            && !match self.checked.expression_types.get(&object.span) {
                Some(&Type::Class(class)) => self.checked.types.classes[class]
                    .fields
                    .iter()
                    .any(|(field, _)| field == name),
                _ => false,
            }
    }
}

pub fn methods<'a, 'f>(
    functions: impl Iterator<Item = &'f Function>,
    checked: &'a Checked,
) -> Methods<'a> {
    let names = functions
        .map(|function| {
            let name = function.name.name.as_str();
            name.rsplit_once('.').map_or(name, |(_, last)| last).into()
        })
        .collect();
    Methods { names, checked }
}

/// `made.items`: the binding and the field, when it is a field of a binding.
pub fn binding_field(expression: &Expression) -> Option<(&str, &str)> {
    let ExpressionKind::Field { object, field } = &expression.kind else {
        return None;
    };
    Some((binding(object)?, &field.name))
}

pub fn binding(expression: &Expression) -> Option<&str> {
    match &expression.kind {
        ExpressionKind::Name(name) => Some(name),
        ExpressionKind::SelfValue => Some("self"),
        _ => None,
    }
}

/// The names read for the last time, and the fields of a name, by their span
/// and what they read: a call that the compiler wrote may have the span of
/// its argument (`sql.encode_instant(noon)` has that of `noon`).
#[derive(Default)]
pub struct LastUses(HashSet<Place>);

/// Where an expression is, and what it reads.
type Place = (Span, String);

impl LastUses {
    /// Whether this expression, a binding or a field of one, reads it for
    /// the last time.
    pub fn contains(&self, expression: &Expression) -> bool {
        Self::key(expression).is_some_and(|key| self.0.contains(&key))
    }

    fn key(expression: &Expression) -> Option<Place> {
        let read = match binding(expression) {
            Some(name) => name.to_string(),
            None => {
                let (name, field) = binding_field(expression)?;
                format!("{name}.{field}")
            }
        };
        Some((expression.span, read))
    }
}

/// The `Name` expressions in a function body that read their binding for the
/// last time, and the `Field` expressions on a binding that read that field
/// for the last time.
///
/// A body may hold the same code twice, with the same spans: a block with its
/// calls apart, and as it was written (split.rs). `"{made.text()} {f(made)}"`
/// reads `made` last in `f(made)` as written, and in `made.text()` once
/// `f(made)` has a statement of its own before. What is found is known by its
/// span, so a read counts only when it is the last one in every copy.
pub fn last_uses(body: &Block, methods: &Methods, found: &mut LastUses) {
    // Under the debugger a value is never taken over: it shows them all.
    if crate::probes::mode() == Some(crate::probes::Mode::Debug) {
        return;
    }
    let mut finder = Finder {
        methods,
        found: HashMap::default(),
    };
    finder.block(body, &Live::default());
    let mut copies: HashMap<Place, usize> = HashMap::default();
    super::borrow::visit_block(body, &mut |expression| {
        if let Some(place) = LastUses::key(expression)
            && finder.found.contains_key(&place)
        {
            *copies.entry(place).or_default() += 1;
        }
    });
    found.0.extend(
        finder
            .found
            .into_iter()
            .filter(|(place, times)| copies.get(place).is_none_or(|copies| copies == times))
            .map(|(place, _)| place),
    );
}

struct Finder<'a> {
    methods: &'a Methods<'a>,
    /// The last uses, and in how many copies of the code each is one.
    found: HashMap<Place, usize>,
}

impl Finder<'_> {
    fn insert(&mut self, expression: &Expression) {
        if let Some(place) = LastUses::key(expression) {
            *self.found.entry(place).or_default() += 1;
        }
    }

    /// What evaluating an expression may read, now or later.
    fn reads_in(&self, expression: &Expression) -> Vec<Read> {
        let mut reads: Vec<Read> = Vec::new();
        // Parts of an expression already looked at: `visit` comes to the
        // whole before its parts.
        let mut seen: Vec<*const Expression> = Vec::new();
        super::parallel::visit(expression, &mut |expression| {
            let read = match &expression.kind {
                _ if seen.contains(&std::ptr::from_ref(expression)) => return,
                ExpressionKind::Call { callee, arguments } => {
                    let Some(read) = self.receiver_read(callee, arguments) else {
                        return;
                    };
                    seen.push(std::ptr::from_ref(&**callee));
                    if let ExpressionKind::Field { object, .. } = &callee.kind {
                        seen.push(std::ptr::from_ref(&**object));
                    }
                    read
                }
                ExpressionKind::Field { object, .. } => {
                    let Some((name, field)) = binding_field(expression) else {
                        return;
                    };
                    if self.methods.may_be(object, field) {
                        return;
                    }
                    seen.push(std::ptr::from_ref(&**object));
                    (name.to_string(), Part::Field(field.to_string()))
                }
                _ => match binding(expression) {
                    Some(name) => (name.to_string(), Part::Whole),
                    None => return,
                },
            };
            if !reads.contains(&read) {
                reads.push(read);
            }
        });
        reads
    }

    /// What `made.method(arguments)` reads of `made`, a binding.
    fn receiver_read(&self, callee: &Expression, arguments: &[Argument]) -> Option<Read> {
        let (name, method) = binding_field(callee)?;
        let given: Option<Vec<String>> = arguments
            .iter()
            .map(|argument| argument.name.as_ref().map(|name| name.name.clone()))
            .collect();
        let part = match given {
            Some(given) if method == "with" && !self.methods.names.contains(method) => {
                Part::AllBut(given)
            }
            _ => Part::Whole,
        };
        Some((name.to_string(), part))
    }

    fn reads_in_statement(&self, statement: &Statement) -> Vec<Read> {
        match statement {
            Statement::Binding { value, .. } | Statement::Expression(value) => self.reads_in(value),
            Statement::Function(_) => Vec::new(),
        }
    }

    fn block(&mut self, block: &Block, after: &Live) {
        let statements = &block.statements;
        for (index, statement) in statements.iter().enumerate() {
            let mut later = Vec::new();
            for next in &statements[index + 1..] {
                later.extend(self.reads_in_statement(next));
            }
            let live = after.with(&later);
            match statement {
                Statement::Binding { value, .. } => self.expression(value, &live),
                Statement::Expression(value) => self.expression(value, &live),
                Statement::Function(_) => {}
            }
        }
    }

    /// Children that are all evaluated, in some order: each may be the last use
    /// only if no other child reads the same name.
    fn together(&mut self, children: &[&Expression], after: &Live) {
        let names: Vec<Vec<Read>> = children.iter().map(|child| self.reads_in(child)).collect();
        for (index, child) in children.iter().enumerate() {
            let mut others = Vec::new();
            for (other, list) in names.iter().enumerate() {
                if other != index {
                    others.extend(list.iter().cloned());
                }
            }
            self.expression(child, &after.with(&others));
        }
    }

    fn expression(&mut self, expression_: &Expression, after: &Live) {
        match &expression_.kind {
            ExpressionKind::Name(_) | ExpressionKind::SelfValue => {
                if binding(expression_).is_some_and(|name| !after.reads(name)) {
                    self.insert(expression_);
                }
            }
            ExpressionKind::Field { object, .. } => {
                if let Some((name, field)) = binding_field(expression_)
                    && !self.methods.may_be(object, field)
                    && !after.reads_field(name, field)
                {
                    self.insert(expression_);
                }
                self.expression(object, after)
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand, after),
            ExpressionKind::Binary {
                operator: BinaryOperator::And | BinaryOperator::Or | BinaryOperator::Default,
                ..
            } => {}
            ExpressionKind::Binary { left, right, .. } => self.together(&[left, right], after),
            ExpressionKind::Index { object, index } => self.together(&[object, index], after),
            ExpressionKind::List(items) => {
                let children: Vec<&Expression> = items.iter().collect();
                self.together(&children, after);
            }
            ExpressionKind::String(parts) => {
                let children: Vec<&Expression> = parts
                    .iter()
                    .filter_map(|part| match part {
                        StringPart::Interpolation(inner) => Some(inner),
                        StringPart::Text(_) => None,
                    })
                    .collect();
                self.together(&children, after);
            }
            // `items.method(arguments)`: the arguments are evaluated, owned,
            // before the method runs, so the receiver's read is the last one
            // even when they read the same name (`counts.with(key,
            // counts.get(key) ?? 0)`). They never take it themselves. The
            // same goes for a field, `made.counts.with(...)`.
            ExpressionKind::Call { callee, arguments }
                if matches!(&callee.kind, ExpressionKind::Field { object, .. }
                    if binding(object).is_some() || binding_field(object).is_some()) =>
            {
                let receiver = match self.receiver_read(callee, arguments) {
                    Some(read) => vec![read],
                    None => self.reads_in(callee),
                };
                let children: Vec<&Expression> =
                    arguments.iter().map(|argument| &argument.value).collect();
                self.together(&children, &after.with(&receiver));
                // A closure among them that captures the receiver holds a
                // reference, which the runtime sees in the count.
                self.expression(callee, after);
            }
            ExpressionKind::Call { callee, arguments } => {
                let mut children: Vec<&Expression> = vec![callee];
                children.extend(arguments.iter().map(|argument| &argument.value));
                self.together(&children, after);
            }
            ExpressionKind::PassUp(inner, _) => self.expression(inner, after),
            // Nothing runs after these but the function's exit.
            ExpressionKind::Return(Some(value)) | ExpressionKind::Fail(value) => {
                self.expression(value, &Live::default())
            }
            ExpressionKind::Block(inner) => self.block(inner, after),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                let mut branches = Vec::new();
                for statement in &then_block.statements {
                    branches.extend(self.reads_in_statement(statement));
                }
                if let Some(branch) = else_branch {
                    branches.extend(self.reads_in(branch));
                }
                self.expression(condition, &after.with(&branches));
                // `if x is Pattern` binds parts of `x` for the body.
                let branch_after = if matches!(condition.kind, ExpressionKind::Is { .. }) {
                    after.with(&self.reads_in(condition))
                } else {
                    after.clone()
                };
                self.block(then_block, &branch_after);
                if let Some(branch) = else_branch {
                    self.expression(branch, &branch_after);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                let mut in_arms = Vec::new();
                for arm in arms {
                    in_arms.extend(self.reads_in(&arm.body));
                    if let Some(guard) = &arm.guard {
                        in_arms.extend(self.reads_in(guard));
                    }
                }
                self.expression(subject, &after.with(&in_arms));
                // The arms' bindings may borrow from the subject.
                let arm_after = after.with(&self.reads_in(subject));
                for arm in arms {
                    if arm.guard.is_none() {
                        self.expression(&arm.body, &arm_after);
                    }
                }
            }
            // Loops, lazy code, conditional operands, closures and the rest: no
            // last uses inside.
            _ => {}
        }
    }
}
