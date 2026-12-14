//! Turns a checked program into a native executable: LLVM IR from
//! [`codegen`], optimized and compiled to an object file, then linked with
//! the runtime (`runtime/runtime.c`) by the system C compiler.

use crate::checker::Checked;
use crate::codegen;
use crate::diagnostic::Diagnostic;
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

/// The runtime's source, compiled and linked into every program.
const RUNTIME: &str = include_str!("../runtime/runtime.c");

/// The runtime's part for SQL databases, added to programs that use them.
const SQL_RUNTIME: &str = include_str!("../runtime/sql.c");

/// The runtime's part for web servers, added to programs that serve.
const SERVER_RUNTIME: &str = include_str!("../runtime/server.c");

/// The runtime's security part: password hashes and sealed tokens.
const SECURITY_RUNTIME: &str = include_str!("../runtime/security.c");

/// SQLite (and the other bundled C libraries), compiled when `mur` was built.
const SQL_LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libmurmur_bundled.a"));

/// Why a build failed.
pub enum BuildError {
    /// A problem in the program, pointing at its source.
    Program(Diagnostic),
    /// A problem with the tools: LLVM, the C compiler, the file system.
    Tool(String),
}

fn program_error(error: codegen::CodegenError) -> BuildError {
    let mut diagnostic =
        Diagnostic::error(error.message, error.span).with_label("not supported yet");
    if let Some(help) = error.help {
        diagnostic = diagnostic.with_help(help);
    }
    BuildError::Program(diagnostic)
}

/// LLVM options that must be set once per process, before any code is
/// generated. `-tailcallopt` makes every call marked `tail` between
/// `fastcc` functions a real tail call, which the spec guarantees.
fn configure_llvm() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let arguments = [c"mur".as_ptr(), c"-tailcallopt".as_ptr()];
        unsafe {
            llvm_sys::support::LLVMParseCommandLineOptions(
                arguments.len() as i32,
                arguments.as_ptr(),
                std::ptr::null(),
            );
        }
    });
}

fn target_machine() -> Result<TargetMachine, BuildError> {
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
            OptimizationLevel::Default,
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| {
            BuildError::Tool("LLVM cannot create a target machine for this computer".to_string())
        })
}

/// Generates and optimizes the module for a program.
fn optimized_module<'ctx>(
    context: &'ctx Context,
    program: &Program,
    checked: &Checked,
    machine: &TargetMachine,
) -> Result<Module<'ctx>, BuildError> {
    configure_llvm();
    let module = codegen::generate(context, program, checked).map_err(program_error)?;
    module.set_triple(&machine.get_triple());
    module.set_data_layout(&machine.get_target_data().get_data_layout());
    module
        .run_passes("default<O2>", machine, PassBuilderOptions::create())
        .map_err(|error| BuildError::Tool(format!("LLVM optimization failed: {error}")))?;
    Ok(module)
}

/// The LLVM IR of a program, before optimization, for `mur llvm`.
pub fn llvm_ir(program: &Program, checked: &Checked) -> Result<String, BuildError> {
    configure_llvm();
    let context = Context::create();
    let module = codegen::generate(&context, program, checked).map_err(program_error)?;
    Ok(module.print_to_string().to_string())
}

/// Compiles a program to a native executable at `output`.
pub fn build(program: &Program, checked: &Checked, output: &Path) -> Result<(), BuildError> {
    let machine = target_machine()?;
    let context = Context::create();
    let module = optimized_module(&context, program, checked, &machine)?;

    let work = WorkDirectory::new()?;
    let object = work.path.join("program.o");
    machine
        .write_to_file(&module, FileType::Object, &object)
        .map_err(|error| {
            BuildError::Tool(format!("LLVM could not write the object file: {error}"))
        })?;
    let runtime = work.path.join("runtime.c");
    let write_error =
        |error: std::io::Error| BuildError::Tool(format!("cannot write the runtime: {error}"));
    // A program that runs SQL gets the runtime's SQL part, one that serves
    // the server part, and both the bundled libraries (SQLite, Mbed TLS).
    let uses_sql = module.get_function("murmur_sql_run").is_some();
    let uses_server = [
        "murmur_server_run",
        "murmur_server_publish",
        "murmur_server_stream",
        "murmur_server_fields",
        "murmur_server_state",
    ]
    .iter()
    .any(|name| module.get_function(name).is_some());
    let uses_security = module.get_function("murmur_security_run").is_some();
    let mut extra = Vec::new();
    let mut source = RUNTIME.to_string();
    if uses_sql {
        source.push_str("\n#include \"sql.c\"\n");
        std::fs::write(work.path.join("sql.c"), SQL_RUNTIME).map_err(write_error)?;
        extra.push("-DMURMUR_SQL".into());
    }
    if uses_server {
        source.push_str("\n#include \"server.c\"\n");
        std::fs::write(work.path.join("server.c"), SERVER_RUNTIME).map_err(write_error)?;
        extra.push("-DMURMUR_SERVER".into());
    }
    if uses_security {
        source.push_str("\n#include \"security.c\"\n");
        std::fs::write(work.path.join("security.c"), SECURITY_RUNTIME).map_err(write_error)?;
        extra.push("-DMURMUR_SECURITY".into());
    }
    std::fs::write(&runtime, source).map_err(write_error)?;
    if uses_sql || uses_server || uses_security {
        let library = work.path.join("libmurmur_bundled.a");
        std::fs::write(&library, SQL_LIBRARY).map_err(write_error)?;
        extra.push(library.into_os_string());
    }

    // The C compiler compiles the runtime and links everything.
    let compiler = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let result = Command::new(&compiler)
        .arg("-O2")
        .arg("-std=c11")
        .arg("-o")
        .arg(output)
        .arg(&object)
        .arg(&runtime)
        .args(&extra)
        .arg("-lm")
        .arg("-pthread")
        .arg("-ldl")
        .output()
        .map_err(|error| {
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
    Ok(())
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
            "murmur-{}-{}",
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
