//! Lists of items written as code: list blocks and conditional items.
//!
//! A block written after a call is the call's last list argument:
//! `div(classes = "page") { h1 { "Blog" } }` is
//! `div(classes = "page", children = [h1(children = ["Blog"])])`. Each
//! expression line of the block is an item; bindings and local functions are
//! not, and the lines after them can use them. In a block and in a list
//! literal, `if`, `value? { }` and `for` add the items of their bodies: none
//! when an `if` without `else` does not hold, one set per item of a `for`.
//!
//! The parser lowers both to ordinary lists joined with `+` (see [`lower`]);
//! the block's argument is named `#block` until the checker finds which
//! parameter it fills, the last one taking a list. [`check_with`] then
//! names it, and wraps the items the list's item type converts with its
//! static `from` (`Html.from(text)` for a string in a page), and checks the
//! program again.

use crate::stable::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::checker::{self, Checked};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::syntax::{
    Argument, BinaryOperator, Block, Expression, ExpressionKind, Identifier, Item, Program,
    Statement,
};

/// The name the parser gives a block's argument until the checker finds its
/// parameter.
pub const BLOCK_ARGUMENT: &str = "#block";

/// The generated function joining the lists a `for` gives for each item.
const FLATTEN: &str = "items#flatten";

/// Spans of the expressions the lowering writes, past every source file,
/// each zero-width and its own.
static NEXT_SPAN: AtomicUsize = AtomicUsize::new(1 << 43);

/// For each span the lowering wrote, the source it stands for, so that an
/// error found in the written code points at the code it came from.
static WRITTEN: Mutex<Option<HashMap<usize, Span>>> = Mutex::new(None);

/// The spans of list items: the lines of list blocks and the items of list
/// literals, which the list's item type may convert.
static ITEMS: Mutex<Option<crate::stable::HashSet<(usize, usize)>>> = Mutex::new(None);

/// Marks `span` as the span of a list item.
pub fn mark_item(span: Span) {
    ITEMS
        .lock()
        .unwrap()
        .get_or_insert_with(Default::default)
        .insert((span.start, span.end));
}

/// Whether `span` is the span of a list item.
pub fn is_item(span: Span) -> bool {
    ITEMS
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|items| items.contains(&(span.start, span.end)))
}

/// Whether `name` is the function joining the lists of a `for`'s items.
pub fn is_flatten(name: &str) -> bool {
    name == FLATTEN
}

/// A span of its own for an expression the compiler writes for the code at
/// `source`: errors in it point there.
pub fn written_span(source: Span) -> Span {
    fresh(source)
}

fn fresh(source: Span) -> Span {
    // Written for code that was written itself: what that one stands for.
    let source = source_of(source);
    let start = NEXT_SPAN.fetch_add(1, Ordering::Relaxed);
    WRITTEN
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::default)
        .insert(start, source);
    Span::new(start, start)
}

/// The source a written span stands for; other spans are kept.
pub fn source_of(span: Span) -> Span {
    if span.start < 1 << 43 {
        return span;
    }
    WRITTEN
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|written| written.get(&span.start).copied())
        .unwrap_or(span)
}

/// Whether an item of a list adds the items of its bodies.
pub fn is_conditional(expression: &Expression) -> bool {
    matches!(
        expression.kind,
        ExpressionKind::If { .. } | ExpressionKind::Presence { .. } | ExpressionKind::For { .. }
    )
}

/// The list the lines of a list block (or the items of a list literal) give,
/// spanning `span`.
pub fn lower(statements: Vec<Statement>, span: Span) -> Expression {
    let mut kept = Vec::new();
    let mut segments: Vec<Expression> = Vec::new();
    let mut current: Vec<Expression> = Vec::new();
    for statement in statements {
        match statement {
            Statement::Expression(expression) if is_conditional(&expression) => {
                if !current.is_empty() {
                    segments.push(list(std::mem::take(&mut current), span));
                }
                segments.push(conditional(expression));
            }
            Statement::Expression(expression) => {
                mark_item(expression.span);
                current.push(expression);
            }
            other => kept.push(other),
        }
    }
    if !current.is_empty() || segments.is_empty() {
        segments.push(list(current, span));
    }
    let mut segments = segments.into_iter();
    let mut value = segments.next().expect("one segment at least");
    for segment in segments {
        let joined = fresh(segment.span);
        value = Expression {
            kind: ExpressionKind::Binary {
                operator: BinaryOperator::Add,
                left: Box::new(value),
                right: Box::new(segment),
            },
            span: joined,
        };
    }
    if kept.is_empty() {
        value.span = span;
        return value;
    }
    kept.push(Statement::Expression(value));
    Expression {
        kind: ExpressionKind::Block(Block {
            statements: kept,
            span,
        }),
        span,
    }
}

