//! Effect inference and the dependency graph (build step 4 of the spec).
//!
//! Every function gets a summary of the **targets** its effects act on: the
//! console, a file, or something only known at the call site. A function that
//! touches no target is pure. Summaries are found by iterating over all
//! functions until nothing changes, so recursion is handled.
//!
//! Inside each block, every statement is a node. A node waits for:
//!
//! - **data**: the statement that made each binding it reads (bindings never
//!   change, so this is exact), and
//! - **targets**: the previous statement whose effects act on the same
//!   target. When a target is not known at compile time (a path computed at
//!   run time, a function passed as an argument), the node also waits for
//!   every earlier statement that *might* share it, back to one that surely
//!   does. At run time such an edge is dropped once both targets are known
//!   and differ.
//!
//! Nothing else orders statements: pure code may run as soon as its inputs
//! exist. A statement holding a nested block (`if`, `match`, `for`, a
//! presence block) is one node whose effects include those of the block, and
//! the block has its own graph, built the same way.
//!
//! The analysis is conservative: when it cannot tell which code a call
//! reaches, it assumes any target ([`Target::Any`]), which orders the call
//! after every earlier effect. Code generation does not use the graph yet; the
//! parallel runtime (build step 5) will.

use crate::checker::Checked;
use crate::source::{SourceFile, Span};
use crate::syntax::*;
use crate::types::{ClassId, Type};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

/// What an effect acts on. Two effects on the same target run in source
/// order; effects on different targets may run at the same time.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    /// Standard input and output: `print` and `read_line`.
    Console,
    /// One file, named by its path.
    File(FilePath),
    /// Whatever calling or consuming the function's parameter at this index
    /// does. Known only at each call site, where the argument replaces it.
    Argument(usize),
    /// Could be any target: the analysis cannot tell which code runs.
    Any,
}

/// How the path of a file target is known.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FilePath {
    /// A path written in the source, normalized: `"./out/../a.txt"` is `a.txt`.
    Literal(String),
    /// The value of the function's parameter at this index.
    Parameter(usize),
    /// The value of a binding of the function, computed at run time.
    Local(String),
    /// Computed at run time, without a name to compare it by.
    Computed,
}

pub type Targets = BTreeSet<Target>;

/// Whether two targets are the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Overlap {
    Different,
    /// Only known at run time.
    Maybe,
    Same,
}

/// Compares two targets at compile time.
pub fn overlap(first: &Target, second: &Target) -> Overlap {
    match (first, second) {
        (Target::Any | Target::Argument(_), _) | (_, Target::Any | Target::Argument(_)) => {
            Overlap::Maybe
        }
        (Target::Console, Target::Console) => Overlap::Same,
        (Target::File(first), Target::File(second)) => path_overlap(first, second),
        _ => Overlap::Different,
    }
}

fn path_overlap(first: &FilePath, second: &FilePath) -> Overlap {
    match (first, second) {
        (FilePath::Literal(first), FilePath::Literal(second)) => {
            if first == second {
                Overlap::Same
            } else if first.starts_with('/') == second.starts_with('/') {
                // Both relative to the same working directory, or both
                // absolute: different normalized text is a different file.
                Overlap::Different
            } else {
                // `a.txt` and `/home/max/a.txt` can be the same file.
                Overlap::Maybe
            }
        }
        (FilePath::Parameter(first), FilePath::Parameter(second)) if first == second => {
            Overlap::Same
        }
        (FilePath::Local(first), FilePath::Local(second)) if first == second => Overlap::Same,
        _ => Overlap::Maybe,
    }
}

/// Normalizes a path written in the source without touching the file system:
/// removes `.` and empty parts and resolves `..` against the part before it.
/// Symbolic links are not followed, so two paths reaching one file through a
/// link count as different targets, as the spec allows in V1.
pub fn normalize_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(last) if *last != ".." => {
                    parts.pop();
                }
                _ if absolute => {} // `/..` is `/`
                _ => parts.push(".."),
            },
            _ => parts.push(part),
        }
    }
    let joined = parts.join("/");
    match (absolute, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_string(),
        (false, false) => joined,
    }
}

/// The graphs of a whole program.
pub struct ProgramGraph {
    /// Top-level functions and methods in source order, then the top-level
    /// statements as `top level`.
    pub functions: Vec<FunctionGraph>,
}

pub struct FunctionGraph {
    /// `name`, `Class.name`, or `top level`.
    pub name: String,
    /// Parameter names without `self`, for [`Target::Argument`] and
    /// [`FilePath::Parameter`].
    pub parameters: Vec<String>,
    /// Every target the function's effects can act on.
    pub effects: Targets,
    pub body: BlockGraph,
}

#[derive(Default)]
pub struct BlockGraph {
    pub nodes: Vec<Node>,
}

impl BlockGraph {
    /// True when no statement has effects, waits for another, or can leave.
    pub fn is_trivial(&self) -> bool {
        self.nodes.iter().all(|node| {
            node.effects.is_empty()
                && node.deferred.is_empty()
                && node.after.is_empty()
                && !node.may_exit
                && node.children.iter().all(|(_, child)| child.is_trivial())
        })
    }
}

/// One statement of a block.
pub struct Node {
    pub span: Span,
    /// The name bound by `name = value`.
    pub binds: Option<String>,
    /// The targets this statement acts on when it runs, including the effects
    /// of the functions it calls and of its nested blocks.
    pub effects: Targets,
    /// For a binding: the targets acted on later, when the bound value is
    /// called (a function value) or consumed (a generator).
    pub deferred: Targets,
    /// The statement can leave the function: `?`, `return`, `fail`, `panic`.
    pub may_exit: bool,
    /// The earlier nodes of the same block this one waits for, in order.
    pub after: Vec<Edge>,
    /// The graphs of the blocks nested in this statement.
    pub children: Vec<(Label, BlockGraph)>,
}

