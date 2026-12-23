//! The commands around a project: `dst new`, `dst repl`, `dst docs` and
//! `dst bench`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn dst(folder: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(folder)
        .output()
        .unwrap()
}

fn folder(name: &str) -> PathBuf {
    let folder =
        std::env::temp_dir().join(format!("destrier-tooling-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

#[track_caller]
fn succeeds(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// Each project `dst new` makes is formatted, compiles, and its tests pass.
#[test]
fn a_new_project_runs_and_passes_its_tests() {
    let work = folder("new");
    let made = succeeds(&dst(&work, &["new", "My shop"]));
    assert!(made.starts_with("made My shop/, a command line program\n"));
    let shop = work.join("My shop");
    let manifest = std::fs::read_to_string(shop.join("destrier.toml")).unwrap();
    assert_eq!(manifest, "[package]\nname = \"my_shop\"\n");
    let greeted = succeeds(&dst(&shop, &["run", "main.dst", "Ada", "Ben"]));
    assert_eq!(greeted, "Hello, Ada!\nHello, Ben!\n");

    // What is there already stays.
    let again = dst(&work, &["new", "My shop"]);
    assert_eq!(again.status.code(), Some(2));
    assert_eq!(text(&again.stderr), "error: `My shop` is already there\n");
    let unknown = dst(&work, &["new", "--template", "game", "other"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(text(&unknown.stderr).contains("there is no template `game`: use one of\n  program "));

    succeeds(&dst(&work, &["new", "--template", "server", "api"]));
    succeeds(&dst(&work, &["new", "counter", "--template", "app"]));
    for project in ["My shop", "api", "counter"] {
        let project = work.join(project);
        assert_eq!(succeeds(&dst(&project, &["format", "--check", "."])), "");
        succeeds(&dst(&project, &["check", "main.dst"]));
        let tested = succeeds(&dst(&project, &["test"]));
        assert!(tested.contains("1 passed, 0 failed"), "{tested}");
    }
    let _ = std::fs::remove_dir_all(&work);
}

fn typed(folder: &Path, lines: &str) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("repl")
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    (text(&output.stdout), text(&output.stderr))
}

#[test]
fn the_repl_runs_what_is_typed() {
    let work = folder("repl");
    std::fs::write(
        work.join("shapes.dst"),
        "class Point {\n    x: Int\n    y: Int\n}\n",
    )
    .unwrap();
    let (out, errors) = typed(
        &work,
        "\
1 + 2
from shapes import Point
x = 5
start = Point(x, 3)
fun double(n: Int) -> Int {
    print(\"doubling {n}\")
    n * 2
}
twice = double(x)
print(\"once\")
twice + 1
x = 7
start
for i in 1..=2 {
    print(i)
}
from files import read_file
read_file(\"none.txt\")
:type [start]
:show
:save session_kept.dst
",
    );
    assert_eq!(errors, "");
    assert_eq!(
        out,
        "\
3: Int
5: Int
shapes.Point(x = 5, y = 3): shapes.Point
doubling 5
10: Int
once
11: Int
7: Int
shapes.Point(x = 7, y = 3): shapes.Point
1
2
Failure(none.txt: No such file or directory): String ! FileError
List<shapes.Point>
from shapes import Point
from files import read_file
fun double(n: Int) -> Int {
    print(\"doubling {n}\")
    n * 2
}
x = 7
start = Point(x, 3)
twice = double(x)
wrote session_kept.dst
"
    );
    let ran = succeeds(&dst(&work, &["run", "session_kept.dst"]));
    assert_eq!(ran, "doubling 7\n");

    // What does not compile is told, and not kept.
    let (out, errors) = typed(&work, "y = missing\ny\n\"a\" + 1\n2\n:nothing\n");
    assert_eq!(out, "2: Int\n");
    assert!(errors.contains("unknown name `missing`"), "{errors}");
    assert!(errors.contains("unknown name `y`"), "{errors}");
    assert!(
        errors.contains("`+` cannot combine `String` and `Int`"),
        "{errors}"
    );
    assert!(errors.contains("unknown command `:nothing`"), "{errors}");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn docs_describe_each_module() {
    let work = folder("docs");
    std::fs::create_dir_all(work.join("shop")).unwrap();
    std::fs::write(work.join("destrier.toml"), "[package]\nname = \"shop\"\n").unwrap();
    std::fs::write(
        work.join("shop/orders.dst"),
        "// Orders.\n\n// What is bought.\nclass Order {\n    total: Int\n}\n",
    )
    .unwrap();
    std::fs::write(
        work.join("main.dst"),
        "from shop.orders import Order\n\n// Pays `order`. Now.\nfun pay(order: Order) -> Int {\n    order.total\n}\n\nprint(pay(Order(2)))\n",
    )
    .unwrap();
    let wrote = succeeds(&dst(&work, &["docs", "--output", "site"]));
    assert_eq!(wrote, "wrote site/index.html\n");
    let page = |name: &str| std::fs::read_to_string(work.join("site").join(name)).unwrap();
    let index = page("index.html");
    assert!(index.contains("<h1>shop</h1>"), "{index}");
    assert!(
        index.contains(
            "<li><a href=\"main.html#pay\"><code>pay</code></a>: Pays <code>order</code>.</li>"
        ),
        "{index}"
    );
    let main = page("main.html");
    assert!(
        main.contains("fun pay(order: <a href=\"shop.orders.html#Order\">Order</a>) -&gt; Int"),
        "{main}"
    );
    assert!(page("shop.orders.html").contains("<p>What is bought.</p>"));
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn benchmarks_are_measured_and_compared() {
    let work = folder("bench");
    std::fs::write(
        work.join("sorts.dst"),
        "\
@benchmark
fun sums() -> Int {
    (1..=100).to_list().sum()
}

@benchmark
fun sorting() -> () -> List<Int> {
    numbers = (0..1000).to_list().reversed()
    fun work() -> List<Int> {
        numbers.sorted()
    }
    work
}

@benchmark
fun breaks() -> Int {
    panic(\"no\")
}
",
    )
    .unwrap();
    let ran = succeeds(&dst(&work, &["bench", "--match", "s", "--match", "sums"]));
    assert_eq!(ran.lines().count(), 1, "{ran}");
    assert!(ran.starts_with("sorts.dst  sums  "), "{ran}");
    let failed = dst(&work, &["bench", "--save", "before.json"]);
    assert_eq!(failed.status.code(), Some(1));
    let failed = text(&failed.stdout);
    assert!(
        failed.contains("sorts.dst  breaks   FAIL  panic: no"),
        "{failed}"
    );
    let saved = std::fs::read_to_string(work.join("before.json")).unwrap();
    assert!(saved.contains("sorts.dst  sorting"), "{saved}");
    // A thousand times longer before: faster now, however busy the machine.
    std::fs::write(
        work.join("before.json"),
        "{\"sorts.dst  sums\": {\"nanoseconds\": 1e12, \"spread\": 1}}",
    )
    .unwrap();
    let compared = succeeds(&dst(
        &work,
        &["bench", "--compare", "before.json", "--match", "sums"],
    ));
    assert!(compared.contains("% faster"), "{compared}");
    let _ = std::fs::remove_dir_all(&work);
}
