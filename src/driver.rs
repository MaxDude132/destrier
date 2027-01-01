//! Turns a checked program into a native executable: LLVM IR from
//! [`codegen`], optimized and compiled to an object file, then linked with
//! the runtime (`runtime/runtime.c`) by the system C compiler.

use crate::checker::Checked;
use crate::codegen;
use crate::diagnostic::Diagnostic;
use crate::source::SourceMap;
use crate::syntax::Program;
use inkwell::OptimizationLevel;
use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

/// Files of the runtime one after the other, each under its own name in what
/// the C compiler says.
macro_rules! runtime_files {
    ($($file:literal),* $(,)?) => {
        concat!($("#line 1 \"", $file, "\"\n", include_str!(concat!("../runtime/", $file)), "\n"),*)
    };
}

/// The runtime's source, compiled and linked into every program: one source,
/// in an order where each file finds what it uses above it.
const RUNTIME: &str = runtime_files!(
    "runtime.c",
    "strings.c",
    "integers.c",
    "stores.c",
    "files.c",
    "values.c",
    "library.c",
    "json.c",
    "http.c",
    "collections.c",
    "generators.c",
    "pool.c",
    "pages.c",
    "programs.c",
    "probes.c",
    "apps.c",
    // Regular expressions (spec item 147), in every program and page.
    "regex.c",
    // The fewest digits of a Float, for `to_string` and every Float written
    // as text (adapted from Ryu, Boost Software License).
    "ryu.c",
    // Sine, exponential and the others, the same digits on every system
    // and in pages (adapted from musl, MIT).
    "math.c",
);

/// The runtime's stand-ins for threads and signals in a browser.
const WEB_HEADER: &str = include_str!("../runtime/web.h");

/// An HTTP client over the runtime's TLS, where libcurl cannot be loaded.
const HTTP_NATIVE_RUNTIME: &str = include_str!("../runtime/http_native.c");

/// The runtime's stand-ins for POSIX calls on Windows.
const WINDOWS_HEADER: &str = include_str!("../runtime/win32.h");
/// epoll's calls for Windows (wepoll), for the web server's poller.
const WEPOLL_SOURCE: &str = include_str!("../runtime/wepoll/wepoll.c");
const WEPOLL_HEADER: &str = include_str!("../runtime/wepoll/wepoll.h");

/// The runtime's part for SQL databases, added to programs that use them.
const SQL_RUNTIME: &str = include_str!("../runtime/sql.c");

/// Its reader of statements, for tables kept in Redis, included by `sql.c`.
const STATEMENTS_RUNTIME: &str = include_str!("../runtime/statements.c");

const VECTORS_RUNTIME: &str = include_str!("../runtime/vectors.c");

/// The runtime's part for web servers, added to programs that serve.
const SERVER_RUNTIME: &str = include_str!("../runtime/server.c");

/// The runtime's security part: password hashes and sealed tokens.
const SECURITY_RUNTIME: &str = include_str!("../runtime/security.c");

/// The runtime's metrics and traces.
const OBSERVE_RUNTIME: &str = include_str!("../runtime/observe.c");
/// The runtime's mail part: an SMTP client.
const MAIL_RUNTIME: &str = include_str!("../runtime/mail.c");
const WEBSOCKET_RUNTIME: &str = include_str!("../runtime/websocket.c");
const NETWORK_RUNTIME: &str = include_str!("../runtime/network.c");
/// The Redis client, for programs that declare Redis keys or keep a store
/// in Redis.
const REDIS_RUNTIME: &str = include_str!("../runtime/redis.c");
const GRAPHICS_RUNTIME: &str = include_str!("../runtime/graphics.c");
/// Shaping, system fonts and emoji, which graphics.c includes.
const TEXT_RUNTIME: &str = include_str!("../runtime/text.c");
/// The `webgpu.h` API that wgpu-native implements, for the graphics part.
const WEBGPU_HEADER: &str = include_str!("../runtime/webgpu/webgpu.h");
const WGPU_HEADER: &str = include_str!("../runtime/webgpu/wgpu.h");
/// stb_image, which decodes the PNG and JPEG images apps draw, and cgltf,
/// which reads their glTF models.
const STB_IMAGE_HEADER: &str = include_str!("../runtime/stb/stb_image.h");
/// The `images` module: resizing, and stb_image_write, which writes PNG and
/// JPEG.
const IMAGES_RUNTIME: &str = include_str!("../runtime/images.c");

/// The `zip` module: DEFLATE both ways, CRC-32 and the parts of an archive.
const ZIP_RUNTIME: &str = include_str!("../runtime/zip.c");
/// The `html` module: pages read forgivingly.
const HTML_RUNTIME: &str = include_str!("../runtime/html.c");
const STB_IMAGE_WRITE_HEADER: &str = include_str!("../runtime/stb/stb_image_write.h");
const CGLTF_HEADER: &str = include_str!("../runtime/stb/cgltf.h");
const STB_TRUETYPE_HEADER: &str = include_str!("../runtime/stb/stb_truetype.h");
/// The sound module's mixer, and stb_vorbis, which decodes its Ogg files.
const SOUND_RUNTIME: &str = include_str!("../runtime/sound.c");
const MICROPHONE_RUNTIME: &str = include_str!("../runtime/microphone.c");
/// Its MP3 and Ogg Vorbis encoders.
const MP3_RUNTIME: &str = include_str!("../runtime/mp3.c");
const VORBIS_RUNTIME: &str = include_str!("../runtime/vorbis.c");
const STB_VORBIS_HEADER: &str = include_str!("../runtime/stb/stb_vorbis.h");
/// The graphics module's default font (runtime/fonts/README.md).
const DEFAULT_FONT: &[u8] = include_bytes!("../runtime/fonts/DejaVuSans-subset.ttf");

/// The default font as a C array, for graphics.c.
fn default_font_header() -> &'static str {
    static HEADER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HEADER.get_or_init(|| {
        use std::fmt::Write;
        let mut text = String::with_capacity(DEFAULT_FONT.len() * 5 + 128);
        text.push_str("static const unsigned char graphics_default_font[] = {\n");
        for line in DEFAULT_FONT.chunks(24) {
            for byte in line {
                let _ = write!(text, "{byte},");
            }
            text.push('\n');
        }
        text.push_str("};\n");
        text
    })
}

/// Writes the graphics part of the runtime, with its headers, into `folder`.
fn write_graphics(folder: &Path) -> std::io::Result<()> {
    std::fs::write(folder.join("graphics.c"), GRAPHICS_RUNTIME)?;
    std::fs::write(folder.join("text.c"), TEXT_RUNTIME)?;
    std::fs::create_dir_all(folder.join("webgpu"))?;
    std::fs::write(folder.join("webgpu").join("webgpu.h"), WEBGPU_HEADER)?;
    std::fs::write(folder.join("webgpu").join("wgpu.h"), WGPU_HEADER)?;
    std::fs::create_dir_all(folder.join("stb"))?;
    std::fs::write(folder.join("stb").join("cgltf.h"), CGLTF_HEADER)?;
    std::fs::write(
        folder.join("stb").join("stb_truetype.h"),
        STB_TRUETYPE_HEADER,
    )?;
    std::fs::create_dir_all(folder.join("fonts"))?;
    std::fs::write(
        folder.join("fonts").join("default_font.h"),
        default_font_header(),
    )?;
    std::fs::write(folder.join("stb").join("stb_image.h"), STB_IMAGE_HEADER)
}
const REDIS_TABLES_RUNTIME: &str = include_str!("../runtime/redis_tables.c");

/// SQLite (and the other bundled C libraries), compiled when `dst` was built.
const SQL_LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libdestrier_bundled.a"));

/// The same libraries for Windows programs, compiled by MinGW-w64's GCC
/// (empty when `dst` was built without it: see build.rs).
const WINDOWS_SQL_LIBRARY: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/libdestrier_bundled_windows.a"));

/// The same libraries for Android programs, one archive per processor,
/// compiled by the NDK's Clang (empty when `dst` was built without it).
const ANDROID_ARM64_SQL_LIBRARY: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/libdestrier_bundled_android_arm64.a"
));
const ANDROID_X86_64_SQL_LIBRARY: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/libdestrier_bundled_android_x86_64.a"
));

/// The bundled libraries for Android programs on `abi`.
fn android_library(abi: crate::android::Abi) -> &'static [u8] {
    match abi {
        crate::android::Abi::Arm64 => ANDROID_ARM64_SQL_LIBRARY,
        crate::android::Abi::X86_64 => ANDROID_X86_64_SQL_LIBRARY,
    }
}

/// mimalloc for Android programs on `abi` (empty without the NDK).
/// SQLite, Mbed TLS and the runtime's TLS part compiled for iOS by
/// build.rs, when `dst` was built on a Mac with Xcode (else empty).
const IOS_DEVICE_SQL_LIBRARY: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/libdestrier_bundled_ios.a"));
const IOS_SIMULATOR_SQL_LIBRARY: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/libdestrier_bundled_ios_simulator.a"
));

fn ios_library(platform: crate::ios::Platform) -> &'static [u8] {
    match platform {
        crate::ios::Platform::Device => IOS_DEVICE_SQL_LIBRARY,
        crate::ios::Platform::Simulator => IOS_SIMULATOR_SQL_LIBRARY,
    }
}

fn android_allocator(abi: crate::android::Abi) -> &'static [u8] {
    match abi {
        crate::android::Abi::Arm64 => {
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/libdestrier_alloc_android_arm64.a"
            ))
        }
        crate::android::Abi::X86_64 => {
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/libdestrier_alloc_android_x86_64.a"
            ))
        }
    }
}

/// mimalloc, compiled when `dst` was built: every native program allocates
/// its objects with it (runtime/mimalloc/README.md).
const ALLOCATOR_LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libdestrier_alloc.a"));

/// Why a build failed.
pub enum BuildError {
    /// A problem in the program, pointing at its source.
    Program(Diagnostic),
    /// A problem with the tools: LLVM, the C compiler, the file system.
    Tool(String),
}

fn program_error(error: codegen::CodegenError) -> BuildError {
    // Code the compiler wrote stands for the program's own.
    let span = crate::items::source_of(error.span);
    let label = if error.message.starts_with(crate::diagnostic::INTERNAL) {
        "at this code"
    } else {
        "not supported yet"
    };
    let mut diagnostic = Diagnostic::error(error.message, span).with_label(label);
    if let Some(help) = error.help {
        diagnostic = diagnostic.with_help(help);
    }
    BuildError::Program(diagnostic)
}

/// LLVM options that must be set once per process, before any code is
/// generated. `-tailcallopt` makes every call marked `tail` between
/// `fastcc` functions a real tail call, which the spec guarantees.
/// `-align-all-functions=6` starts every function on a 64-byte boundary (a
/// cache line): a small hot function (a recursive `fibonacci`) otherwise ran
/// up to 16% slower or faster depending on where unrelated code happened to
/// push it (spec-questions item 115).
fn configure_llvm() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let arguments = [
            c"dst".as_ptr(),
            c"-tailcallopt".as_ptr(),
            c"-align-all-functions=6".as_ptr(),
        ];
        unsafe {
            llvm_sys::support::LLVMParseCommandLineOptions(
                arguments.len() as i32,
                arguments.as_ptr(),
                std::ptr::null(),
            );
        }
    });
}