pub struct Edge {
    /// Index of the earlier node in the block.
    pub node: usize,
    pub reasons: Vec<Reason>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reason {
    /// Reads this binding.
    Data(String),
    /// Both act on this target.
    Target(Target),
    /// This target might be one the earlier node acts on; known at run time.
    MaybeTarget(Target),
}

/// What a nested block is.
#[derive(Clone, Copy, Debug)]
pub enum Label {
    Then,
    ElseIfThen,
    Else,
    WhenPresent,
    Otherwise,
    /// A `match` arm, with the span of its pattern.
    Arm(Span),
    Body,
    /// The body of a `for` expression: it runs when the generator is consumed.
    LazyBody,
    Block,
}

/// Infers effects and builds the dependency graph of every function and of
/// the top-level statements. The program must have type checked.
pub fn build(program: &Program, checked: &Checked) -> ProgramGraph {
    let mut analyzer = Analyzer::new(program, checked);
    // Find the summaries: they only grow, and there are finitely many
    // targets, so this stops.
    loop {
        let before = analyzer.summaries.clone();
        for key in analyzer.keys() {
            let (summary, _) = analyzer.analyze(&key);
            analyzer.summaries.insert(key, summary);
        }
        if analyzer.summaries == before {
            break;
        }
    }
    let mut functions = Vec::new();
    for key in analyzer.keys() {
        let (summary, body) = analyzer.analyze(&key);
        let (name, parameters) = analyzer.describe(&key);
        functions.push(FunctionGraph {
            name,
            parameters,
            effects: summary.effects,
            body,
        });
    }
    let body = analyzer.analyze_script();
    let mut effects = Targets::new();
    for node in &body.nodes {
        effects.extend(node.effects.iter().cloned());
    }
    functions.push(FunctionGraph {
        name: "top level".to_string(),
        parameters: Vec::new(),
        effects,
        body,
    });
    ProgramGraph { functions }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Function(usize),
    Method(ClassId, String),
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Summary {
    /// Targets acted on by a call.
    effects: Targets,
    /// Targets acted on later by the returned value (a generator or a
    /// function value).
    returns: Targets,
}

/// What evaluating an expression does now, and what its value does later
/// when called or consumed.
#[derive(Clone, Debug, Default)]
struct Value {
    effects: Targets,
    deferred: Targets,
}

#[derive(Clone, Debug, Default)]
struct Local {
    parameter: Option<usize>,
    /// `None` when unknown: calling or consuming the value may do anything.
    deferred: Option<Targets>,
    /// The string the binding holds, when it is a literal.
    literal: Option<String>,
}

#[derive(Default)]
struct StatementState {
    may_exit: bool,
    children: Vec<(Label, BlockGraph)>,
}

struct Analyzer<'a> {
    checked: &'a Checked,
    functions: Vec<&'a Function>,
    function_names: HashMap<&'a str, usize>,
    classes: Vec<&'a Class>,
    class_names: HashMap<&'a str, ClassId>,
    script: Vec<&'a Statement>,
    summaries: HashMap<Key, Summary>,
    // State of the body being analyzed.
    scopes: Vec<HashMap<String, Local>>,
    self_class: Option<ClassId>,
    returns: Targets,
    statements: Vec<StatementState>,
}

impl<'a> Analyzer<'a> {
    fn new(program: &'a Program, checked: &'a Checked) -> Self {
        let mut analyzer = Analyzer {
            checked,
            functions: Vec::new(),
            function_names: HashMap::new(),
            classes: Vec::new(),
            class_names: HashMap::new(),
            script: Vec::new(),
            summaries: HashMap::new(),
            scopes: Vec::new(),
            self_class: None,
            returns: Targets::new(),
            statements: Vec::new(),
        };
        for item in &program.items {
            match item {
                Item::Function(function) => {
                    analyzer
                        .function_names
                        .insert(&function.name.name, analyzer.functions.len());
                    analyzer.functions.push(function);
                }
                Item::Class(class) => {
                    analyzer
                        .class_names
                        .insert(&class.name.name, analyzer.classes.len());
                    analyzer.classes.push(class);
                }
                Item::Statement(statement) => analyzer.script.push(statement),
                Item::TypeDeclaration(_) => {}
            }
        }
        analyzer
    }

    /// Every function and method, in source order.
    fn keys(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = (0..self.functions.len()).map(Key::Function).collect();
        for (id, class) in self.classes.iter().enumerate() {
            for method in &class.methods {
                keys.push(Key::Method(id, method.name.name.clone()));
            }
        }
        keys.sort_by_key(|key| self.function(key).span.start);
        keys
    }

    fn function(&self, key: &Key) -> &'a Function {
        match key {
            Key::Function(index) => self.functions[*index],
            Key::Method(class, name) => self.classes[*class]
                .methods
                .iter()
                .find(|method| method.name.name == *name)
                .expect("method exists"),
        }
    }

    fn describe(&self, key: &Key) -> (String, Vec<String>) {
        let function = self.function(key);
        let name = match key {
            Key::Function(_) => function.name.name.clone(),
            Key::Method(class, name) => format!("{}.{name}", self.classes[*class].name.name),
        };
        (name, parameter_names(function))
    }

    fn summary(&self, key: &Key) -> Summary {
        self.summaries.get(key).cloned().unwrap_or_default()
    }

    fn analyze(&mut self, key: &Key) -> (Summary, BlockGraph) {
        let function = self.function(key);
        self.self_class = match key {
            Key::Method(class, _) => Some(*class),
            Key::Function(_) => None,
        };
        let mut parameters = HashMap::new();
        for (index, name) in parameter_names(function).into_iter().enumerate() {
            parameters.insert(
                name,
                Local {
                    parameter: Some(index),
                    ..Local::default()
                },
            );
        }
        self.scopes = vec![parameters];
        self.returns = Targets::new();
        let statements: Vec<&Statement> = function.body.statements.iter().collect();
        let (graph, value) = self.block_statements(&statements, true);
        self.scopes.clear();
        let mut returns = std::mem::take(&mut self.returns);
        returns.extend(value.deferred);
        let summary = Summary {
            effects: forget_locals(&value.effects),
            returns: forget_locals(&returns),
        };
        (summary, graph)
    }

