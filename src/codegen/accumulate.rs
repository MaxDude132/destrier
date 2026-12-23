//! Sums written as a recursion, run as a loop.
//!
//! `fibonacci(n - 1) + fibonacci(n - 2)` and `1 + count(rest)` end in a call
//! of the function they are in, whose result only has one more number to be
//! added to. Adding whole numbers gives the same in any order, and never
//! fails (an `Int` has no largest value), so the function keeps what is left
//! to add in a sum of its own, and starts again with the call's arguments
//! instead of calling itself. Everything still runs in the order it is
//! written: the first number is worked out, then the call's arguments, then
//! the call's work. What a program sees is the same, except that such a
//! recursion no longer uses the stack; the naive fibonacci function makes
//! half as many calls.
//!
//! LLVM does this for its own additions, but not for an `Int`'s, which looks
//! for overflow.

use super::*;
use inkwell::values::PhiValue;

/// The sum of a function that starts again instead of calling itself.
pub(super) struct Accumulator<'ctx> {
    /// Where the function starts again.
    again: BasicBlock<'ctx>,
    parameters: Vec<PhiValue<'ctx>>,
    /// What is left to add to the function's result.
    sum: PhiValue<'ctx>,
    /// A number to add once the call being compiled starts the function
    /// again: the call, the number's word, whether the function owns it, and
    /// a literal beside it. Taken when it does.
    pending: Option<(Span, IntValue<'ctx>, bool, i64)>,
}

/// The parts of `rest + call(...) + 1`: the number before the call, the call,
/// and the literals after it.
fn parts(expression: &Expression) -> Option<(&Expression, &Expression, i64)> {
    let ExpressionKind::Binary {
        operator: BinaryOperator::Add,
        left,
        right,
    } = &expression.kind
    else {
        return None;
    };
    match &right.kind {
        ExpressionKind::Call { .. } => Some((left, right, 0)),
        ExpressionKind::Integer(literal) => {
            let (rest, call, after) = parts(left)?;
            // Small enough for a small `Int` whatever is added.
            let after = after.checked_add(*literal)?;
            (after.unsigned_abs() < 1 << 32).then_some((rest, call, after))
        }
        _ => None,
    }
}

/// Whether a call names the function `name`: `name(...)` or `x.name(...)`.
fn calls(call: &Expression, name: &str) -> bool {
    let ExpressionKind::Call { callee, .. } = &call.kind else {
        return false;
    };
    match &callee.kind {
        ExpressionKind::Name(called) => called == name,
        ExpressionKind::Field { field: called, .. } => {
            called.name == name.rsplit('.').next().unwrap_or(name)
        }
        _ => false,
    }
}

