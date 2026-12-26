//! Tests of migrations: `dst migrations make`, `dst migrate` and `migrate on
//! open`, on SQLite files and, when `DESTRIER_POSTGRES_URL` is set, on
//! Postgres (whose database they empty first, like `tests/sql.rs`), and on
//! Redis with `DESTRIER_REDIS_URL`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A fresh folder for one test.
fn work(name: &str) -> PathBuf {
    let work =
        std::env::temp_dir().join(format!("destrier-migrations-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("migrations/Shop")).expect("a temporary directory");
    work
}

/// `dst arguments...` in `work`, with `input` on standard input.
fn dst(work: &Path, arguments: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(work)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the dst binary runs");
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(input.as_bytes())
        .expect("input is written");
    child.wait_with_output().expect("dst finishes")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Runs `dst` and requires it to succeed, giving its output.
fn succeeds(work: &Path, arguments: &[&str], input: &str) -> String {
    let output = dst(work, arguments, input);
    assert!(
        output.status.success(),
        "dst {arguments:?} failed:\n{}{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// Runs `dst` and requires it to fail, giving its errors.
fn fails(work: &Path, arguments: &[&str]) -> String {
    let output = dst(work, arguments, "");
    assert!(
        !output.status.success(),
        "dst {arguments:?} should fail:\n{}",
        text(&output.stdout)
    );
    text(&output.stderr)
}

/// `dst migrate app.dst`'s output, without the line listing the index the
/// table renamed from `order` keeps on Postgres (SQLite
/// builds the table again, without it): the program makes
/// `dst_purchase_user_id` and lists the old one for dropping (spec item
/// 155).
fn migrated(work: &Path) -> String {
    succeeds(work, &["migrate", "app.dst"], "")
        .lines()
        .filter(|line| {
            !(line.starts_with("Shop: index dst_order_user_id of table purchase is not used")
                && line.contains("DROP INDEX \"dst_order_user_id\""))
        })
        .map(|line| format!("{line}\n"))
        .collect()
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

/// The answers to `dst migrations make` for SECOND: Order became Purchase,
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
    write(work, "app.dst", &program(FIRST, function, location));
    clear();
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "2 users, 2 notes\n"
    );
    assert!(
        migrated(work).contains("has migrations"),
        "no migrations to apply yet"
    );

    // The first migration, which the database already matches: recorded.
    let made = succeeds(work, &["migrations", "make", "app.dst"], "");
    assert_eq!(made, "Shop: wrote ./migrations/Shop/0001_initial.dst\n");
    let errors = fails(work, &["run", "app.dst"]);
    assert!(errors.contains("no record of its migrations"), "{errors}");
    assert_eq!(
        migrated(work),
        "Shop: recorded 0001_initial, which the database already had\nShop: up to date\n"
    );
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "2 users, 2 notes\n"
    );

    // The second version: expand, backfill, contract.
    write(work, "app.dst", &program(SECOND, function, location));
    let errors = fails(work, &["run", "app.dst"]);
    assert!(
        errors.contains("is not the one its migrations in `./migrations/Shop` lead to"),
        "{errors}"
    );
    let made = succeeds(
        work,
        &["migrations", "make", "--name", "second", "app.dst"],
        &second_answers("y\nn\ny\n"),
    );
    assert_eq!(
        made,
        "Shop: wrote ./migrations/Shop/0002_second.dst\n\
         Shop: wrote ./migrations/Shop/0003_second_backfill.dst\n  \
         replace each TODO_ value in it with the value existing rows get\n\
         Shop: wrote ./migrations/Shop/0004_second_contract.dst\n"
    );
    assert_eq!(
        read(work, "migrations/Shop/0002_second.dst"),
        "// Written by `dst migrations make`.\n\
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
    let backfill = read(work, "migrations/Shop/0003_second_backfill.dst");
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
        read(work, "migrations/Shop/0004_second_contract.dst"),
        "// Written by `dst migrations make`.\n\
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
    // A TODO_ value stops `dst migrate` before it touches the database.
    let errors = fails(work, &["migrate", "app.dst"]);
    assert!(errors.contains("unknown name `TODO_full_name`"), "{errors}");
    write(
        work,
        "migrations/Shop/0003_second_backfill.dst",
        &backfill.replace("TODO_full_name", "User.name + \" Smith\""),
    );
    // Until it is migrated, the database fails the new program.
    let errors = fails(work, &["run", "app.dst"]);
    assert!(
        errors.contains(
            "Shop: the database has migrations to apply: 0002_second, 0003_second_backfill, \
             0004_second_contract; run `dst migrate`"
        ),
        "{errors}"
    );
    let applied = migrated(work);
    assert_eq!(
        applied,
        "Shop: applied 0002_second\nShop: applied 0003_second_backfill\n\
         Shop: applied 0004_second_contract\n"
    );
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), SECOND_OUTPUT);
    assert_eq!(migrated(work), "Shop: up to date\n");
    assert_eq!(
        succeeds(work, &["migrations", "make", "app.dst"], ""),
        "Shop: no changes\n"
    );

    // A program from before those migrations is refused.
    std::fs::create_dir_all(work.join("old/migrations/Shop")).expect("a folder");
    std::fs::copy(
        work.join("migrations/Shop/0001_initial.dst"),
        work.join("old/migrations/Shop/0001_initial.dst"),
    )
    .expect("copied");
    // Run from its own folder, it names the same database.
    let shared = location.replace("\"shop.db\"", "\"../shop.db\"");
    write(work, "old/old.dst", &program(FIRST, function, &shared));
    let errors = fails(&work.join("old"), &["run", "old.dst"]);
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
    write(work, "app.dst", &declaration(""));
    write(
        work,
        "migrations/Shop/0001_initial.dst",
        "migration Shop {\n    create table User {\n        name: String\n    }\n    data {\n        \
         User.create(\"Ana\")!\n    }\n}\n",
    );
    assert_eq!(migrated(work), "Shop: applied 0001_initial\n");
    write(work, "app.dst", &declaration("        age: Int?\n"));
    write(
        work,
        "migrations/Shop/0002_age.dst",
        "migration Shop {\n    add User.age: Int?\n    data {\n        \
         User.create(\"Ben\", age = 3)!\n        User.get(User.name == \"nobody\")!\n    }\n}\n",
    );
    let errors = fails(work, &["migrate", "app.dst"]);
    assert!(errors.contains("Shop: no user matches"), "{errors}");
    // Neither the column nor Ben: the program from before still runs.
    write(work, "before.dst", &declaration(""));
    std::fs::rename(
        work.join("migrations/Shop/0002_age.dst"),
        work.join("0002_age.dst"),
    )
    .expect("moved");
    assert_eq!(succeeds(work, &["run", "before.dst"], ""), "1\n");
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
    write(work, "app.dst", &source);
    write(
        work,
        "migrations/Shop/0001_initial.dst",
        "migration Shop {\n    create table User {\n        name: String\n    }\n    data {\n        \
         User.create(\"Ana\")!\n    }\n}\n",
    );
    write(
        work,
        "migrations/Shop/0002_nickname.dst",
        "migration Shop {\n    add User.nickname: String?\n    data {\n        \
         for user in User.all()! {\n            user.with(nickname = \"little \" + user.name).save()!\n        }\n    }\n}\n",
    );
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "Ana little Ana\nCy -\n"
    );
    let again = if kept {
        "Ana little Ana\nCy -\nCy -\n"
    } else {
        "Ana little Ana\nCy -\n"
    };
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), again);
}

