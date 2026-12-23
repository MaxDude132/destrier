//! Escape analysis: small objects on the stack (spec-questions item 116).
//!
//! Every object the generated code makes (a class instance, a closure) comes
//! from `destrier_allocate`, which calls `malloc`, and goes back to `free` when
//! its count reaches zero. Many objects never outlive the call that made
//! them: `difference = Vector(bx - ax, by - ay)` read by `length(difference)`
//! is dropped before `distance` returns, and so is a local `fun` handed to
//! `fold`. This pass finds such objects once LLVM has optimized the module
//! (after inlining, which puts most helpers in their caller) and gives each a
//! slot in the stack frame of the function instead.
//!
//! An object stays on the heap unless *nothing can hold it once the
//! function returns*. The pointer `destrier_allocate` gives back may only be:
//!
//! - read or written through (`load`, `store` into its fields, `getelementptr`
//!   to a field), compared, or merged with others by `phi` and `select`
//!   whose results follow the same rules;
//! - counted: `destrier_retain` and `destrier_release`;
//! - passed to a function of the program whose parameter follows the same
//!   rules (worked out for every function, see `Summaries`), or to a function
//!   of the runtime known to only borrow it while it runs (`BORROWING`).
//!
//! Anything else keeps the object on the heap: storing the pointer anywhere
//! (into another object, a list, a closure, the frame of a parallel block),
//! returning it, an indirect call, and a call the function makes as a tail
//! call (its frame is gone during that call). An allocation inside a loop of
//! the function's code gets one slot for all its passes, so it also stays on
//! the heap when a `phi` could carry the pointer into the next pass.
//!
//! The counts still run as before: a stack object starts at
//! `STACK_OBJECT + 1` and `destrier_release` runs its drop when the count
//! comes back to `STACK_OBJECT`, without `free`. So the program drops each
//! value at exactly the same moment as before; only where its memory comes
//! from changes. Since the object cannot outlive the call, its last release
//! happens before the function returns. When only the function itself counts
//! the object (no call but `destrier_retain` and `destrier_release` receives
//! it), the count becomes a local (`count_locally`): LLVM then folds the
//! counting away, and often the whole object, its fields becoming plain
//! values.

use crate::stable::{HashMap, HashSet};
use llvm_sys::LLVMCallConv;
use llvm_sys::LLVMOpcode;
use llvm_sys::core::*;
use llvm_sys::prelude::*;
use std::ffi::CStr;

/// Added to the count of an object on the stack (runtime.c `STACK_OBJECT`).
pub const STACK_OBJECT: u64 = 1 << 48;
/// The passes to run once objects moved: inline `destrier.stack_release` and
/// then the drops it calls, fold the local counts, forward stored fields to
/// their loads, remove objects nothing reads any more.
pub const CLEANUP: &str = "always-inline,function(instcombine<no-verify-fixpoint>),always-inline,globaldce,function(sroa,early-cse<memssa>,instcombine<no-verify-fixpoint>,simplifycfg,gvn,dse,instcombine<no-verify-fixpoint>,simplifycfg)";
/// How many times to run the pass (each followed by `CLEANUP`): an object
/// kept in a field of a stack object whose counting folded away becomes a
/// plain value of the function once that object's drop is inlined, and can
/// go on the stack in the next round (`start` in `Box(start, size)`).
pub const ROUNDS: usize = 3;
/// The largest object put on the stack, in bytes.
const LARGEST_OBJECT: u64 = 256;
/// The most stack one function's objects may take, in bytes, so that deep
/// recursion does not run out of stack sooner than it did.
const FUNCTION_BUDGET: u64 = 512;

/// Runtime functions that only borrow a pointer while they run, by argument
/// position: they neither keep it nor hand it to anything that does.
const BORROWING: &[(&str, u32)] = &[
    ("destrier_retain", 0),
    ("destrier_release", 0),
    // Empties a field of the object, and forgets it.
    ("destrier_give_up_field", 0),
    // Eager list and generator methods call the function value while they
    // run (on the pool for a pure function), and return once all is done.
    ("destrier_list_map", 1),
    ("destrier_list_filter", 1),
    ("destrier_list_map_bulk", 1),
    ("destrier_list_filter_bulk", 1),
    ("destrier_list_map_owned_bulk", 1),
    ("destrier_list_filter_owned_bulk", 1),
    ("destrier_list_map_keyed", 1),
    ("destrier_list_search", 1),
    ("destrier_list_sorted_by", 1),
    ("destrier_list_extreme_by", 1),
    ("destrier_list_group_by", 1),
    ("destrier_list_fold", 2),
    ("destrier_generator_fold", 2),
];