/// Whether programs are built for Windows from another system
/// (`dst build --target windows`, with MinGW-w64), set once at the start.
static CROSS_WINDOWS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Builds the programs of this run for Windows (`--target windows`).
pub fn cross_build_for_windows() {
    CROSS_WINDOWS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether programs are built for Windows: on Windows, or cross-built.
pub fn for_windows() -> bool {
    cfg!(windows) || CROSS_WINDOWS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The Android processor programs are cross-built for (`dst build --target
/// android`), set once at the start: 0 for none, else the index in
/// [`crate::android::Abi::ALL`] plus one.
static CROSS_ANDROID: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Builds the programs of this run for Android phones with `abi`.
pub fn cross_build_for_android(abi: crate::android::Abi) {
    let index = crate::android::Abi::ALL
        .iter()
        .position(|each| *each == abi)
        .unwrap_or(0);
    CROSS_ANDROID.store(index as u8 + 1, std::sync::atomic::Ordering::Relaxed);
}

/// The Android processor programs are built for, if they are.
pub fn for_android() -> Option<crate::android::Abi> {
    match CROSS_ANDROID.load(std::sync::atomic::Ordering::Relaxed) {
        0 => None,
        index => crate::android::Abi::ALL.get(index as usize - 1).copied(),
    }
}

/// The iOS platform programs are cross-built for (`dst build --target
/// ios`), set once at the start: 0 for none, else the index in
/// [`crate::ios::Platform::ALL`] plus one.
static CROSS_IOS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Builds the programs of this run for iOS `platform`.
pub fn cross_build_for_ios(platform: crate::ios::Platform) {
    let index = crate::ios::Platform::ALL
        .iter()
        .position(|each| *each == platform)
        .unwrap_or(0);
    CROSS_IOS.store(index as u8 + 1, std::sync::atomic::Ordering::Relaxed);
}

/// The iOS platform programs are built for, if they are.
pub fn for_ios() -> Option<crate::ios::Platform> {
    match CROSS_IOS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => None,
        index => crate::ios::Platform::ALL.get(index as usize - 1).copied(),
    }
}

/// Whether programs are cross-built for another system than this one.
pub fn cross_building() -> bool {
    for_android().is_some()
        || for_ios().is_some()
        || CROSS_WINDOWS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The target machine for iOS `platform`, with Xcode's Clang compiling
/// the runtime and linking.
fn ios_machine(platform: crate::ios::Platform) -> Result<TargetMachine, BuildError> {
    Target::initialize_aarch64(&InitializationConfig::default());
    let triple = inkwell::targets::TargetTriple::create(&platform.triple());
    let target =
        Target::from_triple(&triple).map_err(|error| BuildError::Tool(error.to_string()))?;
    target
        .create_target_machine(
            &triple,
            platform.cpu(),
            "",
            if light_optimization() {
                OptimizationLevel::Less
            } else {
                OptimizationLevel::Default
            },
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| BuildError::Tool("LLVM cannot create a target machine for iOS".to_string()))
}

/// The target machine for Android: Android 10 or later on `abi`, with the
/// NDK's Clang compiling the runtime and linking.
fn android_machine(abi: crate::android::Abi) -> Result<TargetMachine, BuildError> {
    match abi {
        crate::android::Abi::Arm64 => Target::initialize_aarch64(&InitializationConfig::default()),
        crate::android::Abi::X86_64 => Target::initialize_x86(&InitializationConfig::default()),
    }
    let triple = inkwell::targets::TargetTriple::create(&format!(
        "{}{}",
        abi.triple(),
        crate::android::API_LEVEL
    ));
    let target =
        Target::from_triple(&triple).map_err(|error| BuildError::Tool(error.to_string()))?;
    target
        .create_target_machine(
            &triple,
            abi.cpu(),
            "",
            if light_optimization() {
                OptimizationLevel::Less
            } else {
                OptimizationLevel::Default
            },
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| {
            BuildError::Tool("LLVM cannot create a target machine for Android".to_string())
        })
}

/// The target machine for Windows: 64-bit x86 with MinGW-w64's C library
/// and its GCC, which compiles the runtime and links programs there.
fn windows_machine() -> Result<TargetMachine, BuildError> {
    Target::initialize_x86(&InitializationConfig::default());
    let triple = inkwell::targets::TargetTriple::create("x86_64-w64-windows-gnu");
    let target =
        Target::from_triple(&triple).map_err(|error| BuildError::Tool(error.to_string()))?;
    // On Windows, tuned for this processor like other systems; cross-built,
    // for any 64-bit x86 one from the last fifteen years.
    let (cpu, features) = if cfg!(windows) {
        (
            TargetMachine::get_host_cpu_name().to_string(),
            TargetMachine::get_host_cpu_features().to_string(),
        )
    } else {
        ("x86-64-v2".to_string(), String::new())
    };
    target
        .create_target_machine(
            &triple,
            &cpu,
            &features,
            if light_optimization() {
                OptimizationLevel::Less
            } else {
                OptimizationLevel::Default
            },
            RelocMode::Default,
            CodeModel::Default,
        )
        .ok_or_else(|| {
            BuildError::Tool("LLVM cannot create a target machine for Windows".to_string())
        })
}

fn target_machine() -> Result<TargetMachine, BuildError> {
    if let Some(abi) = for_android() {
        return android_machine(abi);
    }
    if let Some(platform) = for_ios() {
        return ios_machine(platform);
    }
    if for_windows() {
        return windows_machine();
    }
    Target::initialize_native(&InitializationConfig::default()).map_err(BuildError::Tool)?;
    let triple = TargetMachine::get_default_triple();
    let target =
        Target::from_triple(&triple).map_err(|error| BuildError::Tool(error.to_string()))?;
    target
        .create_target_machine(
            &triple,
            TargetMachine::get_host_cpu_name()
                .to_str()
                .unwrap_or("generic"),
            TargetMachine::get_host_cpu_features()
                .to_str()
                .unwrap_or(""),
            if light_optimization() {
                OptimizationLevel::Less
            } else {
                OptimizationLevel::Default
            },
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| {
            BuildError::Tool("LLVM cannot create a target machine for this computer".to_string())
        })
}

/// The target machine for the browser build: 32-bit WebAssembly with
/// wasi-libc underneath the runtime.
fn web_machine() -> Result<TargetMachine, BuildError> {
    Target::initialize_webassembly(&InitializationConfig::default());
    let triple = inkwell::targets::TargetTriple::create("wasm32-unknown-wasi");
    let target =
        Target::from_triple(&triple).map_err(|error| BuildError::Tool(error.to_string()))?;
    target
        .create_target_machine(
            &triple,
            "generic",
            "+bulk-memory,+mutable-globals,+sign-ext,+nontrapping-fptoint",
            OptimizationLevel::Default,
            RelocMode::Static,
            CodeModel::Default,
        )
        .ok_or_else(|| {
            BuildError::Tool("LLVM cannot create a target machine for WebAssembly".to_string())
        })
}

/// Generates the module for a program, not optimized yet.
fn generated_module<'ctx>(
    context: &'ctx Context,
    program: &Program,
    checked: &Checked,
    source: Option<&SourceMap>,
    machine: &TargetMachine,
) -> Result<Module<'ctx>, BuildError> {
    configure_llvm();
    // The browser runs programs on one thread: no statement is split there.
    let threads = !machine
        .get_triple()
        .as_str()
        .to_string_lossy()
        .starts_with("wasm");
    let windowless = !threads || PAGE_RENDERER.get();
    let module = codegen::generate_for(context, program, checked, source, threads, windowless)
        .map_err(program_error)?;
    if machine
        .get_triple()
        .as_str()
        .to_string_lossy()
        .contains("windows")
    {
        runtime_thread_locals(context, &module)?;
        if let Err(problem) = module.verify() {
            return Err(BuildError::Tool(format!("windows: {problem}")));
        }
    }
    module.set_triple(&machine.get_triple());
    module.set_data_layout(&machine.get_target_data().get_data_layout());
    Ok(module)
}

/// The generated module, optimized: in sides on several threads when it has
/// a good deal of the library's interface code (sides.rs), whole otherwise.
fn optimized_module<'ctx>(
    context: &'ctx Context,
    module: Module<'ctx>,
    machine: &TargetMachine,
    description: &crate::objects::Machine,
) -> Result<Module<'ctx>, BuildError> {
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get());
    let dumped = std::env::var_os("DESTRIER_DUMP_IR").is_some();
    if threads >= 2 && !dumped && crate::probes::mode().is_none() {
        let settings = code_key(&[], machine);
        let key = |code: &[u8]| {
            let mut key = Fnv::new();
            key.add(&settings.to_le_bytes());
            key.add(code);
            key.finish()
        };
        let optimize = crate::sides::optimizing(|context, side| {
            let machine = crate::objects::target_machine(description)?;
            optimize_module(context, side, &machine).map_err(|error| match error {
                BuildError::Tool(message) => message,
                BuildError::Program(diagnostic) => diagnostic.message,
            })
        });
        let folder = WorkDirectory::new()?;
        let cached = |name: &str| cached_file(name);
        let keep = |code: &[u8], name: &str| {
            let file = folder.path.join(format!("{name}.{}", unique()));
            if std::fs::write(&file, code).is_ok() {
                keep_in_cache(&file, name);
            }
        };
        if let Some(joined) =
            crate::sides::optimize(context, &module, &optimize, &key, &cached, &keep)
                .map_err(BuildError::Tool)?
        {
            return Ok(joined);
        }
    }
    optimize_module(context, &module, machine)?;
    Ok(module)
}

/// Optimizes a generated module: LLVM's passes, objects on the stack
/// (escape.rs) and counting inline. What it does depends only on the module,
/// the target machine, LLVM, the settings read in [`optimized_key`] and the
/// code of `dst` hashed in [`PIPELINE_SOURCES`].
fn optimize_module<'ctx>(
    context: &'ctx Context,
    module: &Module<'ctx>,
    machine: &TargetMachine,
) -> Result<(), BuildError> {
    // The debugger's stack has a frame per call: nothing is inlined.
    if crate::probes::mode() == Some(crate::probes::Mode::Debug) {
        use inkwell::attributes::{Attribute, AttributeLoc};
        let never = Attribute::get_named_enum_kind_id("noinline");
        let always = Attribute::get_named_enum_kind_id("alwaysinline");
        for function in module.get_functions() {
            if function.count_basic_blocks() > 0
                && function
                    .get_enum_attribute(AttributeLoc::Function, always)
                    .is_none()
            {
                function.add_attribute(
                    AttributeLoc::Function,
                    context.create_enum_attribute(never, 0),
                );
            }
        }
    }
    module
        .run_passes(
            if light_optimization() {
                "default<O1>"
            } else {
                "default<O2>"
            },
            machine,
            PassBuilderOptions::create(),
        )
        .map_err(|error| BuildError::Tool(format!("LLVM optimization failed: {error}")))?;
    // Objects that cannot outlive their function go on the stack (escape.rs),
    // unless DESTRIER_NO_STACK_OBJECTS is set (to compare).
    if std::env::var_os("DESTRIER_NO_STACK_OBJECTS").is_none() {
        for _ in 0..crate::escape::ROUNDS {
            // SAFETY: the module is valid and nothing else uses it meanwhile.
            let report = unsafe { crate::escape::stack_allocate(module.as_mut_ptr()) };
            if report.moved == 0 {
                break;
            }
            // Fold the local counts, forward the fields, drop dead objects,
            // in the functions where objects moved.
            // SAFETY: as above.
            unsafe { crate::escape::set_others_aside(module.as_mut_ptr(), &report) };
            module
                .run_passes(
                    crate::escape::CLEANUP,
                    machine,
                    PassBuilderOptions::create(),
                )
                .map_err(|error| BuildError::Tool(format!("LLVM optimization failed: {error}")))?;
            // SAFETY: as above.
            unsafe { crate::escape::take_others_back(module.as_mut_ptr()) };
        }
    }
    // Counting references inline, once escape.rs has read the calls.
    codegen::inline::inline_counting(module)
        .map_err(|error| BuildError::Tool(format!("LLVM could not inline counting: {error}")))?;
    module
        .run_passes(
            codegen::inline::INLINE,
            machine,
            PassBuilderOptions::create(),
        )
        .map_err(|error| BuildError::Tool(format!("LLVM optimization failed: {error}")))?;
    // The optimized IR, for looking at what the compiler made.
    // (A page's two builds, for the browser and its renderer, each write
    // theirs: the browser's at `<path>.web`.)
    if let Ok(path) = std::env::var("DESTRIER_DUMP_IR") {
        let web = machine
            .get_triple()
            .as_str()
            .to_string_lossy()
            .starts_with("wasm");
        let _ = module.print_to_file(if web { format!("{path}.web") } else { path });
    }
    Ok(())
}

/// The code of `dst` that turns a generated module into object files: the
/// optimization ([`optimize_module`], escape.rs, inline.rs) and the parts
/// (objects.rs). It is part of [`optimized_key`], so that a change to any of
/// it makes new objects.
const PIPELINE_SOURCES: [&[u8]; 5] = [
    include_bytes!("driver.rs"),
    include_bytes!("escape.rs"),
    include_bytes!("codegen/inline.rs"),
    include_bytes!("objects.rs"),
    include_bytes!("sides.rs"),
];

/// The cache key of the objects made from a generated, not yet optimized
/// module: its code, the target machine, LLVM's version, the settings the
/// optimization reads and [`PIPELINE_SOURCES`], but not the rest of `dst`.
/// When `dst` is rebuilt (each CI run) or updated but generates the same
/// code for a program, the program's objects come from the cache without
/// optimizing it again.
fn optimized_key(module: &Module, machine: &TargetMachine) -> u64 {
    code_key(module.write_bitcode_to_memory().as_slice(), machine)
}

/// [`optimized_key`] for a module's bitcode.
fn code_key(code: &[u8], machine: &TargetMachine) -> u64 {
    let mut key = Fnv::new();
    key.add(b"optimized");
    for source in PIPELINE_SOURCES {
        key.add(source);
    }
    let (mut major, mut minor, mut patch) = (0, 0, 0);
    // SAFETY: LLVM writes the three numbers.
    unsafe { llvm_sys::core::LLVMGetVersion(&mut major, &mut minor, &mut patch) };
    key.add(format!("LLVM {major}.{minor}.{patch}").as_bytes());
    key.add(machine.get_triple().as_str().to_bytes());
    key.add(machine.get_cpu().to_bytes());
    key.add(machine.get_feature_string().to_bytes());
    key.add(crate::probes::mode_key());
    key.add(if light_optimization() {
        b"light"
    } else {
        b"full"
    });
    key.add(if keep_frame_pointers() {
        b"frames"
    } else {
        b"no frames"
    });
    key.add(if std::env::var_os("DESTRIER_NO_STACK_OBJECTS").is_some() {
        b"heap"
    } else {
        b"stack"
    });
    key.add(code);
    key.finish()
}