    fn analyze_script(&mut self) -> BlockGraph {
        self.self_class = None;
        self.scopes = vec![HashMap::new()];
        self.returns = Targets::new();
        let statements = self.script.clone();
        let (graph, _) = self.block_statements(&statements, false);
        self.scopes.clear();
        graph
    }

    // ----- Blocks and statements -------------------------------------------

    /// A nested block with its own scope. Bindings made inside are unknown
    /// outside it, so file targets named by them become `Computed`.
    fn block(&mut self, block: &Block, used: bool) -> (BlockGraph, Value) {
        self.scopes.push(HashMap::new());
        let statements: Vec<&Statement> = block.statements.iter().collect();
        let (graph, value) = self.block_statements(&statements, used);
        let scope = self.scopes.pop().expect("block scope");
        (graph, forget_scope(value, &scope))
    }

    fn block_statements(&mut self, statements: &[&Statement], used: bool) -> (BlockGraph, Value) {
        let mut nodes: Vec<Node> = Vec::new();
        let mut bound: HashMap<String, usize> = HashMap::new();
        let mut value = Value::default();
        let count = statements.len();
        for (index, statement) in statements.iter().enumerate() {
            let last = index + 1 == count;
            self.statements.push(StatementState::default());
            let (binds, result) = self.statement(statement, last && used);
            let state = self.statements.pop().expect("statement state");
            if state.may_exit
                && let Some(parent) = self.statements.last_mut()
            {
                parent.may_exit = true;
            }

            let mut after: BTreeMap<usize, Vec<Reason>> = BTreeMap::new();
            let mut reads = BTreeSet::new();
            statement_names(statement, &mut reads);
            for name in reads {
                if let Some(&node) = bound.get(&name) {
                    after.entry(node).or_default().push(Reason::Data(name));
                }
            }
            for target in &result.effects {
                for (earlier, node) in nodes.iter().enumerate().rev() {
                    let found = node
                        .effects
                        .iter()
                        .map(|other| overlap(target, other))
                        .max()
                        .unwrap_or(Overlap::Different);
                    match found {
                        Overlap::Different => {}
                        Overlap::Maybe => after
                            .entry(earlier)
                            .or_default()
                            .push(Reason::MaybeTarget(target.clone())),
                        Overlap::Same => {
                            after
                                .entry(earlier)
                                .or_default()
                                .push(Reason::Target(target.clone()));
                            break;
                        }
                    }
                }
            }

            if let Some(name) = &binds {
                bound.insert(name.clone(), index);
            }
            value.effects.extend(result.effects.iter().cloned());
            if last {
                value.deferred = if matches!(statement, Statement::Expression(_)) {
                    result.deferred.clone()
                } else {
                    Targets::new()
                };
            }
            nodes.push(Node {
                span: statement_span(statement),
                deferred: if binds.is_some() {
                    result.deferred
                } else {
                    Targets::new()
                },
                binds,
                effects: result.effects,
                may_exit: state.may_exit,
                after: after
                    .into_iter()
                    .map(|(node, reasons)| Edge { node, reasons })
                    .collect(),
                children: state.children,
            });
        }
        (BlockGraph { nodes }, value)
    }

    fn statement(&mut self, statement: &Statement, used: bool) -> (Option<String>, Value) {
        match statement {
            Statement::Binding { name, value, .. } => {
                let result = self.expression(value, true);
                let literal = self.literal(value);
                self.declare(
                    &name.name,
                    Local {
                        parameter: None,
                        deferred: Some(result.deferred.clone()),
                        literal,
                    },
                );
                (Some(name.name.clone()), result)
            }
            Statement::Expression(expression) => (None, self.expression(expression, used)),
        }
    }

    fn declare(&mut self, name: &str, local: Local) {
        self.scopes
            .last_mut()
            .expect("a scope")
            .insert(name.to_string(), local);
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn mark_exit(&mut self) {
        if let Some(state) = self.statements.last_mut() {
            state.may_exit = true;
        }
    }

    fn add_child(&mut self, label: Label, graph: BlockGraph) {
        if let Some(state) = self.statements.last_mut() {
            state.children.push((label, graph));
        }
    }

    // ----- Expressions -----------------------------------------------------

    fn type_of(&self, expression: &Expression) -> Option<&'a Type> {
        self.checked.expression_types.get(&expression.span)
    }

