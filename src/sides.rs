//! Optimizing a big program in pieces, on several threads, and keeping each
//! optimized piece in the cache.
//!
//! LLVM optimizes a module on one thread, and in a program with a `ui` app
//! nearly all of that module is the library's: the same code again after
//! each edit of the program's own. So the generated module is divided into
//! *sides*: the program's own functions with the rest of the library
//! ([`OWN`]), and [`LIBRARY_SIDES`] sides of the interface modules' functions
//! (`ui`, `graphics`...). Each side is optimized as a module of its own, and
//! the optimized sides are linked back into one module, which goes on as if
//! it had been optimized whole.
//!
//! What a side loses is seeing the others' functions. A small function that
//! a side calls (`IMPORTED` instructions at most) is copied into it, only to
//! be inlined there, as in LLVM's own "thin" link-time optimization. The
//! calls between the program and the interface modules are otherwise few and
//! big (`view`, `update`, drawing a frame).
//!
//! A side is kept in the cache under a hash of its code before it is
//! optimized. For that hash to stay the same after an edit elsewhere, a side
//! names nothing it does not use, and a text several sides use is named
//! after its content rather than after the order it was made in.

use crate::stable::{HashMap, HashSet};
use inkwell::context::{AsContextRef, Context};
use inkwell::memory_buffer::MemoryBuffer;
use inkwell::module::Module;
use llvm_sys::bit_reader::LLVMGetBitcodeModuleInContext2;
use llvm_sys::core::*;
use llvm_sys::prelude::*;
use llvm_sys::{LLVMLinkage, LLVMValueKind, LLVMVisibility};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The side of the program's own functions.
const OWN: usize = 0;
/// The most sides the framework modules' functions are spread over, and
/// about how many instructions each has at least. This does not depend on the
/// computer, so that the cache keeps serving the same sides.
const LIBRARY_SIDES: usize = 4;
const SIDE_SIZE: usize = 10_000;
const SIDES: usize = LIBRARY_SIDES + 1;

/// Below this many instructions of the interface modules, the program is
/// optimized whole.
const WORTH_DIVIDING: usize = 10_000;

/// The biggest function copied into the sides that call it, in instructions,
/// and how many calls deep.
const IMPORTED: usize = 60;
const IMPORTED_DEPTH: usize = 3;

/// A set of sides, one bit each.
type Mask = u32;

/// A function optimizing one side.
pub trait Optimize: for<'a> Fn(&'a Context, &Module<'a>) -> Result<(), String> + Sync {}
impl<F: for<'a> Fn(&'a Context, &Module<'a>) -> Result<(), String> + Sync> Optimize for F {}

/// Gives a closure the type [`optimize`] takes.
pub fn optimizing<F: for<'a> Fn(&'a Context, &Module<'a>) -> Result<(), String> + Sync>(
    optimize: F,
) -> F {
    optimize
}

/// Optimizes `module` in sides with `optimize` and returns the module they
/// make together; `None` when the program is better optimized whole.
/// `cached` and `keep` read and fill the cache by name, and `key` hashes a
/// side's code with everything else its optimization depends on.
pub fn optimize<'ctx>(
    context: &'ctx Context,
    module: &Module<'ctx>,
    optimize: &impl Optimize,
    key: &(dyn Fn(&[u8]) -> u64 + Sync),
    cached: &(dyn Fn(&str) -> Option<PathBuf> + Sync),
    keep: &(dyn Fn(&[u8], &str) + Sync),
) -> Result<Option<Module<'ctx>>, String> {
    if std::env::var("DESTRIER_OPTIMIZE_WHOLE").is_ok_and(|value| value == "1") {
        return Ok(None);
    }
    // SAFETY: the module is valid and only this thread uses it.
    let Some(plan) = (unsafe { Plan::of(module.as_mut_ptr()) }) else {
        return Ok(None);
    };
    let bitcode = module.write_bitcode_to_memory().as_slice().to_vec();
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get());
    let next = AtomicUsize::new(0);
    type Side = Result<Vec<u8>, String>;
    let optimized: Mutex<Vec<Option<Side>>> = Mutex::new((0..SIDES).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(SIDES) {
            scope.spawn(|| {
                loop {
                    let side = next.fetch_add(1, Ordering::Relaxed);
                    if side >= SIDES {
                        break;
                    }
                    let result = optimized_side(&bitcode, side, &plan, optimize, key, cached, keep);
                    if let Ok(mut optimized) = optimized.lock() {
                        optimized[side] = Some(result);
                    }
                }
            });
        }
    });
    let optimized = optimized
        .into_inner()
        .map_err(|_| "optimizing the program stopped unexpectedly".to_string())?;
    let mut whole: Option<Module<'ctx>> = None;
    for side in optimized {
        let code = side.unwrap_or_else(|| Err("a side was not optimized".to_string()))?;
        let buffer = MemoryBuffer::create_from_memory_range_copy(&code, "side");
        let side = Module::parse_bitcode_from_buffer(&buffer, context)
            .map_err(|error| format!("LLVM could not read a side back: {error}"))?;
        match &whole {
            None => whole = Some(side),
            Some(whole) => whole
                .link_in_module(side)
                .map_err(|error| format!("LLVM could not join the program's sides: {error}"))?,
        }
    }
    let whole = whole.ok_or("no side was optimized")?;
    // SAFETY: as above.
    unsafe { plan.make_private(whole.as_mut_ptr()) };
    Ok(Some(whole))
}

