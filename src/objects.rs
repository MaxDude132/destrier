//! Writing a program's object code in parts, on several threads, and
//! keeping each part in the cache.
//!
//! LLVM writes machine code for a module on one thread, and for a server
//! that was the longest step of a build. Once the whole module is
//! optimized (inlining, the escape analysis and the counting passes all
//! want to see every function), its functions are spread over [`PARTS`]
//! parts by a hash of their name, its global data goes to a part of its
//! own, and each part is written by a thread of its own into an object
//! file. Every function and global defined in one part and used in another
//! becomes a hidden external symbol, so the parts link into the program as
//! the whole module did.
//!
//! Each part's object is kept in the cache under a hash of the part's code:
//! after an edit, the parts whose functions did not change come from the
//! cache, and only the others are written again.

use inkwell::OptimizationLevel;
use inkwell::context::{AsContextRef, Context};
use inkwell::module::Module;
use inkwell::targets::{CodeModel, FileType, RelocMode, Target, TargetMachine, TargetTriple};
use llvm_sys::bit_reader::LLVMGetBitcodeModuleInContext2;
use llvm_sys::core::*;
use llvm_sys::prelude::*;
use llvm_sys::{LLVMLinkage, LLVMVisibility};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How many parts the functions are spread over. It does not depend on the
/// computer, so that the cache keeps serving the same parts; the threads
/// writing them are as many as the computer has cores.
pub const PARTS: usize = 16;

/// Below this many defined functions, a program is written in one piece:
/// the parts would cost more than they save.
const SMALL: usize = 200;

/// An object file written, with its name in the cache when it is kept there.
pub struct Written {
    pub object: PathBuf,
    pub cached: Option<String>,
}

/// What [`write`] needs to make a target machine on each thread: the same
/// as the module was optimized for.
pub struct Machine {
    pub triple: String,
    pub cpu: String,
    pub features: String,
    /// Whether the code can be loaded anywhere (a native program's), or
    /// is linked at fixed addresses (WebAssembly's).
    pub position_independent: bool,
}

/// Writes the object code of `module` into `folder`: one object file, or
/// one per part. Changes the module (its symbols become external); it is
/// not used after this. `cached` and `keep` read and fill the cache by
/// name.
pub fn write(
    module: &Module,
    machine: &TargetMachine,
    description: &Machine,
    folder: &Path,
    cached: &(dyn Fn(&str) -> Option<PathBuf> + Sync),
    keep: &(dyn Fn(&Path, &str) + Sync),
) -> Result<Vec<Written>, String> {
    let defined = module
        .get_functions()
        .filter(|function| function.count_basic_blocks() > 0)
        .count();
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get());
    if defined < SMALL
        || threads < 2
        || std::env::var("DESTRIER_OBJECT_PARTS").is_ok_and(|value| value == "1")
    {
        let object = folder.join("program.o");
        machine
            .write_to_file(module, FileType::Object, &object)
            .map_err(|error| format!("LLVM could not write the object file: {error}"))?;
        return Ok(vec![Written {
            object,
            cached: None,
        }]);
    }
    // SAFETY: the module is valid and only this thread uses it.
    unsafe { externalize(module.as_mut_ptr()) };
    let bitcode = module.write_bitcode_to_memory().as_slice().to_vec();
    let next = AtomicUsize::new(0);
    let written: Mutex<Vec<Option<Result<Written, String>>>> =
        Mutex::new((0..=PARTS).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(PARTS + 1) {
            scope.spawn(|| {
                loop {
                    let part = next.fetch_add(1, Ordering::Relaxed);
                    if part > PARTS {
                        break;
                    }
                    let result = write_part(&bitcode, part, description, folder, cached, keep);
                    if let Ok(mut written) = written.lock() {
                        written[part] = Some(result);
                    }
                }
            });
        }
    });
    let written = written
        .into_inner()
        .map_err(|_| "writing the object files stopped unexpectedly".to_string())?;
    written
        .into_iter()
        .map(|result| result.unwrap_or_else(|| Err("an object file was not written".to_string())))
        .collect()
}

/// The part a function goes to: a hash of its name (FNV-1a), the same from
/// one build to the next.
fn part_of(name: &[u8]) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (hash % PARTS as u64) as usize
}