    fn expression(&mut self, expression: &Expression, used: bool) -> Value {
        let mut value = Value::default();
        match &expression.kind {
            ExpressionKind::Integer(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::SelfValue => {}
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        let result = self.expression(inner, true);
                        value.effects.extend(result.effects);
                        let implicit = self.implicit_method(inner, "to_string", &[]);
                        value.effects.extend(implicit);
                    }
                }
            }
            ExpressionKind::Name(name) => value.deferred = self.name_deferred(name, expression),
            ExpressionKind::List(items) => {
                for item in items {
                    value.effects.extend(self.expression(item, true).effects);
                }
            }
            ExpressionKind::Unary { operand, .. } => {
                value.effects = self.expression(operand, true).effects;
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let left_value = self.expression(left, true);
                let right_value = self.expression(right, true);
                value.effects.extend(left_value.effects);
                value.effects.extend(right_value.effects);
                match operator {
                    BinaryOperator::Equal | BinaryOperator::NotEqual => {
                        let arguments = [Argument {
                            name: None,
                            value: (**right).clone(),
                        }];
                        let implicit = self.implicit_method(left, "equals", &arguments);
                        value.effects.extend(implicit);
                    }
                    BinaryOperator::Default => {
                        value.deferred.extend(left_value.deferred);
                        value.deferred.extend(right_value.deferred);
                    }
                    _ => {}
                }
            }
            ExpressionKind::Call { callee, arguments } => {
                value = self.call(callee, arguments, expression);
            }
            ExpressionKind::Field { object, field } => {
                value = self.field(object, field, expression);
            }
            ExpressionKind::Index { object, index } => {
                value.effects.extend(self.expression(object, true).effects);
                value.effects.extend(self.expression(index, true).effects);
                value.deferred = self.unknown_deferred(expression);
            }
            ExpressionKind::PassUp(inner) => {
                value = self.expression(inner, true);
                self.mark_exit();
            }
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
            } => {
                value.effects = self.expression(subject, true).effects;
                let (graph, then_value) = self.block(then_block, used);
                self.add_child(Label::WhenPresent, graph);
                value.effects.extend(then_value.effects);
                value.deferred.extend(then_value.deferred);
                if let Some(else_block) = else_block {
                    let (graph, else_value) = self.block(else_block, used);
                    self.add_child(Label::Otherwise, graph);
                    value.effects.extend(else_value.effects);
                    value.deferred.extend(else_value.deferred);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
            } => {
                value.effects = self.expression(subject, true).effects;
                for branch in [when_present, when_absent] {
                    let result = self.expression(branch, used);
                    value.effects.extend(result.effects);
                    value.deferred.extend(result.deferred);
                }
            }
            ExpressionKind::Is {
                value: subject,
                pattern,
            } => {
                value.effects = self.expression(subject, true).effects;
                // `if result is Failure(message) { ... }` binds `message`.
                self.declare_pattern(pattern);
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                value = self.if_expression(
                    condition,
                    then_block,
                    else_branch.as_deref(),
                    used,
                    Label::Then,
                );
            }
            ExpressionKind::Match { subject, arms } => {
                value.effects = self.expression(subject, true).effects;
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    self.declare_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        value.effects.extend(self.expression(guard, true).effects);
                        value
                            .effects
                            .extend(self.implicit_method(guard, "to_bool", &[]));
                    }
                    let result = if let ExpressionKind::Block(block) = &arm.body.kind {
                        let (graph, result) = self.block(block, used);
                        self.add_child(Label::Arm(arm.pattern.span), graph);
                        result
                    } else {
                        self.expression(&arm.body, used)
                    };
                    let scope = self.scopes.pop().expect("arm scope");
                    let result = forget_scope(result, &scope);
                    value.effects.extend(result.effects);
                    value.deferred.extend(result.deferred);
                }
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                let iterated = self.expression(iterable, true);
                value.effects = iterated.effects;
                self.scopes.push(HashMap::new());
                self.declare(&variable.name, Local::default());
                let (graph, body_value) = self.block(body, used);
                let scope = self.scopes.pop().expect("loop scope");
                let body_value = forget_scope(body_value, &scope);
                if used {
                    // A `for` expression is a lazy generator: the loop, and
                    // the generator it goes through, run when it is consumed.
                    self.add_child(Label::LazyBody, graph);
                    value.deferred.extend(body_value.effects);
                    value.deferred.extend(iterated.deferred);
                } else {
                    // A `for` statement consumes its generator at once.
                    self.add_child(Label::Body, graph);
                    value.effects.extend(iterated.deferred);
                    value.effects.extend(body_value.effects);
                }
            }
            ExpressionKind::Block(block) => {
                let (graph, result) = self.block(block, used);
                self.add_child(Label::Block, graph);
                value = result;
            }
            ExpressionKind::Return(returned) => {
                if let Some(returned) = returned {
                    let result = self.expression(returned, true);
                    value.effects = result.effects;
                    self.returns.extend(result.deferred);
                }
                self.mark_exit();
            }
            ExpressionKind::Fail(error) => {
                value.effects = self.expression(error, true).effects;
                self.mark_exit();
            }
        }
        value
    }

    fn if_expression(
        &mut self,
        condition: &Expression,
        then_block: &Block,
        else_branch: Option<&Expression>,
        used: bool,
        then_label: Label,
    ) -> Value {
        let mut value = Value::default();
        // The scope holds names bound by `if value is Failure(message)`.
        self.scopes.push(HashMap::new());
        value.effects = self.expression(condition, true).effects;
        value
            .effects
            .extend(self.implicit_method(condition, "to_bool", &[]));
        let (graph, then_value) = self.block(then_block, used);
        let scope = self.scopes.pop().expect("condition scope");
        let then_value = forget_scope(then_value, &scope);
        self.add_child(then_label, graph);
        value.effects.extend(then_value.effects);
        value.deferred.extend(then_value.deferred);
        match else_branch.map(|branch| &branch.kind) {
            Some(ExpressionKind::Block(block)) => {
                let (graph, else_value) = self.block(block, used);
                self.add_child(Label::Else, graph);
                value.effects.extend(else_value.effects);
                value.deferred.extend(else_value.deferred);
            }
            Some(ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            }) => {
                let result = self.if_expression(
                    condition,
                    then_block,
                    else_branch.as_deref(),
                    used,
                    Label::ElseIfThen,
                );
                value.effects.extend(result.effects);
                value.deferred.extend(result.deferred);
            }
            Some(_) => {
                let branch = else_branch.expect("matched above");
                let result = self.expression(branch, used);
                value.effects.extend(result.effects);
                value.deferred.extend(result.deferred);
            }
            None => {}
        }
        value
    }

    fn declare_pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Binding(name) => self.declare(name, Local::default()),
            PatternKind::Failure(inner) => self.declare_pattern(inner),
            PatternKind::Destructure { fields, .. } => {
                for field in fields {
                    match &field.pattern {
                        Some(pattern) => self.declare_pattern(pattern),
                        None => self.declare(&field.name.name, Local::default()),
                    }
                }
            }
            _ => {}
        }
    }

    /// What a value named `name` does when called or consumed.
    fn name_deferred(&self, name: &str, expression: &Expression) -> Targets {
        if let Some(local) = self.lookup(name) {
            if let Some(index) = local.parameter {
                return if self.may_be_called(expression) {
                    Targets::from([Target::Argument(index)])
                } else {
                    Targets::new()
                };
            }
            return match &local.deferred {
                Some(deferred) => deferred.clone(),
                None => self.unknown_deferred(expression),
            };
        }
        if let Some(&index) = self.function_names.get(name) {
            return generalize(&self.summary(&Key::Function(index)).effects);
        }
        Targets::new()
    }

    /// For a value whose origin is not tracked: any target if it could be a
    /// function or a generator.
    fn unknown_deferred(&self, expression: &Expression) -> Targets {
        if self.type_of(expression).is_none_or(carries_effects) {
            Targets::from([Target::Any])
        } else {
            Targets::new()
        }
    }

    /// Whether calling or consuming this value can run code: functions,
    /// generators, and objects (which may have a `call` method).
    fn may_be_called(&self, expression: &Expression) -> bool {
        match self.type_of(expression) {
            None => true,
            Some(ty) => carries_effects(ty) || is_object(ty),
        }
    }

    /// What calling or consuming a value does.
    fn callable(&self, value: &Value, expression: &Expression) -> Targets {
        let mut targets = value.deferred.clone();
        if let Some(ty @ Type::Class(_)) = self.type_of(expression) {
            targets.extend(generalize(
                &self.method_union("call", ty, None, None).effects,
            ));
        }
        targets
    }

    fn field(&mut self, object: &Expression, field: &Identifier, expression: &Expression) -> Value {
        let mut value = Value::default();
        if let Some(class) = self.class_named(object) {
            // `User.guest`: a static method used as a value.
            let key = Key::Method(class, field.name.clone());
            value.deferred = generalize(&self.summary(&key).effects);
            return value;
        }
        let object_value = self.expression(object, true);
        value.effects = object_value.effects;
        let object_type = self.type_of(object);
        let is_method = object_type
            .and_then(|ty| self.checked.types.members(ty))
            .is_some_and(|members| {
                members.field(&field.name).is_none() && members.method(&field.name).is_some()
            });
        if is_method && let Some(object_type) = object_type {
            // A bound method: `max.greeting` runs `greeting` when called.
            let exact = self.exact_class(object);
            value.deferred = generalize(
                &self
                    .method_union(&field.name, object_type, exact, None)
                    .effects,
            );
        } else {
            value.deferred = self.unknown_deferred(expression);
        }
        value
    }

    fn class_named(&self, expression: &Expression) -> Option<ClassId> {
        match &expression.kind {
            ExpressionKind::Name(name)
                if self.lookup(name).is_none()
                    && !self.function_names.contains_key(name.as_str()) =>
            {
                self.class_names.get(name.as_str()).copied()
            }
            _ => None,
        }
    }

    /// The class of `self` in a method: the only receiver whose class is
    /// known exactly.
    fn exact_class(&self, object: &Expression) -> Option<ClassId> {
        match object.kind {
            ExpressionKind::SelfValue => self.self_class,
            _ => None,
        }
    }

    fn call(&mut self, callee: &Expression, arguments: &[Argument], call: &Expression) -> Value {
        let mut value = Value::default();
        let argument_values: Vec<Value> = arguments
            .iter()
            .map(|argument| self.expression(&argument.value, true))
            .collect();
        for argument in &argument_values {
            value.effects.extend(argument.effects.iter().cloned());
        }

        if let ExpressionKind::Name(name) = &callee.kind
            && self.lookup(name).is_none()
        {
            match name.as_str() {
                "print" => {
                    value.effects.insert(Target::Console);
                    if let Some(argument) = arguments.first() {
                        let implicit = self.implicit_method(&argument.value, "to_string", &[]);
                        value.effects.extend(implicit);
                    }
                    return value;
                }
                "read_line" => {
                    value.effects.insert(Target::Console);
                    return value;
                }
                "read_file" | "write_file" => {
                    let parameters = ["path".to_string(), "contents".to_string()];
                    let slots = line_up(&parameters, arguments);
                    let path = match slots[0] {
                        Some(index) => self.path_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    value.effects.insert(Target::File(path));
                    return value;
                }
                "panic" => {
                    self.mark_exit();
                    return value;
                }
                _ => {}
            }
            if let Some(&index) = self.function_names.get(name.as_str()) {
                let key = Key::Function(index);
                let parameters = parameter_names(self.functions[index]);
                let summary = self.summary(&key);
                let call_site = CallSite {
                    parameters: &parameters,
                    arguments,
                    values: &argument_values,
                };
                value
                    .effects
                    .extend(self.substitute(&summary.effects, &call_site));
                value.deferred = self.substitute(&summary.returns, &call_site);
                return value;
            }
            if self.class_names.contains_key(name.as_str()) {
                // Constructors are pure.
                return value;
            }
        }

        if let ExpressionKind::Field { object, field } = &callee.kind {
            if let Some(class) = self.class_named(object) {
                let key = Key::Method(class, field.name.clone());
                let parameters = self.method_parameters(class, &field.name);
                let summary = self.summary(&key);
                let call_site = CallSite {
                    parameters: &parameters,
                    arguments,
                    values: &argument_values,
                };
                value
                    .effects
                    .extend(self.substitute(&summary.effects, &call_site));
                value.deferred = self.substitute(&summary.returns, &call_site);
                return value;
            }
            let object_value = self.expression(object, true);
            value.effects.extend(object_value.effects.iter().cloned());
            let Some(object_type) = self.type_of(object) else {
                value.effects.insert(Target::Any);
                value.deferred = self.unknown_deferred(call);
                return value;
            };
            let method = field.name.as_str();
            match (object_type, method) {
                (Type::List(_) | Type::Generator(_), "map" | "filter" | "fold") => {
                    let function = match (arguments.last(), argument_values.last()) {
                        (Some(argument), Some(function_value)) => {
                            self.callable(function_value, &argument.value)
                        }
                        _ => Targets::new(),
                    };
                    let lazy = matches!(object_type, Type::Generator(_));
                    if lazy && method != "fold" {
                        value.deferred.extend(object_value.deferred);
                        value.deferred.extend(function);
                    } else {
                        if lazy {
                            value.effects.extend(object_value.deferred);
                        }
                        value.effects.extend(function);
                        value.deferred = self.unknown_deferred(call);
                    }
                }
                (Type::Generator(_), "to_list") => {
                    value.effects.extend(object_value.deferred);
                }
                (
                    Type::Int
                    | Type::Float
                    | Type::Bool
                    | Type::String
                    | Type::List(_)
                    | Type::Generator(_),
                    _,
                )
                | (Type::Class(_), "with") => {}
                (_, "call") => {
                    // Calling a function value through its `call` method.
                    value.effects.extend(self.callable(&object_value, object));
                    value.deferred = self.unknown_deferred(call);
                }
                _ => {
                    let members = self.checked.types.members(object_type).unwrap_or_default();
                    if members.field(method).is_some() {
                        // A field holding a function: its origin is unknown.
                        value.effects.insert(Target::Any);
                        value.deferred = self.unknown_deferred(call);
                    } else {
                        let exact = self.exact_class(object);
                        let call_site = CallSite {
                            parameters: &[],
                            arguments,
                            values: &argument_values,
                        };
                        let result =
                            self.method_union(method, object_type, exact, Some(&call_site));
                        value.effects.extend(result.effects);
                        value.deferred = result.returns;
                    }
                }
            }
            return value;
        }

        // Calling a value: a function value, a bound method, an object with
        // a `call` method.
        let callee_value = self.expression(callee, true);
        value.effects.extend(callee_value.effects.iter().cloned());
        value.effects.extend(self.callable(&callee_value, callee));
        value.deferred = self.unknown_deferred(call);
        value
    }

    /// The methods named `method` of every class that can be the receiver,
    /// combined. Each copy of the code works with one concrete class, so a
    /// receiver typed by a shape can be any class that fits it.
    fn method_union(
        &self,
        method: &str,
        receiver: &Type,
        exact: Option<ClassId>,
        call_site: Option<&CallSite>,
    ) -> Summary {
        let candidates: Vec<ClassId> = match exact {
            Some(class) => vec![class],
            None => (0..self.classes.len())
                .filter(|&class| {
                    self.classes[class]
                        .methods
                        .iter()
                        .any(|candidate| candidate.name.name == method)
                        && self.checked.types.fits(&Type::Class(class), receiver)
                })
                .collect(),
        };
        let mut union = Summary::default();
        for class in candidates {
            let key = Key::Method(class, method.to_string());
            let summary = self.summary(&key);
            match call_site {
                Some(call_site) => {
                    let parameters = self.method_parameters(class, method);
                    let call_site = CallSite {
                        parameters: &parameters,
                        ..*call_site
                    };
                    union
                        .effects
                        .extend(self.substitute(&summary.effects, &call_site));
                    union
                        .returns
                        .extend(self.substitute(&summary.returns, &call_site));
                }
                None => {
                    union.effects.extend(generalize(&summary.effects));
                    union.returns.extend(generalize(&summary.returns));
                }
            }
        }
        union
    }

    fn method_parameters(&self, class: ClassId, method: &str) -> Vec<String> {
        self.classes[class]
            .methods
            .iter()
            .find(|candidate| candidate.name.name == method)
            .map(parameter_names)
            .unwrap_or_default()
    }

    /// Methods the language calls without them being written: `to_string`
    /// in `print` and interpolation, `equals` for `==`, `to_bool` in
    /// conditions. Only objects have user-written ones.
    fn implicit_method(
        &mut self,
        receiver: &Expression,
        method: &str,
        arguments: &[Argument],
    ) -> Targets {
        let Some(ty) = self.type_of(receiver) else {
            return Targets::new();
        };
        if !is_object(ty) {
            return Targets::new();
        }
        let values: Vec<Value> = arguments
            .iter()
            .map(|argument| Value {
                effects: Targets::new(),
                deferred: self.deferred_only(&argument.value),
            })
            .collect();
        let call_site = CallSite {
            parameters: &[],
            arguments,
            values: &values,
        };
        let exact = self.exact_class(receiver);
        self.method_union(method, ty, exact, Some(&call_site))
            .effects
    }

    /// What a simple argument does when called, without evaluating it again.
    fn deferred_only(&self, expression: &Expression) -> Targets {
        match &expression.kind {
            ExpressionKind::Name(name) => self.name_deferred(name, expression),
            _ => self.unknown_deferred(expression),
        }
    }

    /// Replaces the callee's parameters in its targets by the arguments.
    fn substitute(&self, targets: &Targets, call_site: &CallSite) -> Targets {
        let slots = line_up(call_site.parameters, call_site.arguments);
        let mut result = Targets::new();
        for target in targets {
            match target {
                Target::Argument(index) => match slots.get(*index).copied().flatten() {
                    Some(argument) => result.extend(self.callable(
                        &call_site.values[argument],
                        &call_site.arguments[argument].value,
                    )),
                    None => {
                        result.insert(Target::Any);
                    }
                },
                Target::File(FilePath::Parameter(index)) => {
                    let path = match slots.get(*index).copied().flatten() {
                        Some(argument) => self.path_of(&call_site.arguments[argument].value),
                        None => FilePath::Computed,
                    };
                    result.insert(Target::File(path));
                }
                other => {
                    result.insert(other.clone());
                }
            }
        }
        result
    }

    /// How a path argument is known at compile time.
    fn path_of(&self, expression: &Expression) -> FilePath {
        if let Some(text) = string_literal(expression) {
            return FilePath::Literal(normalize_path(&text));
        }
        if let ExpressionKind::Name(name) = &expression.kind
            && let Some(local) = self.lookup(name)
        {
            if let Some(index) = local.parameter {
                return FilePath::Parameter(index);
            }
            if let Some(text) = &local.literal {
                return FilePath::Literal(normalize_path(text));
            }
            return FilePath::Local(name.clone());
        }
        FilePath::Computed
    }

    /// The text a binding holds when it is a string literal, or a name for one.
    fn literal(&self, expression: &Expression) -> Option<String> {
        if let Some(text) = string_literal(expression) {
            return Some(text);
        }
        if let ExpressionKind::Name(name) = &expression.kind {
            return self.lookup(name).and_then(|local| local.literal.clone());
        }
        None
    }
}