/// Date and Instant columns: created, added, filled and turned into text
/// by generated migrations.
fn dates(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    // The database in a file of its own, which the programs import.
    let declare = |columns: &str| {
        write(
            work,
            "shop.dst",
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
        "app.dst",
        "for sale in Sale.order_by(Sale.name).all()! {\n    print(\"{sale.name} {sale.day}\")\n}\n",
    );
    declare("        day: Date\n");
    succeeds(work, &["migrations", "make", "shop.dst"], "");
    assert!(read(work, "migrations/Shop/0001_initial.dst").contains("day: Date"));
    migrated(work);
    script(
        "seed.dst",
        "Sale.create(\"Ana\", Date.of(2024, 2, 29)!)!\n\
         Sale.create(\"Ben\", Date.of(1999, 12, 31)!)!\n",
    );
    succeeds(work, &["run", "seed.dst"], "");
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "Ana 2024-02-29\nBen 1999-12-31\n"
    );

    // A new Instant column: added optional, filled, then required.
    declare("        day: Date\n        seen: Instant\n");
    succeeds(work, &["migrations", "make", "shop.dst"], "");
    let backfill = "migrations/Shop/0003_add_sale_seen_backfill.dst";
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
    migrated(work);
    script(
        "check.dst",
        "for sale in Sale.filter(Sale.seen == Instant.of_unix_seconds(1700000000)).all()! {\n    \
         print(\"seen {sale.seen}\")\n}\n",
    );
    assert_eq!(
        succeeds(work, &["run", "check.dst"], ""),
        "seen 2023-11-14T22:13:20Z\nseen 2023-11-14T22:13:20Z\n"
    );

    // A Date column becoming a String is converted row by row.
    declare("        day: String\n        seen: Instant\n");
    succeeds(work, &["migrations", "make", "shop.dst"], "");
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
    migrated(work);
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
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
            "app.dst",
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
    succeeds(work, &["migrations", "make", "app.dst"], "");
    migrated(work);

    declare(
        "Item",
        "        tags: List<Tag> back items\n",
        "item = Item.create(\"pen\")!\nblue = Tag.create(\"blue\")!\nitem.tags.add(blue)!\n\
         item.tags.add(Tag.create(\"cheap\")!)!\nprint(item.tags.count()!)\nprint(blue.items.count()!)\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let text = read(work, "migrations/Shop/0002_add_item_tags.dst");
    assert!(
        text.contains("add Item.tags: List<Tag> back items"),
        "{text}"
    );
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "2\n1\n");

    // Renamed: the link table follows, its links kept.
    declare(
        "Product",
        "        tags: List<Tag> back items\n",
        "for product in Product.all()! {\n    \
         print(\"{product.name}: {product.tags.count()!}\")\n}\n\
         print(Product.filter(Product.tags.name == \"cheap\").count()!)\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "y\n");
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "pen: 2\n1\n");

    // Dropped, which throws the links away.
    declare("Product", "", "print(Product.count()!)\n");
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let text = read(work, "migrations/Shop/0004_drop_product_tags.dst");
    assert!(text.contains("destructive drop Product.tags"), "{text}");
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "1\n");
}