/// What the pass did.
#[derive(Debug, Default)]
pub struct Report {
    /// Allocation sites moved to the stack.
    pub moved: usize,
    /// Of those, the ones counted by a plain local instead of the runtime.
    pub local: usize,
    /// The functions they are in.
    changed: HashSet<LLVMValueRef>,
}

/// Marks the functions [`set_others_aside`] set aside.
const ASIDE: &CStr = c"destrier-aside";

/// Makes the passes run next ([`CLEANUP`]) leave alone the functions where
/// no object moved, which they would only read through: `optnone`, until
/// [`take_others_back`].
///
/// # Safety
/// `module` must be the module of `report`, unchanged since, not used by
/// anything else meanwhile.
pub unsafe fn set_others_aside(module: LLVMModuleRef, report: &Report) {
    unsafe {
        let context = LLVMGetModuleContext(module);
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            if LLVMCountBasicBlocks(function) > 0
                && !report.changed.contains(&function)
                && !has_attribute(function, b"alwaysinline")
                && !has_attribute(function, b"noinline")
            {
                for name in [&b"optnone"[..], b"noinline"] {
                    let attribute = LLVMCreateEnumAttribute(context, attribute_kind(name), 0);
                    LLVMAddAttributeAtIndex(
                        function,
                        llvm_sys::LLVMAttributeFunctionIndex,
                        attribute,
                    );
                }
                LLVMAddTargetDependentFunctionAttr(function, ASIDE.as_ptr(), c"".as_ptr());
            }
            function = LLVMGetNextFunction(function);
        }
    }
}

/// Undoes [`set_others_aside`].
///
/// # Safety
/// `module` must be a valid module, not used by anything else meanwhile.
pub unsafe fn take_others_back(module: LLVMModuleRef) {
    unsafe {
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            let (index, length) = (llvm_sys::LLVMAttributeFunctionIndex, ASIDE.count_bytes());
            let marked =
                LLVMGetStringAttributeAtIndex(function, index, ASIDE.as_ptr(), length as u32);
            if !marked.is_null() {
                for name in [&b"optnone"[..], b"noinline"] {
                    LLVMRemoveEnumAttributeAtIndex(function, index, attribute_kind(name));
                }
                LLVMRemoveStringAttributeAtIndex(function, index, ASIDE.as_ptr(), length as u32);
            }
            function = LLVMGetNextFunction(function);
        }
    }
}

fn attribute_kind(name: &[u8]) -> u32 {
    // SAFETY: LLVM reads the name's bytes and length.
    unsafe { LLVMGetEnumAttributeKindForName(name.as_ptr().cast(), name.len()) }
}

unsafe fn has_attribute(function: LLVMValueRef, name: &[u8]) -> bool {
    unsafe {
        !LLVMGetEnumAttributeAtIndex(
            function,
            llvm_sys::LLVMAttributeFunctionIndex,
            attribute_kind(name),
        )
        .is_null()
    }
}