struct CallSite<'s> {
    /// The callee's parameter names, without `self`.
    parameters: &'s [String],
    arguments: &'s [Argument],
    values: &'s [Value],
}

impl Clone for CallSite<'_> {
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for CallSite<'_> {}

/// For each parameter, the index of its argument: positional ones first,
/// then named ones.
fn line_up(parameters: &[String], arguments: &[Argument]) -> Vec<Option<usize>> {
    let mut slots = vec![None; parameters.len()];
    for (position, argument) in arguments.iter().enumerate() {
        let slot = match &argument.name {
            None => Some(position),
            Some(name) => parameters
                .iter()
                .position(|parameter| *parameter == name.name),
        };
        if let Some(slot) = slot
            && slot < slots.len()
        {
            slots[slot] = Some(position);
        }
    }
    slots
}

fn parameter_names(function: &Function) -> Vec<String> {
    function
        .parameters
        .iter()
        .filter_map(|parameter| match parameter {
            Parameter::Named { name, .. } => Some(name.name.clone()),
            Parameter::SelfParameter(_) => None,
        })
        .collect()
}

fn string_literal(expression: &Expression) -> Option<String> {
    let ExpressionKind::String(parts) = &expression.kind else {
        return None;
    };
    let mut text = String::new();
    for part in parts {
        match part {
            StringPart::Text(part) => text.push_str(part),
            StringPart::Interpolation(_) => return None,
        }
    }
    Some(text)
}

