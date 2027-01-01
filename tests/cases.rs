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
//! The cases run on one worker per core (`DESTRIER_CASES_JOBS` names
//! another count), but for those whose source names `/tmp`: they run one
//! after another, as two of them may write the same file.
//!
//! On Windows every case runs (those starting POSIX programs find Git's
//! `sh` and `ls` on PATH). On Linux with `DESTRIER_CASES_WINE=1` only the
//! `run/` cases run, each cross-built with `dst build --target windows` and
//! run under Wine, but for those of [`NOT_UNDER_WINE`].
//!
//! With `DESTRIER_CASES_ANDROID` set, only the `run/` cases run, each
//! cross-built with `dst build --target android-x86_64` (DESTRIER_ANDROID_TARGET
//! names another) and run on Android: with `DESTRIER_CASES_ANDROID=adb`, on
//! the device or emulator `adb` reaches, from a copy of `tests/cases` there;
//! with any other value, here, on a system that runs Android programs (Linux
//! with Android's `/system` folder, see docs/tools/phones.md).
//!
//! With `DESTRIER_CASES_IOS` set, on a Mac with Xcode, only the `run/`
//! cases run, each cross-built with `dst build --target ios-simulator` and
//! run in the booted iOS simulator (`xcrun simctl spawn`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// Cases that cannot pass under Wine, and why.
const NOT_UNDER_WINE: &[(&str, &str)] = &[
    (
        "run/run_all.dst",
        "starts POSIX programs (sh), which Wine has not",
    ),
    (
        "run/run_program.dst",
        "starts POSIX programs (sh, echo, ls), which Wine has not",
    ),
    (
        "run/start_program.dst",
        "starts POSIX programs (sh, cat, sleep), which Wine has not",
    ),
    (
        "run/stack_overflow.dst",
        "Wine keeps no room on a thread's stack for the handler",
    ),
];

/// Cases that cannot pass on Android, and why.
const NOT_ON_ANDROID: &[(&str, &str)] = &[];

/// Cases that cannot pass on an Android device or emulator (through `adb`),
/// and why: they write under `/tmp`, which Android has not (they pass on
/// Android's C library on Linux, DESTRIER_CASES_ANDROID=1).
const NOT_ON_ANDROID_DEVICE: &[(&str, &str)] = &[
    ("run/atomic.dst", "writes under /tmp, which Android has not"),
    (
        "run/atomic_failure.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/atomic_panic.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/collecting_failures.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/files_and_effects.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/folders_and_files.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/i18n_catalogs.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/i18n_server.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/keyed_items.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/language_gaps.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/run_program.dst",
        "runs programs in /tmp, which Android has not",
    ),
    (
        "run/with_parallel.dst",
        "writes under /tmp, which Android has not",
    ),
    (
        "run/with_temporary_folder.dst",
        "writes under /tmp, which Android has not",
    ),
];

/// Whether programs are run under Wine, cross-built for Windows.
fn under_wine() -> bool {
    std::env::var_os("DESTRIER_CASES_WINE").is_some()
}

/// Cases that cannot pass in the iOS simulator, and why.
const NOT_ON_IOS: &[(&str, &str)] = &[
    (
        "run/run_all.dst",
        "starts programs (sh), which iOS has not and apps may not start",
    ),
    (
        "run/run_program.dst",
        "starts programs (echo, sh), which iOS has not and apps may not start",
    ),
    (
        "run/start_program.dst",
        "starts programs (sh, cat), which iOS has not and apps may not start",
    ),
];

/// How programs are run on Android, cross-built for it, if they are.
#[derive(Clone, Copy, PartialEq)]
enum OnAndroid {
    /// Through `adb`, on a device or the emulator.
    Adb,
    /// Here, on a Linux whose kernel runs them (Android's `/system` added).
    Here,
}

fn on_android() -> Option<OnAndroid> {
    match std::env::var("DESTRIER_CASES_ANDROID").ok()?.as_str() {
        "adb" => Some(OnAndroid::Adb),
        _ => Some(OnAndroid::Here),
    }
}