fn list(items: Vec<Expression>, source: Span) -> Expression {
    let span = items.first().map_or(source, |item| item.span);
    Expression {
        kind: ExpressionKind::List(items),
        span: fresh(span),
    }
}

/// A block whose lines are items, as a block giving their list.
fn item_block(block: Block) -> Block {
    let span = block.span;
    let value = lower(block.statements, fresh(span));
    Block {
        statements: vec![Statement::Expression(value)],
        span,
    }
}

fn empty_block(source: Span) -> Block {
    Block {
        statements: vec![Statement::Expression(Expression {
            kind: ExpressionKind::List(Vec::new()),
            span: fresh(source),
        })],
        span: fresh(source),
    }
}

/// `if`, `value? { }` or `for` as an item: the list of the items it adds.
fn conditional(expression: Expression) -> Expression {
    let span = expression.span;
    let kind = match expression.kind {
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            let else_branch = match else_branch {
                None => Expression {
                    kind: ExpressionKind::Block(empty_block(span)),
                    span: fresh(span),
                },
                Some(branch) => match branch.kind {
                    ExpressionKind::Block(block) => Expression {
                        kind: ExpressionKind::Block(item_block(block)),
                        span: branch.span,
                    },
                    _ => conditional(*branch),
                },
            };
            ExpressionKind::If {
                condition,
                then_block: item_block(then_block),
                else_branch: Some(Box::new(else_branch)),
            }
        }
        ExpressionKind::Presence {
            subject,
            test,
            test_span,
            then_block,
            else_block,
        } => ExpressionKind::Presence {
            subject,
            test,
            test_span,
            then_block: item_block(then_block),
            else_block: Some(else_block.map_or_else(|| empty_block(span), item_block)),
        },
        ExpressionKind::For {
            variable,
            iterable,
            body,
        } => {
            // One plain item per loop: the loop's values are the items.
            let items = body
                .statements
                .iter()
                .filter(|statement| matches!(statement, Statement::Expression(_)))
                .count();
            let single = items == 1
                && matches!(
                    body.statements.last(),
                    Some(Statement::Expression(last)) if !is_conditional(last)
                );
            if single && let Some(Statement::Expression(last)) = body.statements.last() {
                mark_item(last.span);
            }
            let body = if single { body } else { item_block(body) };
            let looped = Expression {
                kind: ExpressionKind::For {
                    variable,
                    iterable,
                    body,
                },
                span,
            };
            let listed = call(field(looped, "to_list"), Vec::new(), span);
            if single {
                return listed;
            }
            return call(
                Expression {
                    kind: ExpressionKind::Name(FLATTEN.to_string()),
                    span: fresh(span),
                },
                vec![listed],
                span,
            );
        }
        other => other,
    };
    Expression { kind, span }
}

fn field(object: Expression, name: &str) -> Expression {
    let span = object.span;
    Expression {
        kind: ExpressionKind::Field {
            object: Box::new(object),
            field: Identifier {
                name: name.to_string(),
                span: fresh(span),
            },
        },
        span: fresh(span),
    }
}

fn call(callee: Expression, values: Vec<Expression>, source: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Call {
            callee: Box::new(callee),
            arguments: values
                .into_iter()
                .map(|value| Argument { name: None, value })
                .collect(),
        },
        span: fresh(source),
    }
}

/// The function joining a `for`'s lists of items, written once into a
/// program that uses it.
const FLATTEN_SOURCE: &str = "fun items#flatten<T>(lists: List<List<T>>) -> List<T> {
    fun join(all: List<T>, more: List<T>) -> List<T> {
        all + more
    }
    empty: List<T> = []
    lists.fold(empty, join)
}
";

/// The name of the file holding the code this module writes.
const GENERATED_FILE: &str = "<list items>";