/// Writes part `part` (`PARTS` is the global data) of the module in
/// `bitcode`, or takes it from the cache.
fn write_part(
    bitcode: &[u8],
    part: usize,
    description: &Machine,
    folder: &Path,
    cached: &(dyn Fn(&str) -> Option<PathBuf> + Sync),
    keep: &(dyn Fn(&Path, &str) + Sync),
) -> Result<Written, String> {
    let context = Context::create();
    // SAFETY: only this thread uses the context and the module, and
    // `bitcode` outlives both.
    let module = unsafe { read_part(bitcode, &context, part) }
        .ok_or("LLVM could not read the program back")?;
    // SAFETY: the module is valid and only this thread uses it.
    unsafe { keep_part(module.as_mut_ptr(), part) };
    let code = module.write_bitcode_to_memory();
    let name = format!("part-{:016x}.o", part_key(code.as_slice(), description));
    let object = folder.join(format!("part{part}.o"));
    if let Some(found) = cached(&name)
        && std::fs::copy(&found, &object).is_ok()
    {
        return Ok(Written {
            object,
            cached: Some(name),
        });
    }
    let machine = target_machine(description)?;
    machine
        .write_to_file(&module, FileType::Object, &object)
        .map_err(|error| format!("LLVM could not write the object file: {error}"))?;
    keep(&object, &name);
    Ok(Written {
        object,
        cached: Some(name),
    })
}

/// Whether function `name` is in part `part`.
fn in_part(name: &[u8], part: usize) -> bool {
    part != PARTS && part_of(name) == part
}

/// The module in `bitcode`, with the bodies of the functions of part `part`
/// only: LLVM reads the others' names and types, not their code (reading
/// all of it for every part took a fifth of the time spent on them).
///
/// # Safety
/// `bitcode` must outlive the module.
unsafe fn read_part<'ctx>(
    bitcode: &[u8],
    context: &'ctx Context,
    part: usize,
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
        // A function pass manager reads a function's body before its passes
        // run on it; this one has none.
        let reader = LLVMCreateFunctionPassManagerForModule(module);
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            if LLVMIsDeclaration(function) == 0 && in_part(&name_of(function), part) {
                LLVMRunFunctionPassManager(reader, function);
            }
            function = LLVMGetNextFunction(function);
        }
        LLVMDisposePassManager(reader);
        Some(Module::new(module))
    }
}

/// The cache key of a part's object: what LLVM makes it from, and nothing
/// of `dst` itself. LLVM writes the same machine code for the same code,
/// version, target and optimization level, so a part is taken from the
/// cache after `dst` is rebuilt or updated too, whenever the compiler gave
/// it the same code (a CI run keeps the cache of the run before).
fn part_key(code: &[u8], description: &Machine) -> u64 {
    let mut key = crate::driver::Fnv::new();
    let (mut major, mut minor, mut patch) = (0, 0, 0);
    // SAFETY: LLVM writes the three numbers.
    unsafe { llvm_sys::core::LLVMGetVersion(&mut major, &mut minor, &mut patch) };
    key.add(format!("LLVM {major}.{minor}.{patch}").as_bytes());
    key.add(description.triple.as_bytes());
    key.add(description.cpu.as_bytes());
    key.add(description.features.as_bytes());
    if !description.position_independent {
        key.add(b"static");
    }
    key.add(if crate::driver::light_optimization() {
        b"light"
    } else {
        b"full"
    });
    key.add(code);
    key.finish()
}

pub(crate) fn target_machine(description: &Machine) -> Result<TargetMachine, String> {
    let triple = TargetTriple::create(&description.triple);
    let target = Target::from_triple(&triple).map_err(|error| error.to_string())?;
    target
        .create_target_machine(
            &triple,
            &description.cpu,
            &description.features,
            if crate::driver::light_optimization() {
                OptimizationLevel::Less
            } else {
                OptimizationLevel::Default
            },
            if description.position_independent {
                RelocMode::PIC
            } else {
                RelocMode::Static
            },
            CodeModel::Default,
        )
        .ok_or_else(|| "LLVM cannot create a target machine for this computer".to_string())
}

