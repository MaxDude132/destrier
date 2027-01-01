//! Tests of the `server` library module over a real network: a program is
//! built, serves on a free port, and the tests talk to it the way clients
//! do (raw HTTP/1.1, websocket frames, curl for HTTPS when it is there).

mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const PROGRAM: &str = r#"from server import Server, Reply, Header, Tls, publish, Invalid, depends, Every
from system import environment
from files import append_file, write_file
from http import Request, Response
from time import sleep, Duration

app = Server(title = "Live", files = Map("/static" -> "public"))

class User {
    name: String
    age: Int

    fun validate() -> User ! Invalid {
        if self.age < 0 { fail Invalid("age must not be negative", field = "age") } else { self }
    }
}

class NotFound {
    message: String

    fun status() -> Int {
        404
    }
}

@app.middleware
fun tag(request: Request, next: (Request) -> Response) -> Response {
    // Bytes in, bytes out: the body back after a 0 and a 255.
    if request.url == "/echo" {
        marks = Bytes.from_list([0, 255]) ?? panic("bytes")
        return Response(200, "OK", Map("content-type" -> "application/octet-stream"), marks + request.body)
    }
    response = next(request)
    response.with(headers = response.headers.with("x-tag", "seen"))
}

@app.get("/hello/{name}")
fun hello(name: String, loud: Bool = false, agent: Header<String>? = none) -> String {
    greeting = if loud { "HELLO {name.uppercase()}" } else { "hello {name}" }
    match agent {
        none => greeting
        given => "{greeting} ({given})"
    }
}

@app.post("/users")
fun create(user: User) -> User {
    match append_file("users.log", "{user.name}\n") {
        Failure(_) => ()
        _ => ()
    }
    publish("room", "new user {user.name}")
    user
}

@app.get("/users/{id}")
fun show(id: Int) -> User ! NotFound {
    if id == 1 { User("Ada", 36) } else { fail NotFound("no user {id}") }
}

@app.get("/count", media_type = "text/plain")
fun count(to: Int = 5) -> Generator<String> {
    for n in 1..=to { "{n}\n" }
}

// Waits, the way a handler waiting on a database or another service does.
@app.get("/slow")
fun slow(ms: Int) -> String {
    sleep(Duration.of_milliseconds(ms))
    "slept {ms}"
}

@app.get("/boom")
fun boom() -> String {
    match write_file("boom.txt", "should not exist") {
        Failure(_) => ()
        _ => ()
    }
    panic("kaboom")
}

@app.websocket("/chat")
class Chat {
    said: Int = 0

    fun on_open() -> Reply<Chat> {
        Reply(self, send = ["welcome"], join = ["room"])
    }

    fun on_message(text: String) -> Reply<Chat> {
        next = self.with(said = self.said + 1)
        if text == "bye" {
            Reply(next, send = ["see you"], close = true)
        } else {
            Reply(next, send = ["you said {text} ({next.said})"], publish = [Pair("room", text)])
        }
    }

    fun on_topic(topic: String, text: String) -> Reply<Chat> {
        Reply(self, send = ["[{topic}] {text}"])
    }
}

class Unauthorized {
    message: String

    fun status() -> Int {
        401
    }
}

fun member(token: Header<String>) -> String ! Unauthorized {
    if token == "ada-token" { "ada" } else { fail Unauthorized("unknown token") }
}

// `on_open` reads the path, the query, headers and dependencies.
@app.websocket("/rooms/{room}")
class Room {
    name: String = ""

    fun on_open(room: String, size: Int = 10, who: String = depends(member)) -> Reply<Room> ! Invalid {
        if size > 50 { fail Invalid("at most 50", field = "size") }
        Reply(self.with(name = who), send = ["{who} joined {room} (size {size})"], join = [room])
    }

    fun on_message(text: String) -> Reply<Room> {
        Reply(self, send = ["{self.name}: {text}"])
    }
}

class Refused {
    message: String

    fun to_string() -> String {
        self.message
    }
}

// Runs after the request that queues it, on a job runner.
@app.job(retries = 0)
fun note(text: String) -> () ! Refused {
    if text == "refuse" { fail Refused("refused on purpose") }
    match append_file("jobs.log", "{text}\n") {
        Failure(_) => ()
        _ => ()
    }
}

@app.post("/notes")
fun queue_note(text: String) -> String {
    note.later(text)
    note.after(Duration.of_milliseconds(300), "{text} later")
    "queued"
}

// A request that fails queues nothing.
@app.post("/notes/undone")
fun undone_note(text: String) -> String ! Invalid {
    note.later(text)
    fail Invalid("undone")
}

@app.schedule(Every(seconds = 1))
fun beat() {
    match append_file("beats.log", "beat\n") {
        Failure(_) => ()
        _ => ()
    }
}

tls = if (environment("TEST_TLS") ?? "").is_empty() { none } else { Tls("cert.pem", "key.pem") }
app.serve(port = 0, tls = tls)!
"#;

/// A running server, stopped when dropped.
struct Served {
    child: Child,
    port: u16,
    work: PathBuf,
    errors: mpsc::Receiver<String>,
}

impl Served {
    fn start(name: &str, tls: bool) -> Served {
        let environment: &[(&str, &str)] = if tls { &[("TEST_TLS", "1")] } else { &[] };
        Served::start_program(name, PROGRAM, environment)
    }

