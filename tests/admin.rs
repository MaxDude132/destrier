//! The admin of a database (`Admin(Blog)`, docs/library/admin.md): its API,
//! the mistakes its settings can have, the accounts added from the command
//! line, the page's own logic, and the page served at /admin.
//!
//! Serving the page needs the browser build's tools (clang with the
//! WebAssembly target, wasm-ld, wasi-libc); without them that test prints
//! why and passes.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The blog every test uses; `{rest}` is replaced by each test's own lines.
const BLOG: &str = r#"from sql import sqlite, SqlError
from time import Date, Instant, now
from server import Server, sessions, Invalid
from http import Request
from security import hash_password
from admin import Admin, Administrator, Message
from ui import Ui, text

database Blog on sqlite("{database}") {
    table Author {
        name: String
        photo: String = ""
    }
    table Post {
        title: String
        body: String = ""
        published: Bool = false
        day: Date?
        status: Status = Status.Draft
        author: Author on delete cascade
        editor: Author?
    }
}

enum Status {
    Draft
    Live
}

admin = Admin(Blog, title = "Blog admin", per_page = 2)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])

@admin.table(Author)
class AuthorAdmin {
    widgets: Map<String, String> = Map("photo" -> "image")
}

@admin.table(Post)
class PostAdmin {
    columns: List<String> = ["title", "published", "author"]
    search: List<String> = ["title", "body"]
    labels: Map<String, String> = Map("day" -> "Published on")

    fun label(post: Post) -> String {
        "«{post.title}»"
    }

    fun validate(post: Post) -> Post ! Invalid {
        if post.title.is_empty() {
            fail Invalid("a title is needed", field = "title")
        }
        post
    }

    fun can_delete(by: Administrator, post: Post) -> Bool {
        !post.published
    }

    fun view_title(post: Post) -> Ui<Message> {
        text(post.title.uppercase())
    }

    fun action_publish(posts: List<Post>) -> String ! Invalid {
        if posts.is_empty() {
            fail Invalid("pick some posts")
        }
        "{posts.length()} published"
    }
}

{rest}"#;

const API: &str = r#"atomic {
    ann = Author.create(name = "Ann")!
    Post.create(title = "Hello", author_id = ann.id)!
    Post.create(title = "World", published = true, author_id = ann.id)!
    Post.create(title = "Third", author_id = ann.id, day = Date.parse("2026-12-01")!, status = Status.Live)!
    AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
}

fun line(name: String, answer: http.Response) -> () ! TextError {
    print("{name} {answer.status} {answer.text()!}")
}

line("anonymous", app.test(Request.get("/admin/api/post")))!
wrong = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"nope\"}"))
line("wrong", wrong)!
signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
print("signed {signed.status}")
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
line("me", app.test(Request.get("/admin/api/me").with(headers = headers)))!
// Someone guessing from elsewhere is stopped, whatever the name.
fun guessed(number: Int) -> Int {
    guess = Request.post("/admin/api/sign-in", "\{\"name\": \"nobody\", \"password\": \"nope {number}\"}")
    app.test(guess.with(client = "203.0.113.7")).status
}
guesses = (1..=40).map(guessed).to_list()
fun wrong_password(status: Int) -> Bool {
    status == 401
}
print("guesses {guesses.filter(wrong_password).length()} {guesses.last() ?? 0}")
line("page1", app.test(Request.get("/admin/api/post?sort=title").with(headers = headers)))!
line("page2", app.test(Request.get("/admin/api/post?sort=title&page=2").with(headers = headers)))!
line("search", app.test(Request.get("/admin/api/post?search=orl").with(headers = headers)))!
line("published", app.test(Request.get("/admin/api/post?where_published=true").with(headers = headers)))!
line("status", app.test(Request.get("/admin/api/post?where_status=Live").with(headers = headers)))!
line("days", app.test(Request.get("/admin/api/post?where_day_from=2026-11-01&where_day_to=2026-12-31").with(headers = headers)))!
line("author", app.test(Request.get("/admin/api/post?where_author_id=1&sort=-id").with(headers = headers)))!
line("one", app.test(Request.get("/admin/api/post/2").with(headers = headers)))!
line("missing", app.test(Request.get("/admin/api/post/99").with(headers = headers)))!
line("invalid", app.test(Request.post("/admin/api/post", "\{\"title\": \"\", \"author_id\": 1}").with(headers = headers)))!
line("unreadable", app.test(Request.post("/admin/api/post", "\{\"title\": \"x\"}").with(headers = headers)))!
line("created", app.test(Request.post("/admin/api/post", "\{\"title\": \"New\", \"author_id\": 1, \"editor_id\": 1}").with(headers = headers)))!
line("changed", app.test(Request("PUT", "/admin/api/post/1", headers, "\{\"title\": \"Changed\", \"author_id\": 1, \"published\": true}".to_bytes())))!
line("refused", app.test(Request("DELETE", "/admin/api/post/1", headers, "".to_bytes())))!
line("deleted", app.test(Request("DELETE", "/admin/api/post/3", headers, "".to_bytes())))!
line("action", app.test(Request.post("/admin/api/post/actions/publish", "\{\"ids\": [1, 2]}").with(headers = headers)))!
line("no action", app.test(Request.post("/admin/api/post/actions/publish", "\{\"ids\": []}").with(headers = headers)))!
line("choices", app.test(Request.get("/admin/api/author/choices?search=A").with(headers = headers)))!
line("jump", app.test(Request.get("/admin/api/search?q=Ne").with(headers = headers)))!
fun picture(content: String) -> String {
    "--edge\ncontent-disposition: form-data; name=\"file\"; filename=\"me.gif\"\n\n{content}\n--edge--\n"
}
files = headers.with("content-type", "multipart/form-data; boundary=edge")
photo = app.test(Request.post("/admin/api/author/files/photo", picture("GIF89a \t \t")).with(headers = files))
print("photo {photo.status} {photo.text()!.starts_with("\{\"path\":\"author/")} {photo.text()!.ends_with(".gif\"}")}")
line("not a picture", app.test(Request.post("/admin/api/author/files/photo", picture("<svg></svg>")).with(headers = files)))!
line("docs", app.test(Request.get("/openapi.json")))!
out = app.test(Request.post("/admin/api/sign-out", "").with(headers = headers))
print("out {out.status} {out.headers.get("set-cookie") ?? ""}")
"#;

fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-admin-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    work
}

fn dst(folder: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(folder)
        .output()
        .expect("dst runs")
}

/// Like [`dst`], for a program driving the admin's page itself, which is
/// HTML: the web layer under widgets, which programs do not import.
fn dst_web_layer(folder: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(folder)
        .env("DESTRIER_WEB_LAYER", "1")
        .output()
        .expect("dst runs")
}

fn blog(database: &str, rest: &str) -> String {
    BLOG.replace("{database}", database).replace("{rest}", rest)
}