/// Whether programs are cross-built for the iOS simulator and run there
/// (`xcrun simctl spawn`, on the device DESTRIER_IOS_SIMULATOR names, else
/// the one booted).
fn on_ios() -> bool {
    std::env::var_os("DESTRIER_CASES_IOS").is_some()
}

/// Why `name` is skipped here, if it is.
fn skipped(name: &str) -> Option<&'static str> {
    if std::env::var_os("DESTRIER_SANITIZE").is_some() && name == "run/stack_overflow.dst" {
        return Some("the sanitizer warns of the stack it was given");
    }
    let (system, list) = if under_wine() {
        ("only programs are run under Wine", NOT_UNDER_WINE)
    } else if on_ios() {
        ("only programs are run on iOS", NOT_ON_IOS)
    } else if on_android() == Some(OnAndroid::Adb) {
        let found = NOT_ON_ANDROID_DEVICE
            .iter()
            .find(|(case, _)| *case == name)
            .map(|(_, why)| *why);
        if found.is_some() {
            return found;
        }
        ("only programs are run on Android", NOT_ON_ANDROID)
    } else if on_android().is_some() {
        ("only programs are run on Android", NOT_ON_ANDROID)
    } else {
        return None;
    };
    if !name.starts_with("run/") {
        return Some(system);
    }
    list.iter()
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

    let mut skipped_count = 0;
    let mut to_run = Vec::new();
    for case in &cases {
        let name = relative(&root, case);
        if let Some(filter) = &filter
            && !name.contains(filter.as_str())
        {
            continue;
        }
        if let Some(why) = skipped(&name) {
            skipped_count += 1;
            if !(under_wine() || on_android().is_some() || on_ios()) || name.starts_with("run/") {
                println!("skipped {name}: {why}");
            }
            continue;
        }
        to_run.push((name, case));
    }

    // One worker per core (DESTRIER_CASES_JOBS names another count), each
    // taking the next case from the list. The programs that write under
    // /tmp, where two of them may use the same file, run one after another
    // on a lane of their own.
    let (alone, together): (Vec<_>, Vec<_>) = to_run
        .into_iter()
        .partition(|(_, case)| writes_under_tmp(case));
    let workers = std::env::var("DESTRIER_CASES_JOBS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|&count: &usize| count > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |count| count.get()));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::new());
    let report = |name: &String, result: Result<(), String>| {
        match &result {
            Ok(()) => println!("ok      {name}"),
            Err(_) => println!("FAILED  {name}"),
        }
        results
            .lock()
            .expect("no worker panicked")
            .push((name.clone(), result));
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for (name, case) in &alone {
                report(name, run_case(&root, case, bless));
            }
        });
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((name, case)) = together.get(index) else {
                        break;
                    };
                    report(name, run_case(&root, case, bless));
                }
            });
        }
    });
    let mut results = results.into_inner().expect("no worker panicked");
    results.sort_by(|left, right| left.0.cmp(&right.0));
    let passed = results.iter().filter(|(_, result)| result.is_ok()).count();
    let failures: Vec<(String, String)> = results
        .into_iter()
        .filter_map(|(name, result)| result.err().map(|message| (name, message)))
        .collect();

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

