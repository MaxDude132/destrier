//! Tests of the `http` library module against a small server started by the
//! test itself, so that no network access is needed.
//!
//! The server answers by path: `/missing` is 404, `/broken` is 500, `/moved`
//! redirects to `/hello`, `/log` records the order of the bodies it gets,
//! `/slow/...` answers after 400 ms, `/bytes` answers a 255 then the body's
//! bytes, and any other path echoes the method, the path and the body (or the
//! `Accept` header for GET).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

struct Server {
    base: String,
    log: Arc<Mutex<Vec<String>>>,
}

fn serve() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let base = format!("http://{}", listener.local_addr().expect("an address"));
    let log = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = Arc::clone(&shared);
            std::thread::spawn(move || answer(stream, &log));
        }
    });
    Server { base, log }
}

fn answer(stream: TcpStream, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("a stream"));
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or("").to_string();
    let path = words.next().unwrap_or("").to_string();
    let mut length = 0;
    let mut accept = String::from("none");
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            match name.trim().to_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "accept" => accept = value.trim().to_string(),
                _ => {}
            }
        }
    }
    if path.starts_with("/slow/") {
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
    let mut raw = vec![0; length];
    let _ = reader.read_exact(&mut raw);
    let mut stream = stream;
    if path == "/events" || path == "/cut" {
        // Lines sent one at a time, 100 ms apart, in chunks; `/cut` stops
        // in the middle of its body.
        let head = if path == "/events" {
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        } else {
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n"
        };
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.flush();
        for index in 0..3 {
            let line = format!("data: {index}{}\r\n", if index == 1 { " é" } else { "" });
            if path == "/events" {
                let _ = write!(stream, "{:x}\r\n{line}\r\n", line.len());
            } else {
                let _ = stream.write_all(line.as_bytes());
            }
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if path == "/events" {
            // The end comes well after the lines (2.3 s in), so that a slow
            // machine still reads each line within 900 ms and the end after,
            // even when the program starts its clock late.
            std::thread::sleep(std::time::Duration::from_millis(2000));
            let _ = stream.write_all(b"5\r\nlast!\r\n0\r\n\r\n");
        }
        return;
    }
    if path == "/bytes" {
        // Bytes back as they came, after a 255: not text.
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            raw.len() + 1
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&[255]);
        let _ = stream.write_all(&raw);
        return;
    }
    if let Some(port) = path.strip_prefix("/inside/") {
        // To this machine, by its own address.
        let _ = write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/hello\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }
    let body = String::from_utf8_lossy(&raw).to_string();
    let (status, extra, text) = match path.as_str() {
        "/missing" => ("404 Not Found", "", "no such thing".to_string()),
        "/broken" => ("500 Internal Server Error", "", "it broke".to_string()),
        "/again" => ("302 Found", "Location: /again\r\n", String::new()),
        "/moved" => ("302 Found", "Location: /hello\r\n", String::new()),
        "/log" => {
            log.lock().expect("the log").push(body.clone());
            ("200 OK", "", body)
        }
        _ if method == "DELETE" => ("204 No Content", "", String::new()),
        _ if method == "GET" || method == "HEAD" => (
            "200 OK",
            "X-Twice: a\r\nX-Twice: b\r\n",
            format!("GET {path} accept={accept}"),
        ),
        _ if method == "POST" => ("201 Created", "", format!("{method} {path} {body}")),
        _ => ("200 OK", "", format!("{method} {path} {body}")),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        if method == "HEAD" { "" } else { &text }
    );
    let _ = stream.write_all(response.as_bytes());
}

fn cases() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/http")
}

