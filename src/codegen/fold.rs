//! `fold` on the thread pool.
//!
//! A `fold` calls its function on the items in order, each call taking the
//! total the one before gave, so its calls form one chain that no thread can
//! share. Some folds only *add up* a value computed from each item:
//!
//! ```text
//! fun step(total: Int, n: Int) -> Int {
//!     total + (n * n + 3 * n) % 1000
//! }
//! (0..20000000).fold(0, step)
//! ```
//!
//! Such a fold gives the same number when its items are cut into parts, each
//! part is folded from `0` on its own thread, and the parts' totals are
//! added to the starting value at the end: `+` and `*` on `Int` never round
//! or overflow (an `Int` grows as big as it needs to), so grouping and order
//! do not change the result. A fold runs this way when:
//!
//! - it goes over a list or a range of numbers, and its total is an `Int`;
//! - its function is a named function, or a local one, that the dependency
//!   graph found acts on no target (it prints nothing, writes nothing, ...),
//!   so calling it on items out of order cannot be seen;
//! - the function's body is `total` with values added to it or taken from
//!   it (`total + value`, `value + total`, `total + a - b`), or multiplied
//!   by it, where `total` is its first parameter and appears nowhere else,
//!   after any statements that do not read `total`; or an `if` or `match`
//!   whose branches all are, `total` as it is included (`if n > 0 { total +
//!   n } else { total }`); and nothing in it leaves the function (`?`, `!`,
//!   `return`, `fail`). `total - value` folds each part from `0` and adds
//!   the parts' totals, which are negative.
//!
//! Each part's calls catch their own panic, and the panic of the first part
//! that panicked is raised once all parts are done: the panic of the first
//! item that panics, as in order. Floats are left alone: `+` on `Float`
//! rounds, so grouping changes the last digits.
//!
//! Whether a fold is cut is decided each time it runs, by
//! `destrier_fold_chunks` in the runtime, from how long its items took so
//! far (as for `map`): a fold with little work per item, or run while the
//! pool is busy or with one thread, runs the plain loop as before.

use super::types::{CType, FunctionType};
use super::{Generator, Result, Returns, Value};
use crate::syntax::*;
use inkwell::IntPredicate;
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, FunctionValue, IntValue, PointerValue};

/// What a cut fold goes over.
pub(super) enum SplitSource<'ctx> {
    /// A list, borrowed, whose items the function takes as they are.
    List {
        list: PointerValue<'ctx>,
        element: CType,
    },
    /// The numbers of a range, as words (its start owned, its end borrowed).
    Range {
        start: IntValue<'ctx>,
        end: IntValue<'ctx>,
        inclusive: bool,
    },
}

