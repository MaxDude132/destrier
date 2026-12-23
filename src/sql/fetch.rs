//! `order.user`: fetching the row a reference refers to.
//!
//! The checker types `order.user` as the generated method `fetch#user`
//! gives (`User ! SqlError`) and records where it was read
//! ([`Checked::fetches`]). This pass then writes the call out:
//! `order.fetch#user()`, one query per read.
//!
//! In a `for` loop over a list of rows, reading a reference of the loop's
//! row would run one query per row. Instead, the rows referred to are
//! fetched together before the loop, with one query
//! (`fetched#1 = Order.prefetch#user(orders)`), and the loop reads them from
//! there (`order.fetched#user(fetched#1)`). Rows fetched ahead are only used
//! while their table was not written since: after a write, each is fetched
//! again on its own, so the loop sees what it would have seen without the
//! fetching ahead.

use crate::checker::Checked;
use crate::diagnostic::Diagnostic;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashSet;
use crate::syntax::*;
use crate::types::Type;

/// Where the written code is shown to come from.
pub const GENERATED_FILE: &str = "<sql fetch>";

/// Writes out the reads of references the checker recorded. Gives the
/// errors for queries that would run once per row of a loop and that the
/// compiler cannot read for every row at once.
pub fn rewrite(
    program: &mut Program,
    sources: &mut SourceMap,
    checked: &Checked,
) -> Vec<Diagnostic> {
    let base = sources.end() + 1;
    let mut fetcher = Fetcher {
        checked,
        loops: Vec::new(),
        next: base,
        count: 0,
        errors: Vec::new(),
        writing: 0,
        batched: HashSet::default(),
        bulk: HashSet::from_iter(std::mem::take(&mut program.bulk_loops)),
    };
    let items = std::mem::take(&mut program.items);
    let mut written = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Item::Statement(statement) => {
                for statement in fetcher.statement(statement) {
                    written.push(Item::Statement(statement));
                }
            }
            Item::Function(mut function) => {
                fetcher.block(&mut function.body);
                written.push(Item::Function(function));
            }
            Item::Class(mut class) => {
                for method in &mut class.methods {
                    fetcher.block(&mut method.body);
                }
                written.push(Item::Class(class));
            }
            other => written.push(other),
        }
    }
    program.items = written;
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, " ".repeat(fetcher.next - base + 1)).at(base));
    fetcher.errors
}

/// A `for` loop over rows, while its body is rewritten.
struct Loop {
    variable: String,
    /// The class of the rows.
    class: String,
    /// The references read on the loop's row, with the name of the binding
    /// holding what was fetched ahead.
    fetched: Vec<(String, String)>,
    /// The loop's row and the names bound from it in the body.
    tainted: HashSet<String>,
    /// Whether the loop goes over a table's rows: a query reading them
    /// one by one is an error there.
    rows: bool,
    /// Whether it goes over Ints or Strings, which queries of its body may
    /// be read for at once.
    batches: bool,
    /// The name of the binding holding their batch, when one is.
    items: Option<String>,
}

struct Fetcher<'a> {
    checked: &'a Checked,
    loops: Vec<Loop>,
    /// The next unused position, for the spans of written code.
    next: usize,
    count: usize,
    errors: Vec<Diagnostic>,
    /// Inside the receiver of a statement that writes (`update`,
    /// `delete`, raw `execute`): writing once per row is no N+1.
    writing: usize,
    /// The names bound in loops to queries read for every row at once.
    batched: HashSet<String>,
    /// The loops that only add rows (`Program::bulk_loops`).
    bulk: HashSet<Span>,
}

