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

/// A door and a temporary folder, open in `with` blocks while `then` runs.
fn with_program(then: &str) -> String {
    format!(
        r#"from files import temporary_folder, write_file
from system import exit
from time import sleep, Duration

class Door {{
    name: String

    fun close() -> Unit {{ print("closed {{self.name}}") }}
}}

fun leave(code: Int) -> Unit {{ exit(code) }}

fun work() -> Unit ! FileError {{
    with first = Door("first"), second = Door("second") {{
        with folder = temporary_folder()! {{
            write_file(folder.file("a.txt"), "x")!
            print(folder.path)
            {then}
        }}!
    }}
}}
work()!
"#
    )
}

/// What the program printed: its folder is gone, and both doors closed.
fn closed_everything(printed: &str) {
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines[1..],
        ["closed second", "closed first"],
        "{printed} (is the folder left? {})",
        Path::new(lines[0]).exists()
    );
    assert!(!Path::new(lines[0]).exists(), "{} is left", lines[0]);
}

#[test]
fn exit_and_panic_close_what_with_opened() {
    let work = project("with-exit");
    for (then, code) in [("leave(3)", 3), ("panic(\"boom\")", 101)] {
        std::fs::write(work.join("w.dst"), with_program(then)).unwrap();
        let ran = dst(&work, &["run", "w.dst"]);
        assert_eq!(ran.status.code(), Some(code), "{}", text(&ran.stderr));
        closed_everything(&text(&ran.stdout));
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[cfg(unix)]
#[test]
fn a_signal_closes_what_with_opened() {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::process::ExitStatusExt;
    let work = project("with-signal");
    std::fs::write(
        work.join("w.dst"),
        // `print` to a pipe is held back; `eprint` is not.
        with_program("eprint(\"ready\")\n            sleep(Duration.of_seconds(60))"),
    )
    .unwrap();
    let built = dst(&work, &["build", "w.dst"]);
    assert!(built.status.success(), "{}", text(&built.stderr));
    for (name, number) in [("TERM", 15), ("HUP", 1)] {
        let mut program = Command::new(work.join("w"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the program runs");
        let mut ready = String::new();
        BufReader::new(program.stderr.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        let sent = Command::new("kill")
            .args(["-s", name, &program.id().to_string()])
            .status()
            .expect("kill runs");
        assert!(sent.success());
        let mut printed = String::new();
        program
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut printed)
            .unwrap();
        assert_eq!(program.wait().unwrap().signal(), Some(number));
        closed_everything(&printed);
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// A function that adds to its own call's result runs as a loop, however
/// deep (spec item 380). Only without the debugger's probes, which keep
/// every call for it to show: so not among tests/cases/run.
#[test]
fn sums_over_recursion_take_no_stack() {
    let work = project("recursion");
    std::fs::write(
        work.join("deep.dst"),
        "fun count(n: Int) -> Int {\n    if n == 0 { return 5 }\n    1 + count(n - 1)\n}\nprint(count(30000000))\n",
    )
    .expect("the file is written");
    let ran = dst(&work, &["run", "deep.dst"]);
    assert_eq!(
        text(&ran.stdout).trim(),
        "30000005",
        "{}",
        text(&ran.stderr)
    );
    let _ = std::fs::remove_dir_all(&work);
}
