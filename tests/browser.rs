//! Pages built with `mur build --target web`, run in Node with the small DOM
//! of tests/browser/page.mjs (the page's script, runtime/murmur.js, and the
//! WebAssembly program, as a browser runs them), and servers that build a
//! page in (`Server(frontend = ...)`).
//!
//! The browser build needs clang with the WebAssembly target, wasm-ld and
//! wasi-libc, and these tests need Node. Without them the tests that need
//! them print why and pass.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("murmur-browser-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    work
}

/// Copies a file or folder of examples/ into `work`.
fn copy(from: &Path, to: &Path) {
    if from.is_dir() {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            copy(&entry.path(), &to.join(entry.file_name()));
        }
    } else {
        std::fs::copy(from, to).unwrap();
    }
}

/// Whether the browser build's tools are here; says what is missing if not.
fn tools() -> bool {
    let node = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !node {
        eprintln!("skipped: Node is not installed");
        return false;
    }
    let work = work("tools");
    std::fs::write(work.join("hello.mur"), "print(\"hi\")\n").unwrap();
    let built = mur(&work, &["build", "--target", "web", "hello.mur"]);
    if !built.status.success() {
        eprintln!(
            "skipped: the browser build does not work here:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
        return false;
    }
    true
}

fn mur(folder: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mur"))
        .args(arguments)
        .current_dir(folder)
        .output()
        .expect("mur runs")
}

/// Builds `file` (in `folder`) for the web and runs the steps on its page;
/// the page's HTML after the start and after each step.
fn page(folder: &Path, file: &str, steps: &str) -> Vec<String> {
    page_at(folder, file, steps, "/")
}

/// Like [`page`], with the page opened at `url`.
fn page_at(folder: &Path, file: &str, steps: &str, url: &str) -> Vec<String> {
    let built = mur(folder, &["build", "--target", "web", file]);
    assert!(
        built.status.success(),
        "{file} does not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let path = folder.join(file);
    let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
    let output = path.with_file_name(format!("{stem}-web"));
    let ran = Command::new("node")
        .arg(root().join("tests/browser/page.mjs"))
        .arg(&output)
        .arg(&stem)
        .arg(steps)
        .arg(url)
        .output()
        .expect("node runs");
    assert!(
        ran.status.success(),
        "the page failed:\n{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    String::from_utf8_lossy(&ran.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn the_counter_counts() {
    if !tools() {
        return;
    }
    let work = work("counter");
    copy(
        &root().join("examples/counter.mur"),
        &work.join("counter.mur"),
    );
    let shown = page(
        &work,
        "counter.mur",
        r#"[{"click":"+"},{"click":"+"},{"click":"-"},{"click":"Reset"}]"#,
    );
    let counts: Vec<&str> = shown
        .iter()
        .map(|html| {
            html.split("<h1>")
                .nth(1)
                .and_then(|rest| rest.split("</h1>").next())
                .unwrap_or(html)
        })
        .collect();
    assert_eq!(
        counts,
        ["Count: 0", "Count: 1", "Count: 2", "Count: 1", "Count: 0"]
    );
    assert!(shown[0].contains("<button>+</button>"), "{}", shown[0]);
}

#[test]
fn the_notes_page_talks_to_its_server() {
    if !tools() {
        return;
    }
    let work = work("notes");
    copy(&root().join("examples/notes"), &work);
    let shown = page(
        &work,
        "web/app.mur",
        r#"[{"type":[0,"milk"]},{"submit":0,"wait":60},{"type":[0,"bread"]},{"submit":0,"wait":60},
            {"click":"x","wait":60},{"type":[0,"  "]},{"submit":0,"wait":60}]"#,
    );
    assert!(shown[0].contains("Notes (0)"), "{}", shown[0]);
    assert!(
        shown[1].contains("value=\"milk\""),
        "typing shows: {}",
        shown[1]
    );
    assert!(
        shown[2].contains("Notes (1)") && shown[2].contains("<span>milk</span>"),
        "{}",
        shown[2]
    );
    assert!(
        shown[2].contains("value=\"\""),
        "the draft is cleared: {}",
        shown[2]
    );
    assert!(
        shown[4].contains("Notes (2)") && shown[4].contains("<span>bread</span>"),
        "{}",
        shown[4]
    );
    assert!(
        shown[5].contains("Notes (1)") && !shown[5].contains("milk"),
        "removed: {}",
        shown[5]
    );
    assert!(
        shown[7].contains("could not add: 422"),
        "refused: {}",
        shown[7]
    );
}

#[test]
fn a_panic_in_update_is_shown_and_the_page_keeps_its_state() {
    if !tools() {
        return;
    }
    let work = work("panic");
    std::fs::write(
        work.join("boom.mur"),
        r#"from browser import Page, Html, Step, div, button, text, on_click

enum Msg {
    Add
    Boom
}

fun view(count: Int) -> Html<Msg> {
    div([], [text("{count}"), button([on_click(Msg.Add)], [text("add")]), button([on_click(Msg.Boom)], [text("boom")])])
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Add => Step(count + 1)
        Msg.Boom => panic("no more")
    }
}

Page(0, view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "boom.mur",
        r#"[{"click":"add"},{"click":"boom"},{"click":"add"}]"#,
    );
    assert!(shown[1].starts_with("<div>1"), "{}", shown[1]);
    assert!(
        shown[3].starts_with("<div>2"),
        "still answers: {}",
        shown[3]
    );
    assert!(
        shown.iter().any(|line| line == "problem: panic: no more"),
        "{shown:?}"
    );
}

#[test]
fn a_page_cannot_import_files() {
    let work = work("refused");
    std::fs::write(
        work.join("page.mur"),
        "from files import read_file\nprint(read_file(\"notes.txt\") ?? \"\")\n",
    )
    .unwrap();
    let built = mur(&work, &["build", "--target", "web", "page.mur"]);
    assert!(!built.status.success());
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(
        errors.contains("`files` is not available in the browser"),
        "{errors}"
    );
}

#[test]
fn a_page_run_natively_says_where_it_runs() {
    let ran = mur(&root().join("examples"), &["run", "counter.mur"]);
    assert_eq!(ran.status.code(), Some(1));
    let errors = String::from_utf8_lossy(&ran.stderr);
    assert!(errors.contains("a page runs in a browser"), "{errors}");
}

/// Sends a GET and gives the status line, the head and the body.
fn get(port: u16, path: &str) -> (String, String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let split = answer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a head");
    let head = String::from_utf8_lossy(&answer[..split]).into_owned();
    let status = head.lines().next().unwrap_or("").to_string();
    (status, head, answer[split + 4..].to_vec())
}

#[test]
fn a_server_serves_the_page_it_was_built_with() {
    if !tools() {
        return;
    }
    let work = work("embedded");
    copy(&root().join("examples/notes"), &work);
    // Any free port: the server says which.
    let program = std::fs::read_to_string(work.join("notes.mur"))
        .unwrap()
        .replace("app.serve(port = 8000)?", "app.serve(port = 0)?");
    std::fs::write(work.join("notes.mur"), program).unwrap();
    let built = mur(&work, &["build", "notes.mur"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // The page lives in the program: the folder it came from can go.
    std::fs::remove_dir_all(work.join("web")).unwrap();
    let mut child = Command::new(work.join("notes"))
        .current_dir(&work)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server starts");
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let first = lines.next().expect("a line").expect("text");
    let port: u16 = first
        .rsplit(':')
        .next()
        .and_then(|rest| rest.split(' ').next())
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in `{first}`"));
    let (status, head, body) = get(port, "/");
    assert!(status.contains("200"), "{status}");
    assert!(head.contains("text/html"), "{head}");
    assert!(String::from_utf8_lossy(&body).contains("run(\"app.wasm\""));
    let (status, head, body) = get(port, "/app.wasm");
    assert!(
        status.contains("200") && head.contains("application/wasm"),
        "{head}"
    );
    assert_eq!(&body[..4], b"\0asm");
    let (status, _, body) = get(port, "/murmur.js");
    assert!(
        status.contains("200")
            && String::from_utf8_lossy(&body).contains("export async function run")
    );
    let (status, _, body) = get(port, "/api/notes");
    assert!(status.contains("200"), "{status}");
    assert_eq!(body, b"[]");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn links_and_back_change_the_page_without_loading_it() {
    if !tools() {
        return;
    }
    let work = work("routes");
    copy(&root().join("tests/browser/routes.mur"), &work.join("routes.mur"));
    let shown = page(
        &work,
        "routes.mur",
        r#"[{"link":"Hello"},{"link":"Home"},{"link":"2024"},{"back":true},{"back":true},{"forward":true},
            {"click":"Open"},{"click":"Back"},{"link":"Notes"},{"link":"Elsewhere"},{"link":"Outside"}]"#,
    );
    let heading = |html: &String| {
        html.split("<h1>")
            .nth(1)
            .and_then(|rest| rest.split("</h1>").next())
            .unwrap_or(html)
            .to_string()
    };
    let headings: Vec<String> = shown.iter().map(heading).collect();
    assert_eq!(
        headings,
        [
            "Home",
            "at /blog/hello%20world",
            "Post: hello world",
            "at /",
            "Home",
            "at /archive/2024?page=2",
            "Archive 2024, page 2",
            "at /",
            "Home",
            "at /blog/hello%20world",
            "Post: hello world",
            "at /",
            "Home",
            // `go` from update, then `back()`.
            "Post: by-code",
            "Home",
            // A fragment of the same page: no new view, the browser scrolls.
            "at /#notes",
            "Home",
            // Not one of the page's URLs: the browser loads it.
            "load http://localhost:8000/elsewhere",
            "Home",
            "load https://example.com/",
            "Home",
        ],
        "{shown:#?}"
    );
    // `opened` ran at the start and for each change of URL.
    assert!(shown[0].contains("visits 1 at /<"), "{}", shown[0]);
    assert!(shown[2].contains("visits 2 at /blog/{slug}"), "{}", shown[2]);
    // The built folder loads its files from the root, and has a 404.html.
    let folder = work.join("routes-web");
    let index = std::fs::read_to_string(folder.join("index.html")).unwrap();
    assert!(index.contains("from \"/murmur.js\"") && index.contains("run(\"/routes.wasm\""), "{index}");
    assert_eq!(std::fs::read_to_string(folder.join("404.html")).unwrap(), index);
}

#[test]
fn a_page_opened_at_a_deep_link_shows_that_route() {
    if !tools() {
        return;
    }
    let work = work("deep-link");
    copy(&root().join("tests/browser/routes.mur"), &work.join("routes.mur"));
    let shown = page_at(&work, "routes.mur", r#"[{"link":"Home"}]"#, "/blog/a%2Fb?x=1");
    assert!(shown[0].contains("<h1>Post: a/b</h1>"), "{}", shown[0]);
    assert_eq!(shown[1], "at /");
    let shown = page_at(&work, "routes.mur", "[]", "/archive/abc");
    assert_eq!(shown[0], "<h1>Not found</h1>");
}

/// A GET asking for HTML, as a browser's.
fn get_html(port: u16, path: &str) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: localhost\r\naccept: text/html,*/*;q=0.8\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let split = answer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a head");
    let head = String::from_utf8_lossy(&answer[..split]).into_owned();
    (head.lines().next().unwrap_or("").to_string(), answer[split + 4..].to_vec())
}

#[test]
fn a_server_serves_a_page_with_routes_at_each_route() {
    if !tools() {
        return;
    }
    let work = work("routes-server");
    std::fs::create_dir_all(work.join("web")).unwrap();
    copy(&root().join("tests/browser/routes.mur"), &work.join("web/routes.mur"));
    std::fs::write(
        work.join("site.mur"),
        "from server import Server\n\napp = Server(frontend = \"web/routes.mur\")\n\n@app.get(\"/api/hello\")\nfun hello() -> String {\n    \"hi\"\n}\n\napp.serve(port = 0)?\n",
    )
    .unwrap();
    let built = mur(&work, &["build", "site.mur"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(work.join("site"))
        .current_dir(&work)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server starts");
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let first = lines.next().expect("a line").expect("text");
    let port: u16 = first
        .rsplit(':')
        .next()
        .and_then(|rest| rest.split(' ').next())
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in `{first}`"));
    // The page at its routes, a final `/` or not.
    for path in ["/", "/blog/hello", "/blog/hello/", "/archive/2024?page=2"] {
        let (status, body) = get_html(port, path);
        assert!(status.contains("200"), "{path}: {status}");
        assert!(
            String::from_utf8_lossy(&body).contains("run(\"/routes.wasm\""),
            "{path}"
        );
    }
    // Elsewhere, the page with a 404: it shows its view for unknown URLs.
    let (status, body) = get_html(port, "/nowhere/at/all");
    assert!(status.contains("404"), "{status}");
    assert!(String::from_utf8_lossy(&body).contains("routes.wasm"));
    // The server's own routes come first, and clients that don't ask for
    // HTML get the server's answers.
    let (status, body) = get_html(port, "/api/hello");
    assert!(status.contains("200"), "{status}");
    assert_eq!(body, b"\"hi\"");
    let (status, _, body) = get(port, "/blog/hello");
    assert!(status.contains("404"), "{status}");
    assert!(String::from_utf8_lossy(&body).contains("detail"));
    let (status, _, _) = get(port, "/#routes");
    assert!(status.contains("404"), "{status}");
    let _ = child.kill();
    let _ = child.wait();
}
