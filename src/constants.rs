//! Functions that are constants: `fun steps_per_bar() -> Int { 8 }`.
//!
//! A program shares a constant between its files as a function without
//! parameters. When the value of such a function comes down to one number,
//! text or `true`/`false` while compiling (a literal, or operators on
//! literals and on other such functions), each call of it is written as
//! that literal. So `step / steps_per_bar()` divides by a literal, and
//! cannot fail, and `2.power(octaves())` cannot either. A divisor made of
//! such calls and literals where it is written (`step % (2 * 4)`) becomes
//! the number it comes down to as well, and so does the floor of a divisor
//! (`total / parts.maximum(2 * 4)`).
//!
//! The module loader notes, while it renames each file, the calls that
//! name a top-level function (and not a local binding of the same name),
//! then calls [`settle`] on the merged program.

use crate::source::Span;
use crate::stable::HashMap;
use crate::syntax::*;
use crate::web::visit::{self, Visitor};

/// A value known while compiling.
#[derive(Clone, Debug, PartialEq)]
enum Known {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
}

struct Settling<'a> {
    /// The calls, by their span, that name a top-level function.
    calls: &'a HashMap<Span, String>,
    /// The value and written type of each function without parameters
    /// whose body is one expression, by its full name.
    values: HashMap<String, (Expression, String)>,
    known: HashMap<String, Option<Known>>,
    /// The functions being worked out, for the ones that call each other.
    open: Vec<String>,
}

/// Writes the calls (`calls`: by span, the full name of the top-level
/// function called without arguments) of the functions that are one plain
/// value as that value.
pub fn settle(items: &mut [Item], calls: &HashMap<Span, String>) {
    let mut settling = Settling {
        calls,
        values: HashMap::default(),
        known: HashMap::default(),
        open: Vec::new(),
    };
    for item in items.iter() {
        let Item::Function(function) = item else {
            continue;
        };
        if !function.parameters.is_empty() || !function.type_parameters.is_empty() {
            continue;
        }
        let [Statement::Expression(value)] = function.body.statements.as_slice() else {
            continue;
        };
        let Some(TypeExpression {
            kind: TypeKind::Named { name, arguments },
            ..
        }) = &function.return_type
        else {
            continue;
        };
        if arguments.is_empty() {
            settling.values.insert(
                function.name.name.clone(),
                (value.clone(), name.name.clone()),
            );
        }
    }
    let mut used: Vec<&String> = calls.values().collect();
    used.sort();
    used.dedup();
    for name in used {
        settling.known(name);
    }
    let mut placing = Placing { settling };
    for item in items.iter_mut() {
        visit::walk_item(&mut placing, item);
    }
}

