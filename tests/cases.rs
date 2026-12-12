//! Runs every `.max` file under `tests/cases` through the `maxlang` binary and
//! compares the result with the expectation files next to it:
//!
//! - `name.tree`: the file must parse, and `maxlang parse` must print this tree.
//! - `name.errors`: the file must fail, and the errors printed must match.
//! - `name.output`: `maxlang run` must print exactly this. Use it for programs
//!   once code generation exists; until then such cases fail.
//!
//! A case needs at least one expectation file. To create or update `.tree` and
//! `.errors` files from the current compiler output, run
//!
//! ```text
//! MAXLANG_BLESS=1 cargo test --test cases
//! ```
//!
//! and review the diff. Pass a filter to run only matching cases:
//! `cargo test --test cases -- match`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let filter: Option<String> = std::env::args()
        .skip(1)
        .find(|argument| !argument.starts_with('-'));
    let bless = std::env::var_os("MAXLANG_BLESS").is_some();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cases");

    let mut cases = Vec::new();
    collect(&root, &mut cases);
    cases.sort();

    let mut passed = 0;
    let mut failures = Vec::new();
    for case in &cases {
        let name = relative(&root, case);
        if let Some(filter) = &filter
            && !name.contains(filter.as_str())
        {
            continue;
        }
        match run_case(&root, case, bless) {
            Ok(()) => {
                passed += 1;
                println!("ok      {name}");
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
    println!("\n{passed} passed, {} failed", failures.len());
    if !failures.is_empty() {
        std::process::exit(1);
    }
}

fn collect(directory: &Path, cases: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(directory).expect("tests/cases is readable");
    for entry in entries {
        let path = entry.expect("directory entry is readable").path();
        if path.is_dir() {
            collect(&path, cases);
        } else if path.extension().is_some_and(|extension| extension == "max") {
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

fn maxlang(root: &Path, command: &str, case: &str) -> Outcome {
    let output = Command::new(env!("CARGO_BIN_EXE_maxlang"))
        .arg(command)
        .arg(case)
        .current_dir(root)
        .output()
        .expect("the maxlang binary runs");
    Outcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn run_case(root: &Path, case: &Path, bless: bool) -> Result<(), String> {
    let name = relative(root, case);
    let tree_path = case.with_extension("tree");
    let errors_path = case.with_extension("errors");
    let output_path = case.with_extension("output");

    let parsed = maxlang(root, "parse", &name);
    if bless {
        if parsed.success {
            write(&tree_path, &parsed.stdout);
            remove(&errors_path);
        } else {
            write(&errors_path, &parsed.stderr);
            remove(&tree_path);
        }
    }

    let expected_tree = read(&tree_path);
    let expected_errors = read(&errors_path);
    let expected_output = read(&output_path);
    if expected_tree.is_none() && expected_errors.is_none() && expected_output.is_none() {
        return Err(format!(
            "no expectation file: add {name} with a .tree, .errors or .output file, \
             or run with MAXLANG_BLESS=1 to record the current output"
        ));
    }

    if let Some(expected) = expected_tree {
        if !parsed.success {
            return Err(format!(
                "expected the file to parse, but it failed:\n{}",
                parsed.stderr
            ));
        }
        compare("syntax tree", &expected, &parsed.stdout)?;
    }
    if let Some(expected) = expected_errors {
        if parsed.success {
            return Err("expected errors, but the file parsed without any".to_string());
        }
        compare("errors", &expected, &parsed.stderr)?;
    }
    if let Some(expected) = expected_output {
        let ran = maxlang(root, "run", &name);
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