fn text(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn the_api_lists_searches_filters_and_changes_rows() {
    let work = work("api");
    std::fs::write(work.join("blog.dst"), blog(":memory:", API)).unwrap();
    let ran = dst(&work, &["run", "blog.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = [
        r#"anonymous 401 "#,
        r#"wrong 401 {"message":"wrong name or password","field":"","code":401}"#,
        "signed 204",
        r#"me 200 {"id":1,"name":"max"}"#,
        "guesses 30 429",
        r#"page1 200 {"rows":[{"row":{"id":1,"title":"Hello","body":"","published":false,"day":null,"status":"Draft","author_id":1,"editor_id":null},"label":"«Hello»","labels":{"author_id":"Ann"},"can_edit":true,"can_delete":true,"many":{},"computed":{}},{"row":{"id":3,"title":"Third","body":"","published":false,"day":"2026-12-01","status":"Live","author_id":1,"editor_id":null},"label":"«Third»","labels":{"author_id":"Ann"},"can_edit":true,"can_delete":true,"many":{},"computed":{}}],"total":3,"page":1,"pages":2,"can_add":true}"#,
        r#"page2 200 {"rows":[{"row":{"id":2,"title":"World","body":"","published":true,"day":null,"status":"Draft","author_id":1,"editor_id":null},"label":"«World»","labels":{"author_id":"Ann"},"can_edit":true,"can_delete":false,"many":{},"computed":{}}],"total":3,"page":2,"pages":2,"can_add":true}"#,
        r#"search 200 {"rows":[{"row":{"id":2,"#,
        r#"published 200 {"rows":[{"row":{"id":2,"#,
        r#"status 200 {"rows":[{"row":{"id":3,"#,
        r#"days 200 {"rows":[{"row":{"id":3,"#,
        r#"author 200 {"rows":[{"row":{"id":3,"#,
        r#"one 200 {"row":{"id":2,"title":"World","#,
        r#"missing 404 {"message":"no Post 99","field":"","code":404}"#,
        r#"invalid 422 {"message":"a title is needed","field":"title","code":422}"#,
        r#"unreadable 422 "#,
        r#"created 201 {"row":{"id":4,"title":"New","body":"","published":false,"day":null,"status":"Draft","author_id":1,"editor_id":1},"label":"«New»","labels":{"author_id":"Ann","editor_id":"Ann"},"can_edit":true,"can_delete":true,"many":{},"computed":{}}"#,
        r#"changed 200 {"row":{"id":1,"title":"Changed","body":"","published":true,"#,
        r#"refused 403 {"message":"you may not delete this","field":"","code":403}"#,
        r#"deleted 200 {"deleted":1}"#,
        r#"action 200 {"message":"2 published"}"#,
        r#"no action 422 {"message":"pick some posts","field":"","code":422}"#,
        r#"choices 200 [{"id":1,"label":"Ann"}]"#,
        r#"jump 200 [{"table":"post","id":4,"label":"«New»"}]"#,
        "photo 200 true true",
        "not a picture 422 ",
        r#"docs 200 {"info":{"title":"Destrier API","version":"0.1.0"},"openapi":"3.1.0","paths":{}}"#,
        "out 204 session=;",
    ];
    let lines: Vec<&str> = output.lines().collect();
    for wanted in expected {
        assert!(
            lines.iter().any(|line| line.starts_with(wanted)),
            "no line starting with {wanted}\n---\n{output}"
        );
    }
    // Only the rows the search, filters and pages ask for.
    let count = |name: &str| {
        let line = lines.iter().find(|line| line.starts_with(name)).unwrap();
        line.matches("\"row\":").count()
    };
    assert_eq!(count("search "), 1, "{output}");
    assert_eq!(count("published "), 1, "{output}");
    assert_eq!(count("status "), 1, "{output}");
    assert_eq!(count("days "), 1, "{output}");
    assert_eq!(count("author "), 2, "{output}");
    // The admin's routes are not in the API's documents.
    let docs = lines.iter().find(|line| line.starts_with("docs ")).unwrap();
    assert!(!docs.contains("/admin"), "{docs}");
}

/// Searching ignores the case of letters, accented ones too, on SQLite and
/// on Postgres (issue #116: Postgres's `LIKE` does not, SQLite's does for
/// ASCII only). The jump box and a reference's choices search the same way.
const SEARCH: &str = r#"atomic {
    ann = Author.create(name = "Ann")!
    Post.create(title = "Django", author_id = ann.id)!
    Post.create(title = "École", author_id = ann.id)!
    Post.create(title = "ÉLAN 50%", author_id = ann.id)!
    AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
}

signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
fun total(headers: Map<String, String>, path: String) -> String ! TextError {
    body = app.test(Request.get(path).with(headers = headers)).text()!
    parts = body.split("\"total\":")
    (parts.get(1) ?? body).split(",").first() ?? body
}
fun hits(headers: Map<String, String>, path: String) -> Int ! TextError {
    app.test(Request.get(path).with(headers = headers)).text()!.split("\"id\":").length() - 1
}
// `app.test` takes the query as written, not percent-encoded.
for search in ["djan", "Djan", "DJANGO", "éco", "ÉCO", "élan", "0%", "5_", "x"] {
    print("{search} {total(headers, "/admin/api/post?search={search}")!}")
}
print("jump {hits(headers, "/admin/api/search?q=DJ")!}")
print("choices {hits(headers, "/admin/api/author/choices?search=aN")!}")
"#;

/// Runs a program (its database on `sqlite(":memory:")`) on each database
/// server there is, starting from an empty database (Postgres: what the user
/// owns dropped; Redis: emptied), and checks what it prints.
fn on_each_server(work: &Path, source: &str, check: impl Fn(&str, &str)) {
    let mut runs = vec![("sqlite", source.to_string(), None)];
    for (variable, kind) in [
        ("DESTRIER_POSTGRES_URL", "postgres"),
        ("DESTRIER_REDIS_URL", "redis"),
    ] {
        let Ok(url) = std::env::var(variable) else {
            eprintln!("skipped {kind}: set {variable} to test it");
            continue;
        };
        let import = if kind == "redis" {
            "from redis import redis\nfrom sql import".to_string()
        } else {
            format!("from sql import {kind},")
        };
        let reset = if kind == "redis" {
            format!(
                "from redis import redis\n\ndatabase Reset on redis({url:?}) {{\n}}\n\n\
                 Reset.run([\"FLUSHDB\"])!\n"
            )
        } else {
            format!(
                "from sql import {kind}, SqlError\n\ndatabase Reset on {kind}({url:?}) {{\n}}\n\n\
                 Reset.execute(\"DROP OWNED BY CURRENT_USER\", tables = [])!\n"
            )
        };
        let source = source
            .replace("sqlite(\":memory:\")", &format!("{kind}({url:?})"))
            .replace("from sql import sqlite,", &import);
        runs.push((kind, source, Some(reset)));
    }
    for (name, source, reset) in runs {
        if let Some(reset) = reset {
            std::fs::write(work.join("reset.dst"), reset).unwrap();
            let reset = dst(work, &["run", "reset.dst"]);
            assert!(reset.status.success(), "{}", text(&reset));
        }
        std::fs::write(work.join("program.dst"), source).unwrap();
        let ran = dst(work, &["run", "program.dst"]);
        assert!(ran.status.success(), "{name}: {}", text(&ran));
        check(name, &String::from_utf8_lossy(&ran.stdout));
    }
}

/// The database servers are emptied by the tests using them: one at a time.
static SERVERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn search_ignores_case() {
    let _alone = SERVERS.lock().unwrap_or_else(|held| held.into_inner());
    let expected =
        "djan 1\nDjan 1\nDJANGO 1\néco 1\nÉCO 1\nélan 1\n0% 1\n5_ 0\nx 0\njump 1\nchoices 1\n";
    let work = work("search-case");
    on_each_server(&work, &blog(":memory:", SEARCH), |name, output| {
        assert_eq!(output, expected, "{name}");
    });
    let _ = std::fs::remove_dir_all(&work);
}

/// The blog's tables in a file of their own, listed by the database: the
/// admin works the same.
#[test]
fn tables_declared_in_another_file() {
    let work = work("table-files");
    let single = blog(":memory:", API);
    let start = single.find("database Blog").unwrap();
    let enumeration = "enum Status {\n    Draft\n    Live\n}\n";
    let end = single.find(enumeration).unwrap() + enumeration.len();
    let tables = format!(
        "from time import Date\n\n{}\n",
        single[start..end]
            .replace("database Blog on sqlite(\":memory:\") {\n", "")
            .replace("\n    }\n}\n", "\n    }\n")
            .lines()
            .map(|line| line.strip_prefix("    ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let split = format!(
        "{}from tables import Author, Post, Status\n\n\
         database Blog on sqlite(\":memory:\") {{\n    table Author\n    table Post\n}}\n{}",
        &single[..start],
        &single[end..]
    );
    std::fs::write(work.join("tables.dst"), &tables).unwrap();
    std::fs::write(work.join("split.dst"), split).unwrap();
    std::fs::write(work.join("single.dst"), &single).unwrap();
    let ran = dst(&work, &["run", "split.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{tables}\n{output}");
    let expected = text(&dst(&work, &["run", "single.dst"]));
    assert_eq!(output, expected);
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn mistakes_in_the_settings_are_reported() {
    let cases = [
        (
            blog(":memory:", "").replace(
                r#"app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])"#,
                "app = Server(admin = admin)",
            ),
            "the admin signs people in with the server's sessions",
        ),
        (
            blog(":memory:", "").replace("app = Server(admin = admin, ", "app = Server("),
            "the admin `admin` is served by no server",
        ),
        (
            blog(":memory:", "").replace(r#"["title", "published", "author"]"#, r#"["title", "colour"]"#),
            "`Post` has no column `colour`",
        ),
        (
            blog(":memory:", "").replace(r#"["title", "body"]"#, r#"["published"]"#),
            "`published` is not text, so it cannot be searched",
        ),
        (
            blog(":memory:", "").replace(r#"title = "Blog admin""#, r#"theme = "dark""#),
            "an admin has no setting `theme`",
        ),
        (
            blog(":memory:", "").replace(
                r#"labels: Map<String, String> = Map("day" -> "Published on")"#,
                r#"widgets: Map<String, String> = Map("body" -> "slider")"#,
            ),
            "no widget `slider`",
        ),
        (
            blog(":memory:", "").replace("@admin.table(Post)", "@admin.table(Comment)"),
            "`Comment` is not a table of `Blog`",
        ),
        (
            blog(":memory:", "").replace("fun view_title(", "fun view_colour("),
            "`Post` has no column `colour` to view",
        ),
        (
            blog(":memory:", "").replace(
                r#"search: List<String> = ["title", "body"]"#,
                r#"editable: List<String> = ["body"]"#,
            ),
            "`body` cannot be edited in the list",
        ),
        (
            blog(":memory:", "").replace(
                r#"search: List<String> = ["title", "body"]"#,
                r#"editable: List<String> = ["author"]"#,
            ),
            "`author_id` cannot be edited in the list",
        ),
        (
            blog(":memory:", "").replace("fun label(post: Post)", "fun column_title(post: Post) -> String {\n        \"\"\n    }\n\n    fun label(post: Post)"),
            "`Post` already has a column `title`",
        ),
        (
            blog(":memory:", "").replace(
                r#"labels: Map<String, String> = Map("day" -> "Published on")"#,
                r#"slugs: Map<String, String> = Map("title" -> "published")"#,
            ),
            "a slug is filled from text into text",
        ),
        (
            blog(":memory:", "").replace("    table Author {", "    table AdminUser {\n        name: String\n    }\n    table Author {"),
            "the admin adds a table `AdminUser` itself",
        ),
        (
            blog(":memory:", "").replace(r#"title = "Blog admin""#, r#"history = "yes""#),
            "`history` is `true` or `false`",
        ),
        (
            blog(":memory:", "").replace(
                r#"widgets: Map<String, String> = Map("photo" -> "image")"#,
                r#"related: List<String> = ["Post"]"#,
            ),
            "`Post` refers to `Author` more than once",
        ),
        (
            blog(":memory:", "").replace(
                r#"search: List<String> = ["title", "body"]"#,
                r#"related: List<String> = ["Author"]"#,
            ),
            "no reference to `Post`",
        ),
        (
            blog(":memory:", "").replace(
                r#"search: List<String> = ["title", "body"]"#,
                r#"groups: Map<String, List<String>> = Map("A" -> ["day"], "B" -> ["day"])"#,
            ),
            "`day` is in two places of `groups`",
        ),
        (
            blog(":memory:", "").replace(
                r#"search: List<String> = ["title", "body"]"#,
                r#"label: String = "Articles""#,
            ),
            "call the setting `title`",
        ),
        (
            blog(":memory:", "").replace(
                r#"widgets: Map<String, String> = Map("photo" -> "image")"#,
                "title: String = \"People\"\n    label: String = \"Writers\"",
            ),
            "the table's name is given twice",
        ),
    ];
    let work = work("mistakes");
    for (index, (program, message)) in cases.iter().enumerate() {
        let file = format!("case{index}.dst");
        std::fs::write(work.join(&file), program).unwrap();
        let checked = dst(&work, &["check", &file]);
        let output = text(&checked);
        assert!(!checked.status.success(), "case {index} passed:\n{output}");
        assert!(
            output.contains(message),
            "case {index}: no `{message}` in\n{output}"
        );
    }
}

#[test]
fn a_view_may_not_use_the_database() {
    let work = work("view");
    let program = blog(":memory:", "app.serve()!\n").replace(
        "        text(post.title.uppercase())",
        "        found = match Author.all() {\n            Failure(_) => []\n            succeeded => succeeded\n        }\n        text(\"{found.length()}\")",
    );
    std::fs::write(work.join("blog.dst"), program).unwrap();
    let built = dst(&work, &["build", "blog.dst"]);
    let output = text(&built);
    assert!(!built.status.success(), "{output}");
    assert!(
        output.contains("view") || output.contains("not available"),
        "{output}"
    );
}

#[test]
fn accounts_are_added_from_the_command_line() {
    let work = work("accounts");
    let rest = r#"found = AdminUser.filter(AdminUser.name == "ana").first()!
found? {
    print("found {found.name} {found.password.starts_with("$argon2id$")}")
} else {
    print("nobody")
}
"#;
    std::fs::write(work.join("blog.dst"), blog("blog.db", rest)).unwrap();
    let short = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["admin", "user", "add", "blog.dst", "ana"])
        .current_dir(&work)
        .env("DESTRIER_ADMIN_PASSWORD", "short")
        .output()
        .unwrap();
    assert!(!short.status.success());
    assert!(
        text(&short).contains("at least 8 characters"),
        "{}",
        text(&short)
    );
    let added = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["admin", "user", "add", "blog.dst", "ana"])
        .current_dir(&work)
        .env("DESTRIER_ADMIN_PASSWORD", "a good password")
        .output()
        .unwrap();
    assert!(added.status.success(), "{}", text(&added));
    assert!(
        text(&added).contains("added the admin account `ana`"),
        "{}",
        text(&added)
    );
    // The password may come on standard input too; the name is taken now.
    let mut again = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["admin", "user", "add", "blog.dst", "ana"])
        .current_dir(&work)
        .env_remove("DESTRIER_ADMIN_PASSWORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    again
        .stdin
        .take()
        .unwrap()
        .write_all(b"another password\n")
        .unwrap();
    let again = again.wait_with_output().unwrap();
    assert!(!again.status.success(), "{}", text(&again));
    assert!(text(&again).contains("UNIQUE"), "{}", text(&again));
    let ran = dst(&work, &["run", "blog.dst"]);
    assert_eq!(text(&ran).trim(), "found ana true", "{}", text(&ran));
}

/// The page's logic, run as plain Destrier: messages in, state and HTML out.
#[test]
fn the_page_signs_in_lists_and_edits() {
    let work = work("page");
    let program = r#"from admin import Schema, Table, Column, Views, Message, Panel, State, admin_state, admin_view, admin_update
from browser import Html, Fetched, Command, Location, location_of, html_text
from json import Json

fun no_cell(table: String, field: String, row: Json) -> Html<Message>? {
    none
}

fun no_panel(table: String, row: Json) -> Html<Message>? {
    none
}

fun commands(run: List<Command<Message>>) -> String {
    fun shown(command: Command<Message>) -> String {
        match command {
            Command.Fetch { method, url, body, headers, done } => "{method} {url} {body}"
            Command.Replace { url } => "replace {url}"
            Command.Go { url } => "go {url}"
            Command.Focus { element } => "focus {element}"
            Command.After { milliseconds, message } => "after {milliseconds}"
            Command.Title { text } => "title {text}"
            _ => "other"
        }
    }
    run.map(shown).join(" | ")
}

fun top(state: State) -> Panel {
    state.panels.last() ?? Panel("none", -1)
}

fun shown_panels(state: State) -> String {
    fun shown(panel: Panel) -> String {
        "{panel.table} {panel.id}"
    }
    state.panels.map(shown).join(", ")
}

posts = Table("post", "Posts", [
    Column("id", "Id", "int", false, true, "text", true, false),
    Column("title", "Title", "string", false, false, "text", false, false),
    Column("published", "Published", "bool", false, true, "text", false, false),
    Column("author_id", "Author", "reference", false, false, "text", false, false, reference = "author"),
], ["title", "published", "author_id"], ["published", "author_id"], true, ["publish"])
authors = Table("author", "Authors", [
    Column("id", "Id", "int", false, true, "text", true, false),
    Column("name", "Name", "string", false, false, "text", false, false),
], ["name"], [], true, [])
first = admin_state(Schema("Blog admin", [posts, authors]), Views(no_cell, no_panel))
opened = admin_update(first, Message.Opened(location_of("/admin?table=post&search=hel&where_published=true&id=7")))
print("opened {opened.state.table} {opened.state.search} {opened.state.filters.get("published") ?? ""} {top(opened.state).id}")
print(commands(opened.run))
anonymous = admin_update(opened.state, Message.Me(Fetched(401, "")))
print("signed in: {anonymous.state.who}")
print(html_text(admin_view(anonymous.state)).contains("Sign in"))
named = admin_update(admin_update(anonymous.state, Message.TypedName("max")).state, Message.TypedPassword("secret"))
sent = admin_update(named.state, Message.SignIn)
print(commands(sent.run))
refused = admin_update(sent.state, Message.SignedIn(Fetched(401, "\{\"message\": \"wrong name or password\", \"field\": \"\"}")))
print("problem: {refused.state.problem}")
me = admin_update(refused.state, Message.Me(Fetched(200, "\{\"id\": 1, \"name\": \"max\"}")))
print("who: {me.state.who}")
print(commands(me.run))
rows = "\{\"rows\": [\{\"row\": \{\"id\": 7, \"title\": \"Hello\", \"published\": true, \"author_id\": 1}, \"label\": \"Hello\", \"labels\": \{\"author_id\": \"Ann\"}, \"can_edit\": true, \"can_delete\": false}], \"total\": 1, \"page\": 1, \"pages\": 1}"
listed = admin_update(me.state, Message.Listed(Fetched(200, rows), "/admin/api/post?search=hel&sort=&page=1&where_published=true"))
html = html_text(admin_view(listed.state))
print("listed {html.contains("Hello")} {html.contains("Ann")} {html.contains("Published: all")}")
stale = admin_update(me.state, Message.Listed(Fetched(200, rows), "/admin/api/post?page=9"))
print("stale ignored {stale.state.listing is none}")
typed = admin_update(listed.state, Message.Search("wor"))
print(commands(typed.run))
late = admin_update(typed.state, Message.SearchNow("w"))
print("late search: {commands(late.run)}")
now = admin_update(typed.state, Message.SearchNow("wor"))
print(commands(now.run))
sorted = admin_update(listed.state, Message.Sort("title"))
print("sort {sorted.state.sort}")
reversed = admin_update(sorted.state, Message.Sort("title"))
print("sort {reversed.state.sort}")
open = admin_update(listed.state.with(panels = []), Message.Open(7))
print(commands(open.run))
loaded = admin_update(open.state, Message.Loaded("post", 7, Fetched(200, "\{\"row\": \{\"id\": 7, \"title\": \"Hello\", \"published\": true, \"author_id\": 1}, \"label\": \"Hello\", \"labels\": \{\"author_id\": \"Ann\"}, \"can_edit\": true, \"can_delete\": false}")))
edited = admin_update(loaded.state, Message.Edit("title", "Hello again"))
saving = admin_update(edited.state, Message.Save)
print(commands(saving.run))
wrong = admin_update(saving.state, Message.Saved("post", 7, Fetched(422, "[\{\"where\": \"body\", \"field\": \"title\", \"why\": \"is too long\"}]")))
print("field title: {top(wrong.state).problems.get("title") ?? ""}")
blank = admin_update(admin_update(loaded.state, Message.Edit("title", " ")).state, Message.Save)
print("blank: {top(blank.state).problems.get("title") ?? ""}, {commands(blank.run)}")
new = admin_update(listed.state, Message.New)
picked = admin_update(admin_update(new.state, Message.Edit("title", "Fresh")).state, Message.Edit("author_id", "1"))
print(commands(admin_update(picked.state, Message.Save).run))
jump = admin_update(listed.state, Message.Key("Mod+k"))
print("jump open {!(jump.state.palette is none)}")
down = admin_update(jump.state, Message.Key("ArrowDown"))
went = admin_update(down.state, Message.Key("Enter"))
print("went to {went.state.table}")
closed = admin_update(open.state, Message.Key("Escape"))
print("panel closed {closed.state.panels.is_empty()} {commands(closed.run)}")
held = admin_update(edited.state, Message.Key("Escape"))
print("held: {shown_panels(held.state)}, asks {html_text(admin_view(held.state)).contains("Discard your changes?")}")
stayed = admin_update(held.state, Message.Stay)
print("stayed: {top(stayed.state).values.get("title") ?? ""}")
left = admin_update(held.state, Message.Leave)
print("left: {left.state.panels.is_empty()} {commands(left.run)}")
back = admin_update(edited.state, Message.Opened(location_of("/admin?table=post")))
print("back: {shown_panels(back.state)}, {commands(back.run)}")
asked = admin_update(edited.state, Message.Delete)
kept = admin_update(asked.state, Message.Keep)
print("kept: {top(kept.state).confirming} {top(kept.state).values.get("title") ?? ""}")
inside = admin_update(loaded.state, Message.OpenIn("author", 1))
print("inside: {shown_panels(inside.state)}, {commands(inside.run)}")
linked = admin_update(me.state, Message.Opened(location_of("/admin?table=post&id=7&then=author:1")))
print("linked: {shown_panels(linked.state)}")
choosing = admin_update(loaded.state, Message.Choose("form", "author_id"))
offered = admin_update(choosing.state, Message.Choices("author_id", "", Fetched(200, "[\{\"id\": 1, \"label\": \"Ann\"}, \{\"id\": 2, \"label\": \"Bob\"}]")))
chosen = admin_update(offered.state, Message.Chosen(2, "Bob"))
print("chosen: {top(chosen.state).values.get("author_id") ?? ""} {top(chosen.state).labels.get("author_id") ?? ""}")
ticked = admin_update(listed.state, Message.Toggle(7, true))
print(commands(admin_update(ticked.state, Message.Act("publish")).run))
all = admin_update(ticked.state, Message.PickAll)
print(commands(all.run))
sure = admin_update(ticked.state, Message.DeletePicked(true))
print("sure: {html_text(admin_view(sure.state)).contains("Delete 1 row?")}")
print(commands(admin_update(sure.state, Message.ConfirmDeletePicked).run))
"#;
    std::fs::write(work.join("page.dst"), program).unwrap();
    let ran = dst_web_layer(&work, &["run", "page.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = "\
opened post hel true 7
GET /admin/api/me  | title Blog admin
signed in:
true
POST /admin/api/sign-in {\"name\":\"max\",\"password\":\"secret\"}
problem: wrong name or password
who: max
GET /admin/api/post?search=hel&sort=&page=1&where_published=true  | title Posts · Blog admin | GET /admin/api/post/7  | focus adm-panel
listed true true true
stale ignored true
after 200
late search:
GET /admin/api/post?search=wor&sort=&page=1&where_published=true  | replace /admin?table=post&search=wor&where_published=true&id=7
sort title
sort -title
GET /admin/api/post/7  | focus adm-panel | go /admin?table=post&search=hel&where_published=true&id=7
PUT /admin/api/post/7 {\"title\":\"Hello again\",\"published\":true,\"author_id\":1}
field title: title: is too long
blank: Title is required, focus adm-f-title
POST /admin/api/post {\"title\":\"Fresh\",\"published\":false,\"author_id\":1}
jump open true
went to author
panel closed true focus adm-row-7 | go /admin?table=post&search=hel&where_published=true
held: post 7, asks true
stayed: Hello again
left: true focus adm-row-7 | go /admin?table=post&search=hel&where_published=true
back: post 7, go /admin?table=post&search=hel&where_published=true&id=7
kept: false Hello again
inside: post 7, author 1, GET /admin/api/author/1  | focus adm-panel | go /admin?table=post&search=hel&where_published=true&id=7&then=author:1
linked: post 7, author 1
chosen: 2 Bob
POST /admin/api/post/actions/publish {\"ids\":[7]}
GET /admin/api/post/ids?search=hel&where_published=true
sure: true
POST /admin/api/post/delete {\"ids\":[7]}
";
    let output: String = output
        .lines()
        .map(|line| format!("{}\n", line.trim_end()))
        .collect();
    assert_eq!(output, expected);
}

/// Builds the blog as a server and asks it for the admin's page.
#[test]
fn the_page_is_served_at_admin() {
    let work = work("served");
    let built = dst(&work, &["build", "--target", "web", "probe.dst"]);
    let _ = built;
    std::fs::write(work.join("hello.dst"), "print(\"hi\")\n").unwrap();
    let probe = dst(&work, &["build", "--target", "web", "hello.dst"]);
    if !probe.status.success() {
        eprintln!(
            "skipped: the browser build does not work here:\n{}",
            text(&probe)
        );
        return;
    }
    let port = 18000 + (std::process::id() % 2000) as u16;
    std::fs::write(
        work.join("blog.dst"),
        blog(":memory:", &format!("app.serve(port = {port})!\n")).replace(
            "class PostAdmin {",
            "class PostAdmin {\n    title: String = \"Articles\"",
        ),
    )
    .unwrap();
    let built = dst(&work, &["build", "blog.dst"]);
    assert!(built.status.success(), "{}", text(&built));
    let mut child = Command::new(work.join("blog"))
        .current_dir(&work)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let get = |path: &str| -> String {
        for _ in 0..50 {
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                write!(
                    stream,
                    "GET {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n"
                )
                .unwrap();
                let mut answer = Vec::new();
                let _ = stream.read_to_end(&mut answer);
                return String::from_utf8_lossy(&answer).into_owned();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        String::new()
    };
    let page = get("/admin");
    let script = get("/admin/destrier.js");
    let program = get("/admin/admin.wasm");
    let api = get("/admin/api/post");
    let styles = page
        .split("href=\"")
        .find(|part| part.starts_with("/admin/admin.css"))
        .and_then(|part| part.split('"').next())
        .map(get)
        .unwrap_or_default();
    let _ = child.kill();
    let _ = child.wait();
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(page.contains("<title>Blog admin</title>"), "{page}");
    // The table has the name its class gives it, beside a `label` method.
    assert!(program.contains("Articles"), "no `Articles` in the page");
    // Nothing of the page comes from elsewhere: its styles are its own.
    assert!(!page.contains("https://"), "{page}");
    assert!(styles.starts_with("HTTP/1.1 200"), "{styles}");
    assert!(styles.contains(".adm-"), "{styles}");
    assert!(page.contains("/admin/admin.wasm"), "{page}");
    assert!(script.starts_with("HTTP/1.1 200"), "{script}");
    assert!(
        program.starts_with("HTTP/1.1 200"),
        "{}",
        &program[..program.len().min(200)]
    );
    assert!(api.starts_with("HTTP/1.1 401"), "{api}");
}

#[test]
fn many_to_many_fields_are_lists_of_rows() {
    let work = work("many");
    std::fs::write(work.join("site.dst"), MANY).unwrap();
    let ran = dst(&work, &["run", "site.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = [
        r#"201 {"row":{"id":1,"title":"Site"},"label":"Site","labels":{},"can_edit":true,"can_delete":true,"many":{"technologies":[{"id":1,"label":"Rust"},{"id":2,"label":"Go"}]},"computed":{}}"#,
        r#"200 {"row":{"id":1,"title":"Site"},"label":"Site","labels":{},"can_edit":true,"can_delete":true,"many":{"technologies":[{"id":2,"label":"Go"}]},"computed":{}}"#,
        // Left out, the links stay.
        r#"200 {"row":{"id":1,"title":"Site 2"},"label":"Site 2","labels":{},"can_edit":true,"can_delete":true,"many":{"technologies":[{"id":2,"label":"Go"}]},"computed":{}}"#,
        // Lists leave them out: one query for them per row would be slow.
        r#"{"rows":[{"row":{"id":1,"title":"Site 2"},"label":"Site 2","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{}}],"total":1,"page":1,"pages":1,"can_add":true}"#,
    ];
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines, expected, "{output}");
}

/// A table with a many-to-many relation, changed through the admin's API.
const MANY: &str = r#"from sql import sqlite
from server import Server, sessions
from http import Request
from security import hash_password
from time import now
from admin import Admin

database Site on sqlite(":memory:") {
    table Technology {
        name: String
    }
    table Project {
        title: String
        technologies: List<Technology>
    }
}

admin = Admin(Site)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])
rust = Technology.create("Rust")!
go = Technology.create("Go")!
AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
made = app.test(Request.post("/admin/api/project", "\{\"title\": \"Site\", \"technologies\": [1, 2]}").with(headers = headers))
print("{made.status} {made.text()!}")
changed = app.test(Request("PUT", "/admin/api/project/1", headers, "\{\"title\": \"Site\", \"technologies\": [2]}".to_bytes()))
print("{changed.status} {changed.text()!}")
kept = app.test(Request("PUT", "/admin/api/project/1", headers, "\{\"title\": \"Site 2\"}".to_bytes()))
print("{kept.status} {kept.text()!}")
print(app.test(Request.get("/admin/api/project").with(headers = headers)).text()!)
"#;

#[test]
fn translated_columns_take_a_value_per_language() {
    let work = work("translated");
    std::fs::write(work.join("site.dst"), TRANSLATED).unwrap();
    let ran = dst(&work, &["run", "site.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = [
        r#"201 {"row":{"id":2,"slug":"news","title":{"en":"News","fr":"Nouvelles"},"summary":{"en":null}},"label":"News","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{}}"#,
        r#"200 {"row":{"id":2,"slug":"news","title":{"en":"News","fr":"Infos"},"summary":{"en":"All of it"}},"label":"News","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{}}"#,
        r#"400 {"message":"a post needs its title in en","field":"","code":400}"#,
        r#"{"rows":[{"row":{"id":1,"slug":"hello","title":{"en":"Hello","fr":"Bonjour"},"summary":{"en":null}},"label":"Hello","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{}}],"total":1,"page":1,"pages":1,"can_add":true}"#,
        r#"[{"id":2,"label":"News"}]"#,
    ];
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines, expected, "{output}");
}

/// A table with translated columns, changed through the admin's API: the
/// search and the order read the default language.
const TRANSLATED: &str = r#"from sql import sqlite, Translated
from server import Server, sessions
from http import Request
from security import hash_password
from time import now
from admin import Admin

database Site on sqlite(":memory:") {
    languages ["en", "fr"]
    table Post {
        slug: String unique
        title: Translated<String>
        summary: Translated<String?>
    }
}

admin = Admin(Site)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])
Post.create("hello", Translated(Map("en" -> "Hello", "fr" -> "Bonjour")))!
AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
made = app.test(Request.post("/admin/api/post", "\{\"slug\": \"news\", \"title\": \{\"en\": \"News\", \"fr\": \"Nouvelles\"}}").with(headers = headers))
print("{made.status} {made.text()!}")
changed = app.test(Request("PUT", "/admin/api/post/2", headers, "\{\"slug\": \"news\", \"title\": \{\"en\": \"News\", \"fr\": \"Infos\"}, \"summary\": \{\"en\": \"All of it\"}}".to_bytes()))
print("{changed.status} {changed.text()!}")
missing = app.test(Request.post("/admin/api/post", "\{\"slug\": \"x\", \"title\": \{\"fr\": \"Seul\"}}").with(headers = headers))
print("{missing.status} {missing.text()!}")
print(app.test(Request.get("/admin/api/post?search=Hel&sort=-title").with(headers = headers)).text()!)
print(app.test(Request.get("/admin/api/post/choices?search=New").with(headers = headers)).text()!)
"#;

/// `history`, `related` and `groups`, and what acts on many rows: the CSV,
/// the ids, the bulk delete. Rows a `can_view` hides are left out of the
/// totals, the pages, the CSV and the home page.
#[test]
fn many_rows_history_and_the_home_page() {
    let _alone = SERVERS.lock().unwrap_or_else(|held| held.into_inner());
    let work = work("many");
    let expected = r#"GET /note 200 {"rows":[{"row":{"id":8,"slug":"sum","title":"=1+1, \"two\"","secret":false,"book_id":1},"label":"=1+1, \"two\"","labels":{"book_id":"Blue"},"can_edit":true,"can_delete":true,"many":{},"computed":{}},{"row":{"id":7,"slug":"keep","title":"Keep","secret":false,"book_id":1},"label":"Keep","labels":{"book_id":"Blue"},"can_edit":true,"can_delete":false,"many":{},"computed":{}}],"total":5,"page":1,"pages":3,"can_add":true}
GET /note?page=3 200 {"rows":[{"row":{"id":1,"slug":"n1","title":"Note 1","secret":false,"book_id":1},"label":"Note 1","labels":{"book_id":"Blue"},"can_edit":true,"can_delete":true,"many":{},"computed":{}}],"total":5,"page":3,"pages":3,"can_add":true}
GET /note/ids 200 {"ids":[8,7,5,3,1]}
GET /note/ids?search=Note 200 {"ids":[5,3,1]}
GET /note/export?sort=id 200 id,Slug,Title,Secret,Book id,Book
1,n1,Note 1,false,1,Blue
3,n3,Note 3,false,1,Blue
5,n5,Note 5,false,1,Blue
7,keep,Keep,false,1,Blue
8,sum,"'=1+1, ""two""",false,1,Blue

GET /note/export?ids=1,2,3 404 {"message":"no Note 2","field":"","code":404}
GET /-/home 200 {"tables":[{"table":"book","total":1,"can_add":true},{"table":"note","total":5,"can_add":true}],"changes":[]}
POST /note 422 {"message":"Title is required","field":"title","code":422}
PUT /book/1 200 {"row":{"id":1,"name":"Red"},"label":"Red","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{}}
PUT /book/1 200 {"row":{"id":1,"name":"Red"},"label":"Red","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{}}
DELETE /book/1 400 {"message":"other rows still refer to this one: change or delete them first","field":"","code":400}
POST /note/delete 403 {"message":"you may not delete Keep","field":"","code":403}
GET /note 200 {"rows":[{"row":{"id":8,"slug":"sum","title":"=1+1, \"two\"","secret":false,"book_id":1},"label":"=1+1, \"two\"","labels":{"book_id":"Red"},"can_edit":true,"can_delete":true,"many":{},"computed":{}},{"row":{"id":7,"slug":"keep","title":"Keep","secret":false,"book_id":1},"label":"Keep","labels":{"book_id":"Red"},"can_edit":true,"can_delete":false,"many":{},"computed":{}}],"total":5,"page":1,"pages":3,"can_add":true}
POST /note/delete 200 {"deleted":2}
GET /note 200 {"rows":[{"row":{"id":8,"slug":"sum","title":"=1+1, \"two\"","secret":false,"book_id":1},"label":"=1+1, \"two\"","labels":{"book_id":"Red"},"can_edit":true,"can_delete":true,"many":{},"computed":{}},{"row":{"id":7,"slug":"keep","title":"Keep","secret":false,"book_id":1},"label":"Keep","labels":{"book_id":"Red"},"can_edit":true,"can_delete":false,"many":{},"computed":{}}],"total":3,"page":1,"pages":2,"can_add":true}
max changed book 1 Red Name
max deleted note 1 Note 1 
max deleted note 3 Note 3 
"#;
    on_each_server(&work, NOTES, |name, output| {
        // The CSV says it is UTF-8, for spreadsheets.
        assert_eq!(output.matches('\u{feff}').count(), 1, "{name}: {output}");
        let output = output.replace(['\u{feff}', '\r'], "");
        assert_eq!(output, expected, "{name}");
    });
    let _ = std::fs::remove_dir_all(&work);
}

const NOTES: &str = r#"from sql import sqlite, SqlError
from server import Server, sessions
from http import Request
from security import hash_password
from time import now
from admin import Admin, Administrator

database Notes on sqlite(":memory:") {
    table Book {
        name: String
    }
    table Note {
        slug: String
        title: String
        secret: Bool = false
        book: Book
    }
}

admin = Admin(Notes, per_page = 2, history = true)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])

@admin.table(Book)
class BookAdmin {
    related: List<String> = ["Note.book"]
}

@admin.table(Note)
class NoteAdmin {
    groups: Map<String, List<String>> = Map("Address" -> ["slug"])

    fun can_view(by: Administrator, note: Note) -> Bool {
        !note.secret
    }

    fun can_delete(by: Administrator, note: Note) -> Bool {
        note.title != "Keep"
    }
}

atomic {
    book = Book.create(name = "Blue")!
    for i in 1..=6 {
        Note.create(slug = "n{i}", title = "Note {i}", secret = i % 2 == 0, book_id = book.id)!
    }
    Note.create(slug = "keep", title = "Keep", book_id = book.id)!
    Note.create(slug = "sum", title = "=1+1, \"two\"", book_id = book.id)!
    AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
}
signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")

fun ask(method: String, url: String, headers: Map<String, String>, body: String = "") -> () ! TextError {
    answer = app.test(Request(method, "/admin/api{url}", headers, body.to_bytes()))
    print("{method} {url} {answer.status} {answer.text()!}")
}

ask("GET", "/note", headers)!
ask("GET", "/note?page=3", headers)!
ask("GET", "/note/ids", headers)!
ask("GET", "/note/ids?search=Note", headers)!
ask("GET", "/note/export?sort=id", headers)!
ask("GET", "/note/export?ids=1,2,3", headers)!
ask("GET", "/-/home", headers)!
ask("POST", "/note", headers, "\{\"slug\": \"x\", \"title\": \"  \", \"book_id\": 1}")!
ask("PUT", "/book/1", headers, "\{\"name\": \"Red\"}")!
ask("PUT", "/book/1", headers, "\{\"name\": \"Red\"}")!
ask("DELETE", "/book/1", headers)!
ask("POST", "/note/delete", headers, "\{\"ids\": [1, 7]}")!
ask("GET", "/note", headers)!
ask("POST", "/note/delete", headers, "\{\"ids\": [1, 3]}")!
ask("GET", "/note", headers)!
for change in AdminChange.all()! {
    print("{change.who} {change.done} {change.table_name} {change.row_id} {change.label} {change.fields}")
}
"#;

/// A schema in its own file, an admin program and a seed script without
/// the admin, as in issues #96 and #97.
fn schema_and_programs(work: &Path, migrated: bool) {
    let migrate = if migrated {
        "    migrate on open\n"
    } else {
        ""
    };
    std::fs::write(
        work.join("schema.dst"),
        format!(
            "from sql import sqlite\n\ndatabase Blog on sqlite(\"blog.db\") {{\n{migrate}    table Post {{\n        title: String\n    }}\n}}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        work.join("app.dst"),
        r#"from server import Server, sessions
from http import Request
from admin import Admin
from schema import Blog, Post

admin = Admin(Blog)
app = Server(admin = admin, middleware = [sessions("change this secret, 32 characters or more")])

@app.get("/count")
fun count() -> String {
    match Post.count() {
        Failure(error) => error.to_string()
        found => "{found}"
    }
}

print(app.test(Request.get("/count")).text()!)
"#,
    )
    .unwrap();
    std::fs::write(
        work.join("seed.dst"),
        "from schema import Post\n\nPost.create(\"Hello\")!\nprint(Post.count()!)\n",
    )
    .unwrap();
}

#[test]
fn migrations_make_the_admins_accounts_table() {
    let work = work("migrations");
    schema_and_programs(&work, true);
    let made = dst(&work, &["migrations", "make", "app.dst"]);
    assert!(made.status.success(), "{}", text(&made));
    let first = std::fs::read_to_string(work.join("migrations/Blog/0001_initial.dst")).unwrap();
    assert!(first.contains("AdminUser"), "{first}");
    let checked = dst(&work, &["check", "app.dst"]);
    assert!(checked.status.success(), "{}", text(&checked));
    let again = dst(&work, &["migrations", "make", "app.dst"]);
    assert!(text(&again).contains("no changes"), "{}", text(&again));
    // A program without the admin accepts the migrations, and the database
    // it creates has the accounts table, which the admin then finds.
    let seeded = dst(&work, &["run", "seed.dst"]);
    assert_eq!(text(&seeded).trim(), "1", "{}", text(&seeded));
    let served = dst(&work, &["run", "app.dst"]);
    assert_eq!(text(&served).trim(), "1", "{}", text(&served));
    // The history, turned on later, is a migration of its own.
    turn_on_history(&work);
    let made = dst(&work, &["migrations", "make", "app.dst"]);
    assert!(made.status.success(), "{}", text(&made));
    let second = std::fs::read_dir(work.join("migrations/Blog"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("0002")
        })
        .unwrap();
    let second = std::fs::read_to_string(second).unwrap();
    assert!(second.contains("AdminChange"), "{second}");
    assert!(!second.contains("AdminUser"), "{second}");
    add_max(&work);
    let seeded = dst(&work, &["run", "seed.dst"]);
    assert_eq!(text(&seeded).trim(), "2", "{}", text(&seeded));
    let served = dst(&work, &["run", "app.dst"]);
    assert_eq!(text(&served).trim(), HISTORY_ON, "{}", text(&served));
}

/// Makes the admin of `app.dst` keep its history, and add a row.
fn turn_on_history(work: &Path) {
    let app = std::fs::read_to_string(work.join("app.dst")).unwrap();
    let app = app.replace("Admin(Blog)", "Admin(Blog, history = true)") + WITH_HISTORY;
    std::fs::write(work.join("app.dst"), app).unwrap();
}

/// Adds the account `WITH_HISTORY` signs in with.
fn add_max(work: &Path) {
    let added = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["admin", "user", "add", "app.dst", "max"])
        .env("DESTRIER_ADMIN_PASSWORD", "a long secret")
        .current_dir(work)
        .output()
        .expect("dst runs");
    assert!(added.status.success(), "{}", text(&added));
}

const WITH_HISTORY: &str = r#"signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
made = app.test(Request.post("/admin/api/post", "\{\"title\": \"New\"}").with(headers = headers))
print(made.status)
home = app.test(Request.get("/admin/api/-/home").with(headers = headers)).text()!
print(home.contains("\"done\":\"added\""))
"#;

const HISTORY_ON: &str = "2\n201\ntrue";

#[test]
fn a_database_made_without_the_admin_gets_its_accounts_table() {
    let work = work("seeded");
    schema_and_programs(&work, false);
    let seeded = dst(&work, &["run", "seed.dst"]);
    assert_eq!(text(&seeded).trim(), "1", "{}", text(&seeded));
    let served = dst(&work, &["run", "app.dst"]);
    assert_eq!(text(&served).trim(), "1", "{}", text(&served));
    // And the seed script still accepts the database, now with the table.
    let seeded = dst(&work, &["run", "seed.dst"]);
    assert_eq!(text(&seeded).trim(), "2", "{}", text(&seeded));
    // The history, turned on later, gets its table too.
    turn_on_history(&work);
    add_max(&work);
    let served = dst(&work, &["run", "app.dst"]);
    assert_eq!(text(&served).trim(), HISTORY_ON, "{}", text(&served));
}

#[test]
fn tables_may_refuse_new_rows_compute_columns_and_edit_in_the_list() {
    let work = work("shop");
    std::fs::write(work.join("shop.dst"), SHOP).unwrap();
    let ran = dst(&work, &["run", "shop.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = [
        r#"categories 200 {"rows":[{"row":{"id":1,"name":"Tea","slug":"tea"},"label":"Tea","labels":{},"can_edit":true,"can_delete":true,"many":{},"computed":{"items":"2"}}],"total":1,"page":1,"pages":1,"can_add":false}"#,
        r#"refused 403 {"message":"you may not add rows here","field":"","code":403}"#,
        r#"items 200 {"rows":[{"row":{"id":1,"name":"Green","price":4,"featured":false,"category_id":1},"#,
        r#"cheaper 200 {"row":{"id":1,"name":"Green","price":3,"featured":true,"category_id":1},"#,
        r#"free 422 {"message":"a price is more than 0","field":"price","code":422}"#,
    ];
    let lines: Vec<&str> = output.lines().collect();
    for wanted in expected {
        assert!(
            lines.iter().any(|line| line.starts_with(wanted)),
            "no line starting with {wanted}\n---\n{output}"
        );
    }
    // The page knows which columns are computed and which are edited
    // in the list, and which column is filled from which as a slug.
    let checked = dst(&work, &["check", "shop.dst"]);
    assert!(checked.status.success(), "{}", text(&checked));
}

const SHOP: &str = r#"from sql import sqlite, SqlError
from server import Server, sessions, Invalid
from http import Request
from security import hash_password
from time import now
from admin import Admin, Administrator

database Shop on sqlite(":memory:") {
    table Category {
        name: String
        slug: String = ""
    }
    table Item {
        name: String
        price: Int
        featured: Bool = false
        category: Category
    }
}

admin = Admin(Shop)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])

@admin.table(Category)
class CategoryAdmin {
    columns: List<String> = ["name", "slug", "items"]
    slugs: Map<String, String> = Map("slug" -> "name")
    labels: Map<String, String> = Map("items" -> "Items in it")

    fun label(category: Category) -> String {
        category.name
    }

    fun column_items(category: Category) -> String ! SqlError {
        "{Item.filter(Item.category_id == category.id).count()!}"
    }

    fun can_add(by: Administrator) -> Bool {
        false
    }
}

@admin.table(Item)
class ItemAdmin {
    columns: List<String> = ["name", "price", "featured"]
    editable: List<String> = ["price", "featured"]

    fun validate(item: Item) -> Item ! Invalid {
        if item.price <= 0 {
            fail Invalid("a price is more than 0", field = "price")
        }
        item
    }
}

atomic {
    tea = Category.create(name = "Tea", slug = "tea")!
    Item.create(name = "Green", price = 4, category_id = tea.id)!
    Item.create(name = "Black", price = 5, category_id = tea.id)!
    AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
}

fun line(name: String, answer: http.Response) -> () ! TextError {
    print("{name} {answer.status} {answer.text()!}")
}

signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
line("categories", app.test(Request.get("/admin/api/category").with(headers = headers)))!
line("refused", app.test(Request.post("/admin/api/category", "\{\"name\": \"Coffee\"}").with(headers = headers)))!
line("items", app.test(Request.get("/admin/api/item?sort=id").with(headers = headers)))!
line("cheaper", app.test(Request("PUT", "/admin/api/item/1", headers, "\{\"name\": \"Green\", \"price\": 3, \"featured\": true, \"category_id\": 1}".to_bytes())))!
line("free", app.test(Request("PUT", "/admin/api/item/2", headers, "\{\"name\": \"Black\", \"price\": 0, \"featured\": false, \"category_id\": 1}".to_bytes())))!
"#;

/// The page's side of `can_add`, `slugs`, `column_...` and `editable`.
#[test]
fn the_page_edits_in_the_list_and_fills_slugs() {
    let work = work("page-list");
    let program = r#"from admin import Schema, Table, Column, Views, Message, State, admin_state, admin_view, admin_update
from browser import Html, Fetched, Command, location_of, html_text
from json import Json

fun no_cell(table: String, field: String, row: Json) -> Html<Message>? {
    none
}

fun no_panel(table: String, row: Json) -> Html<Message>? {
    none
}

fun commands(run: List<Command<Message>>) -> String {
    fun shown(command: Command<Message>) -> String {
        match command {
            Command.Fetch { method, url, body, headers, done } => "{method} {url} {body}"
            _ => "other"
        }
    }
    run.map(shown).join(" | ")
}

fun slug(state: State) -> String {
    panel = state.panels.last() ?? return "no panel"
    panel.values.get("slug") ?? ""
}

items = Table("item", "Items", [
    Column("id", "Id", "int", false, true, "text", true, false),
    Column("name", "Name", "string", false, false, "text", false, false),
    Column("slug", "Slug", "string", false, true, "text", false, false, slug_from = "name"),
    Column("featured", "Featured", "bool", false, true, "text", false, false),
    Column("sold", "Sold", "computed", true, true, "text", true, true),
], ["name", "featured", "sold"], [], true, [], editable = ["featured"])
first = admin_state(Schema("Shop", [items]), Views(no_cell, no_panel))
opened = admin_update(first, Message.Opened(location_of("/admin?table=item")))
me = admin_update(opened.state, Message.Me(Fetched(200, "\{\"id\": 1, \"name\": \"max\"}")))
rows = "\{\"rows\": [\{\"row\": \{\"id\": 3, \"name\": \"Green tea\", \"slug\": \"green-tea\", \"featured\": false}, \"label\": \"Green tea\", \"labels\": \{}, \"can_edit\": true, \"can_delete\": true, \"computed\": \{\"sold\": \"12 sold\"}}], \"total\": 1, \"page\": 1, \"pages\": 1, \"can_add\": false}"
listed = admin_update(me.state, Message.Listed(Fetched(200, rows), "/admin/api/item?search=&sort=&page=1"))
html = html_text(admin_view(listed.state))
print("computed {html.contains("12 sold")} checkbox {html.contains("checkbox")} new {html.contains(">New<")}")
ticked = admin_update(listed.state, Message.ListEdit(3, "featured", "true"))
print(commands(ticked.run))
new = admin_update(listed.state, Message.New)
named = admin_update(new.state, Message.Edit("name", "Thé Vert"))
print("slug {slug(named.state)}")
own = admin_update(named.state, Message.Edit("slug", "mine"))
renamed = admin_update(own.state, Message.Edit("name", "Thé noir"))
print("kept {slug(renamed.state)}")
"#;
    std::fs::write(work.join("page.dst"), program).unwrap();
    let ran = dst_web_layer(&work, &["run", "page.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = "\
computed true checkbox true new false
PUT /admin/api/item/3 {\"name\":\"Green tea\",\"slug\":\"green-tea\",\"featured\":true}
slug the-vert
kept mine
";
    assert_eq!(output, expected);
}

/// `slugs` between plain and translated columns (issue #112): a plain slug
/// follows the default language of a translated column, a translated slug
/// follows the same language, and a plain column fills a translated slug's
/// default language.
#[test]
fn the_page_fills_slugs_from_translated_columns() {
    let work = work("page-translated-slugs");
    let program = r#"from admin import Schema, Table, Column, Views, Message, admin_state, admin_update
from browser import Html, location_of
from json import Json

fun no_cell(table: String, field: String, row: Json) -> Html<Message>? {
    none
}

fun no_panel(table: String, row: Json) -> Html<Message>? {
    none
}

languages = ["en", "fr"]
categories = Table("category", "Categories", [
    Column("id", "Id", "int", false, true, "text", true, false),
    Column("slug", "Slug", "string", false, false, "text", false, false, slug_from = "name"),
    Column("name", "Name", "translated", false, false, "text", false, false, variants = languages),
    Column("path", "Path", "translated", false, false, "text", false, false, variants = languages, slug_from = "name"),
    Column("code", "Code", "string", false, false, "text", false, false),
    Column("handle", "Handle", "translated", false, false, "text", false, false, variants = languages, slug_from = "code"),
], ["slug"], [], true, [])
first = admin_state(Schema("Blog", [categories]), Views(no_cell, no_panel))
opened = admin_update(first, Message.Opened(location_of("/admin?table=category")))
new = admin_update(opened.state, Message.New)

fun shown(state: admin.State) -> String {
    panel = state.panels.last() ?? return "no panel"
    values = panel.values
    fun value(key: String) -> String {
        "{key}={values.get(key) ?? ""}"
    }
    ["slug", "path:en", "path:fr", "handle:en", "handle:fr"].map(value).join(" ")
}

english = admin_update(new.state, Message.Edit("name:en", "Été à Tromsø"))
print("en {shown(english.state)}")
french = admin_update(english.state, Message.Edit("name:fr", "Hiver à Oslo"))
print("fr {shown(french.state)}")
coded = admin_update(french.state, Message.Edit("code", "Nord 2026"))
print("code {shown(coded.state)}")
own = admin_update(coded.state, Message.Edit("slug", "mine"))
again = admin_update(own.state, Message.Edit("name:en", "Automne"))
print("kept {shown(again.state)}")
"#;
    std::fs::write(work.join("page.dst"), program).unwrap();
    let ran = dst_web_layer(&work, &["run", "page.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    let expected = "\
en slug=ete-a-tromso path:en=ete-a-tromso path:fr= handle:en= handle:fr=
fr slug=ete-a-tromso path:en=ete-a-tromso path:fr=hiver-a-oslo handle:en= handle:fr=
code slug=ete-a-tromso path:en=ete-a-tromso path:fr=hiver-a-oslo handle:en=nord-2026 handle:fr=
kept slug=mine path:en=automne path:fr=hiver-a-oslo handle:en=nord-2026 handle:fr=
";
    assert_eq!(output, expected);
}

/// `./app admin user add <name>`: the built program adds accounts itself,
/// without `dst` or the source.
#[test]
fn the_built_program_adds_accounts() {
    let work = work("built-accounts");
    let program = r#"from sql import sqlite
from server import Server, sessions
from admin import Admin

database Blog on sqlite("blog.db") {
    table Author {
        name: String
    }
}

admin = Admin(Blog)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])

print("accounts: {AdminUser.count()!}")
"#;
    std::fs::write(work.join("blog.dst"), program).unwrap();
    let built = dst(&work, &["build", "blog.dst"]);
    assert!(built.status.success(), "{}", text(&built));
    let run = |arguments: &[&str], password: Option<&str>, input: &[u8]| {
        let mut command = Command::new(work.join("blog"));
        command
            .args(arguments)
            .current_dir(&work)
            .env_remove("DESTRIER_ADMIN_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(password) = password {
            command.env("DESTRIER_ADMIN_PASSWORD", password);
        }
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    };
    let added = run(&["admin", "user", "add", "max"], Some("a long secret"), b"");
    assert!(added.status.success(), "{}", text(&added));
    assert!(
        text(&added).contains("added the admin account `max`"),
        "{}",
        text(&added)
    );
    let piped = run(
        &["admin", "user", "add", "ana"],
        None,
        b"another password\n",
    );
    assert!(piped.status.success(), "{}", text(&piped));
    let short = run(&["admin", "user", "add", "bo"], None, b"short\n");
    assert!(!short.status.success());
    assert!(
        text(&short).contains("at least 8 characters"),
        "{}",
        text(&short)
    );
    let wrong = run(&["admin", "user"], None, b"");
    assert_eq!(wrong.status.code(), Some(2), "{}", text(&wrong));
    let normal = run(&[], None, b"");
    assert_eq!(text(&normal).trim(), "accounts: 2", "{}", text(&normal));
}

/// A `Uuid` column (spec item 147): the API writes it as text and reads it
/// with `Uuid.parse`, refusing a text that is not one.
#[test]
fn uuid_columns_are_text_in_the_api() {
    let work = work("uuids");
    let source = r#"from sql import sqlite, SqlError
from time import now
from server import Server, sessions
from http import Request
from security import hash_password
from admin import Admin
from uuid import Uuid

database Shop on sqlite(":memory:") {
    table Order {
        key: Uuid
        parent: Uuid?
    }
}

admin = Admin(Shop)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])

AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
headers = Map("cookie" -> cookie, "content-type" -> "application/json")
made = app.test(Request.post("/admin/api/order", "\{\"key\": \"0192F1C4-7E3A-7B1E-9C4D-5A6B7C8D9E0F\", \"parent\": null}").with(headers = headers))
made_body = made.text()!
print("made {made.status} {made_body}")
bad = app.test(Request.post("/admin/api/order", "\{\"key\": \"nope\"}").with(headers = headers))
print("bad {bad.status}")
listed = app.test(Request.get("/admin/api/order").with(headers = headers))
listed_body = listed.text()!
print("listed {listed_body.contains("0192f1c4-7e3a-7b1e-9c4d-5a6b7c8d9e0f")}")
"#;
    std::fs::write(work.join("shop.dst"), source).unwrap();
    let ran = dst(&work, &["run", "shop.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    assert!(
        output.contains(
            r#"made 201 {"row":{"id":1,"key":"0192f1c4-7e3a-7b1e-9c4d-5a6b7c8d9e0f","parent":null}"#
        ),
        "{output}"
    );
    assert!(output.contains("bad 422"), "{output}");
    assert!(output.contains("listed true"), "{output}");
    let _ = std::fs::remove_dir_all(&work);
}

/// A row is named by a text it must have, not by one with a default that
/// comes first (issue #449), and a table's `title` stands beside its class's
/// `label` method (issue #450).
#[test]
fn rows_are_named_by_the_text_they_must_have() {
    let work = work("names");
    std::fs::write(work.join("names.dst"), NAMES).unwrap();
    let ran = dst(&work, &["run", "names.dst"]);
    let output = text(&ran);
    assert!(ran.status.success(), "{output}");
    for wanted in [
        r#"tag [{"id":3,"label":"Tag 3"},{"id":2,"label":"go-lang"},{"id":1,"label":"Rust"}]"#,
        r#"mark [{"id":3,"label":"Mark 3"},{"id":2,"label":"Second"},{"id":1,"label":"star"}]"#,
        r#"post [{"id":1,"label":"«Hello»"}]"#,
    ] {
        assert!(
            output.lines().any(|line| line == wanted),
            "no line {wanted}\n---\n{output}"
        );
    }
}

const NAMES: &str = r#"from sql import sqlite
from server import Server, sessions
from http import Request
from security import hash_password
from time import now
from admin import Admin

database Blog on sqlite(":memory:") {
    table Tag {
        icon: String = ""
        slug: String
        name: String
    }
    table Mark {
        icon: String = ""
        note: String = ""
    }
    table Post {
        title: String
    }
}

admin = Admin(Blog)
app = Server(admin = admin, middleware = [sessions("0123456789012345678901234567890123456789")])

@admin.table(Post)
class PostAdmin {
    title: String = "Articles"

    fun label(post: Post) -> String {
        "«{post.title}»"
    }
}

atomic {
    Tag.create(slug = "rust", name = "Rust")!
    Tag.create(slug = "go-lang", name = "")!
    Tag.create(icon = "gear", slug = "", name = "")!
    Mark.create(icon = "star", note = "First")!
    Mark.create(note = "Second")!
    Mark.create()!
    Post.create(title = "Hello")!
    AdminUser.create(name = "max", password = hash_password("a long secret"), joined = now())!
}

signed = app.test(Request.post("/admin/api/sign-in", "\{\"name\": \"max\", \"password\": \"a long secret\"}"))
cookie = (signed.headers.get("set-cookie") ?? "").split(";").first() ?? ""
for table in ["tag", "mark", "post"] {
    answer = app.test(Request.get("/admin/api/{table}/choices").with(headers = Map("cookie" -> cookie)))
    print("{table} {answer.text()!}")
}
"#;
