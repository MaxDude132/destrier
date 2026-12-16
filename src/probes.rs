//! Probes: a small piece of code the compiler puts before each statement of
//! the program's own files, for `dst coverage` (a counter per line) and
//! `dst debug` (a call that stops the program at breakpoints and steps).
//!
//! A probe belongs to a line, not to a statement: two statements on one
//! line share it, and a line is "a line of code" when a statement or a
//! `match` arm starts on it. The table of lines comes from the syntax tree,
//! so the lines of a function the program never calls (and the compiler
//! never generates) are listed too, as lines that never ran.

use crate::source::SourceMap;
use crate::syntax::*;
use std::collections::HashMap;
use std::sync::OnceLock;

/// What the probes do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Count how many times each line runs.
    Coverage,
    /// Call the debugger before each line, and run in order.
    Debug,
}

static MODE: OnceLock<Mode> = OnceLock::new();

/// Sets the probes for every program this process compiles. Called once,
/// by `dst coverage`, `dst test --coverage` and `dst debug`.
pub fn set_mode(mode: Mode) {
    let _ = MODE.set(mode);
}

/// The probes asked for, if any.
pub fn mode() -> Option<Mode> {
    MODE.get().copied()
}

/// The text of the mode, for cache keys: a program with probes is not the
/// same program.
pub fn mode_key() -> &'static [u8] {
    match mode() {
        None => b"",
        Some(Mode::Coverage) => b"probes: coverage",
        Some(Mode::Debug) => b"probes: debug",
    }
}

/// Whether a file of the program is one of its own: not a library module
/// (`<library>/json.dst`) nor code the compiler wrote (`<defaults>`).
pub fn is_own_file(name: &str) -> bool {
    !name.starts_with('<')
}

/// Every line of code of the program's own files, numbered: the probe of a
/// line is its number here.
#[derive(Debug, Default)]
pub struct Lines {
    /// `(file index in the source map, line from 1)`, in file then line
    /// order.
    pub lines: Vec<(usize, usize)>,
    /// The function each line is in (`script` for the top-level
    /// statements, `Class.method` for methods), for the debugger's stack.
    pub functions: Vec<String>,
    index: HashMap<(usize, usize), usize>,
}

impl Lines {
    /// The lines of code of `program`'s own files.
    pub fn of(program: &Program, source: &SourceMap) -> Lines {
        let mut found = Found::default();
        for item in &program.items {
            item_positions(item, &mut found);
        }
        let mut named: Vec<((usize, usize), std::rc::Rc<str>)> = found
            .positions
            .into_iter()
            .filter_map(|(position, function)| Some((line_at(source, position)?, function)))
            .collect();
        // The first function seen on a line names it.
        named.sort_by_key(|(line, _)| *line);
        named.dedup_by_key(|(line, _)| *line);
        let lines: Vec<(usize, usize)> = named.iter().map(|(line, _)| *line).collect();
        let functions = named.iter().map(|(_, name)| name.to_string()).collect();
        let index = lines
            .iter()
            .enumerate()
            .map(|(number, line)| (*line, number))
            .collect();
        Lines {
            lines,
            functions,
            index,
        }
    }

    /// The probe of the line that `position` is on, when it is a line of code.
    pub fn probe_at(&self, source: &SourceMap, position: usize) -> Option<usize> {
        self.index.get(&line_at(source, position)?).copied()
    }

