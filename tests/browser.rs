//! Pages built with `dst build --target web`, run in Node with the small DOM
//! of tests/browser/page.mjs (the page's script, runtime/destrier.js, and the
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

#[path = "support/websocket.rs"]
mod websocket;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-browser-{name}-{}", std::process::id()));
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
/// Checked once: the tests run at the same time and would share its folder.
fn tools() -> bool {
    static HERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HERE.get_or_init(check_tools)
}

fn check_tools() -> bool {
    let node = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !node {
        eprintln!("skipped: Node is not installed");
        return false;
    }
    let work = work("tools");
    std::fs::write(work.join("hello.dst"), "print(\"hi\")\n").unwrap();
    let built = dst(&work, &["build", "--target", "web", "hello.dst"]);
    if !built.status.success() {
        eprintln!(
            "skipped: the browser build does not work here:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
        return false;
    }
    true
}

/// (The browser module's own programs here use the web layer under
/// widgets, which programs do not import: spec item 203.)
fn dst(folder: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .env("DESTRIER_WEB_LAYER", "1")
        .current_dir(folder)
        .output()
        .expect("dst runs")
}

/// `html` without the widgets' stylesheet (the one each app writes, not a
/// page's own) and class names: what the page
/// shows, as the tests compare it.
fn bare(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<style>@layer ui{body{margin:0}:root{--ui-") {
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find("</style>")
            .map_or("", |end| &rest[start + end + "</style>".len()..]);
    }
    out.push_str(rest);
    let mut bare = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(start) = rest.find(" class=\"ui-") {
        bare.push_str(&rest[..start]);
        let after = &rest[start + " class=\"".len()..];
        rest = after.find('"').map_or("", |end| &after[end + 1..]);
    }
    bare.push_str(rest);
    bare
}

/// Builds `file` (in `folder`) for the web and runs the steps on its page;
/// the page's HTML after the start and after each step.
fn page(folder: &Path, file: &str, steps: &str) -> Vec<String> {
    let mut shown = page_with(folder, file, steps, None, "/");
    shown.retain(|line| !line.starts_with("network: "));
    shown
}

/// Like [`page`], with the page opened at `url`.
fn page_at(folder: &Path, file: &str, steps: &str, url: &str) -> Vec<String> {
    let mut shown = page_with(folder, file, steps, None, url);
    shown.retain(|line| !line.starts_with("network: "));
    shown
}

/// Like [`page`], the page holding `replay` as a rendered page does, and
/// opened at `url`.
fn page_with(
    folder: &Path,
    file: &str,
    steps: &str,
    replay: Option<&str>,
    url: &str,
) -> Vec<String> {
    let built = dst(folder, &["build", "--target", "web", file]);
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
        .args(replay)
        .env("PAGE_URL", url)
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
        .map(|line| if raw() { line.to_string() } else { bare(line) })
        .collect()
}

thread_local! {
    /// Whether [`page_with`] keeps the widgets' stylesheet and class names.
    static RAW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn raw() -> bool {
    RAW.with(std::cell::Cell::get)
}

/// Like [`page`], with the HTML as the page has it, stylesheet included.
fn page_raw(folder: &Path, file: &str, steps: &str) -> Vec<String> {
    RAW.with(|raw| raw.set(true));
    let shown = page(folder, file, steps);
    RAW.with(|raw| raw.set(false));
    shown
}

#[test]
fn the_counter_counts() {
    if !tools() {
        return;
    }
    let work = work("counter");
    copy(
        &root().join("examples/counter.dst"),
        &work.join("counter.dst"),
    );
    let shown = page(
        &work,
        "counter.dst",
        r#"[{"click":"+"},{"click":"+"},{"click":"-"},{"click":"Reset"}]"#,
    );
    let shown: Vec<String> = shown.iter().map(|html| bare(html)).collect();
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
    assert!(
        shown[0].contains(r#"<button type="button"><span>+</span></button>"#),
        "{}",
        shown[0]
    );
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
        "web/app.dst",
        r#"[{"type":[0,"milk"]},{"click":"Add","wait":60},{"type":[0,"bread"]},{"click":"Add","wait":60},
            {"click":"x","wait":60},{"type":[0,"  "]},{"click":"Add","wait":60}]"#,
    );
    let shown: Vec<String> = shown.iter().map(|html| bare(html)).collect();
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

/// A page's websocket (the browser's own, through runtime/destrier.js):
/// texts sent before it opened go out once it has, every event reaches
/// `update`, and a socket that cannot connect ends with `Closed`.
#[test]
fn a_page_talks_on_a_websocket() {
    if !tools() {
        return;
    }
    let work = work("socket");
    let base = websocket::serve();
    std::fs::write(
        work.join("talk.dst"),
        format!(
            r##"from ui import App, Ui, Step, SocketEvent, column, button, text, open_socket, send_socket, close_socket

enum Msg {{
    Join
    Fail
    Heard {{ event: SocketEvent }}
}}

fun view(heard: List<String>) -> Ui<Msg> {{
    column {{
        button("Join", on_click = Msg.Join)
        button("Fail", on_click = Msg.Fail)
        text(heard.join(", "))
    }}
}}

fun update(heard: List<String>, message: Msg) -> Step<List<String>, Msg> {{
    match message {{
        Msg.Join => Step(heard, [open_socket("{base}/echo", Msg.Heard, protocols = ["talk"]), send_socket("{base}/echo", "hello")])
        Msg.Fail => Step(heard, [open_socket("ws://127.0.0.1:1/nobody", Msg.Heard)])
        Msg.Heard {{ event }} => match event {{
            SocketEvent.Opened {{ protocol }} => Step(heard.append("opened {{protocol}}"))
            SocketEvent.Received {{ text }} => if text == "hello" {{
                Step(heard.append(text), [close_socket("{base}/echo")])
            }} else {{
                Step(heard.append(text))
            }}
            SocketEvent.ReceivedBytes {{ bytes }} => Step(heard)
            SocketEvent.Closed {{ code, reason }} => Step(heard.append("closed {{code}}"))
        }}
    }}
}}

nothing: List<String> = []
App(nothing, view, update).start()
"##
        ),
    )
    .unwrap();
    let shown = page(
        &work,
        "talk.dst",
        r#"[{"click":"Join","wait":2500},{"click":"Fail","wait":1500}]"#,
    );
    assert!(
        shown[1].contains("opened talk, auth: none, hello, closed 1000"),
        "{}",
        shown[1]
    );
    assert!(
        shown[2].contains("closed 1000, closed 1006"),
        "{}",
        shown[2]
    );
}

#[test]
fn a_panic_in_update_is_shown_and_the_page_keeps_its_state() {
    if !tools() {
        return;
    }
    let work = work("panic");
    std::fs::write(
        work.join("boom.dst"),
        r#"from browser import Page, Html, Step, div, button

enum Msg {
    Add
    Boom
}

fun view(count: Int) -> Html<Msg> {
    div {
        "{count}"
        button(on_click = Msg.Add) { "add" }
        button(on_click = Msg.Boom) { "boom" }
    }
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
        "boom.dst",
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
fn a_page_built_for_the_web_has_its_html_ready() {
    if !tools() {
        return;
    }
    let work = work("ready");
    std::fs::write(
        work.join("site.dst"),
        r#"from browser import Page, Html, Step, Head, div, h1, p, title, set_meta, meta

enum Msg {
    Nothing
}

fun view(name: String) -> Html<Msg> {
    div {
        h1 { "Hello, {name} & co" }
        p { "A small site." }
    }
}

fun update(name: String, message: Msg) -> Step<String, Msg> {
    Step(name)
}

print("starting")
head = Head(title = "Site", tags = [meta("description", "static"), meta("author", "Max")])
start = [title("Max's <site>"), set_meta("description", "rendered"), set_meta("og:title", "Max")]
Page("Max", view, update, run = start, head = head, paths = ["/", "/about/", "/blog/first"]).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let folder = work.join("site-web");
    let index = bare(&std::fs::read_to_string(folder.join("index.html")).unwrap());
    assert!(
        index.contains(
            "<div id=\"app\"><div><h1>Hello, Max &amp; co</h1><p>A small site.</p></div></div>"
        ),
        "{index}"
    );
    assert!(
        index.contains("<title>Max's &lt;site&gt;</title>"),
        "{index}"
    );
    assert!(!index.contains("<title>Site</title>"), "{index}");
    // The head's tags, with the ones the first commands set.
    assert!(
        index.contains(r#"<meta name="description" content="rendered">"#)
            && !index.contains("static"),
        "{index}"
    );
    assert!(
        index.contains(r#"<meta name="author" content="Max">"#),
        "{index}"
    );
    assert!(
        index.contains(r#"<meta property="og:title" content="Max">"#),
        "{index}"
    );
    assert!(index.contains("from \"./destrier.js\""), "{index}");
    let about = bare(&std::fs::read_to_string(folder.join("about/index.html")).unwrap());
    assert!(
        about.contains("from \"../destrier.js\"") && about.contains("run(\"../site.wasm\""),
        "{about}"
    );
    let post = bare(&std::fs::read_to_string(folder.join("blog/first/index.html")).unwrap());
    assert!(
        post.contains("from \"../../destrier.js\"") && post.contains("Hello, Max"),
        "{post}"
    );
    // The program's prints are not part of the page.
    assert!(!index.contains("starting"), "{index}");

    // The browser's first view replaces the ready-made one.
    let ran = Command::new("node")
        .arg(root().join("tests/browser/page.mjs"))
        .arg(&folder)
        .arg("site")
        .arg("[]")
        .output()
        .expect("node runs");
    let shown = String::from_utf8_lossy(&ran.stdout);
    assert!(
        shown
            .lines()
            .any(|line| line.starts_with("<div><h1>Hello, Max &amp; co</h1>")),
        "{shown}"
    );
}

/// What is typed and clicked in a page's ready-made HTML, before its program
/// is there, reaches the program (issue #438).
#[test]
fn a_page_keeps_what_was_done_before_its_program_runs() {
    if !tools() {
        return;
    }
    let work = work("early");
    std::fs::write(
        work.join("join.dst"),
        r#"from browser import Page, Html, Step, div, p, button, input, form, textarea

enum Msg {
    Named { name: String }
    Noted { note: String }
    Ticked { on: Bool }
    Joined
    Sent
}

class State {
    name: String = "guest"
    note: String = ""
    ready: Bool = false
    joined: Int = 0
    sent: Int = 0
}

fun view(state: State) -> Html<Msg> {
    div {
        input(value = state.name, on_input = Msg.Named)
        input(kind = "checkbox", checked = state.ready, on_check = Msg.Ticked)
        textarea(value = state.note, on_input = Msg.Noted)
        button(on_click = Msg.Joined) { "Join" }
        button(on_click = Msg.Joined) { "Joined {state.joined}" }
        form(on_submit = Msg.Sent) {
            button(kind = "submit") { "Send" }
        }
        p { "{state.name} {state.note} {state.ready} {state.joined} {state.sent}" }
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Named { name } => Step(state.with(name = name))
        Msg.Noted { note } => Step(state.with(note = note))
        Msg.Ticked { on } => Step(state.with(ready = on))
        Msg.Joined => Step(state.with(joined = state.joined + 1))
        Msg.Sent => Step(state.with(sent = state.sent + 1))
    }
}

Page(State(), view, update).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "join.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let folder = work.join("join-web");
    // The page keeps the clicks itself, before anything is loaded.
    let index = std::fs::read_to_string(folder.join("index.html")).unwrap();
    let (before, _) = index.split_once("<div id=\"app\">").unwrap();
    assert!(before.contains("globalThis.destrierEarly"), "{index}");
    let shown = |early: &str| {
        let ran = Command::new("node")
            .arg(root().join("tests/browser/page.mjs"))
            .arg(&folder)
            .arg("join")
            .arg("[]")
            .env("PAGE_EARLY", early)
            .output()
            .expect("node runs");
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        String::from_utf8_lossy(&ran.stdout).to_string()
    };
    let done = shown(
        r#"[{"type": [2, "hello"]}, {"type": [0, "Ada"]}, {"tick": 1}, {"click": "Join"}, {"click": "Join"}, {"submit": 0}]"#,
    );
    assert!(done.contains("<p>Ada hello true 2 1</p>"), "{done}");
    assert!(
        done.contains("early focus input in the page true"),
        "{done}"
    );
    // The first click changes what the second button says: the second click
    // was not meant for what it says now.
    let once = shown(r#"[{"click": "Joined 0"}, {"click": "Joined 0"}]"#);
    assert!(once.contains("<p>guest  false 1 0</p>"), "{once}");
    // Nothing done: the page as it starts.
    let none = shown("[]");
    assert!(none.contains("<p>guest  false 0 0</p>"), "{none}");
}

/// The items of a `reorderable_list` move with the keys in a page: the focus
/// follows the item, and its new place is said (issue #482).
#[test]
fn a_list_is_put_in_order_in_a_page() {
    if !tools() {
        return;
    }
    let work = work("reorder");
    std::fs::write(
        work.join("gifts.dst"),
        r#"from ui import App, Step, Ui, column, reorderable_list, reordered, text

class State {
    gifts: List<String>
}

enum Msg {
    Moved { from: Int, to: Int }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Moved { from, to } => Step(State(reordered(state.gifts, from, to)))
    }
}

fun same(gift: String) -> String {
    gift
}

fun row(gift: String) -> Ui<Msg> {
    text(gift)
}

fun view(state: State) -> Ui<Msg> {
    column {
        text("order: {state.gifts.join(" ")}")
        reorderable_list(state.gifts, row, Msg.Moved, label = same, key = same)
    }
}

App(State(["Lamp", "Book", "Vase"]), view, update).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "gifts.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = Command::new("node")
        .arg(root().join("tests/browser/page.mjs"))
        .arg(work.join("gifts-web"))
        .arg("gifts")
        .arg(r#"[{"grip": [0, "ArrowDown"]}, {"grip": [2, "Home"]}, {"grip": [2, "ArrowDown"]}]"#)
        .output()
        .expect("node runs");
    let page = String::from_utf8_lossy(&ran.stdout);
    let told: Vec<&str> = page
        .lines()
        .flat_map(|line| match line.split_once("order: ") {
            Some((_, rest)) => rest.split('<').next(),
            None => line.starts_with("said: ").then_some(line),
        })
        .collect();
    assert_eq!(
        told,
        [
            "Lamp Book Vase",
            "said: Move Lamp, 2 of 3; focus: Move Lamp, 2 of 3",
            "Book Lamp Vase",
            "said: Move Vase, 1 of 3; focus: Move Vase, 1 of 3",
            "Vase Book Lamp",
            "said: nothing; focus: Move Lamp, 3 of 3",
            "Vase Book Lamp",
        ],
        "{page}\n{}",
        String::from_utf8_lossy(&ran.stderr)
    );
}

/// The arrow keys move the focus among the buttons of a grid with
/// `arrow_keys` in a page, and scroll it elsewhere (issue #499).
#[test]
fn arrow_keys_go_through_a_grid_in_a_page() {
    if !tools() {
        return;
    }
    let work = work("arrows");
    std::fs::write(
        work.join("board.dst"),
        r#"from ui import App, Step, Ui, button, column, grid

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(message)
}

fun view(state: Int) -> Ui<Int> {
    column {
        grid(columns = 3, arrow_keys = true) {
            for place in 0..9 {
                button("b{place}", on_click = place, enabled = place != 4)
            }
        }
        button("after", on_click = 9)
    }
}

App(0, view, update).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "board.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let steps = r#"[
        {"board": [3, 0, "ArrowRight", "ArrowRight", "ArrowRight"]},
        {"board": [3, 3, "ArrowRight"]},
        {"board": [3, 1, "ArrowDown"]},
        {"board": [3, 5, "ArrowUp", "ArrowLeft"]},
        {"board": [3, 5, "Home"]},
        {"board": [3, 5, "End"]},
        {"board": [3, 5, "Enter"]},
        {"board": [3, 9, "ArrowUp"]}
    ]"#;
    let ran = Command::new("node")
        .arg(root().join("tests/browser/page.mjs"))
        .arg(work.join("board-web"))
        .arg("board")
        .arg(steps)
        .output()
        .expect("node runs");
    let page = String::from_utf8_lossy(&ran.stdout);
    let told: Vec<&str> = page
        .lines()
        .filter(|line| line.starts_with("focus: "))
        .collect();
    assert_eq!(
        told,
        [
            "focus: b2; kept: 3",
            "focus: b5; kept: 1",
            "focus: b7; kept: 1",
            "focus: b1; kept: 2",
            "focus: b0; kept: 1",
            "focus: b8; kept: 1",
            "focus: b5; kept: 0",
            "focus: after; kept: 0",
        ],
        "{page}\n{}",
        String::from_utf8_lossy(&ran.stderr)
    );
}

/// The arrows go on from a button of a board turned off, or gone, since it
/// took the focus (issue #512).
#[test]
fn arrow_keys_go_on_after_a_button_is_played() {
    if !tools() {
        return;
    }
    let work = work("played");
    std::fs::write(
        work.join("board.dst"),
        r#"from ui import App, Step, Ui, button, grid

fun update(played: List<Int>, place: Int) -> Step<List<Int>, Int> {
    Step(if place == 8 { [8] } else { played.append(place) })
}

fun view(played: List<Int>) -> Ui<Int> {
    // Playing the last one leaves only eight.
    grid(columns = 3, arrow_keys = true) {
        for place in 0..(if played.contains(8) { 8 } else { 9 }) {
            button("b{place}", on_click = place, enabled = !played.contains(place))
        }
    }
}

App([4], view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "board.dst",
        r#"[
            {"board": [3, 3, "click"]},
            {"board": [3, 5, "click", "ArrowUp"]},
            {"board": [3, 1, "click", "ArrowDown"]},
            {"board": [3, 7, "click", "Home"]},
            {"board": [3, 8, "click", "ArrowLeft"]}
        ]"#,
    );
    let told: Vec<&str> = shown
        .iter()
        .filter(|line| line.starts_with("focus: "))
        .map(String::as_str)
        .collect();
    assert_eq!(
        told,
        [
            "focus: nothing; kept: 0",
            "focus: b2; kept: 1",
            // (Nothing is right under it: the nearest further down.)
            "focus: b7; kept: 1",
            "focus: b0; kept: 1",
            "focus: b7; kept: 1",
        ],
        "{shown:?}"
    );
}

/// The colors of `theme()` in a drawing's scene are those of the theme in use
/// (issue #510), and a drawing with `on_wheel` keeps the wheel (issue #511).
#[test]
fn a_page_drawing_follows_the_theme_and_hears_the_wheel() {
    if !tools() {
        return;
    }
    let work = work("drawing_theme");
    let source = |events: &str| {
        format!(
            r##"from ui import App, Step, Theme, Ui, column, drawing, text, theme
from graphics import Color, Point, scene

enum Msg {{
    Turned {{ at: Point, by: Point }}
}}

fun view(said: String) -> Ui<Msg> {{
    column {{
        drawing(scene(background = theme().primary) {{}}, width = 100.0, height = 50.0{events})
        text(said)
    }}
}}

fun update(said: String, message: Msg) -> Step<String, Msg> {{
    match message {{
        Msg.Turned {{ at, by }} => Step("at {{at.x}} {{at.y}} by {{by.x}} {{by.y}}")
    }}
}}

light = Theme(primary = Color.hex("#ff0000"))
App("still", view, update, theme = light, dark_theme = Theme(primary = Color.hex("#00ff00"))).start()
"##
        )
    };
    std::fs::write(work.join("wheel.dst"), source(", on_wheel_at = Msg.Turned")).unwrap();
    let shown = page(
        &work,
        "wheel.dst",
        r#"[{"theme":"light"},{"theme":"dark"},{"wheel":[30,20,1,-50]}]"#,
    );
    assert_eq!(shown[1], "background: 1.00 0.00 0.00 1.00", "{shown:?}");
    assert_eq!(shown[2], "background: 0.00 1.00 0.00 1.00", "{shown:?}");
    assert_eq!(shown[3], "kept: true", "{shown:?}");
    assert!(shown[4].contains("at 30.0 20.0 by 1.0 -50.0"), "{shown:?}");
    std::fs::write(work.join("still.dst"), source("")).unwrap();
    let shown = page(&work, "still.dst", r#"[{"wheel":[30,20,1,-50]}]"#);
    assert_eq!(shown[1], "kept: false", "{shown:?}");
    assert!(shown[2].contains("still"), "{shown:?}");
}

/// A content security policy without `'unsafe-inline'` lets the scripts of
/// the server's own pages run, with no hash written in the app (issue #501).
#[test]
fn a_policy_names_the_scripts_of_a_page() {
    if !tools() {
        return;
    }
    let work = work("policy");
    std::fs::create_dir_all(work.join("web")).unwrap();
    copy(
        &root().join("tests/browser/blog.dst"),
        &work.join("web/blog.dst"),
    );
    let program = BLOG_SERVER
        .replace("text_response,", "text_response, security_headers,")
        .replace(
            "app = Server(frontend = \"web/blog.dst\")",
            r#"app = Server(
    frontend = "web/blog.dst",
    middleware = [security_headers("default-src 'self'; script-src 'self' 'wasm-unsafe-eval'")],
)"#,
        );
    std::fs::write(work.join("site.dst"), program).unwrap();
    let built = dst(&work, &["build", "site.dst"]);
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
    let given = "content-security-policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'";
    // Rendered for the request, one starting its program and one keeping
    // the clicks made before.
    let (_, head, body) = get_html_head(port, "/blog/hello");
    let hashes = destrier::head::script_hashes(&String::from_utf8_lossy(&body));
    assert_eq!(hashes.len(), 2, "{}", String::from_utf8_lossy(&body));
    let policy = head
        .lines()
        .find(|line| line.starts_with("content-security-policy"))
        .expect("a policy");
    assert!(policy.starts_with(given), "{policy}");
    for hash in &hashes {
        assert!(policy.contains(hash), "{policy}\n{hash}");
    }
    // What is not a page has the policy as written.
    let (_, head, _) = get(port, "/blog.wasm");
    assert!(head.lines().any(|line| line == given), "{head}");
    let _ = child.kill();
    let _ = child.wait();
}

/// A browser writes a slider's value its own way, `3` where the page has
/// `3.0`: that is not a change someone made (issue #451).
#[test]
fn a_slider_nobody_touched_early_tells_nothing() {
    if !tools() {
        return;
    }
    let work = work("early-slider");
    std::fs::write(
        work.join("level.dst"),
        r#"from ui import App, Step, Ui, column, slider, text

class State {
    level: Float
    changes: Int = 0
}

enum Msg {
    Level { level: Float }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Level { level } => Step(State(level = level, changes = state.changes + 1))
    }
}

fun view(state: State) -> Ui<Msg> {
    column {
        slider(state.level, on_change = Msg.Level, minimum = 1.0, maximum = 5.0, label = "Level")
        text("at {state.level}, changed {state.changes} times")
    }
}

App(State(level = 3.0), view, update).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "level.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    for (early, expected) in [
        ("[]", "at 3.0, changed 0 times"),
        (r#"[{"type": [0, "5"]}]"#, "at 5.0, changed 1 times"),
    ] {
        let ran = Command::new("node")
            .arg(root().join("tests/browser/page.mjs"))
            .arg(work.join("level-web"))
            .arg("level")
            .arg("[]")
            .env("PAGE_EARLY", early)
            .output()
            .expect("node runs");
        let page = String::from_utf8_lossy(&ran.stdout);
        assert!(
            ran.status.success() && page.contains(expected),
            "no `{expected}` after {early}:\n{page}\n{}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }
}

#[test]
fn a_page_path_must_be_one_a_folder_can_hold() {
    if !tools() {
        return;
    }
    let work = work("bad-path");
    std::fs::write(
        work.join("bad.dst"),
        r#"from browser import Page, Html, Step, text

fun view(count: Int) -> Html<Int> {
    text("{count}")
}

fun update(count: Int, message: Int) -> Step<Int, Int> {
    Step(count + message)
}

Page(0, view, update, paths = ["/", "/../etc"]).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "bad.dst"]);
    assert!(!built.status.success());
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(
        errors.contains("`/../etc` in the page's `paths` is not a path to render"),
        "{errors}"
    );
}

#[test]
fn a_rendered_page_replays_its_first_fetches() {
    if !tools() {
        return;
    }
    let work = work("replay");
    copy(&root().join("examples/notes"), &work);
    // What the server gave when it rendered the page.
    let replay = r#"[{"method":"GET","url":"/api/notes","body":"","status":200,"text":"[{\"id\":7,\"text\":\"from the server \u003c3\"}]"}]"#;
    let shown = page_with(
        &work,
        "web/app.dst",
        r#"[{"type":[0,"milk"]},{"click":"Add","wait":60}]"#,
        Some(replay),
        "/",
    );
    let shown: Vec<String> = shown.iter().map(|html| bare(html)).collect();
    assert!(
        shown[0].contains("Notes (1)") && shown[0].contains("<span>from the server &lt;3</span>"),
        "the first state is the rendered one: {}",
        shown[0]
    );
    // Later fetches go to the network: the fake server has only "milk".
    assert!(
        shown[2].contains("<span>milk</span>") && !shown[2].contains("from the server"),
        "{}",
        shown[2]
    );
    assert_eq!(
        shown.last().map(String::as_str),
        Some("network: 2"),
        "{shown:?}"
    );
}

#[test]
fn unsafe_html_puts_markup_in_as_it_is_and_follows_the_state() {
    if !tools() {
        return;
    }
    let work = work("unsafe-html");
    std::fs::write(
        work.join("post.dst"),
        r#"from browser import Page, Html, Step, div, button, unsafe_html, on_click

enum Msg {
    Next
    Plain
    Picked
}

class Blog {
    post: Int = 0
    plain: Bool = false
    picked: Int = 0
}

fun view(blog: Blog) -> Html<Msg> {
    bodies = ["<p>First <em>post</em></p>", "<h2>Second</h2><p>a <a href=\"/x\">link</a></p>"]
    body: Html<Msg> = if blog.plain {
        div(classes = "post") { "<p>escaped</p>" }
    } else {
        unsafe_html(bodies.get(blog.post) ?? "", classes = "post")
    }
    div {
        body
        unsafe_html("<b>Pick</b>", tag = "button", attributes = [on_click(Msg.Picked)])
        button(on_click = Msg.Next) { "Next" }
        button(on_click = Msg.Plain) { "Plain" }
        "picked {blog.picked}"
    }
}

fun update(blog: Blog, message: Msg) -> Step<Blog, Msg> {
    match message {
        Msg.Next => Step(blog.with(post = (blog.post + 1) % 2))
        Msg.Plain => Step(blog.with(plain = !blog.plain))
        Msg.Picked => Step(blog.with(picked = blog.picked + 1))
    }
}

Page(Blog(), view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "post.dst",
        r#"[{"click":"Next"},{"click":"Pick"},{"click":"Plain"},{"click":"Plain"}]"#,
    );
    let post = |html: &str| {
        html.split("<div class=\"post\">")
            .nth(1)
            .and_then(|rest| rest.split("</div>").next())
            .unwrap_or(html)
            .to_string()
    };
    assert_eq!(post(&shown[0]), "<p>First <em>post</em></p>");
    // A new markup replaces the old one.
    assert_eq!(
        post(&shown[1]),
        "<h2>Second</h2><p>a <a href=\"/x\">link</a></p>"
    );
    // The element's own event works, and the handlers after it keep their numbers.
    assert!(
        shown[2].contains("<button><b>Pick</b></button>"),
        "{}",
        shown[2]
    );
    assert!(shown[2].ends_with("picked 1</div>"), "{}", shown[2]);
    // Markup and children swap both ways.
    assert_eq!(post(&shown[3]), "&lt;p&gt;escaped&lt;/p&gt;");
    assert_eq!(
        post(&shown[4]),
        "<h2>Second</h2><p>a <a href=\"/x\">link</a></p>"
    );
}

#[test]
fn svg_elements_are_made_in_the_svg_namespace() {
    if !tools() {
        return;
    }
    let work = work("svg");
    std::fs::write(
        work.join("icon.dst"),
        r#"from browser import Page, Html, Step, div, button, element, attribute
from browser import svg, g, path, circle, rect, svg_text

enum Msg {
    Toggle
}

fun icon(round: Bool) -> Html<Msg> {
    shape = if round {
        circle(attributes = [attribute("cx", "12"), attribute("r", "10")])
    } else {
        path(d = "M2 2 L22 22")
    }
    svg(view_box = "0 0 24 24", width = "24") {
        g(fill = "currentColor", stroke_width = "2") {
            shape
            rect(height = "4")
        }
        svg_text { "hi" }
        element("foreignObject") { div { "html" } }
    }
}

fun view(round: Bool) -> Html<Msg> {
    div {
        icon(round)
        button(on_click = Msg.Toggle) { "toggle" }
    }
}

fun update(round: Bool, message: Msg) -> Step<Bool, Msg> {
    Step(!round)
}

Page(false, view, update).start()
"#,
    )
    .unwrap();
    let shown = page(&work, "icon.dst", r#"[{"click":"toggle"}]"#);
    // The fake DOM writes `xmlns` where an element's namespace is not its
    // parent's: the `svg` and all inside it are SVG, the `foreignObject`'s
    // children HTML again, and attribute names keep their case.
    let svg = "http://www.w3.org/2000/svg";
    let html = "http://www.w3.org/1999/xhtml";
    assert_eq!(
        shown[0],
        format!(
            r#"<div><svg xmlns="{svg}" viewBox="0 0 24 24" width="24"><g fill="currentColor" stroke-width="2"><path d="M2 2 L22 22"></path><rect height="4"></rect></g><text>hi</text><foreignObject><div xmlns="{html}">html</div></foreignObject></svg><button>toggle</button></div>"#
        )
    );
    // A shape that replaces another inside the drawing is SVG too.
    assert!(
        shown[1].contains(
            r#"<g fill="currentColor" stroke-width="2"><circle cx="12" r="10"></circle>"#
        ),
        "{}",
        shown[1]
    );
}

#[test]
fn a_form_is_read_into_a_class_when_sent() {
    if !tools() {
        return;
    }
    let work = work("form");
    std::fs::write(
        work.join("signup.dst"),
        r#"from browser import Page,
    Html,
    Step,
    FormProblem,
    form,
    input,
    textarea,
    select,
    option,
    button,
    aside

class Signup {
    email: String
    age: Int
    plan: String
    news: Bool
    bio: String? = none
    tags: List<String> = []
}

enum Msg {
    Sent { signup: Signup }
    Invalid { problems: List<FormProblem> }
}

fun problem_text(each: FormProblem) -> String {
    "{each.field}: {each.message}"
}

fun view(shown: String) -> Html<Msg> {
    form(on_submit_form = Msg.Sent, on_invalid = Msg.Invalid) {
        input(name = "email")
        input(name = "age", kind = "number")
        textarea(name = "bio")
        select(name = "plan", value = "Pro") {
            option(value = "Free") { "Free" }
            option(value = "Pro") { "Pro" }
        }
        select(name = "tags", multiple = true) {
            option { "a" }
            option { "b" }
        }
        input(name = "news", kind = "checkbox")
        button { "Send" }
        aside { shown }
    }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Sent { signup } => Step(
            "{signup.email} {signup.age} {signup.bio ?? "-"} {signup.plan} {signup.tags.join("+")} {signup.news}",
        )
        Msg.Invalid { problems } => Step(problems.map(problem_text).join("; "))
    }
}

Page("", view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "signup.dst",
        r#"[{"fill":["email","a@b.c"]},{"fill":["age","41"]},{"fill":["tags",["a","b"]]},{"tick":"news"},{"submit":0},
            {"fill":["plan","Free"]},{"fill":["bio","hi"]},{"tick":"news"},{"fill":["tags",[]]},{"submit":0},
            {"fill":["age","old"]},{"submit":0}]"#,
    );
    let aside = |at: usize| {
        let text = &shown[at];
        let start = text.find("<aside>").unwrap() + "<aside>".len();
        text[start..text.find("</aside>").unwrap()].to_string()
    };
    // The select's `value` chose its option once the options were there.
    assert!(
        shown[0].contains(r#"<option value="Pro" selected>"#),
        "{}",
        shown[0]
    );
    assert_eq!(aside(5), "a@b.c 41 - Pro a+b true");
    assert_eq!(aside(10), "a@b.c 41 hi Free  false");
    assert_eq!(aside(12), "age: expected a whole number, found text");
}

#[test]
fn a_page_cannot_import_files() {
    let work = work("refused");
    std::fs::write(
        work.join("page.dst"),
        "from files import read_file\nprint(read_file(\"notes.txt\") ?? \"\")\n",
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "page.dst"]);
    assert!(!built.status.success());
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(
        errors.contains("`files` is not available in the browser"),
        "{errors}"
    );
}

#[test]
fn a_page_knows_the_browsers_time_zone() {
    // Issue #213: a page has no zone files; `Zone.local()` and
    // `Zone.named` ask the browser's own database.
    let work = work("zones");
    std::fs::write(
        work.join("clock.dst"),
        r#"from ui import App, Ui, Step, column, text
from time import Zone, Instant

fun shown(zone: Zone) -> String {
    summer = Instant(1782928800 * 1000000000).in_zone(zone)
    winter = Instant(1768500000 * 1000000000).in_zone(zone)
    "{zone.name}: {summer} {winter}"
}

fun view(count: Int) -> Ui<Int> {
    local = match Zone.local() {
        Failure(error) => error.to_string()
        zone => shown(zone)
    }
    paris = match Zone.named("Europe/Paris") {
        Failure(error) => error.to_string()
        zone => shown(zone)
    }
    mars = match Zone.named("Mars/Olympus") {
        Failure(error) => error.to_string()
        zone => zone.name
    }
    column {
        text(local)
        text(paris)
        text(mars)
    }
}

fun update(count: Int, message: Int) -> Step<Int, Int> {
    Step(count + message)
}

App(0, view, update).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "clock.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = Command::new("node")
        .arg(root().join("tests/browser/page.mjs"))
        .arg(work.join("clock-web"))
        .arg("clock")
        .arg("[]")
        .env("TZ", "America/Toronto")
        .env("PAGE_URL", "/")
        .output()
        .expect("node runs");
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let shown = bare(
        String::from_utf8_lossy(&ran.stdout)
            .lines()
            .next()
            .unwrap_or(""),
    );
    assert_eq!(
        shown,
        "<div><div><span>America/Toronto: 2026-07-01T14:00:00-04:00 2026-01-15T13:00:00-05:00</span>\
         <span>Europe/Paris: 2026-07-01T20:00:00+02:00 2026-01-15T19:00:00+01:00</span>\
         <span>unknown time zone `Mars/Olympus`: the browser does not know this time zone</span>\
         </div></div>"
    );
}

#[test]
fn a_page_run_natively_says_where_it_runs() {
    // (An app of the `ui` module opens a window instead.)
    let work = work("native-page");
    std::fs::write(
        work.join("page.dst"),
        r#"from browser import Page, Html, Step, text

fun view(count: Int) -> Html<Int> {
    text("{count}")
}

fun update(count: Int, message: Int) -> Step<Int, Int> {
    Step(count + message)
}

Page(0, view, update).start()
"#,
    )
    .unwrap();
    let ran = dst(&work, &["run", "page.dst"]);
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

/// Sends a POST with a JSON body; gives the status line.
fn post(port: u16, path: &str, body: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer.lines().next().unwrap_or("").to_string()
}

#[test]
fn a_server_serves_the_page_it_was_built_with() {
    if !tools() {
        return;
    }
    let work = work("embedded");
    copy(&root().join("examples/notes"), &work);
    // Any free port: the server says which.
    let program = std::fs::read_to_string(work.join("notes.dst"))
        .unwrap()
        .replace("app.serve(port = 8000)!", "app.serve(port = 0)!");
    std::fs::write(work.join("notes.dst"), program).unwrap();
    std::fs::write(
        work.join("notes.json"),
        r#"{"items": [{"id": 1, "text": "from disk"}]}"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "notes.dst"]);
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
    let page = bare(&String::from_utf8_lossy(&body));
    assert!(page.contains("run(\"/app.wasm\""), "{page}");
    // Rendered for this request, after the page's first fetch to this
    // server, which the page holds for the browser.
    assert!(page.contains("<span>from disk</span>"), "{page}");
    assert!(page.contains("<h1>Notes (1)</h1>"), "{page}");
    assert!(page.contains("id=\"destrier-replay\""), "{page}");
    assert!(page.contains(r#""url":"/api/notes""#), "{page}");
    // A note added since shows on the next request.
    post(port, "/api/notes", r#"{"text": "added later"}"#);
    let (_, _, body) = get(port, "/");
    let page = bare(&String::from_utf8_lossy(&body));
    assert!(
        page.contains("<span>added later</span>") && page.contains("Notes (2)"),
        "{page}"
    );
    let (status, head, body) = get(port, "/app.wasm");
    assert!(
        status.contains("200") && head.contains("application/wasm"),
        "{head}"
    );
    assert_eq!(&body[..4], b"\0asm");
    let (status, _, body) = get(port, "/destrier.js");
    assert!(
        status.contains("200")
            && bare(&String::from_utf8_lossy(&body)).contains("export async function run")
    );
    let (status, _, body) = get(port, "/api/notes");
    assert!(status.contains("200"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("added later"));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_page_sets_its_head() {
    if !tools() {
        return;
    }
    let work = work("head");
    copy(
        &root().join("tests/browser/head.dst"),
        &work.join("head.dst"),
    );
    let shown = page(
        &work,
        "head.dst",
        r#"[{"head":1},{"click":"rename"},{"head":1}]"#,
    );
    let index = bare(&std::fs::read_to_string(work.join("head-web/index.html")).unwrap());
    for expected in [
        "<html lang=\"fr\">",
        "<title>Maxime · Portfolio</title>",
        "<meta name=\"description\" content=\"Développeur &amp; &lt;auteur&gt;\">",
        "<meta property=\"og:title\" content=\"Maxime\">",
        "<link rel=\"icon\" href=\"/favicon.png\">",
        "<link rel=\"preconnect\" href=\"https://fonts.gstatic.com\" crossorigin>",
        "<link rel=\"stylesheet\" href=\"https://fonts.googleapis.com/css2?family=Inter&amp;display=swap\">",
        "<script src=\"https://cdn.tailwindcss.com\"></script>",
        "<script>tailwind.config = { theme: {} }</script>",
        "<style>body { margin: 0 }</style>\n  </head>",
    ] {
        assert!(index.contains(expected), "no {expected} in:\n{index}");
    }
    // The head's tags come before the page's script.
    assert!(index.find("cdn.tailwindcss.com") < index.find("destrier.js"));
    // At run time: the title and meta commands.
    assert_eq!(shown[1], "title:  head: ", "{shown:?}");
    assert_eq!(
        shown[3],
        "title: Renamed head: <meta name=\"description\" content=\"changed\"></meta>\
         <meta property=\"og:image\" content=\"/a.png\"></meta> lang: nb",
        "{shown:?}"
    );
}

#[test]
fn a_page_has_its_icon_and_fonts_from_the_first_paint() {
    // Issue #405: `asset` in the head, and the fonts of the theme in it.
    if !tools() {
        return;
    }
    let work = work("head-files");
    let font = root().join("runtime/fonts/DejaVuSans-subset.ttf");
    std::fs::create_dir_all(work.join("fonts")).unwrap();
    copy(&font, &work.join("fonts/brand.ttf"));
    std::fs::write(work.join("icon.png"), b"\x89PNG").unwrap();
    std::fs::write(
        work.join("page.dst"),
        r#"from ui import App, Ui, Step, Theme, Font, Head, text, icon
from graphics import asset

favicon = "data:image/png;base64,{asset("icon.png").to_base64()}"

fun branded(late: String) -> Theme {
    Theme(
        font = "Brand",
        fonts = [
            Font("Brand", asset("fonts/brand.ttf"), weight = 700, italic = true),
            Font(late, asset("fonts/brand.ttf")),
        ],
    )
}

@app.route("/")
fun home(state: Int) -> Ui<Int> {
    text("home")
}

@app.route("/about/us")
fun about(state: Int) -> Ui<Int> {
    text("about")
}

fun view(state: Int) -> Ui<Int> {
    text("hi")
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(message)
}

app = App(0, view, update, theme = branded("Late"), head = Head(title = "x", tags = [icon(favicon)]))
app.start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "page.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = work.join("page-web");
    assert_eq!(
        std::fs::read(out.join("page-font-1.ttf")).unwrap(),
        std::fs::read(&font).unwrap()
    );
    // A font whose name only the program knows is loaded as it runs.
    assert!(!out.join("page-font-2.ttf").exists());
    for (file, root) in [
        ("index.html", "./"),
        ("about/us/index.html", "../../"),
        ("404.html", "/"),
    ] {
        let html = std::fs::read_to_string(out.join(file)).unwrap();
        for expected in [
            "<link rel=\"icon\" href=\"data:image/png;base64,iVBORw==\">".to_string(),
            format!(
                "<link rel=\"preload\" href=\"{root}page-font-1.ttf\" as=\"font\" type=\"font/ttf\" crossorigin>"
            ),
            format!(
                "@font-face{{font-family:\"Brand\";src:url(\"{root}page-font-1.ttf\");font-weight:700;font-style:italic;font-display:block}}</style>\n  </head>"
            ),
        ] {
            assert!(html.contains(&expected), "no {expected} in {file}:\n{html}");
        }
    }
}

#[test]
fn a_line_break_in_the_address_stays_in_its_part() {
    // Issue #402: it ended the address, and the rest became the origin.
    if !tools() {
        return;
    }
    let work = work("address-lines");
    std::fs::write(
        work.join("page.dst"),
        r#"from ui import App, Location, Step, Ui, text

enum Msg {
    Opened { place: Location }
}

fun update(at: Location, message: Msg) -> Step<Location, Msg> {
    match message {
        Msg.Opened { place } => Step(place)
    }
}

fun view(at: Location) -> Ui<Msg> {
    song = (at.query.get("song") ?? "none").replace("\n", "|").replace("\r", "/")
    text("{song}, {at.query.get("last") ?? "none"}, {at.fragment.replace("\n", "|")}, {at.origin}")
}

App(Location("/"), view, update, opened = Msg.Opened).start()
"#,
    )
    .unwrap();
    let shown = page_at(
        &work,
        "page.dst",
        "[]",
        "/?song=one%0Atwo%0D&last=yes#a%0Ab",
    );
    assert!(
        shown[0].contains(">one|two/, yes, a|b, http://localhost:8000<"),
        "{shown:?}"
    );
}

#[test]
fn a_page_without_a_head_gets_the_default_one() {
    if !tools() {
        return;
    }
    let work = work("no-head");
    copy(
        &root().join("examples/counter.dst"),
        &work.join("counter.dst"),
    );
    let built = dst(&work, &["build", "--target", "web", "counter.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let index = bare(&std::fs::read_to_string(work.join("counter-web/index.html")).unwrap());
    assert!(index.contains("<html lang=\"en\">"), "{index}");
    assert!(
        index.contains("<title>counter</title>\n  </head>"),
        "{index}"
    );
}

#[test]
fn a_head_known_only_at_run_time_is_refused() {
    let work = work("late-head");
    std::fs::write(
        work.join("page.dst"),
        r#"from browser import Page, Html, Step, Head, div, script

fun view(count: Int) -> Html<Int> {
    div { "{count}" }
}

fun update(count: Int, message: Int) -> Step<Int, Int> {
    Step(count)
}

fun named(end: String = "e") -> String {
    "lat{end}"
}

Page(0, view, update, head = Head(title = named())).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "page.dst"]);
    assert!(!built.status.success());
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(
        errors.contains("a page's head is written into index.html when the page is built")
            && errors.contains("named()"),
        "{errors}"
    );
    std::fs::write(
        work.join("page.dst"),
        r#"from browser import Page, Html, Step, Head, div, inline_script

fun view(count: Int) -> Html<Int> {
    div { "{count}" }
}

fun update(count: Int, message: Int) -> Step<Int, Int> {
    Step(count)
}

Page(0, view, update, head = Head(tags = [inline_script("x = '</script>'")])).start()
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "page.dst"]);
    assert!(!built.status.success());
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(errors.contains("cannot hold `</script`"), "{errors}");
}

#[test]
fn links_and_back_change_the_page_without_loading_it() {
    if !tools() {
        return;
    }
    let work = work("routes");
    copy(
        &root().join("tests/browser/routes.dst"),
        &work.join("routes.dst"),
    );
    let shown = page(
        &work,
        "routes.dst",
        r#"[{"link":"Hello"},{"link":"Home"},{"link":"2024"},{"back":true},{"back":true},{"forward":true},
            {"click":"Open"},{"click":"Back"},{"link":"Notes"},{"link":"Guide"},{"link":"Home"},
            {"link":"Elsewhere"},{"link":"Outside"}]"#,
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
            // A `{path...}` route: the rest of the path, its `/` kept.
            "at /docs/guide/start%20here",
            "Docs: guide - start here",
            "at /",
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
    assert!(
        shown[2].contains("visits 2 at /blog/{slug}"),
        "{}",
        shown[2]
    );
    // The built folder has a 404.html for deep links on static hosts, which
    // loads its files from the root.
    let folder = work.join("routes-web");
    let missing = bare(&std::fs::read_to_string(folder.join("404.html")).unwrap());
    assert!(
        missing.contains("from \"/destrier.js\"") && missing.contains("run(\"/routes.wasm\""),
        "{missing}"
    );
    // `/` is rendered ahead from its route, after `opened`.
    let index = bare(&std::fs::read_to_string(folder.join("index.html")).unwrap());
    assert!(
        index.contains("<h1>Home</h1><p>visits 1 at /</p>"),
        "{index}"
    );
}

#[test]
fn a_page_opened_at_a_deep_link_shows_that_route() {
    if !tools() {
        return;
    }
    let work = work("deep-link");
    copy(
        &root().join("tests/browser/routes.dst"),
        &work.join("routes.dst"),
    );
    let shown = page_at(
        &work,
        "routes.dst",
        r#"[{"link":"Home"}]"#,
        "/blog/a%2Fb?x=1",
    );
    assert!(shown[0].contains("<h1>Post: a/b</h1>"), "{}", shown[0]);
    assert_eq!(shown[1], "at /");
    let shown = page_at(&work, "routes.dst", "[]", "/archive/abc");
    assert_eq!(shown[0], "<div><h1>Not found</h1></div>");
    // The rest of the path, each part decoded.
    let shown = page_at(&work, "routes.dst", "[]", "/docs/a/b%20c/d%2Fe");
    assert!(
        shown[0].contains("<h1>Docs: a - b c - d/e</h1>"),
        "{}",
        shown[0]
    );
    // A Uuid part: a Uuid, or no match.
    let shown = page_at(
        &work,
        "routes.dst",
        "[]",
        "/items/0190f5a8-7b3c-7d4e-8f00-123456789abc",
    );
    assert!(shown[0].contains("<h1>Item v7</h1>"), "{}", shown[0]);
    let shown = page_at(&work, "routes.dst", "[]", "/items/not-a-uuid");
    assert_eq!(shown[0], "<div><h1>Not found</h1></div>");
}

/// The page server of `tests/browser/blog.dst`: a post's text, 404 for
/// `gone`, and a new address for `old`.
const BLOG_SERVER: &str = r#"from server import Server, text_response, json_response
from http import Response

app = Server(frontend = "web/blog.dst")

@app.get("/api/paths")
fun paths() -> Response {
    json_response(200, "[\"/blog/hello\", \"/blog/old\"]")
}

@app.get("/api/posts/{slug}")
fun post(slug: String) -> Response {
    if slug == "gone" {
        text_response(404, "no such post")
    } else if slug == "old" {
        text_response(200, "moved:/blog/new")
    } else {
        text_response(200, "the text of {slug}")
    }
}

app.serve(port = 0)!
"#;

/// A GET asking for HTML, as a browser's.
fn get_html(port: u16, path: &str) -> (String, Vec<u8>) {
    let (status, _, body) = get_html_head(port, path);
    (status, body)
}

/// A GET asking for HTML: the status line, the whole head and the body.
fn get_html_head(port: u16, path: &str) -> (String, String, Vec<u8>) {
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
    (
        head.lines().next().unwrap_or("").to_string(),
        head.clone(),
        answer[split + 4..].to_vec(),
    )
}

#[test]
fn a_server_renders_a_deep_link_with_its_content() {
    if !tools() {
        return;
    }
    let work = work("routes-content");
    std::fs::create_dir_all(work.join("web")).unwrap();
    copy(
        &root().join("tests/browser/blog.dst"),
        &work.join("web/blog.dst"),
    );
    std::fs::write(work.join("site.dst"), BLOG_SERVER).unwrap();
    let built = dst(&work, &["build", "site.dst"]);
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
    // What a search engine sees at /blog/hello: the route opened, its
    // fetch made against this server, and the title and meta it set.
    let (status, body) = get_html(port, "/blog/hello");
    assert!(status.contains("200"), "{status}");
    let page = bare(&String::from_utf8_lossy(&body));
    assert!(
        page.contains("<h1>Post hello</h1><p>the text of hello</p>"),
        "{page}"
    );
    assert!(
        page.contains("<title>Post: the text of hello</title>"),
        "{page}"
    );
    assert!(
        page.contains(r#"<meta name="description" content="the text of hello">"#),
        "{page}"
    );
    assert!(page.contains(r#""url":"/api/posts/hello""#), "{page}");
    let (_, body) = get_html(port, "/blog/second");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("<p>the text of second</p>"));
    // A post the server does not have: the page's `status(404)`, with its
    // not-found view, so search engines do not index it.
    let (status, head, body) = get_html_head(port, "/blog/gone");
    assert!(status.contains("404"), "{status}");
    assert!(!head.to_lowercase().contains("location:"), "{head}");
    let page = bare(&String::from_utf8_lossy(&body));
    assert!(page.contains("<h1>Not found</h1>"), "{page}");
    assert!(page.contains("<title>Not found</title>"), "{page}");
    // A page that forgets `status(404)`: its fetch's 404 makes the answer a
    // 404 anyway, not a soft 404.
    let (status, _, body) = get_html_head(port, "/plain/gone");
    assert!(status.contains("404"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("<h1>Not found</h1>"));
    let (status, _, _) = get_html_head(port, "/plain/hello");
    assert!(status.contains("200"), "{status}");
    // A post that moved: `status(301)` then `replace(url)` is a redirect.
    let (status, head, _) = get_html_head(port, "/blog/old");
    assert!(status.contains("301"), "{status}");
    assert!(
        head.to_lowercase().contains("location: /blog/new\r\n")
            || head.to_lowercase().ends_with("location: /blog/new"),
        "{head}"
    );
    // The same page built as static files, its posts and their content
    // fetched from this server (`--api`), the paths from `paths_from`.
    let built = dst(
        &work,
        &[
            "build",
            "--target",
            "web",
            "--api",
            &format!("http://127.0.0.1:{port}"),
            "web/blog.dst",
        ],
    );
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let post =
        bare(&std::fs::read_to_string(work.join("web/blog-web/blog/hello/index.html")).unwrap());
    assert!(
        post.contains("<h1>Post hello</h1><p>the text of hello</p>"),
        "{post}"
    );
    assert!(
        post.contains("<title>Post: the text of hello</title>"),
        "{post}"
    );
    let moved =
        bare(&std::fs::read_to_string(work.join("web/blog-web/blog/old/index.html")).unwrap());
    assert!(
        moved.contains(r#"<meta http-equiv="refresh" content="0; url=/blog/new">"#),
        "{moved}"
    );
    let _ = child.wait();
}

#[test]
fn middleware_runs_for_the_frontend() {
    if !tools() {
        return;
    }
    let work = work("watched");
    std::fs::create_dir_all(work.join("web")).unwrap();
    copy(
        &root().join("tests/browser/blog.dst"),
        &work.join("web/blog.dst"),
    );
    let program = BLOG_SERVER
        .replace("text_response,", "text_response, security_headers,")
        .replace("import Response", "import Request, Response")
        .replace(
            "app = Server(frontend = \"web/blog.dst\")",
            r#"app = Server(frontend = "web/blog.dst", middleware = [security_headers()])

@app.middleware
fun watch(request: Request, next: (Request) -> Response) -> Response {
    response = next(request)
    response.with(headers = response.headers.with("x-saw", "{response.status}"))
}"#,
        );
    std::fs::write(work.join("site.dst"), program).unwrap();
    let built = dst(&work, &["build", "site.dst"]);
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
    // A page rendered for the request, with its own status.
    for (path, code, text) in [
        ("/blog/hello", 200, "<p>the text of hello</p>"),
        ("/blog/gone", 404, "<h1>Not found</h1>"),
    ] {
        let (status, head, body) = get_html_head(port, path);
        let head = head.to_lowercase();
        assert!(status.contains(&code.to_string()), "{status}");
        assert!(head.contains(&format!("x-saw: {code}")), "{head}");
        assert!(head.contains("x-frame-options: deny"), "{head}");
        // The default policy would keep the page's program from starting.
        assert!(!head.contains("content-security-policy"), "{head}");
        assert!(!head.contains("x-destrier-file"), "{head}");
        let page = bare(&String::from_utf8_lossy(&body));
        assert!(page.contains(text), "{page}");
    }
    let (status, head, _) = get_html_head(port, "/blog/old");
    let head = head.to_lowercase();
    assert!(status.contains("301"), "{status}");
    assert!(head.contains("location: /blog/new"), "{head}");
    assert!(head.contains("x-saw: 301"), "{head}");
    // Its program, and a route's answer.
    let (status, head, body) = get(port, "/blog.wasm");
    assert!(
        status.contains("200") && head.contains("x-saw: 200"),
        "{head}"
    );
    assert_eq!(&body[..4], b"\0asm");
    let (_, head, body) = get(port, "/api/posts/hello");
    let head = head.to_lowercase();
    assert!(head.contains("x-saw: 200"), "{head}");
    assert!(head.contains("content-security-policy"), "{head}");
    assert_eq!(body, b"the text of hello");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_static_build_renders_paths_from_a_data_folder() {
    if !tools() {
        return;
    }
    let work = work("static-data");
    copy(
        &root().join("tests/browser/blog.dst"),
        &work.join("blog.dst"),
    );
    let posts = work.join("content/api/posts");
    std::fs::create_dir_all(&posts).unwrap();
    std::fs::write(
        work.join("content/api/paths.json"),
        r#"["/blog/hello", "/blog/second", "/blog/old", "/blog/older"]"#,
    )
    .unwrap();
    // Moved posts: one to a post that is built, one to one that is not.
    std::fs::write(posts.join("old.json"), "moved:/blog/hello").unwrap();
    std::fs::write(posts.join("older.json"), "moved:/blog/lost").unwrap();
    std::fs::write(posts.join("hello.json"), "the text of hello").unwrap();
    // A file named as the path is, without `.json`.
    std::fs::write(posts.join("second"), "plain").unwrap();
    // `paths_from` needs somewhere to fetch from.
    let alone = dst(&work, &["build", "--target", "web", "blog.dst"]);
    let said = String::from_utf8_lossy(&alone.stderr);
    assert!(
        !alone.status.success() && said.contains("`/api/paths`") && said.contains("--data"),
        "{said}"
    );
    let built = dst(
        &work,
        &["build", "--target", "web", "--data", "content", "blog.dst"],
    );
    let said = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{said}");
    // A redirect to a path the build does not hold, and data the site
    // will not have, are said.
    assert!(
        said.contains("`/blog/older` redirects to `/blog/lost`") && !said.contains("`/blog/old` "),
        "{said}"
    );
    assert!(said.contains("--copy-data"), "{said}");
    let folder = work.join("blog-web");
    let redirects = std::fs::read_to_string(folder.join("_redirects")).unwrap();
    assert!(
        redirects.contains("/blog/old /blog/hello 301\n")
            && redirects.contains("/blog/older /blog/lost 301\n"),
        "{redirects}"
    );
    assert!(!folder.join("api").exists());
    let post = bare(&std::fs::read_to_string(folder.join("blog/hello/index.html")).unwrap());
    assert!(
        post.contains("<h1>Post hello</h1><p>the text of hello</p>"),
        "{post}"
    );
    assert!(
        post.contains(r#"<meta name="description" content="the text of hello">"#),
        "{post}"
    );
    // The answers go with the page, for the browser to start from.
    assert!(post.contains(r#""url":"/api/posts/hello""#), "{post}");
    let second = bare(&std::fs::read_to_string(folder.join("blog/second/index.html")).unwrap());
    assert!(second.contains("<p>plain</p>"), "{second}");
    // With the site's address, and the data copied for later fetches:
    // `hello.json` is also `hello`, the path a static host answers.
    let built = dst(
        &work,
        &[
            "build",
            "--target",
            "web",
            "--data",
            "content",
            "--copy-data",
            "--site",
            "https://example.com",
            "blog.dst",
        ],
    );
    let said = String::from_utf8_lossy(&built.stderr);
    assert!(
        built.status.success() && !said.contains("--copy-data"),
        "{said}"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("api/posts/hello")).unwrap(),
        "the text of hello"
    );
    assert!(folder.join("api/posts/hello.json").is_file());
    assert!(folder.join("api/posts/second").is_file());
    let moved = bare(&std::fs::read_to_string(folder.join("blog/old/index.html")).unwrap());
    assert!(
        moved.contains(r#"<link rel="canonical" href="https://example.com/blog/hello">"#),
        "{moved}"
    );
    // A listed post with no file is a build error that names it.
    std::fs::write(
        work.join("content/api/paths.json"),
        r#"["/blog/hello", "/blog/gone"]"#,
    )
    .unwrap();
    let failed = dst(
        &work,
        &["build", "--target", "web", "--data", "content", "blog.dst"],
    );
    let said = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success()
            && said.contains("`/blog/gone`")
            && said.contains("GET /api/posts/gone")
            && said.contains("404"),
        "{said}"
    );
}

#[test]
fn a_server_serves_a_page_with_routes_at_each_route() {
    if !tools() {
        return;
    }
    let work = work("routes-server");
    std::fs::create_dir_all(work.join("web")).unwrap();
    copy(
        &root().join("tests/browser/routes.dst"),
        &work.join("web/routes.dst"),
    );
    std::fs::write(
        work.join("site.dst"),
        "from server import Server\n\napp = Server(frontend = \"web/routes.dst\")\n\n@app.get(\"/api/hello\")\nfun hello() -> String {\n    \"hi\"\n}\n\napp.serve(port = 0)!\n",
    )
    .unwrap();
    let built = dst(&work, &["build", "site.dst"]);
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
    for path in [
        "/",
        "/blog/hello",
        "/blog/hello/",
        "/archive/2024?page=2",
        "/docs/a/b/c",
    ] {
        let (status, body) = get_html(port, path);
        assert!(status.contains("200"), "{path}: {status}");
        assert!(
            bare(&String::from_utf8_lossy(&body)).contains("run(\"/routes.wasm\""),
            "{path}"
        );
    }
    // Elsewhere, the page with a 404: it shows its view for unknown URLs.
    let (status, body) = get_html(port, "/nowhere/at/all");
    assert!(status.contains("404"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("routes.wasm"));
    // The server's own routes come first.
    let (status, body) = get_html(port, "/api/hello");
    assert!(status.contains("200"), "{status}");
    assert_eq!(body, b"hi");
    // A page's route is answered unless the client refuses HTML: with no
    // `Accept` header (link previews, monitors), `*/*` (curl), `text/*`,
    // and `text/html` in any case.
    let accepting = |path: &str, accept: &str| {
        let line = if accept.is_empty() {
            String::new()
        } else {
            format!("accept: {accept}\r\n")
        };
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nhost: localhost\r\n{line}connection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let answer = String::from_utf8_lossy(&answer).into_owned();
        let (head, body) = answer.split_once("\r\n\r\n").expect("a head");
        (head.to_lowercase(), body.to_string())
    };
    for accept in [
        "",
        "*/*",
        "text/*",
        "TEXT/HTML",
        "application/xhtml+xml,*/*;q=0.8",
        "application/json;q=0.9, text/html; q=0.1",
    ] {
        let (head, body) = accepting("/blog/hello", accept);
        assert!(head.starts_with("http/1.1 200"), "`{accept}`: {head}");
        assert!(body.contains("routes.wasm"), "`{accept}`");
        assert!(
            head.contains("vary: accept, accept-language, cookie"),
            "`{accept}`: {head}"
        );
    }
    // One that takes only other types, or refuses HTML (`q=0`), gets the
    // server's answer, which says that it depends on `Accept`.
    for accept in [
        "application/json",
        "application/json, text/html;q=0",
        "text/html;q=0.0, */*",
        "image/*, */*;q=0",
    ] {
        let (head, body) = accepting("/blog/hello", accept);
        assert!(head.starts_with("http/1.1 404"), "`{accept}`: {head}");
        assert!(body.contains("detail"), "`{accept}`: {body}");
        assert!(head.contains("vary: accept\r\n"), "`{accept}`: {head}");
    }
    // A path of no route: the page's view for unknown URLs only for a
    // client naming HTML; a `fetch` gets the JSON 404.
    for accept in ["", "*/*", "text/*"] {
        let (head, body) = accepting("/nowhere/at/all", accept);
        assert!(head.starts_with("http/1.1 404"), "`{accept}`: {head}");
        assert!(body.contains("detail"), "`{accept}`: {body}");
    }
    let (status, _, _) = get(port, "/!routes");
    assert!(status.contains("404"), "{status}");
    let _ = child.kill();
    let _ = child.wait();
}

/// Starts a built server in `work` and gives it with its port.
fn start_server(work: &Path, program: &str) -> (std::process::Child, u16) {
    let mut child = Command::new(work.join(program))
        .current_dir(work)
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
    (child, port)
}

#[test]
fn a_server_route_at_the_root_comes_before_its_page() {
    if !tools() {
        return;
    }
    let work = work("root-route");
    std::fs::create_dir_all(work.join("web")).unwrap();
    std::fs::write(
        work.join("web/app.dst"),
        r#"from browser import Page, Html, Step, h1

enum Msg {
    Nothing
}

fun view(shown: String) -> Html<Msg> {
    h1 { shown }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    Step(shown)
}

Page("page", view, update).start()
"#,
    )
    .unwrap();
    std::fs::write(
        work.join("site.dst"),
        r#"from server import Server
from http import Response

app = Server(frontend = "web/app.dst")

@app.get("/")
fun root() -> Response {
    Response.of(302, "Found", Map("location" -> "/en"), "")
}

app.serve(port = 0)!
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (mut child, port) = start_server(&work, "site");
    // The server's route answers `/`, whatever the request accepts.
    let (status, head, _) = get(port, "/");
    assert!(status.contains("302"), "{status}");
    assert!(head.contains("location: /en"), "{head}");
    let (status, _) = get_html(port, "/");
    assert!(status.contains("302"), "{status}");
    // The page still answers the paths no route takes, and its files load.
    // `/` is the server's, so the page is not rendered there ahead; it is
    // rendered for the request instead.
    let (status, body) = get_html(port, "/index.html");
    assert!(status.contains("200"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("<h1>page</h1>"));
    let (status, _, body) = get(port, "/app.wasm");
    assert!(status.contains("200"), "{status}");
    assert_eq!(&body[..4], b"\0asm");
    let _ = child.kill();
    let _ = child.wait();
}

/// A page with routes for `/{lang}` that answers unknown URLs with a 404.
const LANGUAGE_PAGE: &str = r#"from browser import Page, Html, Step, Location, h1, status

enum Msg {
    Opened { at: Location }
}

app = Page("", missing, update, opened = Msg.Opened)

@app.route("/{lang}")
fun home(shown: String, lang: String) -> Html<Msg> {
    h1 { "Home in {lang}" }
}

fun missing(shown: String) -> Html<Msg> {
    h1 { "Not found" }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Opened { at } => if at.route.is_empty() {
            Step(shown, [status(404)])
        } else {
            Step(shown)
        }
    }
}

app.start()
"#;

#[test]
fn a_server_route_at_the_root_is_not_rendered_by_its_page() {
    if !tools() {
        return;
    }
    let work = work("root-route-404");
    std::fs::create_dir_all(work.join("web")).unwrap();
    std::fs::write(work.join("web/app.dst"), LANGUAGE_PAGE).unwrap();
    std::fs::write(
        work.join("site.dst"),
        r#"from server import Server
from http import Response

app = Server(frontend = "web/app.dst")

@app.get("/")
fun root() -> Response {
    Response.of(302, "Found", Map("location" -> "/en"), "")
}

app.serve(port = 0)!
"#,
    )
    .unwrap();
    // Without `paths = []`: `/` is the server's, and no route of the page
    // matches it, so it is not built (its 404 would fail the build).
    let built = dst(&work, &["build", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (mut child, port) = start_server(&work, "site");
    let (status, _) = get_html(port, "/");
    assert!(status.contains("302"), "{status}");
    let (status, body) = get_html(port, "/fr");
    assert!(status.contains("200"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("Home in fr"));
    let (status, body) = get_html(port, "/fr/nowhere");
    assert!(status.contains("404"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("Not found"));
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn slash_is_built_only_when_the_page_shows_it() {
    if !tools() {
        return;
    }
    // No route matches `/`: it is not built, and the site still has the
    // page without content at its root.
    let work = work("slash-unrouted");
    std::fs::write(work.join("app.dst"), LANGUAGE_PAGE).unwrap();
    let built = dst(&work, &["build", "--target", "web", "app.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let index = bare(&std::fs::read_to_string(work.join("app-web/index.html")).unwrap());
    assert!(
        index.contains("app.wasm") && !index.contains("Not found"),
        "{index}"
    );
    // Asked for by name, it is built, and its 404 is still refused.
    std::fs::write(
        work.join("app.dst"),
        LANGUAGE_PAGE.replace(
            "opened = Msg.Opened)",
            "opened = Msg.Opened, paths = [\"/\"])",
        ),
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "app.dst"]);
    let said = String::from_utf8_lossy(&built.stderr);
    assert!(
        !built.status.success() && said.contains("the page at `/` answers with status 404"),
        "{said}"
    );
    // A route at `/` builds it, as a page without routes does.
    std::fs::write(
        work.join("app.dst"),
        LANGUAGE_PAGE.replace(
            "@app.route(\"/{lang}\")",
            "@app.route(\"/\")\nfun root(shown: String) -> Html<Msg> {\n    h1 { \"Root\" }\n}\n\n@app.route(\"/{lang}\")",
        ),
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "app.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let index = bare(&std::fs::read_to_string(work.join("app-web/index.html")).unwrap());
    assert!(index.contains("<h1>Root</h1>"), "{index}");
}

#[test]
fn a_render_runs_a_steps_commands_before_its_fetches_answers() {
    if !tools() {
        return;
    }
    let work = work("render-order");
    std::fs::create_dir_all(work.join("web")).unwrap();
    std::fs::write(
        work.join("web/app.dst"),
        r#"from browser import Page, Html, Step, Fetched, Location, h1, fetch, title, language

enum Msg {
    Opened { at: Location }
    Loaded { reply: Fetched }
}

app = Page("loading", view, update, opened = Msg.Opened)

fun view(shown: String) -> Html<Msg> {
    h1 { shown }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Opened { at } => Step(shown, [fetch("/api/name", Msg.Loaded), title("Loading")])
        Msg.Loaded { reply } => Step(reply.body, [title(reply.body), language("fr")])
    }
}

app.start()
"#,
    )
    .unwrap();
    std::fs::write(
        work.join("site.dst"),
        r#"from server import Server

app = Server(frontend = "web/app.dst")

@app.get("/api/name")
fun name() -> String {
    "Ada"
}

app.serve(port = 0)!
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (mut child, port) = start_server(&work, "site");
    let (status, body) = get_html(port, "/");
    let page = bare(&String::from_utf8_lossy(&body));
    assert!(status.contains("200"), "{status}");
    // The title the fetch's answer sets wins over the one written after
    // the fetch in the same step, as in the browser.
    assert!(page.contains("<title>Ada</title>"), "{page}");
    assert!(page.contains("<h1>Ada</h1>"), "{page}");
    // `language(...)` sets `<html lang>` in the render too (issue #98).
    assert!(page.contains("<html lang=\"fr\">"), "{page}");
    let _ = child.kill();
    let _ = child.wait();
}

/// A GET asking for HTML with more header lines (each ending in `\r\n`):
/// the whole head and the body.
fn get_html_with(port: u16, path: &str, headers: &str) -> (String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: localhost\r\naccept: text/html\r\n{headers}connection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    let (head, body) = answer.split_once("\r\n\r\n").expect("a head");
    (head.to_string(), body.to_string())
}

#[test]
fn a_render_fetches_in_the_visitors_language() {
    if !tools() {
        return;
    }
    let work = work("render-language");
    std::fs::create_dir_all(work.join("web")).unwrap();
    std::fs::write(
        work.join("web/app.dst"),
        r#"from browser import Page, Html, Step, Fetched, p, fetch

enum Msg {
    Loaded { reply: Fetched }
}

fun view(shown: String) -> Html<Msg> {
    p { shown }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Loaded { reply } => Step(reply.body)
    }
}

Page("...", view, update, run = [fetch("/api/hello", Msg.Loaded)]).start()
"#,
    )
    .unwrap();
    std::fs::write(
        work.join("site.dst"),
        r#"from server import Server, Language, languages

app = Server(frontend = "web/app.dst", middleware = [languages(supported = ["en", "fr"])])

@app.get("/api/hello")
fun hello(lang: Language) -> String {
    if lang == "fr" { "Bonjour" } else { "Hello" }
}

app.serve(port = 0)!
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (mut child, port) = start_server(&work, "site");
    let (head, body) = get_html_with(port, "/", "accept-language: fr\r\n");
    assert!(body.contains("<p>Bonjour</p>"), "{body}");
    assert!(head.contains("vary: accept-language, cookie"), "{head}");
    let (_, body) = get_html_with(port, "/", "cookie: session=abc; language=fr\r\n");
    assert!(body.contains("<p>Bonjour</p>"), "{body}");
    let (_, body) = get_html_with(port, "/", "");
    assert!(body.contains("<p>Hello</p>"), "{body}");
    let _ = child.kill();
    let _ = child.wait();
}

/// `Server(personal_pages = true)`: a page's first HTML holds what is the
/// signed-in person's (issue #481), and nothing of it stays for the next
/// one, in a cache or on the way to another server.
#[test]
fn personal_pages_are_rendered_for_the_person_who_asks() {
    if !tools() {
        return;
    }
    let work = work("personal-pages");
    std::fs::create_dir_all(work.join("web")).unwrap();
    // Another server, which writes down what it was asked.
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let other_port = other.local_addr().unwrap().port();
    let (heard, hears) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in other.incoming().flatten() {
            let mut head = String::new();
            for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
                head += &line.to_lowercase();
                head.push('\n');
            }
            let answer = "HTTP/1.1 200 OK\r\ncontent-length: 4\r\nconnection: close\r\n\r\naway";
            let _ = (&stream).write_all(answer.as_bytes());
            let _ = heard.send(head);
        }
    });
    std::fs::write(
        work.join("web/app.dst"),
        r#"from browser import Page, Html, Step, Fetched, p, div, fetch

enum Msg {
    Lists { reply: Fetched }
    Away { reply: Fetched }
}

class Shown {
    lists: String = "..."
    away: String = "..."
}

fun view(shown: Shown) -> Html<Msg> {
    div {
        p { shown.lists }
        p { shown.away }
    }
}

fun update(shown: Shown, message: Msg) -> Step<Shown, Msg> {
    match message {
        Msg.Lists { reply } => Step(shown.with(lists = reply.body))
        Msg.Away { reply } => Step(shown.with(away = reply.body))
    }
}

Page(
    Shown(),
    view,
    update,
    run = [fetch("/api/lists", Msg.Lists), fetch("/api/away", Msg.Away)],
).start()
"#,
    )
    .unwrap();
    let program = r#"from server import Server, Cookie
from http import Response

app = Server(frontend = "web/app.dst", personal_pages = true)

@app.get("/api/lists")
fun lists(session: Cookie<String?>) -> String {
    "lists of {session ?? "nobody"}"
}

@app.get("/api/away")
fun away() -> Response {
    Response.of(302, "Found", Map("location" -> "http://127.0.0.1:OTHER/"), "")
}

app.serve(port = 0)!
"#
    .replace("OTHER", &other_port.to_string());
    std::fs::write(work.join("site.dst"), &program).unwrap();
    // The same server without the setting renders for nobody.
    std::fs::write(
        work.join("plain.dst"),
        program.replace(", personal_pages = true", ""),
    )
    .unwrap();
    for file in ["site.dst", "plain.dst"] {
        let built = dst(&work, &["build", file]);
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
    }
    let (mut child, port) = start_server(&work, "site");
    for (cookie, who) in [
        ("cookie: theme=dark; session=ann\r\n", "ann"),
        ("cookie: session=bob\r\n", "bob"),
        ("", "nobody"),
    ] {
        let (head, body) = get_html_with(port, "/", cookie);
        assert!(body.contains(&format!("<p>lists of {who}</p>")), "{body}");
        assert!(body.contains("<p>away</p>"), "{body}");
        for other in ["ann", "bob", "nobody"] {
            assert!(other == who || !body.contains(other), "{body}");
        }
        assert!(head.contains("cache-control: private, no-store"), "{head}");
        let asked = hears.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(!asked.contains("cookie"), "{asked}");
    }
    let _ = child.kill();
    let _ = child.wait();
    let (mut child, port) = start_server(&work, "plain");
    let (head, body) = get_html_with(port, "/", "cookie: session=ann\r\n");
    assert!(body.contains("<p>lists of nobody</p>"), "{body}");
    assert!(head.contains("cache-control: no-cache"), "{head}");
    let _ = child.kill();
    let _ = child.wait();
}

/// Builds `file` in `folder` with the cache in `cache` (and the build's
/// times shown); what it printed.
fn build_cached(folder: &Path, file: &str, cache: &Path) -> String {
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["build", file])
        .current_dir(folder)
        .env("DESTRIER_CACHE", cache)
        .env("DESTRIER_BUILD_TIMES", "1")
        .output()
        .expect("dst runs");
    let printed = String::from_utf8_lossy(&built.stderr).into_owned();
    assert!(built.status.success(), "{printed}");
    printed
}

/// The cached files whose names start with `kind` (`program-` leaves out
/// the entries kept by the code made, `program-optimized-`).
fn cached(cache: &Path, kind: &str) -> usize {
    std::fs::read_dir(cache)
        .unwrap()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(kind)
                && (kind != "program-" || !name.starts_with("program-optimized-"))
        })
        .count()
}

#[test]
fn an_app_edited_optimizes_its_own_code_only() {
    if std::thread::available_parallelism().map_or(1, |cores| cores.get()) < 2 {
        return;
    }
    let work = work("sides");
    let cache = work.join("cache");
    let program = r#"from ui import App, Ui, Step, column, text, button

enum Msg {
    More
}

fun view(count: Int) -> Ui<Msg> {
    column {
        text("{count} clicks")
        button("More", on_click = Msg.More)
    }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.More => Step(count + 1)
    }
}

print(App(0, view, update).test().click("More").html())
"#;
    std::fs::write(work.join("app.dst"), program).unwrap();
    build_cached(&work, "app.dst", &cache);
    let first = cached(&cache, "side-");
    assert!(first >= 2, "{first} sides");
    std::fs::write(
        work.join("app.dst"),
        program
            .replace("count + 1", "count + 20")
            .replace("clicks", "points"),
    )
    .unwrap();
    build_cached(&work, "app.dst", &cache);
    let sides = cached(&cache, "side-");
    assert!(sides < 2 * first, "{sides} sides, {first} before the edit");
    let printed = Command::new(work.join("app")).output().unwrap();
    let printed = String::from_utf8_lossy(&printed.stdout).into_owned();
    assert!(printed.contains("20 points"), "{printed}");
}

/// Builds that start together need the same C runtime: one compiles it and
/// the others wait, instead of each compiling its own on the same cores.
#[cfg(unix)]
#[test]
fn builds_started_together_compile_the_runtime_once() {
    use std::os::unix::fs::PermissionsExt;
    let work = work("together");
    let compiler = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    // The C compiler, writing down each time it compiles.
    let script = format!(
        "#!/bin/sh\nfor argument in \"$@\"; do\n    [ \"$argument\" = -c ] && echo compiled >> '{}'\ndone\nexec {compiler} \"$@\"\n",
        work.join("compiled").display()
    );
    let noted = work.join("noted-cc");
    std::fs::write(&noted, script).unwrap();
    std::fs::set_permissions(&noted, std::fs::Permissions::from_mode(0o755)).unwrap();
    let builds: Vec<_> = (0..4)
        .map(|number| {
            let source = work.join(format!("program{number}.dst"));
            std::fs::write(&source, format!("print({number})\n")).unwrap();
            Command::new(env!("CARGO_BIN_EXE_dst"))
                .arg("build")
                .arg("-o")
                .arg(work.join(format!("program{number}")))
                .arg(&source)
                .env("DESTRIER_CACHE", work.join("cache"))
                .env("CC", &noted)
                .spawn()
                .unwrap()
        })
        .collect();
    for mut build in builds {
        assert!(build.wait().unwrap().success());
    }
    for number in 0..4 {
        let printed = Command::new(work.join(format!("program{number}")))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&printed.stdout),
            format!("{number}\n")
        );
    }
    let compiled = std::fs::read_to_string(work.join("compiled")).unwrap();
    assert_eq!(compiled.lines().count(), 1, "{compiled}");
}

#[test]
fn a_server_rebuilt_takes_what_did_not_change_from_the_cache() {
    if !tools() {
        return;
    }
    let work = work("rebuilt");
    copy(&root().join("examples/notes"), &work);
    let program = std::fs::read_to_string(work.join("notes.dst"))
        .unwrap()
        .replace("app.serve(port = 8000)!", "app.serve(port = 0)!");
    std::fs::write(work.join("notes.dst"), &program).unwrap();
    let cache = work.join("cache");
    let first = build_cached(&work, "notes.dst", &cache);
    assert!(first.contains("program: object file"), "{first}");
    assert_eq!(cached(&cache, "program-"), 2, "the object and its parts");
    // Entries under the code made, for a `dst` built again: the server's
    // and its page's renderer's.
    assert_eq!(cached(&cache, "program-optimized-"), 4);
    // Nothing changed: nothing is compiled, but the runtime's link.
    let again = build_cached(&work, "notes.dst", &cache);
    assert!(again.contains("program: object from the cache"), "{again}");
    assert!(!again.contains("LLVM"), "{again}");
    // The page changed: the server is not compiled again, and serves the
    // new page.
    let page = std::fs::read_to_string(work.join("web/app.dst")).unwrap();
    assert!(page.contains("\"Notes ("), "{page}");
    std::fs::write(
        work.join("web/app.dst"),
        page.replace("\"Notes (", "\"Saved notes ("),
    )
    .unwrap();
    let page_changed = build_cached(&work, "notes.dst", &cache);
    assert!(
        page_changed.contains("program: object from the cache"),
        "{page_changed}"
    );
    assert_eq!(cached(&cache, "program-"), 2);
    // (And each WebAssembly once more, under the code it was made from.)
    assert_eq!(cached(&cache, "page-code-"), 2);
    assert_eq!(
        cached(&cache, "page-") - cached(&cache, "page-code-"),
        4,
        "two WebAssembly and two renderers"
    );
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
    let (status, _, body) = get(port, "/");
    let served = bare(&String::from_utf8_lossy(&body));
    assert!(status.contains("200"), "{status}");
    assert!(served.contains("<h1>Saved notes (0)</h1>"), "{served}");
    let (_, _, wasm) = get(port, "/app.wasm");
    assert_eq!(&wasm[..4], b"\0asm");
    let _ = child.kill();
    let _ = child.wait();
    // The server changed: it is compiled again.
    std::fs::write(
        work.join("notes.dst"),
        program.replace("\"a note needs some text\"", "\"write something\""),
    )
    .unwrap();
    let server_changed = build_cached(&work, "notes.dst", &cache);
    assert!(
        server_changed.contains("program: object file"),
        "{server_changed}"
    );
    assert_eq!(cached(&cache, "program-"), 4);
    // `dst` built again (its entries, keyed by the executable, are gone):
    // it generates the same code, so the objects come from the cache
    // without optimizing it again.
    for entry in std::fs::read_dir(&cache).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("program-") && !name.starts_with("program-optimized-") {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    let rebuilt = build_cached(&work, "notes.dst", &cache);
    assert!(
        rebuilt.contains("program: optimized object from the cache"),
        "{rebuilt}"
    );
    assert!(!rebuilt.contains("optimization:"), "{rebuilt}");
}

#[test]
fn a_server_keeps_a_few_renderers_and_replaces_one_that_fails() {
    if !tools() {
        return;
    }
    let work = work("renderers");
    std::fs::create_dir_all(work.join("web")).unwrap();
    std::fs::write(
        work.join("web/app.dst"),
        r#"from browser import Page, Html, Step, Fetched, Location, p, fetch

enum Msg {
    Opened { at: Location }
    Loaded { reply: Fetched }
}

app = Page("...", missing, update, opened = Msg.Opened)

// A route ending in `/`: its deep links are the page's too.
@app.route("/words/{word}/")
fun word_page(shown: String, word: String) -> Html<Msg> {
    p { shown }
}

fun missing(shown: String) -> Html<Msg> {
    p { "missing" }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Opened { at } => Step(
            shown,
            [fetch("/api/words/{at.params.get("word") ?? ""}", Msg.Loaded)],
        )
        Msg.Loaded { reply } => if reply.body == "boom" {
            panic("the render broke")
        } else {
            Step(reply.body)
        }
    }
}

app.start()
"#,
    )
    .unwrap();
    std::fs::write(
        work.join("site.dst"),
        r#"from server import Server

app = Server(frontend = "web/app.dst")

@app.get("/api/words/{word}")
fun said(word: String) -> String {
    word
}

app.serve(port = 0)!
"#,
    )
    .unwrap();
    let built = dst(&work, &["build", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(work.join("site"))
        .current_dir(&work)
        .env("DESTRIER_THREADS", "8")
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
    let (status, body) = get_html(port, "/words/hello/");
    assert!(status.contains("200"), "{status}");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("<p>hello</p>"));
    // Many requests at once share the renderers: at most 4 (with 8
    // threads), each running on one thread.
    let asking: Vec<_> = (0..24)
        .map(|index| {
            std::thread::spawn(move || {
                let (status, body) = get_html(port, &format!("/words/w{index}/"));
                assert!(status.contains("200"), "{status}");
                let page = bare(&String::from_utf8_lossy(&body));
                assert!(page.contains(&format!("<p>w{index}</p>")), "{page}");
            })
        })
        .collect();
    for each in asking {
        each.join().unwrap();
    }
    #[cfg(target_os = "linux")]
    {
        let renderers: Vec<_> = std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter(|entry| {
                std::fs::read_to_string(entry.path().join("stat")).is_ok_and(|stat| {
                    // The parent's id is the fourth field, after the name.
                    let after = stat.rsplit(')').next().unwrap_or("");
                    after.split_whitespace().nth(1) == Some(&child.id().to_string())
                })
            })
            .map(|entry| entry.path())
            .collect();
        assert!(
            (1..=4).contains(&renderers.len()),
            "{} renderers for 8 threads",
            renderers.len()
        );
        for renderer in &renderers {
            // Its own thread, and none of the pool's 8.
            let threads = std::fs::read_dir(renderer.join("task")).unwrap().count();
            assert!(threads < 4, "a renderer runs {threads} threads");
        }
    }
    // A render that panics: the page as built, and why on the server's
    // standard error; the next render works.
    let (status, body) = get_html(port, "/words/boom/");
    assert!(status.contains("200"), "{status}");
    assert!(!bare(&String::from_utf8_lossy(&body)).contains("<p>boom</p>"));
    let said: Vec<String> = lines
        .by_ref()
        .map_while(Result::ok)
        .take_while(|line| !line.contains("served as built"))
        .collect();
    assert!(
        said.iter().any(|line| line.contains("the render broke")),
        "{said:?}"
    );
    let (_, body) = get_html(port, "/words/again/");
    assert!(bare(&String::from_utf8_lossy(&body)).contains("<p>again</p>"));
    let _ = child.kill();
    let _ = child.wait();
}

/// A program with many functions is written as parts on several threads
/// (src/objects.rs), and an edit writes again only the parts it changed:
/// the others come from the cache.
#[test]
fn a_big_program_is_written_in_parts_and_an_edit_rewrites_few() {
    let work = work("parts");
    let program = |base: usize| {
        let mut text = String::new();
        let mut total = String::from("0");
        for index in 0..300 {
            let value = if index == 7 { base } else { index };
            text.push_str(&format!(
                "fun f{index}(n: Int) -> Int {{\n    if n <= 0 {{\n        return {value}\n    }}\n    f{index}(n - 1) + 1\n}}\n\n"
            ));
            total.push_str(&format!(" + f{index}(3)"));
        }
        text.push_str(&format!("print({total})\n"));
        text
    };
    std::fs::write(work.join("many.dst"), program(7)).unwrap();
    let cache = work.join("cache");
    build_cached(&work, "many.dst", &cache);
    let parts = cached(&cache, "part-");
    assert_eq!(parts, 17, "16 parts of functions and one of data");
    let run = || {
        let output = Command::new(work.join("many"))
            .output()
            .expect("the program runs");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    // 0 + 1 + ... + 299, and 3 for each function.
    assert_eq!(run(), (299 * 300 / 2 + 3 * 300).to_string());
    std::fs::write(work.join("many.dst"), program(1007)).unwrap();
    build_cached(&work, "many.dst", &cache);
    let written = cached(&cache, "part-") - parts;
    assert!(
        (1..=4).contains(&written),
        "{written} parts written again for one function changed"
    );
    assert_eq!(run(), (299 * 300 / 2 + 3 * 300 + 1000).to_string());
}

/// Builds the app `file` (in `folder`) for the web and runs the steps with
/// tests/browser/app.mjs (a fake canvas and WebGPU); what it drew after the
/// start and after each step.
fn app(folder: &Path, file: &str, steps: &str) -> Vec<String> {
    app_drawn_with(folder, file, steps, "webgpu")
}

/// `app`, drawn with `drawer`: "webgpu", or "webgl2" for a browser without
/// WebGPU.
fn app_drawn_with(folder: &Path, file: &str, steps: &str, drawer: &str) -> Vec<String> {
    app_stored(folder, file, steps, drawer, "{}")
}

/// `app_drawn_with`, its local storage holding `storage` (a JSON object) at
/// the start; the last line shows what it holds at the end.
fn app_stored(folder: &Path, file: &str, steps: &str, drawer: &str, storage: &str) -> Vec<String> {
    app_run(folder, file, steps, drawer, storage, "", "")
}

/// `app_stored`, the browser answering `persist` as `persist` says
/// ("granted", "refused", or "" for a browser without the Storage API), on
/// a `screen` ("<ratio> <device width> <device height>", see app.mjs, or
/// "" for a ratio of 1).
fn app_run(
    folder: &Path,
    file: &str,
    steps: &str,
    drawer: &str,
    storage: &str,
    persist: &str,
    screen: &str,
) -> Vec<String> {
    let built = dst(folder, &["build", "--target", "web", file]);
    assert!(
        built.status.success(),
        "{file} does not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let path = folder.join(file);
    let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
    let output = path.with_file_name(format!("{stem}-web"));
    let ran = Command::new("node")
        .arg(root().join("tests/browser/app.mjs"))
        .arg(&output)
        .arg(&stem)
        .arg(steps)
        .arg(drawer)
        .env("APP_STORAGE", storage)
        .env("APP_PERSIST", persist)
        .env("APP_SCREEN", screen)
        .output()
        .expect("node runs");
    assert!(
        ran.status.success(),
        "the app failed:\n{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    String::from_utf8_lossy(&ran.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_graphics_app_draws_in_a_canvas() {
    if !tools() {
        return;
    }
    let work = work("cube");
    copy(
        &root().join("examples/spinning_cube.dst"),
        &work.join("spinning_cube.dst"),
    );
    let shown = app(
        &work,
        "spinning_cube.dst",
        r#"[{"frames":2},{"click":[680,80]},{"frames":2},{"key":" "},{"resize":[400,300]}]"#,
    );
    let sum = |line: &str| line.rsplit("sum ").next().unwrap().to_string();
    // A clear, the cube and sphere in 3D, then the 2D shapes over them.
    assert!(
        shown[0].starts_with("title Spinning cube | ") && shown[0].contains("passes | draws 3d 0+"),
        "{}",
        shown[0]
    );
    assert!(shown[0].contains(", 2d "), "{}", shown[0]);
    // Frames turn the cube and the square.
    assert_ne!(sum(&shown[0]), sum(&shown[1]), "{shown:?}");
    // A click on the square stops them: the frames after it draw the same.
    assert_eq!(sum(&shown[2]), sum(&shown[3]), "{shown:?}");
    // Space renames the page.
    assert!(
        shown[4].starts_with("title Spinning cube (reversed) | "),
        "{}",
        shown[4]
    );
    // A smaller canvas draws the same items elsewhere.
    assert_ne!(sum(&shown[4]), sum(&shown[5]), "{shown:?}");
}

#[test]
fn a_graphics_app_copies_its_images_to_the_gpu_once() {
    if !tools() {
        return;
    }
    let work = work("gallery");
    copy(
        &root().join("examples/gallery.dst"),
        &work.join("gallery.dst"),
    );
    for (folder, file) in [
        ("images", "checker.png"),
        ("images", "blobs.png"),
        ("models", "toys.glb"),
    ] {
        std::fs::create_dir_all(work.join(folder)).unwrap();
        copy(
            &root().join("examples").join(folder).join(file),
            &work.join(folder).join(file),
        );
    }
    let shown = app(
        &work,
        "gallery.dst",
        r#"[{"frames":3},{"click":[290,300]},{"frames":2}]"#,
    );
    let atlas = |line: &str| {
        line.split(" | ")
            .find_map(|part| part.strip_prefix("atlas "))
            .unwrap()
            .to_string()
    };
    let sum = |line: &str| line.rsplit("sum ").next().unwrap().to_string();
    // The 3D scene is lit with its own lights (view 1), the 2D items over
    // it with none (view 0).
    assert!(
        shown[0].starts_with("title Gallery | ") && shown[0].contains("draws 3d 0+"),
        "{}",
        shown[0]
    );
    assert!(
        shown[0].contains(" view 1, 2d ") && shown[0].contains(" view 0"),
        "{}",
        shown[0]
    );
    // Both images are copied to the atlas with the first frame, and not
    // again while they are drawn.
    assert_ne!(atlas(&shown[0]), "0 rows", "{}", shown[0]);
    assert_eq!(atlas(&shown[0]), atlas(&shown[3]), "{shown:?}");
    // Frames turn the box; a click on it (a 3D solid, found by the runtime
    // in the page) stops it.
    assert_ne!(sum(&shown[0]), sum(&shown[1]), "{shown:?}");
    assert_eq!(sum(&shown[2]), sum(&shown[3]), "{shown:?}");
}

#[test]
fn a_graphics_app_draws_with_webgl2_without_webgpu() {
    if !tools() {
        return;
    }
    let work = work("gallery_webgl2");
    copy(
        &root().join("examples/gallery.dst"),
        &work.join("gallery.dst"),
    );
    for (folder, file) in [
        ("images", "checker.png"),
        ("images", "blobs.png"),
        ("models", "toys.glb"),
    ] {
        std::fs::create_dir_all(work.join(folder)).unwrap();
        copy(
            &root().join("examples").join(folder).join(file),
            &work.join(folder).join(file),
        );
    }
    let steps = r#"[{"frames":3},{"click":[290,300]},{"frames":2},{"resize":[400,300]}]"#;
    // WebGPU starts a pass for each 3D scene, WebGL2 only draws: the rest is
    // the same, draw for draw (the same triangles, views, 2D or 3D, atlas
    // rows and vertices).
    let without_passes = |lines: Vec<String>| -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.split(" | ")
                    .filter(|part| !part.ends_with(" passes"))
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect()
    };
    let webgpu = without_passes(app_drawn_with(&work, "gallery.dst", steps, "webgpu"));
    let webgl2 = without_passes(app_drawn_with(&work, "gallery.dst", steps, "webgl2"));
    assert!(
        webgl2[0].starts_with("title Gallery | ") && webgl2[0].contains("draws 3d 0+"),
        "{}",
        webgl2[0]
    );
    assert!(webgl2[0].contains(" view 1, 2d "), "{}", webgl2[0]);
    assert_eq!(webgpu, webgl2);
}

#[test]
fn a_graphics_app_draws_shadows_glass_and_glow_the_same_everywhere() {
    if !tools() {
        return;
    }
    let work = work("glass");
    std::fs::write(
        work.join("glass.dst"),
        r##"from graphics import App, Color, Light, Material, Scene, Step, Vector, box, plane, scene, scene3d, rectangle

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    clear = Color(0.0, 0.0, 1.0, 0.5)
    scene {
        scene3d(light = Light(shadows = true)) {
            box(color = clear)
            box(at = Vector(1.0, 0.0, 0.0), material = Material(glow = true))
            plane(at = Vector(0.0, -1.0, 0.0), material = Material(casts_shadow = false))
            box(at = Vector(-1.0, 0.0, 0.0))
        }
        rectangle(0.0, 0.0, 10.0, 10.0)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update).start()
"##,
    )
    .unwrap();
    let draws = |drawer: &str| {
        let shown = app_drawn_with(&work, "glass.dst", "[]", drawer);
        let draws = shown[0]
            .split(" | ")
            .find_map(|part| part.strip_prefix("draws "));
        draws.expect("draws").to_string()
    };
    let webgpu = draws("webgpu");
    let kinds: Vec<&str> = webgpu
        .split(", ")
        .map(|draw| {
            draw.rsplit_once(" view ")
                .unwrap()
                .0
                .rsplit_once(' ')
                .unwrap()
                .0
        })
        .collect();
    // What casts shadows, the solids, then the see-through ones, the
    // farthest from the eye first, and what is over the scene.
    assert_eq!(
        kinds,
        ["shadow", "3d", "3d glow", "3d clear", "2d"],
        "{webgpu}"
    );
    assert_eq!(webgpu, draws("webgl2"));
}

#[test]
fn a_3d_scene_keeps_its_shapes_on_the_gpu() {
    // Issue #435: from the second frame on, a shape is a draw of its copies.
    if !tools() {
        return;
    }
    let work = work("kept_shapes");
    std::fs::write(
        work.join("balls.dst"),
        r##"from graphics import App, Camera, Color, Light, Scene, Solid, Step, Vector, label, mesh, plane, scene, scene3d, sphere

enum Msg {
    Frame { seconds: Float }
    Hit
}

class State {
    turn: Float = 0.0
    hits: Int = 0
}

fun draw(state: State) -> Scene<Msg> {
    fun ball(index: Int) -> Solid<Msg> {
        at = Vector(index.to_float() - 5.0, 0.0, 0.0)
        sphere(at = at, sides = 8, on_click = Msg.Hit)
    }
    // Other points in each frame: never kept.
    high = state.turn.sine() + 1.0
    flag: Solid<Msg> = mesh([Vector(0.0, 0.0, 0.0), Vector(1.0, 0.0, 0.0), Vector(0.0, high, 0.0)], [0, 1, 2])
    floor: Solid<Msg> = plane(width = 20.0, depth = 20.0, at = Vector(0.0, -1.0, 0.0))
    scene {
        scene3d(Camera(eye = Vector(state.turn.sine(), 1.0, 9.0)), Light(shadows = true), [floor, flag] + (0..11).to_list().map(ball))
        label("{state.hits} hits", 0.0, 0.0)
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Frame { seconds } => Step(state.with(turn = state.turn + 0.1))
        Msg.Hit => {
            print("hit")
            Step(state.with(hits = state.hits + 1))
        }
    }
}

App(State(), draw, update, width = 800, height = 600, on_frame = Msg.Frame).start()
"##,
    )
    .unwrap();
    let steps = r#"[{"frames":2},{"frames":1},{"click":[400,320]}]"#;
    let drawn = |drawer: &str| -> Vec<Vec<String>> {
        app_drawn_with(&work, "balls.dst", steps, drawer)
            .iter()
            .map(|line| {
                line.split(" | ")
                    .filter(|part| !part.ends_with(" passes"))
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    };
    let webgpu = drawn("webgpu");
    // The balls are copies of one (48 triangles each), casting their shadows
    // too; what has few corners stays with the vertices. (The app was asked
    // for more than one frame before this first one shown.)
    for line in &webgpu[..3] {
        let draws = line.iter().find(|part| part.starts_with("draws "));
        assert!(
            draws.unwrap().starts_with(
                "draws shadow 0+9 view 1, shadow 144 corners x11 view 1, 3d 0+9 view 1, 3d 144 corners x11 view 1, 2d "
            ),
            "{webgpu:?}"
        );
    }
    // The camera moves.
    assert_ne!(webgpu[1].last(), webgpu[2].last(), "{webgpu:?}");
    // A click still finds a ball.
    assert!(
        webgpu.iter().flatten().any(|part| part == "hit"),
        "{webgpu:?}"
    );
    assert_eq!(webgpu, drawn("webgl2"));
}

#[test]
fn a_3d_scene_draws_only_what_shows_and_what_changed() {
    if !tools() {
        return;
    }
    let work = work("only_changes");
    std::fs::write(
        work.join("still.dst"),
        r##"from graphics import App, Camera, Light, Scene, Solid, Step, Vector, plane, rectangle, scene, scene3d, sphere

enum Msg {
    Frame { seconds: Float }
    Turn
}

class State {
    turning: Bool = false
    turn: Float = 0.0
}

fun draw(state: State) -> Scene<Msg> {
    fun near(index: Int) -> Solid<Msg> {
        sphere(at = Vector(index.to_float() - 1.0, 0.0, 0.0))
    }
    fun far(index: Int) -> Solid<Msg> {
        sphere(at = Vector(index.to_float() - 1.0, 0.0, -60.0))
    }
    fun behind(index: Int) -> Solid<Msg> {
        sphere(at = Vector(index.to_float(), 0.0, 900.0), sides = 9)
    }
    three = (0..3).to_list()
    balls = three.map(near) + three.map(far) + three.map(behind)
    floor: List<Solid<Msg>> = [plane(width = 20.0, depth = 20.0, at = Vector(0.0, -1.0, 0.0))]
    scene {
        scene3d(Camera(eye = Vector(state.turn, 1.0, 9.0)), Light(shadows = true), floor + balls)
        rectangle(0.0, 0.0, 40.0, 40.0, on_click = Msg.Turn)
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Frame { seconds } => Step(if state.turning { state.with(turn = state.turn + 0.01) } else { state })
        Msg.Turn => Step(state.with(turning = true))
    }
}

App(State(), draw, update, width = 800, height = 600, on_frame = Msg.Frame).start()
"##,
    )
    .unwrap();
    let part = |line: &str, end: &str| -> String {
        let found = line.split(" | ").find(|part| {
            if end == "draws" {
                part.starts_with("draws ")
            } else {
                part.ends_with(end)
            }
        });
        found
            .unwrap_or_else(|| panic!("{end} in {line}"))
            .to_string()
    };
    for drawer in ["webgpu", "webgl2"] {
        let steps = r#"[{"frames":3},{"frames":5},{"click":[20,20]},{"frames":3}]"#;
        let shown = app_drawn_with(&work, "still.dst", steps, drawer);
        // A frame like the one before is not drawn.
        assert_eq!(part(&shown[1], " drawn"), part(&shown[2], " drawn"));
        assert_ne!(part(&shown[3], " drawn"), part(&shown[4], " drawn"));
        // Only the eye moves: the shadow map stays.
        let draws = part(&shown[4], "draws");
        assert!(!draws.contains("shadow"), "{draws}");
        // The balls behind the eye are not drawn, and those far away have
        // fewer sides than the near ones.
        let corners: Vec<usize> = draws
            .split(", ")
            .filter(|draw| draw.contains(" corners x3 "))
            .map(|draw| draw.split(' ').nth(1).unwrap().parse().unwrap())
            .collect();
        assert_eq!(corners.len(), 2, "{draws}");
        let (most, least) = (corners.iter().max(), corners.iter().min());
        assert!(most.unwrap() > &(2 * least.unwrap()), "{draws}");
    }
}

#[test]
fn a_graphics_app_draws_text_the_same_with_webgpu_and_webgl2() {
    if !tools() {
        return;
    }
    let work = work("quiz");
    copy(&root().join("examples/quiz.dst"), &work.join("quiz.dst"));
    std::fs::create_dir_all(work.join("sounds")).unwrap();
    for file in ["ding.wav", "tune.ogg"] {
        copy(
            &root().join("examples/sounds").join(file),
            &work.join("sounds").join(file),
        );
    }
    // A click on the second answer moves to the next question.
    let steps = r#"[{"frames":1},{"click":[600,334]},{"frames":1}]"#;
    let webgpu = app_drawn_with(&work, "quiz.dst", steps, "webgpu");
    let webgl2 = app_drawn_with(&work, "quiz.dst", steps, "webgl2");
    let atlas = |line: &str| {
        line.split(" | ")
            .find_map(|part| part.strip_prefix("atlas "))
            .unwrap()
            .to_string()
    };
    let sum = |line: &str| line.rsplit("sum ").next().unwrap().to_string();
    // The glyphs are copied to the atlas with the first frame.
    assert_ne!(atlas(&webgpu[0]), "0 rows", "{}", webgpu[0]);
    assert_ne!(sum(&webgpu[1]), sum(&webgpu[2]), "{webgpu:?}");
    for (gpu, gl) in webgpu.iter().zip(&webgl2) {
        assert_eq!(sum(gpu), sum(gl));
        assert_eq!(atlas(gpu), atlas(gl));
    }
}

#[test]
fn a_page_without_drawings_leaves_the_engine_out() {
    // Issue #330: the same widgets, with a drawing and without.
    if !tools() {
        return;
    }
    let work = work("engine");
    let size = |name: &str, more: &str| {
        let source = format!(
            r##"from ui import App, Ui, Step, column, text, button, drawing
from graphics import Color, scene, circle

enum Msg {{
    More
}}

fun view(count: Int) -> Ui<Msg> {{
    column {{
        text("Count: {{count}}")
        button("More", on_click = Msg.More)
        {more}
    }}
}}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {{
    Step(count + 1)
}}

App(0, view, update).start()
"##
        );
        let file = format!("{name}.dst");
        std::fs::write(work.join(&file), source).unwrap();
        let shown = page(&work, &file, r#"[{"click":"More"}]"#);
        assert!(shown[1].contains("Count: 1"), "{}", shown[1]);
        let built = work.join(format!("{name}-web"));
        let script = std::fs::read_to_string(built.join("destrier.js")).unwrap();
        assert!(!script.contains("\n//") && !script.contains("\n "));
        std::fs::metadata(built.join(format!("{name}.wasm")))
            .unwrap()
            .len()
    };
    let plain = size("plain", "");
    let drawn = size("drawn", "drawing(scene { circle(20.0, 20.0, 10.0) })");
    assert!(plain < 500_000, "{plain} bytes");
    assert!(drawn > plain + 200_000, "{plain} and {drawn} bytes");
}

#[test]
fn a_page_shows_a_drawing_and_sends_its_clicks() {
    if !tools() {
        return;
    }
    let work = work("seats");
    copy(
        &root().join("examples/seat_picker.dst"),
        &work.join("seat_picker.dst"),
    );
    // Seat A1, seat C3, nothing (above the seats), A1 again (put back), then
    // the page's own button.
    let shown = page(
        &work,
        "seat_picker.dst",
        r#"[{"point":[45,145]},{"point":[125,225]},{"point":[10,10]},{"point":[45,145]},{"click":"Clear"}]"#,
    );
    let shown: Vec<String> = shown.iter().map(|html| bare(html)).collect();
    assert!(
        shown[0].contains(r#"<canvas data-width="400" data-height="320" style="width:400px;height:320px;touch-action:none" data-hears="pointer"></canvas>"#),
        "{}",
        shown[0]
    );
    assert!(shown[0].contains("No seat picked yet."), "{}", shown[0]);
    assert!(
        shown[1].contains("<li><span>A1</span></li>"),
        "{}",
        shown[1]
    );
    assert!(
        shown[2].contains("<ul><li><span>A1</span></li><li><span>C3</span></li></ul>"),
        "{}",
        shown[2]
    );
    assert_eq!(shown[3], shown[2]);
    assert!(
        shown[4].contains("<ul><li><span>C3</span></li></ul>"),
        "{}",
        shown[4]
    );
    assert!(shown[5].contains("No seat picked yet."), "{}", shown[5]);
}

#[test]
fn a_page_drawing_hears_pointers() {
    if !tools() {
        return;
    }
    let work = work("drawing_pointers");
    copy(
        &root().join("tests/cases/run/ui_drawing_events.dst"),
        &work.join("pad.dst"),
    );
    let source = std::fs::read_to_string(work.join("pad.dst")).unwrap();
    let app = source.find("app = App(").expect("the app");
    std::fs::write(
        work.join("pad.dst"),
        format!("{}App(State(), view, update).start()\n", &source[..app]),
    )
    .unwrap();
    let shown = page(
        &work,
        "pad.dst",
        r#"[{"pointer":["down",100,50]},{"pointer":["move",120,50]},{"pointer":["up",120,60]},{"pointer":["down",5,100,2,"touch"]},{"pointer":["down",90,100,3,"touch"]},{"pointer":["up",90,100,3,"touch"]},{"pointer":["move",20,20]}]"#,
    );
    let shown: Vec<String> = shown.iter().map(|html| bare(html)).collect();
    let says = |step: usize, text: &str| {
        assert!(shown[step].contains(text), "step {step}: {}", shown[step]);
    };
    says(0, " 0 right false x 0.0 fingers 0 lit false");
    says(1, " 1 right false x 0.0 fingers 1 lit false");
    says(2, " 2 right false x 0.0 fingers 1 lit false");
    says(3, " 2 right false x 0.0 fingers 0 lit false");
    says(5, "fingers 2 lit false");
    says(6, "fingers 1 lit false");
    says(7, "fingers 1 lit true");
}

#[test]
fn a_page_plays_sounds_after_a_click() {
    if !tools() {
        return;
    }
    let work = work("ding");
    std::fs::create_dir_all(work.join("sounds")).unwrap();
    copy(
        &root().join("examples/sounds/ding.wav"),
        &work.join("sounds/ding.wav"),
    );
    std::fs::write(
        work.join("ding.dst"),
        r#"from browser import Page, Html, Step, div, button, p
from graphics import asset
from sound import play

enum Msg {
    Ding
}

fun view(count: Int) -> Html<Msg> {
    div {
        button(on_click = Msg.Ding) { "Ding" }
        p { "Dings: {count}" }
    }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Ding => Step(count + 1, [play(asset("sounds/ding.wav"))])
    }
}

Page(0, view, update).start()
"#,
    )
    .unwrap();
    // The click lets the page make sound (Web Audio), and plays the ding:
    // the script queues the mixer's samples.
    let shown = page_with(
        &work,
        "ding.dst",
        r#"[{"click":"Ding","wait":300}]"#,
        None,
        "/",
    );
    assert!(shown[1].contains("Dings: 1"), "{}", shown[1]);
    let heard = shown
        .iter()
        .find_map(|line| line.strip_prefix("sound: "))
        .and_then(|rest| rest.strip_suffix(" at most"))
        .and_then(|peak| peak.parse::<f32>().ok())
        .expect("sound was queued");
    assert!(heard > 0.5 && heard <= 1.0, "{heard}");
}

#[test]
fn a_click_keeps_the_timer_whose_id_is_its_handlers_number() {
    if !tools() {
        return;
    }
    let work = work("ticks");
    std::fs::write(
        work.join("ticks.dst"),
        r#"from browser import Html, Page, Step, after, button, div, p

enum Msg {
    Tick
    Nothing
}

fun update(ticks: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Tick => Step(ticks + 1, [after(300, Msg.Tick)])
        Msg.Nothing => Step(ticks)
    }
}

fun view(ticks: Int) -> Html<Msg> {
    div {
        p { "Ticks: {ticks}" }
        for number in 0..3 { button(on_click = Msg.Nothing) { "{number}" } }
    }
}

Page(0, view, update, run = [after(300, Msg.Tick)]).start()
"#,
    )
    .unwrap();
    // The first timer is command 0, and the first button is handler 0
    // (issue #205): the click must not drop the timer. The second look is
    // some 470 ms after the start, the second tick due at 600 ms: on a busy
    // runner both may have come, so it only checks the timer kept ticking.
    let shown = page(&work, "ticks.dst", r#"[{"click": "0", "wait": 450}]"#);
    assert!(shown[0].contains("Ticks: 0"), "{shown:?}");
    assert!(
        shown[1].contains("Ticks: 1") || shown[1].contains("Ticks: 2"),
        "{shown:?}"
    );
}

/// A graphics app's websocket in a page (the requests of graphics.c, done
/// by runtime/destrier.js with the browser's WebSocket).
#[test]
fn an_app_in_a_page_talks_on_a_websocket() {
    if !tools() {
        return;
    }
    let work = work("socket-app");
    let base = websocket::serve();
    std::fs::write(
        work.join("talk.dst"),
        format!(
            r#"from graphics import App, Scene, Step, SocketEvent, scene, title, open_socket, send_socket, close_socket

enum Msg {{
    Heard {{ event: SocketEvent }}
}}

fun draw(heard: String) -> Scene<Msg> {{
    scene {{}}
}}

fun update(heard: String, message: Msg) -> Step<String, Msg> {{
    match message {{
        Msg.Heard {{ event }} => {{
            next = match event {{
                SocketEvent.Opened {{ protocol }} => "{{heard}} opened {{protocol}}"
                SocketEvent.Received {{ text }} => "{{heard}} {{text}}"
                SocketEvent.ReceivedBytes {{ bytes }} => heard
                SocketEvent.Closed {{ code, reason }} => "{{heard}} closed {{code}}"
            }}
            closing = match event {{
                SocketEvent.Received {{ text }} => text == "hello"
                _ => false
            }}
            Step(next, if closing {{ [title(next), close_socket("{base}/echo")] }} else {{ [title(next)] }})
        }}
    }}
}}

opening = [open_socket("{base}/echo", Msg.Heard, protocols = ["talk"]), send_socket("{base}/echo", "hello")]
App("heard:", draw, update, run = opening).start()
"#
        ),
    )
    .unwrap();
    let shown = app(&work, "talk.dst", r#"[{"sleep": 500}]"#);
    assert!(
        shown[1].starts_with("title heard: opened talk auth: none hello closed 1000 |"),
        "{shown:?}"
    );
}

#[test]
fn an_app_in_a_page_keeps_what_it_saves_in_local_storage() {
    if !tools() {
        return;
    }
    let work = work("stored-app");
    std::fs::write(
        work.join("count.dst"),
        r#"from graphics import App, Scene, Step, Point, scene, save, load, remove, title

enum Msg {
    Loaded { saved: String? }
    Count { at: Point }
    Forget
}

fun draw(count: Int) -> Scene<Msg> {
    scene {}
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Loaded { saved } => {
            loaded = (saved ?? "0").to_int() ?? 0
            Step(loaded, [title("count {loaded}")])
        }
        Msg.Count { at } => Step(count + 1, [save("count", "{count + 1}"), title("count {count + 1}")])
        Msg.Forget => Step(count, [remove("count"), load("count", Msg.Loaded)])
    }
}

App(0, draw, update, on_pointer_down = Msg.Count, run = [load("count", Msg.Loaded)]).start()
"#,
    )
    .unwrap();
    // What an earlier visit saved is loaded at the start; a save writes
    // local storage.
    let shown = app_stored(
        &work,
        "count.dst",
        r#"[{"click": [5, 5]}, {"click": [5, 5]}]"#,
        "webgpu",
        r#"{"count": "4"}"#,
    );
    assert!(shown[0].starts_with("title count 4 |"), "{shown:?}");
    assert!(shown[2].starts_with("title count 6 |"), "{shown:?}");
    assert_eq!(shown.last().unwrap(), r#"storage {"count":"6"}"#);
}

#[test]
fn an_app_in_a_page_hears_when_it_is_hidden_and_reads_the_clock() {
    if !tools() {
        return;
    }
    let work = work("hidden-app");
    std::fs::write(
        work.join("seen.dst"),
        r#"from graphics import App, Scene, Step, scene, clock, save, title
from time import Instant

class Seen {
    shown: Int = 0
    hidden: Int = 0
    now: Bool = false
}

enum Msg {
    Shown
    Hidden
    Now { at: Instant }
}

fun draw(seen: Seen) -> Scene<Msg> {
    scene {}
}

fun named(seen: Seen) -> String {
    "shown {seen.shown} hidden {seen.hidden} clock {seen.now}"
}

fun update(seen: Seen, message: Msg) -> Step<Seen, Msg> {
    next = match message {
        Msg.Shown => seen.with(shown = seen.shown + 1)
        Msg.Hidden => seen.with(hidden = seen.hidden + 1)
        Msg.Now { at } => seen.with(now = at.unix_seconds() > 1577836800)
    }
    run = match message {
        Msg.Shown => [clock(Msg.Now), title(named(next))]
        Msg.Hidden => [save("hidden", "{next.hidden}"), title(named(next))]
        Msg.Now { at } => [title(named(next))]
    }
    Step(next, run)
}

App(Seen(), draw, update, on_show = Msg.Shown, on_hide = Msg.Hidden).start()
"#,
    )
    .unwrap();
    // Shown as it starts; the tab left and opened again; the page left:
    // hidden, and what it saves then is kept.
    let shown = app_stored(
        &work,
        "seen.dst",
        r#"[{"hide": true}, {"show": true}, {"leave": true}]"#,
        "webgpu",
        "{}",
    );
    assert!(
        shown[0].starts_with("title shown 1 hidden 0 clock true |"),
        "{shown:?}"
    );
    assert!(
        shown[1].starts_with("title shown 1 hidden 1 clock true |"),
        "{shown:?}"
    );
    assert!(
        shown[2].starts_with("title shown 2 hidden 1 clock true |"),
        "{shown:?}"
    );
    assert!(
        shown[3].starts_with("title shown 2 hidden 2 clock true |"),
        "{shown:?}"
    );
    assert_eq!(shown.last().unwrap(), r#"storage {"hidden":"2"}"#);
}

/// `work` in a page: a copy of the program in a Web Worker works the value
/// out, which comes back whole, whatever it is made of. The page answers
/// meanwhile; a value holding a function is worked out in the page.
#[test]
fn work_runs_in_a_copy_of_the_page() {
    if !tools() {
        return;
    }
    let folder = work("work-beside");
    std::fs::write(
        folder.join("busy.dst"),
        r#"from ui import App, Step, Ui, column, text, button, work

class Place {
    x: Int
    y: Int

    fun equals(other: Place) -> Bool {
        self.x == other.x && self.y == other.y
    }

    fun compare(other: Place) -> Int {
        (self.x * 100 + self.y) - (other.x * 100 + other.y)
    }
}

class Tree {
    name: String
    children: List<Tree>
}

type Named = {
    name: String
}

class Cat {
    name: String
    lives: Int
}

class Dog {
    name: String
    owner: String?
}

enum Found<T> {
    Nothing
    Some {
        value: T
        others: List<T>
    }
}

class Everything {
    whole: Int
    huge: Int
    real: Float
    flag: Bool
    text: String
    bytes: Bytes
    empty: List<Int>
    numbers: List<Float>
    texts: List<String>
    shared: List<List<String>>
    places: Map<Place, String>
    set: Set<Int>
    maybe: String?
    never: String?
    parsed: List<Int ! String>
    tree: Tree
    pets: List<Named>
    found: Found<Int>
    lost: Found<String>
}

fun parsed(text: String) -> Int ! String {
    text.to_int() ?? fail "not {text}"
}

fun everything(base: Int) -> Everything {
    shared = ["a{base}", "b"]
    leaf = Tree("leaf", [])
    pets: List<Named> = [Cat("Tom", 9), Dog("Rex", none), Dog("Ace", "Bo")]
    Everything(
        base,
        3.power(150) * (0 - base),
        1.5,
        true,
        "é{base}",
        "bytes{base}".to_bytes(),
        [],
        [0.5, 1.5, 2.5],
        ["x", "", "y{base}"],
        [shared, ["c"], shared],
        [Place(2, 1) -> "two", Place(1, 5) -> "one"].to_map(),
        [5, 3, 5, 1].to_set(),
        "there",
        none,
        [parsed("12"), parsed("z")],
        Tree("root", [leaf, Tree("branch", [leaf, leaf])]),
        pets,
        Found.Some(7, [8, 9]),
        Found.Nothing,
    )
}

fun outline(tree: Tree) -> String {
    "{tree.name}({tree.children.map(outline).join(" ")})"
}

fun place(entry: Pair<Place, String>) -> String {
    "{entry.first.x},{entry.first.y}={entry.second}"
}

fun result(each: Int ! String) -> String {
    match each {
        Failure(problem) => problem
        value => "{value}"
    }
}

fun pet(each: Named) -> String {
    match each {
        Cat { name, lives } => "{name} {lives}"
        Dog { name, owner } => "{name} {owner ?? "nobody"}"
        _ => each.name
    }
}

fun found_text(found: Found<Int>) -> String {
    match found {
        Found.Nothing => "nothing"
        Found.Some { value, others } => "{value} and {others}"
    }
}

fun lost_text(lost: Found<String>) -> String {
    match lost {
        Found.Nothing => "nothing"
        Found.Some { value, .. } => value
    }
}

fun shown(all: Everything) -> String {
    [
        "{all.whole} {all.huge} {all.real} {all.flag} {all.text} {all.bytes.to_base64()}",
        "{all.empty} {all.numbers} {all.texts} {all.shared}",
        all.places.entries().map(place).join(";"),
        all.places.get(Place(1, 5)) ?? "lost",
        "{all.set} {all.maybe ?? "-"} {all.never ?? "-"}",
        all.parsed.map(result).join(","),
        outline(all.tree),
        all.pets.map(pet).join(","),
        "{found_text(all.found)} {lost_text(all.lost)}",
    ].join("|")
}

class Handy {
    double: (Int) -> Int
}

class State {
    note: String
    clicks: Int = 0
}

enum Msg {
    Work
    Count
    Handy
    Done {
        all: Everything
    }
    Got {
        handy: Handy
    }
}

fun view(state: State) -> Ui<Msg> {
    column {
        text("{state.note} {state.clicks}")
        button("Work", on_click = Msg.Work)
        button("Count", on_click = Msg.Count)
        button("Handy", on_click = Msg.Handy)
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Work => {
            base = state.clicks + 40
            fun compute() -> Everything {
                everything(base)
            }
            Step(state.with(note = "busy"), [work(compute, Msg.Done)])
        }
        Msg.Count => Step(state.with(clicks = state.clicks + 1))
        Msg.Handy => {
            fun handy() -> Handy {
                fun double(each: Int) -> Int {
                    each * 2
                }
                Handy(double)
            }
            Step(state.with(note = "handy"), [work(handy, Msg.Got)])
        }
        Msg.Done { all } => {
            same = shown(all) == shown(everything(all.whole))
            print(shown(all))
            Step(state.with(note = "done {all.whole} {same}"))
        }
        Msg.Got { handy } => {
            double = handy.double
            Step(state.with(note = "got {double(21)}"))
        }
    }
}

App(State("new"), view, update).start()
"#,
    )
    .unwrap();
    let steps = r#"[{"click": "Count"}, {"click": "Work"}, {"click": "Count"}, {"until": ">done 41"}, {"click": "Handy"}, {"until": ">got "}]"#;
    let shown = page(&folder, "busy.dst", steps);
    let all = shown.join("\n");
    assert!(all.contains(">done 41 true 2<"), "{all}");
    assert!(all.contains(">got 42 2<"), "{all}");
    // One worker, for the work whose value could come back.
    assert_eq!(shown.last().unwrap(), "workers: destrier-work", "{all}");
}

#[test]
fn an_app_in_a_page_ticks_and_waits() {
    if !tools() {
        return;
    }
    let work = work("ticking-app");
    std::fs::write(
        work.join("tick.dst"),
        r#"from graphics import App, Scene, Step, Every, scene, after, title

class Ticks {
    count: Int = 0
    done: Bool = false
}

enum Msg {
    Tick
    Done
}

fun draw(ticks: Ticks) -> Scene<Msg> {
    scene {}
}

fun timers(ticks: Ticks) -> List<Every<Msg>> {
    if ticks.count < 3 { [Every(20, Msg.Tick)] } else { [] }
}

fun update(ticks: Ticks, message: Msg) -> Step<Ticks, Msg> {
    next = match message {
        Msg.Tick => ticks.with(count = ticks.count + 1)
        Msg.Done => ticks.with(done = true)
    }
    Step(next, [title("ticks {next.count} done {next.done}")])
}

App(Ticks(), draw, update, every = timers, run = [after(1500, Msg.Done)]).start()
"#,
    )
    .unwrap();
    // Three ticks of 20 ms (well within 400 ms where timers are coarse,
    // as on Windows), then none (the state stops asking); the `after` comes
    // at 1.5 s, far enough past the first look that a busy runner starting
    // the page late does not reach it first.
    let shown = app(&work, "tick.dst", r#"[{"sleep": 400}, {"sleep": 1500}]"#);
    assert!(
        shown[1].starts_with("title ticks 3 done false |"),
        "{shown:?}"
    );
    assert!(
        shown[2].starts_with("title ticks 3 done true |"),
        "{shown:?}"
    );
}

#[test]
fn widgets_become_html_with_a_generated_stylesheet() {
    if !tools() {
        return;
    }
    let work = work("widgets");
    std::fs::write(
        work.join("count.dst"),
        r#"from ui import App, Ui, Step, Style, theme, column, row, heading, text, button

enum Msg {
    Add
}

class Count {
    count: Int = 0
}

fun view(state: Count) -> Ui<Msg> {
    column(gap = 12, padding = 24) {
        heading("Count")
        row(gap = 8, style = Style(hover = Style(background = theme().outline))) {
            text("{state.count}", size = 24, id = "count")
            button("Add", on_click = Msg.Add)
        }
    }
}

fun update(state: Count, message: Msg) -> Step<Count, Msg> {
    Step(state.with(count = state.count + 1))
}

App(Count(), view, update).start()
"#,
    )
    .unwrap();
    let shown = page_raw(&work, "count.dst", r#"[{"click":"Add"},{"click":"Add"}]"#);
    assert_eq!(shown.len(), 3, "{shown:?}");
    for (index, html) in shown.iter().enumerate() {
        assert!(
            html.contains(&format!(r#"id="count">{index}</span>"#)),
            "{html}"
        );
        assert!(html.contains("<style>"), "{html}");
        assert!(
            html.contains(":hover{background:var(--ui-outline);}"),
            "{html}"
        );
        assert!(html.contains(r#"<h1 class="ui-h1">Count</h1>"#), "{html}");
        assert!(!html.contains("<div>"), "{html}");
    }
}

#[test]
fn a_widget_page_rebuilt_takes_what_did_not_change_from_the_cache() {
    if !tools() {
        return;
    }
    let work = work("widget-cache");
    // (A function of the page named like one of C's: written in parts,
    // the page's functions are symbols the linker sees.)
    let page = |label: &str, note: &str| {
        format!(
            r#"{note}from ui import App, Ui, Step, column, heading, button

enum Msg {{
    Add
}}

fun open(count: Int) -> String {{
    "Count: {{count}}"
}}

fun view(count: Int) -> Ui<Msg> {{
    column {{
        heading(open(count))
        button("{label}", on_click = Msg.Add)
    }}
}}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {{
    Step(count + 1)
}}

App(0, view, update).start()
"#
        )
    };
    let cache = work.join("cache");
    let build = || {
        let built = Command::new(env!("CARGO_BIN_EXE_dst"))
            .args(["build", "--target", "web", "count.dst"])
            .current_dir(&work)
            .env("DESTRIER_CACHE", &cache)
            .env("DESTRIER_BUILD_TIMES", "1")
            .output()
            .expect("dst runs");
        let printed = String::from_utf8_lossy(&built.stderr).into_owned();
        assert!(built.status.success(), "{printed}");
        printed
    };
    std::fs::write(work.join("count.dst"), page("Add", "")).unwrap();
    let first = build();
    assert!(first.contains("page: WebAssembly: optimized"), "{first}");
    let wasm = std::fs::read(work.join("count-web/count.wasm")).unwrap();
    let parts = cached(&cache, "part-");
    assert!(parts > 17, "{parts} parts: the page's and its renderer's");
    let shown = page_raw(&work, "count.dst", r#"[{"click":"Add"}]"#);
    assert!(shown[1].contains("Count: 1"), "{shown:?}");
    // A comment at the top moves every line and changes no code: neither
    // the page nor its renderer is optimized or written again.
    std::fs::write(work.join("count.dst"), page("Add", "// A counter.\n")).unwrap();
    let again = build();
    assert!(
        again.contains("page: WebAssembly: from the cache"),
        "{again}"
    );
    assert!(
        again.contains("program: optimized object from the cache"),
        "{again}"
    );
    assert!(!again.contains("page: WebAssembly: optimized"), "{again}");
    assert_eq!(cached(&cache, "part-"), parts);
    assert_eq!(
        std::fs::read(work.join("count-web/count.wasm")).unwrap(),
        wasm
    );
    // A real edit optimizes the page again, and writes few of its parts.
    std::fs::write(work.join("count.dst"), page("Add one", "")).unwrap();
    let edited = build();
    assert!(edited.contains("page: WebAssembly: optimized"), "{edited}");
    let written = cached(&cache, "part-") - parts;
    assert!(
        (1..=12).contains(&written),
        "{written} parts written again for one text changed"
    );
    let html = std::fs::read_to_string(work.join("count-web/index.html")).unwrap();
    assert!(html.contains("Add one"), "{html}");
}

#[test]
fn a_dialog_takes_the_focus_so_escape_closes_it() {
    if !tools() {
        return;
    }
    let work = work("widget-dialog");
    std::fs::write(
        work.join("dialog.dst"),
        r#"from ui import App, Ui, Step, column, button, text, dialog

enum Msg {
    Open
    Close
}

fun view(open: Bool) -> Ui<Msg> {
    column(padding = 24, gap = 12) {
        button("Open", on_click = Msg.Open, id = "open")
        if open {
            dialog(on_close = Msg.Close, title = "Hello") {
                text("Press Escape")
            }
        }
    }
}

fun update(open: Bool, message: Msg) -> Step<Bool, Msg> {
    match message {
        Msg.Open => Step(true)
        Msg.Close => Step(false)
    }
}

App(false, view, update).start()
"#,
    )
    .unwrap();
    // (The click's step leaves the focus where a browser's click would: on
    // the button.)
    let shown = page_raw(
        &work,
        "dialog.dst",
        r#"[{"click":"Open"},{"focus":1},{"key":"Escape"},{"focus":1}]"#,
    );
    assert_eq!(shown.len(), 5, "{shown:?}");
    assert!(!shown[0].contains(r#"role="dialog""#), "{}", shown[0]);
    assert!(shown[1].contains(r#"role="dialog""#), "{}", shown[1]);
    // The dialog has the focus as soon as it is shown...
    assert!(shown[2].starts_with("focus: ui-dialog"), "{}", shown[2]);
    // ...so Escape reaches it and closes it, and the focus goes back to
    // what opened it.
    assert!(!shown[3].contains(r#"role="dialog""#), "{}", shown[3]);
    assert_eq!(shown[4], "focus: open");
}

#[test]
fn widget_inputs_send_what_is_typed_ticked_chosen_and_slid() {
    if !tools() {
        return;
    }
    let work = work("widget-inputs");
    std::fs::write(
        work.join("form.dst"),
        r#"from ui import App, Ui, Step, column, text_field, checkbox, choice, slider, text

enum Msg {
    Name { text: String }
    Agreed { on: Bool }
    Size { option: String }
    Volume { level: Float }
}

class Form {
    name: String = ""
    agreed: Bool = false
    size: String = "s"
    volume: Float = 0.0
}

fun view(form: Form) -> Ui<Msg> {
    column {
        text_field(form.name, on_change = Msg.Name, label = "Name")
        checkbox(form.agreed, on_change = Msg.Agreed, label = "I agree")
        choice(form.size, ["s", "l"], on_change = Msg.Size, label = "Size")
        slider(form.volume, on_change = Msg.Volume, label = "Volume")
        text("{form.name}/{form.agreed}/{form.size}/{form.volume}", id = "shown")
    }
}

fun update(form: Form, message: Msg) -> Step<Form, Msg> {
    match message {
        Msg.Name { text } => Step(form.with(name = text))
        Msg.Agreed { on } => Step(form.with(agreed = on))
        Msg.Size { option } => Step(form.with(size = option))
        Msg.Volume { level } => Step(form.with(volume = level))
    }
}

App(Form(), view, update).start()
"#,
    )
    .unwrap();
    let shown = page_raw(
        &work,
        "form.dst",
        r#"[{"type":[0,"Ada"]},{"check":1},{"check":3},{"type":[4,"40"]}]"#,
    );
    assert_eq!(shown.len(), 5, "{shown:?}");
    assert!(
        shown[0].contains(r#"id="shown">/false/s/0.0</span>"#),
        "{}",
        shown[0]
    );
    assert!(
        shown[1].contains(r#"id="shown">Ada/false/s/0.0</span>"#),
        "{}",
        shown[1]
    );
    assert!(
        shown[2].contains(r#"id="shown">Ada/true/s/0.0</span>"#),
        "{}",
        shown[2]
    );
    assert!(
        shown[3].contains(r#"id="shown">Ada/true/l/0.0</span>"#),
        "{}",
        shown[3]
    );
    assert!(
        shown[4].contains(r#"id="shown">Ada/true/l/40.0</span>"#),
        "{}",
        shown[4]
    );
    assert!(
        shown[4].contains(r#"<input type="checkbox""#),
        "{}",
        shown[4]
    );
}

#[test]
fn widget_routes_are_rendered_ahead() {
    if !tools() {
        return;
    }
    let work = work("widget-routes");
    std::fs::write(
        work.join("site.dst"),
        r##"from ui import App, Ui, Step, Head, Style, Color, column, heading, link, navigation, url_for

enum Msg {
    Nothing
}

class Site {
    name: String = "Demo"
}

fun view(site: Site) -> Ui<Msg> {
    heading("Not found")
}

@app.route("/")
fun home(site: Site) -> Ui<Msg> {
    column {
        navigation { link("About", to = url_for(about)) }
        heading("Welcome to {site.name}", style = Style(color = Color.hex("#ff0000")))
    }
}

@app.route("/about")
fun about(site: Site) -> Ui<Msg> {
    heading("About {site.name}")
}

fun update(site: Site, message: Msg) -> Step<Site, Msg> {
    Step(site)
}

app = App(Site(), view, update, head = Head(title = "Demo"))
app.start()
"##,
    )
    .unwrap();
    let built = dst(&work, &["build", "--target", "web", "site.dst"]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let home = std::fs::read_to_string(work.join("site-web/index.html")).unwrap();
    assert!(home.contains("<title>Demo</title>"), "{home}");
    assert!(
        home.contains(r#"<nav class="ui-column"><a class="ui-link" href="/about">"#),
        "{home}"
    );
    assert!(home.contains("Welcome to Demo</h1>"), "{home}");
    let about = bare(&std::fs::read_to_string(work.join("site-web/about/index.html")).unwrap());
    assert!(about.contains("About Demo</h1>"), "{about}");
    let shown = page_raw(&work, "site.dst", r#"[{"link":"About"}]"#);
    assert!(shown.iter().any(|line| line == "at /about"), "{shown:?}");
    assert!(
        shown.last().unwrap().contains("About Demo</h1>"),
        "{shown:?}"
    );
}

#[test]
fn an_app_in_a_page_asks_to_keep_its_data_for_good() {
    // Issue #237: `persist` asks the browser (navigator.storage.persist);
    // a browser without the Storage API answers false.
    if !tools() {
        return;
    }
    let work = work("persist-app");
    std::fs::write(
        work.join("kept.dst"),
        r#"from graphics import App, Scene, Step, scene, persist, persisted, title

enum Msg {
    Asked { kept: Bool }
    Read { kept: Bool }
}

fun draw(state: Int) -> Scene<Msg> {
    scene {}
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Asked { kept } => Step(state, [title("asked {kept}"), persisted(Msg.Read)])
        Msg.Read { kept } => Step(state, [title("read {kept}")])
    }
}

App(0, draw, update, run = [persist(Msg.Asked)]).start()
"#,
    )
    .unwrap();
    for (persist, answer) in [("granted", "true"), ("refused", "false"), ("", "false")] {
        let shown = app_run(&work, "kept.dst", "[]", "webgpu", "{}", persist, "");
        // (Only the last title is shown: `read` is asked for once `persist`
        // answered.)
        let titles: Vec<&String> = shown
            .iter()
            .filter(|line| line.starts_with("title "))
            .collect();
        assert!(
            titles
                .iter()
                .any(|line| line.starts_with(&format!("title read {answer}"))),
            "{persist}: {shown:?}"
        );
    }
}

#[test]
fn a_page_is_told_when_the_storage_is_full() {
    // Issue #396: `save` tells whether the value was kept, and the commands
    // after it are done either way. (The test's storage holds 5 MB.) The
    // `zip` module works in a page too (issue #395).
    if !tools() {
        return;
    }
    let work = work("storage-full");
    std::fs::write(
        work.join("saving.dst"),
        r#"from ui import App, Ui, Step, column, text, button, save, load
from zip import ZipFile, zip_bytes, unzip

class State {
    saved: String = ""
    loaded: String = ""
}

enum Msg {
    Write { size: Int }
    Saved { answer: () ! String }
    Loaded { value: String? }
}

fun view(state: State) -> Ui<Msg> {
    column {
        text("saved: {state.saved}; loaded: {state.loaded}")
        button("Little", on_click = Msg.Write(3))
        button("Much", on_click = Msg.Write(6000000))
    }
}

fun packed(text: String) -> String {
    match unzip(zip_bytes([ZipFile("a.txt", text.to_bytes())])) {
        Failure(problem) => problem.to_string()
        files => "{files.length()} file"
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Write { size } => Step(
            state,
            [save("text", "x".repeat(size), done = Msg.Saved), load("text", Msg.Loaded)],
        )
        Msg.Saved { answer } => match answer {
            Failure(problem) => Step(state.with(saved = problem))
            _ => Step(state.with(saved = "yes, {packed("hello")}"))
        }
        Msg.Loaded { value } => Step(state.with(loaded = value ?? "nothing"))
    }
}

App(State(), view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "saving.dst",
        r#"[{"click":"Little"},{"click":"Much"}]"#,
    );
    assert!(
        shown
            .iter()
            .any(|html| html.contains("saved: yes, 1 file; loaded: xxx")),
        "{shown:?}"
    );
    assert!(
        shown
            .last()
            .unwrap()
            .contains("saved: the browser's storage is full; loaded: xxx"),
        "{shown:?}"
    );
}

#[test]
fn a_drawn_app_is_told_when_the_storage_is_full() {
    // Issue #396, for the `graphics` module in a page.
    if !tools() {
        return;
    }
    let work = work("storage-full-app");
    std::fs::write(
        work.join("saving.dst"),
        r#"from graphics import App, Scene, Step, scene, save, title

enum Msg {
    First { answer: () ! String }
    Second { answer: () ! String }
}

fun draw(state: String) -> Scene<Msg> {
    scene {}
}

fun told(answer: () ! String) -> String {
    match answer {
        Failure(problem) => problem
        _ => "kept"
    }
}

fun update(state: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.First { answer } => Step(
            told(answer),
            [save("text", "x".repeat(6000000), done = Msg.Second)],
        )
        Msg.Second { answer } => Step(state, [title("{state}, then {told(answer)}")])
    }
}

App("", draw, update, run = [save("text", "abc", done = Msg.First)]).start()
"#,
    )
    .unwrap();
    let shown = app_run(
        &work,
        "saving.dst",
        r#"[{"frames":2},{"frames":2}]"#,
        "webgpu",
        "{}",
        "",
        "",
    );
    assert!(
        shown
            .iter()
            .any(|line| line.starts_with("title kept, then the browser's storage is full")),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|line| line == r#"storage {"text":"abc"}"#),
        "{shown:?}"
    );
}

#[test]
fn a_widgets_page_asks_to_keep_its_data_for_good() {
    // Issue #237, in a page of widgets: the test page has no Storage API,
    // so the browser answers false, as an older browser does.
    if !tools() {
        return;
    }
    let work = work("persist-page");
    std::fs::write(
        work.join("kept.dst"),
        r#"from ui import App, Ui, Step, column, text, persist

fun view(kept: String) -> Ui<String> {
    column {
        text("kept: {kept}")
    }
}

fun update(kept: String, message: String) -> Step<String, String> {
    Step(message)
}

fun answered(kept: Bool) -> String {
    "{kept}"
}

App("not asked", view, update, run = [persist(answered)]).start()
"#,
    )
    .unwrap();
    let shown = page(&work, "kept.dst", "[]");
    assert!(shown.last().unwrap().contains("kept: false"), "{shown:?}");
}

#[test]
fn a_scroll_area_in_a_page_glides_after_a_flick_and_stops_at_its_end() {
    // Issue #248: a flick up glides on (the runtime's own timers), stops
    // at the end of the list, and a tap then buys the row under it.
    if !tools() {
        return;
    }
    let work = work("scroll-area");
    std::fs::write(
        work.join("scroll.dst"),
        r##"from graphics import App, Scene, Step, Color, Drawing, scene, scroll_area, rectangle, title

fun row(index: Int) -> Drawing<Int> {
    rectangle(0.0, index.to_float() * 40.0, 300.0, 38.0, fill = Color.hex("#e8dcc0"), on_click = index)
}

fun draw(state: Int) -> Scene<Int> {
    scene {
        scroll_area("monks", 0.0, 50.0, 300.0, 200.0, content_height = 800.0, items = (0..20).to_list().map(row))
    }
}

fun update(state: Int, bought: Int) -> Step<Int, Int> {
    Step(bought, [title("bought {bought}")])
}

App(0, draw, update, title = "shop").start()
"##,
    )
    .unwrap();
    let shown = app(
        &work,
        "scroll.dst",
        r#"[{"drag":[100,240,100,60,3]},{"sleep":40},{"sleep":2500},{"sleep":60},{"click":[100,110]}]"#,
    );
    let sum = |line: &str| line.rsplit("sum ").next().unwrap().to_string();
    // The drag moved the rows; the glide went on after it; then it stopped.
    assert_ne!(sum(&shown[0]), sum(&shown[1]), "{shown:?}");
    assert_ne!(sum(&shown[1]), sum(&shown[2]), "{shown:?}");
    assert_eq!(sum(&shown[3]), sum(&shown[4]), "{shown:?}");
    // At the end (600 down), (100, 110) is on row 16; the flick bought
    // nothing.
    assert!(shown[4].starts_with("title shop | "), "{}", shown[4]);
    assert!(shown[5].starts_with("title bought 16 | "), "{}", shown[5]);
}

#[test]
fn a_graphics_app_with_a_canvas_of_fixed_size_is_told_art_pixels() {
    // Issue #266: a canvas of 100 by 50 art pixels in a page of 800 by 600:
    // scaled 8 times, 100 pixels from the top. The app is told the canvas's
    // size, and a click at (404, 300) of the page is at (50.5, 25) on it.
    if !tools() {
        return;
    }
    let work = work("canvas-fixed");
    std::fs::write(
        work.join("art.dst"),
        r##"from graphics import App, Scene, Step, Color, Size, Point, scene, rectangle, title

class Art {
    size: Size = Size(0.0, 0.0)
}

enum Msg {
    Sized { size: Size }
    Down { at: Point }
}

fun draw(art: Art) -> Scene<Msg> {
    scene(background = Color.hex("#202020")) {
        rectangle(10.0, 10.0, 20.0, 20.0, fill = Color.hex("#ff0000"))
    }
}

fun update(art: Art, message: Msg) -> Step<Art, Msg> {
    match message {
        Msg.Sized { size } => Step(Art(size), [title("{size.width}x{size.height}")])
        Msg.Down { at } => Step(art, [title("{at.x},{at.y} on {art.size.width}x{art.size.height}")])
    }
}

fun sized(size: Size) -> Msg {
    Msg.Sized(size)
}

fun down(at: Point) -> Msg {
    Msg.Down(at)
}

App(Art(), draw, update, canvas = Size(100.0, 50.0), on_resize = sized, on_pointer_down = down).start()
"##,
    )
    .unwrap();
    let steps = r#"[{"click":[404,300]}]"#;
    for drawer in ["webgpu", "webgl2"] {
        let shown = app_drawn_with(&work, "art.dst", steps, drawer);
        assert!(
            shown[0].starts_with("title 100.0x50.0 |"),
            "{drawer}: {}",
            shown[0]
        );
        assert!(
            shown[1].starts_with("title 50.5,25.0 on 100.0x50.0 |"),
            "{drawer}: {}",
            shown[1]
        );
        if drawer == "webgpu" {
            // The frame's pass, then the canvas shown scaled, in the middle.
            assert!(
                shown[0].contains("0+3 view 0 at 0,100,800,400"),
                "{}",
                shown[0]
            );
        }
    }
}

#[test]
fn a_graphics_app_canvas_is_sized_by_the_device_pixels_it_covers() {
    // Issue #270: a phone of 412 by 915 CSS pixels at a ratio of 2.625 shows
    // the page's canvas on 1081 by 2401 device pixels (the browser's
    // ResizeObserver says so), not on 1082 by 2402 (412 * 2.625 rounded):
    // the canvas is that size, so the browser does not resample it. Its
    // canvas of 180 by 320 art pixels is 6 times, 240 pixels from the top,
    // and a tap on the last art row is on it. A browser emulating the ratio
    // (telling the CSS size as device pixels) is not believed.
    if !tools() {
        return;
    }
    let work = work("canvas-device-pixels");
    std::fs::write(
        work.join("art.dst"),
        r##"from graphics import App, Scene, Step, Color, Size, Point, scene, rectangle, title

class Art {
    size: Size = Size(0.0, 0.0)
}

enum Msg {
    Sized { size: Size }
    Down { at: Point }
}

fun draw(art: Art) -> Scene<Msg> {
    scene(background = Color.hex("#202020")) {
        rectangle(10.0, 10.0, 20.0, 20.0, fill = Color.hex("#ff0000"))
    }
}

fun update(art: Art, message: Msg) -> Step<Art, Msg> {
    match message {
        Msg.Sized { size } => Step(Art(size), [title("{size.width}x{size.height}")])
        Msg.Down { at } => Step(art, [title("{at.y.floor()}")])
    }
}

fun sized(size: Size) -> Msg {
    Msg.Sized(size)
}

fun down(at: Point) -> Msg {
    Msg.Down(at)
}

App(Art(), draw, update, canvas = Size(180.0, 320.0), on_resize = sized, on_pointer_down = down).start()
"##,
    )
    .unwrap();
    // The last art row is device rows 2154 to 2159: CSS 821.0 to 822.8.
    let steps = r#"[{"click":[200,822.5]}]"#;
    for drawer in ["webgpu", "webgl2"] {
        let shown = app_run(
            &work,
            "art.dst",
            steps,
            drawer,
            "{}",
            "",
            "2.625 412 915 1081 2401",
        );
        assert!(
            shown[0].starts_with("title 180.0x320.0 |"),
            "{drawer}: {}",
            shown[0]
        );
        assert!(
            shown[0].ends_with("| canvas 1081x2401"),
            "{drawer}: {}",
            shown[0]
        );
        assert!(
            shown[1].starts_with("title 319.0 |"),
            "{drawer}: {}",
            shown[1]
        );
        if drawer == "webgpu" {
            assert!(shown[0].contains("at 0,240,1080,1920"), "{}", shown[0]);
        }
    }
    let emulated = app_run(
        &work,
        "art.dst",
        "[]",
        "webgpu",
        "{}",
        "",
        "2.625 412 915 412 915",
    );
    assert!(
        emulated[0].ends_with("| canvas 1082x2402"),
        "{}",
        emulated[0]
    );
}

#[test]
fn a_graphics_app_canvas_that_grows_fills_a_tall_phone() {
    // Issue #271: a canvas of at least 180 by 320 that grows, on a phone of
    // 412 by 915 at 2.625 (1081 by 2401 device pixels): 6 times, grown to
    // 180 by 400 (1080 by 2400 at 0,0). On a window of 400 by 760 at a
    // ratio of 1, 2 times: 200 by 380.
    if !tools() {
        return;
    }
    let work = work("canvas-grow");
    std::fs::write(
        work.join("art.dst"),
        r##"from graphics import App, Scene, Step, Color, Size, scene, rectangle, title

fun draw(size: Size) -> Scene<Size> {
    scene(background = Color.hex("#202020")) {
        rectangle(size.width - 2.0, size.height - 2.0, 2.0, 2.0, fill = Color.hex("#ff0000"))
    }
}

fun update(size: Size, message: Size) -> Step<Size, Size> {
    Step(message, [title("{message.width}x{message.height}")])
}

fun sized(size: Size) -> Size {
    size
}

App(Size(0.0, 0.0), draw, update, canvas = Size(180.0, 320.0), canvas_grow = true, on_resize = sized).start()
"##,
    )
    .unwrap();
    for drawer in ["webgpu", "webgl2"] {
        let shown = app_run(
            &work,
            "art.dst",
            "[]",
            drawer,
            "{}",
            "",
            "2.625 412 915 1081 2401",
        );
        assert!(
            shown[0].starts_with("title 180.0x400.0 |"),
            "{drawer}: {}",
            shown[0]
        );
        if drawer == "webgpu" {
            assert!(shown[0].contains("at 0,0,1080,2400"), "{}", shown[0]);
        }
    }
    let steps = r#"[{"resize":[400,760]}]"#;
    let shown = app_drawn_with(&work, "art.dst", steps, "webgpu");
    assert!(shown[1].starts_with("title 200.0x380.0 |"), "{}", shown[1]);
    assert!(shown[1].contains("at 0,0,400,760"), "{}", shown[1]);
}

#[test]
fn a_graphics_app_in_a_page_shows_its_other_windows_as_panels() {
    if !tools() {
        return;
    }
    let work = work("panels");
    std::fs::write(
        work.join("panels.dst"),
        r##"from graphics import App, Scene, Step, Window, Color, scene, rectangle, title

class State {
    open: Bool
    clicks: Int
}

enum Msg {
    Open
    Close
    Clicked
}

fun draw(state: State) -> Scene<Msg> {
    scene(Color(0.1, 0.1, 0.2)) {
        rectangle(10.0, 10.0, 100.0, 40.0, fill = Color(0.2, 0.6, 0.3), on_click = Msg.Open)
    }
}

fun windows(state: State) -> List<Window<Msg>> {
    if !state.open {
        return []
    }
    log = scene(Color(0.9, 0.9, 0.9)) {
        rectangle(20.0, 20.0, 60.0, 30.0, fill = Color(0.8, 0.2, 0.2), on_click = Msg.Clicked)
    }
    [Window("log", "Log", log, Msg.Close, width = 200.0, height = 150.0)]
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    next = match message {
        Msg.Open => state.with(open = true)
        Msg.Close => state.with(open = false)
        Msg.Clicked => state.with(clicks = state.clicks + 1)
    }
    Step(next, [title("{next.open} {next.clicks}")])
}

App(State(false, 0), draw, update, width = 400, height = 300, windows = windows).start()
"##,
    )
    .unwrap();
    // Opened; its content clicked (the panel at 24, 24, under a title bar
    // 32 pixels high); moved by its title bar, clicked there; closed.
    let shown = app(
        &work,
        "panels.dst",
        r#"[{"click":[20,20]},{"click":[54,86]},{"drag":[60,30,160,130,4]},{"click":[154,186]},{"click":[308,140]}]"#,
    );
    let titles: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.strip_prefix("title "))
        .map(|line| line.split(" | ").next().unwrap())
        .collect();
    assert_eq!(titles[1], "true 0", "{shown:?}");
    assert_eq!(titles[2], "true 1", "{shown:?}");
    assert_eq!(titles[4], "true 2", "{shown:?}");
    assert_eq!(titles[5], "false 2", "{shown:?}");
    // The panel is drawn over the main scene: more to draw while open, and
    // elsewhere once moved.
    let vertices = |line: &str| line.split(" | ").nth(1).unwrap().to_string();
    let sum = |line: &str| line.split(" | sum ").nth(1).unwrap().to_string();
    assert_eq!(vertices(&shown[0]), "6 vertices", "{shown:?}");
    assert_ne!(vertices(&shown[1]), "6 vertices", "{shown:?}");
    assert_ne!(sum(&shown[2]), sum(&shown[3]), "{shown:?}");
    assert_eq!(vertices(&shown[5]), "6 vertices", "{shown:?}");
}

#[test]
fn a_button_given_back_its_handler_answers_once() {
    // Disabled, a button has no handler; enabled again, it has the one it
    // had, not two (issue #364).
    if !tools() {
        return;
    }
    let work = work("handler-back");
    std::fs::write(
        work.join("again.dst"),
        r##"from ui import App, Ui, Step, column, text, button

enum Msg {
    Add
    Toggle
}

class State {
    count: Int = 0
    enabled: Bool = true
}

fun view(state: State) -> Ui<Msg> {
    column {
        text("Count: {state.count}")
        button("Add", on_click = Msg.Add, enabled = state.enabled)
        button("Toggle", on_click = Msg.Toggle)
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Add => Step(state.with(count = state.count + 1))
        Msg.Toggle => Step(state.with(enabled = !state.enabled))
    }
}

App(State(), view, update).start()
"##,
    )
    .unwrap();
    let shown = page(
        &work,
        "again.dst",
        r#"[{"click":"Toggle"},{"click":"Toggle"},{"click":"Toggle"},{"click":"Toggle"},{"click":"Add"}]"#,
    );
    assert!(shown[4].contains("Count: 0"), "{}", shown[4]);
    assert!(shown[5].contains("Count: 1"), "{}", shown[5]);
}

#[test]
fn files_dropped_on_a_widgets_app_in_a_page_are_read() {
    if !tools() {
        return;
    }
    let work = work("dropped");
    std::fs::write(
        work.join("dropped.dst"),
        r##"from ui import App, Ui, Step, PickedFile, column, text

enum Msg {
    Dropped { files: List<PickedFile> }
}

fun shown(file: PickedFile) -> String {
    "{file.name} ({file.bytes.length()} bytes, path '{file.path}')"
}

fun view(state: List<String>) -> Ui<Msg> {
    column {
        text("Dropped: {state.join(", ")}")
    }
}

fun update(state: List<String>, message: Msg) -> Step<List<String>, Msg> {
    match message {
        Msg.Dropped { files } => Step(state + files.map(shown))
    }
}

fun dropped(files: List<PickedFile>) -> Msg {
    Msg.Dropped(files)
}

start: List<String> = []
App(start, view, update, on_drop = dropped).start()
"##,
    )
    .unwrap();
    let shown = page(
        &work,
        "dropped.dst",
        r#"[{"drop":[["a.txt","hello"],["b.png","1234567"]]}]"#,
    );
    assert!(shown[0].contains("Dropped: <"), "{}", shown[0]);
    assert!(
        shown[1].contains(
            "Dropped: a.txt (5 bytes, path &#39;&#39;), b.png (7 bytes, path &#39;&#39;)"
        ) || shown[1].contains("Dropped: a.txt (5 bytes, path ''), b.png (7 bytes, path '')"),
        "{}",
        shown[1]
    );
}

#[test]
fn a_widgets_page_feels_shares_and_keeps_secrets() {
    // `haptic` vibrates where the browser can, `share` opens its share
    // sheet with the files, and secrets are kept in local storage.
    if !tools() {
        return;
    }
    let work = work("phone-page");
    std::fs::write(
        work.join("phone.dst"),
        r#"from ui import App, Ui, Step, column, text, button, haptic, share, save_secret, load_secret, remove_secret
from device import Haptic, SharedFile

enum Msg {
    Keep
    Read
    Loaded { secret: String? }
    Forget
}

fun view(shown: String) -> Ui<Msg> {
    column {
        text("secret: {shown}")
        button("Keep", on_click = Msg.Keep)
        button("Read", on_click = Msg.Read)
        button("Forget", on_click = Msg.Forget)
    }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Keep => {
            note = SharedFile("note.txt", "hello".to_bytes(), "text/plain")
            Step(shown, [save_secret("token", "t-1"), haptic(Haptic.Success), share(text = "a link", title = "Look", files = [note])])
        }
        Msg.Read => Step(shown, [load_secret("token", Msg.Loaded)])
        Msg.Loaded { secret } => Step(secret ?? "none")
        Msg.Forget => Step(shown, [remove_secret("token"), load_secret("token", Msg.Loaded), haptic(Haptic.Light)])
    }
}

App("not read", view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "phone.dst",
        r#"[{"click":"Read"},{"click":"Keep"},{"click":"Read"},{"click":"Forget"}]"#,
    );
    let joined = shown.join("\n");
    let read: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.split("secret: ").nth(1))
        .map(|rest| rest.split('<').next().unwrap())
        .collect();
    assert_eq!(
        read,
        ["not read", "none", "none", "t-1", "none"],
        "{joined}"
    );
    let asked: Vec<&String> = shown
        .iter()
        .filter(|line| line.starts_with("phone: "))
        .collect();
    assert_eq!(
        asked,
        [
            "phone: vibrate [15,60,15]",
            "phone: share Look|a link|note.txt text/plain 5",
            "phone: vibrate 10",
        ],
        "{joined}"
    );
}

#[test]
fn a_graphics_app_in_a_page_feels_and_shares() {
    if !tools() {
        return;
    }
    let work = work("phone-app");
    std::fs::write(
        work.join("phone.dst"),
        r#"from graphics import App, Scene, Step, scene, title, haptic, share, save_secret, load_secret
from device import Haptic, SharedFile

enum Msg {
    Loaded { secret: String? }
}

fun draw(state: Int) -> Scene<Msg> {
    scene {}
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Loaded { secret } => {
            note = SharedFile("a.png", "png".to_bytes(), "image/png")
            Step(state, [title("secret {secret ?? "none"}"), haptic(Haptic.Heavy), share(text = "hi", files = [note])])
        }
    }
}

App(0, draw, update, run = [save_secret("key", "k-9"), load_secret("key", Msg.Loaded)]).start()
"#,
    )
    .unwrap();
    let shown = app(&work, "phone.dst", "[]");
    let joined = shown.join("\n");
    assert!(shown[0].starts_with("title secret k-9 |"), "{joined}");
    assert!(
        joined.contains("phone: vibrate 35\nphone: share |hi|a.png image/png 3"),
        "{joined}"
    );
    assert!(
        joined.contains(r#""destrier-secret:key":"k-9""#),
        "{joined}"
    );
}

#[test]
fn a_widgets_page_finds_where_it_is_and_takes_photos() {
    // `position` asks the browser's geolocation (the test's answers a
    // precise ask and refuses the other); `take_photo` and `pick_photo`
    // open a file input for images, for the camera or not.
    if !tools() {
        return;
    }
    let work = work("phone-position");
    std::fs::write(
        work.join("where.dst"),
        r#"from ui import App, Ui, Step, column, text, button, position, take_photo, pick_photo
from device import Position, PositionError, Photo, PhotoError, DeviceProblem

enum Msg {
    Precise
    Rough
    Located { found: Position ! PositionError }
    Take
    Pick
    Shot { photo: Photo? ! PhotoError }
}

fun view(shown: String) -> Ui<Msg> {
    column {
        text("seen: {shown}")
        button("Precise", on_click = Msg.Precise)
        button("Rough", on_click = Msg.Rough)
        button("Take", on_click = Msg.Take)
        button("Pick", on_click = Msg.Pick)
    }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Precise => Step(shown, [position(Msg.Located)])
        Msg.Rough => Step(shown, [position(Msg.Located, precise = false)])
        Msg.Located { found } => match found {
            Failure(error) => Step("{error.problem == DeviceProblem.Denied} {error.message}")
            spot => Step("{spot.latitude} {spot.longitude} {spot.accuracy} {spot.altitude ?? -1.0} {spot.at.nanoseconds}")
        }
        Msg.Take => Step(shown, [take_photo(Msg.Shot)])
        Msg.Pick => Step(shown, [pick_photo(Msg.Shot)])
        Msg.Shot { photo } => match photo {
            Failure(error) => Step("failed {error.message}")
            none => Step("gave up")
            found => Step("{found.name} {found.kind} {found.bytes.length()}")
        }
    }
}

App("nothing", view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "where.dst",
        r#"[{"click":"Precise"},{"click":"Rough"},{"click":"Take"},{"click":"Pick"}]"#,
    );
    let joined = shown.join("\n");
    let seen: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.split("seen: ").nth(1))
        .map(|rest| rest.split('<').next().unwrap())
        .collect();
    assert_eq!(
        seen,
        [
            "nothing",
            "59.91 10.75 20.0 -1.0 1700000000000000000",
            "true User denied Geolocation",
            "shot.jpg image/jpeg 4",
            "shot.jpg image/jpeg 4",
        ],
        "{joined}"
    );
    let asked: Vec<&String> = shown
        .iter()
        .filter(|line| line.starts_with("phone: "))
        .collect();
    assert_eq!(
        asked,
        [
            "phone: position high accuracy true",
            "phone: position high accuracy false",
            "phone: photo image/* capture environment",
            "phone: photo image/* capture none",
        ],
        "{joined}"
    );
}

#[test]
fn a_widgets_page_hears_the_microphone() {
    // The test's browser gives two channels, mixed into a WAV file of one,
    // then refuses the microphone.
    if !tools() {
        return;
    }
    let work = work("microphone");
    std::fs::write(
        work.join("memo.dst"),
        r#"from ui import App, Ui, Step, column, text, button, record, stop_recording
from device import Recording, RecordingError, DeviceProblem

enum Msg {
    Record
    Stop
    Heard { heard: Recording ! RecordingError }
}

fun view(shown: String) -> Ui<Msg> {
    column {
        text("seen: {shown}")
        button("Record", on_click = Msg.Record)
        button("Stop", on_click = Msg.Stop)
    }
}

fun update(shown: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Record => Step(shown, [record(Msg.Heard)])
        Msg.Stop => Step(shown, [stop_recording()])
        Msg.Heard { heard } => match heard {
            Failure(error) => Step("{error.problem == DeviceProblem.Denied} {error.message}")
            sound => Step("{(sound.seconds() * 44100.0)} samples, {sound.bytes.length()} bytes, {sound.bytes.slice(40, 50).to_list()}")
        }
    }
}

App("nothing", view, update).start()
"#,
    )
    .unwrap();
    let shown = page(
        &work,
        "memo.dst",
        r#"[{"click":"Stop"},{"click":"Record"},{"click":"Record"},{"click":"Stop"},{"click":"Record"}]"#,
    );
    let joined = shown.join("\n");
    let seen: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.split("seen: ").nth(1))
        .map(|rest| rest.split('<').next().unwrap())
        .collect();
    assert_eq!(
        seen,
        [
            "nothing",
            "nothing",
            "nothing",
            "false the microphone is recording already",
            "3.0 samples, 50 bytes, [6, 0, 0, 0, 0, 48, 1, 128, 255, 127]",
            "true Permission denied",
        ],
        "{joined}"
    );
    let asked: Vec<&String> = shown
        .iter()
        .filter(|line| line.starts_with("phone: "))
        .collect();
    assert_eq!(
        asked,
        ["phone: microphone", "phone: microphone off"],
        "{joined}"
    );
}

#[test]
fn a_pages_menu_shortcuts_click_their_items() {
    // The items of closed menus, unless they are off, and of a menu in one.
    if !tools() {
        return;
    }
    let work = work("menus");
    std::fs::write(
        work.join("menus.dst"),
        r#"from ui import App, Ui, Step, Head, column, text, text_field, menu, menu_item, divider
from graphics import Key

enum Msg {
    New
    Save
    SaveAs
    Dark
    Typed { value: String }
}

class Doc {
    log: List<String> = []
    dark: Bool = false
    name: String = ""
}

fun menus(doc: Doc) -> List<Ui<Msg>> {
    [
        menu("File") {
            menu_item("New", Msg.New, shortcut = Key.Letter("n"))
            divider()
            menu_item("Save", Msg.Save, shortcut = Key.Letter("s"), enabled = doc.log.length() > 0)
            menu_item("Save as...", Msg.SaveAs, shortcut = Key.Letter("s"), shift = true)
        },
        menu("View") {
            menu_item("Dark", Msg.Dark, checked = doc.dark)
            menu("Zoom") {
                menu_item("In", Msg.New, shortcut = Key.Letter("x"))
            }
        },
    ]
}

fun view(doc: Doc) -> Ui<Msg> {
    column(padding = 16, gap = 8) {
        text("done: {doc.log.join(", ")}")
        text_field(doc.name, Msg.Typed, label = "Name", id = "name")
    }
}

fun update(doc: Doc, message: Msg) -> Step<Doc, Msg> {
    fun did(what: String) -> Step<Doc, Msg> {
        Step(doc.with(log = doc.log.append(what)))
    }
    match message {
        Msg.New => did("new")
        Msg.Save => did("save")
        Msg.SaveAs => did("save as")
        Msg.Dark => Step(doc.with(dark = !doc.dark))
        Msg.Typed { value } => Step(doc.with(name = value))
    }
}

App(Doc(), view, update, menus = menus).start()
"#,
    )
    .unwrap();
    let steps = r#"[{"shortcut":"s"},{"shortcut":"n"},{"shortcut":"s"},{"shortcut":"Shift+s"},{"shortcut":"x"},{"shortcut":"q"}]"#;
    let shown = page(&work, "menus.dst", steps);
    let seen: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.split("done: ").nth(1))
        .map(|rest| rest.split('<').next().unwrap())
        .collect();
    assert_eq!(
        seen,
        [
            "",
            "",
            "new",
            "new, save",
            "new, save, save as",
            "new, save, save as, new",
            "new, save, save as, new",
        ]
    );
    assert!(shown[0].contains("aria-keyshortcuts=\"Control+Shift+s\""));
}

#[test]
fn a_graphics_app_in_a_page_hears_gamepads() {
    if !tools() {
        return;
    }
    let work = work("pads");
    std::fs::write(
        work.join("pads.dst"),
        r##"from graphics import App, Scene, Step, Gamepad, PadButton, scene, title, save, rumble

enum Msg {
    Pad { news: Gamepad }
}

fun draw(log: List<String>) -> Scene<Msg> {
    scene()
}

fun told(news: Gamepad) -> String {
    match news {
        Gamepad.Connected { pad, name } => "{pad} on {name}"
        Gamepad.Disconnected { pad } => "{pad} off"
        Gamepad.Pressed { pad, button } => "{pad} down {button == PadButton.East}"
        Gamepad.Released { pad, button } => "{pad} up"
        Gamepad.Moved { pad, axis, value } => "{pad} axis {value}"
    }
}

fun update(log: List<String>, message: Msg) -> Step<List<String>, Msg> {
    match message {
        Msg.Pad { news } => {
            next = log.append(told(news))
            Step(next, [title(told(news)), save("pads", next.join(";")), rumble(0, 1.0, 50)])
        }
    }
}

none_yet: List<String> = []
App(none_yet, draw, update, width = 20, height = 20, on_gamepad = Msg.Pad).start()
"##,
    )
    .unwrap();
    let shown = app(
        &work,
        "pads.dst",
        r#"[{"pad":{"id":"Pad X"}},{"pad":{"id":"Pad X","pressed":[1],"axes":[-0.5,0,0,0]}},{"pad":null}]"#,
    );
    let titles: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.strip_prefix("title "))
        .map(|line| line.split(" | ").next().unwrap())
        .collect();
    assert_eq!(titles[1], "0 on Pad X", "{shown:?}");
    assert_eq!(titles[2], "0 axis -0.5", "{shown:?}");
    assert_eq!(titles[3], "0 off", "{shown:?}");
    assert!(
        shown
            .iter()
            .any(|line| line.starts_with("rumbles dual-rumble 50 1")),
        "{shown:?}"
    );
}

/// `[web] share_target`: the manifest tells the browser where the page takes
/// what other apps share.
#[test]
fn an_installed_page_takes_what_is_shared() {
    if !tools() {
        return;
    }
    let work = work("share-target");
    let page = "\
from ui import App, Ui, Step, text

enum Msg {
    Never
}

fun view(state: Int) -> Ui<Msg> {
    text(\"{state}\")
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

app = App(1, view, update)

@app.route(\"/lists/{list}/new\")
fun new_gift(state: Int, list: Int, url: String?) -> Ui<Msg> {
    text(\"{list} {url ?? \"\"}\")
}

app.start()
";
    std::fs::write(work.join("page.dst"), page).unwrap();
    let build = |settings: &str| {
        std::fs::write(
            work.join("destrier.toml"),
            format!("[package]\nname = \"gifts\"\n\n[web]\n{settings}\n"),
        )
        .unwrap();
        let built = dst(
            &work,
            &["build", "--target", "web", "page.dst", "-o", "site"],
        );
        (
            built.status.success(),
            String::from_utf8_lossy(&built.stderr).into_owned(),
        )
    };
    let (_, errors) = build("offline = true\nshare_target = \"/new\"");
    assert!(
        errors.contains(
            "`share_target` in `[web]` is `/new`, which is no route of the page: \
             it has `/lists/{list}/new`"
        ),
        "{errors}"
    );
    let (_, errors) = build("offline = true\nshare_target = \"new\"");
    assert!(
        errors.contains("`share_target` in `[web]` is the path of a route, such as \"/new\""),
        "{errors}"
    );
    let (_, errors) = build("share_target = \"/lists/1/new\"");
    assert!(errors.contains("needs `offline = true`"), "{errors}");
    let (done, errors) = build("offline = true\nshare_target = \"/lists/1/new\"");
    assert!(done, "{errors}");
    let manifest = std::fs::read_to_string(work.join("site/manifest.webmanifest")).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(
        manifest["share_target"],
        serde_json::json!({
            "action": "./lists/1/new",
            "method": "GET",
            "params": {"title": "title", "text": "text", "url": "url"},
        })
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// `[web] offline = true`: the page's worker keeps its files and answers
/// without a network; it shows the notifications of the server's `push`
/// module in every page.
#[test]
fn a_page_is_kept_for_offline() {
    if !tools() {
        return;
    }
    let work = work("offline");
    let page = "\
from ui import App, Ui, Step, text

enum Msg {
    Never
}

fun view(state: Int) -> Ui<Msg> {
    text(\"{state}\")
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(1, view, update).start()
";
    std::fs::write(work.join("page.dst"), page).unwrap();
    std::fs::copy(
        root().join("examples/images/checker.png"),
        work.join("icon.png"),
    )
    .unwrap();
    let worker = |manifest: &str| {
        std::fs::write(
            work.join("destrier.toml"),
            format!("[package]\nname = \"tasks\"\n\n{manifest}"),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(work.join("site"));
        let built = dst(
            &work,
            &["build", "--target", "web", "page.dst", "-o", "site"],
        );
        if !built.status.success() {
            return String::from_utf8_lossy(&built.stderr).into_owned();
        }
        let ran = Command::new("node")
            .arg(root().join("tests/browser/offline.mjs"))
            .arg("site")
            .current_dir(&work)
            .output()
            .expect("node runs");
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        String::from_utf8(ran.stdout).unwrap()
    };
    let site = "https://example.org/app/";
    let pushed = |title: &str, icon: &str| {
        format!(
            "[[\"Ann\",{{\"body\":\"Hi\",\"data\":\"{{\\\"title\\\":\\\"Ann\\\",\\\"body\\\":\\\"Hi\\\",\\\"data\\\":{{}},\\\"sound\\\":false,\\\"group\\\":\\\"chat\\\"}}\",\"silent\":true{icon},\"tag\":\"chat\",\"renotify\":false}}],\
             [\"{title}\",{{\"body\":\"\",\"data\":\"{{\\\"title\\\":\\\"\\\",\\\"body\\\":\\\"\\\",\\\"data\\\":{{}},\\\"sound\\\":true}}\",\"silent\":false{icon}}}]]\n\
             [{{\"destrier\":\"push\",\"opened\":false,\"text\":\"{{\\\"title\\\":\\\"Seen\\\",\\\"body\\\":\\\"\\\",\\\"data\\\":{{}},\\\"sound\\\":true}}\"}},\"focused\",{{\"destrier\":\"push\",\"opened\":true,\"text\":\"{{}}\"}},\"opened {site}\",{{\"destrier\":\"push\",\"opened\":true,\"text\":\"{{}}\"}}]\n"
        )
    };
    assert_eq!(
        worker(
            "[web]\noffline = true\nname = \"My tasks\"\nicon = \"icon.png\"\ncolor = \"#2d6cdf\"\n"
        ),
        format!(
            "other, destrier files VERSION {site}\n\
             kept {site}destrier.js\n\
             undefined undefined\n\
             page {site}list\n\
             page {site}list\n\
             import {{ run }} from \"{site}destrier.js\";\n{}",
            pushed("My tasks", &format!(",\"icon\":\"{site}app-icon.png\""))
        )
    );
    let read = |file: &str| std::fs::read_to_string(work.join("site").join(file)).unwrap();
    let html = read("index.html");
    assert!(
        html.contains("<link rel=\"manifest\" href=\"./manifest.webmanifest\">")
            && html.contains("navigator.serviceWorker?.register(\"./service-worker.js\")"),
        "{html}"
    );
    let manifest = read("manifest.webmanifest");
    assert!(
        manifest.contains("\"name\": \"My tasks\"")
            && manifest.contains("\"src\": \"app-icon.png\""),
        "{manifest}"
    );
    // Without it, the worker only shows notifications, and lets go of what
    // an earlier build kept.
    assert_eq!(
        worker(""),
        format!(
            "other\nundefined\nundefined undefined\nundefined\nundefined\nundefined\n{}",
            pushed("page", "")
        )
    );
    assert!(!read("index.html").contains("serviceWorker"));
    assert!(!work.join("site/manifest.webmanifest").exists());
    let refused = worker("[web]\nofline = true\n");
    assert!(
        refused.contains("`[web]` has no `ofline`: it takes `offline`, `name`, `icon`, `color` and `share_target`"),
        "{refused}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn floats_have_the_same_digits_in_a_page_and_in_a_program() {
    // Issue #465: each system's own sine and exponential differed in the
    // last digit.
    if !tools() {
        return;
    }
    let work = work("digits");
    let lines = r#"fun line(index: Int) -> String {
    x = index.to_float() * 0.37
    y = index.to_float() / 3000.0
    first = "{x.sine()} {x.cosine()} {x.tangent()} {(0.0 - x / 1000.0).exponential()}"
    second = "{2.0.power(x / 100.0)} {(x + 1.0).log()} {(x + 1.0).log10()} {y.arc_sine()}"
    third = "{y.arc_cosine()} {x.arc_tangent()} {Float.arc_tangent2(y, x)} {(x * 1.0e9).sine()}"
    "{first} {second} {third}"
}

fun digits() -> String {
    fun add(sum: Int, byte: Int) -> Int { (sum * 31 + byte) % 1000000007 }
    lines = (0..3000).to_list().map(line).join("\n")
    "sum {lines.to_bytes().to_list().fold(7, add)}"
}
"#;
    std::fs::write(work.join("digits.dst"), lines).unwrap();
    std::fs::write(
        work.join("program.dst"),
        "from digits import digits\n\nprint(digits())\n",
    )
    .unwrap();
    std::fs::write(
        work.join("shown.dst"),
        r#"from digits import digits
from ui import App, Step, Ui, text

fun view(state: String) -> Ui<Int> { text(state) }

fun update(state: String, message: Int) -> Step<String, Int> { Step(state) }

App(digits(), view, update).start()
"#,
    )
    .unwrap();
    let ran = dst(&work, &["run", "program.dst"]);
    let program = String::from_utf8_lossy(&ran.stdout).trim().to_string();
    assert!(
        program.starts_with("sum "),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let shown = page(&work, "shown.dst", "[]");
    assert!(shown[0].contains(&program), "{program}: {}", shown[0]);
}