/// Columns unique together: made with their table, dropped when a column
/// of theirs goes, following a renamed one, and added to a table that has
/// rows.
fn unique_together(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    let declare = |table: &str, script: &str| {
        write(
            work,
            "app.dst",
            &program(
                &format!(
                    "from sql import LOCATION_FUNCTION, SqlError\n\n\
                     database Shop on LOCATION {{\n    table Team {{\n        name: String\n    }}\n    \
                     table Member {{\n{table}    }}\n}}\n\n\
                     fun told(made: Member ! SqlError) {{\n    match made {{\n        \
                     Failure(_) => print(\"refused\")\n        _ => print(\"made\")\n    }}\n}}\n\n{script}"
                ),
                function,
                location,
            ),
        );
    };
    let columns = "        team: Team on delete cascade\n        email: String\n";
    declare(
        &format!("{columns}        unique (team, email)\n"),
        "team = Team.create(\"red\")!\ntold(Member.create(team.id, \"a\"))\n\
         told(Member.create(team.id, \"a\"))\ntold(Member.create(team.id, \"b\"))\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let text = read(work, "migrations/Shop/0001_initial.dst");
    assert!(text.contains("        unique (team, email)\n"), "{text}");
    migrated(work);
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "made\nrefused\nmade\n"
    );

    // A column renamed keeps it.
    declare(
        "        team: Team on delete cascade\n        address: String\n        unique (team, address)\n",
        "team = Team.get(Team.name == \"red\")!\ntold(Member.create(team.id, \"a\"))\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "y\n");
    let text = read(work, "migrations/Shop/0002_rename_member_address.dst");
    assert!(!text.contains("unique"), "{text}");
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "refused\n");

    // Dropped.
    let columns = "        team: Team on delete cascade\n        address: String\n";
    declare(
        columns,
        "team = Team.get(Team.name == \"red\")!\ntold(Member.create(team.id, \"a\"))\n\
         print(Member.filter(Member.address == \"a\").delete()!)\ntold(Member.create(team.id, \"a\"))\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let text = read(work, "migrations/Shop/0003_unique_member.dst");
    assert!(
        text.contains("drop unique Member (team, address)"),
        "{text}"
    );
    migrated(work);
    assert!(succeeds(work, &["run", "app.dst"], "").starts_with("made\n"));

    // Added with a new column, once the rows have a value for it.
    declare(
        &format!("{columns}        year: Int\n        unique (team, address, year)\n"),
        "team = Team.get(Team.name == \"red\")!\ntold(Member.create(team.id, \"a\", 2025))\n\
         told(Member.create(team.id, \"a\", 2026))\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let file = "migrations/Shop/0005_add_member_year_and_more_backfill.dst";
    write(work, file, &read(work, file).replace("TODO_year", "2025"));
    let text = read(
        work,
        "migrations/Shop/0006_add_member_year_and_more_contract.dst",
    );
    assert!(
        text.contains("add unique Member (team, address, year)"),
        "{text}"
    );
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "refused\nmade\n");

    // A column in it cannot be dropped by hand before it is.
    write(
        work,
        "migrations/Shop/0007_year.dst",
        "migration Shop {\n    destructive drop Member.year\n}\n",
    );
    let errors = fails(work, &["check", "app.dst"]);
    assert!(
        errors.contains("drop that first: `drop unique Member (team, address, year)`"),
        "{errors}"
    );
}

/// Tables declared in files of their own, listed by a database in a file
/// of its own: migrations are made from and kept beside that file.
fn table_files(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    std::fs::create_dir_all(work.join("shop")).expect("a folder");
    write(
        work,
        "shop/database.dst",
        &program(
            "from sql import LOCATION_FUNCTION\nfrom .users import User\nfrom .orders import Order\n\n\
             database Shop on LOCATION {\n    table User\n    table Order\n}\n",
            function,
            location,
        ),
    );
    write(
        work,
        "shop/orders.dst",
        "from .users import User\n\n\
         table Order {\n    user: User on delete cascade\n    total: Float\n}\n",
    );
    let users = |columns: &str| {
        write(
            work,
            "shop/users.dst",
            &format!(
                "enum Status {{ Active, Gone }}\n\n\
                 table User {{\n    name: String\n    status: Status = Status.Active\n{columns}}}\n"
            ),
        );
    };
    users("");
    // The script imports the tables only: the database comes with them.
    write(
        work,
        "app.dst",
        "from sql import SqlError\nfrom shop.users import User\nfrom shop.orders import Order\n\n\
         fun run() -> Unit ! SqlError {\n    ada = User.create(\"Ada\")!\n    \
         Order.create(ada.id, 2.5)!\n    \
         print(Order.filter(Order.user.name == \"Ada\").count()!)\n}\n\nrun()!\n",
    );
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let text = read(work, "shop/migrations/Shop/0001_initial.dst");
    assert!(text.contains("create table User"), "{text}");
    assert!(text.contains("create table Order"), "{text}");
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "1\n");

    // A column added in the table's own file.
    users("    email: String = \"\"\n");
    succeeds(work, &["migrations", "make", "app.dst"], "");
    let text = read(work, "shop/migrations/Shop/0002_add_user_email.dst");
    assert!(text.contains("add User.email: String"), "{text}");
    // Not migrated yet: the program refuses the old schema.
    assert!(fails(work, &["run", "app.dst"]).contains("0002_add_user_email"));
    migrated(work);
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "2\n");

    // A `data` block sees the tables, and the enum of the table's file.
    write(
        work,
        "shop/migrations/Shop/0003_retire.dst",
        "migration Shop {\n    data {\n        \
         for user in User.all()! {\n            user.with(status = Status.Gone).save()!\n        }\n        \
         print(\"orders: {Order.count()!}\")\n    }\n}\n",
    );
    assert!(migrated(work).contains("orders: 2"));
}