    /// The probe of a line of a file.
    pub fn probe_of(&self, file: usize, line: usize) -> Option<usize> {
        self.index.get(&(file, line)).copied()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// `(file index, line)` of a position in one of the program's own files.
fn line_at(source: &SourceMap, position: usize) -> Option<(usize, usize)> {
    let index = source
        .files
        .iter()
        .position(|file| position >= file.base && position <= file.base + file.text.len())?;
    let file = &source.files[index];
    if !is_own_file(&file.name) {
        return None;
    }
    let (line, _) = file.line_column(position);
    Some((index, line))
}

/// Positions where lines of code start, each with the function it is in.
#[derive(Default)]
struct Found {
    positions: Vec<(usize, std::rc::Rc<str>)>,
    function: std::rc::Rc<str>,
}

impl Found {
    fn push(&mut self, position: usize) {
        self.positions.push((position, self.function.clone()));
    }

    fn inside(&mut self, name: String, each: impl FnOnce(&mut Found)) {
        let outer = std::mem::replace(&mut self.function, name.into());
        each(self);
        self.function = outer;
    }
}

fn item_positions(item: &Item, found: &mut Found) {
    match item {
        Item::Function(function) => found.inside(function.name.name.clone(), |found| {
            block_positions(&function.body, found)
        }),
        Item::Class(class) => {
            for method in &class.methods {
                found.inside(
                    format!("{}.{}", class.name.name, method.name.name),
                    |found| block_positions(&method.body, found),
                );
            }
        }
        Item::Statement(statement) => found.inside("script".into(), |found| {
            statement_positions(statement, found)
        }),
        Item::Annotated(annotated) => item_positions(&annotated.item, found),
        _ => {}
    }
}

fn block_positions(block: &Block, found: &mut Found) {
    for statement in &block.statements {
        statement_positions(statement, found);
    }
}

fn statement_positions(statement: &Statement, found: &mut Found) {
    match statement {
        Statement::Binding { value, span, .. } => {
            found.push(span.start);
            expression_positions(value, found);
        }
        Statement::Expression(expression) => {
            found.push(expression.span.start);
            expression_positions(expression, found);
        }
        Statement::Function(function) => {
            let name = format!("{}.{}", found.function, function.name.name);
            found.inside(name, |found| block_positions(&function.body, found))
        }
    }
}

/// The statements inside an expression's blocks, and the arms of its
/// `match`es.
fn expression_positions(expression: &Expression, found: &mut Found) {
    match &expression.kind {
        ExpressionKind::Integer(_)
        | ExpressionKind::BigInteger(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit
        | ExpressionKind::Name(_)
        | ExpressionKind::SelfValue
        | ExpressionKind::TypeApplied { .. } => {}
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    expression_positions(inner, found);
                }
            }
        }
        // A C function's call: no blocks of its own.
        ExpressionKind::Foreign(call) => {
            for argument in &call.arguments {
                expression_positions(argument, found);
            }
        }
        ExpressionKind::List(items) => {
            for item in items {
                expression_positions(item, found);
            }
        }
        ExpressionKind::Unary { operand, .. } => expression_positions(operand, found),
        ExpressionKind::Binary { left, right, .. } => {
            expression_positions(left, found);
            expression_positions(right, found);
        }
        ExpressionKind::Call { callee, arguments } => {
            expression_positions(callee, found);
            for argument in arguments {
                expression_positions(&argument.value, found);
            }
        }
        ExpressionKind::Field { object, .. } => expression_positions(object, found),
        ExpressionKind::Index { object, index } => {
            expression_positions(object, found);
            expression_positions(index, found);
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => expression_positions(inner, found),
        ExpressionKind::Return(inner) => {
            if let Some(inner) = inner {
                expression_positions(inner, found);
            }
        }
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
            ..
        } => {
            expression_positions(subject, found);
            block_positions(then_block, found);
            if let Some(block) = else_block {
                block_positions(block, found);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            expression_positions(subject, found);
            expression_positions(when_present, found);
            expression_positions(when_absent, found);
        }
        ExpressionKind::Is { value, .. } => expression_positions(value, found),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            expression_positions(condition, found);
            block_positions(then_block, found);
            if let Some(branch) = else_branch {
                expression_positions(branch, found);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            expression_positions(subject, found);
            for arm in arms {
                if !matches!(arm.body.kind, ExpressionKind::Block(_)) {
                    found.push(arm.body.span.start);
                }
                expression_positions(&arm.body, found);
            }
        }
        ExpressionKind::For { iterable, body, .. } => {
            expression_positions(iterable, found);
            block_positions(body, found);
        }
        ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => {
            block_positions(block, found)
        }
        ExpressionKind::With { bindings, body } => {
            for binding in bindings {
                expression_positions(&binding.value, found);
            }
            block_positions(body, found);
        }
        ExpressionKind::Foreign(call) => {
            for argument in &call.arguments {
                expression_positions(argument, found);
            }
        }
        ExpressionKind::Partial { captured, .. } => {
            for item in captured {
                expression_positions(item, found);
            }
        }
    }
}