/// Puts objects that cannot outlive their function on the stack.
///
/// # Safety
/// `module` must be a valid module, not used by anything else meanwhile.
pub unsafe fn stack_allocate(module: LLVMModuleRef) -> Report {
    let mut report = Report::default();
    unsafe {
        let Some(allocate) = named_function(module, c"destrier_allocate") else {
            return report;
        };
        let summaries = Summaries::compute(module);
        let mut sites: Vec<LLVMValueRef> = Vec::new();
        let mut use_ = LLVMGetFirstUse(allocate);
        while !use_.is_null() {
            let user = LLVMGetUser(use_);
            if is_call(user) && LLVMGetCalledValue(user) == allocate {
                sites.push(user);
            }
            use_ = LLVMGetNextUse(use_);
        }
        let mut used: HashMap<LLVMValueRef, u64> = HashMap::default();
        for call in sites {
            let block = LLVMGetInstructionParent(call);
            let function = LLVMGetBasicBlockParent(block);
            let Some(size) = constant(LLVMGetOperand(call, 0)) else {
                continue;
            };
            let budget = used.entry(function).or_insert(0);
            if size > LARGEST_OBJECT || *budget + size > FUNCTION_BUDGET {
                continue;
            }
            let mut walk = Walk::new(&summaries, true);
            if !walk.pointer(call) {
                continue;
            }
            // In a loop, one slot serves every pass: fine when nothing
            // carries the pointer from one pass to the next, which takes a
            // `phi` (a use not dominated by this pass's allocation reads the
            // value through one).
            if walk.merged && in_loop(block) {
                continue;
            }
            *budget += size;
            let moved = move_to_stack(module, call, size, &walk.calls);
            if walk.local {
                count_locally(module, &moved, &walk.counts);
                report.local += 1;
            }
            erase(moved);
            report.changed.insert(function);
            report.moved += 1;
        }
    }
    report
}

unsafe fn named_function(module: LLVMModuleRef, name: &CStr) -> Option<LLVMValueRef> {
    let function = unsafe { LLVMGetNamedFunction(module, name.as_ptr()) };
    (!function.is_null()).then_some(function)
}

unsafe fn is_call(value: LLVMValueRef) -> bool {
    unsafe { !LLVMIsACallInst(value).is_null() }
}

unsafe fn constant(value: LLVMValueRef) -> Option<u64> {
    unsafe {
        if LLVMIsAConstantInt(value).is_null() {
            return None;
        }
        Some(LLVMConstIntGetZExtValue(value))
    }
}

unsafe fn name_of(value: LLVMValueRef) -> String {
    unsafe {
        let mut length = 0;
        let pointer = LLVMGetValueName2(value, &mut length);
        let bytes = std::slice::from_raw_parts(pointer as *const u8, length);
        String::from_utf8_lossy(bytes).into_owned()
    }
}

unsafe fn successors(block: LLVMBasicBlockRef) -> Vec<LLVMBasicBlockRef> {
    unsafe {
        let terminator = LLVMGetBasicBlockTerminator(block);
        if terminator.is_null() {
            return Vec::new();
        }
        (0..LLVMGetNumSuccessors(terminator))
            .map(|index| LLVMGetSuccessor(terminator, index))
            .collect()
    }
}

/// Whether the block can run again before the function returns.
unsafe fn in_loop(block: LLVMBasicBlockRef) -> bool {
    unsafe {
        let mut seen = HashSet::default();
        let mut stack = successors(block);
        while let Some(next) = stack.pop() {
            if next == block {
                return true;
            }
            if seen.insert(next) {
                stack.extend(successors(next));
            }
        }
        false
    }
}

/// Whether a call is a tail call that LLVM must turn into a jump: a
/// `fastcc` call marked `tail` right before the `ret` (`-tailcallopt`).
unsafe fn replaces_frame(call: LLVMValueRef) -> bool {
    unsafe {
        if LLVMIsTailCall(call) == 0
            || LLVMGetInstructionCallConv(call) != LLVMCallConv::LLVMFastCallConv as u32
        {
            return false;
        }
        let next = LLVMGetNextInstruction(call);
        !next.is_null() && LLVMGetInstructionOpcode(next) == LLVMOpcode::LLVMRet
    }
}

/// For each function of the program, which pointer parameters it may keep
/// past its return (by `Walk`'s rules), found by iterating to a fixed point
/// from "keeps none".
struct Summaries {
    keeps: HashMap<LLVMValueRef, Vec<bool>>,
}