/// Steps that throw data away must say so.
/// Columns becoming translated, a new translated column, a renamed table
/// with a translation table, and a column no longer translated.
fn translated(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
    clear();
    let declare = |languages: &str, table: &str, columns: &str| {
        write(
            work,
            "site.dst",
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
    succeeds(work, &["migrations", "make", "site.dst"], "");
    script(
        "seed.dst",
        "Post",
        "Post.create(\"a\", \"Hello\")!\nPost.create(\"b\", \"World\")!\n",
    );
    succeeds(work, &["migrate", "seed.dst"], "");
    succeeds(work, &["run", "seed.dst"], "");

    // The title becomes translated: its text is the default language's.
    let languages = "    languages [\"en\", \"fr\"]\n";
    declare(
        languages,
        "Post",
        "        title: Translated<String>\n        summary: Translated<String?>\n",
    );
    succeeds(work, &["migrations", "make", "site.dst"], "");
    let expand = read(work, "migrations/Site/0002_change_post_title_and_more.dst");
    assert!(
        expand.contains("add Post.title_new: Translated<String> after title")
            && expand.contains("add Post.summary: Translated<String?>"),
        "{expand}"
    );
    let backfill = read(
        work,
        "migrations/Site/0003_change_post_title_and_more_backfill.dst",
    );
    assert!(
        backfill.contains("INSERT INTO \\\"post_translation\\\""),
        "{backfill}"
    );
    script(
        "app.dst",
        "Post",
        "first = Post.order_by(Post.slug).first()! ?? panic(\"no post\")\n\
         first.translate(\"fr\", title = \"Bonjour\")!\n\
         for post in Post.order_by(Post.title.in(\"fr\")).all()! {\n    print(\"{post.slug} {post.title.in(\"fr\")} {post.summary.in(\"fr\") ?? \"-\"}\")\n}\n",
    );
    migrated(work);
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "a Bonjour -\nb World -\n"
    );

    // A renamed table keeps its translations; a new required translated
    // column gets a value for the rows that exist.
    declare(
        languages,
        "Article",
        "        title: Translated<String>\n        body: Translated<String>\n",
    );
    succeeds(work, &["migrations", "make", "site.dst"], "y\nn\n");
    let backfill = "migrations/Site/0006_rename_article_and_more_backfill.dst";
    let text = read(work, backfill);
    assert!(
        text.contains("SET \\\"body\\\" = {TODO_body} WHERE"),
        "{text}"
    );
    write(work, backfill, &text.replace("TODO_body", "\"(empty)\""));
    script(
        "app.dst",
        "Article",
        "for post in Article.order_by(Article.slug).all()! {\n    print(\"{post.slug} {post.title.in(\"fr\")} {post.body.in(\"fr\")}\")\n}\n",
    );
    migrated(work);
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "a Bonjour (empty)\nb World (empty)\n"
    );

    // No longer translated: the default language's text stays.
    declare(
        languages,
        "Article",
        "        title: String\n        body: Translated<String>\n",
    );
    succeeds(work, &["migrations", "make", "site.dst"], "");
    script(
        "app.dst",
        "Article",
        "for post in Article.order_by(Article.slug).all()! {\n    print(\"{post.slug} {post.title}\")\n}\n",
    );
    migrated(work);
    assert_eq!(
        succeeds(work, &["run", "app.dst"], ""),
        "a Hello\nb World\n"
    );
}

