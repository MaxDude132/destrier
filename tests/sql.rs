//! Tests of the `sql` library module that the cases in `tests/cases` cannot
//! make: databases kept in files between runs, several threads sharing a
//! pool of connections, and Postgres.
//!
//! The Postgres tests run the `run/sql_*` cases against the server named by
//! `DESTRIER_POSTGRES_URL` (`postgres://user:password@localhost/name`); they
//! are skipped when it is not set. They drop everything the user owns in
//! that database first, so give them a database of their own.
//!
//! The MySQL and MariaDB tests do the same with `DESTRIER_MYSQL_URL`
//! (`mysql://user:password@127.0.0.1:3306/name`) and `DESTRIER_MARIADB_URL`
//! (`mariadb://...`); they drop and create again the database named.
//! The MongoDB test does the same with `DESTRIER_MONGO_URL`
//! (`mongodb://127.0.0.1:27017/name`, a replica set), dropping the
//! database named; raw SQL and views are left out of the cases it runs.
//! Vectors need MySQL 9 and MariaDB 11.7: their case runs on the servers
//! named by `DESTRIER_MYSQL_VECTOR_URL` and `DESTRIER_MARIADB_VECTOR_URL`,
//! and on Postgres, which needs pgvector (`CREATE EXTENSION vector` made by
//! a superuser when the user cannot).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn cases() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cases/run")
}

/// A fresh folder for one test.
fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-sql-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    work
}