    /// Builds `program` as `live.dst` in a new folder and runs it.
    fn start_program(name: &str, program: &str, environment: &[(&str, &str)]) -> Served {
        let work =
            std::env::temp_dir().join(format!("destrier-server-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(work.join("public/sub")).expect("a temporary directory");
        std::fs::write(work.join("public/index.html"), "<h1>hi</h1>\n").unwrap();
        std::fs::write(work.join("public/sub/style.css"), "body {}\n").unwrap();
        std::fs::write(work.join("secret.txt"), "do not serve\n").unwrap();
        std::fs::write(work.join("live.dst"), program).unwrap();
        let built = Command::new(env!("CARGO_BIN_EXE_dst"))
            .arg("build")
            .arg("live.dst")
            .current_dir(&work)
            .output()
            .expect("the dst binary runs");
        assert!(
            built.status.success(),
            "live.dst does not compile:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
        Served::launch(work, "live", environment)
    }

    /// Runs the program `work/program`, already built, and waits for the
    /// line saying where it listens.
    fn launch(work: PathBuf, program: &str, environment: &[(&str, &str)]) -> Served {
        let mut command = Command::new(work.join(program));
        command
            .current_dir(&work)
            .env("DESTRIER_CHECK_LEAKS", "1")
            .envs(environment.iter().copied())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("the server starts");
        let stderr = child.stderr.take().unwrap();
        let (sender, errors) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let first = errors
            .recv_timeout(Duration::from_secs(20))
            .expect("the server says where it listens");
        let port = first
            .rsplit(':')
            .next()
            .and_then(|rest| rest.split(' ').next())
            .and_then(|port| port.parse().ok())
            .unwrap_or_else(|| panic!("no port in `{first}`"));
        Served {
            child,
            port,
            work,
            errors,
        }
    }

    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(("127.0.0.1", self.port)).expect("the server accepts");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
    }

    /// Sends raw request text on a new connection that the request closes,
    /// and gives everything the server answered.
    fn raw(&self, request: &str) -> String {
        let mut stream = self.connect();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        String::from_utf8_lossy(&answer).replace("\r\n", "\n")
    }

    fn get(&self, path: &str) -> Answer {
        Answer::parse(&self.raw(&format!(
            "GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n"
        )))
    }

    fn post(&self, path: &str, body: &str) -> Answer {
        Answer::parse(&self.raw(&format!(
            "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )))
    }

    /// Stops the server as Ctrl-C would, and gives its exit code and what it
    /// printed on standard error.
    fn stop(mut self) -> (i32, String) {
        support::stop_gracefully(&self.child);
        let status = self.child.wait().expect("the server stops");
        let mut printed = String::new();
        while let Ok(line) = self.errors.recv_timeout(Duration::from_secs(2)) {
            printed.push_str(&line);
            printed.push('\n');
        }
        (status.code().unwrap_or(-1), printed)
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

struct Answer {
    status: u16,
    head: String,
    body: String,
}

impl Answer {
    fn parse(text: &str) -> Answer {
        let (head, body) = text.split_once("\n\n").unwrap_or((text, ""));
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or_else(|| panic!("not an HTTP answer: {text:?}"));
        Answer {
            status,
            head: head.to_lowercase(),
            body: body.to_string(),
        }
    }
}

#[test]
fn routes_answer_over_the_network() {
    let served = Served::start("routes", false);
    let answer = served.get("/hello/max");
    assert_eq!((answer.status, answer.body.as_str()), (200, "hello max"));
    assert!(answer.head.contains("x-tag: seen"), "{}", answer.head);
    assert!(
        answer.head.contains("content-type: text/plain"),
        "{}",
        answer.head
    );
    assert_eq!(served.get("/hello/max%20b?loud=yes").body, "HELLO MAX B");
    let answer = Answer::parse(
        &served
            .raw("GET /hello/a HTTP/1.1\r\nHost: test\r\nAgent: curl\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(answer.body, "hello a (curl)");
    let answer = served.get("/hello/max?loud=maybe");
    assert_eq!(answer.status, 422);
    assert!(
        answer.body.contains("\"location\":\"query\""),
        "{}",
        answer.body
    );
    assert_eq!(served.get("/users/1").body, "{\"name\":\"Ada\",\"age\":36}");
    let answer = served.get("/users/2");
    assert_eq!(
        (answer.status, answer.body.as_str()),
        (404, "{\"message\":\"no user 2\"}")
    );
    let answer = served.post("/users", "{\"name\":\"Bo\",\"age\":-1}");
    assert_eq!(answer.status, 422);
    assert!(
        answer.body.contains("age must not be negative"),
        "{}",
        answer.body
    );
    assert_eq!(
        served.post("/users", "{\"name\":\"Bo\",\"age\":3}").status,
        201
    );
    assert_eq!(served.get("/nowhere").status, 404);
    let answer = Answer::parse(&served.raw(
        "PUT /users/1 HTTP/1.1\r\nHost: test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ));
    assert_eq!(answer.status, 405);
    assert!(answer.head.contains("allow: get"), "{}", answer.head);
    let answer = Answer::parse(
        &served.raw("HEAD /users/1 HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(answer.status, 200);
    assert!(
        answer.head.contains("content-length: 23"),
        "{}",
        answer.head
    );
    assert_eq!(answer.body, "");
    assert!(served.get("/openapi.json").body.contains("\"/users/{id}\""));
    assert!(served.get("/docs").body.contains("swagger-ui"));
    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
    assert!(printed.contains("server: stopping"), "{printed}");
    assert!(!printed.contains("leak"), "{printed}");
}

#[test]
fn bodies_that_are_not_text_go_through_unchanged() {
    // Since spec item 146 a request's body reaches the program as it was
    // sent (the runtime used to replace bytes that are not UTF-8), and an
    // answer's bytes go out as they are.
    let served = Served::start("bytes", false);
    let body: Vec<u8> = (0..=255u8).rev().chain(0..=255u8).collect();
    let mut stream = served.connect();
    stream
        .write_all(
            format!(
                "POST /echo HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    stream.write_all(&body).unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    let split = answer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("an HTTP answer");
    let head = String::from_utf8_lossy(&answer[..split]).to_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(
        head.contains("content-type: application/octet-stream"),
        "{head}"
    );
    let mut expected = vec![0u8, 255];
    expected.extend(&body);
    assert_eq!(&answer[split + 4..], expected.as_slice());
}

#[test]
fn connections_are_kept_alive_and_bodies_may_be_chunked() {
    let served = Served::start("keep_alive", false);
    let text = served.raw(concat!(
        "POST /users HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n",
        "5\r\n{\"nam\r\n10\r\ne\":\"Di\",\"age\":7}\r\n0\r\n\r\n",
        "GET /hello/a HTTP/1.1\r\nHost: test\r\n\r\n",
        "GET /hello/b HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n",
    ));
    assert_eq!(text.matches("HTTP/1.1 ").count(), 3, "{text}");
    assert!(text.contains("{\"name\":\"Di\",\"age\":7}"), "{text}");
    assert!(text.contains("hello a"), "{text}");
    assert!(text.ends_with("hello b"), "{text}");
    // A request that is not HTTP is refused.
    let answer = Answer::parse(&served.raw("NONSENSE\r\n\r\n"));
    assert_eq!(answer.status, 400);
}

#[test]
fn answers_stream_and_static_files_are_served() {
    let served = Served::start("files", false);
    let text = served.raw("GET /count?to=3 HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let answer = Answer::parse(&text);
    assert!(answer.head.contains("transfer-encoding: chunked"), "{text}");
    assert_eq!(answer.body, "2\n1\n\n2\n2\n\n2\n3\n\n0\n\n");
    let answer = served.get("/static/");
    assert_eq!(
        (answer.status, answer.body.as_str()),
        (200, "<h1>hi</h1>\n")
    );
    assert!(
        answer.head.contains("content-type: text/html"),
        "{}",
        answer.head
    );
    let answer = served.get("/static/sub/style.css");
    assert!(
        answer.head.contains("content-type: text/css"),
        "{}",
        answer.head
    );
    // No way out of the folder.
    assert_eq!(served.get("/static/../secret.txt").status, 404);
    assert_eq!(served.get("/static/%2e%2e/secret.txt").status, 404);
    assert_eq!(served.get("/static/missing.txt").status, 404);
}

#[test]
fn requests_read_two_ways_are_refused() {
    let served = Served::start("two_ways", false);
    let status = |request: &str| {
        let text = served.raw(request);
        // Refused once: what follows is not read as another request.
        assert_eq!(text.matches("HTTP/1.1 ").count(), 1, "{request}: {text}");
        Answer::parse(&text).status
    };
    let hidden = "GET /hello/hidden HTTP/1.1\r\nHost: test\r\n\r\n";
    let length = hidden.len();
    for (headers, expected) in [
        (
            format!("Content-Length: {length}\r\nTransfer-Encoding: chunked"),
            400,
        ),
        (
            format!("Content-Length: 0\r\nContent-Length: {length}"),
            400,
        ),
        (format!("Content-Length: +{length}"), 400),
        (format!("Content-Length : {length}"), 400),
        ("X-One: a\r\n Content-Length: 5".to_string(), 400),
        ("X-One: a\nContent-Length: 5".to_string(), 400),
        ("X-One: a\u{1}b".to_string(), 400),
        ("Host: other".to_string(), 400),
        ("Transfer-Encoding: gzip, chunked".to_string(), 501),
    ] {
        let request = format!("POST /users HTTP/1.1\r\nHost: test\r\n{headers}\r\n\r\n{hidden}");
        assert_eq!(status(&request), expected, "{headers:?}");
    }
    // Chunks whose size is not one.
    for chunks in ["0x5\r\nhello\r\n0\r\n\r\n", "5\r\nhelloGET\r\n0\r\n\r\n"] {
        let request = format!(
            "POST /users HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}"
        );
        assert_eq!(status(&request), 400, "{chunks:?}");
    }
    let many = "X-One: a\r\n".repeat(201);
    assert_eq!(status(&format!("GET /hello/a HTTP/1.1\r\n{many}\r\n")), 431);
    let long = "a".repeat(70_000);
    assert_eq!(
        status(&format!("GET /hello/a HTTP/1.1\r\nX-One: {long}\r\n\r\n")),
        431
    );
    // The server goes on.
    assert_eq!(served.get("/hello/a").body, "hello a");
}

#[test]
fn parts_of_files_and_hidden_ones() {
    let served = Served::start_program("parts", KEPT_FILES, &[]);
    let public = served.work.join("public");
    std::fs::write(public.join("digits.bin"), "0123456789").unwrap();
    std::fs::write(public.join(".env"), "SECRET=1").unwrap();
    std::fs::create_dir_all(public.join(".well-known")).unwrap();
    std::fs::write(public.join(".well-known/security.txt"), "Contact: us").unwrap();
    let ask = |headers: &str| {
        Answer::parse(&served.raw(&format!(
            "GET /static/digits.bin HTTP/1.1\r\nHost: test\r\n{headers}Connection: close\r\n\r\n"
        )))
    };
    let whole = ask("");
    assert_eq!((whole.status, whole.body.as_str()), (200, "0123456789"));
    assert!(
        whole.head.contains("accept-ranges: bytes"),
        "{}",
        whole.head
    );
    for (range, body, place) in [
        ("2-4", "234", "2-4/10"),
        ("7-", "789", "7-9/10"),
        ("-2", "89", "8-9/10"),
        ("8-100", "89", "8-9/10"),
    ] {
        let part = ask(&format!("Range: bytes={range}\r\n"));
        assert_eq!((part.status, part.body.as_str()), (206, body), "{range}");
        assert!(
            part.head.contains(&format!("content-range: bytes {place}")),
            "{}",
            part.head
        );
    }
    let past = ask("Range: bytes=10-\r\n");
    assert_eq!(past.status, 416);
    assert!(
        past.head.contains("content-range: bytes */10"),
        "{}",
        past.head
    );
    // Several parts, or a part of another version: the whole file.
    assert_eq!(ask("Range: bytes=0-1,4-5\r\n").status, 200);
    assert_eq!(ask("Range: bytes=0-1\r\nIf-Range: \"old\"\r\n").status, 200);
    let tag = whole
        .head
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .expect("an etag")
        .to_string();
    assert_eq!(
        ask(&format!("Range: bytes=0-1\r\nIf-Range: {tag}\r\n")).status,
        206
    );
    assert_eq!(served.get("/static/.env").status, 404);
    assert_eq!(served.get("/static/%2eenv").status, 404);
    assert_eq!(
        served.get("/static/.well-known/security.txt").body,
        "Contact: us"
    );
}

const ECHOED: &str = r#"from server import Server
from http import Response

app = Server()

@app.get("/")
fun echo(text: String) -> Response {
    Response(200, "OK", Map("x-text" -> text), "done".to_bytes())
}

app.serve(port = 0)!
"#;

#[test]
fn a_line_break_in_a_header_makes_no_other() {
    let served = Served::start_program("echoed", ECHOED, &[]);
    let answer = served.get("/?text=a%0d%0aset-cookie:%20session=x%0d%0a%0d%0ahidden");
    assert!(
        !answer
            .head
            .lines()
            .any(|line| line.starts_with("set-cookie")),
        "{}",
        answer.head
    );
    assert!(answer.body.ends_with("done"), "{}", answer.body);
    assert!(!answer.body.contains("hidden"), "{}", answer.body);
}

/// A folder's files on a server with rules for how long they are kept.
const KEPT_FILES: &str = r#"from server import Server

app = Server(
    files = Map("/static" -> "public"),
    cache_control = Map("/static/sub" -> "public, max-age=60"),
)
app.serve(port = 0)!
"#;

#[test]
fn files_are_compressed_and_not_sent_again_unchanged() {
    let served = Served::start_program("kept", KEPT_FILES, &[]);
    let ask = |path: &str, headers: &str| {
        let mut stream = served.connect();
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{headers}\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        let end = answer
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .expect("a head and a body");
        let head = String::from_utf8_lossy(&answer[..end]).to_lowercase();
        (head, answer[end + 4..].to_vec())
    };
    let header = |head: &str, name: &str| {
        head.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .map(str::to_string)
    };
    let written = ".page { color: red }\n".repeat(500);
    std::fs::write(served.work.join("public/big.css"), &written).unwrap();
    // A page's program, packed beside it when it is built.
    let packed = |bytes: &[u8]| {
        let mut file = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 255];
        file.extend(miniz_oxide::deflate::compress_to_vec(bytes, 6));
        file.extend([0; 4]);
        file.extend((bytes.len() as u32).to_le_bytes());
        file
    };
    let gzip = packed(written.as_bytes());
    std::fs::write(served.work.join("public/big.css.gz"), &gzip).unwrap();

    let (head, body) = ask("/static/big.css", "");
    assert_eq!(header(&head, "content-encoding"), None, "{head}");
    assert_eq!(header(&head, "vary").as_deref(), Some("accept-encoding"));
    assert_eq!(header(&head, "cache-control").as_deref(), Some("no-cache"));
    assert_eq!(body, written.as_bytes());
    let (head, body) = ask("/static/big.css", "Accept-Encoding: br, gzip\r\n");
    assert_eq!(header(&head, "content-encoding").as_deref(), Some("gzip"));
    assert_eq!(
        header(&head, "content-type").as_deref(),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(body, gzip);
    let (head, _) = ask("/static/big.css", "Accept-Encoding: gzip;q=0\r\n");
    assert_eq!(header(&head, "content-encoding"), None, "{head}");

    // The same file again: nothing is sent, until it changes.
    let (head, _) = ask("/static/sub/style.css", "");
    let kept = header(&head, "cache-control");
    assert_eq!(kept.as_deref(), Some("public, max-age=60"));
    let tag = header(&head, "etag").expect("a tag");
    let known = format!("If-None-Match: {tag}\r\n");
    let (head, body) = ask("/static/sub/style.css", &known);
    assert!(head.starts_with("http/1.1 304"), "{head}");
    assert!(body.is_empty());
    std::fs::write(served.work.join("public/sub/style.css"), "body { }\n").unwrap();
    let (head, body) = ask("/static/sub/style.css", &known);
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert_eq!(body, b"body { }\n");
    let (code, printed) = served.stop();
    assert_eq!((code, printed.as_str()), (0, "server: stopping\n"));
}

/// `languages()` over the network, and what a middleware reads in `url`.
const LANGUAGES: &str = r#"from server import Language, Server, languages
from http import Request, Response

app = Server(middleware = [languages(supported = ["en", "fr"])])

@app.middleware
fun addressed(request: Request, next: (Request) -> Response) -> Response {
    response = next(request)
    response.with(headers = response.headers.with("x-url", request.url))
}

@app.get("/language")
fun language(lang: Language) -> String {
    lang
}

tested = app.test(Request.get("/language?lang=fr"))
if tested.headers.get("x-url") ?? "" != "/language" {
    panic("another `url` in `app.test`")
}
app.serve(port = 0)!
"#;

/// `?lang=` picks the language and a cookie keeps it (issue #437), and a
/// request's `url` is its path, as in `app.test`.
#[test]
fn a_language_is_picked_by_the_query() {
    let served = Served::start_program("languages", LANGUAGES, &[]);
    let french = served.get("/language?lang=fr");
    assert_eq!(french.body, "fr");
    assert!(
        french.head.contains("set-cookie: language=fr"),
        "{}",
        french.head
    );
    assert!(
        french.head.contains("content-language: fr"),
        "{}",
        french.head
    );
    assert!(
        french.head.contains("x-url: /language\n"),
        "{}",
        french.head
    );
    let other = served.get("/language?lang=xx");
    assert_eq!(other.body, "en");
    assert!(!other.head.contains("set-cookie"), "{}", other.head);
}

/// A folder's files on a server whose middleware sees every request.
const WATCHED_FILES: &str = r#"from server import Server, cors
from http import Request, Response

app = Server(
    files = Map("/static" -> "public"),
    middleware = [cors(["https://other.example"])],
)

@app.middleware
fun watch(request: Request, next: (Request) -> Response) -> Response {
    if request.url.starts_with("/static/sub") && !request.headers.contains_key("x-member") {
        return Response(403, "Forbidden", Map(), "members only".to_bytes())
    }
    response = next(request)
    if request.url == "/static/hidden.txt" {
        return response.with(status = 410)
    }
    if request.url == "/static/other.txt" {
        return response.with(body = "in its place".to_bytes(), headers = Map())
    }
    response.with(headers = response.headers.with("x-saw", "{response.status}"))
}

@app.get("/hello")
fun hello() -> String {
    "hello"
}

app.serve(port = 0)!
"#;

#[test]
fn middleware_runs_for_files() {
    let served = Served::start_program("watched", WATCHED_FILES, &[]);
    let big: Vec<u8> = (0..3_000_000u32)
        .map(|at| (at.wrapping_mul(at) >> 7) as u8)
        .collect();
    std::fs::write(served.work.join("public/big.bin"), &big).unwrap();
    for name in ["other.txt", "hidden.txt", "index.html.gz"] {
        std::fs::write(served.work.join("public").join(name), "the file").unwrap();
    }
    // One connection for every request: each answer ends where it says.
    let mut stream = BufReader::new(served.connect());
    let mut ask = |request: &str, headers: &str| {
        let asked = format!("{request} HTTP/1.1\r\nHost: test\r\n{headers}\r\n");
        stream.get_mut().write_all(asked.as_bytes()).unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(stream.read_line(&mut head).unwrap() > 0, "{head}");
        }
        let head = head.to_lowercase();
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |length| length.parse().unwrap());
        let sent = !request.starts_with("HEAD") && !head.starts_with("http/1.1 304");
        let mut body = vec![0; if sent { length } else { 0 }];
        stream.read_exact(&mut body).unwrap();
        assert!(!head.contains("x-destrier-file"), "{head}");
        (head, length, body)
    };
    let (head, _, body) = ask("GET /static/", "Origin: https://other.example\r\n");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("x-saw: 200"), "{head}");
    assert!(head.contains("content-type: text/html"), "{head}");
    assert!(
        head.contains("access-control-allow-origin: https://other.example"),
        "{head}"
    );
    assert!(head.contains("vary: accept-encoding, origin"), "{head}");
    assert_eq!(body, b"<h1>hi</h1>\n");
    let tag = head
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .expect("a tag")
        .to_string();
    let (head, _, _) = ask("GET /static/", &format!("If-None-Match: {tag}\r\n"));
    assert!(head.starts_with("http/1.1 304"), "{head}");
    assert!(head.contains("x-saw: 304"), "{head}");
    let (head, length, _) = ask("HEAD /static/big.bin", "");
    assert!(head.contains("x-saw: 200"), "{head}");
    assert_eq!(length, big.len());
    let (_, _, body) = ask("GET /static/big.bin", "");
    assert!(body == big, "a large file goes through whole");
    // What a middleware refuses is not sent, and what it puts in a file's
    // place is.
    let (head, _, body) = ask("GET /static/sub/style.css", "");
    assert!(head.starts_with("http/1.1 403"), "{head}");
    assert_eq!(body, b"members only");
    let (head, _, _) = ask("GET /static/sub/style.css", "X-Member: yes\r\n");
    assert!(head.contains("content-type: text/css"), "{head}");
    let (head, _, body) = ask("GET /static/hidden.txt", "");
    assert!(head.starts_with("http/1.1 410"), "{head}");
    assert_eq!(body, b"");
    let (_, _, body) = ask("GET /static/other.txt", "");
    assert_eq!(body, b"in its place");
    // Routes and missing files as before.
    let (head, _, body) = ask("GET /hello", "");
    assert!(head.contains("x-saw: 200"), "{head}");
    assert_eq!(body, b"hello");
    let (head, _, _) = ask("GET /static/none.txt", "");
    assert!(head.starts_with("http/1.1 404"), "{head}");
    assert!(head.contains("x-saw: 404"), "{head}");
}

/// Behind a trusted proxy, the log and the handlers see the client the
/// proxy saw (issue #477), not what a client says of itself.
#[test]
fn trusted_proxies_say_who_the_client_is() {
    let program = |settings: &str| {
        format!(
            r#"from server import Server
from http import Request
from log import Logger, Output

app = Server(logger = Logger(output = Output.Error, name = "server"){settings})

@app.get("/who")
fun who(request: Request) -> String {{
    "{{request.client}} {{request.attributes.get("scheme") ?? ""}}"
}}

app.serve(port = 0)!
"#
        )
    };
    let forwarded = "X-Forwarded-For: 6.6.6.6, 203.0.113.9\r\nX-Forwarded-Proto: https\r\n";
    let ask = |served: &Served| {
        let mut stream = served.connect();
        write!(
            stream,
            "GET /who HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{forwarded}\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
    };
    let served = Served::start_program("proxied", &program(", trusted_proxies = 1"), &[]);
    assert_eq!(ask(&served), "203.0.113.9 https");
    let (_, printed) = served.stop();
    assert!(
        printed.contains(r#""client":"203.0.113.9""#),
        "the log: {printed}"
    );
    let served = Served::start_program("unproxied", &program(""), &[]);
    assert_eq!(ask(&served), "127.0.0.1 http");
}

#[test]
fn a_panic_is_a_500_and_undoes_the_handler() {
    let served = Served::start("panic", false);
    assert_eq!(served.get("/boom").status, 500);
    assert!(!served.work.join("boom.txt").exists());
    assert_eq!(served.get("/hello/after").body, "hello after");
}

#[test]
fn jobs_and_schedules_run_while_serving() {
    let served = Served::start("jobs", false);
    assert_eq!(served.post("/notes?text=first", "").body, "queued");
    assert_eq!(served.post("/notes/undone?text=undone", "").status, 422);
    assert_eq!(served.post("/notes?text=refuse", "").body, "queued");
    let read = |name: &str| std::fs::read_to_string(served.work.join(name)).unwrap_or_default();
    let mut waited = 0;
    while (!read("jobs.log").contains("first later") || read("beats.log").is_empty()) && waited < 50
    {
        std::thread::sleep(Duration::from_millis(100));
        waited += 1;
    }
    let log = read("jobs.log");
    let beats = read("beats.log");
    let (code, printed) = served.stop();
    assert!(log.starts_with("first\n"), "{log}{printed}");
    assert!(log.contains("first later\n"), "{log}{printed}");
    assert!(!log.contains("undone"), "{log}{printed}");
    assert!(beats.starts_with("beat\n"), "{beats}{printed}");
    assert_eq!(code, 0, "{printed}");
    assert!(
        printed.contains("server: job note failed, run 1 of 1, kept as failed: refused on purpose"),
        "{printed}"
    );
}

#[test]
fn job_runners_start_as_jobs_come() {
    let served = Served::start_program(
        "job-runners",
        r#"from server import Server
from files import write_file
from time import sleep, Duration

app = Server()

@app.job(retries = 0)
fun nap(name: String) {
    sleep(Duration.of_milliseconds(1000))
    match write_file("nap-{name}.txt", "done\n") {
        Failure(_) => ()
        _ => ()
    }
}

@app.post("/naps")
fun queue_naps() -> String {
    nap.later("a")
    nap.later("b")
    nap.later("c")
    nap.later("d")
    "queued"
}

app.serve(port = 0)!
"#,
        &[],
    );
    let started = std::time::Instant::now();
    assert_eq!(served.post("/naps", "").body, "queued");
    let done = |name: &str| served.work.join(format!("nap-{name}.txt")).exists();
    while !["a", "b", "c", "d"].iter().all(|name| done(name)) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the naps never ended"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Four jobs of a second each: one runner waited for them, and three
    // more started as they were taken.
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "{:?} for four naps",
        started.elapsed()
    );
}

#[test]
fn concurrent_writes_to_one_file_are_all_kept() {
    let served = Served::start("concurrent", false);
    let port = served.port;
    let threads: Vec<_> = (0..40)
        .map(|index| {
            std::thread::spawn(move || {
                let body = format!("{{\"name\":\"n{index}\",\"age\":1}}");
                let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                write!(
                    stream,
                    "POST /users HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                let mut answer = String::new();
                let _ = stream.read_to_string(&mut answer);
                Answer::parse(&answer.replace("\r\n", "\n")).status
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().unwrap(), 201);
    }
    let log = std::fs::read_to_string(served.work.join("users.log")).unwrap();
    let mut names: Vec<&str> = log.lines().collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 40, "{log}");
}

/// The second request waits for the file longer than a claim waits, and its
/// handler lets the failure of its write go: it runs again all the same, and
/// does not answer that it wrote what it did not.
#[test]
fn a_write_that_waited_too_long_is_not_lost() {
    let program = r#"
from server import Server
from files import append_file
from time import sleep, Duration

app = Server(title = "Waits")

@app.post("/add/{name}")
fun add(name: String, ms: Int = 0) -> String {
    match append_file("names.log", "{name}\n") {
        Failure(_) => ()
        _ => ()
    }
    sleep(Duration.of_milliseconds(ms))
    name
}

app.serve(port = 0)!
"#;
    let served = Served::start_program("waited", program, &[]);
    let post = |path: &str| {
        let mut stream = served.connect();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        stream
    };
    let status = |mut stream: TcpStream| {
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        Answer::parse(&answer.replace("\r\n", "\n")).status
    };
    let first = post("/add/first?ms=3000");
    // Time for the first to be the one that holds the file.
    std::thread::sleep(Duration::from_millis(500));
    let second = post("/add/second");
    assert_eq!(status(second), 201);
    assert_eq!(status(first), 201);
    let log = std::fs::read_to_string(served.work.join("names.log")).unwrap();
    assert_eq!(log, "first\nsecond\n");
}

/// Windows refuses to replace a file that another program has open: the
/// server waits for it to be closed.
#[test]
fn a_file_read_by_another_program_is_replaced() {
    let served = Served::start("read-elsewhere", false);
    let path = served.work.join("users.log");
    std::fs::write(&path, "before\n").unwrap();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Others may read and write it, not replace it, as C's `fopen` does.
        options.share_mode(3);
    }
    let reader = options.open(&path).unwrap();
    let closing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(reader);
    });
    let answer = served.post("/users", "{\"name\":\"Ada\",\"age\":36}");
    closing.join().unwrap();
    assert_eq!(answer.status, 201);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "before\nAda\n");
}

#[test]
fn slow_handlers_and_slow_clients_hold_nobody_up() {
    let served = Served::start("event-loop", false);
    // A client that sends half a request, and many that send nothing.
    let mut halfway = served.connect();
    halfway
        .write_all(b"GET /hello/half HTTP/1.1\r\nHo")
        .unwrap();
    let quiet: Vec<TcpStream> = (0..300).map(|_| served.connect()).collect();
    assert_eq!(served.get("/hello/a").body, "hello a");
    // Waiting connections hold no thread of the server.
    #[cfg(target_os = "linux")]
    {
        let status =
            std::fs::read_to_string(format!("/proc/{}/status", served.child.id())).unwrap();
        let threads: usize = status
            .lines()
            .find_map(|line| line.strip_prefix("Threads:"))
            .and_then(|count| count.trim().parse().ok())
            .unwrap();
        assert!(
            threads < 100,
            "{threads} threads for 301 waiting connections"
        );
    }
    // Handlers that wait get threads standing in for theirs: 24 of them
    // waiting a second each end in about a second, not one per core at a time.
    let port = served.port;
    let started = std::time::Instant::now();
    let slow: Vec<_> = (0..24)
        .map(|_| {
            std::thread::spawn(move || {
                let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(20)))
                    .unwrap();
                stream
                    .write_all(
                        b"GET /slow?ms=1000 HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                let mut answer = String::new();
                let _ = stream.read_to_string(&mut answer);
                Answer::parse(&answer.replace("\r\n", "\n")).body
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    // Meanwhile, other requests are answered at once.
    let quick = std::time::Instant::now();
    assert_eq!(served.get("/hello/b").body, "hello b");
    assert!(
        quick.elapsed() < Duration::from_millis(900),
        "{:?}",
        quick.elapsed()
    );
    for thread in slow {
        assert_eq!(thread.join().unwrap(), "slept 1000");
    }
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    // The half request is answered once the rest of it comes.
    halfway
        .write_all(b"st: test\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    let _ = halfway.read_to_string(&mut answer);
    assert_eq!(
        Answer::parse(&answer.replace("\r\n", "\n")).body,
        "hello half"
    );
    drop(quiet);
    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
    assert!(!printed.contains("leak"), "{printed}");
}

// ----- Websockets ---------------------------------------------------------------

fn socket(served: &Served) -> TcpStream {
    let (stream, head) = upgrade(served, "/chat", "");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    // The accept value of RFC 6455's example key.
    assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
    stream
}

/// Asks to open a websocket at `target` with extra header lines; gives the
/// stream and the answer's head.
fn upgrade(served: &Served, target: &str, headers: &str) -> (TcpStream, String) {
    let mut stream = served.connect();
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n{headers}\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    (stream, String::from_utf8_lossy(&head).into_owned())
}

/// The body of a refused upgrade, of `content-length` bytes.
fn refusal_body(stream: &mut TcpStream, head: &str) -> String {
    let length: usize = head
        .lines()
        .find_map(|line| {
            line.to_lowercase()
                .strip_prefix("content-length:")
                .map(|rest| rest.trim().parse().unwrap())
        })
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

#[test]
fn websockets_read_path_query_headers_and_dependencies() {
    let served = Served::start("websocket-open", false);
    let (mut stream, head) = upgrade(&served, "/rooms/lobby?size=3", "Token: ada-token\r\n");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert_eq!(read_frame(&mut stream).1, "ada joined lobby (size 3)");
    send_frame(&mut stream, 1, b"hello");
    assert_eq!(read_frame(&mut stream).1, "ada: hello");
    // A dependency's failure refuses the connection with its answer.
    let (mut refused, head) = upgrade(&served, "/rooms/lobby", "Token: nope\r\n");
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert!(refusal_body(&mut refused, &head).contains("unknown token"));
    // So do problems with the request, and `Invalid` from `on_open`.
    let (mut refused, head) = upgrade(&served, "/rooms/lobby?size=many", "Token: ada-token\r\n");
    assert!(head.starts_with("HTTP/1.1 422"), "{head}");
    assert!(refusal_body(&mut refused, &head).contains("\"field\":\"size\""));
    let (mut refused, head) = upgrade(&served, "/rooms/lobby?size=80", "Token: ada-token\r\n");
    assert!(head.starts_with("HTTP/1.1 422"), "{head}");
    assert!(refusal_body(&mut refused, &head).contains("at most 50"));
    // A path that fits no websocket is an ordinary request.
    let (_, head) = upgrade(&served, "/rooms", "Token: ada-token\r\n");
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
}

const SIGNED_IN_SOCKETS: &str = r#"from server import Server, Reply, SignIn, SignedIn, sessions

app = Server(middleware = [sessions("a secret of at least thirty-two characters")])

@app.post("/sign-in/{id}")
fun sign_in(id: Int) -> SignIn<Int> {
    SignIn(id, token = true)
}

// `on_open` reads who is signed in, from the cookie or a bearer token.
@app.websocket("/inbox")
class Inbox {
    user: Int = 0

    fun on_open(user: SignedIn<Int>) -> Reply<Inbox> {
        Reply(self.with(user = user), send = ["hello user {user}"])
    }

    fun on_message(text: String) -> Reply<Inbox> {
        Reply(self, send = ["{self.user}: {text}"])
    }
}

// `SignedIn<Int>?` lets anyone in.
@app.websocket("/lobby")
class Lobby {
    fun on_open(user: SignedIn<Int>?) -> Reply<Lobby> {
        who = user? { "user {user}" } else { "a guest" }
        Reply(self, send = ["hello {who}"])
    }

    fun on_message(text: String) -> Reply<Lobby> {
        Reply(self)
    }
}

app.serve(port = 0)!
"#;

#[test]
fn websockets_read_who_is_signed_in() {
    let served = Served::start_program("websocket-signed-in", SIGNED_IN_SOCKETS, &[]);
    let signed = served.post("/sign-in/7", "");
    assert_eq!(signed.status, 200, "{}", signed.body);
    assert!(
        signed.head.contains("set-cookie: session="),
        "{}",
        signed.head
    );
    let token = signed
        .body
        .split("\"access_token\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a bearer token")
        .to_string();
    // The cookie holds the same sealed value as the token (the answer's
    // head is in small letters here, so it is taken from the body).
    let cookie = format!("session={token}");
    // The session cookie.
    let (mut stream, head) = upgrade(&served, "/inbox", &format!("Cookie: {cookie}\r\n"));
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert_eq!(read_frame(&mut stream).1, "hello user 7");
    send_frame(&mut stream, 1, b"hi");
    assert_eq!(read_frame(&mut stream).1, "7: hi");
    // A bearer token.
    let (mut stream, head) = upgrade(
        &served,
        "/inbox",
        &format!("Authorization: Bearer {token}\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert_eq!(read_frame(&mut stream).1, "hello user 7");
    // Nobody signed in: a 401.
    let (mut refused, head) = upgrade(&served, "/inbox", "");
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert!(refusal_body(&mut refused, &head).contains("not signed in"));
    // Another site's page may not open one with the user's cookie.
    let (_, head) = upgrade(
        &served,
        "/inbox",
        &format!("Cookie: {cookie}\r\nOrigin: https://evil.example\r\n"),
    );
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    // An optional `SignedIn`.
    let (mut stream, head) = upgrade(&served, "/lobby", "");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert_eq!(read_frame(&mut stream).1, "hello a guest");
    let (mut stream, head) = upgrade(&served, "/lobby", &format!("Cookie: {cookie}\r\n"));
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert_eq!(read_frame(&mut stream).1, "hello user 7");
    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
}

fn send_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) {
    let mask = [1u8, 2, 3, 4];
    let mut frame = vec![0x80 | opcode];
    if payload.len() < 126 {
        frame.push(0x80 | payload.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    stream.write_all(&frame).unwrap();
}

fn read_frame(stream: &mut TcpStream) -> (u8, String) {
    let (opcode, payload) = read_frame_bytes(stream);
    (opcode, String::from_utf8_lossy(&payload).into_owned())
}

fn read_frame_bytes(stream: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).unwrap();
    let mut length = (head[1] & 0x7F) as usize;
    if length == 126 {
        let mut size = [0u8; 2];
        stream.read_exact(&mut size).unwrap();
        length = u16::from_be_bytes(size) as usize;
    } else if length == 127 {
        let mut size = [0u8; 8];
        stream.read_exact(&mut size).unwrap();
        length = u64::from_be_bytes(size) as usize;
    }
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload).unwrap();
    (head[0] & 0x0F, payload)
}

#[test]
fn websockets_reply_and_share_topics() {
    let served = Served::start("websockets", false);
    let mut one = socket(&served);
    let mut two = socket(&served);
    assert_eq!(read_frame(&mut one), (1, "welcome".to_string()));
    assert_eq!(read_frame(&mut two), (1, "welcome".to_string()));
    send_frame(&mut one, 1, b"hi");
    assert_eq!(read_frame(&mut one).1, "you said hi (1)");
    assert_eq!(read_frame(&mut one).1, "[room] hi");
    assert_eq!(read_frame(&mut two).1, "[room] hi");
    // A message in two frames.
    let mut first = vec![0x01u8, 0x80 | 3, 0, 0, 0, 0];
    first.extend_from_slice(b"abc");
    one.write_all(&first).unwrap();
    send_frame(&mut one, 0, b"def");
    assert_eq!(read_frame(&mut one).1, "you said abcdef (2)");
    assert_eq!(read_frame(&mut one).1, "[room] abcdef");
    assert_eq!(read_frame(&mut two).1, "[room] abcdef");
    // An HTTP handler publishes too.
    assert_eq!(
        served.post("/users", "{\"name\":\"Cy\",\"age\":5}").status,
        201
    );
    assert_eq!(read_frame(&mut one).1, "[room] new user Cy");
    assert_eq!(read_frame(&mut two).1, "[room] new user Cy");
    send_frame(&mut one, 9, b"ping");
    assert_eq!(read_frame(&mut one), (10, "ping".to_string()));
    send_frame(&mut one, 1, b"bye");
    assert_eq!(read_frame(&mut one).1, "see you");
    assert_eq!(read_frame(&mut one).0, 8);
    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
    // The open socket is closed as the server stops ("going away").
    assert_eq!(read_frame_bytes(&mut two), (8, vec![0x03, 0xE9]));
}

// ----- HTTPS ----------------------------------------------------------------------

fn tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

#[test]
fn https_serves_with_a_certificate() {
    if !tool("openssl") || !tool("curl") {
        eprintln!("skipped: needs openssl and curl");
        return;
    }
    let served = Served::start("https", false);
    let work: &Path = &served.work;
    let made = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "key.pem",
        ])
        .args(["-out", "cert.pem", "-days", "2", "-subj", "/CN=localhost"])
        .current_dir(work)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let secure = Command::new(work.join("live"))
        .current_dir(work)
        .env("TEST_TLS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut secure = scopeguard(secure);
    let mut lines = BufReader::new(secure.0.stderr.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    assert!(first.contains("https://"), "{first}");
    let port = first.rsplit(':').next().unwrap().split(' ').next().unwrap();
    let fetched = Command::new("curl")
        .args(["-sk", &format!("https://127.0.0.1:{port}/hello/tls")])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&fetched.stdout), "hello tls");
}

/// Kills the child when dropped.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn scopeguard(child: Child) -> Guard {
    Guard(child)
}

/// The example app of docs/deployment.md (deploy/example) takes its settings
/// from the environment, migrates its database as it starts, answers its
/// health check, and stops with code 0 on SIGTERM, as its Dockerfile expects.
#[test]
fn the_deployment_example_runs_from_its_environment() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = std::env::temp_dir().join(format!("destrier-server-deploy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(root.join("deploy/example/app.dst"))
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "deploy/example/app.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // The migrations are compiled in: the program runs without the folder.
    let served = Served::launch(
        work,
        "app",
        &[
            ("PORT", "0"),
            ("HOST", "127.0.0.1"),
            ("DATABASE_URL", "sqlite:data.db"),
            ("API_DOCS", "off"),
        ],
    );
    let answer = served.get("/health");
    assert_eq!((answer.status, answer.body.as_str()), (200, "ok"));
    let answer = served.post("/notes", r#"{"text": "hello"}"#);
    assert_eq!(answer.status, 201, "{}", answer.body);
    assert_eq!(served.get("/notes").body, r#"[{"id":1,"text":"hello"}]"#);
    assert_eq!(served.get("/docs").status, 404);
    assert!(served.work.join("data.db").exists());
    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
    assert!(printed.contains("server: stopping"), "{printed}");
}
