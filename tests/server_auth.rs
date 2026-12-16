//! Tests of the server's sessions, forms, uploads and limits over a real
//! network: what `app.test` cannot show (bytes of uploaded files, the body
//! limit, client addresses, several cookies in one answer).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const PROGRAM: &str = r#"from server import Server, Form, Upload, SignIn, SignOut, SignedIn, sessions, memory_store, rate_limit, client_address
from http import Request, Response
from security import hash_password, verify_password
from time import Duration

app = Server(
    middleware = [
        sessions("a secret of thirty-two characters!", store = memory_store()),
        rate_limit(6, per = Duration.of_minutes(1)),
    ],
    body_limit = 4096,
)

class Login {
    name: String
    password: String
}

class Unauthorized {
    message: String

    fun status() -> Int {
        401
    }
}

@app.post("/login")
fun login(form: Form<Login>) -> SignIn<String> ! Unauthorized {
    stored = hash_password("open sesame")
    if verify_password(form.password, stored) {
        SignIn(form.name)
    } else {
        fail Unauthorized("wrong password")
    }
}

@app.get("/me")
fun me(name: SignedIn<String>, request: Request) -> Response {
    Response.of(200, "OK", Map(), "{name} from {client_address(request)}")
        .with_cookie("theme", "dark")
        .with_cookie("lang", "fr")
}

@app.post("/logout")
fun logout() -> SignOut {
    SignOut()
}

class Photo {
    title: String
    file: Upload
}

@app.post("/photos")
fun photo(form: Form<Photo>) -> String {
    match form.file.save("saved.bin") {
        Failure(_) => ()
        _ => ()
    }
    "{form.title}: {form.file.file_name} {form.file.size} bytes"
}

app.serve(port = 0)!
"#;

struct Served {
    child: Child,
    port: u16,
    work: PathBuf,
    errors: mpsc::Receiver<String>,
}

impl Served {
    fn start(name: &str) -> Served {
        let work =
            std::env::temp_dir().join(format!("destrier-auth-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).expect("a temporary directory");
        std::fs::write(work.join("live.dst"), PROGRAM).unwrap();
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
        let mut child = Command::new(work.join("live"))
            .current_dir(&work)
            .env("DESTRIER_CHECK_LEAKS", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server starts");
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

    fn send(&self, request: &[u8]) -> Answer {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("the server accepts");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        Answer::parse(&String::from_utf8_lossy(&answer).replace("\r\n", "\n"))
    }

    fn request(&self, method: &str, path: &str, headers: &str, body: &[u8]) -> Answer {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        self.send(&request)
    }

    fn stop(mut self) -> (i32, String) {
        Command::new("kill")
            .arg("-TERM")
            .arg(self.child.id().to_string())
            .status()
            .expect("kill runs");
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
    /// In small letters, for searching.
    head: String,
    /// As sent.
    raw_head: String,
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
            raw_head: head.to_string(),
            body: body.to_string(),
        }
    }

    /// The `name=value` of the session cookie it sets.
    fn session(&self) -> String {
        let line = self
            .raw_head
            .lines()
            .find(|line| line.to_lowercase().starts_with("set-cookie: session="))
            .unwrap_or_else(|| panic!("no session cookie: {}", self.head));
        line["set-cookie: ".len()..]
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }
}

const FORM: &str = "Content-Type: application/x-www-form-urlencoded\r\n";

#[test]
fn sessions_forms_uploads_and_limits_work_over_the_network() {
    let served = Served::start("all");

    // Signing in with a form, then using the session cookie.
    let refused = served.request("POST", "/login", FORM, b"name=ada&password=guess");
    assert_eq!(refused.status, 401, "{}", refused.body);
    let signed = served.request("POST", "/login", FORM, b"name=ada&password=open+sesame");
    assert_eq!(signed.status, 204, "{}{}", signed.head, signed.body);
    assert!(signed.head.contains("httponly"), "{}", signed.head);
    let cookie = signed.session();
    let me = served.request("GET", "/me", &format!("Cookie: {cookie}\r\n"), b"");
    assert_eq!(me.status, 200);
    assert_eq!(me.body, "ada from 127.0.0.1");
    // Two cookies in one answer are two set-cookie lines.
    assert!(me.head.contains("set-cookie: theme=dark"), "{}", me.head);
    assert!(me.head.contains("set-cookie: lang=fr"), "{}", me.head);
    assert!(me.head.contains("ratelimit-limit: 6"), "{}", me.head);

    // Signing out forgets the stored session: the old cookie is refused.
    let out = served.request("POST", "/logout", &format!("Cookie: {cookie}\r\n"), b"");
    assert_eq!(out.status, 204);
    assert!(out.head.contains("set-cookie: session=;"), "{}", out.head);
    let after = served.request("GET", "/me", &format!("Cookie: {cookie}\r\n"), b"");
    assert_eq!(after.status, 401);

    // An uploaded file keeps its bytes, whatever they are.
    let bytes: Vec<u8> = (0..=255u8).chain([0, 13, 10, 45, 45]).collect();
    let mut body = Vec::new();
    body.extend_from_slice(
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nSunset\r\n",
    );
    body.extend_from_slice(
        b"--BOUNDARY\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sun.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n",
    );
    body.extend_from_slice(&bytes);
    body.extend_from_slice(b"\r\n--BOUNDARY--\r\n");
    let uploaded = served.request(
        "POST",
        "/photos",
        "Content-Type: multipart/form-data; boundary=BOUNDARY\r\n",
        &body,
    );
    assert_eq!(uploaded.status, 201, "{}", uploaded.body);
    assert_eq!(
        uploaded.body,
        format!("Sunset: sun.bin {} bytes", bytes.len())
    );
    assert_eq!(std::fs::read(served.work.join("saved.bin")).unwrap(), bytes);
    // The temporary file is gone once the request is answered.
    let leftovers = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("destrier-upload-")
        })
        .count();
    assert_eq!(leftovers, 0);

    // A body over the limit is refused before Destrier sees it.
    let large = served.request("POST", "/login", FORM, &vec![b'a'; 5000]);
    assert_eq!(large.status, 413);

    // The seventh request in a minute is one too many.
    let limited = served.request("GET", "/me", "", b"");
    assert_eq!(limited.status, 429, "{}", limited.head);
    assert!(limited.head.contains("retry-after:"), "{}", limited.head);

    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
    assert!(!printed.contains("leak"), "{printed}");
}
