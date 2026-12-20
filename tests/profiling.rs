//! Programs can be profiled as they are built (docs/tools/profiling.md):
//! every function has a symbol named after the Destrier code it runs, and
//! functions keep frame pointers unless `DESTRIER_FRAME_POINTERS=0`.
//!
//! Uses `nm` and `objdump` from binutils; a test whose tool is missing
//! passes with a note. The frame pointer test reads x86-64 code, so it runs
//! on x86-64 Linux only.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Builds `tests/profiling/program.dst` into a new folder, with the given
/// environment, and returns the executable's path.
fn build(name: &str, environment: &[(&str, &str)]) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("destrier-profiling-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("temporary folder");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("profiling")
        .join("program.dst");
    let output = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(&source)
        .current_dir(&folder)
        .envs(environment.iter().copied())
        .output()
        .expect("dst runs");
    assert!(
        output.status.success(),
        "dst build failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    folder.join(format!("program{}", std::env::consts::EXE_SUFFIX))
}

/// The standard output of a tool, or `None` when it is not installed.
fn tool(name: &str, arguments: &[&str], program: &Path) -> Option<String> {
    let output = Command::new(name)
        .args(arguments)
        .arg(program)
        .output()
        .ok()?;
    assert!(output.status.success(), "{name} failed");
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn every_function_has_a_readable_symbol() {
    let program = build("names", &[]);
    let Some(symbols) = tool("nm", &[], &program) else {
        eprintln!("nm is not installed: not checked");
        return;
    };
    let names: Vec<&str> = symbols
        .lines()
        .filter_map(|line| line.split_whitespace().nth(2))
        // Mach-O names start with `_` (C's names on macOS).
        .map(|name| {
            if cfg!(target_os = "macos") {
                name.strip_prefix('_').unwrap_or(name)
            } else {
                name
            }
        })
        .collect();
    let has = |wanted: &dyn Fn(&str) -> bool| names.iter().any(|name| wanted(name));
    assert!(
        has(&|name| name == "fibonacci"),
        "no `fibonacci` in {names:?}"
    );
    assert!(
        has(&|name| name == "destrier.script"),
        "no `destrier.script` in {names:?}"
    );
    // The statements of the top level that run on the pool, by line.
    for line in [10, 11] {
        let wanted = format!("destrier.script.line{line}");
        assert!(has(&|name| name == wanted), "no `{wanted}` in {names:?}");
    }
    // A loop body, after the function it is in: private to LLVM, which
    // would write no symbol for it.
    assert!(
        has(&|name| name.starts_with("lines.for.body.")),
        "no `lines.for.body.N` in {names:?}"
    );
    let _ = std::fs::remove_dir_all(program.parent().expect("folder"));
}

/// The first instructions of `function` in the program's code.
fn prologue(program: &Path, function: &str) -> Option<Vec<String>> {
    let code = tool("objdump", &["-d", "--no-show-raw-insn"], program)?;
    let start = code.find(&format!("<{function}>:\n"))?;
    Some(
        code[start..]
            .lines()
            .skip(1)
            .take(3)
            .map(|line| line.split('\t').skip(1).collect::<Vec<_>>().join(" "))
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect(),
    )
}

#[test]
fn functions_keep_frame_pointers_unless_told_not_to() {
    if !(cfg!(target_arch = "x86_64") && cfg!(target_os = "linux")) {
        return;
    }
    let kept = build("frames", &[]);
    let omitted = build("no-frames", &[("DESTRIER_FRAME_POINTERS", "0")]);
    let sets_frame = |lines: &[String]| {
        lines.iter().take(2).any(|line| line == "push %rbp")
            && lines.iter().take(3).any(|line| line == "mov %rsp,%rbp")
    };
    // A Destrier function, and functions of the runtime's C code.
    for function in ["fibonacci", "destrier_list_join"] {
        let Some(lines) = prologue(&kept, function) else {
            eprintln!("objdump is not installed or `{function}` is missing: not checked");
            return;
        };
        assert!(
            sets_frame(&lines),
            "`{function}` keeps no frame pointer: {lines:?}"
        );
        let lines = prologue(&omitted, function).expect("the function is there");
        assert!(
            !sets_frame(&lines),
            "`{function}` keeps a frame pointer: {lines:?}"
        );
    }
    for program in [kept, omitted] {
        let _ = std::fs::remove_dir_all(program.parent().expect("folder"));
    }
}