#[test]
fn destructive_steps_are_marked() {
    let work = work("destructive");
    write(
        &work,
        "app.dst",
        "from sql import sqlite, SqlError\n\ndatabase Shop on sqlite(\"shop.db\") {\n    \
         table User {\n        name: String\n    }\n}\n",
    );
    write(
        &work,
        "migrations/Shop/0001_initial.dst",
        "migration Shop {\n    create table User {\n        name: String\n        age: Int\n    }\n}\n",
    );
    write(
        &work,
        "migrations/Shop/0002_drop.dst",
        "migration Shop {\n    drop User.age\n}\n",
    );
    let errors = fails(&work, &["check", "app.dst"]);
    assert!(errors.contains("this step throws data away"), "{errors}");
    write(
        &work,
        "migrations/Shop/0002_drop.dst",
        "migration Shop {\n    destructive drop User.age\n}\n",
    );
    succeeds(&work, &["check", "app.dst"], "");
    write(
        &work,
        "migrations/Shop/0003_more.dst",
        "migration Shop {\n    destructive add User.age: Int?\n}\n",
    );
    let errors = fails(&work, &["check", "app.dst"]);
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
    let together = self::work("sqlite-unique");
    unique_together(&together, "sqlite", "sqlite(\"shop.db\")", &|| {
        let _ = std::fs::remove_file(together.join("shop.db"));
    });
    let files = self::work("sqlite-table-files");
    table_files(&files, "sqlite", "sqlite(\"shop.db\")", &|| {
        let _ = std::fs::remove_file(files.join("shop.db"));
    });
    // A database in memory is new each run.
    let memory = self::work("sqlite-memory");
    on_open(&memory, "sqlite", "sqlite(\":memory:\")", &|| {}, false);
    for work in [
        work,
        failing,
        open,
        memory,
        dated,
        translations,
        related,
        together,
        files,
    ] {
        let _ = std::fs::remove_dir_all(&work);
    }
}

