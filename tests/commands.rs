//! The `dst` command line itself: `dst build --output` and the help of each
//! command.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A new empty folder holding `hello.dst`.
fn project(name: &str) -> PathBuf {
    let work =
        std::env::temp_dir().join(format!("destrier-commands-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary folder");
    std::fs::write(work.join("hello.dst"), "print(\"hello\")\n").expect("the file is written");
    work
}

fn dst(work: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(work)
        .output()
        .expect("the dst binary runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn build_writes_the_program_where_output_says() {
    let work = project("output");
    for (option, path) in [("--output", "bin/greeter"), ("-o", "other")] {
        let built = dst(&work, &["build", option, path, "hello.dst"]);
        assert!(built.status.success(), "{}", text(&built.stderr));
        let program = work.join(if cfg!(windows) {
            format!("{path}.exe")
        } else {
            path.to_string()
        });
        assert!(program.is_file(), "{} is written", program.display());
        let ran = Command::new(&program).output().expect("the program runs");
        assert_eq!(text(&ran.stdout).trim(), "hello");
    }
    // The option after the file too, and nothing next to the script.
    let built = dst(&work, &["build", "hello.dst", "--output", "last"]);
    assert!(built.status.success(), "{}", text(&built.stderr));
    assert!(!work.join("hello").exists() && !work.join("hello.exe").exists());

    let missing = dst(&work, &["build", "hello.dst", "--output"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(text(&missing.stderr).contains("`--output` needs a path"));
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn each_command_prints_its_own_help() {
    let work = project("help");
    let build = dst(&work, &["build", "--help"]);
    assert!(build.status.success());
    let shown = text(&build.stdout);
    assert!(
        shown.starts_with("Usage: dst build [--output <path>] <file.dst>\n"),
        "{shown}"
    );
    assert!(shown.contains("dst build --target web"), "{shown}");
    assert!(
        shown.contains("  build    Compile the file to a native program"),
        "{shown}"
    );
    assert!(!shown.contains("dst format"), "{shown}");

    // A command without a usage line of its own, `-h`, and `dst help`.
    let check = text(&dst(&work, &["check", "-h"]).stdout);
    assert!(
        check.starts_with("Usage: dst check <file.dst>\n"),
        "{check}"
    );
    let format = text(&dst(&work, &["help", "format"]).stdout);
    assert!(
        format.starts_with("Usage: dst format [--check]"),
        "{format}"
    );
    let late = text(&dst(&work, &["format", "hello.dst", "--help"]).stdout);
    assert_eq!(late, format);

    // After the file of `dst run`, `--help` is the program's.
    let ran = dst(&work, &["run", "hello.dst", "--help"]);
    assert_eq!(text(&ran.stdout).trim(), "hello");
    let run = text(&dst(&work, &["run", "--help"]).stdout);
    assert!(run.starts_with("Usage: dst run <file.dst>"), "{run}");

    let unknown = dst(&work, &["frobnicate", "--help"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(text(&unknown.stderr).contains("unknown command `frobnicate`"));
    let _ = std::fs::remove_dir_all(&work);
}