impl<'ctx> Generator<'ctx, '_> {
    /// The operator a fold with this function and total type can be cut
    /// with (see the module documentation), if any: `+` or `*`, the
    /// operator that joins the parts' totals.
    pub(super) fn fold_split_operator(
        &self,
        function: &Expression,
        function_type: &FunctionType,
        total_type: &CType,
    ) -> Option<BinaryOperator> {
        if std::env::var("DESTRIER_SPLIT_FOLDS").is_ok_and(|value| value == "0") {
            return None;
        }
        if *total_type != CType::Int
            || function_type.parameters.len() != 2
            || function_type.parameters[0] != CType::Int
            || function_type.return_type != CType::Int
        {
            return None;
        }
        let (name, skipped) = match &function.kind {
            ExpressionKind::Name(name) if self.lookup(name).is_none() => (name, 0),
            ExpressionKind::Partial { function, captured } => (function, captured.len()),
            _ => return None,
        };
        if !self.pure_functions.contains(name) {
            return None;
        }
        let declaration = self.function_items[*self.function_names.get(name)?];
        if declaration.parameters.len() != skipped + 2 {
            return None;
        }
        let Parameter::Named { name: total, .. } = &declaration.parameters[skipped] else {
            return None;
        };
        [BinaryOperator::Add, BinaryOperator::Multiply]
            .into_iter()
            .find(|operator| block_adds_up(&declaration.body, &total.name, *operator))
    }

    /// Asks the runtime whether to cut the fold, and when it says so, folds
    /// the parts on the pool and stores the total (`slot` holds the owned
    /// starting value) in `slot`, then goes on at the block this returns.
    /// Leaves the builder where the plain fold goes, which must branch to
    /// that block when it is done.
    pub(super) fn begin_split_fold(
        &mut self,
        operator: BinaryOperator,
        source: &SplitSource<'ctx>,
        closure: PointerValue<'ctx>,
        known: Option<(FunctionValue<'ctx>, bool)>,
        function_type: &FunctionType,
        slot: PointerValue<'ctx>,
    ) -> Result<inkwell::basic_block::BasicBlock<'ctx>> {
        let i64_type = self.context.i64_type();
        let one = i64_type.const_int(1, false);
        // The items: a first number (for a range) and a count.
        let (base, count) = match source {
            SplitSource::List { list, .. } => (i64_type.const_zero(), self.list_length(*list)?),
            SplitSource::Range {
                start,
                end,
                inclusive,
            } => {
                // Only a range of small numbers is cut; its numbers are
                // made in the parts from plain ones.
                let both = self.builder.build_and(*start, *end, "")?;
                let bit = self.builder.build_and(both, one, "")?;
                let small = self.builder.build_int_compare(
                    IntPredicate::NE,
                    bit,
                    i64_type.const_zero(),
                    "",
                )?;
                let first = self.builder.build_right_shift(*start, one, true, "")?;
                let last = self.builder.build_right_shift(*end, one, true, "")?;
                let stop = if *inclusive {
                    self.builder.build_int_add(last, one, "")?
                } else {
                    last
                };
                let span = self.builder.build_int_sub(stop, first, "")?;
                let positive = self.builder.build_int_compare(
                    IntPredicate::SGT,
                    span,
                    i64_type.const_zero(),
                    "",
                )?;
                let usable = self.builder.build_and(small, positive, "")?;
                let count = self
                    .builder
                    .build_select(usable, span, i64_type.const_zero(), "")?
                    .into_int_value();
                (first, count)
            }
        };
        let profile = self.new_profile();
        let chunks = self
            .call_runtime_value("destrier_fold_chunks", &[count.into(), profile.into()])?
            .into_int_value();
        let cut = self
            .builder
            .build_int_compare(IntPredicate::SGT, chunks, one, "")?;
        let split_block = self.append_block("fold.split");
        let plain_block = self.append_block("fold.plain");
        let after = self.append_block("fold.done");
        self.builder
            .build_conditional_branch(cut, split_block, plain_block)?;

        self.builder.position_at_end(split_block);
        // The frame the parts read: the function, the list, the first
        // number, the count and the number of parts.
        let pointer = self.pointer_type();
        let frame_type = self.context.struct_type(
            &[
                pointer.into(),
                pointer.into(),
                i64_type.into(),
                i64_type.into(),
                i64_type.into(),
            ],
            false,
        );
        let frame = self.entry_alloca_llvm(frame_type.into())?;
        let list = match source {
            SplitSource::List { list, .. } => *list,
            SplitSource::Range { .. } => pointer.const_null(),
        };
        let fields: [BasicValueEnum<'ctx>; 5] = [
            closure.into(),
            list.into(),
            base.into(),
            count.into(),
            chunks.into(),
        ];
        for (index, value) in fields.into_iter().enumerate() {
            let field = self
                .builder
                .build_struct_gep(frame_type, frame, index as u32, "")?;
            self.builder.build_store(field, value)?;
        }
        let chunk =
            self.fold_chunk_function(source, closure, known, function_type, operator, frame_type)?;
        let info = self.type_info(&CType::Int)?;
        let partials = self
            .call_runtime_value(
                "destrier_fold_run",
                &[
                    frame.into(),
                    chunks.into(),
                    chunk.as_global_value().as_pointer_value().into(),
                    profile.into(),
                    count.into(),
                    info.into(),
                ],
            )?
            .into_pointer_value();
        // The starting value, then each part's total, in order.
        let before = self.current_block();
        let header = self.append_block("fold.join");
        let body = self.append_block("fold.join.body");
        let exit = self.append_block("fold.join.exit");
        self.builder.build_unconditional_branch(header)?;
        self.builder.position_at_end(header);
        let index = self.builder.build_phi(i64_type, "part")?;
        index.add_incoming(&[(&i64_type.const_zero(), before)]);
        let index_value = index.as_basic_value().into_int_value();
        let more = self
            .builder
            .build_int_compare(IntPredicate::SLT, index_value, chunks, "")?;
        self.builder.build_conditional_branch(more, body, exit)?;
        self.builder.position_at_end(body);
        let part_pointer = unsafe {
            self.builder
                .build_gep(i64_type, partials, &[index_value], "")?
        };
        let part = self
            .builder
            .build_load(i64_type, part_pointer, "")?
            .into_int_value();
        let total = self
            .builder
            .build_load(i64_type, slot, "")?
            .into_int_value();
        let joined = self.int_arithmetic(operator, total, part)?;
        self.release(total.into(), &CType::Int)?;
        self.release(part.into(), &CType::Int)?;
        self.builder.build_store(slot, joined)?;
        let following = self.builder.build_int_add(index_value, one, "")?;
        let end = self.current_block();
        self.builder.build_unconditional_branch(header)?;
        index.add_incoming(&[(&following, end)]);
        self.builder.position_at_end(exit);
        self.call_runtime("destrier_fold_free", &[partials.into()])?;
        // The numbers of a cut range are all small: nothing to release.
        self.builder.build_unconditional_branch(after)?;

        self.builder.position_at_end(plain_block);
        Ok(after)
    }

    /// `void part(frame, index, out)`: folds the `index`th part of the items
    /// from the operator's starting value (`0`, or `1` for `*`) and stores
    /// its total, owned, at `out`.
    fn fold_chunk_function(
        &mut self,
        source: &SplitSource<'ctx>,
        closure: PointerValue<'ctx>,
        known: Option<(FunctionValue<'ctx>, bool)>,
        function_type: &FunctionType,
        operator: BinaryOperator,
        frame_type: inkwell::types::StructType<'ctx>,
    ) -> Result<inkwell::values::FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let i64_type = self.context.i64_type();
        let signature = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), i64_type.into(), pointer.into()], false);
        let name = self.fresh_inside("fold");
        let function = self
            .module
            .add_function(&name, signature, Some(Linkage::Private));
        // A named function's closure is a constant: used as it is, LLVM
        // sees the function and can inline it, as in the plain loop.
        let constant = super::calls::is_constant(closure.into());
        let (result, _) = self.with_function(function, Returns::Known(CType::Unit), |this| {
            let frame = function
                .get_nth_param(0)
                .expect("frame")
                .into_pointer_value();
            let part = function.get_nth_param(1).expect("part").into_int_value();
            let out = function.get_nth_param(2).expect("out").into_pointer_value();
            let field = |this: &mut Self, index: u32, ty: inkwell::types::BasicTypeEnum<'ctx>| {
                let pointer = this
                    .builder
                    .build_struct_gep(frame_type, frame, index, "")?;
                Ok::<_, super::CodegenError>(this.builder.build_load(ty, pointer, "")?)
            };
            let closure = if constant {
                closure
            } else {
                field(this, 0, pointer.into())?.into_pointer_value()
            };
            let list = field(this, 1, pointer.into())?.into_pointer_value();
            let base = field(this, 2, i64_type.into())?.into_int_value();
            let count = field(this, 3, i64_type.into())?.into_int_value();
            let chunks = field(this, 4, i64_type.into())?.into_int_value();
            // Parts differ by one item at most: the first `count % chunks`
            // parts have one more.
            let size = this.builder.build_int_signed_div(count, chunks, "")?;
            let rest = this.builder.build_int_signed_rem(count, chunks, "")?;
            let lower = |this: &mut Self, index: IntValue<'ctx>| {
                let start = this.builder.build_int_mul(index, size, "")?;
                let below = this
                    .builder
                    .build_int_compare(IntPredicate::SLT, index, rest, "")?;
                let extra = this
                    .builder
                    .build_select(below, index, rest, "")?
                    .into_int_value();
                Ok::<_, super::CodegenError>(this.builder.build_int_add(start, extra, "")?)
            };
            let first = lower(this, part)?;
            let next_part = this
                .builder
                .build_int_add(part, i64_type.const_int(1, false), "")?;
            let stop = lower(this, next_part)?;

            let identity = this.small_int(if operator == BinaryOperator::Multiply {
                1
            } else {
                0
            });
            let before = this.current_block();
            let header = this.append_block("part.header");
            let body = this.append_block("part.body");
            let exit = this.append_block("part.exit");
            this.builder.build_unconditional_branch(header)?;
            this.builder.position_at_end(header);
            let index = this.builder.build_phi(i64_type, "index")?;
            index.add_incoming(&[(&first, before)]);
            let total = this.builder.build_phi(i64_type, "total")?;
            total.add_incoming(&[(&identity, before)]);
            let index_value = index.as_basic_value().into_int_value();
            let more = this
                .builder
                .build_int_compare(IntPredicate::SLT, index_value, stop, "")?;
            this.builder.build_conditional_branch(more, body, exit)?;
            this.builder.position_at_end(body);
            let item: BasicValueEnum<'ctx> = match source {
                SplitSource::List { element, .. } => {
                    let item = this.load_element(list, element, index_value)?;
                    if !known.is_some_and(|(_, lends)| lends) {
                        this.retain(item, element)?;
                    }
                    item
                }
                SplitSource::Range { .. } => {
                    let number = this.builder.build_int_add(base, index_value, "")?;
                    let word = this.int_from_count(number)?;
                    let word = Value {
                        value: word.into(),
                        ty: CType::Int,
                    };
                    this.convert(
                        word,
                        &function_type.parameters[1],
                        crate::source::Span::default(),
                    )?
                }
            };
            let next = this.call_closure_code(
                closure,
                known.map(|(code, _)| code),
                function_type,
                &[total.as_basic_value(), item],
            )?;
            let following =
                this.builder
                    .build_int_add(index_value, i64_type.const_int(1, false), "")?;
            let end = this.current_block();
            this.builder.build_unconditional_branch(header)?;
            index.add_incoming(&[(&following, end)]);
            total.add_incoming(&[(&next, end)]);
            this.builder.position_at_end(exit);
            this.builder.build_store(out, total.as_basic_value())?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }
}