/// On Windows, MinGW's GCC keeps the runtime's thread-local variables its
/// own way (emulated), which LLVM's code cannot reach: generated code finds
/// the one it shares (`destrier_split_floor`) through a runtime function
/// returning its address on the calling thread.
fn runtime_thread_locals<'ctx>(
    context: &'ctx Context,
    module: &Module<'ctx>,
) -> Result<(), BuildError> {
    use inkwell::values::{AsValueRef, BasicValue};
    let Some(global) = module.get_global("destrier_split_floor") else {
        return Ok(());
    };
    let pointer = context.ptr_type(inkwell::AddressSpace::default());
    let place = module.add_function(
        "destrier_split_floor_place",
        pointer.fn_type(&[], false),
        Some(inkwell::module::Linkage::External),
    );
    let builder = context.create_builder();
    let address = global.as_pointer_value();
    let mut users = Vec::new();
    let mut found = address.get_first_use();
    while let Some(using) = found {
        if let inkwell::values::AnyValueEnum::InstructionValue(instruction) = using.get_user() {
            users.push(instruction);
        }
        found = using.get_next_use();
    }
    for instruction in users {
        builder.position_before(&instruction);
        let call = builder
            .build_call(place, &[], "floor_place")
            .map_err(|error| BuildError::Tool(error.to_string()))?;
        let Some(value) = call.try_as_basic_value().basic() else {
            continue;
        };
        for index in 0..instruction.get_num_operands() {
            if let Some(inkwell::values::Operand::Value(operand)) = instruction.get_operand(index)
                && operand.as_value_ref() == address.as_value_ref()
            {
                instruction.set_operand(index, value);
            }
        }
    }
    // Uses that are not instructions (none are made today) keep the
    // global, which then stays as LLVM declared it.
    if address.get_first_use().is_none() {
        // SAFETY: nothing uses the global any more.
        unsafe { global.delete() };
    }
    Ok(())
}

/// The LLVM IR of a program, before optimization, for `dst llvm`.
pub fn llvm_ir(program: &Program, checked: &Checked) -> Result<String, BuildError> {
    configure_llvm();
    let context = Context::create();
    let module = codegen::generate(&context, program, checked).map_err(program_error)?;
    Ok(module.print_to_string().to_string())
}

/// Whether programs are optimized less, to build sooner: when
/// `DESTRIER_OPTIMIZE` is `light`, which `dst dev` sets for its builds
/// (LLVM's `-O1` passes and less work choosing machine code, instead of
/// `-O2`). The runtime stays compiled with `-O2`: it is in the cache.
pub fn light_optimization() -> bool {
    std::env::var("DESTRIER_OPTIMIZE").is_ok_and(|level| level == "light")
}

/// Whether programs keep frame pointers: yes, unless `DESTRIER_FRAME_POINTERS`
/// is `0`.
fn keep_frame_pointers() -> bool {
    std::env::var("DESTRIER_FRAME_POINTERS").map_or(true, |value| value != "0")
}

/// The C compiler's flags that keep the runtime's frame pointers, leaf
/// functions included where GCC and Clang both know how (x86-64, ARM64).
const C_FRAME_POINTER_FLAGS: &[&str] = if cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
{
    &["-fno-omit-frame-pointer", "-mno-omit-leaf-frame-pointer"]
} else {
    &["-fno-omit-frame-pointer"]
};

/// Makes every function of the program keep a frame pointer, so profilers
/// such as perf can walk the stack (`perf record -g`) without debug
/// information.
fn keep_frames(context: &Context, module: &Module) {
    use inkwell::attributes::AttributeLoc;
    for function in module.get_functions() {
        if function.count_basic_blocks() > 0 {
            // The counting that is called runs in a few instructions, and
            // would spend a third of them on the pointer.
            let counting = function.get_name().to_bytes().ends_with(b".called");
            let frames = if counting { "non-leaf" } else { "all" };
            function.add_attribute(
                AttributeLoc::Function,
                context.create_string_attribute("frame-pointer", frames),
            );
        }
    }
}

/// Gives every function of the program a symbol, so a profiler or debugger
/// shows its name: the compiler's own helpers (loop bodies, the nodes of a
/// block, retain and release) are private, and LLVM writes no symbol for a
/// private function, so its time would show under the function before it.
/// Internal functions are as private to the program, but named.
fn name_every_function(module: &Module) {
    use inkwell::module::Linkage;
    for function in module.get_functions() {
        if function.count_basic_blocks() > 0 && function.get_linkage() == Linkage::Private {
            function.set_linkage(Linkage::Internal);
        }
    }
}

/// Compiles a program to a native executable at `output`.
/// `source`, the program's files, names the functions that run a block's
/// statements after their lines, for profilers.
pub fn build(
    program: &Program,
    checked: &Checked,
    source: Option<&SourceMap>,
    output: &Path,
) -> Result<(), BuildError> {
    build_with(program, checked, source, output, &[])
}

thread_local! {
    /// Whether the program being built on this thread is a page's renderer
    /// (see [`build_renderer`]).
    static PAGE_RENDERER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Compiles a page to the native program that renders its HTML ahead of
/// the browser (frontend.rs). It only ever runs to print a page's HTML,
/// so, like the browser's build, it leaves out what shows a `ui` app in a
/// window: the desktop half of `ui` and the graphics engine under it.
pub fn build_renderer(
    program: &Program,
    checked: &Checked,
    output: &Path,
) -> Result<(), BuildError> {
    PAGE_RENDERER.set(true);
    // (Without the source files, no function is named after its line: an
    // edit that only moves lines gives the same code, taken from the
    // cache.)
    let built = build(program, checked, None, output);
    PAGE_RENDERER.set(false);
    built
}

/// What the runtime sees of the files a server keeps in the program and
/// serves itself (its frontend and admin). Their bytes are in an object of
/// their own ([`embedded_object`]), so that the runtime compiled with this
/// is the same for every page and is kept in the cache.
const EMBEDDED_DECLARATIONS: &str = "typedef struct WebEmbedded {\n    const char *path;\n    const unsigned char *bytes;\n    size_t length;\n} WebEmbedded;\nextern const WebEmbedded destrier_frontend_files[];\nextern const size_t destrier_frontend_count;\n";

/// Writes the object holding the files a server serves from memory:
/// `destrier_frontend_files`, a `WebEmbedded` per file (its served path and
/// bytes, each followed by a zero byte), and `destrier_frontend_count`.
/// LLVM writes it directly: compiling the bytes as a C array took seconds
/// for a page of a megabyte.
fn embedded_object(
    machine: &TargetMachine,
    files: &[(String, Vec<u8>)],
    object: &Path,
) -> Result<(), BuildError> {
    use inkwell::AddressSpace;
    use inkwell::module::Linkage;
    use inkwell::values::{BasicValue, GlobalValue};
    let context = Context::create();
    let module = context.create_module("embedded");
    let data = machine.get_target_data();
    module.set_triple(&machine.get_triple());
    module.set_data_layout(&data.get_data_layout());
    let size = context.ptr_sized_int_type(&data, None);
    let pointer = context.ptr_type(AddressSpace::default());
    let entry = context.struct_type(&[pointer.into(), pointer.into(), size.into()], false);
    let constant = |name: &str, bytes: &[u8]| -> GlobalValue {
        let value = context.const_string(bytes, true);
        let global = module.add_global(value.get_type(), None, name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global
    };
    let mut entries = Vec::new();
    for (index, (path, bytes)) in files.iter().enumerate() {
        let path = constant(&format!("destrier_frontend_path_{index}"), path.as_bytes());
        let bytes_global = constant(&format!("destrier_frontend_{index}"), bytes);
        entries.push(
            entry.const_named_struct(&[
                path.as_pointer_value().as_basic_value_enum(),
                bytes_global.as_pointer_value().as_basic_value_enum(),
                size.const_int(bytes.len() as u64, false)
                    .as_basic_value_enum(),
            ]),
        );
    }
    let table = entry.const_array(&entries);
    let global = module.add_global(table.get_type(), None, "destrier_frontend_files");
    global.set_initializer(&table);
    global.set_constant(true);
    let count = module.add_global(size, None, "destrier_frontend_count");
    count.set_initializer(&size.const_int(files.len() as u64, false));
    count.set_constant(true);
    machine
        .write_to_file(&module, FileType::Object, object)
        .map_err(|error| {
            BuildError::Tool(format!(
                "LLVM could not write the object of the served files: {error}"
            ))
        })
}

/// Like [`build`], with files a server serves from memory (its frontend).
pub fn build_with(
    program: &Program,
    checked: &Checked,
    source: Option<&SourceMap>,
    output: &Path,
    embedded: &[(String, Vec<u8>)],
) -> Result<(), BuildError> {
    let compiled = compile_program(program, checked, source, None, !embedded.is_empty())?;
    link_program(&compiled, output, embedded)
}

/// The runtime's parts a program uses, read from the functions its module
/// declares.
#[derive(Clone, Copy, Default)]
struct Uses {
    sql: bool,
    server: bool,
    security: bool,
    mail: bool,
    /// Metrics and traces: observe.c, in every server.
    observe: bool,
    /// The `metrics` module: servers count their requests.
    metrics: bool,
    redis: bool,
    /// Images resized (`images` module): images.c with stb.
    images: bool,
    /// ZIP archives (`zip` module): zip.c.
    zip: bool,
    /// Pages read (`html` module): html.c.
    html: bool,
    graphics: bool,
    /// The websocket client: the `http` module's `WebSocket`, and every
    /// app's window (an app may open sockets).
    websocket: bool,
    /// Connections and packets (`network` module): network.c, which uses
    /// websocket.c.
    network: bool,
    /// Sound commands passed along (an app's or a page's).
    sound: bool,
    /// Sounds played: the mixer itself.
    sound_player: bool,
}

/// Whether `module` passes sound commands along, and whether it plays
/// sounds (`play` and `wait` are the only ways to make one heard), or writes
/// them (`encode`).
fn sound_uses(module: &Module) -> (bool, bool) {
    let player = [
        "destrier_sound_kind",
        "destrier_sound_wait",
        "destrier_sound_ready",
        "destrier_sound_record",
        "destrier_sound_encode",
        "destrier_sound_encode_wav",
        "destrier_sound_shape",
    ]
    .iter()
    .any(|name| module.get_function(name).is_some());
    (
        player || module.get_function("destrier_sound_run").is_some(),
        player,
    )
}

impl Uses {
    fn of(module: &Module) -> Self {
        Uses {
            sql: ["destrier_sql_run", "destrier_sql_version"]
                .iter()
                .any(|name| module.get_function(name).is_some()),
            server: [
                "destrier_server_run",
                "destrier_server_publish",
                "destrier_server_stream",
                "destrier_server_fields",
                "destrier_server_reply",
                "destrier_server_state",
            ]
            .iter()
            .any(|name| module.get_function(name).is_some()),
            security: ["destrier_security_run", "destrier_hash_run"]
                .iter()
                .any(|name| module.get_function(name).is_some()),
            mail: module.get_function("destrier_mail_run").is_some(),
            observe: [
                "destrier_server_run",
                "destrier_server_route",
                "destrier_metrics_run",
                "destrier_trace_span",
                "destrier_trace_id",
            ]
            .iter()
            .any(|name| module.get_function(name).is_some()),
            metrics: module.get_function("destrier_metrics_run").is_some(),
            images: module.get_function("destrier_image_run").is_some(),
            zip: module.get_function("destrier_zip_run").is_some(),
            html: module.get_function("destrier_html_run").is_some(),
            redis: [
                "destrier_redis_run",
                "destrier_redis_listen",
                "destrier_redis_follow",
                "destrier_redis_subscribe",
            ]
            .iter()
            .any(|name| module.get_function(name).is_some()),
            graphics: [
                "destrier_graphics_run",
                "destrier_graphics_pick",
                "destrier_graphics_measure",
                "destrier_graphics_frame",
                "destrier_ui_kept",
            ]
            .iter()
            .any(|name| module.get_function(name).is_some())
                || module.get_function("destrier_graphics_next").is_some(),
            websocket: [
                "destrier_socket_run",
                "destrier_socket_messages",
                "destrier_graphics_run",
                "destrier_network_run",
            ]
            .iter()
            .any(|name| module.get_function(name).is_some()),
            network: module.get_function("destrier_network_run").is_some(),
            sound: sound_uses(module).0,
            sound_player: sound_uses(module).1,
        }
    }

    /// As kept beside a cached object: a letter per part used.
    fn text(self) -> String {
        [
            (self.sql, 'q'),
            (self.server, 's'),
            (self.security, 'c'),
            (self.mail, 'm'),
            (self.observe, 'o'),
            (self.metrics, 'n'),
            (self.redis, 'r'),
            (self.images, 'i'),
            (self.zip, 'z'),
            (self.html, 'h'),
            (self.graphics, 'g'),
            (self.websocket, 'w'),
            (self.network, 't'),
            (self.sound, 'a'),
            (self.sound_player, 'p'),
        ]
        .iter()
        .filter(|(used, _)| *used)
        .map(|(_, letter)| *letter)
        .collect()
    }

    fn read(text: &str) -> Self {
        Uses {
            sql: text.contains('q'),
            server: text.contains('s'),
            security: text.contains('c'),
            mail: text.contains('m'),
            observe: text.contains('o'),
            metrics: text.contains('n'),
            redis: text.contains('r'),
            images: text.contains('i'),
            zip: text.contains('z'),
            html: text.contains('h'),
            graphics: text.contains('g'),
            websocket: text.contains('w'),
            network: text.contains('t'),
            sound: text.contains('a'),
            sound_player: text.contains('p'),
        }
    }
}

/// Whether [`compile_program`] has the program made from `key` in the cache.
pub fn program_cached(key: u64) -> bool {
    cache_folder().is_some_and(|folder| {
        folder.join(format!("program-{key:016x}.o")).is_file()
            && folder.join(format!("program-{key:016x}.uses")).is_file()
    })
}

/// A program compiled to an object file, not linked yet.
pub struct ProgramObject {
    work: WorkDirectory,
    objects: Vec<PathBuf>,
    uses: Uses,
    foreign: Foreign,
    /// The runtime, compiling meanwhile.
    runtime: std::sync::Mutex<Option<StartedRuntime>>,
}

/// The C side of a program's `foreign` blocks: the functions written for
/// its calls (`None` without foreign functions) and the libraries to link.
#[derive(Clone, Default)]
struct Foreign {
    source: Option<String>,
    libraries: Vec<String>,
}

impl Foreign {
    fn of(program: &Program) -> Self {
        Foreign {
            source: crate::foreign::source(program),
            libraries: crate::foreign::libraries(program),
        }
    }
}

/// Compiles a program to an object file. With `key` (a [`cache_key`] of
/// everything the program is made from: its files, and how they were
/// changed for the command), an object built before from the same is taken
/// from the cache folder, and a new one kept there: a server whose own files
/// did not change is not compiled again when only its page did.
///
/// The runtime starts compiling as soon as what the program uses is known,
/// for a server serving files built in when `frontend` (a guess: linking
/// compiles it again if it was wrong).
pub fn compile_program(
    program: &Program,
    checked: &Checked,
    source: Option<&SourceMap>,
    key: Option<u64>,
    frontend: bool,
) -> Result<ProgramObject, BuildError> {
    let started = std::time::Instant::now();
    let work = WorkDirectory::new()?;
    // Looking at the IR wants it made.
    let key = key.filter(|_| std::env::var_os("DESTRIER_DUMP_IR").is_none());
    // The program's objects are parts kept in the cache on their own
    // (objects.rs): the program's entry lists them.
    let names = key.map(|key| {
        (
            format!("program-{key:016x}.parts"),
            format!("program-{key:016x}.uses"),
        )
    });
    if let Some((parts_name, uses_name)) = &names
        && let Some((objects, uses)) = cached_objects(parts_name, uses_name, &work)
    {
        timed("program: object from the cache", started);
        let runtime = StartedRuntime::start(uses, frontend, &work);
        return Ok(ProgramObject {
            work,
            objects,
            uses,
            foreign: Foreign::of(program),
            runtime: std::sync::Mutex::new(runtime),
        });
    }
    let machine = target_machine()?;
    let context = Context::create();
    let module = generated_module(&context, program, checked, source, &machine)?;
    timed("program: LLVM code", started);
    // The same code generated before (by this `dst` or another build of it)
    // gives the same objects: they come from the cache, not optimized again.
    let optimized_names = (cache_folder().is_some()
        && std::env::var_os("DESTRIER_DUMP_IR").is_none())
    .then(|| optimized_key(&module, &machine));
    let optimized_names = optimized_names.map(|key| {
        (
            format!("program-optimized-{key:016x}.parts"),
            format!("program-optimized-{key:016x}.uses"),
            key,
        )
    });
    if let Some((parts_name, uses_name, _)) = &optimized_names
        && let Some((objects, uses)) = cached_objects(parts_name, uses_name, &work)
    {
        timed("program: optimized object from the cache", started);
        if let Some((parts, uses_entry)) = &names {
            keep_entry(&work, &objects_list(parts_name), &uses, parts, uses_entry);
        }
        let runtime = StartedRuntime::start(uses, frontend, &work);
        return Ok(ProgramObject {
            work,
            objects,
            uses,
            foreign: Foreign::of(program),
            runtime: std::sync::Mutex::new(runtime),
        });
    }
    let description = crate::objects::Machine {
        triple: machine.get_triple().as_str().to_string_lossy().into_owned(),
        cpu: machine.get_cpu().to_string_lossy().into_owned(),
        features: machine.get_feature_string().to_string_lossy().into_owned(),
        position_independent: true,
    };
    let module = optimized_module(&context, module, &machine, &description)?;
    timed("program: LLVM code and optimization", started);
    if keep_frame_pointers() {
        keep_frames(&context, &module);
    }
    name_every_function(&module);
    let uses = Uses::of(&module);
    let runtime = StartedRuntime::start(uses, frontend, &work);
    let cached = |name: &str| cached_file(name);
    let keep = |file: &Path, name: &str| keep_in_cache(file, name);
    let written =
        crate::objects::write(&module, &machine, &description, &work.path, &cached, &keep)
            .map_err(BuildError::Tool)?;
    timed("program: object file", started);
    if names.is_some() || optimized_names.is_some() {
        // A program written in one piece keeps it as its only part, named
        // after what it was made from.
        let whole = key.or(optimized_names.as_ref().map(|(_, _, key)| *key));
        let mut listed = Vec::new();
        for (index, part) in written.iter().enumerate() {
            match &part.cached {
                Some(name) => listed.push(name.clone()),
                None => {
                    let name = format!("part-{key:016x}-{index}.o", key = whole.unwrap_or(0));
                    keep_in_cache(&part.object, &name);
                    listed.push(name);
                }
            }
        }
        if let Some((parts_name, uses_name)) = &names {
            keep_entry(&work, &listed, &uses, parts_name, uses_name);
        }
        if let Some((parts_name, uses_name, _)) = &optimized_names {
            keep_entry(&work, &listed, &uses, parts_name, uses_name);
        }
    }
    Ok(ProgramObject {
        work,
        objects: written.into_iter().map(|part| part.object).collect(),
        uses,
        foreign: Foreign::of(program),
        runtime: std::sync::Mutex::new(runtime),
    })
}

/// The objects of a program entry in the cache (`program-....parts`, listing
/// its parts, and `.uses`), copied into `work`: none when the entry or one
/// of its parts is missing.
fn cached_objects(
    parts_name: &str,
    uses_name: &str,
    work: &WorkDirectory,
) -> Option<(Vec<PathBuf>, Uses)> {
    let uses = cached_file(uses_name).and_then(|file| std::fs::read_to_string(file).ok())?;
    let parts = cached_file(parts_name).and_then(|file| std::fs::read_to_string(file).ok())?;
    let objects = parts
        .lines()
        .enumerate()
        .map(|(index, name)| {
            let object = work.path.join(format!("cached{index}.o"));
            let found = cached_file(name)?;
            std::fs::copy(&found, &object).ok()?;
            Some(object)
        })
        .collect::<Option<Vec<_>>>()?;
    (!objects.is_empty()).then(|| (objects, Uses::read(&uses)))
}

/// The parts a program entry lists, read again from the cache.
fn objects_list(parts_name: &str) -> Vec<String> {
    cached_file(parts_name)
        .and_then(|file| std::fs::read_to_string(file).ok())
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Keeps a program entry: the list of its parts (already in the cache) and
/// what it uses of the runtime.
fn keep_entry(
    work: &WorkDirectory,
    listed: &[String],
    uses: &Uses,
    parts_name: &str,
    uses_name: &str,
) {
    if listed.is_empty() {
        return;
    }
    // The parts first: an entry is used only with them.
    let uses_file = work.path.join("entry.uses");
    let list = work.path.join("entry.parts");
    if std::fs::write(&uses_file, uses.text()).is_ok()
        && std::fs::write(&list, listed.join("\n")).is_ok()
    {
        keep_in_cache(&uses_file, uses_name);
        keep_in_cache(&list, parts_name);
    }
}

/// The C compiler that compiles the runtime and links programs: `CC`, or
/// `cc`.
fn c_compiler() -> String {
    if let Some(abi) = for_android() {
        // A missing NDK is reported when the compiler cannot be run.
        return crate::android::compiler(abi).unwrap_or_else(|problem| {
            eprintln!("error: {problem}");
            format!("{}-clang", abi.triple())
        });
    }
    if let Some(platform) = for_ios() {
        return crate::ios::compiler(platform).unwrap_or_else(|problem| {
            eprintln!("error: {problem}");
            "xcrun".to_string()
        });
    }
    if CROSS_WINDOWS.load(std::sync::atomic::Ordering::Relaxed) {
        return windows_cross_compiler();
    }
    let default = if cfg!(windows) { "gcc" } else { "cc" };
    std::env::var("CC").unwrap_or_else(|_| default.to_string())
}

/// MinGW-w64's GCC on Linux or macOS: DESTRIER_WINDOWS_CC, else the first
/// of its usual names found (the POSIX threads one first: the runtime's
/// threads are pthreads).
fn windows_cross_compiler() -> String {
    if let Ok(compiler) = std::env::var("DESTRIER_WINDOWS_CC") {
        return compiler;
    }
    let found = |name: &str| {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|folder| folder.join(name).is_file())
        })
    };
    ["x86_64-w64-mingw32-gcc-posix", "x86_64-w64-mingw32-gcc"]
        .into_iter()
        .find(|name| found(name))
        .unwrap_or("x86_64-w64-mingw32-gcc")
        .to_string()
}

