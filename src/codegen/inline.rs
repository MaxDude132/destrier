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

/// The runtime's count of reasons for other threads to touch objects
/// (`destrier_sharing` in `runtime/runtime.c`): while it is zero, a count
/// changes with a plain load and store instead of a locked step.
const SHARING: &str = "destrier_sharing";

/// The passes that inline the copies and tidy up after them. A count marked
/// `noinline` at its call (a big `Int`'s) stays a call.
pub const INLINE: &str = "always-inline,function(instcombine<no-verify-fixpoint>,simplifycfg)";

/// Replaces every call of the runtime's `destrier_retain` and `destrier_release`
/// by a call of the module's own copy, marked to be inlined (run [`INLINE`]
/// next). The copies behave like the runtime's (`runtime/runtime.c`,
/// "Objects"): nothing for a null pointer or a constant object (negative
/// count); otherwise a plain load and store of the count when no other
/// thread can touch objects (`destrier_sharing` is zero), or one atomic step. A release that leaves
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
        if std::env::var_os("DESTRIER_FULL_COUNTING").is_some() {
            let copy = counting_function(module, runtime, release)?;
            runtime.replace_all_uses_with(copy);
            // SAFETY: nothing refers to the declaration any more.
            unsafe { runtime.delete() };
        } else {
            let (copy, slow) = short_counting_function(module, runtime, release)?;
            runtime.replace_all_uses_with(copy);
            // The copy's own call of the runtime, made a call of the copy
            // by the line above, goes back to the runtime.
            let callee = slow.get_num_operands() - 1;
            slow.set_operand(callee, runtime.as_global_value().as_pointer_value());
        }
    }
    Ok(())
}

