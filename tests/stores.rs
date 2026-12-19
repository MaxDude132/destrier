//! Stores (`store Visits: Int`) shared by the requests of a real server:
//! many clients changing one key at once lose no change, none of them is
//! turned away however often they meet, and a handler that fails leaves the
//! store as it was.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const PROGRAM: &str = r#"from server import Server
from time import Duration, sleep

app = Server(title = "Counter")

store Visits: Int
store Recent: String (limit = 2)

class Broken {
    message: String

    fun status() -> Int {
        500
    }
}

fun bump(count: Int?) -> Int {
    (count ?? 0) + 1
}

@app.post("/visit/{page}")
fun visit(page: String) -> Int {
    Recent.put(page, page)
    Visits.change(page, bump)
}

// Reads, waits, then writes: under many clients nearly every try meets
// another's write.
@app.post("/slow/{page}")
fun slow(page: String) -> Int {
    seen = Visits.get(page) ?? 0
    sleep(Duration.of_milliseconds(1))
    Visits.put(page, seen + 1)
    seen + 1
}

@app.post("/broken")
fun broken() -> Int ! Broken {
    Visits.change("home", bump)
    Visits.put("other", 99, expires = Duration.of_minutes(1))
    fail Broken("no")
}

@app.get("/count/{page}")
fun count(page: String) -> Int {
    Visits.get(page) ?? 0
}

@app.get("/recent/{page}")
fun recent(page: String) -> String {
    Recent.get(page) ?? "gone"
}

app.serve(port = 0)!
"#;

struct Served {
    child: Child,
    port: u16,
    work: std::path::PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

fn start() -> Served {
    // Tests run in parallel, each with its own server and folder.
    static STARTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let work =
        std::env::temp_dir().join(format!("destrier-stores-{}-{number}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    std::fs::write(work.join("counter.dst"), PROGRAM).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg("counter.dst")
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "counter.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut child = Command::new(work.join("counter"))
        .current_dir(&work)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server starts");
    let stderr = child.stderr.take().unwrap();
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let first = lines
        .recv_timeout(Duration::from_secs(20))
        .expect("the server says where it listens");
    let port = first
        .rsplit(':')
        .next()
        .and_then(|rest| rest.split(' ').next())
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in `{first}`"));
    Served { child, port, work }
}

/// Sends one request on a kept-alive connection and gives the status and
/// body of the answer.
fn send(stream: &mut BufReader<TcpStream>, method: &str, path: &str) -> (u16, String) {
    write!(
        stream.get_mut(),
        "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut status_line = String::new();
    stream.read_line(&mut status_line).unwrap();
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("not an HTTP answer: {status_line:?}"));
    let mut length = 0;
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    (status, String::from_utf8(body).unwrap())
}

fn connect(port: u16) -> BufReader<TcpStream> {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("the server accepts");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    BufReader::new(stream)
}

#[test]
fn requests_share_a_store_and_lose_no_change() {
    let served = start();
    let port = served.port;
    let clients = 16;
    let each = 150;
    let threads: Vec<_> = (0..clients)
        .map(|_| {
            std::thread::spawn(move || {
                let mut stream = connect(port);
                for _ in 0..each {
                    let (status, _) = send(&mut stream, "POST", "/visit/home");
                    assert_eq!(status, 201);
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let mut stream = connect(port);
    let total = (clients * each).to_string();
    assert_eq!(
        send(&mut stream, "GET", "/count/home"),
        (200, total.clone())
    );

    // A failed handler's store writes are undone, like its database writes.
    assert_eq!(send(&mut stream, "POST", "/broken").0, 500);
    assert_eq!(send(&mut stream, "GET", "/count/home"), (200, total));
    assert_eq!(
        send(&mut stream, "GET", "/count/other"),
        (200, "0".to_string())
    );

    // A store with a limit drops the key used least recently.
    send(&mut stream, "POST", "/visit/a");
    send(&mut stream, "POST", "/visit/b");
    assert_eq!(
        send(&mut stream, "GET", "/recent/a"),
        (200, "a".to_string())
    );
    send(&mut stream, "POST", "/visit/c");
    assert_eq!(
        send(&mut stream, "GET", "/recent/b"),
        (200, "gone".to_string())
    );
    assert_eq!(
        send(&mut stream, "GET", "/recent/a"),
        (200, "a".to_string())
    );
    assert_eq!(
        send(&mut stream, "GET", "/recent/c"),
        (200, "c".to_string())
    );
}

/// Requests that keep meeting on one key all get through: one that met
/// others runs alone on its next try, rather than trying until it gives up
/// (a 500, and the connection closed: the web benchmark's `store` load
/// lost a connection about one run in five).
#[test]
fn requests_that_keep_meeting_on_a_key_all_get_through() {
    let served = start();
    let port = served.port;
    let clients = 12;
    let each = 40;
    let threads: Vec<_> = (0..clients)
        .map(|_| {
            std::thread::spawn(move || {
                let mut stream = connect(port);
                for _ in 0..each {
                    let (status, body) = send(&mut stream, "POST", "/slow/busy");
                    assert_eq!(status, 201, "a request was turned away: {body}");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let mut stream = connect(port);
    assert_eq!(
        send(&mut stream, "GET", "/count/busy"),
        (200, (clients * each).to_string())
    );
}