/// MinGW-w64's resource compiler, beside its GCC: `windres`, or
/// `x86_64-w64-mingw32-windres` on Linux and macOS.
pub fn windows_resource_compiler() -> String {
    if cfg!(windows) {
        return std::env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
    }
    let compiler = windows_cross_compiler();
    match compiler.rfind("-gcc") {
        Some(at) => format!("{}-windres", &compiler[..at]),
        None => "x86_64-w64-mingw32-windres".to_string(),
    }
}

/// Calls of functions never declared, and values of another type: mistakes
/// that some C compilers let through and others refuse.
const DECLARED_FLAGS: [&str; 3] = [
    "-Werror=implicit-function-declaration",
    "-Werror=int-conversion",
    "-Werror=incompatible-pointer-types",
];

/// What stops a program rather than let it write past a buffer: a mark on
/// the stack of functions with arrays, and the C library's checked copies.
/// As the libraries `dst` carries are compiled (build.rs).
const HARDENING_FLAGS: [&str; 3] = [
    "-fstack-protector-strong",
    "-U_FORTIFY_SOURCE",
    "-D_FORTIFY_SOURCE=2",
];

/// The flags of `DESTRIER_RUNTIME_FLAGS`: scripts/check-runtime.sh asks for
/// every warning with them.
fn asked_flags() -> Vec<std::ffi::OsString> {
    let flags = std::env::var("DESTRIER_RUNTIME_FLAGS").unwrap_or_default();
    flags.split_whitespace().map(|flag| flag.into()).collect()
}

/// The sanitizer the runtime is checked with, `DESTRIER_SANITIZE=address`:
/// for the tests of the runtime itself (scripts/sanitize.sh). Memory then
/// comes from the system's allocator, which the sanitizer watches.
fn sanitizer() -> Option<String> {
    std::env::var("DESTRIER_SANITIZE")
        .ok()
        .filter(|sanitizer| !sanitizer.is_empty())
}

/// The runtime a program is linked with: its source, the parts that source
/// includes, and the C compiler's flags. It depends on what the program
/// uses, and on whether a server serves files built in (`frontend`).
struct RuntimeSource {
    compiler: String,
    flags: Vec<std::ffi::OsString>,
    /// `runtime.c`, with the parts it includes named at its end.
    source: String,
    /// The parts' files, written beside `runtime.c`.
    parts: Vec<(&'static str, &'static str)>,
    graphics: bool,
}