/// Whether the case's program may write under /tmp (named in its source),
/// where another case may use the same file.
fn writes_under_tmp(case: &Path) -> bool {
    read(case).is_some_and(|source| source.contains("/tmp"))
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
    if let Some(how) = on_android()
        && command == "run"
    {
        return run_on_android(root, case, threads, how);
    }
    if on_ios() && command == "run" {
        return run_on_ios(root, case, threads);
    }
    let mut dst = Command::new(env!("CARGO_BIN_EXE_dst"));
    dst.arg(command)
        .arg(case)
        .current_dir(root)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .env("DESTRIER_SYSTEM_FONTS", "0");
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
        .env("DESTRIER_SYSTEM_FONTS", "0")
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

/// Cross-builds the case for Android and runs it there, from the folder
/// `dst run` would run it in (a copy of `tests/cases` on the device).
fn run_on_android(root: &Path, case: &str, threads: Option<&str>, how: OnAndroid) -> Outcome {
    let work = std::env::temp_dir().join(format!("destrier-android-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("the temporary folder is writable");
    let file = case.replace('/', "_").replace(".dst", "");
    let program = work.join(&file);
    let target =
        std::env::var("DESTRIER_ANDROID_TARGET").unwrap_or_else(|_| "android-x86_64".to_string());
    let mut build = Command::new(env!("CARGO_BIN_EXE_dst"));
    build
        .args(["build", "--target", &target, case])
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
    let output = match how {
        OnAndroid::Here => {
            let mut run = Command::new(&program);
            run.current_dir(root)
                .env("DESTRIER_CHECK_LEAKS", "1")
                .env("DESTRIER_SYSTEM_FONTS", "0");
            if let Some(threads) = threads {
                run.env("DESTRIER_THREADS", threads);
            }
            run.output().expect("the Android program runs here")
        }
        OnAndroid::Adb => {
            let folder = android_cases(root);
            let pushed = Command::new("adb")
                .args(["push", "-q"])
                .arg(&program)
                .arg(format!("{folder}/{file}"))
                .output()
                .expect("adb runs");
            assert!(pushed.status.success(), "adb push failed");
            let threads = threads
                .map(|threads| format!("DESTRIER_THREADS={threads} "))
                .unwrap_or_default();
            Command::new("adb")
                .arg("shell")
                .arg(format!(
                    "cd {folder} && DESTRIER_CHECK_LEAKS=1 DESTRIER_SYSTEM_FONTS=0 {threads}./{file}; status=$?; \
                     rm -f {file}; exit $status"
                ))
                .output()
                .expect("adb runs")
        }
    };
    let _ = std::fs::remove_file(&program);
    Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Cross-builds the case for the iOS simulator and runs it there: the
/// simulator's programs see the Mac's files, and start in the folder
/// DESTRIER_IOS_FOLDER names (their own variables are passed with
/// `SIMCTL_CHILD_` in front).
fn run_on_ios(root: &Path, case: &str, threads: Option<&str>) -> Outcome {
    let work = std::env::temp_dir().join(format!("destrier-ios-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("the temporary folder is writable");
    let program = work.join(case.replace('/', "_").replace(".dst", ""));
    let mut build = Command::new(env!("CARGO_BIN_EXE_dst"));
    build
        .args(["build", "--target", "ios-simulator", case])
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
    let device = std::env::var("DESTRIER_IOS_SIMULATOR")
        .ok()
        .filter(|device| !device.is_empty())
        .unwrap_or_else(|| "booted".to_string());
    let mut run = Command::new("xcrun");
    run.args(["simctl", "spawn", &device])
        .arg(&program)
        .current_dir(root)
        .env("SIMCTL_CHILD_DESTRIER_CHECK_LEAKS", "1")
        .env("SIMCTL_CHILD_DESTRIER_SYSTEM_FONTS", "0")
        .env("SIMCTL_CHILD_DESTRIER_IOS_FOLDER", root);
    if let Some(threads) = threads {
        run.env("SIMCTL_CHILD_DESTRIER_THREADS", threads);
    }
    let output = run.output().expect("xcrun runs");
    let _ = std::fs::remove_file(&program);
    Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The copy of `tests/cases` on the device `adb` reaches, made once.
fn android_cases(root: &Path) -> &'static str {
    static COPIED: std::sync::Once = std::sync::Once::new();
    const FOLDER: &str = "/data/local/tmp/destrier-cases";
    COPIED.call_once(|| {
        let _ = Command::new("adb")
            .args(["shell", &format!("rm -rf {FOLDER}")])
            .output();
        let pushed = Command::new("adb")
            .args(["push", "-q"])
            .arg(root)
            .arg(FOLDER)
            .output()
            .expect("adb runs");
        assert!(
            pushed.status.success(),
            "adb push of tests/cases failed: {}",
            String::from_utf8_lossy(&pushed.stderr)
        );
    });
    FOLDER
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
