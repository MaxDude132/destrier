//! `dst coverage` and `dst debug` (spec item 143): the probes put before
//! each line of code, the coverage report, and a debugging session driven
//! as an editor drives it, over the Debug Adapter Protocol.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn dst() -> Command {
    Command::new(env!("CARGO_BIN_EXE_dst"))
}

fn folder(name: &str) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("destrier-probes-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("a temporary folder");
    folder
}

const PROGRAM: &str = "\
fun classify(n: Int) -> String {
    if n < 0 {
        return \"negative\"
    }
    if n == 0 {
        \"zero\"
    } else {
        \"positive\"
    }
}

fun unused(x: Int) -> Int {
    y = x * 2
    y + 1
}

class Point {
    x: Int
    y: Int

    fun sum() -> Int {
        self.x + self.y
    }
}

items = [1, 2, 3]
for item in items {
    print(classify(item))
}
point = Point(x = 1, y = 2)
total = point.sum()
label = match point.x {
    1 => \"one\"
    _ => \"other\"
}
print(\"{total} {label}\")
";

#[test]
fn coverage_counts_each_line_of_code() {
    let folder = folder("coverage");
    std::fs::write(folder.join("app.dst"), PROGRAM).unwrap();
    let output = dst()
        .args([
            "coverage", "--lcov", "app.lcov", "--html", "report", "app.dst",
        ])
        .current_dir(&folder)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "positive\npositive\npositive\n3 one\n"
    );
    assert!(
        stderr.contains("app.dst   70.6%  12/17  not run: 3, 6, 13-14, 34"),
        "{stderr}"
    );
    assert!(stderr.contains("total     70.6%  12/17"), "{stderr}");
    let lcov = std::fs::read_to_string(folder.join("app.lcov")).unwrap();
    let path = std::fs::canonicalize(folder.join("app.dst")).unwrap();
    assert!(
        lcov.starts_with(&format!(
            "TN:\nSF:{}\n",
            destrier::source::shown_path(&path)
        )),
        "{lcov}"
    );
    // The loop's body ran three times, the function never.
    for line in [
        "DA:2,3", "DA:3,0", "DA:13,0", "DA:28,3", "DA:30,1", "LF:17", "LH:12",
    ] {
        assert!(lcov.lines().any(|found| found == line), "{line} in\n{lcov}");
    }
    // The HTML report: a table of files, and each file's lines marked.
    let index = std::fs::read_to_string(folder.join("report/index.html")).unwrap();
    assert!(index.contains("<a href=\"0.html\">app.dst</a>"), "{index}");
    assert!(
        index.contains("12 of 17 lines of code ran (70.6%)"),
        "{index}"
    );
    let page = std::fs::read_to_string(folder.join("report/0.html")).unwrap();
    assert!(page.contains("<tr class=\"run\" id=\"L28\"><td class=\"number\">28</td><td class=\"count\">3×</td><td class=\"text\">    print(classify(item))</td></tr>"), "{page}");
    assert!(page.contains("<tr class=\"missed\" id=\"L3\">"), "{page}");
    assert!(
        page.contains("<td class=\"text\">        return &quot;negative&quot;</td>"),
        "{page}"
    );
    assert!(page.contains("<tr class=\"\" id=\"L1\">"), "{page}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn coverage_counts_lines_run_on_the_thread_pool() {
    let folder = folder("pool");
    std::fs::write(
        folder.join("app.dst"),
        "\
fun slow(n: Int) -> Int {
    if n < 2 {
        return n
    }
    slow(n - 1) + slow(n - 2)
}

a = slow(15)
b = slow(16)
print(a + b)
",
    )
    .unwrap();
    let output = dst()
        .args(["coverage", "--lcov", "app.lcov", "app.dst"])
        .current_dir(&folder)
        .env("DESTRIER_THREADS", "4")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1597\n");
    let lcov = std::fs::read_to_string(folder.join("app.lcov")).unwrap();
    // slow(15) and slow(16) make 1973 + 3193 calls, 987 + 1597 of them
    // with n < 2, all counted although the two run at once.
    assert!(lcov.contains("DA:2,5166\n"), "{lcov}");
    assert!(lcov.contains("DA:3,2584\n"), "{lcov}");
    assert!(lcov.contains("DA:5,2582\n"), "{lcov}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn coverage_is_written_when_the_program_fails() {
    let folder = folder("failure");
    std::fs::write(
        folder.join("app.dst"),
        "print(\"before\")\npanic(\"stop\")\nprint(\"after\")\n",
    )
    .unwrap();
    let output = dst()
        .args(["coverage", "app.dst"])
        .current_dir(&folder)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(101));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("app.dst   66.7%  2/3  not run: 3"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// Every program under tests/cases/run prints the same, and frees
/// everything, when built with coverage counters and with the debugger's
/// probes (run without a debugger: the probes only check that none is
/// there), which also turn off running statements at once and freeing
/// values early.
#[test]
fn every_run_case_prints_the_same_with_probes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
    let mut cases: Vec<PathBuf> = std::fs::read_dir(root.join("run"))
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "dst"))
        .filter(|path| path.with_extension("output").is_file())
        .collect();
    cases.sort();
    // One worker per core, each taking the next case from the list: the
    // `ui_*` cases build for seconds each, and cut into one slice per core in
    // name order they all fell in the last slice, which ran 2.5 times longer
    // than the others.
    let threads = std::thread::available_parallelism().map_or(2, |count| count.get());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let root = root.clone();
                let cases = &cases;
                let next = &next;
                scope.spawn(move || {
                    let mut failures = Vec::new();
                    while let Some(case) =
                        cases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        let name = case.strip_prefix(&root).unwrap().display().to_string();
                        let expected =
                            std::fs::read_to_string(case.with_extension("output")).unwrap();
                        let fails = case.with_extension("errors").is_file();
                        for mode in ["coverage", "debug"] {
                            // The debugger keeps every value to show it, so
                            // each step copies what these cases hand on: it
                            // would take gigabytes and minutes. The same programs with
                            // fewer steps are `state_handed_a_little*`.
                            if mode == "debug" && name.starts_with("run/state_handed_on") {
                                continue;
                            }
                            let mut command = dst();
                            if mode == "coverage" {
                                command.args(["coverage", &name]);
                            } else {
                                command.args(["run", &name]).env("DESTRIER_PROBES", "debug");
                            }
                            // The browser module's own cases use the web layer
                            // under widgets, as in tests/cases.rs (spec item 203).
                            if web_layer_case(case) {
                                command.env("DESTRIER_WEB_LAYER", "1");
                            }
                            let output = command
                                .current_dir(&root)
                                .env("DESTRIER_CHECK_LEAKS", "1")
                                .env("DESTRIER_SYSTEM_FONTS", "0")
                                .output()
                                .unwrap();
                            let stdout = String::from_utf8_lossy(&output.stdout);
                            if stdout != expected || output.status.success() == fails {
                                failures.push(format!(
                                    "{name} with {mode} probes:\n{stdout}\n{}",
                                    String::from_utf8_lossy(&output.stderr)
                                ));
                            }
                        }
                    }
                    failures
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Whether a case is one of the browser module's own, which import the web
/// layer under widgets that programs no longer may (spec item 203).
fn web_layer_case(case: &Path) -> bool {
    let name = case
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    name.starts_with("browser_") || name.starts_with("page_")
}

/// An editor's side of a debugging session.
struct Editor {
    adapter: std::process::Child,
    messages: mpsc::Receiver<Value>,
    sequence: i64,
    output: String,
    console: String,
    pending: Vec<Value>,
}

impl Editor {
    fn start() -> Editor {
        let mut adapter = dst()
            .arg("debug")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = adapter.stdout.take().unwrap();
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some(value) = header.strip_prefix("Content-Length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if sender.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    return;
                }
            }
        });
        Editor {
            adapter,
            messages,
            sequence: 0,
            output: String::new(),
            console: String::new(),
            pending: Vec::new(),
        }
    }

    #[track_caller]
    fn request(&mut self, command: &str, arguments: Value) -> Value {
        self.sequence += 1;
        let body = json!({
            "seq": self.sequence,
            "type": "request",
            "command": command,
            "arguments": arguments,
        })
        .to_string();
        let stdin = self.adapter.stdin.as_mut().unwrap();
        write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        stdin.flush().unwrap();
        let sequence = self.sequence;
        self.wait(|message| message["type"] == "response" && message["request_seq"] == sequence)
    }

    /// The next message `wanted` takes, in order. Others are kept for a
    /// later wait: a step's `stopped` event may come before its response.
    #[track_caller]
    fn wait(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        if let Some(index) = self.pending.iter().position(&wanted) {
            return self.pending.remove(index);
        }
        loop {
            let message = self
                .messages
                .recv_timeout(Duration::from_secs(120))
                .expect("a message from the debugger");
            if message["event"] == "output" && message["body"]["category"] == "stdout" {
                self.output
                    .push_str(message["body"]["output"].as_str().unwrap());
            }
            if message["event"] == "output" && message["body"]["category"] == "console" {
                let text = message["body"]["output"].as_str().unwrap();
                if !text.starts_with("building ") {
                    self.console.push_str(text);
                }
            }
            if wanted(&message) {
                return message;
            }
            if message["type"] == "event" && message["event"] != "output" {
                self.pending.push(message);
            }
        }
    }

    #[track_caller]
    fn stopped(&mut self) -> Value {
        self.wait(|message| message["event"] == "stopped" || message["event"] == "terminated")
    }

    /// `(function, line)` of each frame, and `name = value` of each binding.
    #[track_caller]
    fn place(&mut self) -> (Vec<(String, u64)>, Vec<String>) {
        let frames = self.request("stackTrace", json!({"threadId": 1}));
        let frames = frames["body"]["stackFrames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|frame| {
                (
                    frame["name"].as_str().unwrap().to_string(),
                    frame["line"].as_u64().unwrap(),
                )
            })
            .collect();
        let scopes = self.request("scopes", json!({"frameId": 0}));
        let reference = scopes["body"]["scopes"][0]["variablesReference"].clone();
        let variables = self.request("variables", json!({"variablesReference": reference}));
        let variables = variables["body"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variable| {
                format!(
                    "{} = {}",
                    variable["name"].as_str().unwrap(),
                    variable["value"].as_str().unwrap()
                )
            })
            .collect();
        (frames, variables)
    }
}