/// The calls of generated code that read the rows of a query: the condition
/// methods and raw SQL (`Shop.query#3(...)`).
fn reads_rows(method: &str) -> bool {
    matches!(
        method,
        "filter#" | "exclude#" | "get#" | "order_by#" | "total#" | "values#"
    ) || method
        .strip_prefix("query#")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether the receiver chain of `callee` holds a query the compiler
/// already reads for every row at once (`filter_batched#`).
///
/// A total of the first rows of each (`limit`, `skip`) is not: the database
/// gives the totals of whole groups. Nor are the values of a column.
fn batched(callee: &Expression, bound: &HashSet<String>) -> bool {
    let mut current = callee;
    let mut whole = false;
    loop {
        match &current.kind {
            ExpressionKind::Name(name) => return bound.contains(name),
            ExpressionKind::Field { object, field } => {
                match field.name.as_str() {
                    "filter_batched#" => return true,
                    "values#" => return false,
                    "total#" => whole = true,
                    "limit" | "skip" if whole => return false,
                    _ => {}
                }
                current = object;
            }
            ExpressionKind::Call { callee, .. } => current = callee,
            ExpressionKind::PassUp(inner, _) => current = inner,
            _ => return false,
        }
    }
}

/// Whether `expression` reads one of `names`.
fn mentions(expression: &Expression, names: &HashSet<String>) -> bool {
    let any = |items: &[&Expression]| items.iter().any(|item| mentions(item, names));
    match &expression.kind {
        ExpressionKind::Name(name) => names.contains(name),
        ExpressionKind::Field { object, .. } => mentions(object, names),
        ExpressionKind::Call { callee, arguments } => {
            mentions(callee, names)
                || arguments
                    .iter()
                    .any(|argument| mentions(&argument.value, names))
        }
        ExpressionKind::List(items) => items.iter().any(|item| mentions(item, names)),
        ExpressionKind::Binary { left, right, .. } => any(&[left, right]),
        ExpressionKind::Unary { operand, .. } => mentions(operand, names),
        ExpressionKind::Index { object, index } => any(&[object, index]),
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => mentions(inner, names),
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => any(&[subject, when_present, when_absent]),
        ExpressionKind::String(parts) => parts.iter().any(|part| match part {
            StringPart::Interpolation(inner) => mentions(inner, names),
            StringPart::Text(_) => false,
        }),
        ExpressionKind::Is { value, .. } => mentions(value, names),
        _ => false,
    }
}

fn name(name: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Name(name.to_string()),
        span,
    }
}