/// Side `side` of the module in `bitcode`, optimized, as bitcode.
fn optimized_side(
    bitcode: &[u8],
    side: usize,
    plan: &Plan,
    optimize: &impl Optimize,
    key: &(dyn Fn(&[u8]) -> u64 + Sync),
    cached: &(dyn Fn(&str) -> Option<PathBuf> + Sync),
    keep: &(dyn Fn(&[u8], &str) + Sync),
) -> Result<Vec<u8>, String> {
    let context = Context::create();
    // SAFETY: only this thread uses the context and the module, and
    // `bitcode` outlives both.
    let module = unsafe { read_side(bitcode, &context, side, plan) }
        .ok_or("LLVM could not read the program back")?;
    let code = module.write_bitcode_to_memory();
    let name = format!("side-{:016x}.bc", key(code.as_slice()));
    if let Some(found) = cached(&name)
        && let Ok(kept) = std::fs::read(found)
    {
        return Ok(kept);
    }
    optimize(&context, &module)?;
    let optimized = module.write_bitcode_to_memory().as_slice().to_vec();
    keep(&optimized, &name);
    Ok(optimized)
}

/// Which side defines what.
struct Plan {
    /// For each defined function by name, the side it belongs to and the
    /// sides that get a copy to inline.
    functions: HashMap<Vec<u8>, (usize, Mask)>,
    /// For each defined global by name, the side it belongs to.
    globals: HashMap<Vec<u8>, usize>,
    /// The functions and globals made visible to the other sides.
    shared: HashSet<Vec<u8>>,
}

fn bit(side: usize) -> Mask {
    1 << side
}

/// The side that defines a global used by the sides in `mask`.
fn home(mask: Mask) -> usize {
    if mask == 0 {
        OWN
    } else {
        mask.trailing_zeros() as usize
    }
}

