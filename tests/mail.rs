//! Tests of the `mail` library module against a small SMTP server started by
//! the test itself (tests/mail/fake_smtp.py), so that no network access is
//! needed. They need python3 and openssl (for the server's certificate),
//! and are skipped without them.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn cases() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mail")
}

/// A folder of the test's own, with a certificate for `localhost` in it.
fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-mail-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes"])
        .args(["-keyout", "key.pem", "-out", "cert.pem", "-days", "2"])
        .args([
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
        ])
        .current_dir(&work)
        .output()
        .expect("openssl runs");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    work
}

struct FakeServer {
    child: Child,
    port: String,
    log: PathBuf,
}

impl FakeServer {
    fn start(work: &Path, mode: &str) -> FakeServer {
        let log = work.join(format!("{mode}.log"));
        let _ = std::fs::remove_file(&log);
        let mut child = Command::new("python3")
            .arg(cases().join("fake_smtp.py"))
            .args([mode, "cert.pem", "key.pem"])
            .arg(&log)
            .current_dir(work)
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3 runs");
        let mut port = String::new();
        BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut port)
            .expect("the server's port");
        FakeServer {
            child,
            port: port.trim().to_string(),
            log,
        }
    }

    /// What the server logged: one JSON value per line.
    fn entries(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect()
    }

    /// Waits until `count` commands starting with `word` are logged: a
    /// client can send its last QUIT and exit before the server logs it.
    fn wait_for(&self, word: &str, count: usize) {
        for _ in 0..100 {
            let logged = self
                .entries()
                .iter()
                .filter_map(|entry| {
                    entry
                        .get("command")
                        .map(|command| text(command).to_string())
                })
                .filter(|command| command.starts_with(word))
                .count();
            if logged >= count {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// The messages it accepted.
    fn delivered(&self) -> Vec<serde_json::Value> {
        self.entries()
            .into_iter()
            .filter(|entry| entry.get("data").is_some())
            .collect()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn dst(work: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(work)
        .output()
        .expect("the dst binary runs")
}

fn build(work: &Path, source: &Path) {
    let built = dst(work, &["build", source.to_str().expect("a path")]);
    assert!(
        built.status.success(),
        "{} does not compile:\n{}",
        source.display(),
        String::from_utf8_lossy(&built.stderr)
    );
}

fn run(program: &Path, work: &Path, server: &FakeServer, security: &str, threads: u32) -> Output {
    Command::new(program)
        .env("MAIL_PORT", &server.port)
        .env("MAIL_SECURITY", security)
        .env("DESTRIER_THREADS", threads.to_string())
        .env("DESTRIER_CHECK_LEAKS", "1")
        .current_dir(work)
        .output()
        .expect("the program runs")
}

fn text(value: &serde_json::Value) -> &str {
    value.as_str().unwrap_or("")
}

/// Every kind of connection sends the same messages, refuses the same ones,
/// keeps the order they are written in, and holds the end of a message sent
/// inside an atomic block until the block succeeds.
#[test]
fn sends_over_tls_starttls_and_plain() {
    if !tool("python3") || !tool("openssl") {
        eprintln!("skipped: needs python3 and openssl");
        return;
    }
    let work = work("sending");
    build(&work, &cases().join("sending.dst"));
    let expected = std::fs::read_to_string(cases().join("sending.output")).expect("the output");
    for mode in ["tls", "starttls", "plain"] {
        for threads in [1, 4] {
            let server = FakeServer::start(&work, mode);
            let output = run(&work.join("sending"), &work, &server, mode, threads);
            let errors = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{mode}, {threads} threads; errors:\n{errors}"
            );
            assert!(output.status.success(), "{mode}: {errors}");
            assert!(
                errors.contains(
                    "mail: a message to send after an atomic block was refused: sending the \
                     message: the mail server answered 554 5.7.1 Message refused"
                ),
                "{errors}"
            );
            let delivered = server.delivered();
            let recipients: Vec<String> = delivered
                .iter()
                .map(|message| message["recipients"].to_string())
                .collect();
            assert_eq!(
                recipients,
                [
                    r#"["me@example.com"]"#,
                    r#"["me@example.com","max@example.com","copy@example.com","hidden@example.com"]"#,
                    r#"["me@example.com"]"#,
                    r#"["held@example.com"]"#,
                ],
                "{mode}"
            );
            for message in &delivered {
                assert_eq!(message["tls"], mode != "plain", "{mode}");
                assert_eq!(text(&message["user"]), "site:secret");
                assert_eq!(text(&message["sender"]), "site@example.com");
            }
            // The atomic block that failed gave its message to the server,
            // which dropped it when the connection closed before its end.
            let dropped = server
                .entries()
                .into_iter()
                .filter(|entry| entry.get("dropped").is_some())
                .count();
            assert_eq!(dropped, 1, "{mode}");
            let data = text(&delivered[1]["data"]);
            for line in [
                "From: Site <site@example.com>\r\n",
                "To: me@example.com,\r\n \"Max, Jr.\" <max@example.com>\r\n",
                "Cc: copy@example.com\r\n",
                "Reply-To: Visitor <visitor@example.org>\r\n",
                "Subject: =?UTF-8?B?MiBjYWbDqQ==?=\r\n",
                "X-Origin: contact form\r\n",
                "MIME-Version: 1.0\r\n",
                "Content-Type: multipart/alternative; boundary=",
                "Content-Type: text/plain; charset=utf-8\r\n",
                "Content-Type: text/html; charset=utf-8\r\n",
                "\r\nLine one\r\n..starts with a dot\r\nCaf=C3=A9\r\n",
                "Caf=C3=A9</p>",
            ] {
                assert!(data.contains(line), "{mode}: no {line:?} in\n{data}");
            }
            assert!(!data.contains("hidden@example.com"), "bcc is not listed");
            assert!(text(&delivered[0]["data"]).contains("Subject: 1\r\n"));
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

fn untrusted_program(work: &Path, security: &str, certificates: &str) -> PathBuf {
    let source = work.join(format!("{security}.dst"));
    std::fs::write(
        &source,
        format!(
            r#"from mail import Mailer, Message, Security
from system import environment

port = (environment("MAIL_PORT") ?? "").to_int() ?? 0
mailer = Mailer("localhost", port = port, security = Security.{security}{certificates})
sent = mailer.send(Message(sender = "a@example.com", to = ["b@example.com"], subject = "x", text = "x"))
match sent {{
    Failure(error) => print(error.message)
    _ => print("sent")
}}
"#
        ),
    )
    .expect("the program");
    build(work, &source);
    work.join(security)
}

/// A certificate no trusted authority signed is refused, STARTTLS that the
/// server does not offer is a failure, and a password never goes over a
/// plain connection to another machine (checked in mail.c; loopback is
/// allowed, which the test above uses).
#[test]
fn refuses_what_is_not_safe() {
    if !tool("python3") || !tool("openssl") {
        eprintln!("skipped: needs python3 and openssl");
        return;
    }
    let work = work("refusing");
    let tls = untrusted_program(&work, "Tls", "");
    let server = FakeServer::start(&work, "tls");
    let output = run(&tls, &work, &server, "", 1);
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with(
            "TLS with the mail server localhost failed: the server's certificate is not trusted"
        ),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(server.delivered().is_empty());
    drop(server);

    let starttls = untrusted_program(&work, "StartTls", ", trusted_certificates = \"cert.pem\"");
    let server = FakeServer::start(&work, "plain");
    let output = run(&starttls, &work, &server, "", 1);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "the mail server localhost does not offer STARTTLS; use Security.Tls, or \
         Security.Plain for a server on this machine or network\n"
    );
    assert!(server.delivered().is_empty());
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn a_page_cannot_send_mail() {
    let work = std::env::temp_dir().join(format!("destrier-mail-page-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    std::fs::write(work.join("page.dst"), "from mail import Mailer\n").expect("the page");
    let built = dst(&work, &["build", "--target", "web", "page.dst"]);
    assert!(!built.status.success());
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(
        errors.contains("`mail` is not available in the browser"),
        "{errors}"
    );
    let _ = std::fs::remove_dir_all(&work);
}

/// A server's handler is atomic: the mail of a request that fails after
/// sending is dropped, that of one that succeeds is delivered.
#[test]
fn a_failed_handler_sends_nothing() {
    if !tool("python3") || !tool("openssl") {
        eprintln!("skipped: needs python3 and openssl");
        return;
    }
    let work = work("contact");
    build(&work, &cases().join("contact.dst"));
    let server = FakeServer::start(&work, "plain");
    let output = run(&work.join("contact"), &work, &server, "plain", 4);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "201 thanks\n502 {\"message\":\"failed after sending\"}\n",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let delivered = server.delivered();
    assert_eq!(delivered.len(), 1);
    let data = text(&delivered[0]["data"]);
    assert!(
        data.contains("Reply-To: Ana <ana@example.org>\r\n"),
        "{data}"
    );
    assert!(data.contains("Subject: Contact from Ana\r\n"), "{data}");
    let dropped = || {
        (server.entries().iter())
            .filter(|entry| entry.get("dropped").is_some())
            .count()
    };
    // The server notes it once it sees the connection closed, which can be
    // after the program has ended.
    let limit = Instant::now() + Duration::from_secs(10);
    while dropped() == 0 && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(dropped(), 1);
    let _ = std::fs::remove_dir_all(&work);
}

/// A session signs in once and sends every message over one connection; a
/// refused message leaves it usable (RSET), and `with` ends it with QUIT.
#[test]
fn sessions_send_over_one_connection() {
    if !tool("python3") || !tool("openssl") {
        eprintln!("skipped: needs python3 and openssl");
        return;
    }
    let work = work("session");
    build(&work, &cases().join("session.dst"));
    for mode in ["tls", "starttls", "plain"] {
        let server = FakeServer::start(&work, mode);
        let output = run(&work.join("session"), &work, &server, mode, 4);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "refused: 550\nsent in a session\ncannot connect: 535\n",
            "{mode}; errors:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{mode}");
        server.wait_for("QUIT", 2);
        let commands: Vec<String> = server
            .entries()
            .iter()
            .filter_map(|entry| {
                entry
                    .get("command")
                    .map(|command| text(command).to_string())
            })
            .collect();
        let count = |word: &str| commands.iter().filter(|c| c.starts_with(word)).count();
        // The session's sign-in and the wrong user's.
        assert_eq!(count("AUTH"), 2, "{mode}: {commands:?}");
        assert_eq!(count("QUIT"), 2, "{mode}: {commands:?}");
        assert_eq!(count("RSET"), 1, "{mode}: {commands:?}");
        let recipients: Vec<String> = server
            .delivered()
            .iter()
            .map(|message| message["recipients"].to_string())
            .collect();
        assert_eq!(
            recipients,
            [r#"["one@example.com"]"#, r#"["three@example.com"]"#],
            "{mode}"
        );
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// Attached files and the pictures an HTML body shows are read back as they
/// were by another program (Python's `email`).
#[test]
fn attaches_files() {
    if !tool("python3") || !tool("openssl") {
        eprintln!("skipped: needs python3 and openssl");
        return;
    }
    let work = work("attachments");
    build(&work, &cases().join("attachments.dst"));
    let server = FakeServer::start(&work, "plain");
    let output = run(&work.join("attachments"), &work, &server, "", 4);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "the attachment \"a\nb.txt\" has a line break in its name or kind\n"
    );
    let reader = r#"
import email, email.policy, sys
def show(part, depth=0):
    line = "  " * depth + part.get_content_type()
    if part.is_multipart():
        print(line)
        for each in part.iter_parts():
            show(each, depth + 1)
        return
    content = part.get_payload(decode=True)
    size = "HTML" if part.get_content_type() == "text/html" else len(content)
    print(line, part.get_content_disposition(), part.get_filename(), part["Content-ID"], size, content[:9])
show(email.message_from_bytes(sys.stdin.buffer.read(), policy=email.policy.default))
"#;
    let mut read = String::new();
    for message in server.delivered() {
        use std::io::Write;
        let mut python = Command::new("python3")
            .args(["-c", reader])
            // Windows prints in the code page of the system otherwise.
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("python3 runs");
        python
            .stdin
            .take()
            .expect("its input")
            .write_all(text(&message["data"]).as_bytes())
            .expect("the message is written");
        let shown = python.wait_with_output().expect("python3 ends");
        read.push_str(&String::from_utf8_lossy(&shown.stdout));
    }
    assert_eq!(
        read.replace("\r\n", "\n"),
        r#"multipart/mixed
  multipart/related
    multipart/alternative
      text/plain None None None 15 b'See the r'
      text/html None None None HTML b'<!DOCTYPE'
    image/png inline logo.png <logo.png> 6 b'\x00\x01\x02\xfa\xfb\xff'
  text/csv attachment report.csv None 1492 b'row 1\nrow'
  application/x-thing attachment Été "1".bin None 6 b'\x00\x01\x02\xfa\xfb\xff'
multipart/mixed
  text/plain None None None 5 b'Here.'
  application/pdf attachment a "b".pdf None 4 b'%PDF'
"#
    );
    let _ = std::fs::remove_dir_all(&work);
}
