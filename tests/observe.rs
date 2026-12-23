//! Tests of what a server tells the systems that watch it: its metrics,
//! the traces it sends to an OpenTelemetry collector (played here by a
//! small server), and its answers compressed.

use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const PROGRAM: &str = r#"from server import Server, compress
from sql import sqlite, SqlError
from http import get, Response
from metrics import metrics_response, Counter
from trace import span, current_trace
from log import Logger
from system import environment
from time import Duration, within

database Shop on sqlite(":memory:") {
    table Item {
        name: String
    }
}

class Broken {
    message: String

    fun status() -> Int {
        500
    }
}

app = Server(middleware = [compress()])

fun made(id: Int) -> Int ! SqlError {
    Item.create("Item {id}")!
    fun count() -> Int ! SqlError { Item.count()! }
    span("count items", count, Map("kind" -> "all"))!
}

@app.get("/items/{id}")
fun item(id: Int) -> String {
    Logger().info("looking")
    Counter("items_total", "Items made.").add(2.0, Map("kind" -> "new"))
    count = match made(id) {
        Failure(_) => 0
        count => count
    }
    fun call() -> Int {
        port = environment("OTHER") ?? ""
        match get("http://user:word@127.0.0.1:{port}/other?token=secret") {
            Failure(_) => 0
            response => response.status
        }
    }
    status = match within(Duration.of_seconds(8), call) {
        Failure(_) => 0
        status => status
    }
    "{count} {status} {current_trace() ?? "none"} {"word ".repeat(400)}"
}

@app.get("/fails")
fun fails() -> String ! Broken {
    Counter("items_total").add()
    fail Broken("not today")
}

@app.get("/metrics")
fun metrics() -> Response {
    metrics_response()
}

app.serve(port = 0)!
"#;

/// Answers every request 200 and gives what came: the path, the headers and
/// the body.
fn collector() -> (u16, mpsc::Receiver<(String, String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().unwrap().port();
    let (sender, received) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let sender = sender.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                loop {
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        head.push_str(&line);
                    }
                    let path = head.split(' ').nth(1).unwrap_or("").to_string();
                    let head = head.to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .and_then(|length| length.trim().parse().ok())
                        .unwrap_or(0);
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).expect("the body");
                    let _ = sender.send((path, head, String::from_utf8_lossy(&body).into_owned()));
                    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
                    if reader.get_mut().write_all(answer).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, received)
}

fn request(port: u16, path: &str, headers: &str) -> (String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: test\r\n{headers}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    let end = answer
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .expect("a whole answer");
    (
        String::from_utf8_lossy(&answer[..end]).to_lowercase(),
        answer[end + 4..].to_vec(),
    )
}

