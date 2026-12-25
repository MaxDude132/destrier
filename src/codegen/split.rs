//! Splitting statements into parts that can run on the thread pool.
//!
//! The thread pool runs the *statements* of a block apart (see
//! [`super::parallel`]), so `fibonacci(n - 1) + fibonacci(n - 2)`, one
//! statement, always ran in order. Before code generation, this pass gives
//! the calls of such a statement statements of their own, as if they had
//! been written
//!
//! ```text
//! #part1 = fibonacci(n - 1)
//! #part2 = fibonacci(n - 2)
//! #part1 + #part2
//! ```
//!
//! and the usual machinery takes over: the dependency graph sees two
//! independent statements, the block becomes a candidate for the pool, and
//! the run-time block profile still runs it in order when the parts turn
//! out to be too small to be worth a task.
//!
//! Nothing a program can observe changes, because a call is only moved out
//! when:
//!
//! - the dependency graph found that it acts on no target and gives back
//!   nothing that acts on one later, in every copy of its function
//!   ([`crate::graph::ProgramGraph::pure_calls`]), so moving it before the
//!   rest of the statement cannot reorder effects;
//! - nothing inside it leaves the function (`?`, `!`, `return`, `fail`,
//!   `panic`), and no earlier part of the statement may leave it: a call
//!   that would not have run because of an early exit is never started;
//! - it always runs when the statement runs: calls in a branch, in the right
//!   side of `and`, `or` and `??`, in a match arm or a loop stay where they
//!   are (the blocks of branches and loops are split on their own);
//! - it does real work: it calls a function of the program, a function
//!   value, or a library method that is not one of the cheap ones
//!   (`length`, `to_string`, ...). Additions and field reads stay in place,
//!   and so do calls of small leaf functions ([`Splitter::small`]): a
//!   function with no loop, no recursion, no call of a function value or of
//!   a costly library method, and a short body, counting the bodies of the
//!   functions it calls. Such a call takes far less than handing it to
//!   another thread, and a function that splits one gets a second copy that
//!   is entered whenever a thread is idle, and whose objects cannot stay on
//!   the stack (they go through the block's frame);
//! - the statement has at least two such calls, so that they can overlap.
//!
//! Statements inside `atomic` blocks are left alone: those run in order.
//!
//! A block of a recursive function that already has its calls apart
//! (`left = tree(n - 1)`, `right = tree(n - 1)`, `left + right`) is given
//! the same choice ([`Splitter::gate_block`]): the block, or its statements
//! one after the other.

use crate::checker::Checked;
use crate::graph::ProgramGraph;
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::Type;
use std::cell::RefCell;

/// The name of the condition of a split statement, which code generation
/// turns into a call of `destrier_split_wanted`. Not a name a program can
/// write.
pub const GATE: &str = "split#wanted";

/// The most expressions a small leaf function may hold, counting those of
/// the functions it calls (see [`Splitter::small`]). Without a loop or a
/// recursion, that many run in well under a microsecond, while handing a
/// call to another thread costs several, and the pool only takes a block
/// whose parts could overlap for 20 microseconds or more.
const SMALL_LEAF: usize = 300;

/// A program with statements split.
pub struct Split {
    pub program: Program,
    /// The checked information, extended for the new expressions.
    pub checked: Checked,
    /// The span of each gate's condition, and that of the block it guards.
    pub gates: HashMap<Span, Span>,
    /// The blocks whose statements run in order: the other copy of a gated
    /// block (see [`Splitter::gate_block`]).
    pub in_order: HashSet<Span>,
}