/// The short copy: only the common case inline (one thread runs, the count
/// is not the last one), every other case a call of the runtime's function,
/// which does the whole check again. Returns the copy and that call.
fn short_counting_function<'ctx>(
    module: &Module<'ctx>,
    runtime: FunctionValue<'ctx>,
    release: bool,
) -> Result<(FunctionValue<'ctx>, inkwell::values::InstructionValue<'ctx>), BuilderError> {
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
    let i32_type = context.i32_type();
    let builder = context.create_builder();
    let entry = context.append_basic_block(function, "entry");
    let counted = context.append_basic_block(function, "counted");
    let fast = context.append_basic_block(function, "fast");
    let slow = context.append_basic_block(function, "slow");
    let done = context.append_basic_block(function, "done");
    let object = function
        .get_first_param()
        .expect("the object")
        .into_pointer_value();

    builder.position_at_end(entry);
    let null = builder.build_is_null(object, "")?;
    builder.build_conditional_branch(null, done, counted)?;

    builder.position_at_end(counted);
    let sharing_global = module.get_global(SHARING).unwrap_or_else(|| {
        let global = module.add_global(i32_type, None, SHARING);
        global.set_linkage(Linkage::External);
        global
    });
    let sharing = builder
        .build_load(i32_type, sharing_global.as_pointer_value(), "sharing")?
        .into_int_value();
    let sharing_load = sharing.as_instruction().expect("a load is an instruction");
    sharing_load
        .set_atomic_ordering(AtomicOrdering::Acquire)
        .expect("an atomic load");
    sharing_load.set_alignment(4).expect("an aligned load");
    let count = builder
        .build_load(i64_type, object, "count")?
        .into_int_value();
    let load = count.as_instruction().expect("a load is an instruction");
    load.set_atomic_ordering(AtomicOrdering::Monotonic)
        .expect("an atomic load");
    load.set_alignment(8).expect("an aligned load");
    let alone = builder.build_int_compare(IntPredicate::EQ, sharing, i32_type.const_zero(), "")?;
    let one = i64_type.const_int(1, false);
    // Retain: any count from 0 up (a constant object's is negative).
    // Release: above 1, and not a stack object's last count.
    let plain = if release {
        let above = builder.build_int_compare(IntPredicate::SGT, count, one, "")?;
        let not_stack = builder.build_int_compare(
            IntPredicate::NE,
            count,
            i64_type.const_int(STACK_OBJECT + 1, false),
            "",
        )?;
        let both = builder.build_and(above, not_stack, "")?;
        builder.build_and(alone, both, "")?
    } else {
        let counted = builder.build_int_compare(IntPredicate::SGE, count, i64_type.const_zero(), "")?;
        builder.build_and(alone, counted, "")?
    };
    let branch = builder.build_conditional_branch(plain, fast, slow)?;
    let weights = context.metadata_node(&[
        context.metadata_string("branch_weights").into(),
        i32_type.const_int(2000, false).into(),
        i32_type.const_int(1, false).into(),
    ]);
    branch
        .set_metadata(weights, context.get_kind_id("prof"))
        .expect("branch weights");

    builder.position_at_end(fast);
    let changed = if release {
        builder.build_int_sub(count, one, "")?
    } else {
        builder.build_int_add(count, one, "")?
    };
    let store = builder.build_store(object, changed)?;
    store
        .set_atomic_ordering(AtomicOrdering::Monotonic)
        .expect("an atomic store");
    store.set_alignment(8).expect("an aligned store");
    builder.build_unconditional_branch(done)?;

    builder.position_at_end(slow);
    let call = builder.build_call(runtime, &[object.into()], "")?;
    builder.build_unconditional_branch(done)?;

    builder.position_at_end(done);
    builder.build_return(None)?;
    let call = {
        use inkwell::values::AsValueRef;
        // SAFETY: a call site is an instruction.
        unsafe { inkwell::values::InstructionValue::new(call.as_value_ref()) }
    };
    Ok((function, call))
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
    // Read first: once it is zero, every count before is seen.
    let sharing_global = module.get_global(SHARING).unwrap_or_else(|| {
        let global = module.add_global(context.i32_type(), None, SHARING);
        global.set_linkage(Linkage::External);
        global
    });
    let sharing = builder
        .build_load(
            context.i32_type(),
            sharing_global.as_pointer_value(),
            "sharing",
        )?
        .into_int_value();
    let sharing_load = sharing.as_instruction().expect("a load is an instruction");
    sharing_load
        .set_atomic_ordering(AtomicOrdering::Acquire)
        .expect("an atomic load");
    sharing_load.set_alignment(4).expect("an aligned load");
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
    let alone_block = context.append_basic_block(function, "alone");
    let shared_block = context.append_basic_block(function, "shared");
    let alone = builder.build_int_compare(
        IntPredicate::EQ,
        sharing,
        context.i32_type().const_zero(),
        "",
    )?;
    builder.build_conditional_branch(alone, alone_block, shared_block)?;
    // Alone: a plain load and store (still atomic, so that the compiler
    // keeps them as they are, but with no locked step).
    let plain_store = |value| -> Result<(), BuilderError> {
        let store = builder.build_store(object, value)?;
        store
            .set_atomic_ordering(AtomicOrdering::Monotonic)
            .expect("an atomic store");
        store.set_alignment(8).expect("an aligned store");
        Ok(())
    };
    if release {
        builder.position_at_end(alone_block);
        let lower = builder.build_int_sub(count, one, "")?;
        plain_store(lower)?;
        let check = context.append_basic_block(function, "check");
        builder.build_unconditional_branch(check)?;
        builder.position_at_end(shared_block);
        let shared_before = builder.build_atomicrmw(
            AtomicRMWBinOp::Sub,
            object,
            one,
            AtomicOrdering::AcquireRelease,
        )?;
        builder.build_unconditional_branch(check)?;
        builder.position_at_end(check);
        let before = builder.build_phi(i64_type, "before")?;
        before.add_incoming(&[(&count, alone_block), (&shared_before, shared_block)]);
        let before = before.as_basic_value().into_int_value();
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
        builder.build_unconditional_branch(done)?;
    } else {
        builder.position_at_end(alone_block);
        let higher = builder.build_int_add(count, one, "")?;
        plain_store(higher)?;
        builder.build_unconditional_branch(done)?;
        builder.position_at_end(shared_block);
        builder.build_atomicrmw(AtomicRMWBinOp::Add, object, one, AtomicOrdering::Monotonic)?;
        builder.build_unconditional_branch(done)?;
    }

    builder.position_at_end(done);
    builder.build_return(None)?;
    Ok(function)
}