impl Plan {
    /// Divides the module, and makes what a side uses of another visible to
    /// it. `None` when the module has too little interface code.
    ///
    /// # Safety
    /// `module` must be a valid module that nothing else uses meanwhile.
    unsafe fn of(module: LLVMModuleRef) -> Option<Plan> {
        unsafe {
            let functions: Vec<LLVMValueRef> = defined_functions(module);
            let sizes: Vec<usize> = functions
                .iter()
                .map(|function| size_of(*function))
                .collect();
            let interface: Vec<bool> = functions
                .iter()
                .map(|function| {
                    let name = name_of(*function);
                    crate::modules::is_framework_name(&String::from_utf8_lossy(&name))
                })
                .collect();
            let total: usize = (0..functions.len())
                .filter(|index| interface[*index])
                .map(|index| sizes[index])
                .sum();
            if total < WORTH_DIVIDING {
                return None;
            }
            let index_of: HashMap<LLVMValueRef, usize> = functions
                .iter()
                .enumerate()
                .map(|(index, function)| (*function, index))
                .collect();
            let calls: Vec<Vec<usize>> = functions
                .iter()
                .map(|function| called(*function, &index_of))
                .collect();
            let side = sides(&functions, &sizes, &interface, &calls, total);

            // The sides each function's code is in: its own, and those that
            // copy it.
            let mut within: Vec<Mask> = side.iter().map(|side| bit(*side)).collect();
            for current in 0..SIDES {
                let mut reached: Vec<usize> = (0..functions.len())
                    .filter(|index| side[*index] == current)
                    .collect();
                for _ in 0..IMPORTED_DEPTH {
                    let mut further = Vec::new();
                    for index in reached {
                        for callee in &calls[index] {
                            if within[*callee] & bit(current) == 0
                                && sizes[*callee] <= IMPORTED
                                && can_copy(functions[*callee])
                            {
                                within[*callee] |= bit(current);
                                further.push(*callee);
                            }
                        }
                    }
                    reached = further;
                }
            }

            // The sides each global is used in: by a function's code, or by
            // the data of another global.
            let mut users = Users {
                within: functions
                    .iter()
                    .zip(&within)
                    .map(|(function, mask)| (*function, *mask))
                    .collect(),
                known: HashMap::default(),
                going: HashSet::default(),
            };
            let mut plan = Plan {
                functions: HashMap::default(),
                globals: HashMap::default(),
                shared: HashSet::default(),
            };
            let mut shared = Vec::new();
            let mut homes = Vec::new();
            for global in defined_globals(module) {
                if is_intrinsic(&name_of(global)) {
                    homes.push((global, OWN));
                    users.known.insert(global, bit(OWN));
                }
            }
            for global in defined_globals(module) {
                if is_intrinsic(&name_of(global)) {
                    continue;
                }
                let mask = users.of(global);
                let home = home(mask);
                homes.push((global, home));
                // What the data of a global names is defined with it.
                users.known.insert(global, mask);
                if mask & !bit(home) != 0 {
                    shared.push(global);
                }
            }
            for (index, function) in functions.iter().enumerate() {
                if users.of(*function) & !bit(side[index]) != 0 {
                    shared.push(*function);
                }
            }
            for value in &shared {
                share(*value);
            }
            for value in shared {
                plan.shared.insert(name_of(value));
            }
            for (index, function) in functions.iter().enumerate() {
                name_if_unnamed(*function);
                plan.functions
                    .insert(name_of(*function), (side[index], within[index]));
            }
            for (global, home) in homes {
                name_if_unnamed(global);
                plan.globals.insert(name_of(global), home);
            }
            Some(plan)
        }
    }

    /// Makes what the sides shared private to the program again, so that
    /// LLVM may drop what is no longer used.
    ///
    /// # Safety
    /// As for [`Plan::of`].
    unsafe fn make_private(&self, module: LLVMModuleRef) {
        unsafe {
            for value in defined_functions(module)
                .into_iter()
                .chain(defined_globals(module))
            {
                if self.shared.contains(&name_of(value)) {
                    LLVMSetVisibility(value, LLVMVisibility::LLVMDefaultVisibility);
                    LLVMSetLinkage(value, LLVMLinkage::LLVMInternalLinkage);
                }
            }
        }
    }
}

/// The side of each function: the interface modules' functions are taken in
/// the order calls reach them, from their names in order, and cut into
/// sides of about the same size, so that functions calling each other are
/// mostly on the same side.
unsafe fn sides(
    functions: &[LLVMValueRef],
    sizes: &[usize],
    interface: &[bool],
    calls: &[Vec<usize>],
    total: usize,
) -> Vec<usize> {
    let count = (total / SIDE_SIZE).clamp(1, LIBRARY_SIDES);
    let mut by_name: Vec<(Vec<u8>, usize)> = (0..functions.len())
        .filter(|index| interface[*index])
        .map(|index| (unsafe { name_of(functions[index]) }, index))
        .collect();
    by_name.sort();
    let mut side = vec![OWN; functions.len()];
    let mut seen = vec![false; functions.len()];
    let mut placed = 0;
    let mut stack = Vec::new();
    for (_, root) in &by_name {
        stack.push(*root);
        while let Some(index) = stack.pop() {
            if seen[index] || !interface[index] {
                continue;
            }
            seen[index] = true;
            side[index] = 1 + (placed * count / total).min(count - 1);
            placed += sizes[index];
            stack.extend(calls[index].iter().rev());
        }
    }
    side
}

