//! Tests of `dst test` and `expect` (spec item 148): finding the `@test`
//! functions of a project, running each in its own process, reporting
//! failed checks, failures and panics, and giving each test fresh
//! databases (SQLite files and, when `DESTRIER_POSTGRES_URL` is set,
//! Postgres).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh folder for one test, holding `files` (path, text).
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-testing-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    for (path, text) in files {
        let path = work.join(path);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a temporary folder");
        std::fs::write(path, text).expect("the file is written");
    }
    work
}

/// `dst test arguments...` in `work`.
fn dst_test(work: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("test")
        .args(arguments)
        .current_dir(work)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .output()
        .expect("the dst binary runs")
}

/// Standard output with the timings taken out: `(12 ms)` becomes `(...)`.
fn shown(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stdout);
    let mut shown = String::new();
    for line in text.lines() {
        match line.rfind(" (") {
            Some(at) if line.ends_with(" ms)") || line.ends_with(" s)") => {
                shown.push_str(&line[..at]);
                shown.push_str(" (...)");
            }
            _ => shown.push_str(line),
        }
        shown.push('\n');
    }
    shown
}

const PRICES: &str = r#"class Money {
    cents: Int

    fun to_string() -> String {
        "{self.cents} cents"
    }
}

fun add(a: Money, b: Money) -> Money {
    Money(cents = a.cents + b.cents)
}

private fun half(value: Int) -> Int ! String {
    if value % 2 == 1 {
        fail "odd: {value}"
    }
    value / 2
}

@test
fun adds_two_prices() {
    expect(add(Money(cents = 1), Money(cents = 2)).cents == 3)
}

@test
fun halves() -> () ! String {
    expect(half(4)! == 2)
    expect(half(3)! == 1)
}

@test
fun checks_everything() {
    print("checking")
    expect(add(Money(cents = 1), Money(cents = 2)).cents == 4)
    expect(add(Money(cents = 1), Money(cents = 1)).to_string() == "2 cents")
    expect("a".length() > 3)
}
"#;

const MAIN: &str = r#"from shop.prices import add, Money

print("the script's own statements do not run under dst test")
print(add(Money(cents = 1), Money(cents = 1)))

@test
fun crashes() {
    print("before the panic")
    panic("boom")
}

@test
fun adds() {
    expect(1 + 1 == 2)
}
"#;