/// The program with its statements split, and the checked information
/// extended for the new names; `None` when nothing was split.
pub fn split(program: &Program, checked: &Checked, graph: &ProgramGraph) -> Option<Split> {
    if std::env::var("DESTRIER_SPLIT").is_ok_and(|value| value == "0") {
        return None;
    }
    let mut classes = HashSet::default();
    let mut bodies = HashMap::default();
    for item in &program.items {
        match item {
            Item::Class(class) => {
                classes.insert(class.name.name.clone());
                for method in &class.methods {
                    bodies.insert(
                        format!("{}.{}", class.name.name, method.name.name),
                        &method.body,
                    );
                }
            }
            Item::Function(function) => {
                bodies.insert(function.name.name.clone(), &function.body);
            }
            _ => {}
        }
    }
    let mut splitter = Splitter {
        pure: &graph.pure_calls,
        bodies,
        sizes: RefCell::new(HashMap::default()),
        class_types: &checked.types,
        types: HashMap::default(),
        classes,
        next_span: 1 << 44,
        next_name: 0,
        changed: false,
        gates: HashMap::default(),
        in_order: HashSet::default(),
        current: String::new(),
        expression_types: &checked.expression_types,
    };
    let mut program = program.clone();
    let mut items = Vec::new();
    for item in std::mem::take(&mut program.items) {
        match item {
            // Parts of a top-level statement go just before it.
            Item::Statement(statement) => {
                splitter.current.clear();
                let mut statements = vec![statement];
                splitter.statements(&mut statements);
                items.extend(statements.into_iter().map(Item::Statement));
            }
            Item::Function(mut function) => {
                if !kept_whole(&function.name.name) {
                    splitter.current = function.name.name.clone();
                    splitter.block(&mut function.body);
                }
                items.push(Item::Function(function));
            }
            Item::Class(mut class) => {
                let interface = crate::modules::is_interface_name(&class.name.name);
                for method in &mut class.methods {
                    if !interface && !written_by_the_compiler(&method.name.name) {
                        splitter.current = format!("{}.{}", class.name.name, method.name.name);
                        splitter.block(&mut method.body);
                    }
                }
                items.push(Item::Class(class));
            }
            other => items.push(other),
        }
    }
    program.items = items;
    if !splitter.changed {
        return None;
    }
    let mut checked = checked.clone();
    checked.expression_types.extend(splitter.types);
    Some(Split {
        program,
        checked,
        gates: splitter.gates,
        in_order: splitter.in_order,
    })
}

/// Whether a function's statements are never split: those of the functions
/// the compiler writes, and of the library modules that draw an interface
/// ([`crate::modules::is_interface_name`]), which work on one widget at a
/// time, in steps too short for another thread.
fn kept_whole(name: &str) -> bool {
    written_by_the_compiler(name) || crate::modules::is_interface_name(name)
}

/// Whether a function or method is one the compiler writes (its name has
/// a `#`: the database's queries and migrations, the admin's handlers).
/// Their statements build SQL text and parameters around one call of the
/// database: parts far too small for another thread, and a function with a
/// split statement is compiled twice (see `lower_function_body_with`), which
/// for the code written for each table cost more to build than it could win.
fn written_by_the_compiler(name: &str) -> bool {
    name.contains('#')
}

struct Splitter<'a> {
    pure: &'a HashSet<Span>,
    /// The body of each function of the program by its name, and of each
    /// method by `Class.method`.
    bodies: HashMap<String, &'a Block>,
    /// The size of each function found small so far, `None` for the others
    /// (and for those being measured, so that a recursion is never small).
    sizes: RefCell<HashMap<String, Option<usize>>>,
    class_types: &'a crate::types::Types,
    expression_types: &'a HashMap<Span, Type>,
    /// Types of the expressions made here, by their (new) span.
    types: HashMap<Span, Type>,
    classes: HashSet<String>,
    next_span: usize,
    next_name: usize,
    changed: bool,
    /// The condition of each gate, and the block of parts it guards.
    gates: HashMap<Span, Span>,
    /// See [`Split::in_order`].
    in_order: HashSet<Span>,
    /// The function whose body is looked at, as named in `bodies`; empty
    /// for the statements of the script.
    current: String,
}

