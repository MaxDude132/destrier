//! Tests of the `log` library module (spec-questions item 137): levels,
//! fields, text and JSON lines, the three outputs, the environment's
//! defaults, lines held by atomic blocks, and the server's request lines.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-log-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    work
}

fn run(work: &PathBuf, program: &str, environment: &[(&str, &str)]) -> Output {
    std::fs::write(work.join("main.dst"), program).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["run", "main.dst"])
        .current_dir(work)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .env_remove("DESTRIER_LOG_LEVEL")
        .env_remove("DESTRIER_LOG_FORMAT")
        .envs(environment.iter().copied())
        .output()
        .expect("dst runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// The lines, each with its time replaced by `T`: the text after
/// `"time":"` up to the next quote in JSON, the first word in text.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            if let Some(start) = line.find("\"time\":\"") {
                let from = start + 8;
                let end = from + line[from..].find('"').unwrap();
                assert_eq!(end - from, 24, "an ISO time with milliseconds: {line}");
                format!("{}T{}", &line[..from], &line[end..])
            } else if line.starts_with("20") && line.as_bytes().get(23) == Some(&b'Z') {
                format!("T{}", &line[24..])
            } else {
                line.to_string()
            }
        })
        .collect()
}

const PROGRAM: &str = r#"
from log import Logger, Level, Output, Format

fun billing() -> Logger {
    Logger(name = "billing", fields = ["region" -> "eu"])
}

class Oops {
    fun to_string() -> String { "oops" }
}

fun job(fails: Bool) -> Int ! Oops {
    atomic {
        billing().info("inside", ["fails" -> "{fails}"])
        Logger(output = Output.Error).info("inside, on standard error")
        print("printed inside")
        if fails { fail Oops() }
    }
    1
}

print("first")
billing().info("charged", ["amount" -> "12", "note" -> "two words"])
billing().debug("only with DESTRIER_LOG_LEVEL=debug")
billing().adding(["order" -> "7"]).warning("late")
text = Logger(format = Format.Text)
text.error("one\nline", ["empty" -> "", "quote" -> "a\"b", "plain" -> "x"])
Logger(name = "audit", output = Output.File(path = "audit.log"), level = Level.Debug).debug("kept")
Logger(output = Output.Error, format = Format.Json).info("on standard error")
Logger(level = Level.Error).warning("never written")
print(Logger(level = Level.Warning).writes(Level.Info))
print(Logger(level = Level.Warning).writes(Level.Error))
done = job(false)!
undone = job(true) ! 1 : 0
print("last")
"#;

#[test]
fn lines_have_levels_fields_and_formats() {
    let work = work("lines");
    let output = run(&work, PROGRAM, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        lines(&stdout),
        [
            "first",
            r#"{"time":"T","level":"info","logger":"billing","message":"charged","region":"eu","amount":"12","note":"two words"}"#,
            r#"{"time":"T","level":"warning","logger":"billing","message":"late","region":"eu","order":"7"}"#,
            r#"T ERROR   one\nline empty="" quote="a\"b" plain=x"#,
            "false",
            "true",
            r#"{"time":"T","level":"info","logger":"billing","message":"inside","region":"eu","fails":"false"}"#,
            "printed inside",
            "last",
        ]
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        lines(&stderr),
        [
            r#"{"time":"T","level":"info","message":"on standard error"}"#,
            r#"{"time":"T","level":"info","message":"inside, on standard error"}"#,
        ]
    );
    let file = std::fs::read_to_string(work.join("audit.log")).unwrap();
    assert_eq!(
        lines(&file),
        [r#"{"time":"T","level":"debug","logger":"audit","message":"kept"}"#]
    );
}

#[test]
fn the_environment_sets_what_the_code_leaves_out() {
    let work = work("environment");
    let program = r#"
from log import Logger, Level, Format

Logger(name = "a").debug("debug from the environment")
Logger(name = "b", level = Level.Info).debug("never: the code says info")
Logger(name = "c", format = Format.Json).info("json from the code")
"#;
    let output = run(
        &work,
        program,
        &[
            ("DESTRIER_LOG_LEVEL", "Debug"),
            ("DESTRIER_LOG_FORMAT", "text"),
        ],
    );
    assert_eq!(
        lines(&String::from_utf8_lossy(&output.stdout)),
        [
            "T DEBUG   a: debug from the environment",
            r#"{"time":"T","level":"info","logger":"c","message":"json from the code"}"#,
        ]
    );
}

#[test]
fn the_server_writes_a_line_per_request() {
    let work = work("server");
    let program = r#"
from server import Server
from log import Logger, Format

app = Server(logger = Logger(name = "web", format = Format.Text, fields = ["app" -> "demo"]))

@app.get("/hello/{name}")
fun hello(name: String) -> String {
    Logger(name = "hello", format = Format.Text).info("greeting", ["name" -> name])
    "hi {name}"
}

@app.get("/boom")
fun boom() -> String {
    panic("kaboom")
}

app.serve(port = 0)!
"#;
    std::fs::write(work.join("main.dst"), program).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["build", "main.dst"])
        .current_dir(&work)
        .output()
        .expect("dst runs");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(work.join("main"))
        .current_dir(&work)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server starts");
    let mut errors = BufReader::new(child.stderr.take().unwrap());
    let mut first = String::new();
    errors.read_line(&mut first).unwrap();
    let port: u16 = first
        .rsplit(':')
        .next()
        .and_then(|rest| rest.split(' ').next())
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in `{first}`"));
    for path in ["/hello/ada", "/boom", "/nowhere"] {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
    }
    Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill runs");
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    child.wait().unwrap();
    // The milliseconds change from run to run.
    let found: Vec<String> = lines(&stdout)
        .into_iter()
        .map(|line| match line.find("milliseconds=") {
            Some(at) => {
                let end = at + line[at..].find(' ').unwrap();
                format!("{}milliseconds=M{}", &line[..at], &line[end..])
            }
            None => line,
        })
        .collect();
    assert_eq!(
        found,
        [
            "T INFO    hello: greeting name=ada",
            "T INFO    web: GET /hello/ada app=demo status=200 milliseconds=M client=127.0.0.1",
            "T ERROR   web: a request panicked app=demo panic=kaboom",
            "T ERROR   web: GET /boom app=demo status=500 milliseconds=M client=127.0.0.1",
            "T INFO    web: GET /nowhere app=demo status=404 milliseconds=M client=127.0.0.1",
        ]
    );
}