#[test]
fn postgres() {
    let Ok(url) = std::env::var("DESTRIER_POSTGRES_URL") else {
        eprintln!("skipped: set DESTRIER_POSTGRES_URL to test Postgres");
        return;
    };
    let location = format!("postgres({url:?})");
    let reset_work = work("postgres-reset");
    write(
        &reset_work,
        "reset.dst",
        &format!(
            "from sql import postgres, SqlError\n\ndatabase Reset on {location} {{\n}}\n\n\
             fun run() -> Unit ! SqlError {{\n    Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        succeeds(&reset_work, &["run", "reset.dst"], "");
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
    let together = self::work("postgres-unique");
    unique_together(&together, "postgres", &location, &clear);
    let files = self::work("postgres-table-files");
    table_files(&files, "postgres", &location, &clear);
    clear();
    for work in [
        reset_work,
        work,
        failing,
        open,
        dated,
        translations,
        related,
        together,
        files,
    ] {
        let _ = std::fs::remove_dir_all(&work);
    }
}

/// A migration failing after it changed the schema, on Redis:
/// the change stays (it cannot be undone there), and the failure says so.
fn failing_migration_kept(work: &Path, function: &str, location: &str, clear: &dyn Fn()) {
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
    write(work, "app.dst", &declaration(""));
    write(
        work,
        "migrations/Shop/0001_initial.dst",
        "migration Shop {\n    create table User {\n        name: String\n    }\n    data {\n        \
         User.create(\"Ana\")!\n    }\n}\n",
    );
    assert_eq!(migrated(work), "Shop: applied 0001_initial\n");
    write(work, "app.dst", &declaration("        age: Int?\n"));
    write(
        work,
        "migrations/Shop/0002_age.dst",
        "migration Shop {\n    add User.age: Int?\n    data {\n        \
         User.create(\"Ben\", age = 3)!\n        User.get(User.name == \"nobody\")!\n    }\n}\n",
    );
    let errors = fails(work, &["migrate", "app.dst"]);
    assert!(errors.contains("Shop: no user matches"), "{errors}");
    assert!(
        errors.contains("the migration 0002_age failed after changing the schema"),
        "{errors}"
    );
    assert!(errors.contains("\n  FIELD ADD user age null\n"), "{errors}");
    // Without what failed, it applies again; Ben was rolled back.
    write(
        work,
        "migrations/Shop/0002_age.dst",
        "migration Shop {\n    add User.age: Int?\n}\n",
    );
    assert_eq!(migrated(work), "Shop: applied 0002_age\n");
    assert_eq!(succeeds(work, &["run", "app.dst"], ""), "1\n");
}

/// Tables kept in Redis, through `connect`: the tests without views,
/// triggers and raw SQL.
#[test]
fn redis() {
    let Ok(url) = std::env::var("DESTRIER_REDIS_URL") else {
        eprintln!("skipped: set DESTRIER_REDIS_URL to test redis");
        return;
    };
    let location = format!("connect({url:?})");
    let reset_work = work("redis-reset");
    write(
        &reset_work,
        "reset.dst",
        &format!(
            "from redis import redis, RedisError\n\ndatabase Reset on redis({url:?}) {{\n}}\n\n\
             fun run() -> Unit ! RedisError {{\n    Reset.run([\"FLUSHDB\"])!\n}}\n\nrun()!\n"
        ),
    );
    let clear = || {
        succeeds(&reset_work, &["run", "reset.dst"], "");
    };
    let failing = work("redis-failing");
    failing_migration_kept(&failing, "connect", &location, &clear);
    let open = work("redis-open");
    on_open(&open, "connect", &location, &clear, true);
    let dated = work("redis-dates");
    dates(&dated, "connect", &location, &clear);
    let translations = work("redis-translated");
    translated(&translations, "connect", &location, &clear);
    let related = work("redis-relations");
    relations(&related, "connect", &location, &clear);
    let together = work("redis-unique");
    unique_together(&together, "connect", &location, &clear);
    let files = work("redis-table-files");
    table_files(&files, "connect", &location, &clear);
    clear();
    for work in [
        reset_work,
        failing,
        open,
        dated,
        translations,
        related,
        together,
        files,
    ] {
        let _ = std::fs::remove_dir_all(&work);
    }
}

/// `dst migrate` makes the indexes the program's queries need, its
/// top-level statements' too, and lists those no query of the program
/// uses any more without dropping them (spec item 158).
#[test]
fn migrate_lists_unused_indexes() {
    let work = work("indexes");
    let source = r#"from sql import sqlite, SqlError

database Shop on sqlite("shop.db") {
    table Task {
        status: String
        created: Int
    }
}

Task.create("open", 1)!
print(Task.filter(Task.status == "open").order_by(Task.created).count()!)
"#;
    write(&work, "app.dst", source);
    succeeds(&work, &["migrations", "make", "app.dst"], "");
    let applied = succeeds(&work, &["migrate", "app.dst"], "");
    assert!(!applied.contains("not used"), "{applied}");
    write(
        &work,
        "app.dst",
        &source.replace(
            "Task.filter(Task.status == \"open\").order_by(Task.created)",
            "Task.filter(Task.created > 0)",
        ),
    );
    let listed = succeeds(&work, &["migrate", "app.dst"], "");
    assert!(
        listed.contains(
            "Shop: index dst_task_status_created of table task is not used by this program; to drop it: DROP INDEX \"dst_task_status_created\""
        ),
        "{listed}"
    );
    // Listed, not dropped: it is still there the next time.
    let again = succeeds(&work, &["migrate", "app.dst"], "");
    assert!(again.contains("dst_task_status_created"), "{again}");
    assert!(!again.contains("dst_task_created "), "{again}");
    let _ = std::fs::remove_dir_all(&work);
}