/// The sides that use a global or a function.
struct Users {
    within: HashMap<LLVMValueRef, Mask>,
    known: HashMap<LLVMValueRef, Mask>,
    going: HashSet<LLVMValueRef>,
}

impl Users {
    unsafe fn of(&mut self, value: LLVMValueRef) -> Mask {
        unsafe {
            if let Some(mask) = self.known.get(&value) {
                return *mask;
            }
            if !self.going.insert(value) {
                return 0;
            }
            let mut mask = 0;
            let mut found = LLVMGetFirstUse(value);
            while !found.is_null() {
                let user = LLVMGetUser(found);
                mask |= match LLVMGetValueKind(user) {
                    LLVMValueKind::LLVMInstructionValueKind => {
                        let function = LLVMGetBasicBlockParent(LLVMGetInstructionParent(user));
                        self.within.get(&function).copied().unwrap_or(bit(OWN))
                    }
                    // A global whose data names it: used where that is
                    // defined.
                    LLVMValueKind::LLVMGlobalVariableValueKind => match self.of(user) {
                        0 => bit(OWN),
                        mask => bit(home(mask)),
                    },
                    // A constant made with it: used where that is.
                    _ => self.of(user),
                };
                found = LLVMGetNextUse(found);
            }
            self.going.remove(&value);
            if self.going.is_empty() {
                self.known.insert(value, mask);
            }
            mask
        }
    }
}

/// The module in `bitcode` with only what side `side` defines, the small
/// functions it copies, and declarations of the rest it uses.
///
/// # Safety
/// `bitcode` must outlive the module.
unsafe fn read_side<'ctx>(
    bitcode: &[u8],
    context: &'ctx Context,
    side: usize,
    plan: &Plan,
) -> Option<Module<'ctx>> {
    unsafe {
        let buffer = LLVMCreateMemoryBufferWithMemoryRange(
            bitcode.as_ptr().cast(),
            bitcode.len(),
            c"program".as_ptr(),
            0,
        );
        let mut module = std::ptr::null_mut();
        // LLVM owns the buffer from here on.
        if LLVMGetBitcodeModuleInContext2(context.as_ctx_ref(), buffer, &mut module) != 0 {
            return None;
        }
        let reader = LLVMCreateFunctionPassManagerForModule(module);
        let mut elsewhere = Vec::new();
        for function in defined_functions(module) {
            let (home, within) = plan.functions.get(&name_of(function))?;
            if within & bit(side) == 0 {
                elsewhere.push(function);
                continue;
            }
            LLVMRunFunctionPassManager(reader, function);
            if *home != side {
                LLVMSetVisibility(function, LLVMVisibility::LLVMDefaultVisibility);
                LLVMSetLinkage(function, LLVMLinkage::LLVMAvailableExternallyLinkage);
            }
        }
        LLVMDisposePassManager(reader);
        for global in defined_globals(module) {
            if plan.globals.get(&name_of(global)) == Some(&side) {
                continue;
            }
            if is_intrinsic(&name_of(global)) {
                LLVMDeleteGlobal(global);
            } else {
                crate::objects::declare_global(module, global);
            }
        }
        for function in elsewhere {
            crate::objects::declare_function(module, function);
        }
        crate::objects::drop_unused_declarations(module);
        Some(Module::new(module))
    }
}

unsafe fn defined_functions(module: LLVMModuleRef) -> Vec<LLVMValueRef> {
    unsafe {
        let mut found = Vec::new();
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            if LLVMIsDeclaration(function) == 0 {
                found.push(function);
            }
            function = LLVMGetNextFunction(function);
        }
        found
    }
}

unsafe fn defined_globals(module: LLVMModuleRef) -> Vec<LLVMValueRef> {
    unsafe {
        let mut found = Vec::new();
        let mut global = LLVMGetFirstGlobal(module);
        while !global.is_null() {
            if !LLVMGetInitializer(global).is_null() {
                found.push(global);
            }
            global = LLVMGetNextGlobal(global);
        }
        found
    }
}