/// Whether the block's value is `total` with values that do not read it added
/// to it (or taken from it), or for `Multiply`, multiplied by it.
fn block_adds_up(block: &Block, total: &str, operator: BinaryOperator) -> bool {
    let Some((Statement::Expression(last), before)) = block.statements.split_last() else {
        return false;
    };
    before.iter().all(|statement| match statement {
        Statement::Binding { name, value, .. } => name.name != total && stands_apart(value, total),
        Statement::Expression(value) => stands_apart(value, total),
        Statement::Function(_) => false,
    }) && adds_up(last, total, operator)
}

/// `block_adds_up` for an expression.
fn adds_up(expression: &Expression, total: &str, operator: BinaryOperator) -> bool {
    match &expression.kind {
        ExpressionKind::Name(name) => name == total,
        ExpressionKind::Binary {
            operator: used,
            left,
            right,
        } => {
            let from_left = adds_up(left, total, operator) && stands_apart(right, total);
            if *used == BinaryOperator::Subtract {
                operator == BinaryOperator::Add && from_left
            } else {
                *used == operator
                    && (from_left || stands_apart(left, total) && adds_up(right, total, operator))
            }
        }
        ExpressionKind::Block(block) => block_adds_up(block, total, operator),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch: Some(other),
        } => {
            stands_apart(condition, total)
                && block_adds_up(then_block, total, operator)
                && adds_up(other, total, operator)
        }
        ExpressionKind::Match { subject, arms } => {
            stands_apart(subject, total)
                && arms.iter().all(|arm| {
                    !binds(&arm.pattern, total)
                        && arm
                            .guard
                            .as_ref()
                            .is_none_or(|guard| stands_apart(guard, total))
                        && adds_up(&arm.body, total, operator)
                })
        }
        _ => false,
    }
}

/// Whether an expression neither reads the total nor leaves the function.
fn stands_apart(expression: &Expression, total: &str) -> bool {
    !mentions(expression, total) && !super::parallel::may_leave(expression)
}

/// Whether a pattern binds `name`.
fn binds(pattern: &Pattern, name: &str) -> bool {
    match &pattern.kind {
        PatternKind::Binding(bound) => bound == name,
        PatternKind::Failure(inner) => binds(inner, name),
        PatternKind::List {
            before,
            rest,
            after,
        } => {
            before.iter().chain(after).any(|item| binds(item, name))
                || rest
                    .as_ref()
                    .and_then(|rest| rest.name.as_ref())
                    .is_some_and(|bound| bound.name == name)
        }
        PatternKind::Destructure { fields, .. } => {
            fields.iter().any(|field| match &field.pattern {
                Some(inner) => binds(inner, name),
                None => field.name.name == name,
            })
        }
        _ => false,
    }
}

/// Whether `name` is read anywhere in `expression`.
fn mentions(expression: &Expression, name: &str) -> bool {
    let mut found = false;
    super::parallel::visit(expression, &mut |inner| {
        if matches!(&inner.kind, ExpressionKind::Name(n) if n == name) {
            found = true;
        }
    });
    found
}