impl RuntimeSource {
    fn new(uses: Uses, frontend: bool) -> Self {
        // A program that runs SQL gets the runtime's SQL part, one that
        // serves the server part. Objects come from mimalloc
        // (runtime/mimalloc), linked with the program.
        // Every function starts on a 64-byte boundary, as the program's do
        // (see `configure_llvm`): otherwise a change anywhere in the runtime
        // moves all that follows it, and the short loops of a map's look-ups
        // ran up to a fifth slower for it.
        // No fused multiply-add, which rounds once where two operations
        // round twice: a Float would depend on the processor (math.c).
        let mut flags: Vec<std::ffi::OsString> = vec![
            "-O2".into(),
            "-std=c11".into(),
            "-pthread".into(),
            "-falign-functions=64".into(),
            "-ffp-contract=off".into(),
        ];
        flags.extend(DECLARED_FLAGS.iter().map(|flag| flag.into()));
        if !for_windows() {
            flags.extend(HARDENING_FLAGS.iter().map(|flag| flag.into()));
        }
        let mut source = RUNTIME.to_string();
        let mut parts = Vec::new();
        // On Windows: MinGW-w64's C library under win32.h, and its own
        // allocator (mimalloc is compiled for the system `dst` runs on).
        if for_windows() {
            flags.push("-DDESTRIER_WINDOWS".into());
            parts.push(("win32.h", WINDOWS_HEADER));
        } else if let Some(abi) = for_android() {
            // mimalloc built for Android when `dst` was (else Android's own
            // allocator). Position-independent, for a program as for an
            // app's library.
            flags.extend(["-DDESTRIER_ANDROID".into(), "-fPIC".into()]);
            if !android_allocator(abi).is_empty() {
                flags.push("-DDESTRIER_MIMALLOC".into());
            }
            // Its own HTTP client: an app cannot load the system's libcurl.
            flags.push("-DDESTRIER_HTTP_NATIVE".into());
            parts.push(("http_native.c", HTTP_NATIVE_RUNTIME));
            // An app's library, started by SDL's activity (`dst bundle`).
            if std::env::var_os("DESTRIER_ANDROID_APP").is_some() {
                flags.push("-DDESTRIER_ANDROID_APP".into());
            }
        } else if for_ios().is_some() {
            // Apple's own allocator, and its own HTTP client: iOS has no
            // libcurl for programs.
            flags.extend(["-DDESTRIER_IOS".into(), "-fPIC".into()]);
            flags.push("-DDESTRIER_HTTP_NATIVE".into());
            parts.push(("http_native.c", HTTP_NATIVE_RUNTIME));
            if std::env::var_os("DESTRIER_IOS_APP").is_some() {
                flags.push("-DDESTRIER_IOS_APP".into());
            }
        } else {
            if sanitizer().is_none() {
                flags.push("-DDESTRIER_MIMALLOC".into());
            }
            // What a rendered page asks its own server.
            flags.push("-DDESTRIER_HTTP_OWN".into());
            parts.push(("http_native.c", HTTP_NATIVE_RUNTIME));
        }
        // First: the server and the `sql` module report to it.
        if uses.observe || uses.server {
            source.push_str("\n#include \"observe.c\"\n");
            parts.push(("observe.c", OBSERVE_RUNTIME));
            flags.push("-DDESTRIER_OBSERVE".into());
        }
        if uses.metrics {
            flags.push("-DDESTRIER_METRICS".into());
        }
        if uses.sql {
            source.push_str("\n#include \"sql.c\"\n");
            parts.extend([
                ("sql.c", SQL_RUNTIME),
                ("statements.c", STATEMENTS_RUNTIME),
                ("vectors.c", VECTORS_RUNTIME),
            ]);
            flags.push("-DDESTRIER_SQL".into());
        }
        if frontend {
            source.push_str("\n#include \"frontend.c\"\n");
            parts.push(("frontend.c", EMBEDDED_DECLARATIONS));
            flags.push("-DDESTRIER_FRONTEND".into());
        }
        if uses.server {
            source.push_str("\n#include \"server.c\"\n");
            parts.push(("server.c", SERVER_RUNTIME));
            flags.push("-DDESTRIER_SERVER".into());
            if for_windows() {
                parts.extend([("wepoll.c", WEPOLL_SOURCE), ("wepoll.h", WEPOLL_HEADER)]);
            }
        }
        if uses.security {
            source.push_str("\n#include \"security.c\"\n");
            parts.push(("security.c", SECURITY_RUNTIME));
            flags.push("-DDESTRIER_SECURITY".into());
        }
        if uses.mail {
            source.push_str("\n#include \"mail.c\"\n");
            parts.push(("mail.c", MAIL_RUNTIME));
            flags.push("-DDESTRIER_MAIL".into());
        }
        // Tables may be kept in Redis: a program using SQL gets the Redis
        // part too, with its tables (redis_tables.c).
        if uses.redis || uses.sql {
            source.push_str("\n#include \"redis.c\"\n");
            parts.extend([
                ("redis.c", REDIS_RUNTIME),
                ("redis_tables.c", REDIS_TABLES_RUNTIME),
            ]);
            flags.push("-DDESTRIER_REDIS".into());
        }
        // Before graphics.c, which opens an app's sockets with it.
        if uses.websocket {
            source.push_str("\n#include \"websocket.c\"\n");
            parts.push(("websocket.c", WEBSOCKET_RUNTIME));
            flags.push("-DDESTRIER_WEBSOCKET".into());
        }
        if uses.network {
            source.push_str("\n#include \"network.c\"\n");
            parts.push(("network.c", NETWORK_RUNTIME));
        }
        if uses.graphics {
            source.push_str("\n#include \"graphics.c\"\n");
            flags.push("-DDESTRIER_GRAPHICS".into());
        }
        // After graphics.c, whose stb_image it then uses.
        if uses.images {
            source.push_str("\n#include \"images.c\"\n");
            parts.extend([
                ("images.c", IMAGES_RUNTIME),
                ("stb_image.h", STB_IMAGE_HEADER),
                ("stb_image_write.h", STB_IMAGE_WRITE_HEADER),
            ]);
            flags.push("-DDESTRIER_IMAGES".into());
        }
        if uses.zip {
            source.push_str("\n#include \"zip.c\"\n");
            parts.push(("zip.c", ZIP_RUNTIME));
            flags.push("-DDESTRIER_ZIP".into());
        }
        if uses.html {
            source.push_str("\n#include \"html.c\"\n");
            parts.push(("html.c", HTML_RUNTIME));
            flags.push("-DDESTRIER_HTML".into());
        }
        // Before sound.c, for a reason of its own (below).
        if uses.graphics || uses.sound_player {
            source.push_str("\n#include \"microphone.c\"\n");
            parts.push(("microphone.c", MICROPHONE_RUNTIME));
        }
        // Last: it ends with stb_vorbis, whose macros nothing after sees.
        if uses.sound {
            source.push_str("\n#include \"sound.c\"\n");
            parts.push(("sound.c", SOUND_RUNTIME));
            flags.push("-DDESTRIER_SOUND".into());
        }
        if uses.sound_player {
            parts.push(("stb_vorbis.h", STB_VORBIS_HEADER));
            parts.push(("mp3.c", MP3_RUNTIME));
            parts.push(("vorbis.c", VORBIS_RUNTIME));
            flags.push("-DDESTRIER_SOUND_PLAYER".into());
        }
        // Part of the cache's key, so a build without frame pointers has its own.
        if keep_frame_pointers() {
            flags.extend(C_FRAME_POINTER_FLAGS.iter().map(|flag| flag.into()));
        }
        if let Some(sanitizer) = sanitizer() {
            flags.extend([format!("-fsanitize={sanitizer}").into(), "-g".into()]);
        }
        // Last, so that they win.
        flags.extend(asked_flags());
        RuntimeSource {
            compiler: c_compiler(),
            flags,
            source,
            parts,
            graphics: uses.graphics,
        }
    }
}

/// Writes the runtime into `folder` and compiles it there (or takes it from
/// the cache): [`compiled_runtime`].
fn compile_runtime(runtime: &RuntimeSource, folder: &Path) -> Result<PathBuf, BuildError> {
    let write_error =
        |error: std::io::Error| BuildError::Tool(format!("cannot write the runtime: {error}"));
    std::fs::create_dir_all(folder).map_err(write_error)?;
    for (name, text) in &runtime.parts {
        std::fs::write(folder.join(name), text).map_err(write_error)?;
    }
    if runtime.graphics {
        write_graphics(folder).map_err(write_error)?;
    }
    std::fs::write(folder.join("runtime.c"), &runtime.source).map_err(write_error)?;
    compiled_runtime(
        &runtime.compiler,
        &runtime.flags,
        &runtime.source,
        folder,
        true,
    )
}

/// The runtime being compiled on a thread of its own while the program's
/// object is written: compiling it is most of a build from an empty cache.
/// Whether files will be served is not known yet then: `frontend` is the
/// guess it was started with.
struct StartedRuntime {
    frontend: bool,
    handle: std::thread::JoinHandle<Result<PathBuf, String>>,
}

impl StartedRuntime {
    fn start(uses: Uses, frontend: bool, work: &WorkDirectory) -> Option<StartedRuntime> {
        let frontend = uses.server && frontend;
        let folder = work.path.join("runtime");
        let handle = std::thread::Builder::new()
            .name("runtime".to_string())
            .spawn(move || {
                compile_runtime(&RuntimeSource::new(uses, frontend), &folder).map_err(|error| {
                    match error {
                        BuildError::Tool(message) => message,
                        BuildError::Program(diagnostic) => diagnostic.message,
                    }
                })
            })
            .ok()?;
        Some(StartedRuntime { frontend, handle })
    }
}

/// Lets a program `dst` starts find the libraries shipped beside `dst`
/// (the screen readers' `libdestrier_access`): `dst`'s folder goes at the
/// end of DESTRIER_GRAPHICS_LIBRARIES, which graphics.c searches first.
pub fn libraries_beside_dst(command: &mut std::process::Command) {
    let Some(folder) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return;
    };
    let mut folders = std::env::var("DESTRIER_GRAPHICS_LIBRARIES").unwrap_or_default();
    if !folders.is_empty() {
        folders.push(if cfg!(windows) { ';' } else { ':' });
    }
    folders.push_str(&folder.to_string_lossy());
    command.env("DESTRIER_GRAPHICS_LIBRARIES", folders);
}

/// Links a compiled program with the runtime into the executable `output`,
/// with the files a server serves from memory (`embedded`).
pub fn link_program(
    compiled: &ProgramObject,
    output: &Path,
    embedded: &[(String, Vec<u8>)],
) -> Result<(), BuildError> {
    let started = std::time::Instant::now();
    let work = &compiled.work;
    let uses = compiled.uses;
    let write_error =
        |error: std::io::Error| BuildError::Tool(format!("cannot write the runtime: {error}"));
    let frontend = uses.server && !embedded.is_empty();
    let windows = for_windows();
    let android = for_android();
    let mut objects = compiled.objects.clone();
    if frontend {
        let files = work.path.join("embedded.o");
        embedded_object(&target_machine()?, embedded, &files)?;
        objects.push(files);
    }
    let mut extra: Vec<std::ffi::OsString> = Vec::new();
    // On Android and iOS the HTTP client's TLS comes from these libraries too: they
    // are linked whenever `dst` has them (only what is used is taken).
    let ios = for_ios();
    let android_http = android.is_some_and(|abi| !android_library(abi).is_empty())
        || ios.is_some_and(|platform| !ios_library(platform).is_empty());
    if uses.sql
        || uses.server
        || uses.security
        || uses.mail
        || uses.redis
        || uses.websocket
        || uses.images
        || android_http
    {
        let library = work.path.join("libdestrier_bundled.a");
        let bytes = match (android, ios) {
            (Some(abi), _) => android_library(abi),
            (_, Some(platform)) => ios_library(platform),
            _ if windows => WINDOWS_SQL_LIBRARY,
            _ => SQL_LIBRARY,
        };
        if bytes.is_empty() && ios.is_some() {
            return Err(BuildError::Tool(
                "this `dst` was built without Xcode's iOS SDKs, so it has no SQLite, TLS and WebP for \
                 iOS programs: install Xcode and build `dst` again"
                    .to_string(),
            ));
        }
        if bytes.is_empty() && android.is_some() {
            return Err(BuildError::Tool(
                "this `dst` was built without the Android NDK, so it has no SQLite, TLS and WebP for \
                 Android programs: set ANDROID_NDK_HOME and build `dst` again"
                    .to_string(),
            ));
        }
        if bytes.is_empty() {
            return Err(BuildError::Tool(
                "this `dst` was built without MinGW-w64's GCC, so it has no SQLite, TLS and WebP for \
                 Windows programs: install MinGW-w64 and build `dst` again"
                    .to_string(),
            ));
        }
        std::fs::write(&library, bytes).map_err(write_error)?;
        extra.push(library.into_os_string());
    }
    let allocator_bytes = match android {
        Some(abi) => android_allocator(abi),
        None if windows || ios.is_some() || sanitizer().is_some() => &[],
        None => ALLOCATOR_LIBRARY,
    };
    if !allocator_bytes.is_empty() {
        let allocator = work.path.join("libdestrier_alloc.a");
        std::fs::write(&allocator, allocator_bytes).map_err(write_error)?;
        extra.push(allocator.into_os_string());
    }

    // The runtime, compiled while the program's object was written when
    // the guess made then (whether files are served) was right.
    let started_runtime = compiled
        .runtime
        .lock()
        .ok()
        .and_then(|mut started| started.take());
    let runtime_object = match started_runtime {
        Some(started) if started.frontend == frontend => started
            .handle
            .join()
            .unwrap_or_else(|_| Err("compiling the runtime stopped unexpectedly".to_string()))
            .map_err(BuildError::Tool)?,
        _ => compile_runtime(&RuntimeSource::new(uses, frontend), &work.path)?,
    };
    let compiler = c_compiler();
    timed("program: runtime", started);
    // The functions calling C libraries, compiled with the program (they
    // are small, and change with its declarations), then the libraries.
    if let Some(glue) = &compiled.foreign.source {
        let glue_source = work.path.join("foreign.c");
        std::fs::write(&glue_source, glue).map_err(write_error)?;
        let glue_object = work.path.join("foreign.o");
        let result = Command::new(&compiler)
            .args(["-O2", "-std=c11", "-w", "-fno-builtin", "-fPIC", "-c", "-o"])
            .arg(&glue_object)
            .arg(&glue_source)
            .output()
            .map_err(|error| {
                BuildError::Tool(format!(
                    "cannot run the C compiler `{compiler}` for the foreign functions: {error}"
                ))
            })?;
        if !result.status.success() {
            return Err(BuildError::Tool(format!(
                "compiling the foreign functions with `{compiler}` failed:\n{}",
                String::from_utf8_lossy(&result.stderr)
            )));
        }
        objects.push(glue_object);
    }
    let libraries = foreign_libraries(&compiler, &compiled.foreign.libraries, work)?;
    let mut link = Command::new(&compiler);
    link.arg("-O2")
        .arg("-o")
        .arg(output)
        .args(&objects)
        .arg(&runtime_object)
        .args(&libraries)
        .args(&extra)
        .arg("-lm")
        .arg("-pthread");
    if let Some(sanitizer) = sanitizer() {
        link.arg(format!("-fsanitize={sanitizer}"));
    }
    if windows {
        // MinGW's own libraries inside the program, so that it runs alone;
        // a bundled app opens no console (DESTRIER_WINDOWS_GUI).
        link.arg("-static");
        // Winsock, and the system's random numbers (Mbed TLS).
        link.args(["-lws2_32", "-lbcrypt", "-lcrypt32"]);
        if std::env::var_os("DESTRIER_WINDOWS_GUI").is_some() {
            link.arg("-mwindows");
        }
        // Its icon and version, compiled by `dst bundle` (windres).
        if let Some(resources) = std::env::var_os("DESTRIER_WINDOWS_RESOURCES") {
            link.arg(resources);
        }
    } else if android.is_some() {
        // Android's log, where an app's output goes; an app is a library
        // its activity loads (DESTRIER_ANDROID_APP, from `dst bundle`).
        link.args(["-ldl", "-llog"]);
        if std::env::var_os("DESTRIER_ANDROID_APP").is_some() {
            link.args(["-landroid", "-shared", "-Wl,-soname,libmain.so"]);
        }
    } else if ios.is_some() {
        // The system checks servers' certificates (tls.c).
        link.args([
            "-ldl",
            "-framework",
            "Security",
            "-framework",
            "CoreFoundation",
        ]);
        // Apps reach UIKit and UserNotifications as Objective-C messages
        // (graphics.c: the last save before iOS suspends the app, and
        // `notify_at`).
        link.args([
            "-lobjc",
            "-framework",
            "Foundation",
            "-framework",
            "UIKit",
            "-framework",
            "UserNotifications",
        ]);
        // An app starts in SDL's UIKit application (DESTRIER_IOS_APP, from
        // `dst bundle --target ios`), which then calls the program.
        if std::env::var_os("DESTRIER_IOS_APP").is_some() {
            link.arg("-Wl,-e,_destrier_ios_start");
        }
        // A simulator app's entitlements (`dst bundle --target
        // ios-simulator`): the simulator reads them from this section.
        if let Some(entitlements) = std::env::var_os("DESTRIER_IOS_ENTITLEMENTS") {
            let mut section = std::ffi::OsString::from("-Wl,-sectcreate,__TEXT,__entitlements,");
            section.push(entitlements);
            link.arg(section);
        }
    } else {
        link.arg("-ldl");
        // The system draws the characters the fonts lack (text.c).
        if cfg!(target_os = "macos") && uses.graphics {
            link.args(["-framework", "CoreFoundation"]);
        }
    }
    let result = link.output().map_err(|error| {
        BuildError::Tool(format!(
            "cannot run the C compiler `{compiler}` to link the program: {error}"
        ))
    })?;
    if !result.status.success() {
        return Err(BuildError::Tool(format!(
            "linking with `{compiler}` failed:\n{}",
            String::from_utf8_lossy(&result.stderr)
        )));
    }
    timed("program: linked", started);
    Ok(())
}

