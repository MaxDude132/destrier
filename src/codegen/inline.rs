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
use inkwell::values::{BasicValue, CallSiteValue, FunctionValue};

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
        call_where_rare(module, runtime, release)?;
        let copy = counting_function(module, runtime, release, true)?;
        runtime.replace_all_uses_with(copy);
        // SAFETY: nothing refers to the declaration any more.
        unsafe { runtime.delete() };
    }
    Ok(())
}

/// The calling convention of the copies that are called: they keep nearly
/// every register as it was, so a call costs its caller little more than the
/// jump (LLVM's `preserve_mostcc`).
pub(super) const PRESERVE_MOST: u32 = 14;

/// Makes counts marked `noinline` (a big `Int`'s) call a copy that keeps the
/// registers of its caller, and the code of the library's interface modules (`ui.lower`, a node of
/// one of its blocks, the drop of one of its classes...) call a copy instead
/// of having it inlined, after a look at whether there is an object at all:
/// most fields of a `Style` hold none. Inlined whole, counting makes that
/// code more than twice as big, and it is most of what LLVM works on for an
/// app or a page.
fn call_where_rare<'ctx>(
    module: &Module<'ctx>,
    runtime: FunctionValue<'ctx>,
    release: bool,
) -> Result<(), BuilderError> {
    let never = Attribute::get_named_enum_kind_id("noinline");
    let mut calls = Vec::new();
    for function in module.get_functions() {
        let name = function.get_name().to_string_lossy();
        let name = name.strip_prefix("drop.").unwrap_or(&name);
        let interface = crate::modules::is_interface_name(name);
        for block in function.get_basic_blocks() {
            for instruction in block.get_instructions() {
                if let Ok(call) = CallSiteValue::try_from(instruction)
                    && call.get_called_fn_value() == Some(runtime)
                {
                    let whole = call
                        .get_enum_attribute(AttributeLoc::Function, never)
                        .is_some();
                    if interface || whole {
                        calls.push((call, instruction, whole));
                    }
                }
            }
        }
    }
    if calls.is_empty() {
        return Ok(());
    }
    let copy = counting_function(module, runtime, release, false)?;
    copy.set_call_conventions(PRESERVE_MOST);
    let context = module.get_context();
    let checked = module.add_function(
        if release {
            "destrier.release.present"
        } else {
            "destrier.retain.present"
        },
        runtime.get_type(),
        Some(Linkage::Private),
    );
    let inline = Attribute::get_named_enum_kind_id("alwaysinline");
    checked.add_attribute(
        AttributeLoc::Function,
        context.create_enum_attribute(inline, 0),
    );
    let object = checked.get_first_param().expect("the object");
    let builder = context.create_builder();
    let entry = context.append_basic_block(checked, "entry");
    let counted = context.append_basic_block(checked, "counted");
    let done = context.append_basic_block(checked, "done");
    builder.position_at_end(entry);
    let null = builder.build_is_null(object.into_pointer_value(), "")?;
    builder.build_conditional_branch(null, done, counted)?;
    builder.position_at_end(counted);
    let call = builder.build_call(copy, &[object.into()], "")?;
    call.set_call_convention(PRESERVE_MOST);
    builder.build_unconditional_branch(done)?;
    builder.position_at_end(done);
    builder.build_return(None)?;
    for (call, instruction, whole) in calls {
        // A count marked `noinline` (a big `Int`'s) goes to the copy itself.
        let counting = if whole {
            call.set_call_convention(PRESERVE_MOST);
            copy
        } else {
            checked
        };
        // The function called is a call's last operand.
        let last = instruction.get_num_operands() - 1;
        instruction.set_operand(last, counting.as_global_value().as_pointer_value());
    }
    // LLVM reads a function nothing calls for nothing.
    if checked
        .as_global_value()
        .as_pointer_value()
        .get_first_use()
        .is_none()
    {
        // SAFETY: nothing refers to it.
        unsafe { checked.delete() };
    }
    Ok(())
}

/// Ends an object whose count was `before` a last release: the copy of
/// `destrier_release` that is called leaves it to this function.
fn ending_function<'ctx>(
    module: &Module<'ctx>,
    runtime: FunctionValue<'ctx>,
) -> Result<FunctionValue<'ctx>, BuilderError> {
    let context = module.get_context();
    let pointer = context.ptr_type(inkwell::AddressSpace::default());
    let i64_type = context.i64_type();
    let ty = context
        .void_type()
        .fn_type(&[pointer.into(), i64_type.into()], false);
    let function = module.add_function("destrier.release.end", ty, Some(Linkage::Private));
    function.set_call_conventions(PRESERVE_MOST);
    let never = Attribute::get_named_enum_kind_id("noinline");
    function.add_attribute(
        AttributeLoc::Function,
        context.create_enum_attribute(never, 0),
    );
    let object = function.get_nth_param(0).expect("the object");
    let before = function
        .get_nth_param(1)
        .expect("the count")
        .into_int_value();
    let builder = context.create_builder();
    let entry = context.append_basic_block(function, "entry");
    let free = context.append_basic_block(function, "free");
    let stack = context.append_basic_block(function, "stack");
    builder.position_at_end(entry);
    let one = i64_type.const_int(1, false);
    let last = builder.build_int_compare(IntPredicate::EQ, before, one, "")?;
    builder.build_conditional_branch(last, free, stack)?;
    for (block, name) in [
        (free, "destrier_release_last"),
        (stack, "destrier_drop_stack_object"),
    ] {
        builder.position_at_end(block);
        let ends = module
            .get_function(name)
            .unwrap_or_else(|| module.add_function(name, runtime.get_type(), None));
        builder.build_call(ends, &[object.into()], "")?;
        builder.build_return(None)?;
    }
    Ok(function)
}

/// The module's own copy of the runtime's function: marked to be inlined,
/// or never to be.
fn counting_function<'ctx>(
    module: &Module<'ctx>,
    runtime: FunctionValue<'ctx>,
    release: bool,
    inlined: bool,
) -> Result<FunctionValue<'ctx>, BuilderError> {
    let context = module.get_context();
    let name = match (release, inlined) {
        (true, true) => "destrier.release",
        (false, true) => "destrier.retain",
        (true, false) => "destrier.release.called",
        (false, false) => "destrier.retain.called",
    };
    let function = module.add_function(name, runtime.get_type(), Some(Linkage::Private));
    let inline =
        Attribute::get_named_enum_kind_id(if inlined { "alwaysinline" } else { "noinline" });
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
        if !inlined {
            // A tail call of a function of its own, so that this one saves
            // no register for the calls below.
            let kept = i64_type.const_int(STACK_OBJECT, false).const_not();
            let rest = builder.build_and(before, kept, "")?;
            let last = builder.build_int_compare(IntPredicate::EQ, rest, one, "")?;
            let end = context.append_basic_block(function, "end");
            builder.build_conditional_branch(last, end, done)?;
            builder.position_at_end(end);
            let ending = ending_function(module, runtime)?;
            let call = builder.build_call(ending, &[object.into(), before.into()], "")?;
            call.set_call_convention(PRESERVE_MOST);
            call.set_tail_call(true);
            builder.build_return(None)?;
            builder.position_at_end(done);
            builder.build_return(None)?;
            return Ok(function);
        }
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
