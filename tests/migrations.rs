//! Tests of migrations: `mur migrations make`, `mur migrate` and `migrate on
//! open`, on SQLite files and, when `MURMUR_POSTGRES_URL` is set, on
//! Postgres (whose database they empty first, like `tests/sql.rs`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A fresh folder for one test.
fn work(name: &str) -> PathBuf {
    let work =
        std::env::temp_dir().join(format!("murmur-migrations-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("migrations/Shop")).expect("a temporary directory");
    work
}

/// `mur arguments...` in `work`, with `input` on standard input.
fn mur(work: &Path, arguments: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mur"))
        .args(arguments)
        .current_dir(work)
        .env("MURMUR_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the mur binary runs");
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(input.as_bytes())
        .expect("input is written");
    child.wait_with_output().expect("mur finishes")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Runs `mur` and requires it to succeed, giving its output.
fn succeeds(work: &Path, arguments: &[&str], input: &str) -> String {
    let output = mur(work, arguments, input);
    assert!(
        output.status.success(),
        "mur {arguments:?} failed:\n{}{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// Runs `mur` and requires it to fail, giving its errors.
fn fails(work: &Path, arguments: &[&str]) -> String {
    let output = mur(work, arguments, "");
    assert!(
        !output.status.success(),
        "mur {arguments:?} should fail:\n{}",
        text(&output.stdout)
    );
    text(&output.stderr)
}

fn write(work: &Path, file: &str, source: &str) {
    std::fs::write(work.join(file), source).expect("the file is written");
}

fn read(work: &Path, file: &str) -> String {
    std::fs::read_to_string(work.join(file)).expect("the file exists")
}

/// The first version of the shop: users with an email and an age, orders.
const FIRST: &str = r#"from sql import LOCATION_FUNCTION, SqlError

database Shop on LOCATION {
    table User {
        name: String
        email: String unique
        age: Int
    }
    table Order {
        user: User on delete cascade
        total: Float
    }
    table Note {
        text: String
    }
    view Big { "SELECT * FROM \"order\" WHERE total > 10" }
    trigger counted after insert on Order { "INSERT INTO note (text) VALUES ('order ' || new.id)" }
}

fun run() -> Unit ! SqlError {
    if User.count()! == 0 {
        ana = User.create("Ana", "ana@example.com", 31)!
        ben = User.create("Ben", "ben@example.com", 17)!
        Order.create(ana.id, 12.5)!
        Order.create(ben.id, 3.0)!
    }
    print("{User.count()!} users, {Note.count()!} notes")
}

run()!
"#;

/// The second: the email renamed to mail, a required full name, the age as
/// a Float, an optional nickname, orders renamed to purchases, notes
/// dropped.
const SECOND: &str = r#"from sql import LOCATION_FUNCTION, SqlError

database Shop on LOCATION {
    table User {
        name: String
        full_name: String
        mail: String unique
        age: Float
        nickname: String?
    }
    table Purchase {
        user: User on delete cascade
        total: Float
    }
    view Big { "SELECT * FROM purchase WHERE total > 10" }
}

fun run() -> Unit ! SqlError {
    for user in User.order_by(User.name).all()! {
        print("{user.name} / {user.full_name} / {user.mail} / {user.age} / {user.nickname ?? "-"}")
    }
    for row in Shop.query("SELECT * FROM \"user\" ORDER BY name")! {
        print("raw {row.name} {row.full_name} {row.age}")
    }
    big = Shop.query("SELECT * FROM big")!
    print("{Purchase.count()!} purchases, {big.length()} big")
}

run()!
"#;

const SECOND_OUTPUT: &str = "\
Ana / Ana Smith / ana@example.com / 31.0 / -
Ben / Ben Smith / ben@example.com / 17.0 / -
raw Ana Ana Smith 31.0
raw Ben Ben Smith 17.0
2 purchases, 1 big
";

/// The answers to `mur migrations make` for SECOND: Order became Purchase,
/// email became mail (the questions about other pairs are answered no).
fn second_answers(questions: &str) -> String {
    questions.to_string()
}

fn program(source: &str, function: &str, location: &str) -> String {
    source
        .replace("LOCATION_FUNCTION", function)
        .replace("LOCATION", location)
}

/// The whole life of the shop's schema on one database.
fn history(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    // No migrations yet: the database is created from the declaration.
    write(work, "app.mur", &program(FIRST, function, location));
    clear();
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "2 users, 2 notes\n"
    );
    assert!(
        succeeds(work, &["migrate", "app.mur"], "").contains("has migrations"),
        "no migrations to apply yet"
    );

    // The first migration, which the database already matches: recorded.
    let made = succeeds(work, &["migrations", "make", "app.mur"], "");
    assert_eq!(made, "Shop: wrote ./migrations/Shop/0001_initial.mur\n");
    let errors = fails(work, &["run", "app.mur"]);
    assert!(errors.contains("no record of its migrations"), "{errors}");
    assert_eq!(
        succeeds(work, &["migrate", "app.mur"], ""),
        "Shop: recorded 0001_initial, which the database already had\nShop: up to date\n"
    );
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "2 users, 2 notes\n"
    );

    // The second version: expand, backfill, contract.
    write(work, "app.mur", &program(SECOND, function, location));
    let errors = fails(work, &["run", "app.mur"]);
    assert!(
        errors.contains("is not the one its migrations in `./migrations/Shop` lead to"),
        "{errors}"
    );
    let made = succeeds(
        work,
        &["migrations", "make", "--name", "second", "app.mur"],
        &second_answers("y\nn\ny\n"),
    );
    assert_eq!(
        made,
        "Shop: wrote ./migrations/Shop/0002_second.mur\n\
         Shop: wrote ./migrations/Shop/0003_second_backfill.mur\n  \
         replace each TODO_ value in it with the value existing rows get\n\
         Shop: wrote ./migrations/Shop/0004_second_contract.mur\n"
    );
    assert_eq!(
        read(work, "migrations/Shop/0002_second.mur"),
        "// Written by `mur migrations make`.\n\
         // Expand: new columns start optional; the files after this one fill and tighten them.\n\
         \n\
         migration Shop {\n    \
         drop view Big\n    \
         drop trigger counted\n    \
         rename table Order to Purchase\n    \
         add User.full_name: String? after name\n    \
         rename User.email to mail\n    \
         add User.age_new: Float? after age\n    \
         add User.nickname: String?\n\
         }\n"
    );
    let backfill = read(work, "migrations/Shop/0003_second_backfill.mur");
    assert!(
        backfill
            .contains("User.filter(User.full_name == none).update(full_name = TODO_full_name)!"),
        "{backfill}"
    );
    assert!(
        backfill.contains("row.with(age_new = row.age.to_float()).save()!"),
        "{backfill}"
    );
    assert_eq!(
        read(work, "migrations/Shop/0004_second_contract.mur"),
        "// Written by `mur migrations make`.\n\
         // Contract: makes the new columns required and drops what is no longer declared.\n\
         \n\
         migration Shop {\n    \
         change User.full_name: String\n    \
         destructive drop User.age\n    \
         rename User.age_new to age\n    \
         change User.age: Float\n    \
         destructive drop table Note\n    \
         create view Big { \"SELECT * FROM purchase WHERE total > 10\" }\n\
         }\n"
    );
    // What the generator writes is already in the formatter's style.
    assert_eq!(
        succeeds(work, &["format", "--check", "migrations"], ""),
        "",
        "the generated migrations are formatted"
    );
    // A TODO_ value stops `mur migrate` before it touches the database.
    let errors = fails(work, &["migrate", "app.mur"]);
    assert!(errors.contains("unknown name `TODO_full_name`"), "{errors}");
    write(
        work,
        "migrations/Shop/0003_second_backfill.mur",
        &backfill.replace("TODO_full_name", "User.name + \" Smith\""),
    );
    // Until it is migrated, the database fails the new program.
    let errors = fails(work, &["run", "app.mur"]);
    assert!(
        errors.contains(
            "Shop: the database has migrations to apply: 0002_second, 0003_second_backfill, \
             0004_second_contract; run `mur migrate`"
        ),
        "{errors}"
    );
    assert_eq!(
        succeeds(work, &["migrate", "app.mur"], ""),
        "Shop: applied 0002_second\nShop: applied 0003_second_backfill\n\
         Shop: applied 0004_second_contract\n"
    );
    assert_eq!(succeeds(work, &["run", "app.mur"], ""), SECOND_OUTPUT);
    assert_eq!(
        succeeds(work, &["migrate", "app.mur"], ""),
        "Shop: up to date\n"
    );
    assert_eq!(
        succeeds(work, &["migrations", "make", "app.mur"], ""),
        "Shop: no changes\n"
    );

    // A program from before those migrations is refused.
    std::fs::create_dir_all(work.join("old/migrations/Shop")).expect("a folder");
    std::fs::copy(
        work.join("migrations/Shop/0001_initial.mur"),
        work.join("old/migrations/Shop/0001_initial.mur"),
    )
    .expect("copied");
    // Run from its own folder, it names the same database.
    let shared = location.replace("\"shop.db\"", "\"../shop.db\"");
    write(work, "old/old.mur", &program(FIRST, function, &shared));
    let errors = fails(&work.join("old"), &["run", "old.mur"]);
    assert!(
        errors.contains("has had the migration 0002_second, which this program does not have"),
        "{errors}"
    );
}

/// A migration whose `data` block fails leaves the database as it was.
fn failing_migration(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    let declaration = |columns: &str| {
        program(
            &format!(
                "from sql import LOCATION_FUNCTION, SqlError\n\n\
                 database Shop on LOCATION {{\n    table User {{\n        name: String\n{columns}    }}\n}}\n\n\
                 fun run() -> Unit ! SqlError {{\n    print(User.count()!)\n}}\n\nrun()!\n"
            ),
            function,
            location,
        )
    };
    clear();
    write(work, "app.mur", &declaration(""));
    write(
        work,
        "migrations/Shop/0001_initial.mur",
        "migration Shop {\n    create table User {\n        name: String\n    }\n    data {\n        \
         User.create(\"Ana\")!\n    }\n}\n",
    );
    assert_eq!(
        succeeds(work, &["migrate", "app.mur"], ""),
        "Shop: applied 0001_initial\n"
    );
    write(work, "app.mur", &declaration("        age: Int?\n"));
    write(
        work,
        "migrations/Shop/0002_age.mur",
        "migration Shop {\n    add User.age: Int?\n    data {\n        \
         User.create(\"Ben\", age = 3)!\n        User.get(User.name == \"nobody\")!\n    }\n}\n",
    );
    let errors = fails(work, &["migrate", "app.mur"]);
    assert!(errors.contains("Shop: no user matches"), "{errors}");
    // Neither the column nor Ben: the program from before still runs.
    write(work, "before.mur", &declaration(""));
    std::fs::rename(
        work.join("migrations/Shop/0002_age.mur"),
        work.join("0002_age.mur"),
    )
    .expect("moved");
    assert_eq!(succeeds(work, &["run", "before.mur"], ""), "1\n");
}

/// `migrate on open`: the program applies its migrations itself.
fn on_open(work: &Path, function: &str, location: &str, clear: &dyn Fn(), kept: bool) {
    clear();
    let source = program(
        "from sql import LOCATION_FUNCTION, SqlError\n\n\
         database Shop on LOCATION {\n    migrate on open\n    table User {\n        name: String\n        \
         nickname: String?\n    }\n}\n\n\
         fun run() -> Unit ! SqlError {\n    User.create(\"Cy\")!\n    \
         for user in User.order_by(User.name).all()! {\n        print(\"{user.name} {user.nickname ?? \"-\"}\")\n    }\n}\n\n\
         run()!\n",
        function,
        location,
    );
    write(work, "app.mur", &source);
    write(
        work,
        "migrations/Shop/0001_initial.mur",
        "migration Shop {\n    create table User {\n        name: String\n    }\n    data {\n        \
         User.create(\"Ana\")!\n    }\n}\n",
    );
    write(
        work,
        "migrations/Shop/0002_nickname.mur",
        "migration Shop {\n    add User.nickname: String?\n    data {\n        \
         for user in User.all()! {\n            user.with(nickname = \"little \" + user.name).save()!\n        }\n    }\n}\n",
    );
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "Ana little Ana\nCy -\n"
    );
    let again = if kept {
        "Ana little Ana\nCy -\nCy -\n"
    } else {
        "Ana little Ana\nCy -\n"
    };
    assert_eq!(succeeds(work, &["run", "app.mur"], ""), again);
}

/// Date and Instant columns: created, added, filled and turned into text
/// by generated migrations.
fn dates(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    // The database in a file of its own, which the programs import.
    let declare = |columns: &str| {
        write(
            work,
            "shop.mur",
            &program(
                &format!(
                    "from sql import LOCATION_FUNCTION, SqlError\nfrom time import Date, Instant\n\n\
                     database Shop on LOCATION {{\n    table Sale {{\n        name: String\n{columns}    }}\n}}\n"
                ),
                function,
                location,
            ),
        );
    };
    let script = |file: &str, source: &str| {
        write(
            work,
            file,
            &format!("from shop import Sale\nfrom time import Date, Instant\n\n{source}"),
        );
    };
    script(
        "app.mur",
        "for sale in Sale.order_by(Sale.name).all()! {\n    print(\"{sale.name} {sale.day}\")\n}\n",
    );
    declare("        day: Date\n");
    succeeds(work, &["migrations", "make", "shop.mur"], "");
    assert!(read(work, "migrations/Shop/0001_initial.mur").contains("day: Date"));
    succeeds(work, &["migrate", "app.mur"], "");
    script(
        "seed.mur",
        "Sale.create(\"Ana\", Date.of(2024, 2, 29)!)!\n\
         Sale.create(\"Ben\", Date.of(1999, 12, 31)!)!\n",
    );
    succeeds(work, &["run", "seed.mur"], "");
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "Ana 2024-02-29\nBen 1999-12-31\n"
    );

    // A new Instant column: added optional, filled, then required.
    declare("        day: Date\n        seen: Instant\n");
    succeeds(work, &["migrations", "make", "shop.mur"], "");
    let backfill = "migrations/Shop/0003_add_sale_seen_backfill.mur";
    let text = read(work, backfill);
    assert!(text.contains("update(seen = TODO_seen)"), "{text}");
    write(
        work,
        backfill,
        &format!(
            "from time import Instant\n\n{}",
            text.replace("TODO_seen", "Instant.of_unix_seconds(1700000000)")
        ),
    );
    succeeds(work, &["migrate", "app.mur"], "");
    script(
        "check.mur",
        "for sale in Sale.filter(Sale.seen == Instant.of_unix_seconds(1700000000)).all()! {\n    \
         print(\"seen {sale.seen}\")\n}\n",
    );
    assert_eq!(
        succeeds(work, &["run", "check.mur"], ""),
        "seen 2023-11-14T22:13:20Z\nseen 2023-11-14T22:13:20Z\n"
    );

    // A Date column becoming a String is converted row by row.
    declare("        day: String\n        seen: Instant\n");
    succeeds(work, &["migrations", "make", "shop.mur"], "");
    let generated = std::fs::read_dir(work.join("migrations/Shop"))
        .expect("the folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .find(|name| name.starts_with("0006"))
        .expect("a backfill file");
    let text = read(work, &format!("migrations/Shop/{generated}"));
    assert!(text.contains("row.day.to_string()"), "{text}");
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "Ana 2024-02-29\nBen 1999-12-31\n"
    );
}

/// A many-to-many relation: its link table made, kept with its links when
/// the table declaring it is renamed, and dropped.
fn relations(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    let declare = |item: &str, columns: &str, script: &str| {
        write(
            work,
            "app.mur",
            &program(
                &format!(
                    "from sql import LOCATION_FUNCTION, SqlError\n\n\
                     database Shop on LOCATION {{\n    table Tag {{\n        name: String\n    }}\n    \
                     table {item} {{\n        name: String\n{columns}    }}\n}}\n\n{script}"
                ),
                function,
                location,
            ),
        );
    };
    declare("Item", "", "print(Item.count()!)\n");
    succeeds(work, &["migrations", "make", "app.mur"], "");
    succeeds(work, &["migrate", "app.mur"], "");

    declare(
        "Item",
        "        tags: List<Tag> back items\n",
        "item = Item.create(\"pen\")!\nblue = Tag.create(\"blue\")!\nitem.tags.add(blue)!\n\
         item.tags.add(Tag.create(\"cheap\")!)!\nprint(item.tags.count()!)\nprint(blue.items.count()!)\n",
    );
    succeeds(work, &["migrations", "make", "app.mur"], "");
    let text = read(work, "migrations/Shop/0002_add_item_tags.mur");
    assert!(
        text.contains("add Item.tags: List<Tag> back items"),
        "{text}"
    );
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(succeeds(work, &["run", "app.mur"], ""), "2\n1\n");

    // Renamed: the link table follows, its links kept.
    declare(
        "Product",
        "        tags: List<Tag> back items\n",
        "for product in Product.all()! {\n    \
         print(\"{product.name}: {product.tags.count()!}\")\n}\n\
         print(Product.filter(Product.tags.name == \"cheap\").count()!)\n",
    );
    succeeds(work, &["migrations", "make", "app.mur"], "y\n");
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(succeeds(work, &["run", "app.mur"], ""), "pen: 2\n1\n");

    // Dropped, which throws the links away.
    declare("Product", "", "print(Product.count()!)\n");
    succeeds(work, &["migrations", "make", "app.mur"], "");
    let text = read(work, "migrations/Shop/0004_drop_product_tags.mur");
    assert!(text.contains("destructive drop Product.tags"), "{text}");
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(succeeds(work, &["run", "app.mur"], ""), "1\n");
}

/// Steps that throw data away must say so.
/// Columns becoming translated, a new translated column, a renamed table
/// with a translation table, and a column no longer translated.
fn translated(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    let declare = |languages: &str, table: &str, columns: &str| {
        write(
            work,
            "site.mur",
            &program(
                &format!(
                    "from sql import LOCATION_FUNCTION, SqlError\n\n\
                     database Site on LOCATION {{\n{languages}    table {table} {{\n        slug: String\n{columns}    }}\n}}\n"
                ),
                function,
                location,
            ),
        );
    };
    let script = |file: &str, table: &str, source: &str| {
        write(work, file, &format!("from site import {table}\n\n{source}"));
    };
    declare("", "Post", "        title: String\n");
    succeeds(work, &["migrations", "make", "site.mur"], "");
    script(
        "seed.mur",
        "Post",
        "Post.create(\"a\", \"Hello\")!\nPost.create(\"b\", \"World\")!\n",
    );
    succeeds(work, &["migrate", "seed.mur"], "");
    succeeds(work, &["run", "seed.mur"], "");

    // The title becomes translated: its text is the default language's.
    let languages = "    languages [\"en\", \"fr\"]\n";
    declare(
        languages,
        "Post",
        "        title: Translated<String>\n        summary: Translated<String?>\n",
    );
    succeeds(work, &["migrations", "make", "site.mur"], "");
    let expand = read(work, "migrations/Site/0002_change_post_title_and_more.mur");
    assert!(
        expand.contains("add Post.title_new: Translated<String> after title")
            && expand.contains("add Post.summary: Translated<String?>"),
        "{expand}"
    );
    let backfill = read(
        work,
        "migrations/Site/0003_change_post_title_and_more_backfill.mur",
    );
    assert!(
        backfill.contains("INSERT INTO \\\"post_translation\\\""),
        "{backfill}"
    );
    script(
        "app.mur",
        "Post",
        "first = Post.order_by(Post.slug).first()! ?? panic(\"no post\")\n\
         first.translate(\"fr\", title = \"Bonjour\")!\n\
         for post in Post.order_by(Post.title.in(\"fr\")).all()! {\n    print(\"{post.slug} {post.title.in(\"fr\")} {post.summary.in(\"fr\") ?? \"-\"}\")\n}\n",
    );
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "a Bonjour -\nb World -\n"
    );

    // A renamed table keeps its translations; a new required translated
    // column gets a value for the rows that exist.
    declare(
        languages,
        "Article",
        "        title: Translated<String>\n        body: Translated<String>\n",
    );
    succeeds(work, &["migrations", "make", "site.mur"], "y\nn\n");
    let backfill = "migrations/Site/0006_rename_article_and_more_backfill.mur";
    let text = read(work, backfill);
    assert!(text.contains("CAST({TODO_body} AS TEXT)"), "{text}");
    write(work, backfill, &text.replace("TODO_body", "\"(empty)\""));
    script(
        "app.mur",
        "Article",
        "for post in Article.order_by(Article.slug).all()! {\n    print(\"{post.slug} {post.title.in(\"fr\")} {post.body.in(\"fr\")}\")\n}\n",
    );
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "a Bonjour (empty)\nb World (empty)\n"
    );

    // No longer translated: the default language's text stays.
    declare(
        languages,
        "Article",
        "        title: String\n        body: Translated<String>\n",
    );
    succeeds(work, &["migrations", "make", "site.mur"], "");
    script(
        "app.mur",
        "Article",
        "for post in Article.order_by(Article.slug).all()! {\n    print(\"{post.slug} {post.title}\")\n}\n",
    );
    succeeds(work, &["migrate", "app.mur"], "");
    assert_eq!(
        succeeds(work, &["run", "app.mur"], ""),
        "a Hello\nb World\n"
    );
}

