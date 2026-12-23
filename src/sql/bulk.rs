//! Loops that only add rows: `for name in names { User.create(name)! }`.
//!
//! One insert per row costs a trip to the database for each. A loop whose
//! body does nothing but add a row, made from values worked out without
//! effects, is written as one call instead (by [`super::fetch`]):
//! `User.create_all#(for name in names { User.row_text#(name) }.to_list(), 0)!`,
//! which sends many rows per statement. Should a statement of many rows
//! fail, its rows are added one by one, so that the rows before the failing
//! one are there and the failure is the row's own: what the loop does.

use super::schema::Schema;
use super::{call, field};
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;

/// Marks the loops of `program` that only add rows
/// ([`Program::bulk_loops`]). Gives the tables (database, table) that need
/// the functions for it. The type checker then tells which go over values
/// that are all there (see [`together`]): the rows a socket's messages add
/// cannot wait for the last one.
pub fn mark(program: &mut Program, schemas: &[Schema]) -> HashSet<(usize, usize)> {
    let mut finder = Finder {
        schemas,
        loops: Vec::new(),
    };
    for item in &mut program.items {
        match item {
            Item::Function(function) => finder.function(function),
            Item::Class(class) => {
                for method in &mut class.methods {
                    finder.function(method);
                }
            }
            Item::Statement(statement) => finder.statement(statement, false),
            _ => {}
        }
    }
    let loops = finder.loops;
    if loops.is_empty() {
        return HashSet::default();
    }
    let quiet = Quiet::of(program);
    let mut found = HashSet::default();
    for (span, table, body) in loops {
        if quiet.loop_body(&body) {
            found.insert(table);
            program.bulk_loops.push(span);
        }
    }
    found
}

struct Finder<'a> {
    schemas: &'a [Schema],
    /// The loops that add a row at their end and whose value nothing reads:
    /// where, the table (database, table) and their body.
    loops: Vec<(Span, (usize, usize), Block)>,
}

impl Finder<'_> {
    /// The table a loop's body adds a row to at its end.
    fn created(&self, body: &Block) -> Option<(usize, usize)> {
        let Statement::Expression(last) = body.statements.last()? else {
            return None;
        };
        let ExpressionKind::PassUp(inner, PassUpOperator::Failure) = &last.kind else {
            return None;
        };
        let ExpressionKind::Call { callee, .. } = &inner.kind else {
            return None;
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return None;
        };
        let ExpressionKind::Name(name) = &object.kind else {
            return None;
        };
        if field.name != "create" {
            return None;
        }
        self.schemas
            .iter()
            .enumerate()
            .find_map(|(index, schema)| Some((index, schema.table(name)?)))
            .filter(|(schema, table)| {
                let table = &self.schemas[*schema].tables[*table];
                table.translated.is_empty() && table.columns.len() > 1
            })
    }

    fn function(&mut self, function: &Function) {
        let nothing = function.return_type.as_ref().is_none_or(gives_nothing);
        self.block(&function.body, !nothing);
    }

    /// `used`: whether the block's value is read.
    fn block(&mut self, block: &Block, used: bool) {
        let last = block.statements.len();
        for (index, statement) in block.statements.iter().enumerate() {
            self.statement(statement, used && index + 1 == last);
        }
    }

    fn statement(&mut self, statement: &Statement, used: bool) {
        match statement {
            Statement::Binding { value, .. } => self.expression(value, true),
            Statement::Expression(value) => self.expression(value, used),
            Statement::Function(function) => self.function(function),
        }
    }

    fn expression(&mut self, expression: &Expression, used: bool) {
        match &expression.kind {
            ExpressionKind::For { body, .. } => match self.created(body) {
                Some(table) if !used => self.loops.push((expression.span, table, body.clone())),
                _ => self.block(body, used),
            },
            ExpressionKind::PassUp(inner, _) => self.expression(inner, used),
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => self.block(block, used),
            ExpressionKind::With { body, .. } => self.block(body, used),
            ExpressionKind::If {
                then_block,
                else_branch,
                ..
            } => {
                self.block(then_block, used);
                if let Some(branch) = else_branch {
                    self.expression(branch, used);
                }
            }
            ExpressionKind::Presence {
                then_block,
                else_block,
                ..
            } => {
                self.block(then_block, used);
                if let Some(block) = else_block {
                    self.block(block, used);
                }
            }
            ExpressionKind::Match { arms, .. } => {
                for arm in arms {
                    self.expression(&arm.body, used);
                }
            }
            _ => {}
        }
    }
}

fn gives_nothing(ty: &TypeExpression) -> bool {
    match &ty.kind {
        TypeKind::Unit => true,
        TypeKind::Named { name, .. } => name.name == "Unit",
        TypeKind::Fallible { success, .. } => gives_nothing(success),
        _ => false,
    }
}

fn unit(span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Unit,
        span,
    }
}

