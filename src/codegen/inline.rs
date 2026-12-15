//! Small runtime functions written here, in the program's own module, so
//! that LLVM can inline them into generated code. The runtime is a separate
//! C file compiled on its own, so a call into it can never be inlined: for
//! the functions generated code calls most often (counting references), the
//! common case is built here and only the rare case calls the runtime.

use inkwell::AtomicOrdering;
use inkwell::AtomicRMWBinOp;
use inkwell::IntPredicate;
use inkwell::module::Linkage;
use inkwell::values::FunctionValue;

use super::Generator;

/// The program's copy of `murmur_retain` and `murmur_release`.
pub(super) const RETAIN: &str = "murmur.retain";
pub(super) const RELEASE: &str = "murmur.release";

impl<'ctx> Generator<'ctx, '_> {
    /// The runtime's own `murmur_retain` or `murmur_release`, not inlined:
    /// for counts on a path that is rarely taken (big `Int`s), where the
    /// inlined code would only make the common path longer.
    pub(super) fn runtime_counting(&self, release: bool) -> FunctionValue<'ctx> {
        let name = if release {
            "murmur_release"
        } else {
            "murmur_retain"
        };
        if let Some(function) = self.module.get_function(name) {
            return function;
        }
        let function_type = self
            .context
            .void_type()
            .fn_type(&[self.pointer_type().into()], false);
        self.module.add_function(name, function_type, None)
    }

    /// `murmur_retain` or `murmur_release` as functions of the program's
    /// module, built the first time they are asked for. They behave exactly
    /// like the runtime's (`runtime/runtime.c`, "Objects"): nothing for a
    /// null pointer or a constant object (negative count); otherwise one
    /// atomic step on the count, and the release that takes it to zero
    /// calls the runtime's `murmur_release_last` to drop the object.
    pub(super) fn counting_function(&self, release: bool) -> FunctionValue<'ctx> {
        let name = if release { RELEASE } else { RETAIN };
        if let Some(function) = self.module.get_function(name) {
            return function;
        }
        let context = self.context;
        let pointer = self.pointer_type();
        let i64_type = context.i64_type();
        let function_type = context.void_type().fn_type(&[pointer.into()], false);
        let function = self
            .module
            .add_function(name, function_type, Some(Linkage::Private));
        // A builder of its own: the main one is in the middle of a function.
        let builder = context.create_builder();
        let entry = context.append_basic_block(function, "entry");
        let counted = context.append_basic_block(function, "counted");
        let change = context.append_basic_block(function, "change");
        let done = context.append_basic_block(function, "done");
        let object = function
            .get_first_param()
            .expect("the object")
            .into_pointer_value();
        let build = || -> Result<(), inkwell::builder::BuilderError> {
            builder.position_at_end(entry);
            let null = builder.build_is_null(object, "")?;
            builder.build_conditional_branch(null, done, counted)?;

            builder.position_at_end(counted);
            let count = builder.build_load(i64_type, object, "count")?;
            let load = count
                .into_int_value()
                .as_instruction()
                .expect("a load is an instruction");
            load.set_atomic_ordering(AtomicOrdering::Monotonic)
                .expect("an atomic load");
            load.set_alignment(8).expect("aligned load");
            let constant = builder.build_int_compare(
                IntPredicate::SLT,
                count.into_int_value(),
                i64_type.const_zero(),
                "",
            )?;
            builder.build_conditional_branch(constant, done, change)?;

            builder.position_at_end(change);
            let one = i64_type.const_int(1, false);
            if release {
                let before = builder.build_atomicrmw(
                    AtomicRMWBinOp::Sub,
                    object,
                    one,
                    AtomicOrdering::AcquireRelease,
                )?;
                let last = builder.build_int_compare(IntPredicate::EQ, before, one, "")?;
                let drop = context.append_basic_block(function, "drop");
                builder.build_conditional_branch(last, drop, done)?;
                builder.position_at_end(drop);
                builder.build_call(self.runtime("murmur_release_last"), &[object.into()], "")?;
            } else {
                builder.build_atomicrmw(
                    AtomicRMWBinOp::Add,
                    object,
                    one,
                    AtomicOrdering::Monotonic,
                )?;
            }
            builder.build_unconditional_branch(done)?;

            builder.position_at_end(done);
            builder.build_return(None)?;
            Ok(())
        };
        build().expect("the counting functions build");
        function
    }
}