impl Splitter<'_> {
    fn fresh_span(&mut self) -> Span {
        let span = Span {
            start: self.next_span,
            end: self.next_span,
        };
        self.next_span += 1;
        span
    }

    fn block(&mut self, block: &mut Block) {
        // The copies made of a block below: one runs in order, and the other
        // was looked at already.
        if self.in_order.contains(&block.span) {
            return;
        }
        if !self.gates.values().any(|gated| *gated == block.span) {
            self.gate_block(block);
        }
        self.statements(&mut block.statements);
    }

    /// Turns the statements of a block into
    /// `if split#wanted() { statements } else { statements }` when two or
    /// more of them call the function they are in and do not wait for each
    /// other. The second copy runs in order, as plain code: a recursion's
    /// block costs a call of the runtime, which finds each time that the
    /// work is too small, and that was most of the time of a recursion with
    /// a short body.
    fn gate_block(&mut self, block: &mut Block) {
        if self.current.is_empty() || block.statements.len() < 2 {
            return;
        }
        // The names each statement waits for, with those these wait for.
        let mut waits: HashMap<&str, HashSet<String>> = HashMap::default();
        let mut recursive: Vec<(HashSet<String>, Option<&str>)> = Vec::new();
        for statement in &block.statements {
            let (name, expression) = match statement {
                Statement::Binding { name, value, .. } => (Some(name.name.as_str()), value),
                Statement::Expression(expression) => (None, expression),
                Statement::Function(_) => return,
            };
            if has_blocks(expression) || !stays(expression) {
                return;
            }
            let mut pure = true;
            let mut calls_itself = false;
            let mut before = HashSet::default();
            super::parallel::visit(expression, &mut |inner| match &inner.kind {
                ExpressionKind::Call { .. } => {
                    pure &= self.pure.contains(&inner.span);
                    calls_itself |= self.callee_of(inner).as_deref() == Some(&self.current);
                }
                ExpressionKind::Name(used) => {
                    if let Some(further) = waits.get(used.as_str()) {
                        before.insert(used.clone());
                        before.extend(further.iter().cloned());
                    }
                }
                _ => {}
            });
            if !pure {
                return;
            }
            if calls_itself {
                recursive.push((before.clone(), name));
            }
            if let Some(name) = name {
                waits.insert(name, before);
            }
        }
        let apart = recursive.iter().enumerate().any(|(index, (before, _))| {
            recursive[..index]
                .iter()
                .any(|(_, name)| name.is_some_and(|name| !before.contains(name)))
        });
        if !apart {
            return;
        }
        let ty = match block.statements.last() {
            Some(Statement::Expression(last)) => match self.type_of(last.span) {
                Some(Type::Never) | None => return,
                Some(ty) => ty,
            },
            _ => Type::Unit,
        };
        self.changed = true;
        let statements = std::mem::take(&mut block.statements);
        let chosen = self.either(statements.clone(), statements, ty);
        block.statements.push(Statement::Expression(chosen));
    }

    /// `if split#wanted() { parts } else { plain }`, of type `ty`.
    fn either(&mut self, parts: Vec<Statement>, plain: Vec<Statement>, ty: Type) -> Expression {
        let condition = self.fresh_span();
        self.types.insert(condition, Type::Bool);
        let then_span = self.fresh_span();
        let else_span = self.fresh_span();
        let else_block = self.fresh_span();
        self.types.insert(else_span, ty.clone());
        let if_span = self.fresh_span();
        self.types.insert(if_span, ty);
        self.gates.insert(condition, then_span);
        self.in_order.insert(else_block);
        Expression {
            kind: ExpressionKind::If {
                condition: Box::new(Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(Expression {
                            kind: ExpressionKind::Name(GATE.to_string()),
                            span: condition,
                        }),
                        arguments: Vec::new(),
                    },
                    span: condition,
                }),
                then_block: Block {
                    statements: parts,
                    span: then_span,
                },
                else_branch: Some(Box::new(Expression {
                    kind: ExpressionKind::Block(Block {
                        statements: plain,
                        span: else_block,
                    }),
                    span: else_span,
                })),
            },
            span: if_span,
        }
    }

    fn statements(&mut self, statements: &mut [Statement]) {
        for statement in statements {
            self.nested(statement);
            let expression = match statement {
                Statement::Binding { value, .. } => value,
                Statement::Expression(expression) => expression,
                Statement::Function(_) => continue,
            };
            self.gate(expression);
        }
    }

    /// Splits the blocks inside a statement: branches, arms, loop bodies.
    fn nested(&mut self, statement: &mut Statement) {
        match statement {
            Statement::Binding { value, .. } => self.nested_expression(value),
            Statement::Expression(expression) => self.nested_expression(expression),
            Statement::Function(_) => {}
        }
    }

    fn nested_expression(&mut self, expression: &mut Expression) {
        match &mut expression.kind {
            ExpressionKind::Atomic(_) => {}
            ExpressionKind::Block(block) => self.block(block),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.nested_expression(condition);
                self.block(then_block);
                if let Some(other) = else_branch {
                    self.nested_expression(other);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.nested_expression(subject);
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.nested_expression(guard);
                    }
                    self.arm_body(&mut arm.body);
                }
            }
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.nested_expression(subject);
                self.block(then_block);
                if let Some(block) = else_block {
                    self.block(block);
                }
            }
            ExpressionKind::For { iterable, body, .. } => {
                self.nested_expression(iterable);
                self.block(body);
            }
            ExpressionKind::With { bindings, body } => {
                for binding in bindings {
                    self.nested_expression(&mut binding.value);
                }
                self.block(body);
            }
            _ => for_each_child(expression, &mut |child| self.nested_expression(child)),
        }
    }

    /// A match arm whose body is a single expression is split like a
    /// statement.
    fn arm_body(&mut self, body: &mut Expression) {
        if let ExpressionKind::Block(block) = &mut body.kind {
            self.block(block);
            return;
        }
        self.nested_expression(body);
        self.gate(body);
    }

    fn type_of(&self, span: Span) -> Option<Type> {
        self.types
            .get(&span)
            .or_else(|| self.expression_types.get(&span))
            .cloned()
    }

    /// Turns the expression of a statement into
    /// `if split#wanted() { parts...; rest } else { expression }` when it has
    /// two calls or more worth running apart. The first branch is a block of
    /// its own, which the dependency graph and the pool handle like any
    /// other; the second is the statement as written, which runs when the
    /// pool has no idle thread or the block's profile says the parts are too
    /// small (see `destrier_split_wanted` in the runtime).
    fn gate(&mut self, expression: &mut Expression) {
        if has_blocks(expression) {
            return;
        }
        let Some(ty) = self.type_of(expression.span) else {
            return;
        };
        if matches!(ty, Type::Never) {
            return;
        }
        let mut found = Vec::new();
        let mut exited = false;
        self.find(expression, true, &mut exited, &mut found);
        if found.len() < 2 {
            return;
        }
        self.changed = true;
        let original = expression.clone();
        let mut rest = expression.clone();
        let mut parts = Vec::new();
        let mut index = 0;
        self.take(&mut rest, true, &found, &mut index, &mut parts);
        // The parts may split in turn (`f(g(a), g(b)) + f(c)`).
        self.statements(&mut parts);
        parts.push(Statement::Expression(rest));
        *expression = self.either(parts, vec![Statement::Expression(original)], ty);
    }

    /// Collects, in evaluation order, the spans of the calls to take out.
    fn find(&self, expression: &Expression, root: bool, exited: &mut bool, found: &mut Vec<Span>) {
        if *exited {
            return;
        }
        if !root && self.worth_a_part(expression) {
            found.push(expression.span);
            return;
        }
        match &expression.kind {
            ExpressionKind::Unary { operand, .. } => self.find(operand, false, exited, found),
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                self.find(left, false, exited, found);
                match operator {
                    // The right side of these runs only sometimes.
                    BinaryOperator::And | BinaryOperator::Or | BinaryOperator::Default => {}
                    // A divisor kept off zero (`parts.maximum(1)`) stays
                    // where it is, as the division cannot fail because of
                    // how it is written; what it is worked out from may go.
                    BinaryOperator::Divide | BinaryOperator::Remainder => {
                        let divisor = right
                            .kept_off_zero()
                            .filter(|value| self.type_of(value.span) == Some(Type::Int))
                            .unwrap_or(right);
                        self.find(divisor, false, exited, found);
                    }
                    _ => self.find(right, false, exited, found),
                }
            }
            ExpressionKind::Call { callee, arguments } => {
                if let ExpressionKind::Field { object, .. } = &callee.kind {
                    self.find(object, false, exited, found);
                }
                for argument in arguments {
                    self.find(&argument.value, false, exited, found);
                }
            }
            ExpressionKind::Field { object, .. } => self.find(object, false, exited, found),
            ExpressionKind::Index { object, index } => {
                self.find(object, false, exited, found);
                self.find(index, false, exited, found);
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.find(item, false, exited, found);
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.find(inner, false, exited, found);
                    }
                }
            }
            ExpressionKind::PassUp(inner, _) => {
                self.find(inner, false, exited, found);
                *exited = true;
            }
            ExpressionKind::Return(Some(inner)) | ExpressionKind::Fail(inner) => {
                self.find(inner, false, exited, found);
                *exited = true;
            }
            ExpressionKind::Is { value, .. } => self.find(value, false, exited, found),
            // Only the part that always runs: the branches are blocks of
            // their own, or run only sometimes.
            ExpressionKind::If { condition, .. } => {
                self.find(condition, false, exited, found);
                *exited = true;
            }
            ExpressionKind::Match { subject, .. }
            | ExpressionKind::Choose { subject, .. }
            | ExpressionKind::Presence { subject, .. } => {
                self.find(subject, false, exited, found);
                *exited = true;
            }
            // Anything else may leave, loop, or bind names: stop here.
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::Name(_)
            | ExpressionKind::SelfValue
            | ExpressionKind::TypeApplied { .. }
            | ExpressionKind::Partial { .. } => {}
            _ => *exited = true,
        }
    }

    /// Whether a call does real work, has no effects, and cannot leave.
    fn worth_a_part(&self, expression: &Expression) -> bool {
        let ExpressionKind::Call { callee, .. } = &expression.kind else {
            return false;
        };
        if !self.pure.contains(&expression.span) {
            return false;
        }
        match self.type_of(expression.span) {
            None
            | Some(Type::Generator(_))
            | Some(Type::Unit)
            | Some(Type::Function(_))
            | Some(Type::Parameter(_)) => return false,
            Some(Type::Never) => return false,
            Some(_) => {}
        }
        let work = match &callee.kind {
            ExpressionKind::Name(name) => {
                let built_in = crate::modules::built_in_function(name).is_some();
                if self.classes.contains(name) || built_in {
                    false
                } else {
                    // A function of the program, or a function value.
                    self.call_size(expression).is_none()
                }
            }
            ExpressionKind::Field { field, .. } => {
                !cheap_method(&field.name) && self.call_size(expression).is_none()
            }
            _ => false,
        };
        work && stays(expression)
    }

    /// The function or method a call runs, by its key in `bodies`: `None`
    /// for a function value, a library method, or anything not found.
    fn callee_of(&self, call: &Expression) -> Option<String> {
        let ExpressionKind::Call { callee, .. } = &call.kind else {
            return None;
        };
        match &callee.kind {
            ExpressionKind::Name(name) => self.bodies.contains_key(name).then(|| name.clone()),
            ExpressionKind::Field { object, field } => {
                let owner = match self.type_of(object.span)? {
                    Type::Class(id) => {
                        let class = &self.class_types.classes[id];
                        let id = class
                            .instance_of
                            .as_ref()
                            .map_or(id, |(template, _)| *template);
                        self.class_types.classes[id].name.clone()
                    }
                    Type::Enum(id) => {
                        let enumeration = &self.class_types.enums[id];
                        let id = enumeration
                            .instance_of
                            .as_ref()
                            .map_or(id, |(template, _)| *template);
                        self.class_types.enums[id].name.clone()
                    }
                    _ => return None,
                };
                let key = format!("{owner}.{}", field.name);
                self.bodies.contains_key(&key).then_some(key)
            }
            _ => None,
        }
    }

    /// How many expressions a call runs when it calls a small leaf
    /// function, counting the bodies it calls in turn; `None` when it may
    /// run long: a loop, a recursion, a function value or a library method
    /// that is not a cheap one, or more than [`SMALL_LEAF`] expressions.
    fn call_size(&self, call: &Expression) -> Option<usize> {
        let name = self.callee_of(call)?;
        if let Some(size) = self.sizes.borrow().get(&name) {
            return *size;
        }
        // Being measured: a recursion, never small.
        self.sizes.borrow_mut().insert(name.clone(), None);
        let body = self.bodies[&name];
        let mut size = Some(0usize);
        for statement in &body.statements {
            let expression = match statement {
                Statement::Binding { value, .. } => value,
                Statement::Expression(expression) => expression,
                // Lifted out of the body before this pass.
                Statement::Function(_) => continue,
            };
            super::parallel::visit(expression, &mut |inner| {
                let Some(total) = size else {
                    return;
                };
                let cost = match &inner.kind {
                    ExpressionKind::For { .. }
                    | ExpressionKind::Atomic(_)
                    | ExpressionKind::With { .. }
                    | ExpressionKind::Foreign(_)
                    | ExpressionKind::Spread(_) => None,
                    ExpressionKind::Call { callee, .. } => match &callee.kind {
                        ExpressionKind::Name(name) if self.classes.contains(name) => Some(1),
                        ExpressionKind::Name(_) => self.call_size(inner),
                        ExpressionKind::Field { field, .. } => match self.callee_of(inner) {
                            Some(_) => self.call_size(inner),
                            None if cheap_method(&field.name) => Some(1),
                            None => None,
                        },
                        _ => None,
                    },
                    _ => Some(1),
                };
                size = cost
                    .map(|cost| total + cost)
                    .filter(|total| *total <= SMALL_LEAF);
            });
        }
        self.sizes.borrow_mut().insert(name, size);
        size
    }

    /// Replaces the found calls by names, in the same order as [`Self::find`].
    fn take(
        &mut self,
        expression: &mut Expression,
        root: bool,
        found: &[Span],
        index: &mut usize,
        parts: &mut Vec<Statement>,
    ) {
        if *index >= found.len() {
            return;
        }
        if !root && expression.span == found[*index] {
            *index += 1;
            self.next_name += 1;
            // (Not `part#1`: a program's own `part` with a default argument
            // left out is called so, see `defaults.rs`.)
            let name = format!("#part{}", self.next_name);
            let span = self.fresh_span();
            if let Some(ty) = self.type_of(expression.span) {
                self.types.insert(span, ty);
            }
            let call = std::mem::replace(
                expression,
                Expression {
                    kind: ExpressionKind::Name(name.clone()),
                    span,
                },
            );
            let name_span = self.fresh_span();
            parts.push(Statement::Binding {
                name: Identifier {
                    name,
                    span: name_span,
                },
                type_expression: None,
                span: call.span,
                value: call,
            });
            return;
        }
        for_each_child(expression, &mut |child| {
            self.take(child, false, found, index, parts)
        });
    }
}