impl Summaries {
    unsafe fn compute(module: LLVMModuleRef) -> Summaries {
        let mut summaries = Summaries {
            keeps: HashMap::default(),
        };
        unsafe {
            let mut functions = Vec::new();
            let mut function = LLVMGetFirstFunction(module);
            while !function.is_null() {
                if LLVMIsDeclaration(function) == 0 {
                    // Only pointers can be kept; other parameters count as
                    // kept so that no walk looks at them.
                    let keeps = (0..LLVMCountParams(function))
                        .map(|index| {
                            let kind = LLVMGetTypeKind(LLVMTypeOf(LLVMGetParam(function, index)));
                            kind != llvm_sys::LLVMTypeKind::LLVMPointerTypeKind
                        })
                        .collect();
                    summaries.keeps.insert(function, keeps);
                    functions.push(function);
                }
                function = LLVMGetNextFunction(function);
            }
            loop {
                let mut changed = false;
                for &function in &functions {
                    for index in 0..LLVMCountParams(function) {
                        if summaries.keeps[&function][index as usize] {
                            continue;
                        }
                        let parameter = LLVMGetParam(function, index);
                        let mut walk = Walk::new(&summaries, false);
                        if !walk.pointer(parameter) {
                            summaries.keeps.get_mut(&function).expect("listed")[index as usize] =
                                true;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        summaries
    }

    /// Whether `function`, called with a pointer as argument `index`, only
    /// borrows it.
    unsafe fn borrows(&self, function: LLVMValueRef, index: u32) -> bool {
        if let Some(keeps) = self.keeps.get(&function) {
            return !keeps.get(index as usize).copied().unwrap_or(true);
        }
        let name = unsafe { name_of(function) };
        if name.starts_with("llvm.lifetime.") {
            return true;
        }
        BORROWING
            .iter()
            .any(|(borrower, position)| *borrower == name && *position == index)
    }
}

/// Follows every use of a pointer, answering whether it stays within the
/// function (and the calls it makes).
struct Walk<'summaries> {
    summaries: &'summaries Summaries,
    /// Walking from an allocation, not a parameter: tail calls that replace
    /// the frame keep the pointer.
    allocation: bool,
    seen: HashSet<LLVMValueRef>,
    /// The calls the pointer is passed to, whose `tail` marks must go once
    /// the object is in the frame.
    calls: Vec<LLVMValueRef>,
    /// A `phi` or `select` mixes the pointer with another one.
    merged: bool,
    /// Only this function counts the object: nothing but `destrier_retain`
    /// and `destrier_release` (`counts`, `true` for a retain) receives the
    /// pointer, and it is not `merged`.
    local: bool,
    counts: Vec<(LLVMValueRef, bool)>,
}

impl<'summaries> Walk<'summaries> {
    fn new(summaries: &'summaries Summaries, allocation: bool) -> Self {
        Walk {
            summaries,
            allocation,
            seen: HashSet::default(),
            calls: Vec::new(),
            merged: false,
            local: true,
            counts: Vec::new(),
        }
    }

    /// `pointer` points at the start of the object.
    unsafe fn pointer(&mut self, pointer: LLVMValueRef) -> bool {
        if !self.seen.insert(pointer) {
            return true;
        }
        unsafe {
            let mut use_ = LLVMGetFirstUse(pointer);
            while !use_.is_null() {
                if !self.use_of(pointer, LLVMGetUser(use_), true) {
                    return false;
                }
                use_ = LLVMGetNextUse(use_);
            }
        }
        true
    }

    /// `pointer` points inside the object (at a field).
    unsafe fn inside(&mut self, pointer: LLVMValueRef) -> bool {
        if !self.seen.insert(pointer) {
            return true;
        }
        unsafe {
            let mut use_ = LLVMGetFirstUse(pointer);
            while !use_.is_null() {
                if !self.use_of(pointer, LLVMGetUser(use_), false) {
                    return false;
                }
                use_ = LLVMGetNextUse(use_);
            }
        }
        true
    }

    unsafe fn follow(&mut self, value: LLVMValueRef, start: bool) -> bool {
        unsafe {
            if start {
                self.pointer(value)
            } else {
                self.inside(value)
            }
        }
    }

    unsafe fn use_of(&mut self, pointer: LLVMValueRef, user: LLVMValueRef, start: bool) -> bool {
        unsafe {
            if LLVMIsAInstruction(user).is_null() {
                return false;
            }
            match LLVMGetInstructionOpcode(user) {
                LLVMOpcode::LLVMLoad => true,
                // Storing into the object is fine; storing the pointer
                // somewhere is not.
                LLVMOpcode::LLVMStore => LLVMGetOperand(user, 0) != pointer,
                LLVMOpcode::LLVMICmp => true,
                LLVMOpcode::LLVMGetElementPtr => {
                    if LLVMGetOperand(user, 0) != pointer {
                        return false;
                    }
                    self.inside(user)
                }
                LLVMOpcode::LLVMPHI => {
                    self.merged = true;
                    self.local = false;
                    self.follow(user, start)
                }
                LLVMOpcode::LLVMSelect => {
                    if LLVMGetOperand(user, 0) == pointer {
                        return false;
                    }
                    self.merged = true;
                    self.local = false;
                    self.follow(user, start)
                }
                LLVMOpcode::LLVMCall => self.call(pointer, user, start),
                _ => false,
            }
        }
    }

    unsafe fn call(&mut self, pointer: LLVMValueRef, call: LLVMValueRef, start: bool) -> bool {
        unsafe {
            let callee = LLVMGetCalledValue(call);
            if callee == pointer || LLVMIsAFunction(callee).is_null() {
                return false;
            }
            let name = name_of(callee);
            if self.allocation && replaces_frame(call) {
                return false;
            }
            let memory = name.starts_with("llvm.memcpy.")
                || name.starts_with("llvm.memmove.")
                || name.starts_with("llvm.memset.")
                || name.starts_with("llvm.lifetime.");
            if !memory {
                if !start {
                    return false;
                }
                let arguments = LLVMGetNumArgOperands(call);
                if (name == "destrier_retain" || name == "destrier_release") && arguments == 1 {
                    self.counts.push((call, name == "destrier_retain"));
                } else {
                    self.local = false;
                }
                for index in 0..arguments {
                    if LLVMGetOperand(call, index) == pointer
                        && !self.summaries.borrows(callee, index)
                    {
                        return false;
                    }
                }
            }
            self.calls.push(call);
            true
        }
    }
}

/// An allocation moved to the stack: its slot, and the call it replaced
/// (still in place, for `count_locally`, until `erase`).
struct Moved {
    call: LLVMValueRef,
    slot: LLVMValueRef,
    drop: LLVMValueRef,
}

unsafe fn erase(moved: Moved) {
    unsafe { LLVMInstructionEraseFromParent(moved.call) };
}

/// Gives the object a slot in the function's entry block, in place of the
/// allocation.
unsafe fn move_to_stack(
    module: LLVMModuleRef,
    call: LLVMValueRef,
    size: u64,
    calls: &[LLVMValueRef],
) -> Moved {
    unsafe {
        let context = LLVMGetModuleContext(module);
        let builder = LLVMCreateBuilderInContext(context);
        let block = LLVMGetInstructionParent(call);
        let function = LLVMGetBasicBlockParent(block);
        let entry = LLVMGetEntryBasicBlock(function);
        let first = LLVMGetFirstInstruction(entry);
        LLVMPositionBuilder(builder, entry, first);
        let i8_type = LLVMInt8TypeInContext(context);
        let i64_type = LLVMInt64TypeInContext(context);
        let slot_type = LLVMArrayType2(i8_type, size);
        let slot = LLVMBuildAlloca(builder, slot_type, c"object".as_ptr());
        LLVMSetAlignment(slot, 16);
        // The header, where the allocation was: the count, then the drop.
        LLVMPositionBuilderBefore(builder, call);
        let count = LLVMConstInt(i64_type, STACK_OBJECT + 1, 0);
        let store = LLVMBuildStore(builder, count, slot);
        LLVMSetAlignment(store, 8);
        let drop_field = LLVMBuildInBoundsGEP2(
            builder,
            i8_type,
            slot,
            [LLVMConstInt(i64_type, 8, 0)].as_mut_ptr(),
            1,
            c"".as_ptr(),
        );
        let drop = LLVMGetOperand(call, 1);
        let store = LLVMBuildStore(builder, drop, drop_field);
        LLVMSetAlignment(store, 8);
        LLVMReplaceAllUsesWith(call, slot);
        // A call marked `tail` promises not to touch the caller's frame.
        for &user in calls {
            LLVMSetTailCall(user, 0);
        }
        LLVMDisposeBuilder(builder);
        Moved { call, slot, drop }
    }
}

/// Counts an object only this function counts in a local of its own, which
/// LLVM then follows like any other value: `destrier_retain` becomes an
/// addition, `destrier_release` a subtraction that runs the drop at
/// `STACK_OBJECT`. With the count known at each point, the additions and the
/// test fold away, and the drop runs right where the last release was.
unsafe fn count_locally(module: LLVMModuleRef, moved: &Moved, counts: &[(LLVMValueRef, bool)]) {
    unsafe {
        let context = LLVMGetModuleContext(module);
        let builder = LLVMCreateBuilderInContext(context);
        let i64_type = LLVMInt64TypeInContext(context);
        let block = LLVMGetInstructionParent(moved.call);
        let function = LLVMGetBasicBlockParent(block);
        let entry = LLVMGetEntryBasicBlock(function);
        LLVMPositionBuilder(builder, entry, LLVMGetFirstInstruction(entry));
        let counter = LLVMBuildAlloca(builder, i64_type, c"count".as_ptr());
        LLVMPositionBuilderBefore(builder, moved.call);
        LLVMBuildStore(
            builder,
            LLVMConstInt(i64_type, STACK_OBJECT + 1, 0),
            counter,
        );
        let release = stack_release(module);
        // The drop's loads then meet the stores that made the object, so
        // what the fields held becomes plain values of this function too.
        if !LLVMIsAFunction(moved.drop).is_null() {
            let kind = LLVMGetEnumAttributeKindForName(c"alwaysinline".as_ptr(), 12);
            let attribute = LLVMCreateEnumAttribute(context, kind, 0);
            LLVMAddAttributeAtIndex(moved.drop, llvm_sys::LLVMAttributeFunctionIndex, attribute);
        }
        for &(call, retain) in counts {
            LLVMPositionBuilderBefore(builder, call);
            if retain {
                let count = LLVMBuildLoad2(builder, i64_type, counter, c"".as_ptr());
                let more = LLVMBuildAdd(builder, count, LLVMConstInt(i64_type, 1, 0), c"".as_ptr());
                LLVMBuildStore(builder, more, counter);
            } else {
                let mut arguments = [counter, moved.slot, moved.drop];
                LLVMBuildCall2(
                    builder,
                    LLVMGlobalGetValueType(release),
                    release,
                    arguments.as_mut_ptr(),
                    3,
                    c"".as_ptr(),
                );
            }
            LLVMInstructionEraseFromParent(call);
        }
        LLVMDisposeBuilder(builder);
    }
}

/// `void destrier.stack_release(ptr count, ptr object, ptr drop)`, inlined
/// everywhere: takes one from the count and runs the drop (if any) when the
/// count reaches `STACK_OBJECT`.
unsafe fn stack_release(module: LLVMModuleRef) -> LLVMValueRef {
    unsafe {
        if let Some(function) = named_function(module, c"destrier.stack_release") {
            return function;
        }
        let context = LLVMGetModuleContext(module);
        let i64_type = LLVMInt64TypeInContext(context);
        let pointer = LLVMPointerTypeInContext(context, 0);
        let void = LLVMVoidTypeInContext(context);
        let mut parameters = [pointer, pointer, pointer];
        let function_type = LLVMFunctionType(void, parameters.as_mut_ptr(), 3, 0);
        let function = LLVMAddFunction(module, c"destrier.stack_release".as_ptr(), function_type);
        LLVMSetLinkage(function, llvm_sys::LLVMLinkage::LLVMPrivateLinkage);
        let kind = LLVMGetEnumAttributeKindForName(c"alwaysinline".as_ptr(), 12);
        let attribute = LLVMCreateEnumAttribute(context, kind, 0);
        LLVMAddAttributeAtIndex(function, llvm_sys::LLVMAttributeFunctionIndex, attribute);
        let builder = LLVMCreateBuilderInContext(context);
        let entry = LLVMAppendBasicBlockInContext(context, function, c"entry".as_ptr());
        let run = LLVMAppendBasicBlockInContext(context, function, c"drop".as_ptr());
        let done = LLVMAppendBasicBlockInContext(context, function, c"done".as_ptr());
        LLVMPositionBuilderAtEnd(builder, entry);
        let counter = LLVMGetParam(function, 0);
        let object = LLVMGetParam(function, 1);
        let drop = LLVMGetParam(function, 2);
        let count = LLVMBuildLoad2(builder, i64_type, counter, c"".as_ptr());
        let less = LLVMBuildSub(builder, count, LLVMConstInt(i64_type, 1, 0), c"".as_ptr());
        LLVMBuildStore(builder, less, counter);
        let zero = LLVMBuildICmp(
            builder,
            llvm_sys::LLVMIntPredicate::LLVMIntEQ,
            less,
            LLVMConstInt(i64_type, STACK_OBJECT, 0),
            c"".as_ptr(),
        );
        let some = LLVMBuildIsNotNull(builder, drop, c"".as_ptr());
        let both = LLVMBuildAnd(builder, zero, some, c"".as_ptr());
        LLVMBuildCondBr(builder, both, run, done);
        LLVMPositionBuilderAtEnd(builder, run);
        let mut arguments = [object];
        let drop_type = LLVMFunctionType(void, [pointer].as_mut_ptr(), 1, 0);
        LLVMBuildCall2(
            builder,
            drop_type,
            drop,
            arguments.as_mut_ptr(),
            1,
            c"".as_ptr(),
        );
        LLVMBuildBr(builder, done);
        LLVMPositionBuilderAtEnd(builder, done);
        LLVMBuildRetVoid(builder);
        LLVMDisposeBuilder(builder);
        function
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inkwell::context::Context;
    use inkwell::memory_buffer::MemoryBuffer;

    const DECLARATIONS: &str = r#"
declare ptr @destrier_allocate(i64, ptr)
declare void @destrier_retain(ptr)
declare void @destrier_release(ptr)
declare void @destrier_list_map(ptr, ptr, ptr, ptr, ptr)
declare ptr @destrier_generator_map(ptr, ptr, ptr, ptr, ptr)
declare void @unknown(ptr)
define private void @drop.thing(ptr %object) {
  ret void
}
"#;

    /// Runs the pass on a module made of `body` and the declarations.
    fn report(body: &str) -> (Report, String) {
        let context = Context::create();
        let text = format!("{DECLARATIONS}\n{body}");
        let buffer = MemoryBuffer::create_from_memory_range_copy(text.as_bytes(), "test");
        let module = context
            .create_module_from_ir(buffer)
            .unwrap_or_else(|error| panic!("{}", error.to_string()));
        let report = unsafe { stack_allocate(module.as_mut_ptr()) };
        module
            .verify()
            .unwrap_or_else(|error| panic!("{}", error.to_string()));
        (report, module.print_to_string().to_string())
    }

    #[test]
    fn an_object_only_this_function_counts_is_counted_locally() {
        let (report, text) = report(
            r#"
define i64 @f(i64 %x) {
  %object = call ptr @destrier_allocate(i64 24, ptr @drop.thing)
  %field = getelementptr i8, ptr %object, i64 16
  store i64 %x, ptr %field
  call void @destrier_retain(ptr %object)
  %value = load i64, ptr %field
  call void @destrier_release(ptr %object)
  call void @destrier_release(ptr %object)
  ret i64 %value
}"#,
        );
        assert_eq!((report.moved, report.local), (1, 1));
        assert!(!text.contains("call void @destrier_release"), "{text}");
        assert!(text.contains("@destrier.stack_release"), "{text}");
    }

    #[test]
    fn returned_or_stored_objects_stay_on_the_heap() {
        let (returned, _) = report(
            r#"
define ptr @f() {
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  ret ptr %object
}"#,
        );
        assert_eq!(returned.moved, 0);
        let (stored, _) = report(
            r#"
define void @f(ptr %into) {
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  store ptr %object, ptr %into
  ret void
}"#,
        );
        assert_eq!(stored.moved, 0);
        let (unknown, _) = report(
            r#"
define void @f() {
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  call void @unknown(ptr %object)
  call void @destrier_release(ptr %object)
  ret void
}"#,
        );
        assert_eq!(unknown.moved, 0);
    }

    #[test]
    fn functions_of_the_program_are_followed() {
        let helpers = r#"
define private i64 @reads(ptr %thing) {
  %field = getelementptr i8, ptr %thing, i64 16
  %value = load i64, ptr %field
  call void @destrier_release(ptr %thing)
  ret i64 %value
}
define private void @keeps(ptr %thing, ptr %into) {
  store ptr %thing, ptr %into
  ret void
}
define private i64 @recursive(ptr %thing, i64 %n) {
  %stop = icmp eq i64 %n, 0
  br i1 %stop, label %done, label %again
again:
  %less = sub i64 %n, 1
  %value = call i64 @recursive(ptr %thing, i64 %less)
  ret i64 %value
done:
  ret i64 0
}
"#;
        let (borrowed, text) = report(&format!(
            r#"{helpers}
define i64 @f() {{
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  %a = call i64 @recursive(ptr %object, i64 3)
  %b = tail call i64 @reads(ptr %object)
  ret i64 %b
}}"#
        ));
        assert_eq!((borrowed.moved, borrowed.local), (1, 0));
        assert!(!text.contains("tail call i64 @reads"), "{text}");
        let (kept, _) = report(&format!(
            r#"{helpers}
define void @f(ptr %into) {{
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  call void @keeps(ptr %object, ptr %into)
  ret void
}}"#
        ));
        assert_eq!(kept.moved, 0);
    }

    #[test]
    fn eager_runtime_methods_borrow_lazy_ones_keep() {
        let (eager, _) = report(
            r#"
define void @f(ptr %list) {
  %closure = call ptr @destrier_allocate(i64 24, ptr null)
  call void @destrier_list_map(ptr %list, ptr %closure, ptr null, ptr null, ptr null)
  call void @destrier_release(ptr %closure)
  ret void
}"#,
        );
        assert_eq!(eager.moved, 1);
        let (lazy, _) = report(
            r#"
define ptr @f(ptr %generator) {
  %closure = call ptr @destrier_allocate(i64 24, ptr null)
  %mapped = call ptr @destrier_generator_map(ptr %generator, ptr %closure, ptr null, ptr null, ptr null)
  call void @destrier_release(ptr %closure)
  ret ptr %mapped
}"#,
        );
        assert_eq!(lazy.moved, 0);
    }

    #[test]
    fn a_tail_call_that_replaces_the_frame_keeps_the_object_on_the_heap() {
        let (report, _) = report(
            r#"
define private fastcc i64 @reads(ptr %thing) {
  %value = load i64, ptr %thing
  ret i64 %value
}
define fastcc i64 @f() {
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  %value = tail call fastcc i64 @reads(ptr %object)
  ret i64 %value
}"#,
        );
        assert_eq!(report.moved, 0);
    }

    #[test]
    fn loops_get_a_slot_unless_a_phi_carries_the_pointer() {
        let (fresh, _) = report(
            r#"
define void @f(i64 %n) {
entry:
  br label %loop
loop:
  %i = phi i64 [ 0, %entry ], [ %next, %loop ]
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  call void @destrier_release(ptr %object)
  %next = add i64 %i, 1
  %more = icmp slt i64 %next, %n
  br i1 %more, label %loop, label %done
done:
  ret void
}"#,
        );
        assert_eq!(fresh.moved, 1);
        let (carried, _) = report(
            r#"
define void @f(i64 %n) {
entry:
  %first = call ptr @destrier_allocate(i64 24, ptr null)
  br label %loop
loop:
  %i = phi i64 [ 0, %entry ], [ %next, %loop ]
  %previous = phi ptr [ %first, %entry ], [ %object, %loop ]
  %object = call ptr @destrier_allocate(i64 24, ptr null)
  call void @destrier_release(ptr %previous)
  %next = add i64 %i, 1
  %more = icmp slt i64 %next, %n
  br i1 %more, label %loop, label %done
done:
  call void @destrier_release(ptr %object)
  ret void
}"#,
        );
        // `%first` is outside the loop; `%object` is carried by the phi.
        assert_eq!((carried.moved, carried.local), (1, 0));
    }

    #[test]
    fn large_objects_stay_on_the_heap() {
        let (report, _) = report(
            r#"
define void @f() {
  %object = call ptr @destrier_allocate(i64 4096, ptr null)
  call void @destrier_release(ptr %object)
  ret void
}"#,
        );
        assert_eq!(report.moved, 0);
    }
}
