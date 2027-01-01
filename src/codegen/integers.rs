//! `Int` values. An `Int` never overflows: it grows as big as it needs to.
//! It is kept in one 64-bit word: with the lowest bit set, the word holds a
//! small integer in its upper 63 bits (`value * 2 + 1`); otherwise it points
//! to a counted big integer of the runtime. Small arithmetic is done here,
//! with one test of the tag bits; anything else calls the runtime (see the
//! Integers section of `runtime/integers.c`).

use inkwell::IntPredicate;
use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, IntValue};

use super::types::CType;
use super::{Generator, Result, Returns};
use crate::syntax::BinaryOperator;

/// The smallest and largest numbers a small word holds.
const SMALL_MIN: i64 = -(1 << 62);
const SMALL_MAX: i64 = (1 << 62) - 1;

impl<'ctx> Generator<'ctx, '_> {
    /// The word of a small number known when compiling.
    pub(super) fn small_int(&self, value: i64) -> IntValue<'ctx> {
        debug_assert!((SMALL_MIN..=SMALL_MAX).contains(&value));
        self.context
            .i64_type()
            .const_int(((value as u64) << 1) | 1, false)
    }

    /// An integer literal, owned.
    pub(super) fn int_literal(&mut self, value: i64) -> Result<IntValue<'ctx>> {
        if (SMALL_MIN..=SMALL_MAX).contains(&value) {
            return Ok(self.small_int(value));
        }
        let raw = self.context.i64_type().const_int(value as u64, true);
        Ok(self
            .call_runtime_value("destrier_int_from_i64", &[raw.into()])?
            .into_int_value())
    }

    /// An integer literal too big for 64 bits, from its decimal digits.
    pub(super) fn int_literal_text(&mut self, digits: &str) -> Result<IntValue<'ctx>> {
        let text = self.c_string(digits)?;
        Ok(self
            .call_runtime_value("destrier_int_from_text", &[text.into()])?
            .into_int_value())
    }

    /// The `Int` for a count the runtime gives as a plain 64-bit number
    /// (a length), which always fits in a small word.
    pub(super) fn int_from_count(&self, count: IntValue<'ctx>) -> Result<IntValue<'ctx>> {
        let i64_type = self.context.i64_type();
        let shifted = self
            .builder
            .build_left_shift(count, i64_type.const_int(1, false), "")?;
        Ok(self
            .builder
            .build_or(shifted, i64_type.const_int(1, false), "")?)
    }

    /// A new block in the function being built. Unlike `append_block`, this
    /// also works in helper functions built outside any function state
    /// (drop and retain functions).
    fn block_here(&self, name: &str) -> inkwell::basic_block::BasicBlock<'ctx> {
        let function = self
            .current_block()
            .get_parent()
            .expect("the block is in a function");
        self.context.append_basic_block(function, name)
    }

    /// Whether a word holds a small number.
    fn is_small(&self, word: IntValue<'ctx>) -> Result<IntValue<'ctx>> {
        let i64_type = self.context.i64_type();
        let bit = self
            .builder
            .build_and(word, i64_type.const_int(1, false), "")?;
        Ok(self
            .builder
            .build_int_compare(IntPredicate::NE, bit, i64_type.const_zero(), "")?)
    }

    /// Whether both words hold small numbers.
    fn both_small(&self, a: IntValue<'ctx>, b: IntValue<'ctx>) -> Result<IntValue<'ctx>> {
        let both = self.builder.build_and(a, b, "")?;
        self.is_small(both)
    }

    /// An `Int` used as a list index: the plain number, and whether it is
    /// small (a big index is out of range of any list).
    pub(super) fn index_of_int(
        &self,
        word: IntValue<'ctx>,
    ) -> Result<(IntValue<'ctx>, IntValue<'ctx>)> {
        let small = self.is_small(word)?;
        let value = self.builder.build_right_shift(
            word,
            self.context.i64_type().const_int(1, false),
            true,
            "",
        )?;
        Ok((value, small))
    }

    /// Runs `fast` when `condition` holds and `slow` otherwise, and joins
    /// their results.
    fn choose_path(
        &mut self,
        condition: IntValue<'ctx>,
        name: &str,
        fast: impl FnOnce(&mut Self) -> Result<BasicValueEnum<'ctx>>,
        slow: impl FnOnce(&mut Self) -> Result<BasicValueEnum<'ctx>>,
    ) -> Result<BasicValueEnum<'ctx>> {
        let fast_block = self.block_here(&format!("{name}.fast"));
        let slow_block = self.block_here(&format!("{name}.slow"));
        let merge = self.block_here(&format!("{name}.end"));
        let branch = self
            .builder
            .build_conditional_branch(condition, fast_block, slow_block)?;
        self.usually(branch)?;
        self.builder.position_at_end(fast_block);
        let fast_value = fast(self)?;
        let fast_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(slow_block);
        let slow_value = slow(self)?;
        let slow_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(fast_value.get_type(), "")?;
        phi.add_incoming(&[(&fast_value, fast_end), (&slow_value, slow_end)]);
        Ok(phi.as_basic_value())
    }

    /// `+`, `-` or `*` on two borrowed `Int` words; the result is owned.
    pub(super) fn int_arithmetic(
        &mut self,
        operator: BinaryOperator,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>> {
        self.int_arithmetic_owned(operator, a, b, [false, false])
    }

    /// `+`, `-` or `*` on two `Int` words, releasing those `owned` says
    /// the caller owns. Only the slow path can hold a big number to
    /// release, so the release is made there: the fast path, which knows
    /// both words are small, has nothing left to test once it is done
    /// (a release after the paths join would test each tag again).
    pub(super) fn int_arithmetic_owned(
        &mut self,
        operator: BinaryOperator,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        owned: [bool; 2],
    ) -> Result<IntValue<'ctx>> {
        let i64_type = self.context.i64_type();
        let one = i64_type.const_int(1, false);
        // The small case on the words themselves: with a = 2x+1 and b = 2y+1,
        // a + (b - 1) = 2(x+y)+1, (a - b) | 1 = 2(x-y)+1 and
        // (a >> 1) * (b - 1) | 1 = 2xy+1. A 64-bit overflow means the result
        // needs more than 63 bits.
        let (intrinsic, left, right) = match operator {
            BinaryOperator::Add => (
                "llvm.sadd.with.overflow.i64",
                a,
                self.builder.build_int_sub(b, one, "")?,
            ),
            BinaryOperator::Subtract => ("llvm.ssub.with.overflow.i64", a, b),
            _ => (
                "llvm.smul.with.overflow.i64",
                self.builder.build_right_shift(a, one, true, "")?,
                self.builder.build_int_sub(b, one, "")?,
            ),
        };
        let runtime = match operator {
            BinaryOperator::Add => "destrier_int_add",
            BinaryOperator::Subtract => "destrier_int_subtract",
            _ => "destrier_int_multiply",
        };
        let small = self.both_small(a, b)?;
        let fast_block = self.block_here("int.fast");
        let slow_block = self.block_here("int.slow");
        let merge = self.block_here("int.end");
        let branch = self
            .builder
            .build_conditional_branch(small, fast_block, slow_block)?;
        self.usually(branch)?;
        self.builder.position_at_end(fast_block);
        let result = self.call_runtime_value(intrinsic, &[left.into(), right.into()])?;
        let raw = self.extract(result, 0)?.into_int_value();
        let overflowed = self.extract(result, 1)?.into_int_value();
        let word = match operator {
            BinaryOperator::Add => raw,
            _ => self.builder.build_or(raw, one, "")?,
        };
        let done_block = self.current_block();
        let branch = self
            .builder
            .build_conditional_branch(overflowed, slow_block, merge)?;
        self.rarely(branch)?;
        self.builder.position_at_end(slow_block);
        let slow = self.slow_int(runtime, a, b, owned)?;
        let slow_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(i64_type, "")?;
        phi.add_incoming(&[(&word, done_block), (&slow, slow_end)]);
        Ok(phi.as_basic_value().into_int_value())
    }

    /// `-a`, owned.
    pub(super) fn int_negate(&mut self, a: IntValue<'ctx>) -> Result<IntValue<'ctx>> {
        let zero = self.small_int(0);
        self.int_arithmetic(BinaryOperator::Subtract, zero, a)
    }

    /// The slow path of an operation on two words, one of which may be big:
    /// calls the runtime's function `name`, then releases the words the
    /// caller owns. Both are done by a function of the module's own that
    /// keeps nearly every register as it was, so that a function doing
    /// arithmetic saves no register for numbers it hardly ever meets (naive
    /// fibonacci saved five on each call), and holds one call for each
    /// operation instead of three.
    fn slow_int(
        &mut self,
        name: &str,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        owned: [bool; 2],
    ) -> Result<IntValue<'ctx>> {
        let owned = [owned[0] && !a.is_const(), owned[1] && !b.is_const()];
        let of = match owned {
            [false, false] => "",
            [true, false] => ".left",
            [false, true] => ".right",
            [true, true] => ".both",
        };
        let own_name = format!("{}{of}.big", name.replace("destrier_", "destrier."));
        let function = match self.module.get_function(&own_name) {
            Some(function) => function,
            None => {
                let ty = self.runtime(name).get_type();
                let function = self
                    .module
                    .add_function(&own_name, ty, Some(Linkage::Private));
                function.set_call_conventions(super::inline::PRESERVE_MOST);
                for attribute in ["noinline", "cold"] {
                    let kind = Attribute::get_named_enum_kind_id(attribute);
                    function.add_attribute(
                        AttributeLoc::Function,
                        self.context.create_enum_attribute(kind, 0),
                    );
                }
                self.with_function(function, Returns::Known(CType::Int), |this| {
                    let word = |index| {
                        let value = function.get_nth_param(index).expect("a word");
                        value.into_int_value()
                    };
                    let (a, b) = (word(0), word(1));
                    let result = this.call_runtime_value(name, &[a.into(), b.into()])?;
                    for (word, owned) in [(a, owned[0]), (b, owned[1])] {
                        if owned {
                            this.count_int(word, true)?;
                        }
                    }
                    this.builder.build_return(Some(&result))?;
                    Ok(())
                })?;
                function
            }
        };
        let call = self
            .builder
            .build_call(function, &[a.into(), b.into()], "")?;
        call.set_call_convention(super::inline::PRESERVE_MOST);
        self.mark_cold(call);
        Ok(call
            .try_as_basic_value()
            .basic()
            .expect("the operation gives a value")
            .into_int_value())
    }

    /// `/` or `%` on two borrowed words, the divisor not zero; owned.
    pub(super) fn int_divide(
        &mut self,
        operator: BinaryOperator,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>> {
        self.int_divide_owned(operator, a, b, [false, false])
    }

    /// `/` or `%`, releasing the words `owned` names (see
    /// `int_arithmetic_owned`).
    pub(super) fn int_divide_owned(
        &mut self,
        operator: BinaryOperator,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        owned: [bool; 2],
    ) -> Result<IntValue<'ctx>> {
        let divide = operator == BinaryOperator::Divide;
        let name = if divide {
            "destrier_int_divide"
        } else {
            "destrier_int_remainder"
        };
        // Two small numbers divide here, truncating like the runtime (and
        // C). Their quotient always fits in 64 bits; it fits in a small
        // word unless it is SMALL_MAX + 1 (SMALL_MIN / -1), which the
        // runtime makes big. A remainder is always smaller than the divisor.
        let i64_type = self.context.i64_type();
        let one = i64_type.const_int(1, false);
        let small = self.both_small(a, b)?;
        let fast_block = self.block_here("int.divide.fast");
        let slow_block = self.block_here("int.divide.slow");
        let merge = self.block_here("int.divide.end");
        let branch = self
            .builder
            .build_conditional_branch(small, fast_block, slow_block)?;
        self.usually(branch)?;
        self.builder.position_at_end(fast_block);
        let x = self.builder.build_right_shift(a, one, true, "")?;
        let y = self.builder.build_right_shift(b, one, true, "")?;
        let raw = if divide {
            self.builder.build_int_signed_div(x, y, "")?
        } else {
            self.builder.build_int_signed_rem(x, y, "")?
        };
        let shifted = self.builder.build_left_shift(raw, one, "")?;
        let word = self.builder.build_or(shifted, one, "")?;
        let fast_end = self.current_block();
        if divide {
            let too_big = self.builder.build_int_compare(
                IntPredicate::EQ,
                raw,
                i64_type.const_int((SMALL_MAX as u64) + 1, false),
                "",
            )?;
            let branch = self
                .builder
                .build_conditional_branch(too_big, slow_block, merge)?;
            self.rarely(branch)?;
        } else {
            self.builder.build_unconditional_branch(merge)?;
        }
        self.builder.position_at_end(slow_block);
        let slow = self.slow_int(name, a, b, owned)?;
        let slow_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(i64_type, "")?;
        phi.add_incoming(&[(&word, fast_end), (&slow, slow_end)]);
        Ok(phi.as_basic_value().into_int_value())
    }

    /// Whether a word is the number zero.
    pub(super) fn int_is_zero(&self, word: IntValue<'ctx>) -> Result<IntValue<'ctx>> {
        Ok(self
            .builder
            .build_int_compare(IntPredicate::EQ, word, self.small_int(0), "")?)
    }

    /// `==` on two borrowed words. A big number never equals a small one, so
    /// only two big numbers need the runtime.
    pub(super) fn int_equal(
        &mut self,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>> {
        let either = self.builder.build_or(a, b, "")?;
        let small = self.is_small(either)?;
        Ok(self
            .choose_path(
                small,
                "int.equal",
                |this| {
                    Ok(this
                        .builder
                        .build_int_compare(IntPredicate::EQ, a, b, "")?
                        .into())
                },
                |this| {
                    let equal = this.slow_int("destrier_int_equal", a, b, [false, false])?;
                    Ok(equal.into())
                },
            )?
            .into_int_value())
    }

    /// `<`, `<=`, `>` or `>=` on two borrowed words. Small words compare like
    /// their numbers.
    pub(super) fn int_compare(
        &mut self,
        predicate: IntPredicate,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> Result<IntValue<'ctx>> {
        self.int_compare_owned(predicate, a, b, [false, false])
    }

    /// A comparison releasing the words `owned` names (see
    /// `int_arithmetic_owned`).
    pub(super) fn int_compare_owned(
        &mut self,
        predicate: IntPredicate,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
        owned: [bool; 2],
    ) -> Result<IntValue<'ctx>> {
        let small = self.both_small(a, b)?;
        Ok(self
            .choose_path(
                small,
                "int.compare",
                |this| Ok(this.builder.build_int_compare(predicate, a, b, "")?.into()),
                |this| {
                    let order = this.slow_int("destrier_int_compare", a, b, owned)?;
                    Ok(this
                        .builder
                        .build_int_compare(
                            predicate,
                            order,
                            this.context.i64_type().const_zero(),
                            "",
                        )?
                        .into())
                },
            )?
            .into_int_value())
    }

    /// Retains or releases the big number a word may point to.
    pub(super) fn count_int(&mut self, word: IntValue<'ctx>, release: bool) -> Result<()> {
        let small = self.is_small(word)?;
        let big_block = self.block_here("int.big");
        let done = self.block_here("int.counted");
        let branch = self
            .builder
            .build_conditional_branch(small, done, big_block)?;
        self.usually(branch)?;
        self.builder.position_at_end(big_block);
        let pointer = self
            .builder
            .build_int_to_ptr(word, self.pointer_type(), "")?;
        let function = self.runtime(if release {
            "destrier_release"
        } else {
            "destrier_retain"
        });
        let call = self.builder.build_call(function, &[pointer.into()], "")?;
        self.mark_cold(call);
        // Big numbers are rare: this count stays a call when the others
        // are inlined (inline.rs), so the common path stays short.
        let noinline = Attribute::get_named_enum_kind_id("noinline");
        call.add_attribute(
            AttributeLoc::Function,
            self.context.create_enum_attribute(noinline, 0),
        );
        self.builder.build_unconditional_branch(done)?;
        self.builder.position_at_end(done);
        Ok(())
    }
}