/// Types whose values can run code later: functions and generators.
fn carries_effects(ty: &Type) -> bool {
    match ty {
        Type::Generator(_) | Type::Function(_) | Type::Error => true,
        Type::Shape(shape) => shape.methods.iter().any(|method| method.name == "call"),
        Type::Optional(inner) | Type::Fallible(inner, _) => carries_effects(inner),
        _ => false,
    }
}

/// Values that can have methods written in MaxLang.
fn is_object(ty: &Type) -> bool {
    match ty {
        Type::Class(_) | Type::Shape(_) | Type::Error => true,
        Type::Optional(inner) | Type::Fallible(inner, _) => is_object(inner),
        _ => false,
    }
}

/// Targets of a function used as a value, where its arguments are not known.
fn generalize(targets: &Targets) -> Targets {
    targets
        .iter()
        .map(|target| match target {
            Target::Argument(_) => Target::Any,
            Target::File(FilePath::Parameter(_) | FilePath::Local(_)) => {
                Target::File(FilePath::Computed)
            }
            other => other.clone(),
        })
        .collect()
}

/// Targets seen from outside the function: its bindings mean nothing there.
fn forget_locals(targets: &Targets) -> Targets {
    targets
        .iter()
        .map(|target| match target {
            Target::File(FilePath::Local(_)) => Target::File(FilePath::Computed),
            other => other.clone(),
        })
        .collect()
}