#[test]
fn runs_each_test_and_reports_how_it_went() {
    let work = project("report", &[("shop/prices.dst", PRICES), ("main.dst", MAIN)]);
    let output = dst_test(&work, &["--jobs", "1"]);
    assert_eq!(output.status.code(), Some(1), "{}", shown(&output));
    assert_eq!(
        shown(&output),
        "running 5 tests from 2 files
FAIL  main.dst  crashes (...)
ok    main.dst  adds (...)
ok    shop/prices.dst  adds_two_prices (...)
FAIL  shop/prices.dst  halves (...)
FAIL  shop/prices.dst  checks_everything (...)

---- main.dst  crashes ----
the test panicked: boom
output:
  before the panic

---- shop/prices.dst  halves ----
the test failed: odd: 3

---- shop/prices.dst  checks_everything ----
expect failed: shop/prices.dst:34:5: expect(add(Money(cents = 1), Money(cents = 2)).cents == 4)
  left:  3
  right: 4
expect failed: shop/prices.dst:36:5: expect(\"a\".length() > 3)
  left:  1
  right: 3
output:
  checking

5 tests: 2 passed, 3 failed (...)
"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn a_file_or_folder_sees_the_modules_of_the_whole_project() {
    // Issue #389: `dst test`, `dst test tests` and `dst test
    // tests/a_test.dst` find modules from the same folder.
    let files = [
        ("lib/a.dst", "fun one() -> Int { 1 }\n"),
        (
            "lib/b.dst",
            "from lib.a import one\n\nfun two() -> Int { one() + 1 }\n",
        ),
        (
            "tests/a_test.dst",
            "from lib.b import two\nfrom .helper import three\n\n@test\nfun adds() { expect(two() + 1 == three()) }\n",
        ),
        ("tests/helper.dst", "fun three() -> Int { 3 }\n"),
    ];
    let work = project("root", &files);
    for arguments in [&[][..], &["tests"], &["tests/a_test.dst"], &["./tests/"]] {
        let output = dst_test(&work, arguments);
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        assert!(
            shown(&output).contains("ok    tests/a_test.dst  adds"),
            "{arguments:?}: {}",
            shown(&output)
        );
    }
    // From the tests' own folder, and from outside the project.
    let output = dst_test(&work.join("tests"), &["a_test.dst"]);
    assert!(output.status.success(), "{output:?}");
    let file = work.join("tests/a_test.dst");
    let output = dst_test(&std::env::temp_dir(), &[file.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    // A folder whose files import each other from there is its own root.
    let nested: Vec<(String, &str)> = files
        .iter()
        .map(|(path, text)| (format!("my-app/{path}"), *text))
        .collect();
    let nested: Vec<(&str, &str)> = nested
        .iter()
        .map(|(path, text)| (path.as_str(), *text))
        .collect();
    let work = project("nested", &nested);
    let output = dst_test(&work, &["my-app"]);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn a_module_is_checked_as_its_program_sees_it() {
    // Issue #417: `lib/midi.dst` is not the library's `midi` for the files
    // next to it, and `lib.tune` is found from the project's folder.
    let work = project(
        "check",
        &[
            (
                "lib/midi.dst",
                "from midi import MidiFile\n\nfun tracks(file: MidiFile) -> Int { file.tracks.length() }\n",
            ),
            (
                "lib/tune.dst",
                "from midi import MidiFile\n\nfun two(files: List<MidiFile>) -> Int { files.length() + 2 }\n",
            ),
            (
                "lib/more.dst",
                "from lib.tune import two\nfrom .midi import tracks\n\nfun three() -> Int { two([]) + 1 }\n",
            ),
            (
                "lib/wrong.dst",
                "from lib.tune import two\nfrom lib.nowhere import four\n",
            ),
            // A program in a folder of its own, which `dst run` can run.
            ("tools/lib/tune.dst", "fun five() -> Int { 5 }\n"),
            (
                "tools/main.dst",
                "from lib.tune import five\n\nprint(five())\n",
            ),
        ],
    );
    let check = |folder: &Path, file: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_dst"))
            .args(["check", file])
            .current_dir(folder)
            .output()
            .expect("dst runs");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned()
                + &String::from_utf8_lossy(&output.stderr),
        )
    };
    for file in [
        "lib/midi.dst",
        "lib/tune.dst",
        "lib/more.dst",
        "tools/main.dst",
    ] {
        let (passed, text) = check(&work, file);
        assert!(passed, "{file}: {text}");
    }
    // From the module's own folder, and from outside the project.
    let (passed, text) = check(&work.join("lib"), "more.dst");
    assert!(passed, "{text}");
    let file = work.join("lib/more.dst");
    let (passed, text) = check(&std::env::temp_dir(), file.to_str().unwrap());
    assert!(passed, "{text}");
    // Only what is missing from the project's folder too is reported.
    let (passed, text) = check(&work, "lib/wrong.dst");
    assert!(!passed);
    assert!(
        text.contains("cannot find the module `lib.nowhere`"),
        "{text}"
    );
    assert!(text.contains("1 error found"), "{text}");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn runs_in_parallel_and_picks_tests_by_name() {
    let work = project("pick", &[("shop/prices.dst", PRICES), ("main.dst", MAIN)]);
    // Several at once: the same tests, in any order.
    let output = dst_test(&work, &[]);
    let text = shown(&output);
    assert!(text.contains("5 tests: 2 passed, 3 failed"), "{text}");
    // `--match` keeps the tests whose name or file holds the words.
    let output = dst_test(&work, &["--match", "add"]);
    assert_eq!(output.status.code(), Some(0), "{}", shown(&output));
    assert!(shown(&output).contains("2 tests: 2 passed, 0 failed"));
    let output = dst_test(&work, &["--match", "prices.dst"]);
    assert!(shown(&output).contains("3 tests: 1 passed, 2 failed"));
    // One file, given by path.
    let output = dst_test(&work, &["main.dst"]);
    assert!(shown(&output).starts_with("running 2 tests from 1 file\n"));
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn says_when_there_is_nothing_to_run() {
    let work = project("none", &[("main.dst", "print(\"hello\")\n")]);
    let output = dst_test(&work, &[]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        shown(&output),
        "no tests found (a test is a function marked `@test`)\n"
    );
    let _ = std::fs::remove_dir_all(&work);
}

fn shop(location: &str) -> String {
    format!(
        r#"from sql import sqlite, postgres, SqlError

database Shop on {location} {{
    table Item {{
        name: String
    }}
}}

@test
fun starts_empty() -> () ! SqlError {{
    expect(Item.count()! == 0)
    Item.create("pen")!
    expect(Item.count()! == 1)
}}

@test
fun starts_empty_too() -> () ! SqlError {{
    Item.create("a")!
    Item.create("b")!
    expect(Item.count()! == 2)
}}
"#
    )
}

#[test]
fn gives_each_test_a_fresh_sqlite_database() {
    let work = project("sqlite", &[("shop.dst", &shop("sqlite(\"shop.db\")"))]);
    let output = dst_test(&work, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", shown(&output));
    assert!(shown(&output).contains("2 tests: 2 passed, 0 failed"));
    // The project's own database is left alone.
    assert!(!work.join("shop.db").exists());
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn gives_each_test_a_fresh_postgres_database() {
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped Postgres: set DESTRIER_POSTGRES_URL to test it");
        return;
    };
    let work = project(
        "postgres",
        &[("shop.dst", &shop(&format!("postgres(\"{url}\")")))],
    );
    for _ in 0..2 {
        let output = dst_test(&work, &[]);
        assert_eq!(output.status.code(), Some(0), "{}", shown(&output));
        assert!(shown(&output).contains("2 tests: 2 passed, 0 failed"));
    }
    let _ = std::fs::remove_dir_all(&work);
}