pub(crate) fn name_of(value: LLVMValueRef) -> Vec<u8> {
    let mut length = 0;
    // SAFETY: LLVM gives the name's bytes and their length.
    unsafe {
        let name = LLVMGetValueName2(value, &mut length);
        if name.is_null() {
            return Vec::new();
        }
        std::slice::from_raw_parts(name.cast::<u8>(), length).to_vec()
    }
}

fn is_intrinsic_global(name: &[u8]) -> bool {
    name.starts_with(b"llvm.")
}

/// Makes every defined function and global of the module external and
/// hidden, so that a part can use what another defines.
///
/// The linker then sees their names next to the C library's and the
/// runtime's: a function `read` of the program's main file would be called
/// in place of C's by the C code linked into the program (or be defined
/// twice). Those without a `.` in their name, which no C name has, get one
/// at the end (at the start, `.L` would make a name local to its object).
///
/// # Safety
/// `module` must be a valid module that nothing else uses meanwhile.
unsafe fn externalize(module: LLVMModuleRef) {
    unsafe {
        let mut unnamed = 0;
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            if LLVMCountBasicBlocks(function) > 0 {
                make_external(function, &mut unnamed);
            }
            function = LLVMGetNextFunction(function);
        }
        let mut global = LLVMGetFirstGlobal(module);
        while !global.is_null() {
            if !LLVMGetInitializer(global).is_null() && !is_intrinsic_global(&name_of(global)) {
                make_external(global, &mut unnamed);
            }
            global = LLVMGetNextGlobal(global);
        }
    }
}

/// Puts `prefix` before the name of every function and global that only the
/// module sees: they are named by [`externalize`] for the linker, next to
/// those of another module written this way.
pub fn name_apart(module: &Module, prefix: &str) {
    let rename = |value: LLVMValueRef| {
        // SAFETY: the module is valid and only this thread uses it.
        unsafe {
            if matches!(
                LLVMGetLinkage(value),
                LLVMLinkage::LLVMPrivateLinkage | LLVMLinkage::LLVMInternalLinkage
            ) {
                let mut name = prefix.as_bytes().to_vec();
                name.extend(name_of(value));
                LLVMSetValueName2(value, name.as_ptr().cast(), name.len());
            }
        }
    };
    let module = module.as_mut_ptr();
    // SAFETY: as above.
    unsafe {
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            rename(function);
            function = LLVMGetNextFunction(function);
        }
        let mut global = LLVMGetFirstGlobal(module);
        while !global.is_null() {
            rename(global);
            global = LLVMGetNextGlobal(global);
        }
    }
}

unsafe fn make_external(value: LLVMValueRef, unnamed: &mut usize) {
    unsafe {
        if name_of(value).is_empty() {
            let name = CString::new(format!("destrier.unnamed.{unnamed}")).expect("no NUL");
            *unnamed += 1;
            LLVMSetValueName2(value, name.as_ptr(), name.as_bytes().len());
        }
        if matches!(
            LLVMGetLinkage(value),
            LLVMLinkage::LLVMPrivateLinkage | LLVMLinkage::LLVMInternalLinkage
        ) {
            let mut name = name_of(value);
            if !name.contains(&b'.') {
                name.push(b'.');
                LLVMSetValueName2(value, name.as_ptr().cast(), name.len());
            }
            LLVMSetLinkage(value, LLVMLinkage::LLVMExternalLinkage);
            LLVMSetVisibility(value, LLVMVisibility::LLVMHiddenVisibility);
        }
        // Constants merged by address no longer may be: each is one symbol.
        if LLVMGetUnnamedAddress(value) != llvm_sys::LLVMUnnamedAddr::LLVMNoUnnamedAddr {
            LLVMSetUnnamedAddress(value, llvm_sys::LLVMUnnamedAddr::LLVMNoUnnamedAddr);
        }
    }
}