/// What the linker is given for the libraries of foreign blocks: `-lm` for
/// a name, the file for a path (a C file compiled first), and the folders
/// of `DESTRIER_LIBRARY_PATH` to search, also when the program runs.
fn foreign_libraries(
    compiler: &str,
    libraries: &[String],
    work: &WorkDirectory,
) -> Result<Vec<std::ffi::OsString>, BuildError> {
    let mut arguments: Vec<std::ffi::OsString> = Vec::new();
    if libraries.is_empty() {
        return Ok(arguments);
    }
    let mut folders: Vec<PathBuf> = std::env::var_os("DESTRIER_LIBRARY_PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    for (index, library) in libraries.iter().enumerate() {
        if !crate::modules::is_library_path(library) {
            // On Windows the C library is always linked, and has no `-lc`.
            if library == "c" && for_windows() {
                continue;
            }
            arguments.push(format!("-l{library}").into());
            continue;
        }
        let path = PathBuf::from(library);
        if !path.is_file() {
            return Err(BuildError::Tool(format!(
                "the foreign block's library `{library}` does not exist"
            )));
        }
        if library.ends_with(".c") {
            let object = work.path.join(format!("foreign-{index}.o"));
            let result = Command::new(compiler)
                .args(["-O2", "-fPIC", "-c", "-o"])
                .arg(&object)
                .arg(&path)
                .output()
                .map_err(|error| {
                    BuildError::Tool(format!("cannot run the C compiler `{compiler}`: {error}"))
                })?;
            if !result.status.success() {
                return Err(BuildError::Tool(format!(
                    "compiling `{library}` with `{compiler}` failed:\n{}",
                    String::from_utf8_lossy(&result.stderr)
                )));
            }
            arguments.push(object.into_os_string());
        } else {
            if (library.ends_with(".so") || library.ends_with(".dylib"))
                && let Some(folder) = path.parent()
            {
                folders.push(folder.to_path_buf());
            }
            arguments.push(path.into_os_string());
        }
    }
    for folder in folders {
        let mut search = std::ffi::OsString::from("-L");
        search.push(&folder);
        arguments.insert(0, search);
        // Windows finds a program's libraries beside it, or on PATH.
        if for_windows() {
            continue;
        }
        let mut run = std::ffi::OsString::from("-Wl,-rpath,");
        run.push(&folder);
        arguments.push(run);
    }
    Ok(arguments)
}

/// The runtime compiled to an object file: `runtime.c` in `folder`
/// (`source`, with the parts it includes beside it), compiled by `compiler`
/// with `flags`. Compiling it takes most of a build's time from an empty
/// cache (about 10 seconds for a server using SQL, against 2.5 for the
/// program itself), and it is the same for most programs, so the object is
/// kept in the cache folder ([`cache_folder`]) under a name made from
/// everything that goes into it: the source, the flags, and the compiler's
/// path and version. When the cache folder cannot be used, the runtime is
/// compiled in `folder`.
///
/// With `in_parts` and GCC, the runtime is compiled on every core:
/// [`compile_in_parts`].
fn compiled_runtime(
    compiler: &str,
    flags: &[std::ffi::OsString],
    source: &str,
    folder: &Path,
    in_parts: bool,
) -> Result<PathBuf, BuildError> {
    // The compiler's version: an update of it, or another compiler under
    // the same name, makes another object.
    let version = Command::new(compiler)
        .arg("--version")
        .output()
        .ok()
        .filter(|version| version.status.success());
    let in_parts = in_parts
        && std::env::var_os("DESTRIER_RUNTIME_WHOLE").is_none()
        && sanitizer().is_none()
        && version
            .as_ref()
            .is_some_and(|version| is_gcc(&version.stdout));
    let web = std::env::var_os("DESTRIER_RUNTIME_WHOLE").is_none()
        && flags.iter().any(|flag| flag == "-DDESTRIER_WEB")
        && version
            .as_ref()
            .is_some_and(|version| is_clang_of_this_llvm(&version.stdout));
    let input = folder.join("runtime.c");
    let compile = |object: &Path| -> Result<(), BuildError> {
        if in_parts && compile_in_parts(compiler, flags, &input, object) {
            return Ok(());
        }
        if web && compile_web_in_parts(compiler, flags, &input, object) {
            return Ok(());
        }
        let result = Command::new(compiler)
            .args(flags)
            .arg("-c")
            .arg("-o")
            .arg(object)
            .arg(&input)
            .output()
            .map_err(|error| {
                BuildError::Tool(format!(
                    "cannot run the C compiler `{compiler}` to compile the runtime: {error}"
                ))
            })?;
        if !result.status.success() {
            return Err(BuildError::Tool(format!(
                "compiling the runtime with `{compiler}` failed:\n{}",
                String::from_utf8_lossy(&result.stderr)
            )));
        }
        Ok(())
    };
    let in_work = folder.join("runtime.o");
    let Some(cache) = cache_folder() else {
        compile(&in_work)?;
        return Ok(in_work);
    };
    let Some(version) = version else {
        compile(&in_work)?;
        return Ok(in_work);
    };
    let mut key = Fnv::new();
    key.add(env!("CARGO_PKG_VERSION").as_bytes());
    key.add(compiler.as_bytes());
    key.add(&version.stdout);
    for flag in flags {
        key.add(flag.as_encoded_bytes());
    }
    key.add(if in_parts || web {
        b"in parts"
    } else {
        b"whole"
    });
    // `source` is runtime.c with the parts it includes named at its end.
    for part in [
        source,
        WEB_HEADER,
        WINDOWS_HEADER,
        WEPOLL_SOURCE,
        WEPOLL_HEADER,
        SQL_RUNTIME,
        STATEMENTS_RUNTIME,
        VECTORS_RUNTIME,
        SERVER_RUNTIME,
        SECURITY_RUNTIME,
        MAIL_RUNTIME,
        OBSERVE_RUNTIME,
        WEBSOCKET_RUNTIME,
        NETWORK_RUNTIME,
        REDIS_RUNTIME,
        REDIS_TABLES_RUNTIME,
        EMBEDDED_DECLARATIONS,
        GRAPHICS_RUNTIME,
        TEXT_RUNTIME,
        HTTP_NATIVE_RUNTIME,
        STB_TRUETYPE_HEADER,
        SOUND_RUNTIME,
        MICROPHONE_RUNTIME,
        STB_VORBIS_HEADER,
    ] {
        key.add(part.as_bytes());
    }
    key.add(DEFAULT_FONT);
    let cached_object = cache.join(format!("runtime-{:016x}.o", key.finish()));
    let kept = || {
        if !cached_object.is_file() {
            return false;
        }
        // Used now: pruning (below) keeps it.
        if let Ok(file) = std::fs::File::options().append(true).open(&cached_object) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        true
    };
    if kept() {
        return Ok(cached_object);
    }
    // Builds that start together (tests, a program for several platforms)
    // need the same runtime: one compiles it, and the others wait for it.
    // The lock goes with its file, also when the build is stopped. Where
    // files cannot be locked, each compiles its own.
    let lock = cache.join(format!("runtime-{:016x}.lock", key.finish()));
    let held = std::fs::create_dir_all(&cache)
        .and_then(|()| std::fs::File::create(&lock))
        .and_then(|file| file.lock().map(|()| file));
    if held.is_ok() && kept() {
        return Ok(cached_object);
    }
    compile(&in_work)?;
    // Copied under a temporary name, then renamed: builds running at the
    // same time never see half an object.
    let partial = cache.join(format!(
        "runtime-{:016x}.{}.partial",
        key.finish(),
        std::process::id()
    ));
    if std::fs::create_dir_all(&cache).is_ok()
        && std::fs::copy(&in_work, &partial).is_ok()
        && std::fs::rename(&partial, &cached_object).is_ok()
    {
        // The others waiting have it open, and need it no longer.
        let _ = std::fs::remove_file(&lock);
        prune_cache(&cache);
    } else {
        let _ = std::fs::remove_file(&partial);
    }
    drop(held);
    Ok(in_work)
}

/// Whether the C compiler that printed `version` (its `--version`) is GCC.
/// Clang says so; Apple's `gcc` is Clang.
fn is_gcc(version: &[u8]) -> bool {
    let version = String::from_utf8_lossy(version);
    version.contains("Free Software Foundation") && !version.contains("clang")
}

/// Compiles the runtime (`input`) to `object` with GCC on every core: its
/// link-time optimization reads the runtime once (`-flto`), then optimizes
/// and compiles it in parts at the same time, into one relocatable object
/// (`-r`) holding machine code only. A single `-O2` compile of the runtime
/// keeps one core busy for its whole time instead. Whether it worked: when
/// it did not (a GCC without link-time optimization), the runtime is
/// compiled whole.
fn compile_in_parts(
    compiler: &str,
    flags: &[std::ffi::OsString],
    input: &Path,
    object: &Path,
) -> bool {
    let jobs = std::thread::available_parallelism().map_or(1, |jobs| jobs.get());
    if jobs < 2 {
        return false;
    }
    let read = object.with_extension("lto.o");
    let succeeds =
        |command: &mut Command| command.output().is_ok_and(|output| output.status.success());
    let made = succeeds(
        Command::new(compiler)
            .args(flags)
            .args(["-flto", "-c", "-o"])
            .arg(&read)
            .arg(input),
    ) && succeeds(
        Command::new(compiler)
            .args(flags)
            .arg(format!("-flto={jobs}"))
            .args(["-flinker-output=nolto-rel", "-r", "-nostdlib", "-o"])
            .arg(object)
            .arg(&read),
    );
    let _ = std::fs::remove_file(&read);
    made
}

/// Whether the C compiler that printed `version` (its `--version`) is a
/// Clang of the LLVM version `dst` is linked with, which reads its bitcode.
fn is_clang_of_this_llvm(version: &[u8]) -> bool {
    let (mut major, mut minor, mut patch) = (0, 0, 0);
    // SAFETY: LLVM writes the three numbers.
    unsafe { llvm_sys::core::LLVMGetVersion(&mut major, &mut minor, &mut patch) };
    let version = String::from_utf8_lossy(version);
    version.contains(&format!("clang version {major}.")) && !version.contains("Apple")
}