/// Checks the program, after naming the parameters of its list blocks and
/// converting the items their item types convert.
pub fn check_with(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    if uses(program, FLATTEN) && !declares(program, FLATTEN) {
        let base = sources.end() + 1;
        let (written, errors) = parser::parse_generated_at(FLATTEN_SOURCE, base);
        debug_assert!(errors.is_empty(), "the flatten function parses");
        sources
            .files
            .push(SourceFile::new(GENERATED_FILE, FLATTEN_SOURCE.to_string()).at(base));
        program.items.extend(written.items);
    }
    let (checked, diagnostics) = match known {
        Some(known) => checker::check_again(program, known),
        None => checker::check_program(program),
    };
    if !diagnostics.is_empty() {
        return (checked, old_pages(pointed(diagnostics), sources));
    }
    let refused = crate::mail_widgets::check(program, &checked);
    if !refused.is_empty() {
        return (checked, refused);
    }
    if checked.block_parameters.is_empty() && checked.item_conversions.is_empty() {
        return (checked, diagnostics);
    }
    let mut rewriter = Rewriter {
        parameters: &checked.block_parameters,
        conversions: &checked.item_conversions,
    };
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut rewriter, item);
    }
    let (checked, diagnostics) = checker::check_again(program, checked);
    (checked, pointed(diagnostics))
}

/// The errors of a file that still writes its elements the old way
/// (`div([classes("card")], [text("Hi")])`) given as one, pointing at the
/// first such call and naming `dst fix`, rather than as the argument types
/// that no longer fit.
fn old_pages(diagnostics: Vec<Diagnostic>, sources: &SourceMap) -> Vec<Diagnostic> {
    let mut out = diagnostics;
    for file in &sources.files {
        let range = file.base..=file.base + file.text.len();
        if !out
            .iter()
            .any(|diagnostic| range.contains(&diagnostic.span.start))
        {
            continue;
        }
        let Some(local) = crate::pages_fix::first_old_call(&file.text) else {
            continue;
        };
        out.retain(|diagnostic| !range.contains(&diagnostic.span.start));
        let span = Span {
            start: file.base + local.start,
            end: file.base + local.end,
        };
        out.push(
            Diagnostic::error("this page builds its HTML the old way", span)
                .with_label("attributes and children given as lists")
                .with_help("elements take their attributes by name and their children as a block: `div(classes = \"card\") { h2 { title } }`")
                .with_help(format!("`dst fix {}` rewrites the file", file.name)),
        );
    }
    out
}

/// Diagnostics pointing at the code the lowering stands for.
fn pointed(mut diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    for diagnostic in &mut diagnostics {
        diagnostic.map_spans(source_of);
    }
    diagnostics
}

/// (The walk may change the tree; this one does not.)
fn uses(program: &mut Program, name: &str) -> bool {
    struct Finder<'a> {
        name: &'a str,
        found: bool,
    }
    impl crate::web::visit::Visitor for Finder<'_> {
        fn expression(&mut self, expression: &mut Expression) {
            if let ExpressionKind::Name(found) = &expression.kind
                && found == self.name
            {
                self.found = true;
            }
            crate::web::visit::walk_expression(self, expression);
        }
    }
    let mut finder = Finder { name, found: false };
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut finder, item);
    }
    finder.found
}

fn declares(program: &Program, name: &str) -> bool {
    program
        .items
        .iter()
        .any(|item| matches!(item, Item::Function(function) if function.name.name == name))
}

struct Rewriter<'a> {
    parameters: &'a HashMap<Span, String>,
    conversions: &'a HashMap<Span, (String, bool)>,
}

impl crate::web::visit::Visitor for Rewriter<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        crate::web::visit::walk_expression(self, expression);
        if let ExpressionKind::Call { arguments, .. } = &mut expression.kind {
            for argument in arguments {
                if let Some(name) = &mut argument.name
                    && name.name == BLOCK_ARGUMENT
                    && let Some(parameter) = self.parameters.get(&name.span)
                {
                    name.name = parameter.clone();
                }
            }
        }
        if let Some(target) = self.conversions.get(&expression.span) {
            let span = expression.span;
            let inner = std::mem::replace(
                expression,
                Expression {
                    kind: ExpressionKind::Unit,
                    span,
                },
            );
            let inner = Expression {
                span: fresh(span),
                ..inner
            };
            let (target, is_enum) = target;
            let callee = if *is_enum {
                Expression {
                    kind: ExpressionKind::Name(format!("{target}.from")),
                    span: fresh(span),
                }
            } else {
                Expression {
                    kind: ExpressionKind::Field {
                        object: Box::new(Expression {
                            kind: ExpressionKind::Name(target.clone()),
                            span: fresh(span),
                        }),
                        field: Identifier {
                            name: "from".to_string(),
                            span: fresh(span),
                        },
                    },
                    span: fresh(span),
                }
            };
            let mut converted = call(callee, vec![inner], span);
            converted.span = span;
            *expression = converted;
        }
    }
}
