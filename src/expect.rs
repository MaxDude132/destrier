//! `expect(condition)`: a check that records a failure and lets the code
//! go on (spec item 148).
//!
//! `expect` is built in: when its condition is false, the program writes
//! where the check is and what it says, and ends with code 1 once it is
//! done (`dst test` reads that). A comparison whose two sides can be
//! printed shows both: once the program is checked, this pass rewrites
//!
//! ```text
//! expect(total == 42)
//! ```
//!
//! as a statement of the same block,
//!
//! ```text
//! expect#left#0 = total
//! expect#right#0 = 42
//! expect#compared(expect#left#0 == expect#right#0, expect#left#0, expect#right#0)
//! ```
//!
//! so that each side is computed once, and checks it again. The code
//! generated for `expect#compared` turns the sides into text only when the
//! check fails.

use crate::checker::Checked;
use crate::diagnostic::Diagnostic;
use crate::source::{SourceFile, SourceMap, Span};
use crate::syntax::*;
use crate::types::Type;
use crate::web::visit::{self, Visitor};

/// The built-in function the rewritten comparisons call. No program can
/// write its name.
pub const COMPARED: &str = "expect#compared";

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<expect>";

/// Checks the program, rewriting its printable `expect` comparisons first.
pub fn check_with(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::equality::check_with(program, sources, known);
    if !diagnostics.is_empty() {
        return (checked, diagnostics);
    }
    let base = sources.end() + 1;
    let mut rewriter = Rewriter {
        checked: &checked,
        next: base,
        count: 0,
    };
    // The script's own statements form one block, rebuilt as a list since
    // one becomes three.
    let items = std::mem::take(&mut program.items);
    for mut item in items {
        visit::walk_item(&mut rewriter, &mut item);
        match item {
            Item::Statement(statement) => match rewriter.replacement(&statement) {
                Some(statements) => program
                    .items
                    .extend(statements.into_iter().map(Item::Statement)),
                None => program.items.push(Item::Statement(statement)),
            },
            other => program.items.push(other),
        }
    }
    if rewriter.count == 0 {
        return (checked, diagnostics);
    }
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, " ".repeat(rewriter.next - base + 1)).at(base));
    crate::equality::check_with(program, sources, Some(checked))
}

struct Rewriter<'a> {
    checked: &'a Checked,
    next: usize,
    count: usize,
}

impl Rewriter<'_> {
    fn span(&mut self) -> Span {
        self.next += 1;
        Span::new(self.next - 1, self.next)
    }

    /// The statements that replace `expect(a == b)`, when both sides can be
    /// printed.
    fn replacement(&mut self, statement: &Statement) -> Option<Vec<Statement>> {
        let Statement::Expression(call) = statement else {
            return None;
        };
        let ExpressionKind::Call { callee, arguments } = &call.kind else {
            return None;
        };
        if !matches!(&callee.kind, ExpressionKind::Name(name) if name == "expect")
            || arguments.len() != 1
        {
            return None;
        }
        let condition = &arguments[0].value;
        let ExpressionKind::Binary {
            operator,
            left,
            right,
        } = &condition.kind
        else {
            return None;
        };
        if !matches!(
            operator,
            BinaryOperator::Equal
                | BinaryOperator::NotEqual
                | BinaryOperator::Less
                | BinaryOperator::LessOrEqual
                | BinaryOperator::Greater
                | BinaryOperator::GreaterOrEqual
        ) {
            return None;
        }
        let printable = Type::printable();
        let shown = |side: &Expression| {
            self.checked
                .expression_types
                .get(&side.span)
                .is_some_and(|ty| self.checked.types.fits(ty, &printable))
        };
        if !shown(left) || !shown(right) {
            return None;
        }
        // A binding would lose what the other side tells of an empty `[]`,
        // `Map()` or `Set()`: it is written in the comparison itself, and
        // makes nothing happen by being written twice.
        let (left_empty, right_empty) = (is_empty_collection(left), is_empty_collection(right));
        if left_empty && right_empty {
            return None;
        }
        let number = self.count;
        self.count += 1;
        let left_name = format!("expect#left#{number}");
        let right_name = format!("expect#right#{number}");
        let binding = |name: &str, value: &Expression, span: Span| Statement::Binding {
            name: Identifier {
                name: name.to_string(),
                span,
            },
            type_expression: None,
            value: value.clone(),
            span: value.span,
        };
        let left_span = self.span();
        let right_span = self.span();
        let name = |name: &str, this: &mut Self| Expression {
            kind: ExpressionKind::Name(name.to_string()),
            span: this.span(),
        };
        let side = |empty: bool, value: &Expression, bound: &str, this: &mut Self| {
            if empty {
                Expression {
                    kind: value.kind.clone(),
                    span: this.span(),
                }
            } else {
                name(bound, this)
            }
        };
        let compared = Expression {
            kind: ExpressionKind::Binary {
                operator: *operator,
                left: Box::new(side(left_empty, left, &left_name, self)),
                right: Box::new(side(right_empty, right, &right_name, self)),
            },
            span: self.span(),
        };
        let callee = Expression {
            kind: ExpressionKind::Name(COMPARED.to_string()),
            span: callee.span,
        };
        let shown_left = side(left_empty, left, &left_name, self);
        let shown_right = side(right_empty, right, &right_name, self);
        let plain = |value: Expression| Argument { name: None, value };
        // The call keeps the original's span: its message shows that text.
        let call = Expression {
            kind: ExpressionKind::Call {
                callee: Box::new(callee),
                arguments: vec![plain(compared), plain(shown_left), plain(shown_right)],
            },
            span: call.span,
        };
        let mut statements = Vec::new();
        if !left_empty {
            statements.push(binding(&left_name, left, left_span));
        }
        if !right_empty {
            statements.push(binding(&right_name, right, right_span));
        }
        statements.push(Statement::Expression(call));
        Some(statements)
    }
}

/// `[]`, `Map()` or `Set()`.
fn is_empty_collection(value: &Expression) -> bool {
    match &value.kind {
        ExpressionKind::List(items) => items.is_empty(),
        ExpressionKind::Call { callee, arguments } => {
            arguments.is_empty()
                && matches!(&callee.kind, ExpressionKind::Name(name) if name == "Map" || name == "Set")
        }
        _ => false,
    }
}

impl Visitor for Rewriter<'_> {
    fn block(&mut self, block: &mut Block) {
        visit::walk_block(self, block);
        let statements = std::mem::take(&mut block.statements);
        for statement in statements {
            match self.replacement(&statement) {
                Some(replacement) => block.statements.extend(replacement),
                None => block.statements.push(statement),
            }
        }
    }
}
