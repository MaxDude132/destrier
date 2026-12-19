//! Runs every `.dst` file under `tests/cases` through the `dst` binary and
//! compares the result with the expectation files next to it:
//!
//! - `name.tree`: the file must parse, and `dst parse` must print this tree.
//! - `name.types`: the file must type check, and `dst check` must print
//!   this summary of declarations and inferred binding types.
//! - `name.graph`: `dst graph` must print exactly these effects and
//!   dependency graphs (cases under `graph/`).
//! - `name.errors`: the file must fail, and the errors printed must match.
//!   Cases under `check/` are run with `dst check`, cases under
//!   `graph/` with `dst graph`, others with `dst parse`.
//! - `name.output`: `dst run` must print exactly this on standard output.
//!   Cases under `run/` are programs: they are compiled and run, with
//!   `DESTRIER_CHECK_LEAKS` set so that a value never freed fails the case.
//!   A `name.errors` file next to a `run/` case is what the program must print
//!   on standard error, and the program must then exit with a failure.
//!
//! Files in a folder named `modules` are not cases: they are imported by the
//! cases next to that folder.
//!
//! A case needs at least one expectation file. To create or update `.tree`,
//! `.types`, `.graph` and `.errors` files from the current compiler output, run
//!
//! ```text
//! DESTRIER_BLESS=1 cargo test --test cases
//! ```
//!
//! and review the diff. Pass a filter to run only matching cases:
//! `cargo test --test cases -- match`.
//!
//! On Windows, and on Linux with `DESTRIER_CASES_WINE=1` (only the `run/`
//! cases: each is cross-built with `dst build --target windows` and run
//! under Wine), a program using a part of the runtime Windows lacks yet
//! (databases, servers) is skipped, as are the cases of [`NOT_ON_WINDOWS`].

use std::path::{Path, PathBuf};
use std::process::Command;

/// Cases that cannot pass on Windows, and why.
const NOT_ON_WINDOWS: &[(&str, &str)] = &[
    ("run/run_all.dst", "runs POSIX programs (sh)"),
    ("run/run_program.dst", "runs POSIX programs (sh, echo, ls)"),
];

/// Cases that cannot pass under Wine, and why.
const NOT_UNDER_WINE: &[(&str, &str)] = &[(
    "run/stack_overflow.dst",
    "Wine keeps no room on a thread's stack for the handler",
)];

/// What `dst` says when a program uses a part Windows lacks yet.
const NOT_ON_WINDOWS_YET: &str = "a Windows program cannot use";

/// Whether programs are run under Wine, cross-built for Windows.
fn under_wine() -> bool {
    std::env::var_os("DESTRIER_CASES_WINE").is_some()
}

/// Why `name` is skipped here, if it is.
fn skipped(name: &str) -> Option<&'static str> {
    let windows = cfg!(windows) || under_wine();
    if under_wine() && !name.starts_with("run/") {
        return Some("only programs are run under Wine");
    }
    let lists: &[&[(&str, &str)]] = match (windows, under_wine()) {
        (false, _) => &[],
        (true, false) => &[NOT_ON_WINDOWS],
        (true, true) => &[NOT_ON_WINDOWS, NOT_UNDER_WINE],
    };
    lists
        .iter()
        .flat_map(|list| list.iter())
        .find(|(case, _)| *case == name)
        .map(|(_, why)| *why)
}

fn main() {
    let filter: Option<String> = std::env::args()
        .skip(1)
        .find(|argument| !argument.starts_with('-'));
    let bless = std::env::var_os("DESTRIER_BLESS").is_some();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cases");

    let mut cases = Vec::new();
    collect(&root, &mut cases);
    cases.sort();

    let mut passed = 0;
    let mut skipped_count = 0;
    let mut failures = Vec::new();
    for case in &cases {
        let name = relative(&root, case);
        if let Some(filter) = &filter
            && !name.contains(filter.as_str())
        {
            continue;
        }
        if let Some(why) = skipped(&name) {
            skipped_count += 1;
            if !under_wine() || name.starts_with("run/") {
                println!("skipped {name}: {why}");
            }
            continue;
        }
        match run_case(&root, case, bless) {
            Ok(()) => {
                passed += 1;
                println!("ok      {name}");
            }
            Err(message) if message.contains(NOT_ON_WINDOWS_YET) => {
                skipped_count += 1;
                println!("skipped {name}: {}", message.lines().last().unwrap_or(""));
            }
            Err(message) => {
                println!("FAILED  {name}");
                failures.push((name, message));
            }
        }
    }

    for (name, message) in &failures {
        println!("\n---- {name} ----\n{message}");
    }
    println!(
        "\n{passed} passed, {} failed, {skipped_count} skipped",
        failures.len()
    );
    if !failures.is_empty() {
        std::process::exit(1);
    }
}