/// Targets seen from outside a block: the bindings made inside it are gone.
fn forget_scope(value: Value, scope: &HashMap<String, Local>) -> Value {
    let forget = |targets: Targets| -> Targets {
        targets
            .into_iter()
            .map(|target| match target {
                Target::File(FilePath::Local(name)) if scope.contains_key(&name) => {
                    Target::File(FilePath::Computed)
                }
                other => other,
            })
            .collect()
    };
    Value {
        effects: forget(value.effects),
        deferred: forget(value.deferred),
    }
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
    }
}

// ----- Names read by a statement -------------------------------------------

fn statement_names(statement: &Statement, names: &mut BTreeSet<String>) {
    match statement {
        Statement::Binding { value, .. } => expression_names(value, names),
        Statement::Expression(expression) => expression_names(expression, names),
    }
}

fn block_names(block: &Block, names: &mut BTreeSet<String>) {
    for statement in &block.statements {
        statement_names(statement, names);
    }
}

/// Every name an expression reads, including inside nested blocks. Names
/// cannot be rebound while in scope, so a name read inside a nested block
/// that matches a binding of the enclosing block is that binding.
fn expression_names(expression: &Expression, names: &mut BTreeSet<String>) {
    match &expression.kind {
        ExpressionKind::Name(name) => {
            names.insert(name.clone());
        }
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    expression_names(inner, names);
                }
            }
        }
        ExpressionKind::List(items) => {
            for item in items {
                expression_names(item, names);
            }
        }
        ExpressionKind::Unary { operand, .. } => expression_names(operand, names),
        ExpressionKind::Binary { left, right, .. } => {
            expression_names(left, names);
            expression_names(right, names);
        }
        ExpressionKind::Call { callee, arguments } => {
            expression_names(callee, names);
            for argument in arguments {
                expression_names(&argument.value, names);
            }
        }
        ExpressionKind::Field { object, .. } => expression_names(object, names),
        ExpressionKind::Index { object, index } => {
            expression_names(object, names);
            expression_names(index, names);
        }
        ExpressionKind::PassUp(inner) | ExpressionKind::Fail(inner) => {
            expression_names(inner, names)
        }
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
        } => {
            expression_names(subject, names);
            block_names(then_block, names);
            if let Some(block) = else_block {
                block_names(block, names);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
        } => {
            expression_names(subject, names);
            expression_names(when_present, names);
            expression_names(when_absent, names);
        }
        ExpressionKind::Is { value, .. } => expression_names(value, names),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            expression_names(condition, names);
            block_names(then_block, names);
            if let Some(branch) = else_branch {
                expression_names(branch, names);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            expression_names(subject, names);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    expression_names(guard, names);
                }
                expression_names(&arm.body, names);
            }
        }
        ExpressionKind::For { iterable, body, .. } => {
            expression_names(iterable, names);
            block_names(body, names);
        }
        ExpressionKind::Block(block) => block_names(block, names),
        ExpressionKind::Return(value) => {
            if let Some(value) = value {
                expression_names(value, names);
            }
        }
        ExpressionKind::Integer(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit
        | ExpressionKind::SelfValue => {}
    }
}

// ----- Printing --------------------------------------------------------------

/// The graph as text, printed by `maxlang graph`.
pub fn print(graph: &ProgramGraph, source: &SourceFile) -> String {
    let mut out = String::new();
    for (index, function) in graph.functions.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let printer = Printer {
            source,
            parameters: &function.parameters,
        };
        if function.name == "top level" {
            out.push_str("top level\n");
        } else {
            let _ = writeln!(out, "fun {}", function.name);
        }
        let _ = writeln!(out, "  effects: {}", printer.targets(&function.effects));
        printer.block(&function.body, 2, &mut out);
    }
    out
}

struct Printer<'p> {
    source: &'p SourceFile,
    parameters: &'p [String],
}