impl Settling<'_> {
    /// The function a call is of, when it is one noted by the loader.
    fn use_of(&self, expression: &Expression) -> Option<String> {
        self.calls.get(&expression.span).cloned()
    }

    /// The plain value of a function, when it comes down to one of the
    /// type the function says it gives.
    fn known(&mut self, name: &str) -> Option<Known> {
        if let Some(known) = self.known.get(name) {
            return known.clone();
        }
        // A function that calls itself is not a constant.
        if self.open.iter().any(|open| open == name) {
            return None;
        }
        let (value, written) = self.values.get(name).cloned()?;
        self.open.push(name.to_string());
        let known = self.fold(&value);
        self.open.pop();
        let known = known.filter(|known| {
            matches!(
                (known, written.as_str()),
                (Known::Int(_), "Int")
                    | (Known::Float(_), "Float")
                    | (Known::Bool(_), "Bool")
                    | (Known::Text(_), "String")
            )
        });
        self.known.insert(name.to_string(), known.clone());
        known
    }

    fn fold(&mut self, expression: &Expression) -> Option<Known> {
        if let Some(name) = self.use_of(expression) {
            return self.known(&name);
        }
        Some(match &expression.kind {
            ExpressionKind::Integer(value) => Known::Int(*value),
            ExpressionKind::Float(value) => Known::Float(value.0),
            ExpressionKind::Bool(value) => Known::Bool(*value),
            ExpressionKind::String(parts) => match parts.as_slice() {
                [] => Known::Text(String::new()),
                [StringPart::Text(text)] => Known::Text(text.clone()),
                _ => return None,
            },
            ExpressionKind::Unary { operator, operand } => match (operator, self.fold(operand)?) {
                (UnaryOperator::Negate, Known::Int(value)) => Known::Int(value.checked_neg()?),
                (UnaryOperator::Negate, Known::Float(value)) => Known::Float(-value),
                (UnaryOperator::Not, Known::Bool(value)) => Known::Bool(!value),
                _ => return None,
            },
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let left = self.fold(left)?;
                let right = self.fold(right)?;
                match (left, right) {
                    (Known::Int(left), Known::Int(right)) => Known::Int(match operator {
                        BinaryOperator::Add => left.checked_add(right)?,
                        BinaryOperator::Subtract => left.checked_sub(right)?,
                        BinaryOperator::Multiply => left.checked_mul(right)?,
                        // By a constant that is not zero: cannot fail.
                        BinaryOperator::Divide if right != 0 => left.checked_div(right)?,
                        BinaryOperator::Remainder if right != 0 => left.checked_rem(right)?,
                        _ => return None,
                    }),
                    (Known::Float(left), Known::Float(right)) => Known::Float(match operator {
                        BinaryOperator::Add => left + right,
                        BinaryOperator::Subtract => left - right,
                        BinaryOperator::Multiply => left * right,
                        BinaryOperator::Divide => left / right,
                        _ => return None,
                    }),
                    _ => return None,
                }
            }
            // `1 << 4`, `0xf0 | 0x0f`: what the operators on bits call.
            ExpressionKind::Call { callee, arguments } => {
                let ExpressionKind::Field { object, field } = &callee.kind else {
                    return None;
                };
                let [argument] = arguments.as_slice() else {
                    return None;
                };
                let (Known::Int(left), Known::Int(right)) =
                    (self.fold(object)?, self.fold(&argument.value)?)
                else {
                    return None;
                };
                Known::Int(match field.name.as_str() {
                    "bit_and" => left & right,
                    "bit_or" => left | right,
                    "bit_xor" => left ^ right,
                    "shift_left" if (0..62).contains(&right) => {
                        let shifted = left.checked_mul(1 << right)?;
                        // What does not fit a small `Int` stays a call.
                        (shifted.abs() < 1 << 62).then_some(shifted)?
                    }
                    "shift_right" if (0..63).contains(&right) => left >> right,
                    _ => return None,
                })
            }
            _ => return None,
        })
    }
}

/// Writes each call of a function that is one plain value as that value,
/// and each divisor that comes down to a number as that number.
struct Placing<'a> {
    settling: Settling<'a>,
}

impl Placing<'_> {
    /// Writes an `Int` worked out from literals and constants in its place.
    fn settle_number(&mut self, expression: &mut Expression) {
        if !matches!(
            expression.kind,
            ExpressionKind::Binary { .. }
                | ExpressionKind::Unary { .. }
                | ExpressionKind::Call { .. }
        ) {
            return;
        }
        if let Some(Known::Int(value)) = self.settling.fold(expression) {
            expression.kind = written(Known::Int(value), expression.span);
        }
    }
}

/// A value as the literal that gives it.
fn written(known: Known, span: Span) -> ExpressionKind {
    let negated = |kind| ExpressionKind::Unary {
        operator: UnaryOperator::Negate,
        operand: Box::new(Expression { kind, span }),
    };
    match known {
        Known::Int(value) if value < 0 && value != i64::MIN => {
            negated(ExpressionKind::Integer(-value))
        }
        Known::Int(value) => ExpressionKind::Integer(value),
        Known::Float(value) if value < 0.0 => negated(ExpressionKind::Float(Real(-value))),
        Known::Float(value) => ExpressionKind::Float(Real(value)),
        Known::Bool(value) => ExpressionKind::Bool(value),
        Known::Text(text) if text.is_empty() => ExpressionKind::String(Vec::new()),
        Known::Text(text) => ExpressionKind::String(vec![StringPart::Text(text)]),
    }
}

impl Visitor for Placing<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        if let Some(name) = self.settling.calls.get(&expression.span)
            && matches!(&expression.kind, ExpressionKind::Call { arguments, .. } if arguments.is_empty())
            && let Some(Some(known)) = self.settling.known.get(name)
        {
            expression.kind = written(known.clone(), expression.span);
            return;
        }
        if let ExpressionKind::Binary {
            operator: BinaryOperator::Divide | BinaryOperator::Remainder,
            right,
            ..
        } = &mut expression.kind
        {
            self.settle_number(right);
            if let Some((_, bound)) = right.bounded_mut() {
                self.settle_number(bound);
            }
        }
        visit::walk_expression(self, expression);
    }
}