impl Fetcher<'_> {
    fn span(&mut self) -> Span {
        let span = Span::at(self.next);
        self.next += 1;
        span
    }

    fn block(&mut self, block: &mut Block) {
        let statements = std::mem::take(&mut block.statements);
        for statement in statements {
            let written = self.statement(statement);
            block.statements.extend(written);
        }
    }

    /// The statement rewritten, after what must run before it.
    fn statement(&mut self, mut statement: Statement) -> Vec<Statement> {
        if let Statement::Binding { name, value, .. } = &statement {
            if !self.loops.is_empty() && batched(value, &self.batched) {
                self.batched.insert(name.name.clone());
            } else {
                self.batched.remove(&name.name);
            }
            for found in &mut self.loops {
                if mentions(value, &found.tainted) {
                    found.tainted.insert(name.name.clone());
                }
            }
        }
        let mut before = Vec::new();
        match &mut statement {
            Statement::Binding { value, .. } => self.maybe_loop(value, &mut before),
            Statement::Expression(expression) => self.maybe_loop(expression, &mut before),
            Statement::Function(function) => self.block(&mut function.body),
        }
        before.push(statement);
        before
    }

    /// A statement's value: a `for` loop (perhaps made a list at once)
    /// over rows gets their references fetched ahead.
    fn maybe_loop(&mut self, expression: &mut Expression, before: &mut Vec<Statement>) {
        let target = match &mut expression.kind {
            ExpressionKind::Call { callee, arguments }
                if arguments.is_empty()
                    && matches!(&callee.kind, ExpressionKind::Field { object, field }
                        if field.name == "to_list" && matches!(object.kind, ExpressionKind::For { .. })) =>
            {
                let ExpressionKind::Field { object, .. } = &mut callee.kind else {
                    unreachable!("just matched");
                };
                &mut **object
            }
            _ => expression,
        };
        let ExpressionKind::For {
            variable,
            iterable,
            body,
        } = &mut target.kind
        else {
            self.expression(target);
            return;
        };
        self.expression(iterable);
        // Only over values that are all there: a generator may never end.
        let whole = matches!(
            self.checked.expression_types.get(&iterable.span),
            Some(Type::List(_) | Type::Set(_) | Type::Map(..))
        ) || matches!(
            &iterable.kind,
            ExpressionKind::Binary {
                operator: BinaryOperator::RangeExclusive | BinaryOperator::RangeInclusive,
                ..
            }
        );
        if whole && self.bulk.contains(&target.span) {
            super::bulk::together(target);
            return;
        }
        let class = match self.checked.expression_types.get(&iterable.span) {
            Some(Type::List(item)) => match &**item {
                Type::Class(class) => Some((
                    self.checked.types.classes[*class].name.clone(),
                    self.checked.types.classes[*class]
                        .fields
                        .iter()
                        .any(|(name, _)| name == "batch#"),
                )),
                _ => None,
            },
            _ => None,
        };
        let items = match self.checked.expression_types.get(&iterable.span) {
            Some(Type::List(item)) => match &**item {
                Type::Int => Some("sql.batch_of_ints"),
                Type::String => Some("sql.batch_of_strings"),
                _ => None,
            },
            _ => None,
        };
        let (class, rows) = match (class, items) {
            (Some(class), _) => class,
            (None, Some(_)) => (String::new(), false),
            (None, None) => {
                self.block(body);
                return;
            }
        };
        self.loops.push(Loop {
            variable: variable.name.clone(),
            class: class.clone(),
            fetched: Vec::new(),
            tainted: HashSet::from_iter([variable.name.clone()]),
            rows,
            batches: items.is_some(),
            items: None,
        });
        self.block(body);
        let done = self.loops.pop().expect("pushed above");
        if done.fetched.is_empty() && done.items.is_none() {
            return;
        }
        // The rows once, for the loop and for fetching ahead.
        let rows = if let ExpressionKind::Name(rows) = &iterable.kind {
            rows.clone()
        } else {
            self.count += 1;
            let rows = format!("rows#{}", self.count);
            let span = self.span();
            let value = std::mem::replace(&mut **iterable, name(&rows, span));
            before.push(Statement::Binding {
                name: Identifier {
                    name: rows.clone(),
                    span: self.span(),
                },
                type_expression: None,
                value,
                span: self.span(),
            });
            rows
        };
        if let (Some(binding), Some(make)) = (done.items, items) {
            let value = Expression {
                kind: ExpressionKind::Call {
                    callee: Box::new(name(make, self.span())),
                    arguments: vec![Argument {
                        name: None,
                        value: name(&rows, self.span()),
                    }],
                },
                span: self.span(),
            };
            before.push(Statement::Binding {
                name: Identifier {
                    name: binding,
                    span: self.span(),
                },
                type_expression: None,
                value,
                span: self.span(),
            });
        }
        for (reference, binding) in done.fetched {
            let span = self.span();
            let callee = Expression {
                kind: ExpressionKind::Field {
                    object: Box::new(name(&done.class, self.span())),
                    field: Identifier {
                        name: format!("prefetch#{reference}"),
                        span: self.span(),
                    },
                },
                span: self.span(),
            };
            let value = Expression {
                kind: ExpressionKind::Call {
                    callee: Box::new(callee),
                    arguments: vec![Argument {
                        name: None,
                        value: name(&rows, self.span()),
                    }],
                },
                span,
            };
            before.push(Statement::Binding {
                name: Identifier {
                    name: binding,
                    span: self.span(),
                },
                type_expression: None,
                value,
                span: self.span(),
            });
        }
    }

    fn expression(&mut self, expression: &mut Expression) {
        // `sql.sql_batch_of(row)`: the row's batch when it is a table's
        // row, else none; `sql.sql_column_of(row, "field")`: the field's
        // column in its query's cells, else -1.
        if let Some(position) = self.checked.batch_values.get(&expression.span).copied()
            && let ExpressionKind::Call { callee, arguments } = &mut expression.kind
        {
            let batch = matches!(&callee.kind, ExpressionKind::Name(name) if name.ends_with("sql_batch_of"));
            let span = expression.span;
            let value = arguments.first().map(|argument| argument.value.clone());
            if self.checked.batch_items.contains(&expression.span)
                && let Some(ExpressionKind::Name(item)) = value.as_ref().map(|value| &value.kind)
                && let Some(items) = self.items_batch(item)
            {
                expression.kind = if batch {
                    ExpressionKind::Name(items)
                } else {
                    ExpressionKind::Integer(0)
                };
                return;
            }
            expression.kind = match (batch, position, value) {
                (true, Some(_), Some(mut value)) => {
                    self.expression(&mut value);
                    ExpressionKind::Field {
                        object: Box::new(value),
                        field: Identifier {
                            name: "batch#".to_string(),
                            span,
                        },
                    }
                }
                (true, _, _) => ExpressionKind::None,
                (false, Some(index), _) => ExpressionKind::Integer(index as i64),
                (false, None, _) => ExpressionKind::Integer(-1),
            };
            return;
        }
        match &mut expression.kind {
            ExpressionKind::Field { object, field } => {
                self.expression(object);
                let Some(fetch) = self.checked.fetches.get(&field.span).cloned() else {
                    return;
                };
                let reference = fetch.trim_start_matches("fetch#").to_string();
                let object = std::mem::replace(&mut **object, name("", field.span));
                let ahead = match &object.kind {
                    ExpressionKind::Name(variable) => self.fetched_ahead(variable, &reference),
                    _ => None,
                };
                let (method, arguments) = match ahead {
                    Some(binding) => (
                        format!("fetched#{reference}"),
                        vec![Argument {
                            name: None,
                            value: name(&binding, self.span()),
                        }],
                    ),
                    None => (fetch, Vec::new()),
                };
                let callee = Expression {
                    kind: ExpressionKind::Field {
                        object: Box::new(object),
                        field: Identifier {
                            name: method,
                            span: field.span,
                        },
                    },
                    span: self.span(),
                };
                expression.kind = ExpressionKind::Call {
                    callee: Box::new(callee),
                    arguments,
                };
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner);
                    }
                }
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.expression(item);
                }
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Call { callee, arguments } => {
                let method = match &callee.kind {
                    ExpressionKind::Field { field, .. } => field.name.clone(),
                    _ => String::new(),
                };
                let writes = matches!(method.as_str(), "update#" | "delete")
                    || method.starts_with("execute#");
                if self.writing == 0
                    && reads_rows(&method)
                    && !batched(callee, &self.batched)
                    && let Some(found) = self.loops.iter().rev().find(|found| {
                        found.rows
                            && (mentions(callee, &found.tainted)
                                || arguments
                                    .iter()
                                    .any(|argument| mentions(&argument.value, &found.tainted)))
                    })
                {
                    let row = found.variable.clone();
                    self.errors.push(
                        Diagnostic::error(
                            format!("this query would run once for each `{row}` of the loop"),
                            expression.span,
                        )
                        .with_label("one query per row (N+1)")
                        .with_help(format!(
                            "compare a column with a field of `{row}` (`Table.column == {row}.field`), which is read for every row at once, or read the rows before the loop with one query and look them up in it"
                        )),
                    );
                }
                if writes {
                    self.writing += 1;
                }
                self.expression(callee);
                if writes {
                    self.writing -= 1;
                }
                for argument in arguments {
                    self.expression(&mut argument.value);
                }
            }
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner) => self.expression(inner),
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
            ExpressionKind::Is { value, .. } => self.expression(value),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition);
                self.block(then_block);
                if let Some(branch) = else_branch {
                    self.expression(branch);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject);
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.expression(guard);
                    }
                    self.expression(&mut arm.body);
                }
            }
            // A loop that is not a statement of its own: no fetching ahead.
            ExpressionKind::For { iterable, body, .. } => {
                self.expression(iterable);
                self.block(body);
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => self.block(block),
            ExpressionKind::With { bindings, body } => {
                for binding in bindings {
                    self.expression(&mut binding.value);
                }
                self.block(body);
            }
            ExpressionKind::Foreign(call) => {
                for value in &mut call.arguments {
                    self.expression(value);
                }
            }
            ExpressionKind::Partial { captured, .. } => {
                for value in captured {
                    self.expression(value);
                }
            }
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value);
                }
            }
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::Name(_)
            | ExpressionKind::SelfValue
            | ExpressionKind::TypeApplied { .. } => {}
        }
    }

    /// The binding that will hold the batch of the items of the loop whose
    /// variable is `item`, when it goes over Ints or Strings.
    fn items_batch(&mut self, item: &str) -> Option<String> {
        let found = self
            .loops
            .iter_mut()
            .rfind(|found| found.variable == item)?;
        if !found.batches {
            return None;
        }
        if found.items.is_none() {
            self.count += 1;
            found.items = Some(format!("items#{}", self.count));
        }
        found.items.clone()
    }

    /// The binding that will hold the rows `reference` refers to, fetched
    /// ahead for the loop whose row is `variable`.
    fn fetched_ahead(&mut self, variable: &str, reference: &str) -> Option<String> {
        let position = self
            .loops
            .iter()
            .rposition(|found| found.variable == variable)?;
        if let Some((_, binding)) = self.loops[position]
            .fetched
            .iter()
            .find(|(name, _)| name == reference)
        {
            return Some(binding.clone());
        }
        self.count += 1;
        let binding = format!("fetched#{}", self.count);
        self.loops[position]
            .fetched
            .push((reference.to_string(), binding.clone()));
        Some(binding)
    }
}