/// Compiles the runtime of a page (`input`) to `object` with Clang and on
/// every core: Clang optimizes it, and its machine code, half of the work,
/// is written in parts like a program's (objects.rs), then joined into one
/// object. Whether it worked: when it did not, the runtime is compiled whole.
fn compile_web_in_parts(
    compiler: &str,
    flags: &[std::ffi::OsString],
    input: &Path,
    object: &Path,
) -> bool {
    let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
    let Some(folder) = object.parent() else {
        return false;
    };
    let bitcode = folder.join("runtime.bc");
    let succeeds =
        |command: &mut Command| command.output().is_ok_and(|output| output.status.success());
    if cores < 2
        || !succeeds(
            Command::new(compiler)
                .args(flags)
                .args(["-emit-llvm", "-c", "-o"])
                .arg(&bitcode)
                .arg(input),
        )
    {
        return false;
    }
    let context = Context::create();
    let (Ok(module), Ok(machine)) = (
        Module::parse_bitcode_from_path(&bitcode, &context),
        web_machine(),
    ) else {
        return false;
    };
    // The names only the runtime sees stay apart from the program's.
    crate::objects::name_apart(&module, "destrier_runtime.");
    let Ok(parts) = crate::objects::write(
        &module,
        &machine,
        &web_description(&machine),
        folder,
        &|_| None,
        &|_, _| {},
    ) else {
        return false;
    };
    succeeds(
        Command::new(compiler)
            .args([
                "--target=wasm32-wasi",
                "-nostdlib",
                "-Wl,--relocatable",
                "-o",
            ])
            .arg(object)
            .args(parts.iter().map(|part| &part.object)),
    )
}

/// What [`crate::objects::write`] needs to know of a page's machine.
fn web_description(machine: &TargetMachine) -> crate::objects::Machine {
    crate::objects::Machine {
        triple: machine.get_triple().as_str().to_string_lossy().into_owned(),
        cpu: machine.get_cpu().to_string_lossy().into_owned(),
        features: machine.get_feature_string().to_string_lossy().into_owned(),
        position_independent: false,
    }
}

/// A key for what a build made from `parts`, for [`cached_file`] and
/// [`keep_in_cache`]: it also changes with the `dst` executable itself (its
/// library and code generation) and the WebAssembly tools' settings.
pub fn cache_key(parts: &[&[u8]]) -> u64 {
    let mut key = Fnv::new();
    key.add(env!("CARGO_PKG_VERSION").as_bytes());
    if let Ok(metadata) = std::env::current_exe().and_then(std::fs::metadata) {
        key.add(&metadata.len().to_le_bytes());
        if let Ok(since) = metadata.modified().map(|modified| {
            modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
        }) {
            key.add(&since.as_nanos().to_le_bytes());
        }
    }
    for variable in [
        "DESTRIER_WEB_CC",
        "DESTRIER_WASI_SYSROOT",
        "CC",
        "DESTRIER_FRAME_POINTERS",
        "DESTRIER_NO_STACK_OBJECTS",
        "DESTRIER_SPLIT",
        "DESTRIER_OPTIMIZE",
    ] {
        key.add(std::env::var(variable).unwrap_or_default().as_bytes());
    }
    // A program cross-built for Android is another program.
    if let Some(abi) = for_android() {
        key.add(abi.triple().as_bytes());
        key.add(
            std::env::var("DESTRIER_ANDROID_CC")
                .unwrap_or_default()
                .as_bytes(),
        );
    }
    // A program cross-built for iOS is another program.
    if let Some(platform) = for_ios() {
        key.add(platform.triple().as_bytes());
        key.add(
            std::env::var("DESTRIER_IOS_CC")
                .unwrap_or_default()
                .as_bytes(),
        );
        key.add(
            std::env::var("DESTRIER_IOS_APP")
                .unwrap_or_default()
                .as_bytes(),
        );
        // The entitlements' file (its text is the app's id): another app
        // is another program.
        if let Ok(entitlements) = std::env::var("DESTRIER_IOS_ENTITLEMENTS") {
            key.add(std::fs::read(&entitlements).unwrap_or_default().as_slice());
        }
    }
    // A program cross-built for Windows is another program.
    if CROSS_WINDOWS.load(std::sync::atomic::Ordering::Relaxed) {
        key.add(b"windows");
        key.add(
            std::env::var("DESTRIER_WINDOWS_CC")
                .unwrap_or_default()
                .as_bytes(),
        );
    }
    for part in parts {
        key.add(part);
    }
    key.finish()
}

/// A file kept by [`keep_in_cache`] under `name`, when there is one.
pub fn cached_file(name: &str) -> Option<PathBuf> {
    let found = cache_folder()?.join(name);
    if !found.is_file() {
        return None;
    }
    // Used now: pruning keeps it.
    if let Ok(file) = std::fs::File::options().append(true).open(&found) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    Some(found)
}

/// A text no other file being written has in its name, by this build or
/// another: two threads may keep the same code at once (two parts of a
/// program that hold the same).
fn unique() -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{next}", std::process::id())
}

/// Keeps a copy of `file` in the cache folder under `name` (nothing when
/// there is no cache folder).
pub fn keep_in_cache(file: &Path, name: &str) {
    let Some(folder) = cache_folder() else {
        return;
    };
    let partial = folder.join(format!("{name}.{}.partial", unique()));
    if std::fs::create_dir_all(&folder).is_ok()
        && std::fs::copy(file, &partial).is_ok()
        && std::fs::rename(&partial, folder.join(name)).is_ok()
    {
        prune_cache(&folder);
    } else {
        let _ = std::fs::remove_file(&partial);
    }
}

/// Removes the runtime objects, pages and programs unused for 30 days (those
/// of older `dst` versions, compilers and programs), and the least recently
/// used past [`CACHE_FILES`] of a kind.
fn prune_cache(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let month = std::time::Duration::from_secs(30 * 24 * 60 * 60);
    // `program-optimized-` before `program-`, which it starts with.
    const KINDS: [&str; 7] = [
        "runtime-",
        "admin-",
        "page-",
        "program-optimized-",
        "program-",
        "part-",
        "side-",
    ];
    // Per kind, the files left with when they were last used.
    let mut kept: Vec<Vec<(std::time::SystemTime, PathBuf)>> = vec![Vec::new(); KINDS.len()];
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(kind) = KINDS.iter().position(|kind| name.starts_with(kind)) else {
            continue;
        };
        let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) else {
            continue;
        };
        if modified.elapsed().is_ok_and(|age| age > month) {
            let _ = std::fs::remove_file(entry.path());
        } else if !name.ends_with(".partial") {
            kept[kind].push((modified, entry.path()));
        }
    }
    // Every edit of a page or a server makes new files: past
    // [`CACHE_FILES`] of a kind, the least recently used go.
    for (kind, mut files) in kept.into_iter().enumerate() {
        // A program's objects are many parts (objects.rs): a few edits'
        // worth of them.
        let most = cache_files(matches!(KINDS[kind], "part-" | "side-"));
        if files.len() > most {
            files.sort_by_key(|file| std::cmp::Reverse(file.0));
            for (_, path) in &files[most..] {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// The most files of one kind the cache keeps ([`CACHE_FILES`], or
/// [`PART_FILES`] for `parts`): `DESTRIER_CACHE_FILES` names another count
/// of files per kind (parts: that many programs' worth), for a cache shared
/// by many programs, like a test suite's.
fn cache_files(parts: bool) -> usize {
    let set = std::env::var("DESTRIER_CACHE_FILES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&count| count > 0);
    match (set, parts) {
        (Some(count), true) => count * (crate::objects::PARTS + 1),
        (Some(count), false) => count,
        (None, true) => PART_FILES,
        (None, false) => CACHE_FILES,
    }
}

/// The most files of one kind (pages, programs, ...) the cache keeps: a
/// server with an admin compiles to a megabyte or more, and `dst dev` makes
/// one per save.
const CACHE_FILES: usize = 60;

/// The most parts of programs' objects the cache keeps (each program has
/// up to [`crate::objects::PARTS`] + 1): enough for the edits of a few
/// programs, each edit changing a few parts.
const PART_FILES: usize = 8 * (crate::objects::PARTS + 1);

/// Where `dst` keeps what it reuses between builds: `DESTRIER_CACHE`, or
/// else `$XDG_CACHE_HOME/destrier`, `~/Library/Caches/destrier` on macOS, or
/// `~/.cache/destrier`. `DESTRIER_CACHE=off` (or an empty value) turns the
/// cache off.
pub fn cache_folder() -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os("DESTRIER_CACHE") {
        if folder.is_empty() || folder == "off" {
            return None;
        }
        return Some(PathBuf::from(folder));
    }
    user_cache_folder()
}

/// The user's cache folder for dst, whatever `DESTRIER_CACHE` says:
/// `$XDG_CACHE_HOME/destrier`, `~/Library/Caches/destrier` on macOS, or
/// `~/.cache/destrier`.
pub fn user_cache_folder() -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os("XDG_CACHE_HOME").filter(|folder| !folder.is_empty()) {
        return Some(PathBuf::from(folder).join("destrier"));
    }
    // On Windows, the user's local application data.
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").filter(|folder| !folder.is_empty())?;
        return Some(PathBuf::from(local).join("destrier").join("cache"));
    }
    let home = PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty())?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Caches/destrier"))
    } else {
        Some(home.join(".cache/destrier"))
    }
}

/// The 64-bit FNV-1a hash: the same on every machine and Rust version, so
/// cache names stay stable.
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn add(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
        // Ends each part, so that "ab" + "c" and "a" + "bc" differ.
        self.0 = (self.0 ^ 0xff).wrapping_mul(0x0100_0000_01b3);
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0
    }
}

/// Prints how long a part of a build took, since `since`, when
/// `DESTRIER_BUILD_TIMES` is set: for finding where a slow build's time goes.
pub fn timed(part: &str, since: std::time::Instant) {
    if std::env::var_os("DESTRIER_BUILD_TIMES").is_some() {
        eprintln!("{part}: {:.2} s", since.elapsed().as_secs_f64());
    }
}

/// A temporary directory, removed when dropped.
pub struct WorkDirectory {
    pub path: PathBuf,
}

impl WorkDirectory {
    pub fn new() -> Result<Self, BuildError> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "destrier-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).map_err(|error| {
            BuildError::Tool(format!("cannot create a temporary directory: {error}"))
        })?;
        Ok(WorkDirectory { path })
    }
}

impl Drop for WorkDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// What the browser build writes next to the program: the page's script,
/// without its comments and indentation, which visitors would download. (No
/// string of the script goes over several lines but the shaders, where
/// neither counts.)
pub fn page_script() -> &'static str {
    static SCRIPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SCRIPT.get_or_init(|| without_comments(include_str!("../runtime/destrier.js")))
}

/// A script of runtime/ without its comments and indentation.
fn without_comments(script: &str) -> String {
    let mut bare = String::new();
    for line in script.lines() {
        let line = line.trim();
        if !line.is_empty() && !line.starts_with("//") {
            bare.push_str(line);
            bare.push('\n');
        }
    }
    bare
}

/// The modules a page cannot use: they need files, a network server or the
/// process (spec item: what runs in the browser).
pub const NOT_IN_BROWSER: [&str; 19] = [
    "files",
    "system",
    "sql",
    "server",
    "http",
    "security",
    "metrics",
    "trace",
    "mail",
    "storage",
    "oauth",
    "log",
    "hashing",
    "images",
    "push",
    "network",
    "updates",
    "html",
    "authentication",
];

/// What a page's renderer gives for one path: the head's HTML (its title,
/// if any, and tags) and the view's.
pub struct Ready<'a> {
    pub head: &'a str,
    pub view: &'a str,
    /// The `<html lang>` the render gave, escaped; the head's when none.
    pub language: Option<&'a str>,
}

/// The page that loads a program built for the browser. `reload` adds the
/// script `dst dev` uses to reload the page when the program changes.
/// `head` is the page's head as the program writes it. `root` comes before
/// the script's and program's file names (`./` beside them, `../` a folder
/// below, `/` on a server). `ready` is the path's ready-made HTML: its head
/// replaces `head`'s title and tags (it is that head, with the title and
/// `<meta>` tags the page's first commands set), and its view goes in
/// `#app`, which the program replaces with its own view as it starts.
/// A page with routes is served at many paths (`/blog/hello`): its
/// `404.html` and a server's copy load the files from the site's root (`/`).
pub fn page_html(
    name: &str,
    reload: Option<u16>,
    head: &crate::head::PageHead,
    root: &str,
    ready: Option<&Ready>,
) -> String {
    let reload = match reload {
        Some(port) => format!(
            "\n    <script>new EventSource(\"http://\" + location.hostname + \":{port}/\").onmessage = () => location.reload();</script>"
        ),
        None => String::new(),
    };
    let language = match ready.and_then(|ready| ready.language) {
        Some(language) => language.to_string(),
        None => crate::head::escape(head.language()),
    };
    let default_title = format!(
        "    <title>{}</title>\n",
        crate::head::escape(if head.title.is_empty() {
            name
        } else {
            &head.title
        })
    );
    let tags = match ready {
        Some(ready) => {
            let mut tags = String::new();
            // `\u{1}` is where a server puts the head it renders.
            if !ready.head.contains("<title>") && ready.head != "\u{1}" {
                tags.push_str(&format!(
                    "    <title>{}</title>\n",
                    crate::head::escape(name)
                ));
            }
            for line in ready.head.lines() {
                tags.push_str("    ");
                tags.push_str(line);
                tags.push('\n');
            }
            tags
        }
        None => default_title + &head.tags_html("    "),
    };
    let tags = tags + &head.fonts_html(name, root, "    ");
    let view = ready.map_or("", |ready| ready.view);
    // What is clicked in ready-made HTML is kept until the program runs.
    let early = if view.is_empty() {
        String::new()
    } else {
        format!(
            "    <script>\n{}    </script>\n",
            without_comments(include_str!("../runtime/early.js"))
        )
    };
    // Kept for offline: installed like an app, and its worker started.
    let (mut links, mut start) = (String::new(), String::new());
    if let Some(offline) = &head.offline {
        links = format!(
            "    <link rel=\"manifest\" href=\"{root}{}\">\n",
            crate::offline::MANIFEST_FILE
        );
        if offline.icon.is_some() {
            links.push_str(&format!(
                "    <link rel=\"apple-touch-icon\" href=\"{root}{}\">\n",
                crate::offline::ICON_FILE
            ));
        }
        start = format!(
            "\n      navigator.serviceWorker?.register(\"{root}{}\").catch(console.error);",
            crate::offline::WORKER_FILE
        );
    }
    format!(
        r#"<!DOCTYPE html>
<html lang="{language}">
  <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
{tags}{links}  </head>
  <body>
{early}    <div id="app">{view}</div>
    <script type="module">
      import {{ run }} from "{root}destrier.js";
      run("{root}{name}.wasm", document.getElementById("app"));{start}
    </script>{reload}
  </body>
</html>
"#
    )
}