/// The library methods too cheap to be worth a task (as in
/// [`super::Generator::does_work`]).
fn cheap_method(name: &str) -> bool {
    matches!(
        name,
        "to_string"
            | "to_int"
            | "to_float"
            | "length"
            | "is_empty"
            | "get"
            | "with"
            | "first"
            | "last"
            | "absolute"
            | "square_root"
            | "sine"
            | "cosine"
            | "tangent"
            | "arc_sine"
            | "arc_cosine"
            | "arc_tangent"
            | "exponential"
            | "log"
            | "log10"
            | "floor"
            | "ceiling"
            | "round"
            | "power"
            | "starts_with"
            | "ends_with"
    )
}

/// Whether a function body has a split statement.
pub fn has_gate(body: &Block) -> bool {
    let mut found = false;
    for statement in &body.statements {
        let expression = match statement {
            Statement::Binding { value, .. } => value,
            Statement::Expression(expression) => expression,
            Statement::Function(_) => continue,
        };
        super::parallel::visit(expression, &mut |inner| {
            if let ExpressionKind::Name(name) = &inner.kind
                && name == GATE
            {
                found = true;
            }
        });
    }
    found
}

/// True when the expression holds a block, a branch or a loop: those keep
/// their statements apart, and are split on their own.
fn has_blocks(expression: &Expression) -> bool {
    let mut found = false;
    super::parallel::visit(expression, &mut |inner| {
        if matches!(
            inner.kind,
            ExpressionKind::If { .. }
                | ExpressionKind::Match { .. }
                | ExpressionKind::Presence { .. }
                | ExpressionKind::For { .. }
                | ExpressionKind::Block(_)
                | ExpressionKind::Atomic(_)
                | ExpressionKind::With { .. }
        ) {
            found = true;
        }
    });
    found
}