#[test]
fn destructive_steps_are_marked() {
    let work = work("destructive");
    write(
        &work,
        "app.mur",
        "from sql import sqlite, SqlError\n\ndatabase Shop on sqlite(\"shop.db\") {\n    \
         table User {\n        name: String\n    }\n}\n",
    );
    write(
        &work,
        "migrations/Shop/0001_initial.mur",
        "migration Shop {\n    create table User {\n        name: String\n        age: Int\n    }\n}\n",
    );
    write(
        &work,
        "migrations/Shop/0002_drop.mur",
        "migration Shop {\n    drop User.age\n}\n",
    );
    let errors = fails(&work, &["check", "app.mur"]);
    assert!(errors.contains("this step throws data away"), "{errors}");
    write(
        &work,
        "migrations/Shop/0002_drop.mur",
        "migration Shop {\n    destructive drop User.age\n}\n",
    );
    succeeds(&work, &["check", "app.mur"], "");
    write(
        &work,
        "migrations/Shop/0003_more.mur",
        "migration Shop {\n    destructive add User.age: Int?\n}\n",
    );
    let errors = fails(&work, &["check", "app.mur"]);
    assert!(
        errors.contains("only dropping a table or a column is destructive"),
        "{errors}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn sqlite() {
    let work = work("sqlite");
    let clear = || {
        for file in ["shop.db", "shop.db-wal", "shop.db-shm", "old/shop.db"] {
            let _ = std::fs::remove_file(work.join(file));
        }
    };
    history(&work, "sqlite", "sqlite(\"shop.db\")", &clear);
    let failing = self::work("sqlite-failing");
    failing_migration(&failing, "sqlite", "sqlite(\"shop.db\")", &|| {
        let _ = std::fs::remove_file(failing.join("shop.db"));
    });
    let open = self::work("sqlite-open");
    on_open(
        &open,
        "sqlite",
        "sqlite(\"shop.db\")",
        &|| {
            let _ = std::fs::remove_file(open.join("shop.db"));
        },
        true,
    );
    let dated = self::work("sqlite-dates");
    dates(&dated, "sqlite", "sqlite(\"shop.db\")", &|| {
        let _ = std::fs::remove_file(dated.join("shop.db"));
    });
    let translations = self::work("sqlite-translated");
    translated(&translations, "sqlite", "sqlite(\"site.db\")", &|| {
        let _ = std::fs::remove_file(translations.join("site.db"));
    });
    let related = self::work("sqlite-relations");
    relations(&related, "sqlite", "sqlite(\"shop.db\")", &|| {
        let _ = std::fs::remove_file(related.join("shop.db"));
    });
    // A database in memory is new each run.
    let memory = self::work("sqlite-memory");
    on_open(&memory, "sqlite", "sqlite(\":memory:\")", &|| {}, false);
    for work in [work, failing, open, memory, dated, translations, related] {
        let _ = std::fs::remove_dir_all(&work);
    }
}

#[test]
fn postgres() {
    let Ok(url) = std::env::var("MURMUR_POSTGRES_URL") else {
        eprintln!("skipped: set MURMUR_POSTGRES_URL to test Postgres");
        return;
    };
    let location = format!("postgres({url:?})");
    let reset_work = work("postgres-reset");
    write(
        &reset_work,
        "reset.mur",
        &format!(
            "from sql import postgres, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        succeeds(&reset_work, &["run", "reset.mur"], "");
    };
    let work = work("postgres");
    history(&work, "postgres", &location, &clear);
    let failing = self::work("postgres-failing");
    failing_migration(&failing, "postgres", &location, &clear);
    let open = self::work("postgres-open");
    on_open(&open, "postgres", &location, &clear, true);
    let dated = self::work("postgres-dates");
    dates(&dated, "postgres", &location, &clear);
    let translations = self::work("postgres-translated");
    translated(&translations, "postgres", &location, &clear);
    let related = self::work("postgres-relations");
    relations(&related, "postgres", &location, &clear);
    clear();
    for work in [
        reset_work,
        work,
        failing,
        open,
        dated,
        translations,
        related,
    ] {
        let _ = std::fs::remove_dir_all(&work);
    }
}
