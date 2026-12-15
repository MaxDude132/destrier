//! Counting references inline. The runtime is a separate C file compiled on
//! its own, so a call into it can never be inlined, and generated code calls
//! `destrier_retain` and `destrier_release` more than anything else. Once the
//! module is optimized and objects that cannot outlive their function are on
//! the stack (`escape.rs`, which reads those calls by name), [`inline_counting`]
//! gives the module its own copies of the two functions, doing exactly what
//! the runtime's do, and inlines them: only a release that ends an object
//! still calls the runtime.

use inkwell::AtomicOrdering;
use inkwell::AtomicRMWBinOp;
use inkwell::IntPredicate;
use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::builder::BuilderError;
use inkwell::module::{Linkage, Module};
use inkwell::values::FunctionValue;

use crate::escape::STACK_OBJECT;

/// The passes that inline the copies and tidy up after them. A count marked
/// `noinline` at its call (a big `Int`'s) stays a call.
pub const INLINE: &str = "always-inline,function(instcombine<no-verify-fixpoint>,simplifycfg)";

/// Replaces every call of the runtime's `destrier_retain` and `destrier_release`
/// by a call of the module's own copy, marked to be inlined (run [`INLINE`]
/// next). The copies behave like the runtime's (`runtime/runtime.c`,
/// "Objects"): nothing for a null pointer or a constant object (negative
/// count); otherwise one atomic step on the count. A release that leaves
/// the count at zero calls `destrier_release_last`, and one that leaves a
/// stack object's count at `STACK_OBJECT` calls `destrier_drop_stack_object`.
pub fn inline_counting(module: &Module<'_>) -> Result<(), BuilderError> {
    for release in [false, true] {
        let name = if release {
            "destrier_release"
        } else {
            "destrier_retain"
        };
        let Some(runtime) = module.get_function(name) else {
            continue;
        };
        let copy = counting_function(module, runtime, release)?;
        runtime.replace_all_uses_with(copy);
        // SAFETY: nothing refers to the declaration any more.
        unsafe { runtime.delete() };
    }
    Ok(())
}

fn counting_function<'ctx>(
    module: &Module<'ctx>,
    runtime: FunctionValue<'ctx>,
    release: bool,
) -> Result<FunctionValue<'ctx>, BuilderError> {
    let context = module.get_context();
    let name = if release {
        "destrier.release"
    } else {
        "destrier.retain"
    };
    let function = module.add_function(name, runtime.get_type(), Some(Linkage::Private));
    let inline = Attribute::get_named_enum_kind_id("alwaysinline");
    function.add_attribute(
        AttributeLoc::Function,
        context.create_enum_attribute(inline, 0),
    );
    let i64_type = context.i64_type();
    let pointer = context.ptr_type(inkwell::AddressSpace::default());
    let one_argument = context.void_type().fn_type(&[pointer.into()], false);
    let runtime_function = |name: &str| {
        module
            .get_function(name)
            .unwrap_or_else(|| module.add_function(name, one_argument, None))
    };
    let builder = context.create_builder();
    let entry = context.append_basic_block(function, "entry");
    let counted = context.append_basic_block(function, "counted");
    let change = context.append_basic_block(function, "change");
    let done = context.append_basic_block(function, "done");
    let object = function
        .get_first_param()
        .expect("the object")
        .into_pointer_value();

    builder.position_at_end(entry);
    let null = builder.build_is_null(object, "")?;
    builder.build_conditional_branch(null, done, counted)?;

    builder.position_at_end(counted);
    let count = builder
        .build_load(i64_type, object, "count")?
        .into_int_value();
    let load = count.as_instruction().expect("a load is an instruction");
    load.set_atomic_ordering(AtomicOrdering::Monotonic)
        .expect("an atomic load");
    load.set_alignment(8).expect("an aligned load");
    let constant =
        builder.build_int_compare(IntPredicate::SLT, count, i64_type.const_zero(), "")?;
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
        let free = context.append_basic_block(function, "free");
        let other = context.append_basic_block(function, "other");
        let stack = context.append_basic_block(function, "stack");
        builder.build_conditional_branch(last, free, other)?;
        builder.position_at_end(free);
        builder.build_call(
            runtime_function("destrier_release_last"),
            &[object.into()],
            "",
        )?;
        builder.build_unconditional_branch(done)?;
        builder.position_at_end(other);
        let stack_end = builder.build_int_compare(
            IntPredicate::EQ,
            before,
            i64_type.const_int(STACK_OBJECT + 1, false),
            "",
        )?;
        builder.build_conditional_branch(stack_end, stack, done)?;
        builder.position_at_end(stack);
        builder.build_call(
            runtime_function("destrier_drop_stack_object"),
            &[object.into()],
            "",
        )?;
    } else {
        builder.build_atomicrmw(AtomicRMWBinOp::Add, object, one, AtomicOrdering::Monotonic)?;
    }
    builder.build_unconditional_branch(done)?;

    builder.position_at_end(done);
    builder.build_return(None)?;
    Ok(function)
}