impl<'ctx> Generator<'ctx, '_> {
    /// Whether the function should keep a sum: some value it gives back is a
    /// number added to a call of itself, and it ends in no call of another
    /// function (two functions ending in each other's calls run in a constant
    /// stack, which adding a sum afterwards would undo).
    pub(super) fn accumulates(&self, item: &Function, return_type: &CType) -> bool {
        if *return_type != CType::Int || self.probes.is_some() {
            return false;
        }
        let name = item.name.name.as_str();
        let mut adds = false;
        let mut others = false;
        let mut visit = |value: &Expression| {
            if let Some((_, call, _)) = parts(value) {
                adds |= calls(call, name);
            } else if matches!(value.kind, ExpressionKind::Call { .. }) {
                others |= !calls(value, name);
            }
        };
        borrow::block_results(&item.body, &mut visit);
        borrow::visit_block(&item.body, &mut |expression| {
            if let ExpressionKind::Return(Some(value)) = &expression.kind {
                borrow::results(value, &mut visit);
            }
        });
        adds && !others
    }

    /// Makes the place the function starts again from; gives its parameters
    /// there.
    pub(super) fn begin_accumulating(
        &mut self,
        parameters: &[BasicValueEnum<'ctx>],
    ) -> Result<Vec<BasicValueEnum<'ctx>>> {
        let before = self.current_block();
        let again = self.append_block("again");
        self.builder.build_unconditional_branch(again)?;
        self.builder.position_at_end(again);
        let mut phis = Vec::new();
        for parameter in parameters {
            let phi = self.builder.build_phi(parameter.get_type(), "")?;
            phi.add_incoming(&[(parameter, before)]);
            phis.push(phi);
        }
        let sum = self.builder.build_phi(self.context.i64_type(), "sum")?;
        sum.add_incoming(&[(&self.small_int(0), before)]);
        let values = phis.iter().map(|phi| phi.as_basic_value()).collect();
        self.state().accumulator = Some(Accumulator {
            again,
            parameters: phis,
            sum,
            pending: None,
        });
        Ok(values)
    }

    /// `rest + call(...)`, the function's result, when it keeps a sum: the
    /// call may start the function again.
    pub(super) fn lower_accumulated(
        &mut self,
        expression: &Expression,
    ) -> Result<Option<Value<'ctx>>> {
        if self.state().accumulator.is_none() {
            return Ok(None);
        }
        let Some((rest, call, after)) = parts(expression) else {
            return Ok(None);
        };
        let name = self.state().accumulated.clone();
        if !calls(call, &name) {
            return Ok(None);
        }
        let (rest, owned) = self.lower_operand(rest)?;
        if rest.ty == CType::Never {
            return Ok(Some(rest));
        }
        let word = rest.value.into_int_value();
        self.push_scope();
        if owned {
            self.hold(rest.value, &rest.ty);
        }
        let accumulator = self.state().accumulator.as_mut().expect("a sum");
        // Another sum may be waiting for a call whose argument returns this one.
        let outer = accumulator.pending.replace((call.span, word, owned, after));
        self.state().tail = true;
        let result = self.lower_expression(call, true)?;
        self.state().tail = false;
        self.end_hold();
        let accumulator = self.state().accumulator.as_mut().expect("a sum");
        let pending = std::mem::replace(&mut accumulator.pending, outer);
        if pending.is_none() || result.ty == CType::Never {
            return Ok(Some(self.never()));
        }
        // An ordinary call after all: an argument it borrows does not outlive
        // this one.
        let sum = self.int_arithmetic_owned(
            BinaryOperator::Add,
            word,
            result.value.into_int_value(),
            [owned, true],
        )?;
        Ok(Some(Value {
            value: self.add_literal(sum, after)?.into(),
            ty: CType::Int,
        }))
    }

    /// Starts the function again with `arguments` instead of making the call
    /// at `span`.
    pub(super) fn start_again(
        &mut self,
        arguments: &[BasicValueEnum<'ctx>],
        span: Span,
    ) -> Result<()> {
        let accumulator = self.state().accumulator.as_mut().expect("a sum");
        // Not that of a call this one is an argument of (`1 + f({ return f(2) })`).
        let pending = accumulator.pending.take_if(|(call, ..)| *call == span);
        let mut sum = accumulator.sum.as_basic_value().into_int_value();
        if let Some((_, word, owned, after)) = pending {
            if owned {
                // The addition takes it from the scope holding it.
                let scopes = &mut self.state().scopes;
                let held = scopes
                    .iter_mut()
                    .rev()
                    .flat_map(|scope| scope.iter_mut().rev())
                    .find(|local| {
                        local.name == " held" && local.value == BasicValueEnum::from(word)
                    });
                held.expect("the number is held").owned = false;
            }
            sum = self.int_arithmetic_owned(BinaryOperator::Add, sum, word, [true, owned])?;
            sum = self.add_literal(sum, after)?;
        }
        self.release_all_locals()?;
        let from = self.current_block();
        let accumulator = self.state().accumulator.as_ref().expect("a sum");
        for (phi, argument) in accumulator.parameters.iter().zip(arguments) {
            phi.add_incoming(&[(argument, from)]);
        }
        accumulator.sum.add_incoming(&[(&sum, from)]);
        let again = accumulator.again;
        self.builder.build_unconditional_branch(again)?;
        Ok(())
    }

    /// What the function gives back: `value` (owned) and what is left to add.
    pub(super) fn with_sum(&mut self, value: BasicValueEnum<'ctx>) -> Result<BasicValueEnum<'ctx>> {
        let Some(accumulator) = &self.state().accumulator else {
            return Ok(value);
        };
        let sum = accumulator.sum.as_basic_value().into_int_value();
        let total = self.int_arithmetic_owned(
            BinaryOperator::Add,
            sum,
            value.into_int_value(),
            [true, true],
        )?;
        Ok(total.into())
    }

    fn add_literal(&mut self, sum: IntValue<'ctx>, literal: i64) -> Result<IntValue<'ctx>> {
        if literal == 0 {
            return Ok(sum);
        }
        let literal = self.small_int(literal);
        self.int_arithmetic_owned(BinaryOperator::Add, sum, literal, [true, false])
    }
}