/// How many instructions a function has.
unsafe fn size_of(function: LLVMValueRef) -> usize {
    unsafe {
        let mut count = 0;
        for_each_instruction(function, |_| count += 1);
        count
    }
}

unsafe fn for_each_instruction(function: LLVMValueRef, mut f: impl FnMut(LLVMValueRef)) {
    unsafe {
        let mut block = LLVMGetFirstBasicBlock(function);
        while !block.is_null() {
            let mut instruction = LLVMGetFirstInstruction(block);
            while !instruction.is_null() {
                f(instruction);
                instruction = LLVMGetNextInstruction(instruction);
            }
            block = LLVMGetNextBasicBlock(block);
        }
    }
}

/// The functions of the module a function's code names, called or not, each
/// once, in order.
unsafe fn called(function: LLVMValueRef, index_of: &HashMap<LLVMValueRef, usize>) -> Vec<usize> {
    unsafe {
        let mut found = Vec::new();
        let mut seen = HashSet::default();
        for_each_instruction(function, |instruction| {
            for operand in 0..LLVMGetNumOperands(instruction) {
                let value = LLVMGetOperand(instruction, operand as u32);
                if let Some(index) = index_of.get(&value)
                    && seen.insert(*index)
                {
                    found.push(*index);
                }
            }
        });
        found
    }
}

/// Whether a function may be copied to be inlined elsewhere: not when it is
/// never to be inlined.
unsafe fn can_copy(function: LLVMValueRef) -> bool {
    unsafe {
        let kind = LLVMGetEnumAttributeKindForName(c"noinline".as_ptr(), 8);
        LLVMGetEnumAttributeAtIndex(function, llvm_sys::LLVMAttributeFunctionIndex, kind).is_null()
    }
}

/// Makes a function or global visible to the other sides, hidden from other
/// programs.
unsafe fn share(value: LLVMValueRef) {
    unsafe {
        name_if_unnamed(value);
        if !matches!(
            LLVMGetLinkage(value),
            LLVMLinkage::LLVMPrivateLinkage | LLVMLinkage::LLVMInternalLinkage
        ) {
            return;
        }
        if LLVMGetValueKind(value) == LLVMValueKind::LLVMGlobalVariableValueKind
            && let Some(name) = name_of_text(value)
        {
            LLVMSetValueName2(value, name.as_ptr().cast(), name.len());
        }
        LLVMSetLinkage(value, LLVMLinkage::LLVMExternalLinkage);
        LLVMSetVisibility(value, LLVMVisibility::LLVMHiddenVisibility);
    }
}

/// A name made from what a constant holds, when it holds only bytes and
/// numbers: the same in every build, whatever other constants there are.
unsafe fn name_of_text(global: LLVMValueRef) -> Option<Vec<u8>> {
    unsafe {
        if LLVMIsGlobalConstant(global) == 0 {
            return None;
        }
        let initializer = LLVMGetInitializer(global);
        let text = LLVMPrintValueToString(initializer);
        let bytes = std::ffi::CStr::from_ptr(text).to_bytes().to_vec();
        LLVMDisposeMessage(text);
        // A `@` outside of the text itself names another global: its name
        // may depend on the order things were made in.
        let quoted = bytes.iter().position(|byte| *byte == b'"');
        if bytes[..quoted.unwrap_or(bytes.len())].contains(&b'@') || quoted.is_none() {
            return None;
        }
        let mut key = crate::driver::Fnv::new();
        key.add(&bytes);
        Some(format!("destrier.text.{:016x}", key.finish()).into_bytes())
    }
}

unsafe fn name_if_unnamed(value: LLVMValueRef) {
    unsafe {
        if name_of(value).is_empty() {
            let name = CString::new("destrier.unnamed").expect("no NUL");
            LLVMSetValueName2(value, name.as_ptr(), name.as_bytes().len());
        }
    }
}

fn is_intrinsic(name: &[u8]) -> bool {
    name.starts_with(b"llvm.")
}

unsafe fn name_of(value: LLVMValueRef) -> Vec<u8> {
    crate::objects::name_of(value)
}