/// The packages a page needs on Debian and Ubuntu, for clang `version`: its
/// own, since the one named `clang` is often newer than the runtime library
/// for WebAssembly there.
fn web_packages(version: &str) -> String {
    format!("clang-{version} lld-{version} wasi-libc libclang-rt-{version}-dev-wasm32")
}

/// Whether `compiler` has the runtime library for WebAssembly
/// (`libclang_rt.builtins`), which linking a page needs: clang may accept the
/// target without it.
fn has_web_runtime(compiler: &str) -> bool {
    Command::new(compiler)
        .arg("--target=wasm32-wasi")
        .arg("--print-libgcc-file-name")
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && Path::new(String::from_utf8_lossy(&output.stdout).trim()).exists()
        })
}

/// The C compiler for the browser build: `DESTRIER_WEB_CC`, or the first
/// `clang` found that can target WebAssembly and has its runtime library.
fn web_compiler() -> Result<String, BuildError> {
    static FOUND: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Ok(compiler) = std::env::var("DESTRIER_WEB_CC") {
        return Ok(compiler);
    }
    let found = FOUND.get_or_init(|| {
        std::iter::once("clang".to_string())
            .chain((17..=24).rev().map(|version| format!("clang-{version}")))
            .find(|candidate| has_web_runtime(candidate))
    });
    found.clone().ok_or_else(|| {
        BuildError::Tool(format!(
            "the browser build needs clang with the WebAssembly target and its runtime library, wasm-ld and wasi-libc \
             (on Debian or Ubuntu: `apt install {}`; elsewhere the wasi-sdk, with \
             DESTRIER_WEB_CC=<wasi-sdk>/bin/clang); none was found",
            web_packages("18")
        ))
    })
}

/// What to install when linking a page failed because clang has no runtime
/// library for WebAssembly: the package of that clang's version.
fn missing_web_runtime(compiler: &str, problem: &str) -> String {
    if !problem.contains("libclang_rt.builtins") {
        return String::new();
    }
    let version = Command::new(compiler)
        .arg("-dumpversion")
        .output()
        .ok()
        .and_then(|output| {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            text.split('.').next().map(str::to_string)
        })
        .filter(|version| !version.is_empty());
    let Some(version) = version else {
        return String::new();
    };
    format!(
        "\n`{compiler}` is clang {version} without its runtime library for WebAssembly: \
         on Debian or Ubuntu, `apt install libclang-rt-{version}-dev-wasm32`, or \
         `apt install {}` and DESTRIER_WEB_CC=clang-18",
        web_packages("18")
    )
}

/// Compiles a program to WebAssembly for a browser page: writes
/// `<name>.wasm`, `destrier.js` and `index.html` into `folder`. The runtime
/// is its browser build (`-DDESTRIER_WEB`, runtime/web.h), linked as a
/// reactor: the page's script calls `destrier_page_main`, then sends events.
pub fn build_web(
    program: &Program,
    checked: &Checked,
    folder: &Path,
    name: &str,
    reload: Option<u16>,
    head: &crate::head::PageHead,
) -> Result<(), BuildError> {
    if let Some(call) = crate::foreign::calls(program).first() {
        return Err(BuildError::Tool(format!(
            "a page in the browser cannot call C libraries: `{}` of the foreign block `{}` is in its code (keep foreign blocks in files only the server imports)",
            call.symbol, call.library
        )));
    }
    let started = std::time::Instant::now();
    let machine = web_machine()?;
    let context = Context::create();
    let module = generated_module(&context, program, checked, None, &machine)?;
    timed("page: WebAssembly: LLVM code", started);
    std::fs::create_dir_all(folder).map_err(|error| {
        BuildError::Tool(format!(
            "cannot create `{}`: {error}",
            crate::source::shown_path(folder)
        ))
    })?;
    let wasm = folder.join(format!("{name}.wasm"));
    // The same code generated before gives the same WebAssembly: after an
    // edit that changes no code (a comment, a file the page does not use),
    // it comes from the cache, neither optimized nor linked again.
    // ([`cache_key`] changes with `dst` itself, so with its runtime.)
    let kept =
        (cache_folder().is_some() && std::env::var_os("DESTRIER_DUMP_IR").is_none()).then(|| {
            let code = optimized_key(&module, &machine).to_le_bytes();
            format!("page-code-{:016x}.wasm", cache_key(&[&code]))
        });
    if let Some(name_kept) = &kept
        && let Some(found) = cached_file(name_kept)
        && std::fs::copy(&found, &wasm).is_ok()
    {
        timed("page: WebAssembly: from the cache", started);
        return write_page_files(folder, name, reload, head, !program.page_paths.is_empty());
    }
    let description = web_description(&machine);
    let work = WorkDirectory::new()?;
    let compiler = web_compiler()?;
    // The runtime is compiled (when the cache does not have it) on a
    // thread of its own while the page is optimized and its object code
    // written, in parts kept in the cache like a native program's
    // (objects.rs): after an edit, only the parts whose functions changed
    // are written again. Optimizing may drop the last use of a part of the
    // runtime, which is then compiled again without it.
    let parts = WebParts::of(&module);
    let runtime = {
        let (compiler, folder) = (compiler.clone(), work.path.join("runtime"));
        std::thread::spawn(move || {
            // (An error of `web_runtime` as text: it goes between threads.)
            let made = web_runtime(&compiler, &folder, parts).map_err(|error| match error {
                BuildError::Tool(message) => message,
                BuildError::Program(diagnostic) => diagnostic.message,
            });
            timed("page: WebAssembly: runtime", started);
            made
        })
    };
    let written = optimized_module(&context, module, &machine, &description).and_then(|module| {
        timed("page: WebAssembly: optimized", started);
        // C's `main(argc, argv)` is `__main_argc_argv` on WebAssembly.
        if let Some(main) = module.get_function("main") {
            main.as_global_value().set_name("__main_argc_argv");
        }
        name_every_function(&module);
        let cached = |name: &str| cached_file(name);
        let keep = |file: &Path, name: &str| keep_in_cache(file, name);
        let written =
            crate::objects::write(&module, &machine, &description, &work.path, &cached, &keep)
                .map_err(BuildError::Tool);
        timed("page: WebAssembly: object files", started);
        Ok((written?, WebParts::of(&module)))
    });
    let runtime_object = runtime
        .join()
        .unwrap_or_else(|_| Err("compiling the runtime stopped unexpectedly".to_string()))
        .map_err(BuildError::Tool);
    let (written, used) = written?;
    let runtime_object = if used == parts {
        runtime_object?
    } else {
        web_runtime(&compiler, &work.path.join("runtime-used"), used)?
    };
    let mut command = Command::new(&compiler);
    command
        .arg("--target=wasm32-wasi")
        .arg("-mexec-model=reactor")
        .arg("-O2")
        .arg("-Wl,-z,stack-size=8388608")
        .arg("-Wl,--strip-debug");
    if let Ok(sysroot) = std::env::var("DESTRIER_WASI_SYSROOT") {
        command.arg(format!("--sysroot={sysroot}"));
    }
    let result = command
        .arg("-o")
        .arg(&wasm)
        .args(written.iter().map(|part| &part.object))
        .arg(&runtime_object)
        .arg("-lm")
        .output()
        .map_err(|error| {
            BuildError::Tool(format!(
                "cannot run `{compiler}` to link the WebAssembly program: {error}"
            ))
        })?;
    if !result.status.success() {
        let problem = String::from_utf8_lossy(&result.stderr);
        return Err(BuildError::Tool(format!(
            "linking with `{compiler}` failed:\n{problem}{}",
            missing_web_runtime(&compiler, &problem)
        )));
    }
    timed("page: WebAssembly: linked", started);
    if let Some(name_kept) = &kept {
        keep_in_cache(&wasm, name_kept);
    }
    write_page_files(folder, name, reload, head, !program.page_paths.is_empty())
}

/// The parts of the runtime a page uses.
#[derive(Clone, Copy, PartialEq)]
struct WebParts {
    /// An app's page, or a page drawing scenes (graphics `canvas`, text
    /// measured), gets the graphics part (its encoder and exports).
    graphics: bool,
    /// A page passing sound commands along, or playing sounds: the mixer
    /// (`destrier.js` asks it for samples).
    sound: bool,
    sound_player: bool,
    /// A page reading or writing ZIP archives.
    zip: bool,
}

impl WebParts {
    fn of(module: &Module) -> WebParts {
        let graphics = [
            "destrier_graphics_run",
            "destrier_graphics_pick",
            "destrier_graphics_measure",
            "destrier_graphics_frame",
            "destrier_ui_kept",
        ]
        .iter()
        .any(|name| module.get_function(name).is_some());
        let (sound, sound_player) = sound_uses(module);
        WebParts {
            graphics,
            sound,
            sound_player,
            zip: module.get_function("destrier_zip_run").is_some(),
        }
    }
}

/// Compiles the runtime of a page for the browser in `folder` (or takes it
/// from the cache), with the parts the page uses.
fn web_runtime(compiler: &str, folder: &Path, parts: WebParts) -> Result<PathBuf, BuildError> {
    let WebParts {
        graphics,
        sound,
        sound_player,
        zip,
    } = parts;
    let write_error =
        |error: std::io::Error| BuildError::Tool(format!("cannot write the runtime: {error}"));
    std::fs::create_dir_all(folder).map_err(write_error)?;
    let runtime = folder.join("runtime.c");
    let mut source = RUNTIME.to_string();
    if graphics {
        source.push_str("\n#include \"graphics.c\"\n");
        write_graphics(folder).map_err(write_error)?;
    }
    if zip {
        source.push_str("\n#include \"zip.c\"\n");
        std::fs::write(folder.join("zip.c"), ZIP_RUNTIME).map_err(write_error)?;
    }
    if sound {
        source.push_str("\n#include \"sound.c\"\n");
        std::fs::write(folder.join("sound.c"), SOUND_RUNTIME).map_err(write_error)?;
    }
    if sound_player {
        std::fs::write(folder.join("stb_vorbis.h"), STB_VORBIS_HEADER).map_err(write_error)?;
        std::fs::write(folder.join("mp3.c"), MP3_RUNTIME).map_err(write_error)?;
        std::fs::write(folder.join("vorbis.c"), VORBIS_RUNTIME).map_err(write_error)?;
    }
    std::fs::write(&runtime, &source).map_err(write_error)?;
    std::fs::write(folder.join("web.h"), WEB_HEADER).map_err(write_error)?;
    let mut flags: Vec<std::ffi::OsString> = vec![
        "--target=wasm32-wasi".into(),
        "-O2".into(),
        "-std=c11".into(),
        "-ffp-contract=off".into(),
        "-DDESTRIER_WEB".into(),
    ];
    if let Ok(sysroot) = std::env::var("DESTRIER_WASI_SYSROOT") {
        flags.push(format!("--sysroot={sysroot}").into());
    }
    if graphics {
        flags.push("-DDESTRIER_GRAPHICS".into());
    }
    if zip {
        flags.push("-DDESTRIER_ZIP".into());
    }
    if sound {
        flags.push("-DDESTRIER_SOUND".into());
    }
    if sound_player {
        flags.push("-DDESTRIER_SOUND_PLAYER".into());
    }
    flags.extend(DECLARED_FLAGS.iter().map(|flag| flag.into()));
    flags.extend(asked_flags());
    compiled_runtime(compiler, &flags, &source, folder, false)
}

/// The files beside a page's `<name>.wasm`: its script, its fonts and its
/// HTML (and `404.html` when the page has routes).
pub fn write_page_files(
    folder: &Path,
    name: &str,
    reload: Option<u16>,
    head: &crate::head::PageHead,
    routes: bool,
) -> Result<(), BuildError> {
    let write = |file: &str, bytes: &[u8]| {
        std::fs::write(folder.join(file), bytes).map_err(|error| {
            BuildError::Tool(format!(
                "cannot write `{}`: {error}",
                folder.join(file).display()
            ))
        })
    };
    for (index, font) in head.fonts.iter().enumerate() {
        write(&font.file(name, index), &font.bytes)?;
    }
    write("destrier.js", page_script().as_ref())?;
    write(
        "index.html",
        page_html(name, reload, head, "./", None).as_bytes(),
    )?;
    if routes {
        // Static hosts (GitHub Pages and others) answer a path they have no
        // file for with 404.html: the page, which shows the route's view.
        write(
            "404.html",
            page_html(name, reload, head, "/", None).as_bytes(),
        )?;
    }
    Ok(())
}