fn collect(directory: &Path, cases: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(directory).expect("tests/cases is readable");
    for entry in entries {
        let path = entry.expect("directory entry is readable").path();
        if path.is_dir() {
            // A `modules` folder holds files that cases import, not cases.
            if path.file_name().is_some_and(|name| name != "modules") {
                collect(&path, cases);
            }
        } else if path.extension().is_some_and(|extension| extension == "dst") {
            cases.push(path);
        }
    }
}

/// The case's path relative to `tests/cases`, with forward slashes so that
/// error messages are the same on every platform.
fn relative(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).expect("case is under the root");
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

struct Outcome {
    success: bool,
    stdout: String,
    stderr: String,
}

fn dst(root: &Path, command: &str, case: &str) -> Outcome {
    dst_with(root, command, case, None)
}

/// Runs `dst`, with the pool's thread count set when `threads` is given.
fn dst_with(root: &Path, command: &str, case: &str, threads: Option<&str>) -> Outcome {
    if under_wine() && command == "run" {
        return run_under_wine(root, case, threads);
    }
    let mut dst = Command::new(env!("CARGO_BIN_EXE_dst"));
    dst.arg(command)
        .arg(case)
        .current_dir(root)
        .env("DESTRIER_CHECK_LEAKS", "1");
    if let Some(threads) = threads {
        dst.env("DESTRIER_THREADS", threads);
    }
    // The browser module's own cases use the web layer under widgets,
    // which programs no longer import (spec item 203).
    let name = case.rsplit('/').next().unwrap_or(case);
    if name.starts_with("browser_") || name.starts_with("page_") {
        dst.env("DESTRIER_WEB_LAYER", "1");
    }
    let output = dst.output().expect("the dst binary runs");
    Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Cross-builds the case for Windows and runs it under Wine (`wine`, or
/// DESTRIER_WINE), from the folder `dst run` would run it in.
fn run_under_wine(root: &Path, case: &str, threads: Option<&str>) -> Outcome {
    let work = std::env::temp_dir().join(format!("destrier-wine-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("the temporary folder is writable");
    let program = work.join(format!("{}.exe", case.replace('/', "_")));
    let mut build = Command::new(env!("CARGO_BIN_EXE_dst"));
    build
        .args(["build", "--target", "windows", case])
        .current_dir(root)
        .env("DESTRIER_DEV_OUTPUT", &program);
    let name = case.rsplit('/').next().unwrap_or(case);
    if name.starts_with("browser_") || name.starts_with("page_") {
        build.env("DESTRIER_WEB_LAYER", "1");
    }
    let built = build.output().expect("the dst binary runs");
    if !built.status.success() {
        return Outcome {
            success: false,
            stdout: String::new(),
            stderr: String::from_utf8_lossy(&built.stderr).into_owned(),
        };
    }
    let wine = std::env::var("DESTRIER_WINE").unwrap_or_else(|_| "wine".to_string());
    let mut run = Command::new(wine);
    run.arg(&program)
        .current_dir(root)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .env("WINEDEBUG", "-all");
    if let Some(threads) = threads {
        run.env("DESTRIER_THREADS", threads);
    }
    let output = run.output().expect("Wine runs");
    let _ = std::fs::remove_file(&program);
    Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn run_case(root: &Path, case: &Path, bless: bool) -> Result<(), String> {
    let name = relative(root, case);
    if name.starts_with("run/") {
        return run_program(root, case, bless);
    }
    let (command, success_extension, what) = if name.starts_with("check/") {
        ("check", "types", "type summary")
    } else if name.starts_with("graph/") {
        ("graph", "graph", "dependency graph")
    } else {
        ("parse", "tree", "syntax tree")
    };
    let success_path = case.with_extension(success_extension);
    let errors_path = case.with_extension("errors");
    let output_path = case.with_extension("output");

    let result = dst(root, command, &name);
    if bless {
        if result.success {
            write(&success_path, &result.stdout);
            remove(&errors_path);
        } else {
            write(&errors_path, &result.stderr);
            remove(&success_path);
        }
    }

    let expected_success = read(&success_path);
    let expected_errors = read(&errors_path);
    let expected_output = read(&output_path);
    if expected_success.is_none() && expected_errors.is_none() && expected_output.is_none() {
        return Err(format!(
            "no expectation file: add {name} with a .{success_extension}, .errors or .output file, \
             or run with DESTRIER_BLESS=1 to record the current output"
        ));
    }

    if let Some(expected) = expected_success {
        if !result.success {
            return Err(format!(
                "expected `dst {command}` to succeed, but it failed:\n{}",
                result.stderr
            ));
        }
        compare(what, &expected, &result.stdout)?;
    }
    if let Some(expected) = expected_errors {
        if result.success {
            return Err(format!("expected errors, but `dst {command}` found none"));
        }
        compare("errors", &expected, &result.stderr)?;
    }
    if let Some(expected) = expected_output {
        let ran = dst(root, "run", &name);
        if !ran.success {
            return Err(format!(
                "expected the program to run, but it failed:\n{}",
                ran.stderr
            ));
        }
        compare("program output", &expected, &ran.stdout)?;
    }
    Ok(())
}

/// A `run/` case: the program is compiled and run.
/// A run case with this line is run a second time on a pool of one thread
/// (where blocks and batches take a path of their own), with the same
/// expectations.
const ONE_THREAD_TOO: &str = "// Run again on one thread.";

fn run_program(root: &Path, case: &Path, bless: bool) -> Result<(), String> {
    run_program_on(root, case, bless, None)?;
    let source = read(case).unwrap_or_default();
    if source.lines().any(|line| line.trim() == ONE_THREAD_TOO) {
        run_program_on(root, case, false, Some("1"))
            .map_err(|problem| format!("on one thread: {problem}"))?;
    }
    Ok(())
}

fn run_program_on(
    root: &Path,
    case: &Path,
    bless: bool,
    threads: Option<&str>,
) -> Result<(), String> {
    let name = relative(root, case);
    let output_path = case.with_extension("output");
    let errors_path = case.with_extension("errors");
    let ran = dst_with(root, "run", &name, threads);
    if bless {
        write(&output_path, &ran.stdout);
        if ran.success {
            remove(&errors_path);
        } else {
            write(&errors_path, &ran.stderr);
        }
    }
    let Some(expected_output) = read(&output_path) else {
        return Err(format!(
            "no expectation file: add {name} with a .output file, or run with DESTRIER_BLESS=1 to record the current output"
        ));
    };
    match read(&errors_path) {
        Some(expected_errors) => {
            if ran.success {
                return Err(format!(
                    "expected the program to fail, but it succeeded; it wrote to standard error:\n{}",
                    ran.stderr
                ));
            }
            compare("standard error", &expected_errors, &ran.stderr)?;
        }
        None => {
            if !ran.success {
                return Err(format!(
                    "expected the program to run, but it failed:\n{}",
                    ran.stderr
                ));
            }
        }
    }
    compare("program output", &expected_output, &ran.stdout)
}

fn compare(what: &str, expected: &str, actual: &str) -> Result<(), String> {
    let expected = expected.replace("\r\n", "\n");
    if expected == actual {
        return Ok(());
    }
    let mut report = format!("{what} differ (- expected, + actual):\n");
    let expected_lines: Vec<_> = expected.lines().collect();
    let actual_lines: Vec<_> = actual.lines().collect();
    let first_difference = expected_lines
        .iter()
        .zip(&actual_lines)
        .position(|(left, right)| left != right)
        .unwrap_or(expected_lines.len().min(actual_lines.len()));
    let start = first_difference.saturating_sub(3);
    for line in &expected_lines[start..first_difference] {
        report.push_str(&format!("  {line}\n"));
    }
    for line in expected_lines.iter().skip(first_difference).take(15) {
        report.push_str(&format!("- {line}\n"));
    }
    for line in actual_lines.iter().skip(first_difference).take(15) {
        report.push_str(&format!("+ {line}\n"));
    }
    Err(report)
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("expectation file is writable");
}

fn remove(path: &Path) {
    if path.exists() {
        std::fs::remove_file(path).expect("expectation file can be removed");
    }
}