fn frames(list: &[(&str, u64)]) -> Vec<(String, u64)> {
    list.iter()
        .map(|(name, line)| (name.to_string(), *line))
        .collect()
}

#[test]
fn a_debugging_session_stops_steps_and_shows_bindings() {
    let folder = folder("debug");
    let program = folder.join("app.dst");
    std::fs::write(&program, PROGRAM).unwrap();
    let path = std::fs::canonicalize(&program).unwrap();
    let path = path.to_str().unwrap();
    let mut editor = Editor::start();
    let initialized = editor.request("initialize", json!({"adapterID": "destrier"}));
    assert_eq!(
        initialized["body"]["supportsConfigurationDoneRequest"],
        true
    );
    let launched = editor.request(
        "launch",
        json!({"program": path, "cwd": folder.to_str().unwrap()}),
    );
    assert_eq!(launched["success"], true, "{launched}");
    editor.wait(|message| message["event"] == "initialized");
    // Line 4 holds no code: the breakpoint moves to line 5.
    let set = editor.request(
        "setBreakpoints",
        json!({"source": {"path": path}, "breakpoints": [{"line": 4}, {"line": 31}]}),
    );
    assert_eq!(
        set["body"]["breakpoints"],
        json!([{"verified": true, "line": 5}, {"verified": true, "line": 31}])
    );
    editor.request("configurationDone", json!({}));

    let stop = editor.stopped();
    assert_eq!(stop["body"]["reason"], "breakpoint");
    let (stack, bindings) = editor.place();
    assert_eq!(stack, frames(&[("classify", 5), ("script", 28)]));
    assert_eq!(bindings, ["n = 1"]);

    // Step over: the `else` branch.
    editor.request("next", json!({"threadId": 1}));
    assert_eq!(editor.stopped()["body"]["reason"], "step");
    assert_eq!(editor.place().0, frames(&[("classify", 8), ("script", 28)]));

    // Step out: back in the loop, for the next item, which stops at the
    // breakpoint again.
    editor.request("stepOut", json!({"threadId": 1}));
    editor.stopped();
    let (stack, bindings) = editor.place();
    assert_eq!(stack, frames(&[("script", 28)]));
    assert_eq!(bindings, ["items = [1, 2, 3]", "item = 2"]);
    editor.request("continue", json!({"threadId": 1}));
    editor.stopped();
    assert_eq!(editor.place().1, ["n = 2"]);

    // Clear the breakpoint in `classify`: the next stop is line 31.
    editor.request(
        "setBreakpoints",
        json!({"source": {"path": path}, "breakpoints": [{"line": 31}]}),
    );
    editor.request("continue", json!({"threadId": 1}));
    editor.stopped();
    assert_eq!(editor.place().0, frames(&[("script", 31)]));

    // Step in to `Point.sum`, then over, where the class is shown field by
    // field.
    editor.request("stepIn", json!({"threadId": 1}));
    editor.stopped();
    let (stack, bindings) = editor.place();
    assert_eq!(stack, frames(&[("Point.sum", 22), ("script", 31)]));
    assert_eq!(bindings, ["self = Point(x = 1, y = 2)"]);
    let hover = editor.request(
        "evaluate",
        json!({"expression": "self", "context": "hover"}),
    );
    assert_eq!(hover["body"]["result"], "Point(x = 1, y = 2)");
    editor.request("stepOut", json!({"threadId": 1}));
    editor.stopped();
    let (stack, bindings) = editor.place();
    assert_eq!(stack, frames(&[("script", 32)]));
    assert_eq!(
        bindings,
        [
            "items = [1, 2, 3]",
            "point = Point(x = 1, y = 2)",
            "total = 3"
        ]
    );

    editor.request("continue", json!({"threadId": 1}));
    assert_eq!(editor.stopped()["event"], "terminated");
    assert!(editor.output.ends_with("3 one\n"), "{}", editor.output);
    editor.request("disconnect", json!({}));
    let _ = editor.adapter.wait();
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn breakpoints_take_conditions_and_values_open() {
    let folder = folder("conditions");
    let program = folder.join("app.dst");
    std::fs::write(
        &program,
        "\
enum Shape {
    Circle { radius: Float }
    Square { side: Float, tags: List<String> }
    Empty
}

class Order {
    number: Int
    shapes: List<Shape>
    prices: Map<String, Int>
    parent: Order? = none
}

class Money {
    cents: Int

    fun to_string() -> String {
        \"{self.cents} cents\"
    }
}

fun look(order: Order, paid: Int ! String, money: Money) -> Int {
    order.number
}

fun refused() -> Int ! String {
    fail \"refused\"
}

fun pass(number: Int) -> Int {
    doubled = number * 2
    doubled + 1
}

print((1..=50).to_list().map(pass).length())
shapes = [Shape.Circle(1.5), Shape.Square(2.0, [\"a\"]), Shape.Empty]
first = Order(1, shapes, Map(\"tea\" -> 3))
second = Order(2, [], Map(\"tea\" -> 3), first)
print(look(second, refused(), Money(250)))
",
    )
    .unwrap();
    let path = std::fs::canonicalize(&program).unwrap();
    let path = path.to_str().unwrap();
    let mut editor = Editor::start();
    editor.request("initialize", json!({"adapterID": "destrier"}));
    let launched = editor.request(
        "launch",
        json!({"program": path, "cwd": folder.to_str().unwrap()}),
    );
    assert_eq!(launched["success"], true, "{launched}");
    editor.wait(|message| message["event"] == "initialized");
    let breakpoints = |editor: &mut Editor, list: Value| {
        editor.request(
            "setBreakpoints",
            json!({"source": {"path": path}, "breakpoints": list}),
        )["body"]["breakpoints"]
            .clone()
    };
    let set = breakpoints(
        &mut editor,
        json!([
            {"line": 32, "condition": "number > 20 && doubled % 7 == 0"},
            {"line": 31, "logMessage": "at {number}", "hitCondition": "% 25"},
            {"line": 24, "condition": "order.number =="},
        ]),
    );
    assert_eq!(set[0], json!({"verified": true, "line": 32}));
    assert_eq!(set[2]["message"], "a value is missing at the end");
    editor.request("configurationDone", json!({}));
    assert_eq!(editor.stopped()["body"]["reason"], "breakpoint");
    assert_eq!(editor.place().1, ["number = 21", "doubled = 42"]);
    editor.request("continue", json!({"threadId": 1}));
    editor.stopped();
    assert_eq!(editor.place().1, ["number = 28", "doubled = 56"]);
    let evaluate = |editor: &mut Editor, text: &str| {
        editor.request("evaluate", json!({"expression": text, "context": "watch"}))
    };
    assert_eq!(
        evaluate(&mut editor, "doubled + 1 == 57")["body"]["result"],
        "true"
    );
    assert_eq!(
        evaluate(&mut editor, "missing")["message"],
        "there is no binding `missing` here"
    );

    breakpoints(&mut editor, json!([{"line": 22}]));
    editor.request("continue", json!({"threadId": 1}));
    editor.stopped();
    let shapes =
        "[Shape.Circle(radius = 1.5), Shape.Square(side = 2.0, tags = [\"a\"]), Shape.Empty]";
    let first =
        format!("Order(number = 1, shapes = {shapes}, prices = Map(\"tea\" -> 3), parent = none)");
    let bindings = editor.place().1;
    assert_eq!(bindings.len(), 3, "{bindings:?}");
    assert!(
        bindings[0].starts_with("order = Order(number = 2, shapes = [], prices = Map("),
        "{bindings:?}"
    );
    assert_eq!(bindings[1], "paid = Failure(\"refused\")");
    assert_eq!(bindings[2], "money = 250 cents");
    // What is in a value, a level at a time.
    let parent = evaluate(&mut editor, "order.parent");
    assert_eq!(parent["body"]["result"], first.as_str());
    let inside = |editor: &mut Editor, reference: &Value| -> Vec<(String, String, Value)> {
        editor.request("variables", json!({"variablesReference": reference}))["body"]["variables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variable| {
                (
                    variable["name"].as_str().unwrap().to_string(),
                    variable["value"].as_str().unwrap().to_string(),
                    variable["variablesReference"].clone(),
                )
            })
            .collect()
    };
    let fields = inside(&mut editor, &parent["body"]["variablesReference"]);
    assert_eq!(fields[0], ("number".into(), "1".into(), json!(0)));
    assert_eq!(fields[1].1, shapes);
    let items = inside(&mut editor, &fields[1].2);
    assert_eq!(items[1].0, "[1]");
    let square = inside(&mut editor, &items[1].2);
    assert_eq!(square[0].0, "side");
    assert_eq!(square[1].1, "[\"a\"]");
    let price = evaluate(&mut editor, "order.parent.prices[\"tea\"] + 1");
    assert_eq!(price["body"]["result"], "4");
    assert_eq!(
        evaluate(&mut editor, "money.cents")["body"]["result"],
        "250"
    );

    editor.request("continue", json!({"threadId": 1}));
    assert_eq!(editor.stopped()["event"], "terminated");
    assert_eq!(editor.output, "50\n2\n");
    assert_eq!(editor.console, "at 25\n");
    editor.request("disconnect", json!({}));
    let _ = editor.adapter.wait();
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_program_that_does_not_compile_is_reported_to_the_editor() {
    let folder = folder("broken");
    let program = folder.join("app.dst");
    std::fs::write(&program, "print(missing)\n").unwrap();
    let mut editor = Editor::start();
    editor.request("initialize", json!({"adapterID": "destrier"}));
    let launched = editor.request(
        "launch",
        json!({"program": program.to_str().unwrap(), "cwd": folder.to_str().unwrap()}),
    );
    assert_eq!(launched["success"], false);
    editor.request("disconnect", json!({}));
    let _ = editor.adapter.wait();
    let _ = std::fs::remove_dir_all(&folder);
}
