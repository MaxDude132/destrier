//! Tests of the `http` library module against a small server started by the
//! test itself, so that no network access is needed.
//!
//! The server answers by path: `/missing` is 404, `/broken` is 500, `/moved`
//! redirects to `/hello`, `/log` records the order of the bodies it gets,
//! `/slow/...` answers after 400 ms, and any other path echoes the method, the path and the body (or the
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
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let body = String::from_utf8_lossy(&body).to_string();
    let (status, extra, text) = match path.as_str() {
        "/missing" => ("404 Not Found", "", "no such thing".to_string()),
        "/broken" => ("500 Internal Server Error", "", "it broke".to_string()),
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
    let mut stream = stream;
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
