//! Values taken apart into names: `Point { x, y } = point`.
//!
//! The pattern is one of `match`, and must match every value: the parser
//! writes such a statement as a binding of the value to a hidden name, then
//! one `match` for each name of the pattern, `x = match taken#1 { Point { x:
//! x#, .. } => x# }`. The checker's rules for patterns then apply as they
//! are. The formatter keeps the statement as written (see [`as_written`]).

use crate::diagnostic::Diagnostic;
use crate::items::written_span;
use crate::source::Span;
use crate::syntax::{
    Expression, ExpressionKind, FieldPattern, Identifier, ListRest, MatchArm, Pattern, PatternKind,
    Statement,
};

/// What the hidden names holding the values taken apart start with.
const TAKEN: &str = "taken#";

/// Whether `subject` is a value being taken apart outside `match`.
pub fn is_taken(subject: &Expression) -> bool {
    matches!(&subject.kind, ExpressionKind::Name(name) if name.starts_with(TAKEN))
}

/// The statement as written, for the formatter: a binding without a name,
/// whose value is a `match` of the value with the pattern as its only arm.
pub fn as_written(pattern: Pattern, value: Expression) -> Statement {
    let span = pattern.span.to(value.span);
    let body = Expression {
        kind: ExpressionKind::Name(String::new()),
        span,
    };
    Statement::Binding {
        name: Identifier {
            name: String::new(),
            span: pattern.span,
        },
        type_expression: None,
        value: Expression {
            kind: ExpressionKind::Match {
                subject: Box::new(value),
                arms: vec![MatchArm {
                    span,
                    pattern,
                    guard: None,
                    body,
                }],
            },
            span,
        },
        span,
    }
}

/// The pattern and the value of a statement made by [`as_written`].
pub fn written(statement: &Statement) -> Option<(&Pattern, &Expression)> {
    let Statement::Binding { name, value, .. } = statement else {
        return None;
    };
    match &value.kind {
        ExpressionKind::Match { subject, arms } if name.name.is_empty() => {
            Some((&arms.first()?.pattern, subject))
        }
        _ => None,
    }
}

/// The statements for `pattern = value`, the file's `number`th.
pub fn lower(
    pattern: Pattern,
    value: Expression,
    number: usize,
) -> Result<Vec<Statement>, Diagnostic> {
    let mut names = Vec::new();
    bound(&pattern, &mut names);
    if names.is_empty() {
        return Err(
            Diagnostic::error("this pattern takes nothing out of the value", pattern.span)
                .with_label("no name here")
                .with_help("name what to take: `Point { x, .. } = point`"),
        );
    }
    let hidden = format!("{TAKEN}{number}");
    let value_span = value.span;
    let mut statements = vec![Statement::Binding {
        name: Identifier {
            name: hidden.clone(),
            span: written_span(pattern.span),
        },
        type_expression: None,
        span: pattern.span.to(value.span),
        value,
    }];
    for (position, name) in names.iter().enumerate() {
        // The first `match` holds the whole pattern, so that all of it is
        // checked; the others only what leads to their name.
        let mut arm = only(&pattern, name, position == 0);
        arm.span = written_span(pattern.span);
        let taken = format!("{}#", name.name);
        statements.push(Statement::Binding {
            name: name.clone(),
            type_expression: None,
            value: Expression {
                kind: ExpressionKind::Match {
                    subject: Box::new(Expression {
                        kind: ExpressionKind::Name(hidden.clone()),
                        span: written_span(value_span),
                    }),
                    arms: vec![MatchArm {
                        span: written_span(pattern.span),
                        pattern: arm,
                        guard: None,
                        body: Expression {
                            kind: ExpressionKind::Name(taken),
                            span: written_span(name.span),
                        },
                    }],
                },
                span: written_span(pattern.span),
            },
            span: written_span(name.span),
        });
    }
    Ok(statements)
}

/// The names a pattern binds, in order.
pub fn bound(pattern: &Pattern, names: &mut Vec<Identifier>) {
    match &pattern.kind {
        PatternKind::Binding(name) => names.push(Identifier {
            name: name.clone(),
            span: pattern.span,
        }),
        PatternKind::Failure(inner) => bound(inner, names),
        PatternKind::AnyOf(patterns) => patterns.iter().for_each(|item| bound(item, names)),
        PatternKind::Destructure { fields, .. } => {
            for field in fields {
                match &field.pattern {
                    Some(inner) => bound(inner, names),
                    None => names.push(field.name.clone()),
                }
            }
        }
        PatternKind::List {
            before,
            rest,
            after,
        } => {
            before.iter().for_each(|item| bound(item, names));
            names.extend(rest.iter().filter_map(|rest| rest.name.clone()));
            after.iter().for_each(|item| bound(item, names));
        }
        _ => {}
    }
}

/// `pattern` binding `wanted` alone, to its name followed by `#`. Without
/// `whole`, the fields that do not lead to it are left out.
fn only(pattern: &Pattern, wanted: &Identifier, whole: bool) -> Pattern {
    let is_wanted = |span: Span| span == wanted.span;
    let taken = |span: Span| Pattern {
        kind: if is_wanted(span) {
            PatternKind::Binding(format!("{}#", wanted.name))
        } else {
            PatternKind::Wildcard
        },
        span,
    };
    let kind = match &pattern.kind {
        PatternKind::Binding(_) => return taken(pattern.span),
        PatternKind::Failure(inner) => PatternKind::Failure(Box::new(only(inner, wanted, whole))),
        PatternKind::AnyOf(patterns) => PatternKind::AnyOf(
            patterns
                .iter()
                .map(|item| only(item, wanted, whole))
                .collect(),
        ),
        PatternKind::Destructure {
            class,
            fields,
            has_rest,
        } => PatternKind::Destructure {
            class: class.clone(),
            fields: fields
                .iter()
                .map(|field| FieldPattern {
                    name: field.name.clone(),
                    pattern: Some(match &field.pattern {
                        Some(inner) => only(inner, wanted, whole),
                        None => taken(field.name.span),
                    }),
                })
                .filter(|field| {
                    let mut names = Vec::new();
                    field
                        .pattern
                        .iter()
                        .for_each(|inner| bound(inner, &mut names));
                    whole || !names.is_empty()
                })
                .collect(),
            has_rest: *has_rest || !whole,
        },
        PatternKind::List {
            before,
            rest,
            after,
        } => PatternKind::List {
            before: before
                .iter()
                .map(|item| only(item, wanted, whole))
                .collect(),
            rest: rest.as_ref().map(|rest| ListRest {
                name: rest
                    .name
                    .as_ref()
                    .filter(|name| is_wanted(name.span))
                    .map(|name| Identifier {
                        name: format!("{}#", name.name),
                        span: name.span,
                    }),
                span: rest.span,
            }),
            after: after.iter().map(|item| only(item, wanted, whole)).collect(),
        },
        other => other.clone(),
    };
    Pattern {
        kind,
        span: pattern.span,
    }
}