/// True when nothing inside the expression can leave the function, panic,
/// or bind a name.
fn stays(expression: &Expression) -> bool {
    let mut stays = true;
    super::parallel::visit(expression, &mut |inner| match &inner.kind {
        ExpressionKind::PassUp(..)
        | ExpressionKind::Return(_)
        | ExpressionKind::Fail(_)
        | ExpressionKind::Is { .. }
        | ExpressionKind::Match { .. }
        | ExpressionKind::Presence { .. }
        | ExpressionKind::For { .. }
        | ExpressionKind::Block(_)
        | ExpressionKind::Atomic(_)
        | ExpressionKind::With { .. }
        | ExpressionKind::Spread(_) => stays = false,
        ExpressionKind::Name(name) if name == "panic" || name == "exit" => stays = false,
        _ => {}
    });
    stays
}

/// Calls `f` on each direct sub-expression, in evaluation order. Blocks
/// count as no sub-expression.
fn for_each_child(expression: &mut Expression, f: &mut dyn FnMut(&mut Expression)) {
    match &mut expression.kind {
        ExpressionKind::Unary { operand, .. } => f(operand),
        ExpressionKind::Binary { left, right, .. } => {
            f(left);
            f(right);
        }
        ExpressionKind::Call { callee, arguments } => {
            f(callee);
            for argument in arguments {
                f(&mut argument.value);
            }
        }
        ExpressionKind::Field { object, .. } => f(object),
        ExpressionKind::Index { object, index } => {
            f(object);
            f(index);
        }
        ExpressionKind::List(items) => items.iter_mut().for_each(f),
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    f(inner);
                }
            }
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => f(inner),
        ExpressionKind::Return(Some(inner)) => f(inner),
        ExpressionKind::Is { value, .. } => f(value),
        ExpressionKind::If {
            condition,
            else_branch,
            ..
        } => {
            f(condition);
            if let Some(other) = else_branch {
                f(other);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            f(subject);
            for arm in arms {
                if let Some(guard) = &mut arm.guard {
                    f(guard);
                }
                f(&mut arm.body);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            f(subject);
            f(when_present);
            f(when_absent);
        }
        ExpressionKind::Presence { subject, .. } => f(subject),
        ExpressionKind::For { iterable, .. } => f(iterable),
        ExpressionKind::Partial { captured, .. } => captured.iter_mut().for_each(f),
        ExpressionKind::Foreign(call) => call.arguments.iter_mut().for_each(f),
        _ => {}
    }
}