#[test]
fn requests() {
    let server = serve();
    let work = std::env::temp_dir().join(format!("destrier-http-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let source = cases().join("requests.dst");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(&source)
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "requests.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let expected = std::fs::read_to_string(cases().join("requests.output"))
        .expect("requests.output")
        .replace("BASE", &server.base);
    for threads in [1, 4] {
        for _ in 0..5 {
            server.log.lock().expect("the log").clear();
            let mut child = Command::new(work.join("requests"))
                .env("DESTRIER_THREADS", threads.to_string())
                .env("DESTRIER_CHECK_LEAKS", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the program runs");
            writeln!(child.stdin.take().expect("stdin"), "{}", server.base).expect("stdin");
            let output = child.wait_with_output().expect("the program ends");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "with {threads} threads; errors:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.status.success(), "with {threads} threads");
            assert_eq!(*server.log.lock().expect("the log"), ["1", "2", "3"]);
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// Public addresses only, redirects and the body's size (issue #470).
/// Requests a visitor's text made into more than one, or into a file's.
const REFUSED: &str = r#"from http import get, send, Request

fun told(request: Request) {
    match send(request) {
        Failure(error) => print("{error.status ?? 0} {error.message}")
        response => print("answered {response.status}")
    }
}

told(Request.get("file:///etc/passwd"))
told(Request.get("BASE/text").with_header("x-name", "a\r\nx-admin: yes"))
told(Request.get("BASE/text").with_header("x-name", "a\nx-admin: yes"))
told(Request.get("BASE/text\r\nx-admin: yes"))
told(Request.get("BASE/text").with(method = "GET /admin HTTP/1.1\r\nx:"))
"#;

#[test]
fn requests_that_say_more_than_one_thing_are_refused() {
    let server = serve();
    let work = std::env::temp_dir().join(format!("destrier-http-refused-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    std::fs::write(
        work.join("refused.dst"),
        REFUSED.replace("BASE", &server.base),
    )
    .expect("the program");
    let ran = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["run", "refused.dst"])
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    let printed = String::from_utf8_lossy(&ran.stdout);
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines.len(),
        5,
        "{printed}{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(lines.iter().all(|line| line.starts_with("0 ")), "{printed}");
    assert!(
        lines[1].contains("a header holds a line break"),
        "{printed}"
    );
    assert!(lines[3].contains("the URL holds a line break"), "{printed}");
    assert!(
        server.log.lock().expect("the log").is_empty(),
        "nothing was sent"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn a_request_keeps_to_its_limits() {
    let server = serve();
    let port = server.base.rsplit(':').next().unwrap();
    let work = std::env::temp_dir().join(format!("destrier-http-limits-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(cases().join("limits.dst"))
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "limits.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // Where the system lets a library come first, one makes a public address
    // answer from here.
    // (Compiled as the program is, which may be for Android.)
    let shim = work.join("public.so");
    let abi = std::env::var("DESTRIER_RUN_ON_ANDROID")
        .ok()
        .and_then(|abi| destrier::android::Abi::from_target(&format!("android-{abi}")));
    let android = abi.is_some();
    let compiler = abi
        .map_or(Ok("cc".to_string()), destrier::android::compiler)
        .expect("Android's compiler");
    let public = cfg!(target_os = "linux")
        && Command::new(compiler)
            .args(["-shared", "-fPIC", "-o"])
            .arg(&shim)
            .arg(cases().join("public.c"))
            .status()
            .is_ok_and(|status| status.success());
    let mut command = Command::new(work.join("limits"));
    command
        .env("DESTRIER_CHECK_LEAKS", "1")
        // (A proxy would be asked in place of the address.)
        .env("http_proxy", "http://127.0.0.1:1")
        .env("no_proxy", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if public {
        command.env("LD_PRELOAD", &shim);
    }
    let mut child = command.spawn().expect("the program runs");
    let kind = if public { "public" } else { "" };
    writeln!(child.stdin.take().expect("stdin"), "{port}\n{kind}").expect("stdin");
    let output = child.wait_with_output().expect("the program ends");
    let expected = std::fs::read_to_string(cases().join("limits.output"))
        .expect("limits.output")
        .replace("PORT", port);
    let expected: String = expected
        .lines()
        .filter(|line| public || !(line.starts_with("public") || line.starts_with("moved inside")))
        // Android does not read an address written in fewer than four parts.
        .map(|line| match line.split_once(':') {
            Some((host @ ("2130706433" | "127.1"), _)) if android => {
                format!("{host}: failed: Could not resolve host: {host}\n")
            }
            _ => format!("{line}\n"),
        })
        .collect();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        expected,
        "errors:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success());
    let _ = std::fs::remove_dir_all(&work);
}

/// Streamed answers: lines and chunks read while the server still sends
/// them, a body cut short, a failing status, a download into a file.
#[test]
fn streams() {
    let server = serve();
    let work = std::env::temp_dir().join(format!("destrier-http-streams-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(cases().join("streams.dst"))
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "streams.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let expected = std::fs::read_to_string(cases().join("streams.output"))
        .expect("streams.output")
        .replace("BASE", &server.base);
    for threads in [1, 4] {
        let mut child = Command::new(work.join("streams"))
            .current_dir(&work)
            .env("DESTRIER_THREADS", threads.to_string())
            .env("DESTRIER_CHECK_LEAKS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the program runs");
        writeln!(child.stdin.take().expect("stdin"), "{}", server.base).expect("stdin");
        let output = child.wait_with_output().expect("the program ends");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "with {threads} threads; errors:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "with {threads} threads");
        assert_eq!(
            std::fs::read_to_string(work.join("hello.txt")).expect("the download"),
            "GET /hello accept=*/*"
        );
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// Items of `map` and of a `for` statement that request different URLs run
/// at the same time (spec item 79): four 400 ms requests take well under
/// the 1.6 s they take one after the other.
#[test]
fn items_overlap() {
    let server = serve();
    let work = std::env::temp_dir().join(format!("destrier-http-items-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(cases().join("items.dst"))
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "items.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(work.join("items"))
        .env("DESTRIER_THREADS", "4")
        .env("DESTRIER_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program runs");
    writeln!(child.stdin.take().expect("stdin"), "{}", server.base).expect("stdin");
    let output = child.wait_with_output().expect("the program ends");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "map: 88 characters, together: true\nfor: together: true\n",
        "errors:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success());
    let _ = std::fs::remove_dir_all(&work);
}

/// A server keeping connections open: it answers `POST /count` with the
/// number of its connection, and `GET /closed` with how many connections
/// were closed by the client (after waiting up to a second for one).
fn serve_keeping_connections() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let base = format!("http://{}", listener.local_addr().expect("an address"));
    let opened = Arc::new(Mutex::new(0usize));
    let closed = Arc::new(Mutex::new(0usize));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let number = {
                let mut opened = opened.lock().expect("the count");
                *opened += 1;
                *opened
            };
            let closed = Arc::clone(&closed);
            std::thread::spawn(move || keep_answering(stream, number, &closed));
        }
    });
    base
}

fn keep_answering(stream: TcpStream, number: usize, closed: &Mutex<usize>) {
    let mut reader = BufReader::new(stream.try_clone().expect("a stream"));
    let mut stream = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            *closed.lock().expect("the count") += 1;
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
        let mut length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        let text = if path == "/closed" {
            for _ in 0..100 {
                if *closed.lock().expect("the count") > 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            closed.lock().expect("the count").to_string()
        } else {
            number.to_string()
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{text}",
            text.len()
        );
        if stream.write_all(response.as_bytes()).is_err() {
            return;
        }
    }
}

/// A `Client` in a `with` block sends its requests over one connection, and
/// closes it at the end of the block.
#[test]
fn clients_keep_their_connection() {
    let base = serve_keeping_connections();
    let work = std::env::temp_dir().join(format!("destrier-http-client-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(cases().join("client.dst"))
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "client.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(work.join("client"))
        .env("DESTRIER_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program runs");
    writeln!(child.stdin.take().expect("stdin"), "{base}").expect("stdin");
    let output = child.wait_with_output().expect("the program ends");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "one connection: true\nclosed: 1\n",
        "errors:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success());
    let _ = std::fs::remove_dir_all(&work);
}