/// Builds `source` as `name` in `work`, then runs it.
fn build(work: &Path, name: &str, source: &str) -> PathBuf {
    let file = work.join(format!("{name}.dst"));
    std::fs::write(&file, source).expect("the program is written");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(&file)
        .current_dir(work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "{name}.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    work.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn run(work: &Path, program: &Path, threads: usize) -> Output {
    Command::new(program)
        .current_dir(work)
        .env("DESTRIER_THREADS", threads.to_string())
        .env("DESTRIER_CHECK_LEAKS", "1")
        .output()
        .expect("the program runs")
}

/// The tests that use Postgres share its database (`DESTRIER_POSTGRES_URL`)
/// and empty it: they take turns.
fn postgres_lock() -> std::sync::MutexGuard<'static, ()> {
    static DATABASE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    DATABASE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The same for Redis (`DESTRIER_REDIS_URL`), which tests empty with
/// `FLUSHDB`.
fn redis_lock() -> std::sync::MutexGuard<'static, ()> {
    static DATABASE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    DATABASE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn case(name: &str) -> (String, String) {
    let source = std::fs::read_to_string(cases().join(format!("{name}.dst"))).expect("the case");
    let output =
        std::fs::read_to_string(cases().join(format!("{name}.output"))).expect("its output");
    (source, output)
}

const SHOP: &str = r#"from sql import sqlite, SqlError

database Shop on sqlite("shop.db") {
    table User {
        name: String unique
    }
COLUMNS}

fun run() -> Unit ! SqlError {
    User.create("ana")!
    print(User.count()!)
EXTRA}

run()!
"#;

fn shop(columns: &str, extra: &str) -> String {
    SHOP.replace("COLUMNS", columns).replace("EXTRA", extra)
}

#[test]
fn sqlite_files_keep_their_schema() {
    let work = work("schema");
    let first = build(&work, "first", &shop("", ""));
    let output = run(&work, &first, 1);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1\n");
    // The file now holds the tables: the same schema opens it again (and the
    // unique name refuses the second `ana`).
    let output = run(&work, &first, 1);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("UNIQUE constraint failed: user.name"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Another schema does not.
    let changed = build(
        &work,
        "changed",
        &shop("    table Order {\n        user: User\n    }\n", ""),
    );
    let output = run(&work, &changed, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        errors.contains(
            "does not match the schema declared for Shop: it has no CREATE TABLE \"order\""
        ),
        "{errors}"
    );

    // Nor does a trigger the schema does not declare.
    std::fs::remove_file(work.join("shop.db")).expect("the database file");
    let trigger = build(
        &work,
        "trigger",
        &shop(
            "",
            "    Shop.execute(\"CREATE TRIGGER sneaky AFTER INSERT ON \\\"user\\\" BEGIN SELECT 1; END\", tables = [])!\n",
        ),
    );
    let output = run(&work, &trigger, 1);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = run(&work, &first, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("it has a trigger sneaky on table user"),
        "{errors}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// The cases again, on a database file shared by a pool of connections,
/// with one thread and with several.
#[test]
fn sqlite_pool_and_threads() {
    let work = work("threads");
    for name in [
        "sql_models",
        "sql_references",
        "sql_atomic",
        "sql_raw",
        "sql_query_functions",
        "sql_update_order",
        "sql_dates",
        "sql_relations",
        "sql_uuids",
    ] {
        let (source, expected) = case(name);
        let program = build(&work, name, &source.replace("\":memory:\"", "\"cases.db\""));
        for threads in [1, 4] {
            for _ in 0..3 {
                let _ = std::fs::remove_file(work.join("cases.db"));
                let output = run(&work, &program, threads);
                assert_eq!(
                    String::from_utf8_lossy(&output.stdout),
                    expected,
                    "{name} with {threads} threads; errors:\n{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(output.status.success(), "{name} with {threads} threads");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn postgres() {
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped: set DESTRIER_POSTGRES_URL to test Postgres");
        return;
    };
    let _database = postgres_lock();
    let work = work("postgres");
    let location = format!("postgres({url:?})");
    let reset = build(
        &work,
        "reset",
        &format!(
            "from sql import postgres, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    for name in [
        "sql_models",
        "sql_references",
        "sql_atomic",
        "sql_raw",
        "sql_query_functions",
        "sql_update_order",
        "sql_translated",
        "sql_translated_relations",
        "sql_relations",
        "sql_case",
        "sql_uuids",
        "sql_vectors",
        "sql_totals",
        "sql_insert_loops",
        "sql_decimals",
        "sql_windows",
    ] {
        let (source, expected) = case(name);
        let source = source
            .replace("sqlite(\":memory:\")", &location)
            .replace("from sql import sqlite, ", "from sql import postgres, ");
        let program = build(&work, name, &source);
        for threads in [1, 4] {
            clear();
            let output = run(&work, &program, threads);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{name} on Postgres with {threads} threads; errors:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "{name} on Postgres");
        }
    }

    // The schema is checked against the database's catalog.
    clear();
    let first = build(
        &work,
        "first",
        &shop("", "")
            .replace("sqlite(\"shop.db\")", &location)
            .replace("import sqlite,", "import postgres,"),
    );
    let output = run(&work, &first, 1);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1\n");
    let changed = build(
        &work,
        "changed",
        &shop("", "")
            .replace(
                "name: String unique",
                "name: String unique\n        age: Int = 0",
            )
            .replace("sqlite(\"shop.db\")", &location)
            .replace("import sqlite,", "import postgres,"),
    );
    let output = run(&work, &changed, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("it has no column user.age bigint not null"),
        "{errors}"
    );
    clear();
    race(&work, &url);
    clear();
    let _ = std::fs::remove_dir_all(&work);
}

/// The `run/sql_*` cases, the schema check, and atomic blocks racing, on
/// the MySQL or MariaDB server of `variable`'s URL (`kind` is `mysql` or
/// `mariadb`, the function making the location).
fn mysql_like(variable: &str, kind: &str) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: set {variable} to test {kind}");
        return;
    };
    let work = work(kind);
    let location = format!("{kind}({url:?})");
    let name = url
        .rsplit('/')
        .next()
        .and_then(|last| last.split('?').next())
        .expect("the URL names a database")
        .to_string();
    let reset = build(
        &work,
        "reset",
        &format!(
            "from sql import {kind}, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP DATABASE IF EXISTS `{name}`\", tables = [])!\n    \
             Reset.execute(\"CREATE DATABASE `{name}`\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    for case_name in [
        "sql_models",
        "sql_references",
        "sql_atomic",
        "sql_raw",
        "sql_query_functions",
        "sql_update_order",
        "sql_translated",
        "sql_translated_relations",
        "sql_relations",
        "sql_case",
        "sql_dates",
        "sql_enums",
        "sql_column_names",
    ] {
        let (source, expected) = case(case_name);
        let source = source
            .replace("sqlite(\":memory:\")", &location)
            .replace(
                "from sql import sqlite, ",
                &format!("from sql import {kind}, "),
            )
            // A statement of no table, which they have no VACUUM for.
            .replace("\"VACUUM\"", "\"DO 0\"");
        let program = build(&work, case_name, &source);
        for threads in [1, 4] {
            clear();
            let output = run(&work, &program, threads);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{case_name} on {kind} with {threads} threads; errors:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "{case_name} on {kind}");
        }
    }

    // The schema is checked against the database's catalog.
    clear();
    let first = build(
        &work,
        "first",
        &shop("", "")
            .replace("sqlite(\"shop.db\")", &location)
            .replace("import sqlite,", &format!("import {kind},")),
    );
    let output = run(&work, &first, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "1\n",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let changed = build(
        &work,
        "changed",
        &shop("", "")
            .replace(
                "name: String unique",
                "name: String unique\n        age: Int = 0",
            )
            .replace("sqlite(\"shop.db\")", &location)
            .replace("import sqlite,", &format!("import {kind},")),
    );
    let output = run(&work, &changed, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        errors.contains("it has no column user.age bigint not null"),
        "{errors}"
    );
    clear();
    race(&work, &url);
    clear();
    indexes_checked(&work, kind, &url);
    let (source, _) = case("sql_batches");
    let program = build(&work, "batches", &source);
    batches_counted(&work, &program, &url, &clear);
    clear();
    let _ = std::fs::remove_dir_all(&work);
}

/// The vector case on a MySQL (9 or newer) or MariaDB (11.7 or newer)
/// server, named by its own variable: older servers have no vectors, and
/// need them only for a schema with a vector column.
fn vectors_on(variable: &str, kind: &str) {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: set {variable} to test vectors on {kind}");
        return;
    };
    let work = work(&format!("{kind}-vectors"));
    let location = format!("{kind}({url:?})");
    let reset = build(
        &work,
        "reset",
        &format!(
            "from sql import {kind}, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP TABLE IF EXISTS doc, destrier_migration\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    let (source, expected) = case("sql_vectors");
    let source = source.replace("sqlite(\":memory:\")", &location).replace(
        "from sql import sqlite, ",
        &format!("from sql import {kind}, "),
    );
    let program = build(&work, "sql_vectors", &source);
    for threads in [1, 4] {
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = run(&work, &program, threads);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "sql_vectors on {kind} with {threads} threads; errors:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "sql_vectors on {kind}");
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn mysql_vectors() {
    vectors_on("DESTRIER_MYSQL_VECTOR_URL", "mysql");
}

#[test]
fn mariadb_vectors() {
    vectors_on("DESTRIER_MARIADB_VECTOR_URL", "mariadb");
}

#[test]
fn mysql() {
    mysql_like("DESTRIER_MYSQL_URL", "mysql");
}

#[test]
fn mariadb() {
    mysql_like("DESTRIER_MARIADB_URL", "mariadb");
}

/// `source` without the text from `from` up to `to` (not included).
fn without(source: &str, from: &str, to: &str) -> String {
    let start = source.find(from).expect("the part to leave out");
    let end = start
        + source[start..]
            .find(to)
            .expect("the end of the part to leave out");
    format!("{}{}", &source[..start], &source[end..])
}

/// `output` without the lines `from..to` (counted from 0).
fn without_lines(output: &str, from: usize, to: usize) -> String {
    output
        .lines()
        .enumerate()
        .filter(|(index, _)| *index < from || *index >= to)
        .map(|(_, line)| format!("{line}\n"))
        .collect()
}

#[test]
fn mongo() {
    let Ok(url) = std::env::var("DESTRIER_MONGO_URL") else {
        eprintln!("skipped: set DESTRIER_MONGO_URL to test MongoDB");
        return;
    };
    let work = work("mongo");
    let location = format!("mongo({url:?})");
    let reset = build(
        &work,
        "reset",
        &format!(
            "from sql import mongo, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.command(\"\\{{\\\"dropDatabase\\\": 1}}\")!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let mut cases: Vec<(&str, String, String)> = [
        "sql_references",
        "sql_atomic",
        "sql_query_functions",
        "sql_update_order",
        "sql_translated_relations",
        "sql_relations",
        "sql_case",
        "sql_column_names",
        "sql_bulk",
        "sql_vectors",
        "sql_vector_index",
    ]
    .into_iter()
    .map(|name| {
        let (source, expected) = case(name);
        (name, source, expected)
    })
    .collect();
    // The cases that also run raw SQL, without it.
    let (source, expected) = case("sql_dates");
    cases.push((
        "sql_dates",
        without(&source, "    rows = Blog.query(", "    print(to_json(leap"),
        without_lines(&expected, 8, 12),
    ));
    let (source, expected) = case("sql_enums");
    let lines = expected.lines().count();
    cases.push((
        "sql_enums",
        without(&source, "    print(Board.query(", "}\n"),
        without_lines(&expected, lines - 1, lines),
    ));
    let (source, expected) = case("sql_uuids");
    cases.push((
        "sql_uuids",
        without(
            &source,
            "    rows = Shop.query(",
            "    print(to_json(lamp))",
        ),
        without_lines(&expected, 4, 5),
    ));
    let (source, expected) = case("sql_translated");
    let lines = expected.lines().count();
    cases.push((
        "sql_translated",
        without(&source, "    // Raw SQL sees", "    news.delete()!").replace(
            "    print(Site.query(\"SELECT language FROM post_translation\")!.length())\n",
            "",
        ),
        without_lines(&expected, lines - 3, lines),
    ));
    for (case_name, source, expected) in cases {
        let source = source
            .replace("sqlite(\":memory:\")", &location)
            .replace("from sql import sqlite, ", "from sql import mongo, ");
        let program = build(&work, case_name, &source);
        for threads in [1, 4] {
            clear();
            let output = run(&work, &program, threads);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{case_name} on MongoDB with {threads} threads ({}); errors:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "{case_name} on MongoDB");
        }
    }

    // The schema is checked against the collections' validators.
    clear();
    let first = build(
        &work,
        "first",
        &shop("", "")
            .replace("sqlite(\"shop.db\")", &location)
            .replace("import sqlite,", "import mongo,"),
    );
    let output = run(&work, &first, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "1\n",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let changed = build(
        &work,
        "changed",
        &shop("", "")
            .replace(
                "name: String unique",
                "name: String unique\n        age: Int = 0",
            )
            .replace("sqlite(\"shop.db\")", &location)
            .replace("import sqlite,", "import mongo,"),
    );
    let output = run(&work, &changed, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(errors.contains("user.age"), "{errors}");

    // Commands as JSON; raw SQL is refused when the program is compiled,
    // and leaves MongoDB out of a database `connect` chooses.
    clear();
    let commands = build(
        &work,
        "commands",
        &format!(
            r#"from sql import mongo, SqlError

database Notes on {location} {{
    table Note {{
        text: String
    }}
}}

fun run() -> Unit ! SqlError {{
    Note.create("one")!
    Note.create("two")!
    reply = Notes.command("\{{\"count\": \"note\", \"query\": \{{\"text\": $1}}}}".replace("$1", "\"two\""))!
    print(reply.contains("\"n\":1"))
    failed = match Notes.command("\{{\"nonsense\": 1}}") {{
        Failure(_) => "failed"
        _ => "ran"
    }}
    print(failed)
}}

run()!
"#
        ),
    );
    let output = run(&work, &commands, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "true\nfailed\n",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let file = work.join("raw.dst");
    std::fs::write(
        &file,
        format!(
            "from sql import mongo, SqlError\n\ndatabase Notes on {location} {{\n    table Note {{\n        text: String\n    }}\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Notes.execute(\"DELETE FROM note\")!\n}}\n\nrun()!\n"
        ),
    )
    .expect("written");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(&file)
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(!built.status.success());
    assert!(
        errors.contains("`execute` runs SQL, which MongoDB has not got"),
        "{errors}"
    );
    let either = build(
        &work,
        "either",
        "from sql import connect, SqlError\nfrom system import environment\n\n\
         database Notes on connect(environment(\"NOTES\") ?? \"sqlite::memory:\") {\n    table Note {\n        text: String\n    }\n}\n\n\
         fun run() -> Unit ! SqlError {\n    print(Notes.execute(\"DELETE FROM note\")!)\n}\n\nrun()!\n",
    );
    let output = Command::new(&either)
        .current_dir(&work)
        .env("NOTES", &url)
        .output()
        .expect("the program runs");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        errors.contains("runs raw SQL, which MongoDB has not got"),
        "{errors}"
    );

    clear();
    race(&work, &url);
    clear();
    mongo_indexes_checked(&work, &url);
    clear();
    mongo_find_checked(&work, &location);
    clear();
    let _ = std::fs::remove_dir_all(&work);
}

/// Plain queries of one collection read with `find` (a missing optional
/// field is none, skip and limit, `in` lists, ties going down newest
/// first), and the others with an aggregation.
fn mongo_find_checked(work: &Path, location: &str) {
    let program = build(
        work,
        "found",
        &format!(
            r#"from sql import mongo, SqlError

database Ranks on {location} {{
    table Player {{
        name: String
        team: Int
        score: Int
        note: String?
    }}
}}

fun name_of(player: Player) -> String {{
    player.name
}}

fun run() -> Unit ! SqlError {{
    Player.create("ann", 1, 5, "captain")!
    Player.create("bob", 1, 7)!
    Player.create("cy", 1, 5)!
    Player.create("dee", 2, 9)!
    Player.create("eve", 1, 3)!
    print(Player.get(Player.id == 2)!.note ?? "no note")
    print(Player.get(Player.id == 1)!.note ?? "no note")
    down = Player.filter(Player.team == 1).order_by(Player.score.descending()).all()!
    print(down.map(name_of).join(" "))
    up = Player.filter(Player.team == 1).order_by(Player.score).skip(1).limit(2).all()!
    print(up.map(name_of).join(" "))
    listed = Player.filter([4, 1, 9].contains(Player.id)).all()!
    print(listed.map(name_of).join(" "))
    nobody = Player.filter(Player.team == 3).first()!
    print(nobody ? nobody.name : "nobody")
    print(Player.filter(Player.team == 1).limit(0).all()!.length())
    print(Player.filter(Player.name.contains("e")).count()!)
}}

run()!
"#
        ),
    );
    let output = Command::new(&program)
        .current_dir(work)
        .env("DESTRIER_MONGO_LOG", "1")
        .output()
        .expect("the program runs");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "no note\ncaptain\nbob cy ann eve\nann cy\nann dee\nnobody\n0\n2\n",
        "on MongoDB; errors:\n{errors}"
    );
    let finds = errors
        .lines()
        .filter(|line| line.contains("{\"find\":\"player\""))
        .count();
    let aggregates: Vec<&str> = errors
        .lines()
        .filter(|line| line.contains("{\"aggregate\":\"player\""))
        .collect();
    // `limit(0)` sends nothing; a list the program gives (`contains`) is
    // a filter too.
    assert_eq!(finds, 6, "{errors}");
    // Only the `contains` count is an aggregation.
    assert_eq!(aggregates.len(), 1, "{aggregates:?}");
    assert!(
        errors.contains("\"sort\":{\"score\":-1,\"_id\":-1}"),
        "ties going down, newest first: {errors}"
    );
    // A lookup of one `_id` sends no sort (MongoDB then reads the `_id`
    // index directly), and every find keeps the fields as they are.
    assert!(
        errors.contains("{\"find\":\"player\",\"filter\":{\"_id\":2},\"limit\":2,"),
        "{errors}"
    );
    assert!(
        errors.contains("\"projection\":{\"_id\":1,\"name\":1,\"team\":1,\"score\":1,\"note\":1}"),
        "{errors}"
    );
    assert!(
        errors
            .lines()
            .filter(|line| line.contains("{\"find\":\"player\""))
            .all(|line| !line.contains("\":\"$")),
        "{errors}"
    );
}

/// The derived indexes of `INDEXED` on an empty MongoDB database: made
/// with `createIndexes`, the fields in the queries' directions (-1 going
/// down), once.
fn mongo_indexes_checked(work: &Path, url: &str) {
    let program = build(work, "indexed", INDEXED);
    let made = |program: &Path| -> Vec<String> {
        let output = Command::new(program)
            .current_dir(work)
            .env("INDEX_DATABASE", url)
            .env("DESTRIER_MONGO_LOG", "1")
            .output()
            .expect("the program runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            INDEXED_OUTPUT,
            "on MongoDB; errors:\n{errors}"
        );
        assert!(!errors.contains("cannot create the index"), "{errors}");
        let mut made: Vec<String> = errors
            .lines()
            .filter(|line| line.contains("\"createIndexes\"") && line.contains("\"name\":\"dst_"))
            .map(|line| line.to_string())
            .collect();
        made.sort();
        made
    };
    let first = made(&program);
    let names: Vec<&str> = first
        .iter()
        .filter_map(|command| command.split("\"name\":\"").nth(1)?.split('"').next())
        .collect();
    assert_eq!(
        names,
        [
            "dst_task_code",
            "dst_task_team_id_due_title_desc",
            "dst_task_team_id_status_created",
            "dst_task_title_status_created_desc",
        ],
        "{first:?}"
    );
    assert!(
        first
            .iter()
            .any(|command| command.contains("{\"title\":1,\"status\":1,\"created\":-1,\"_id\":1}")),
        "a descending field: {first:?}"
    );
    assert!(
        first
            .iter()
            .any(|command| command.contains("{\"team_id\":1,\"due\":1,\"title\":-1,\"_id\":1}")),
        "{first:?}"
    );
    assert!(made(&program).is_empty(), "made again on MongoDB");
}

/// Tables kept in Redis: the cases above (those with raw SQL without it),
/// the schema's check, raw SQL refused, and the race of atomic blocks.
#[test]
fn redis() {
    let Ok(url) = std::env::var("DESTRIER_REDIS_URL") else {
        eprintln!("skipped: set DESTRIER_REDIS_URL to test tables on Redis");
        return;
    };
    let _turn = redis_lock();
    let work = work("redis-tables");
    let location = format!("redis({url:?})");
    let reset = build(
        &work,
        "reset",
        &format!(
            "from redis import redis, RedisError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! RedisError {{\n    Reset.run([\"FLUSHDB\"])!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let mut cases: Vec<(&str, String, String)> = [
        "sql_references",
        "sql_atomic",
        "sql_query_functions",
        "sql_update_order",
        "sql_translated_relations",
        "sql_relations",
        "sql_case",
        "sql_column_names",
        "sql_bulk",
        "sql_vectors",
        "sql_vector_index",
        "sql_totals",
        "sql_insert_loops",
        "sql_decimals",
    ]
    .into_iter()
    .map(|name| {
        let (source, expected) = case(name);
        (name, source, expected)
    })
    .collect();
    let (source, expected) = case("sql_dates");
    cases.push((
        "sql_dates",
        without(&source, "    rows = Blog.query(", "    print(to_json(leap"),
        without_lines(&expected, 8, 12),
    ));
    let (source, expected) = case("sql_enums");
    let lines = expected.lines().count();
    cases.push((
        "sql_enums",
        without(&source, "    print(Board.query(", "}\n"),
        without_lines(&expected, lines - 1, lines),
    ));
    let (source, expected) = case("sql_uuids");
    cases.push((
        "sql_uuids",
        without(
            &source,
            "    rows = Shop.query(",
            "    print(to_json(lamp))",
        ),
        without_lines(&expected, 4, 5),
    ));
    let (source, expected) = case("sql_translated");
    let lines = expected.lines().count();
    cases.push((
        "sql_translated",
        without(&source, "    // Raw SQL sees", "    news.delete()!").replace(
            "    print(Site.query(\"SELECT language FROM post_translation\")!.length())\n",
            "",
        ),
        without_lines(&expected, lines - 3, lines),
    ));
    for (case_name, source, expected) in cases {
        let source = source.replace("sqlite(\":memory:\")", &location).replace(
            "from sql import sqlite, ",
            "from redis import redis\nfrom sql import ",
        );
        let program = build(&work, case_name, &source);
        for threads in [1, 4] {
            clear();
            let output = run(&work, &program, threads);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{case_name} on Redis with {threads} threads ({}); errors:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "{case_name} on Redis");
        }
    }

    // The schema kept in Redis is checked against the declared one.
    clear();
    let first = build(
        &work,
        "first",
        &shop("", "")
            .replace("sqlite(\"shop.db\")", &location)
            .replace(
                "from sql import sqlite, ",
                "from redis import redis\nfrom sql import ",
            ),
    );
    let output = run(&work, &first, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "1\n",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let changed = build(
        &work,
        "changed",
        &shop("", "")
            .replace(
                "name: String unique",
                "name: String unique\n        age: Int = 0",
            )
            .replace("sqlite(\"shop.db\")", &location)
            .replace(
                "from sql import sqlite, ",
                "from redis import redis\nfrom sql import ",
            ),
    );
    let output = run(&work, &changed, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(errors.contains("user.age"), "{errors}");

    // Raw SQL is refused when the program is compiled, and leaves Redis out
    // of a database `connect` chooses.
    let file = work.join("raw.dst");
    std::fs::write(
        &file,
        format!(
            "from redis import redis\nfrom sql import SqlError\n\ndatabase Notes on {location} {{\n    table Note {{\n        text: String\n    }}\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Notes.execute(\"DELETE FROM note\")!\n}}\n\nrun()!\n"
        ),
    )
    .expect("written");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(&file)
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(!built.status.success());
    assert!(
        errors.contains("`execute` runs SQL, which Redis has not got"),
        "{errors}"
    );
    let either = build(
        &work,
        "either",
        "from sql import connect, SqlError\nfrom system import environment\n\n\
         database Notes on connect(environment(\"NOTES\") ?? \"sqlite::memory:\") {\n    table Note {\n        text: String\n    }\n}\n\n\
         fun run() -> Unit ! SqlError {\n    print(Notes.execute(\"DELETE FROM note\")!)\n}\n\nrun()!\n",
    );
    let output = Command::new(&either)
        .current_dir(&work)
        .env("NOTES", &url)
        .output()
        .expect("the program runs");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        errors.contains("runs raw SQL, which Redis has not got"),
        "{errors}"
    );

    clear();
    race(&work, &url);
    clear();
    let _ = std::fs::remove_dir_all(&work);
}

/// Programs that each add 1 to one row many times at once, reading it
/// first, inside `atomic`: no addition may be lost, and none may fail. On
/// Postgres the blocks that conflict run again.
const RACE: &str = r#"from sql import connect, SqlError
from system import environment

database Race on connect(environment("RACE_DATABASE") ?? "sqlite:race.db") {
    table Counter {
        name: String unique
        value: Int
    }
}

fun bump() -> Unit ! SqlError {
    atomic {
        counter = Counter.get(Counter.name == "hits")!
        counter.with(value = counter.value + 1).save()!
    }
}

fun run(times: Int) -> Unit ! SqlError {
    for _ in 0..times {
        bump()!
    }
}

if !(environment("RACE_SETUP") is none) {
    Counter.create("hits", 0)!
}
run((environment("RACE_TIMES") ?? "0").to_int() ?? 0)!
print(Counter.get(Counter.name == "hits")!.value)
"#;

fn race(work: &Path, url: &str) {
    let program = build(work, "race", RACE);
    let start = |setup: bool, times: usize| {
        let mut command = Command::new(&program);
        command
            .current_dir(work)
            .env("RACE_DATABASE", url)
            .env("RACE_TIMES", times.to_string())
            .env("DESTRIER_CHECK_LEAKS", "1")
            .stdout(std::process::Stdio::null());
        if setup {
            command.env("RACE_SETUP", "1");
        }
        command.spawn().expect("the program runs")
    };
    let setup = start(true, 0).wait_with_output().expect("it ends");
    assert!(setup.status.success());
    let runs: Vec<_> = (0..4).map(|_| start(false, 100)).collect();
    for child in runs {
        let output = child.wait_with_output().expect("it ends");
        assert!(output.status.success(), "a run failed on {url}");
    }
    let output = Command::new(&program)
        .current_dir(work)
        .env("RACE_DATABASE", url)
        .output()
        .expect("the program runs");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "400\n", "on {url}");
}

#[test]
fn sqlite_atomic_race() {
    let work = work("race");
    race(&work, "sqlite:race.db");
    let _ = std::fs::remove_dir_all(&work);
}

/// The program of `reading_blocks_do_not_lock`: five atomic blocks, of
/// which the second and fourth only read.
const BLOCKS: &str = r#"from sql import sqlite, SqlError

database Shop on sqlite("blocks.db") {
    table Item {
        name: String
    }
}

fun add(name: String) -> Item ! SqlError {
    Item.create(name)
}

fun apply(change: (String) -> Item ! SqlError) -> Item ! SqlError {
    change("b")
}

fun run() -> () ! SqlError {
    atomic { add("a")! }
    print(atomic { Item.count()! })
    atomic { apply(add)! }
    print(atomic { Item.filter(Item.name == "a").count()! })
    atomic {
        count = Item.count()!
        Item.create("item {count}")!
    }
}

run()!
"#;

/// The statements that begin the atomic blocks' transactions, from
/// `DESTRIER_SQL_LOG`, after checking the program's output.
fn begins(work: &Path, program: &Path) -> Vec<String> {
    let output = Command::new(program)
        .current_dir(work)
        .env("DESTRIER_SQL_LOG", "1")
        .env("DESTRIER_CHECK_LEAKS", "1")
        .output()
        .expect("the program runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1\n1\n");
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.starts_with("sql Shop: BEGIN"))
        .map(|line| line.to_string())
        .collect()
}

/// An atomic block that only reads a SQLite database begins a plain
/// transaction, which does not take the database's write lock; one that may
/// write, even through a function value, takes it at once.
#[test]
fn sqlite_reading_blocks_do_not_lock() {
    let work = work("blocks");
    let program = build(&work, "blocks", BLOCKS);
    assert_eq!(
        begins(&work, &program),
        [
            "sql Shop: BEGIN IMMEDIATE",
            "sql Shop: BEGIN",
            "sql Shop: BEGIN IMMEDIATE",
            "sql Shop: BEGIN",
            "sql Shop: BEGIN IMMEDIATE",
        ]
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// Empties the Postgres database at `url` (every table of its user).
fn postgres_clear(work: &Path, url: &str) {
    let clear = build(
        work,
        "clear",
        &format!(
            "from sql import postgres, SqlError\n\ndatabase Reset on postgres({url:?}) {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    let cleared = run(work, &clear, 1);
    assert!(
        cleared.status.success(),
        "cannot empty the database:\n{}",
        String::from_utf8_lossy(&cleared.stderr)
    );
}

/// On Postgres, an atomic block that only reads is `READ ONLY DEFERRABLE`:
/// it takes no predicate locks, which filled the server's table under
/// concurrent reads ("out of shared memory", issue #124), and no share of
/// the lock a block running again takes alone.
#[test]
fn postgres_reading_blocks_take_no_predicate_locks() {
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped: set DESTRIER_POSTGRES_URL to test Postgres");
        return;
    };
    let _database = postgres_lock();
    let work = work("postgres-blocks");
    postgres_clear(&work, &url);
    let program = build(
        &work,
        "blocks",
        &BLOCKS
            .replace("sqlite(\"blocks.db\")", &format!("postgres({url:?})"))
            .replace("import sqlite,", "import postgres,"),
    );
    let writing = "sql Shop: BEGIN ISOLATION LEVEL SERIALIZABLE";
    let reading = "sql Shop: BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE";
    assert_eq!(
        begins(&work, &program),
        [writing, reading, writing, reading, writing]
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// A statement that fails inside an atomic block on Postgres is undone
/// alone: the block may let the failure go and go on, and its other writes
/// are committed, as on SQLite. (Postgres ends the whole transaction at the
/// first failure; each statement now runs inside a savepoint of its own.)
#[test]
fn postgres_a_failed_statement_does_not_end_the_block() {
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped: set DESTRIER_POSTGRES_URL to test Postgres");
        return;
    };
    let _database = postgres_lock();
    let work = work("postgres-aborted");
    postgres_clear(&work, &url);
    let source = r#"from sql import sqlite, SqlError

database Shop on sqlite("aborted.db") {
    table Item {
        name: String unique
    }
}

fun run() -> () ! SqlError {
    Item.create("a")!
    seen = atomic {
        Item.create("b")!
        first = match Item.create("a") {
            Failure(problem) => problem.message
            item => "made {item.name}"
        }
        print(first.contains("made"))
        count = Item.filter(Item.name != first).count()!
        Item.create("c")!
        "{count}"
    }
    print(seen)
    print(Item.count()!)
}

run()!
"#;
    let expected = "false\n2\n3\n";
    let on_sqlite = build(&work, "aborted_sqlite", source);
    let output = run(&work, &on_sqlite, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        expected,
        "on SQLite: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let program = build(
        &work,
        "aborted",
        &source
            .replace("sqlite(\"aborted.db\")", &format!("postgres({url:?})"))
            .replace("import sqlite,", "import postgres,"),
    );
    let output = run(&work, &program, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        expected,
        "on Postgres: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // A plain SELECT has no savepoint: when one fails and the block lets it
    // go, the transaction is over, and the commit fails rather than
    // dropping the block's writes without a word.
    let select = build(
        &work,
        "select",
        &format!(
            r#"from sql import postgres, SqlError

database Shop on postgres({url:?}) {{
    table Item {{
        name: String unique
    }}
}}

fun run() -> () ! SqlError {{
    atomic {{
        Item.create("d")!
        tried = match Shop.query("SELECT 1 / (count(*) - count(*)) AS n FROM item") {{
            Failure(problem) => problem.message
            rows => "{{rows.length()}} rows"
        }}
        print(tried)
    }}
}}

run()!
"#
        ),
    );
    let output = run(&work, &select, 1);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{errors}");
    assert!(errors.contains("division by zero"), "{errors}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "", "{errors}");
    let _ = std::fs::remove_dir_all(&work);
}

/// Relations the compiler refuses.
#[test]
fn relations_are_checked() {
    let work = work("relations");
    let check = |columns: &str| -> String {
        let source = format!(
            "from sql import sqlite, SqlError\n\ndatabase Shop on sqlite(\"shop.db\") {{\n    table Tag {{\n        name: String\n    }}\n    table Item {{\n        name: String\n{columns}    }}\n    table Link {{\n        item: Item\n        note: String\n    }}\n}}\n"
        );
        let file = work.join("check.dst");
        std::fs::write(&file, source).expect("the program is written");
        let output = Command::new(env!("CARGO_BIN_EXE_dst"))
            .arg("check")
            .arg(&file)
            .current_dir(&work)
            .output()
            .expect("the dst binary runs");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    assert_eq!(check("        tags: List<Tag> back items\n"), "");
    for (columns, message) in [
        (
            "        tags: List<Tag> unique\n",
            "a relation cannot be `unique`",
        ),
        (
            "        tags: List<Missing>\n",
            "the database has no table `Missing`",
        ),
        (
            "        tags: List<Tag> through Link\n",
            "table `Link` must refer once to `Item` and once to `Tag` to link them",
        ),
        (
            "        tags: List<Tag> back name\n",
            "table `Tag` already has a column or relation named `name`",
        ),
        (
            "        tags: List<Tag> back filter\n",
            "a relation cannot be named `filter`",
        ),
        (
            "        name2: String back other\n",
            "only a many-to-many relation has `back`",
        ),
    ] {
        let errors = check(columns);
        assert!(errors.contains(message), "{columns}: {errors}");
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// A `:memory:` database is one database that every connection of the pool
/// opens: writes made on one are read on the others, reads run together
/// and writes wait for them, with one thread and with several.
#[test]
fn sqlite_memory_pool_shares_one_database() {
    const POOL: &str = r#"from sql import sqlite, SqlError

database Store on sqlite(":memory:") {
    table Item {
        name: String unique
        stock: Int
    }
}

fun add(n: Int) -> Item ! SqlError {
    Item.create("item {n}", n % 7)
}

fun stock_of(id: Int) -> Int ! SqlError {
    Item.get(Item.id == id)!.stock
}

fun level(n: Int) -> Int ! SqlError {
    Item.filter(Item.stock == n).count()
}

fun taken(n: Int) -> String {
    match Item.create("item {n}", 0) {
        Failure(_) => "taken"
        _ => "added"
    }
}

fun run() -> Unit ! SqlError {
    added = (1..=300).to_list().map(add).all_or_failure()!
    print(added.length())
    stocks = (1..=300).to_list().map(stock_of).all_or_failure()!
    print(stocks.sum())
    levels = (0..7).to_list().map(level).all_or_failure()!
    print(levels.sum())
    Item.filter(Item.stock == 0).delete()!
    print(Item.count()!)
    print(taken(1))
    print(taken(2))
    print(taken(1000))
    print(atomic { Item.count()! })
    atomic {
        Item.create("item 2000", 3)!
        Item.filter(Item.stock == 3).count()!
    }
    print(Item.filter(Item.stock == 3).count()!)
}

run()!
"#;
    let work = work("memory");
    let program = build(&work, "pool", POOL);
    for threads in [1, 4] {
        for _ in 0..5 {
            let output = run(&work, &program, threads);
            assert!(
                output.status.success(),
                "{threads} threads: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "300\n903\n300\n258\ntaken\ntaken\nadded\n259\n44\n",
                "{threads} threads"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// Each connection keeps the statements it prepared, up to 64: more than
/// that run in turn, each still gives its own result, and a statement that
/// failed runs again as well.
#[test]
fn sqlite_prepared_statements_are_kept() {
    let mut queries = String::new();
    for k in 0..80 {
        queries.push_str(&format!(
            "        for row in Store.query(\"SELECT count(*) + {k} AS n FROM item\")! {{\n            print(row.n)\n        }}\n"
        ));
    }
    let source = format!(
        r#"from sql import sqlite, SqlError

database Store on sqlite("kept.db") {{
    table Item {{
        name: String unique
    }}
}}

fun print_all() -> Unit ! SqlError {{
    for round in 0..3 {{
{queries}    }}
}}

fun again() -> String {{
    match Item.create("a") {{
        Failure(_) => "taken"
        _ => "added"
    }}
}}

fun run() -> Unit ! SqlError {{
    Item.create("a")!
    Item.create("b")!
    print_all()!
    print(again())
    print(again())
    Item.create("c")!
    print(Item.count()!)
    print_all()!
}}

run()!
"#
    );
    let work = work("kept");
    let program = build(&work, "kept", &source);
    // 80 statements, 3 rounds, each printing the rows plus its number.
    let expected = |rows: i64| {
        let mut lines = String::new();
        for _ in 0..3 {
            for k in 0..80 {
                lines.push_str(&format!("{}\n", rows + k));
            }
        }
        lines
    };
    for threads in [1, 4] {
        let _ = std::fs::remove_file(work.join("kept.db"));
        let output = run(&work, &program, threads);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{}taken\ntaken\n3\n{}", expected(2), expected(3))
        );
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// One program for either kind of database, chosen by `connect(URL)` when it
/// runs: the compiler writes each statement for every backend, and the
/// program picks its database's (spec item 136).
const EITHER: &str = r#"from sql import connect, SqlError
from system import environment

database Library on connect(environment("EITHER_DATABASE") ?? "sqlite::memory:") {
    table Book {
        title: String
        copies: Int
    }
}

fun title(book: Book) -> String {
    book.title
}

fun titles(books: List<Book>) -> String {
    books.map(title).join(", ")
}

fun run() -> Unit ! SqlError {
    Book.create("Django unchained", 3)!
    Book.create("École des femmes", 1)!
    Book.create("Dune", 0)!
    Book.create("Emma", 2)!
    print(titles(Book.filter(Book.title.icontains("DJAN")).all()!))
    print(titles(Book.filter(Book.title.istarts_with("éc")).all()!))
    print(titles(Book.exclude(Book.title.icontains("u")).order_by(Book.title).all()!))
    print(titles(Book.order_by(Book.title).skip(1).all()!))
    print(titles(Book.order_by(Book.copies.descending()).skip(1).limit(2).all()!))
    print(Book.filter(Book.copies > 0).update(copies = Book.copies - 1)!)
    print(titles(Book.filter(Book.copies == 0).order_by(Book.title).all()!))
    print(Book.filter(Book.title.iends_with("MA")).delete()!)
    print(Book.count()!)
}

run()!
"#;

const EITHER_OUTPUT: &str = "Django unchained\nÉcole des femmes\nEmma, École des femmes\nDune, Emma, École des femmes\nEmma, École des femmes\n3\nDune, École des femmes\n1\n3\n";

/// Whether the built program holds `text`.
fn holds(program: &Path, text: &str) -> bool {
    let bytes = std::fs::read(program).expect("the built program");
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

#[test]
fn statements_are_written_per_backend() {
    let work = work("backends");
    let either = build(&work, "either", EITHER);
    // Ignoring case is `ILIKE` on Postgres and `lower(...) LIKE lower(...)`
    // on SQLite: a program for either holds both.
    assert!(holds(&either, " ILIKE ? ESCAPE"));
    assert!(holds(&either, "lower(\"title\") LIKE lower(?)"));
    let output = run(&work, &either, 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        EITHER_OUTPUT,
        "on SQLite; errors:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A database fixed to one kind gets only that kind's text.
    let sqlite_only = build(
        &work,
        "sqlite_only",
        &EITHER
            .replace(
                "connect(environment(\"EITHER_DATABASE\") ?? \"sqlite::memory:\")",
                "sqlite(\":memory:\")",
            )
            .replace("import connect,", "import sqlite,"),
    );
    assert!(!holds(&sqlite_only, " ILIKE ? ESCAPE"));
    assert!(holds(&sqlite_only, "lower(\"title\") LIKE lower(?)"));
    let output = run(&work, &sqlite_only, 1);
    assert_eq!(String::from_utf8_lossy(&output.stdout), EITHER_OUTPUT);
    let postgres_only = build(
        &work,
        "postgres_only",
        &EITHER
            .replace(
                "connect(environment(\"EITHER_DATABASE\") ?? \"sqlite::memory:\")",
                "postgres(environment(\"EITHER_DATABASE\") ?? \"\")",
            )
            .replace("import connect,", "import postgres,"),
    );
    assert!(holds(&postgres_only, " ILIKE ? ESCAPE"));
    assert!(!holds(&postgres_only, "lower(\"title\") LIKE lower(?)"));

    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped on Postgres: set DESTRIER_POSTGRES_URL to test it");
        let _ = std::fs::remove_dir_all(&work);
        return;
    };
    let _database = postgres_lock();
    for program in [&either, &postgres_only] {
        // Each run starts from an empty table.
        let clear = build(
            &work,
            "clear",
            &format!(
                "from sql import postgres, SqlError\n\ndatabase Reset on postgres({url:?}) {{\n}}\n\n\
                 fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n}}\n\nrun()!\n"
            ),
        );
        let cleared = run(&work, &clear, 1);
        assert!(cleared.status.success());
        let output = Command::new(program)
            .current_dir(&work)
            .env("EITHER_DATABASE", &url)
            .output()
            .expect("the program runs");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            EITHER_OUTPUT,
            "{} on Postgres; errors:\n{}",
            program.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// Queries whose indexes the compiler derives (spec item 158).
const INDEXED: &str = r#"from sql import connect, SqlError
from system import environment

database Board on connect(environment("INDEX_DATABASE") ?? "sqlite:board.db") {
    table Team {
        name: String unique
    }
    table Task {
        team: Team on delete cascade
        status: String
        created: Int
        title: String
        code: String (index)
        due: Int?
    }
}

fun run() -> Unit ! SqlError {
    // Rows of an earlier run go first; the indexes stay.
    Team.filter(Team.id > 0).delete()!
    team = Team.create("core")!
    Task.create(team.id, "open", 1, "first", "a", 4)!
    Task.create(team.id, "done", 2, "second", "b", none)!
    Task.create(team.id, "late", 3, "third", "c", 9)!
    open = Task.filter(Task.team == team && Task.status == "open").order_by(Task.created).all()!
    // Served by the index above: it starts with `status` and `team_id`.
    print(Task.filter(Task.status == "done" && Task.team == team).count()!)
    print(Task.filter(Task.title.contains("e") || Task.created > 1).count()!)
    first = Task.filter(Task.created < 5).order_by(Task.title).limit(1).all()!
    print(first.map(title_of).join(""))
    print(Team.get(Team.name == "core")!.name)
    print(open.length())
    // The function's order and the caller's filter make one index, in the
    // directions of the order.
    latest = tasks_in_order().filter(Task.title == "second").limit(1).all()!
    print(latest.map(title_of).join(""))
    // A column that may be none: none first going up and last going down,
    // on every database, read from one index both ways.
    up = Task.filter(Task.team == team).order_by(Task.due, Task.title.descending()).all()!
    print(up.map(title_of).join(" "))
    down = Task.filter(Task.team == team).order_by(Task.due.descending(), Task.title).all()!
    print(down.map(title_of).join(" "))
}

fun title_of(task: Task) -> String {
    task.title
}

fun tasks_in_order() -> Task.Query {
    Task.order_by(Task.status, Task.created.descending())
}

run()!
"#;

const INDEXED_OUTPUT: &str =
    "1\n2\nfirst\ncore\n1\nsecond\nsecond first third\nthird first second\n";

/// The `CREATE INDEX` statements a run of `program` sent to `url`.
fn indexes_made(work: &Path, program: &Path, url: &str) -> Vec<String> {
    let output = Command::new(program)
        .current_dir(work)
        .env("INDEX_DATABASE", url)
        .env("DESTRIER_SQL_LOG", "1")
        .output()
        .expect("the program runs");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        INDEXED_OUTPUT,
        "on {url}; errors:\n{errors}"
    );
    assert!(!errors.contains("cannot create the index"), "{errors}");
    let mut made: Vec<String> = errors
        .lines()
        .filter_map(|line| {
            let start = line.find("CREATE INDEX")?;
            Some(line[start..].to_string())
        })
        .collect();
    made.sort();
    made
}

/// Checks the indexes `INDEXED` makes on an empty database at `url`.
fn indexes_checked(work: &Path, kind: &str, url: &str) {
    let program = build(work, "indexed", INDEXED);
    let made = indexes_made(work, &program, url);
    let names: Vec<&str> = made
        .iter()
        .filter_map(|statement| statement.split('"').nth(1))
        .collect();
    // Equality columns, then the order: the reference column and the
    // `status`-and-`team` count are served by that index too. An order
    // comes before a range (`title`, not `created`); `||` with a text
    // match makes none; `Team.name` is unique already, and `id > 0` reads
    // the key. `tasks_in_order()` narrowed by its caller is one query, its
    // order kept with its directions; that index serves `order_by(title)`
    // too.
    assert_eq!(
        names,
        [
            "dst_task_code",
            "dst_task_team_id_due_title_desc",
            "dst_task_team_id_status_created",
            "dst_task_title_status_created_desc",
        ],
        "on {kind}: {made:?}"
    );
    assert!(
        made.iter()
            .any(|statement| statement.contains("\"created\" DESC)")),
        "a descending column on {kind}: {made:?}"
    );
    // Postgres puts NULL last going up unless told: the index says where,
    // as the order does, so that it is read with no sort after it.
    let nullable = if kind == "postgres" {
        "\"due\" NULLS FIRST, \"title\" DESC)"
    } else if kind.starts_with('m') {
        "\"due\", \"title\"(191) DESC)"
    } else {
        "\"due\", \"title\" DESC)"
    };
    assert!(
        made.iter().any(|statement| statement.contains(nullable)),
        "a column that may be none on {kind}: {made:?}"
    );
    if kind.starts_with('m') {
        assert!(
            made.iter()
                .any(|statement| statement.contains("\"code\"(191)")),
            "a TEXT column is indexed by its start on {kind}: {made:?}"
        );
    }
    // Indexes are made once: the next run finds them.
    assert!(
        indexes_made(work, &program, url).is_empty(),
        "made again on {kind}"
    );
}

#[test]
fn indexes_are_derived_from_queries() {
    let work = work("indexes");
    indexes_checked(&work, "sqlite", "sqlite:board.db");
    // MySQL and MariaDB are checked by their own tests, which empty their
    // databases.
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped: set DESTRIER_POSTGRES_URL to test Postgres");
        return;
    };
    let _database = postgres_lock();
    let clear = build(
        &work,
        "clear",
        &format!(
            "from sql import postgres, SqlError\n\ndatabase Reset on postgres({url:?}) {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    assert!(
        run(&work, &clear, 1).status.success(),
        "Postgres is emptied"
    );
    indexes_checked(&work, "postgres", &url);
    assert!(
        run(&work, &clear, 1).status.success(),
        "Postgres is emptied"
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// The statements each case of `run/sql_batches.dst` runs after reading
/// the orders: what rows of one query read together costs, whatever reaches
/// the row (a loop, a helper, `map`, recursion). The loop that writes
/// (case 11) reads per row, by design.
const BATCH_STATEMENTS: [(&str, usize); 12] = [
    ("1", 1),
    ("2", 1),
    ("3", 1),
    ("4", 2),
    ("5", 2),
    ("6", 2),
    ("7", 1),
    ("8", 1),
    ("9", 1),
    ("10", 0),
    ("11", 54),
    ("12", 1),
];

/// Counts the statements of each batch case on the database at `url`,
/// emptied by `clear` before each run.
fn batches_counted(work: &Path, program: &Path, url: &str, clear: &dyn Fn()) {
    for (scenario, expected) in BATCH_STATEMENTS {
        clear();
        let output = Command::new(program)
            .current_dir(work)
            .env("BATCH_DATABASE", url)
            .env("CASE", scenario)
            .env("DESTRIER_SQL_LOG", "1")
            .env("DESTRIER_CHECK_LEAKS", "1")
            .output()
            .expect("the program runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "case {scenario} on {url}:\n{errors}"
        );
        let statements = errors
            .lines()
            .skip_while(|line| !line.starts_with("=== orders"))
            .filter(|line| line.starts_with("sql "))
            .count();
        assert_eq!(statements, expected, "case {scenario} on {url}:\n{errors}");
    }
}

/// The rows a `map` reaches from several threads are still read once: the
/// thread that reads for them neither shares that work nor takes up other
/// rows meanwhile. Run many times, since it depends on which thread is first
/// (one run in ten read rows twice, and some waited 30 s, before it held).
#[test]
fn rows_read_together_are_read_once_on_many_threads() {
    let work = work("batches-threads");
    let (source, _) = case("sql_batches");
    let program = build(&work, "batches", &source);
    for run in 0..60 {
        let output = Command::new(&program)
            .current_dir(&work)
            .env("BATCH_DATABASE", "sqlite::memory:")
            .env("CASE", "8")
            .env("DESTRIER_THREADS", "8")
            .env("DESTRIER_SQL_LOG", "1")
            .output()
            .expect("the program runs");
        let errors = String::from_utf8_lossy(&output.stderr);
        let statements = errors
            .lines()
            .skip_while(|line| !line.starts_with("=== orders"))
            .filter(|line| line.starts_with("sql "))
            .count();
        assert_eq!(statements, 1, "run {run}:\n{errors}");
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// A total asked for in a loop over rows, or over plain values, is read for
/// all of them with one statement that groups the rows, and the rows a loop
/// adds go together: `sql_totals.dst` and `sql_insert_loops.dst` would each
/// send one statement per turn otherwise.
#[test]
fn totals_and_inserts_of_a_loop_are_one_statement() {
    let work = work("loops");
    let statements = |name: &str| {
        let (source, _) = case(name);
        let program = build(&work, name, &source);
        let output = Command::new(&program)
            .current_dir(&work)
            .env("DESTRIER_SQL_LOG", "1")
            .env("DESTRIER_CHECK_LEAKS", "1")
            .output()
            .expect("the program runs");
        let errors = String::from_utf8_lossy(&output.stderr).to_string();
        assert!(output.status.success(), "{name}:\n{errors}");
        errors
    };
    let totals = statements("sql_totals");
    // Each product's total and count: one statement each for them all.
    let grouped = totals
        .lines()
        .filter(|line| line.contains("\"product\" AS \"k\""))
        .count();
    assert_eq!(grouped, 2, "{totals}");
    let inserts = statements("sql_insert_loops");
    let tags = inserts
        .lines()
        .filter(|line| line.contains("INSERT INTO \"tag\""))
        .count();
    // 2500 rows by the thousand, then three on their own.
    assert_eq!(tags, 6, "{inserts}");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn rows_read_together_load_together() {
    let work = work("batches");
    let (source, _) = case("sql_batches");
    let program = build(&work, "batches", &source);
    batches_counted(&work, &program, "sqlite::memory:", &|| {});
    // MySQL and MariaDB are counted by their own tests, which empty their
    // databases.
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped: set DESTRIER_POSTGRES_URL to test Postgres");
        return;
    };
    let _database = postgres_lock();
    batches_counted(&work, &program, &url, &|| postgres_clear(&work, &url));
    postgres_clear(&work, &url);
    let _ = std::fs::remove_dir_all(&work);
}

/// Only a table some query reads for many rows at once gets the code that
/// does it (issue #161): `sql_batches.dst` reads orders and users that way,
/// not companies or tags, whose `all()` and `count()` read their rows
/// directly.
#[test]
fn only_tables_read_in_batches_get_the_grouping_code() {
    let file = cases().join("sql_batches.dst");
    let output = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("llvm")
        .arg(&file)
        .output()
        .expect("the dst binary runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let code = String::from_utf8_lossy(&output.stdout);
    let grouped = |table: &str| {
        let name = format!("@\"{table}.Query.grouped#\"");
        code.lines()
            .any(|line| line.starts_with("define") && line.contains(&name))
    };
    for table in ["Order", "User"] {
        assert!(grouped(table), "{table} rows are read in batches");
    }
    for table in ["Company", "Tag"] {
        assert!(!grouped(table), "{table} has grouping code it never runs");
    }
}

/// A vector index the program keeps (SQLite, MongoDB, Redis) takes in the
/// rows another program writes: a search after them finds them.
fn vector_index_follows_other_programs(kind: &str, location: &str, reset: Option<&str>) {
    let work = work(&format!("{kind}-vector-others"));
    let import = if kind == "redis" {
        "from redis import redis\nfrom sql import SqlError".to_string()
    } else {
        format!("from sql import {kind}, SqlError")
    };
    let declaration = format!(
        "{import}\nfrom time import Duration, sleep\n\n\
         database Library on {location} {{\n    table Doc {{\n        title: String\n        \
         embedding: Vector(3) (index)\n    }}\n}}\n\n\
         fun title(doc: Doc) -> String {{\n    doc.title\n}}\n\n\
         fun nearest() -> String ! SqlError {{\n    \
         Doc.order_by(Doc.embedding.distance([0.0, 0.0, 1.0])).limit(1).all()!.map(title).join(\"\")\n}}\n\n"
    );
    let searcher = build(
        &work,
        "searcher",
        &format!(
            "{declaration}fun run() -> Unit ! SqlError {{\n    \
             Doc.create(\"x\", [1.0, 0.0, 0.0])!\n    Doc.create(\"y\", [0.0, 1.0, 0.5])!\n    \
             print(nearest()!)\n    eprint(\"searched\")\n    \
             sleep(Duration.of_milliseconds(5000))\n    \
             print(nearest()!)\n}}\n\nrun()!\n"
        ),
    );
    let writer = build(
        &work,
        "writer",
        &format!(
            "{declaration}fun run() -> Unit ! SqlError {{\n    \
             Doc.create(\"z\", [0.0, 0.1, 1.0])!\n}}\n\nrun()!\n"
        ),
    );
    if let Some(reset) = reset {
        let reset = build(&work, "reset", reset);
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut started = Command::new(&searcher)
        .current_dir(&work)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the searcher runs");
    // The other program writes once the searcher says that it has made
    // its first search (on its error output, which is not held back when
    // piped), not after a fixed wait: a slow machine may take longer than
    // that to connect. The searcher sleeps meanwhile.
    use std::io::{BufRead, Read};
    let mut said = std::io::BufReader::new(started.stderr.take().expect("its error output"));
    let mut first = String::new();
    said.read_line(&mut first).expect("the first search");
    assert_eq!(first.trim(), "searched", "on {kind}");
    let written = run(&work, &writer, 1);
    assert!(
        written.status.success(),
        "the writer on {kind}:\n{}",
        String::from_utf8_lossy(&written.stderr)
    );
    let mut problems = String::new();
    let _ = said.read_to_string(&mut problems);
    let output = started.wait_with_output().expect("the searcher ends");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).replace('\r', ""),
        "y\nz\n",
        "on {kind}:\n{problems}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn sqlite_vector_index_follows_other_programs() {
    vector_index_follows_other_programs("sqlite", "sqlite(\"library.db\")", None);
}

#[test]
fn mongo_vector_index_follows_other_programs() {
    let Ok(url) = std::env::var("DESTRIER_MONGO_URL") else {
        eprintln!("skipped: set DESTRIER_MONGO_URL to test MongoDB");
        return;
    };
    // A database of its own: `mongo()` drops the one the URL names while
    // this test runs.
    let (address, options) = url.split_once('?').unwrap_or((&url, ""));
    let host_end = address.find("://").map_or(0, |at| at + 3);
    let host = match address[host_end..].find('/') {
        Some(slash) => &address[..host_end + slash],
        None => address,
    };
    let url = if options.is_empty() {
        format!("{host}/dt_vector_others")
    } else {
        format!("{host}/dt_vector_others?{options}")
    };
    let location = format!("mongo({url:?})");
    let reset = format!(
        "from sql import mongo, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
         fun run() -> Unit ! SqlError {{\n    Reset.command(\"\\{{\\\"dropDatabase\\\": 1}}\")!\n}}\n\nrun()!\n"
    );
    vector_index_follows_other_programs("mongo", &location, Some(&reset));
}

#[test]
fn redis_vector_index_follows_other_programs() {
    let Ok(url) = std::env::var("DESTRIER_REDIS_URL") else {
        eprintln!("skipped: set DESTRIER_REDIS_URL to test tables on Redis");
        return;
    };
    let _turn = redis_lock();
    let location = format!("redis({url:?})");
    let reset = format!(
        "from redis import redis, RedisError\n\ndatabase Reset on {location} {{\n}}\n\n\
         fun run() -> Unit ! RedisError {{\n    Reset.run([\"FLUSHDB\"])!\n}}\n\nrun()!\n"
    );
    vector_index_follows_other_programs("redis", &location, Some(&reset));
}

/// A vector index the program keeps (SQLite, MongoDB, Redis) is built when
/// the program starts, in the background: a search made once it is built
/// uses it, though no search came before.
fn vector_index_built_at_launch(kind: &str, location: &str, reset: Option<&str>) {
    let work = work(&format!("{kind}-vector-launch"));
    let import = if kind == "redis" {
        "from redis import redis\nfrom sql import SqlError".to_string()
    } else {
        format!("from sql import {kind}, SqlError")
    };
    let declaration = format!(
        "{import}\nfrom time import Duration, sleep\n\n\
         database Library on {location} {{\n    table Doc {{\n        title: String\n        \
         embedding: Vector(3) (index)\n    }}\n}}\n\n\
         fun title(doc: Doc) -> String {{\n    doc.title\n}}\n\n"
    );
    let filler = build(
        &work,
        "filler",
        &format!(
            "{declaration}fun one(index: Int) -> Int ! SqlError {{\n    \
             x = index.to_float()\n    Doc.create(\"doc {{index}}\", [x, 1.0, 0.5])!.id\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    \
             print((0..200).to_list().map(one).all_or_failure()!.length())\n}}\n\nrun()!\n"
        ),
    );
    let searcher = build(
        &work,
        "searcher",
        &format!(
            "{declaration}fun run() -> Unit ! SqlError {{\n    \
             sleep(Duration.of_milliseconds(1500))\n    \
             print(Doc.order_by(Doc.embedding.distance([7.0, 1.0, 0.5])).limit(1).all()!.map(title).join(\",\"))\n}}\n\nrun()!\n"
        ),
    );
    if let Some(reset) = reset {
        let reset = build(&work, "reset", reset);
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "cannot empty the database:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let filled = run(&work, &filler, 1);
    assert_eq!(
        String::from_utf8_lossy(&filled.stdout),
        "200\n",
        "the filler on {kind}:\n{}",
        String::from_utf8_lossy(&filled.stderr)
    );
    let output = Command::new(&searcher)
        .current_dir(&work)
        .env("DESTRIER_SQL_LOG", "1")
        .output()
        .expect("the searcher runs");
    let log = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "doc 7\n",
        "on {kind}:\n{log}"
    );
    let built = log
        .find("built the vector index of doc.embedding (200 rows)")
        .unwrap_or_else(|| panic!("on {kind}, the index is not built at launch:\n{log}"));
    let used = log
        .find("the vector index of doc.embedding proposes")
        .unwrap_or_else(|| panic!("on {kind}, the search does not use the index:\n{log}"));
    assert!(built < used, "on {kind}, built after the search:\n{log}");
    assert!(
        !log.contains("is not used"),
        "on {kind}, the search reads every row:\n{log}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn sqlite_vector_index_is_built_at_launch() {
    vector_index_built_at_launch("sqlite", "sqlite(\"library.db\")", None);
}

#[test]
fn mongo_vector_index_is_built_at_launch() {
    let Ok(url) = std::env::var("DESTRIER_MONGO_URL") else {
        eprintln!("skipped: set DESTRIER_MONGO_URL to test MongoDB");
        return;
    };
    // A database of its own, as above.
    let (address, options) = url.split_once('?').unwrap_or((&url, ""));
    let host_end = address.find("://").map_or(0, |at| at + 3);
    let host = match address[host_end..].find('/') {
        Some(slash) => &address[..host_end + slash],
        None => address,
    };
    let url = if options.is_empty() {
        format!("{host}/dt_vector_launch")
    } else {
        format!("{host}/dt_vector_launch?{options}")
    };
    let location = format!("mongo({url:?})");
    let reset = format!(
        "from sql import mongo, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
         fun run() -> Unit ! SqlError {{\n    Reset.command(\"\\{{\\\"dropDatabase\\\": 1}}\")!\n}}\n\nrun()!\n"
    );
    vector_index_built_at_launch("mongo", &location, Some(&reset));
}

#[test]
fn redis_vector_index_is_built_at_launch() {
    let Ok(url) = std::env::var("DESTRIER_REDIS_URL") else {
        eprintln!("skipped: set DESTRIER_REDIS_URL to test tables on Redis");
        return;
    };
    let _turn = redis_lock();
    let location = format!("redis({url:?})");
    let reset = format!(
        "from redis import redis, RedisError\n\ndatabase Reset on {location} {{\n}}\n\n\
         fun run() -> Unit ! RedisError {{\n    Reset.run([\"FLUSHDB\"])!\n}}\n\nrun()!\n"
    );
    vector_index_built_at_launch("redis", &location, Some(&reset));
}

/// A `mongodb+srv://` URL takes one name and no port, and a name with no
/// SRV records fails, saying so (finding real records needs a DNS server
/// of the test's own: checked by hand). Android has no SRV lookup.
#[test]
fn mongo_srv_addresses_are_checked() {
    let work = work("mongo_srv");
    let missing = if std::env::var_os("DESTRIER_RUN_ON_ANDROID").is_some() {
        "mongodb+srv:// URLs are not supported here"
    } else {
        "no SRV records found (_mongodb._tcp.cluster0.destrier.invalid)"
    };
    for (name, url, expected) in [
        (
            "port",
            "mongodb+srv://cluster0.example.com:27017/shop",
            "gives one name and no port",
        ),
        (
            "missing",
            "mongodb+srv://cluster0.destrier.invalid/shop",
            missing,
        ),
    ] {
        let program = build(
            &work,
            name,
            &format!(
                "from sql import mongo, SqlError\n\ndatabase Shop on mongo({url:?}) {{\n    table Item {{\n        name: String\n    }}\n}}\n\n\
                 match Item.all() {{\n    Failure(problem) => print(\"failed: {{problem}}\")\n    _ => print(\"connected\")\n}}\n"
            ),
        );
        let output = run(&work, &program, 1);
        let printed = String::from_utf8_lossy(&output.stdout);
        assert!(
            printed.contains(expected),
            "{url}: expected `{expected}`, got:\n{printed}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// With `readPreference=secondary` in the URL, an atomic block that only
/// reads runs on a secondary, its reads at one snapshot time; with
/// `secondaryPreferred` and no secondary (CI's replica set of one), it runs
/// on the primary.
#[test]
fn mongo_reading_blocks_use_secondaries() {
    let mut urls = Vec::new();
    if let Ok(url) = std::env::var("DESTRIER_MONGO_URL") {
        let base = url.split('?').next().unwrap_or(&url).to_string();
        let base = base
            .rsplit_once('/')
            .map_or(base.clone(), |(start, _)| start.to_string());
        urls.push((
            format!("{base}/destrier_reads?readPreference=secondaryPreferred"),
            false,
        ));
    }
    if let Ok(url) = std::env::var("DESTRIER_MONGO_SECONDARY_URL") {
        urls.push((url, true));
    }
    if urls.is_empty() {
        eprintln!("skipped: set DESTRIER_MONGO_URL or DESTRIER_MONGO_SECONDARY_URL");
        return;
    }
    let work = work("mongo_secondaries");
    for (index, (url, secondary)) in urls.iter().enumerate() {
        let database = format!(
            "from sql import mongo, SqlError\n\ndatabase Notes on mongo({url:?}) {{\n    table Note {{\n        text: String\n        size: Int\n    }}\n}}\n\n"
        );
        let reset = build(
            &work,
            &format!("reset{index}"),
            &format!(
                "from sql import mongo, SqlError\n\ndatabase Reset on mongo({url:?}) {{\n}}\n\n\
                 fun run() -> Unit ! SqlError {{\n    Reset.command(\"\\{{\\\"dropDatabase\\\": 1}}\")!\n}}\n\nrun()!\n"
            ),
        );
        let output = run(&work, &reset, 1);
        assert!(
            output.status.success(),
            "{url}: emptying failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let write = build(
            &work,
            &format!("write{index}"),
            &format!(
                "{database}fun run() -> Unit ! SqlError {{\n    Note.create(\"a\", 1)!\n    Note.create(\"b\", 2)!\n    Note.create(\"c\", 3)!\n}}\n\nrun()!\n"
            ),
        );
        let read = build(
            &work,
            &format!("read{index}"),
            &format!(
                "{database}fun show() -> Unit ! SqlError {{\n    atomic {{\n        notes = Note.order_by(Note.size).all()!\n        big = Note.filter(Note.size > 1).all()!\n        print(\"{{notes.length()}} notes, {{big.length()}} big\")\n    }}\n}}\n\nshow()!\n"
            ),
        );
        let output = run(&work, &write, 1);
        assert!(
            output.status.success(),
            "{url}: writing failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // A secondary catches up with the primary a moment later.
        let mut last = String::new();
        for _ in 0..100 {
            let output = Command::new(&read)
                .current_dir(&work)
                .env("DESTRIER_CHECK_LEAKS", "1")
                .env("DESTRIER_MONGO_LOG", "1")
                .output()
                .expect("the program runs");
            let printed = String::from_utf8_lossy(&output.stdout).to_string();
            let log = String::from_utf8_lossy(&output.stderr).to_string();
            assert!(output.status.success(), "{url}: reading failed:\n{log}");
            assert_eq!(
                log.contains("\"$readPreference\""),
                *secondary,
                "{url}: the block ran on the wrong member:\n{log}"
            );
            if *secondary {
                assert!(
                    log.contains("\"atClusterTime\""),
                    "{url}: no shared snapshot:\n{log}"
                );
                assert!(
                    !log.contains("startTransaction"),
                    "{url}: a transaction:\n{log}"
                );
            }
            last = printed;
            if last.trim() == "3 notes, 2 big" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(last.trim(), "3 notes, 2 big", "{url}");
    }
}