impl Printer<'_> {
    fn block(&self, block: &BlockGraph, indent: usize, out: &mut String) {
        let pad = " ".repeat(indent);
        for node in &block.nodes {
            let line = self.line(node.span);
            let number = line.to_string();
            let _ = writeln!(out, "{pad}{number}: {}", self.text(node.span));
            let detail = " ".repeat(indent + number.len() + 2);
            if !node.effects.is_empty() {
                let _ = writeln!(out, "{detail}effects: {}", self.targets(&node.effects));
            }
            if !node.deferred.is_empty() {
                let _ = writeln!(
                    out,
                    "{detail}when called or consumed: {}",
                    self.targets(&node.deferred)
                );
            }
            if !node.after.is_empty() {
                let edges: Vec<String> = node
                    .after
                    .iter()
                    .map(|edge| {
                        let reasons: Vec<String> = edge
                            .reasons
                            .iter()
                            .map(|reason| self.reason(reason))
                            .collect();
                        format!(
                            "{} ({})",
                            self.line(block.nodes[edge.node].span),
                            reasons.join(", ")
                        )
                    })
                    .collect();
                let _ = writeln!(out, "{detail}after: {}", edges.join(", "));
            }
            if node.may_exit {
                let _ = writeln!(out, "{detail}may leave early");
            }
            // A nested block of pure statements that wait for nothing adds
            // nothing to read.
            for (label, child) in node
                .children
                .iter()
                .filter(|(_, child)| !child.is_trivial())
            {
                let _ = writeln!(out, "{detail}{}:", self.label(*label));
                self.block(child, detail.len() + 2, out);
            }
        }
    }

    fn line(&self, span: Span) -> usize {
        self.source.line_column(span.start).0
    }

    /// The statement's first line, with ` …` when it goes on.
    fn text(&self, span: Span) -> String {
        let text = self.source.slice(span);
        match text.split_once('\n') {
            Some((first, _)) => format!("{} …", without_comment(first).trim_end()),
            None => text.to_string(),
        }
    }

    fn label(&self, label: Label) -> String {
        match label {
            Label::Then => "then".to_string(),
            Label::ElseIfThen => "else if".to_string(),
            Label::Else => "else".to_string(),
            Label::WhenPresent => "when present".to_string(),
            Label::Otherwise => "otherwise".to_string(),
            Label::Arm(span) => format!("arm {}", self.source.slice(span)),
            Label::Body => "body".to_string(),
            Label::LazyBody => "body, run when consumed".to_string(),
            Label::Block => "block".to_string(),
        }
    }

    fn reason(&self, reason: &Reason) -> String {
        match reason {
            Reason::Data(name) => name.clone(),
            Reason::Target(target) => self.target(target),
            Reason::MaybeTarget(target) => format!("maybe {}", self.target(target)),
        }
    }

    fn targets(&self, targets: &Targets) -> String {
        if targets.is_empty() {
            return "none".to_string();
        }
        targets
            .iter()
            .map(|target| self.target(target))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn target(&self, target: &Target) -> String {
        match target {
            Target::Console => "console".to_string(),
            Target::File(path) => match path {
                FilePath::Literal(path) => format!("file {path:?}"),
                FilePath::Parameter(index) => format!("file <{}>", self.parameter(*index)),
                FilePath::Local(name) => format!("file <{name}>"),
                FilePath::Computed => "file <computed>".to_string(),
            },
            Target::Argument(index) => format!("effects of <{}>", self.parameter(*index)),
            Target::Any => "any target".to_string(),
        }
    }

    fn parameter(&self, index: usize) -> &str {
        self.parameters.get(index).map_or("?", String::as_str)
    }
}

/// A line without its `//` comment, if any.
fn without_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    let mut previous_slash = false;
    for (index, character) in line.char_indices() {
        if in_string {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '/' if previous_slash => return &line[..index - 1],
            _ => {}
        }
        previous_slash = character == '/';
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_comments() {
        assert_eq!(without_comment("for x in y {  // loop"), "for x in y {  ");
        assert_eq!(
            without_comment("print(\"a // b\") {"),
            "print(\"a // b\") {"
        );
        assert_eq!(without_comment("x = 1 / 2"), "x = 1 / 2");
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize_path("a.txt"), "a.txt");
        assert_eq!(normalize_path("./a.txt"), "a.txt");
        assert_eq!(normalize_path("out/../a.txt"), "a.txt");
        assert_eq!(normalize_path("out//logs/./x.log"), "out/logs/x.log");
        assert_eq!(normalize_path("../a.txt"), "../a.txt");
        assert_eq!(normalize_path("/tmp/../a"), "/a");
        assert_eq!(normalize_path("/.."), "/");
        assert_eq!(normalize_path("."), ".");
        assert_eq!(normalize_path("a/.."), ".");
    }

    #[test]
    fn compares_targets() {
        let file = |path: &str| Target::File(FilePath::Literal(path.to_string()));
        assert_eq!(overlap(&Target::Console, &Target::Console), Overlap::Same);
        assert_eq!(overlap(&Target::Console, &file("a")), Overlap::Different);
        assert_eq!(overlap(&file("a"), &file("a")), Overlap::Same);
        assert_eq!(overlap(&file("a"), &file("b")), Overlap::Different);
        assert_eq!(overlap(&file("a"), &file("/home/a")), Overlap::Maybe);
        assert_eq!(overlap(&file("/a"), &file("/b")), Overlap::Different);
        let parameter = Target::File(FilePath::Parameter(0));
        assert_eq!(overlap(&parameter, &parameter), Overlap::Same);
        assert_eq!(overlap(&parameter, &file("a")), Overlap::Maybe);
        assert_eq!(
            overlap(&parameter, &Target::File(FilePath::Parameter(1))),
            Overlap::Maybe
        );
        assert_eq!(overlap(&Target::Any, &Target::Console), Overlap::Maybe);
        assert_eq!(overlap(&Target::Argument(0), &file("a")), Overlap::Maybe);
        let computed = Target::File(FilePath::Computed);
        assert_eq!(overlap(&computed, &computed), Overlap::Maybe);
    }
}