/// Leaves in the module only what part `part` defines: its functions, or
/// for the data part (`PARTS`) the globals. The rest becomes declarations.
///
/// # Safety
/// `module` must be a valid module that nothing else uses meanwhile.
unsafe fn keep_part(module: LLVMModuleRef, part: usize) {
    unsafe {
        let mut functions = Vec::new();
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            // (A body not read counts as one: the function is no declaration.)
            if LLVMIsDeclaration(function) == 0 && !in_part(&name_of(function), part) {
                functions.push(function);
            }
            function = LLVMGetNextFunction(function);
        }
        let mut globals = Vec::new();
        let mut global = LLVMGetFirstGlobal(module);
        while !global.is_null() {
            if part != PARTS && !LLVMGetInitializer(global).is_null() {
                globals.push(global);
            }
            global = LLVMGetNextGlobal(global);
        }
        for function in functions {
            declare_function(module, function);
        }
        for global in globals {
            if is_intrinsic_global(&name_of(global)) {
                // Constructors and kept symbols are listed once, with the
                // data.
                LLVMDeleteGlobal(global);
            } else {
                declare_global(module, global);
            }
        }
        drop_unused_declarations(module);
    }
}

/// Removes the declarations nothing uses: a part's code (and so its place
/// in the cache) does not change with a function or a text elsewhere that
/// it never names.
///
/// # Safety
/// `module` must be a valid module that nothing else uses meanwhile.
pub(crate) unsafe fn drop_unused_declarations(module: LLVMModuleRef) {
    unsafe {
        let mut unused = Vec::new();
        let mut function = LLVMGetFirstFunction(module);
        while !function.is_null() {
            if LLVMCountBasicBlocks(function) == 0 && LLVMGetFirstUse(function).is_null() {
                unused.push(function);
            }
            function = LLVMGetNextFunction(function);
        }
        for function in unused {
            LLVMDeleteFunction(function);
        }
        let mut unused = Vec::new();
        let mut global = LLVMGetFirstGlobal(module);
        while !global.is_null() {
            if LLVMGetInitializer(global).is_null() && LLVMGetFirstUse(global).is_null() {
                unused.push(global);
            }
            global = LLVMGetNextGlobal(global);
        }
        for global in unused {
            LLVMDeleteGlobal(global);
        }
    }
}

/// Puts a declaration of `function` in its place: same name, type, calling
/// convention and attributes, no body.
pub(crate) unsafe fn declare_function(module: LLVMModuleRef, function: LLVMValueRef) {
    unsafe {
        let name = name_of(function);
        LLVMSetValueName2(function, c"".as_ptr(), 0);
        let ty = LLVMGlobalGetValueType(function);
        let name = CString::new(name).expect("names have no NUL");
        let declared = LLVMAddFunction(module, name.as_ptr(), ty);
        LLVMSetFunctionCallConv(declared, LLVMGetFunctionCallConv(function));
        let parameters = LLVMCountParams(function);
        // The function itself (~0), its result (0) and each parameter.
        let indices = std::iter::once(llvm_sys::LLVMAttributeFunctionIndex).chain(0..=parameters);
        for index in indices {
            let count = LLVMGetAttributeCountAtIndex(function, index);
            if count == 0 {
                continue;
            }
            let mut attributes: Vec<LLVMAttributeRef> = vec![std::ptr::null_mut(); count as usize];
            LLVMGetAttributesAtIndex(function, index, attributes.as_mut_ptr());
            for attribute in attributes {
                LLVMAddAttributeAtIndex(declared, index, attribute);
            }
        }
        LLVMSetVisibility(declared, LLVMGetVisibility(function));
        LLVMReplaceAllUsesWith(function, declared);
        LLVMDeleteFunction(function);
    }
}

/// Puts a declaration of `global` in its place.
pub(crate) unsafe fn declare_global(module: LLVMModuleRef, global: LLVMValueRef) {
    unsafe {
        let name = name_of(global);
        LLVMSetValueName2(global, c"".as_ptr(), 0);
        let ty = LLVMGlobalGetValueType(global);
        let name = CString::new(name).expect("names have no NUL");
        let space = LLVMGetPointerAddressSpace(LLVMTypeOf(global));
        let declared = LLVMAddGlobalInAddressSpace(module, ty, name.as_ptr(), space);
        LLVMSetThreadLocal(declared, LLVMIsThreadLocal(global));
        LLVMSetThreadLocalMode(declared, LLVMGetThreadLocalMode(global));
        LLVMSetGlobalConstant(declared, LLVMIsGlobalConstant(global));
        LLVMSetAlignment(declared, LLVMGetAlignment(global));
        LLVMSetVisibility(declared, LLVMGetVisibility(global));
        LLVMReplaceAllUsesWith(global, declared);
        LLVMDeleteGlobal(global);
    }
}