/// Ends the server as Ctrl-C does where that can be sent.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        let id = child.id().to_string();
        let _ = Command::new("kill").args(["-INT", &id]).status();
        let _ = child.wait();
    }
    #[cfg(not(unix))]
    {
        // Spans are sent every second.
        std::thread::sleep(Duration::from_secs(4));
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn attributes(of: &Value) -> BTreeMap<String, String> {
    of["attributes"]
        .as_array()
        .expect("attributes")
        .iter()
        .map(|one| {
            let value = one["value"].as_object().unwrap().values().next().unwrap();
            let value = value.as_str().map_or(value.to_string(), str::to_string);
            (one["key"].as_str().unwrap().to_string(), value)
        })
        .collect()
}

#[test]
fn a_server_tells_what_it_does() {
    let work = std::env::temp_dir().join(format!("destrier-observe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    std::fs::write(work.join("live.dst"), PROGRAM).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["build", "live.dst"])
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "live.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let (collector_port, sent) = collector();
    let (other_port, other) = collector();
    let mut child = Command::new(work.join("live"))
        .current_dir(&work)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .env("OTHER", other_port.to_string())
        .env(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://127.0.0.1:{collector_port}/"),
        )
        .env("OTEL_EXPORTER_OTLP_HEADERS", "x-key=a%20b,x-other=c")
        .env("OTEL_SERVICE_NAME", "shop")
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
        .and_then(|port| port.trim().parse().ok())
        .unwrap_or_else(|| panic!("no port in `{first}`"));

    // Compressed for who takes it, and for nobody else.
    let caller = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let (head, body) = request(
        port,
        "/items/7",
        &format!("Accept-Encoding: br, gzip;q=0.8\r\nTraceparent: {caller}\r\n"),
    );
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-encoding: gzip"), "{head}");
    assert!(head.contains("vary: accept-encoding"), "{head}");
    assert!(body.len() < 200, "{} bytes", body.len());
    let mut unpack = Command::new("gzip")
        .arg("-dc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("gzip runs");
    unpack.stdin.take().unwrap().write_all(&body).unwrap();
    let text = String::from_utf8(unpack.wait_with_output().unwrap().stdout).unwrap();
    assert!(
        text.starts_with("1 200 0af7651916cd43dd8448eb211c80319c word word"),
        "{text}"
    );
    let (head, body) = request(port, "/items/8", "Accept-Encoding: gzip;q=0\r\n");
    assert!(!head.contains("content-encoding"), "{head}");
    assert!(head.contains("vary: accept-encoding"), "{head}");
    assert!(body.starts_with(b"2 200 "));
    let (head, _) = request(port, "/fails", "Accept-Encoding: gzip\r\n");
    assert!(head.starts_with("http/1.1 500"), "{head}");
    assert!(!head.contains("content-encoding"), "{head}");
    request(port, "/nowhere/1", "");
    request(port, "/nowhere/2", "");

    // What a failed handler counted does not count.
    let (head, body) = request(port, "/metrics", "");
    let text = String::from_utf8(body).unwrap();
    assert!(head.contains("text/plain; version=0.0.4"), "{head}");
    for line in [
        "# HELP items_total Items made.",
        "# TYPE items_total counter",
        "items_total{kind=\"new\"} 4",
        "http_requests_total{method=\"GET\",route=\"/items/{id}\",status=\"200\"} 2",
        "http_requests_total{method=\"GET\",route=\"/fails\",status=\"500\"} 1",
        "http_requests_total{method=\"GET\",route=\"\",status=\"404\"} 2",
        "http_request_duration_seconds_bucket{method=\"GET\",route=\"/items/{id}\",le=\"+Inf\"} 2",
        "http_request_duration_seconds_count{method=\"GET\",route=\"/items/{id}\"} 2",
    ] {
        assert!(text.lines().any(|found| found == line), "{line}\n{text}");
    }
    assert!(!text.contains("\nitems_total 1"), "{text}");

    stop(&mut child);
    let mut logged = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut logged)
        .unwrap();
    let looking = logged
        .lines()
        .find(|line| line.contains("looking"))
        .expect("the handler's line");
    let looking: Value = serde_json::from_str(looking).expect("JSON");
    assert_eq!(looking["trace_id"], "0af7651916cd43dd8448eb211c80319c");
    let mut told = String::new();
    errors.read_to_string(&mut told).unwrap();
    assert!(!told.contains("leak"), "{told}");
    assert!(!told.contains("trace:"), "{told}");

    // The spans, by name, of the request that came with a trace.
    let mut spans = Vec::new();
    while let Ok((path, head, body)) = sent.recv_timeout(Duration::from_millis(200)) {
        assert_eq!(path, "/v1/traces");
        assert!(head.contains("x-key: a b\r\n"), "{head}");
        assert!(head.contains("x-other: c\r\n"), "{head}");
        let body: Value = serde_json::from_str(&body).expect("JSON");
        let of = &body["resourceSpans"][0];
        assert_eq!(attributes(&of["resource"])["service.name"], "shop");
        spans.extend(
            of["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
    }
    let named = |name: &str, parent: &Value| {
        spans
            .iter()
            .find(|span| {
                span["name"] == name
                    && span["parentSpanId"] == *parent
                    && span["traceId"] == "0af7651916cd43dd8448eb211c80319c"
            })
            .unwrap_or_else(|| panic!("no span {name} in {parent}: {spans:#?}"))
    };
    let served = named("GET /items/{id}", &Value::from("b7ad6b7169203331"));
    assert_eq!(served["kind"], 2);
    let shown = attributes(served);
    assert_eq!(shown["http.route"], "/items/{id}");
    assert_eq!(shown["url.path"], "/items/7");
    assert_eq!(shown["http.response.status_code"], "200");
    named("INSERT", &served["spanId"]);
    let count = named("count items", &served["spanId"]);
    assert_eq!(attributes(count)["kind"], "all");
    let select = attributes(named("SELECT", &count["spanId"]));
    assert_eq!(select["db.system.name"], "sqlite");
    assert!(select["db.query.text"].starts_with("SELECT COUNT"));
    // The request it sent hides what a URL may hold, and names its trace.
    let asked = named("GET", &served["spanId"]);
    assert_eq!(
        attributes(asked)["url.full"],
        format!("http://127.0.0.1:{other_port}/other")
    );
    let (_, head, _) = other.recv_timeout(Duration::from_secs(1)).unwrap();
    let header = format!(
        "traceparent: 00-0af7651916cd43dd8448eb211c80319c-{}-01",
        asked["spanId"].as_str().unwrap()
    );
    assert!(head.contains(&header), "{head}");
    let failed = spans
        .iter()
        .find(|span| span["name"] == "GET /fails")
        .expect("the failed request");
    assert_eq!(failed["status"]["code"], 2);
    let _ = std::fs::remove_dir_all(&work);
}