/// Writes a marked loop as `Table.create_all#(for variable in iterable {
/// body }.to_list(), 0)!`, the body giving the row's values where it added
/// the row.
pub fn together(expression: &mut Expression) {
    let span = expression.span;
    let mut each = std::mem::replace(expression, unit(span));
    let mut table = unit(span);
    let mut passed = span;
    if let ExpressionKind::For { body, .. } = &mut each.kind
        && let Some(Statement::Expression(last)) = body.statements.last_mut()
    {
        passed = last.span;
        if let ExpressionKind::PassUp(inner, _) =
            std::mem::replace(&mut last.kind, ExpressionKind::Unit)
        {
            *last = *inner;
        }
        if let ExpressionKind::Call { callee, .. } = &mut last.kind
            && let ExpressionKind::Field { object, field } = &mut callee.kind
        {
            table = (**object).clone();
            field.name = "row_text#".to_string();
        }
    }
    let rows = call(field(each, "to_list", span), Vec::new(), span);
    let first = Expression {
        kind: ExpressionKind::Integer(0),
        span,
    };
    let all = call(field(table, "create_all#", span), vec![rows, first], span);
    *expression = Expression {
        kind: ExpressionKind::PassUp(Box::new(all), PassUpOperator::Failure),
        span: passed,
    };
}

/// The functions and methods of a program that do nothing but work out a
/// value, by name: a name is only here when everything with it does.
struct Quiet {
    /// Every function and method of the program.
    known: HashSet<String>,
    quiet: HashSet<String>,
}

impl Quiet {
    fn of(program: &Program) -> Quiet {
        let mut bodies: HashMap<&str, Vec<&Function>> = HashMap::default();
        for item in &program.items {
            match item {
                Item::Function(function) => {
                    bodies
                        .entry(&function.name.name)
                        .or_default()
                        .push(function);
                }
                Item::Class(class) => {
                    for method in &class.methods {
                        bodies.entry(&method.name.name).or_default().push(method);
                    }
                }
                _ => {}
            }
        }
        let mut found = Quiet {
            known: bodies.keys().map(|name| name.to_string()).collect(),
            quiet: bodies.keys().map(|name| name.to_string()).collect(),
        };
        loop {
            let loud: Vec<String> = found
                .quiet
                .iter()
                .filter(|name| {
                    bodies[name.as_str()]
                        .iter()
                        .any(|function| !found.block(&function.body))
                })
                .cloned()
                .collect();
            if loud.is_empty() {
                return found;
            }
            for name in loud {
                found.quiet.remove(&name);
            }
        }
    }

    /// Whether a loop's body has no effect before its last statement adds
    /// the row, whose arguments have none either.
    fn loop_body(&self, body: &Block) -> bool {
        let Some((Statement::Expression(last), before)) = body.statements.split_last() else {
            return false;
        };
        let ExpressionKind::PassUp(inner, _) = &last.kind else {
            return false;
        };
        let ExpressionKind::Call { arguments, .. } = &inner.kind else {
            return false;
        };
        before.iter().all(|statement| match statement {
            Statement::Binding { value, .. } => self.expression(value),
            _ => false,
        }) && arguments
            .iter()
            .all(|argument| self.expression(&argument.value))
    }

    fn block(&self, block: &Block) -> bool {
        block.statements.iter().all(|statement| match statement {
            Statement::Binding { value, .. } => self.expression(value),
            Statement::Expression(value) => self.expression(value),
            Statement::Function(_) => false,
        })
    }

    /// A function or method named `name` that the program has not got is
    /// the language's own: its methods (`text.trim()`) only work out values,
    /// its functions may do anything (`print`).
    fn method(&self, name: &str) -> bool {
        !self.known.contains(name) || self.quiet.contains(name)
    }

    fn expression(&self, expression: &Expression) -> bool {
        match &expression.kind {
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::SelfValue => true,
            // A function given to another (`words.map(shout)`) is called.
            ExpressionKind::Name(name) => self.method(name),
            ExpressionKind::String(parts) => parts.iter().all(|part| match part {
                StringPart::Text(_) => true,
                StringPart::Interpolation(inner) => self.expression(inner),
            }),
            ExpressionKind::List(items) => items.iter().all(|item| self.expression(item)),
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. }
            | ExpressionKind::Index {
                object: left,
                index: right,
            } => self.expression(left) && self.expression(right),
            ExpressionKind::Spread(inner) => self.expression(inner),
            ExpressionKind::Field { object, .. } => self.expression(object),
            ExpressionKind::Call { callee, arguments } => {
                let callee = match &callee.kind {
                    // A class (`Point(1, 2)`), or a function of the program.
                    ExpressionKind::Name(name) => {
                        self.quiet.contains(name)
                            || (!self.known.contains(name)
                                && name
                                    .rsplit('.')
                                    .next()
                                    .and_then(|name| name.chars().next())
                                    .is_some_and(char::is_uppercase))
                    }
                    ExpressionKind::Field { object, field } => {
                        self.method(&field.name) && self.expression(object)
                    }
                    _ => false,
                };
                callee
                    && arguments
                        .iter()
                        .all(|argument| self.expression(&argument.value))
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => [subject, when_present, when_absent]
                .iter()
                .all(|part| self.expression(part)),
            ExpressionKind::Is { value, .. } => self.expression(value),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition)
                    && self.block(then_block)
                    && else_branch
                        .as_ref()
                        .is_none_or(|branch| self.expression(branch))
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject)
                    && arms.iter().all(|arm| {
                        arm.guard
                            .as_ref()
                            .is_none_or(|guard| self.expression(guard))
                            && self.expression(&arm.body)
                    })
            }
            ExpressionKind::Block(block) => self.block(block),
            // Passing a failure or an absence up leaves the loop: the rows
            // before it must be there. In a function it only ends it, but
            // nothing here tells the two apart.
            _ => false,
        }
    }
}
