//! Redis keys (`database Cache on redis(url) { ... }`) and stores kept in
//! Redis, against a real server. They run when `DESTRIER_REDIS_URL` names
//! a Redis server whose database may be emptied
//! (`redis://localhost:6379/15`); otherwise they are skipped.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// The tests share one database, which they empty: one runs at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn url() -> Option<String> {
    match std::env::var("DESTRIER_REDIS_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            eprintln!("skipped: set DESTRIER_REDIS_URL to test Redis");
            None
        }
    }
}

struct Work {
    path: PathBuf,
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn work(name: &str) -> Work {
    let path = std::env::temp_dir().join(format!("destrier-redis-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("a temporary directory");
    Work { path }
}

/// Builds `source` (with `URL` replaced) as `name` in `folder`.
fn build(folder: &Path, name: &str, source: &str, url: &str) -> PathBuf {
    std::fs::write(
        folder.join(format!("{name}.dst")),
        source.replace("URL", url),
    )
    .unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(format!("{name}.dst"))
        .current_dir(folder)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "{name}.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    folder.join(name)
}

fn run(program: &Path) -> Output {
    Command::new(program).output().expect("the program runs")
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "the program failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

const KEYS: &str = r#"from redis import redis, RedisError
from time import Duration

class Message {
    text: String
    from_user: Int
}

database Cache on redis("URL") {
    value Greeting: String
    counter Hits(page: String)
    list Inbox(user: Int): Message
    set Online: String
    hash Profiles: Message
}

// `get()` where the key is not written (issue #440).
fun hits(page: String) -> Hits {
    Hits(page)
}

fun seen(counter: Hits) -> Int ! RedisError {
    counter.get()!
}

fun main() -> Unit ! RedisError {
    Cache.run(["FLUSHDB"])!
    print(Greeting.get()! ?? "none")
    Greeting.put("hello")!
    print(Greeting.get()! ?? "none")
    print(Hits("/").add()!)
    print(Hits("/").add(5)!)
    print(Hits("/about").get()!)
    home = Hits("/")
    print("{hits("/").get()!} {home.get()!} {seen(home)!}")
    Inbox(5).push(Message("hi", 1))!
    Inbox(5).push(Message("there", 2))!
    Inbox(5).push_front(Message("first", 3))!
    print(Inbox(5).size()!)
    for message in Inbox(5).items()! {
        print("{message.from_user}: {message.text}")
    }
    popped = Inbox(5).pop()!
    print(popped ? popped.text : "empty")
    last = Inbox(5).pop_back()!
    print(last ? last.text : "empty")
    print(Inbox(5).take(5)!.length())
    print(Inbox(6).pop()! ? "something" : "empty")
    Online.add("ana")!
    Online.add("ben")!
    Online.add("ana")!
    Online.remove("ben")!
    print(Online.size()!)
    print(Online.has("ana")!)
    print(Online.has("ben")!)
    Profiles.put("ana", Message("bio", 9))!
    Profiles.put("ben", Message("other", 8))!
    Profiles.remove("ben")!
    print(Profiles.all()!.length())
    print(Profiles.fields()!)
    print(Profiles.has("ana")!)
    print(Profiles.get("zed")! ? "yes" : "no")
    print(Inbox(5).redis_key())
    Greeting.expire(Duration.of_milliseconds(1))!
    Inbox(5).forget()!
    print(Inbox(5).exists()!)
    reply = Cache.run(["PING"])!
    print(reply.text)
    Cache.run(["SET", "Greeting", "not json"])!
    match Greeting.get() {
        Failure(error) => print("failed: {error.message.slice(0, 41)}")
        _ => print("read")
    }
    match Cache.run(["NO-SUCH-COMMAND"]) {
        Failure(error) => print("failed: {error.message.slice(0, 15)}")
        _ => print("ran")
    }
}

main()!
"#;

#[test]
fn keys_of_every_kind() {
    let Some(url) = url() else { return };
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let work = work("keys");
    let program = build(&work.path, "keys", KEYS, &url);
    assert_eq!(
        stdout(&run(&program)),
        "none\nhello\n1\n6\n0\n6 6 6\n3\n3: first\n1: hi\n2: there\nfirst\nthere\n1\nempty\n1\ntrue\n\
         false\n1\n[\"ana\"]\ntrue\nno\nInbox:5\nfalse\nPONG\n\
         failed: a value in Redis is not of its key's type\nfailed: ERR unknown com\n"
    );
}

const ATOMIC: &str = r#"from redis import redis, RedisError

class Session {
    user: String
}

store Sessions: Session on redis("URL")
store Counts: Int on redis("URL")

database Cache on redis("URL") {
    counter Hits
    counter Attempts
    list Log: String
}

fun bump(count: Int?) -> Int {
    (count ?? 0) + 1
}

fun in_group(fail_it: Bool) -> Unit ! RedisError {
    atomic {
        Hits.add(10)!
        Log.push("in group")!
        Counts.put("y", 7)
        if fail_it {
            fail RedisError("stop")
        }
    }
}

// Another client changes a key the group read: the group runs again.
fun clashing() -> Int ! RedisError {
    atomic {
        seen = Hits.get()!
        tries = Cache.run(["INCR", "Attempts"])!
        if tries.number == 1 {
            Cache.run(["INCR", "Hits"])!
        }
        Hits.put(seen + 100)!
        seen
    }
}

Cache.run(["FLUSHDB"])!
Sessions.put("a", Session("ana"))
session = Sessions.get("a")
print(session ? session.user : "none")
print(Counts.change("x", bump))
print(Counts.change("x", bump))
Sessions.forget("a")
gone = Sessions.get("a")
print(gone ? gone.user : "gone")

match in_group(true) {
    Failure(error) => print("failed: {error}")
    _ => print("ok")
}
print(Hits.get()!)
print(Log.size()!)
print(Counts.get("y") ?? 0)
in_group(false)!
print(Hits.get()!)
print(Log.items()!)
print(Counts.get("y") ?? 0)

Hits.put(0)!
print(clashing()!)
print(Hits.get()!)
print(Attempts.get()!)
"#;

#[test]
fn stores_and_atomic_groups() {
    let Some(url) = url() else { return };
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let work = work("atomic");
    let program = build(&work.path, "atomic", ATOMIC, &url);
    assert_eq!(
        stdout(&run(&program)),
        "ana\n1\n2\ngone\nfailed: stop\n0\n0\n0\n10\n[\"in group\"]\n7\n1\n101\n2\n"
    );
}

const LISTENER: &str = r#"from redis import redis, RedisError

class Note {
    text: String
}

database Cache on redis("URL") {
    channel News: Note
    list Seen: String
}

@Cache.on(News)
fun told(note: Note) -> Unit ! RedisError {
    Seen.push("handled {note.text}")!
    if note.text == "bad" {
        fail RedisError("refused {note.text}")
    }
}

print("ready")
for note in News.listen() {
    print("listened {note.text}")
}
"#;

const PUBLISHER: &str = r#"from redis import redis, RedisError

class Note {
    text: String
}

database Cache on redis("URL") {
    channel News: Note
    list Seen: String
}

News.publish(Note("one"))!
News.publish(Note("bad"))!
atomic {
    News.publish(Note("held"))!
}
fun dropped() -> Unit ! RedisError {
    atomic {
        News.publish(Note("never"))!
        fail RedisError("stop")
    }
}
match dropped() {
    Failure(_) => print("dropped")
    _ => print("sent")
}
"#;

const SEEN: &str = r#"from redis import redis, RedisError

database Cache on redis("URL") {
    list Seen: String
}

print(Seen.items()!)
Seen.forget()!
"#;

#[test]
fn channels_reach_listeners_and_handlers() {
    let Some(url) = url() else { return };
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let work = work("channels");
    let listener = build(&work.path, "listener", LISTENER, &url);
    let publisher = build(&work.path, "publisher", PUBLISHER, &url);
    let seen = build(&work.path, "seen", SEEN, &url);
    run(&seen);
    let mut served = Served {
        child: Command::new(&listener)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the listener starts"),
        port: 0,
    };
    let out = served.child.stdout.take().unwrap();
    let errors = served.child.stderr.take().unwrap();
    let (error_sender, error_lines) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(errors).read_to_string(&mut text);
        let _ = error_sender.send(text);
    });
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let next = || {
        lines
            .recv_timeout(Duration::from_secs(20))
            .expect("the listener prints")
    };
    assert_eq!(next(), "ready");
    // Both subscriptions are made once the listener waits; give the
    // handler's thread a moment too.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(stdout(&run(&publisher)), "dropped\n");
    assert_eq!(next(), "listened one");
    assert_eq!(next(), "listened bad");
    assert_eq!(next(), "listened held");
    std::thread::sleep(Duration::from_millis(500));
    drop(served);
    let errors = error_lines
        .recv_timeout(Duration::from_secs(20))
        .unwrap_or_default();
    assert!(
        errors.contains("redis: the handler of News failed: refused bad"),
        "{errors}"
    );
    // The failed handler's push was undone with it.
    assert_eq!(stdout(&run(&seen)), "[\"handled one\", \"handled held\"]\n");
}

const FLUSH: &str = r#"from redis import redis

database Cache on redis("URL") {
    counter Unused
}

Cache.run(["FLUSHDB"])!
"#;

const SERVER: &str = r#"from server import Server
from redis import redis, RedisError

app = Server(title = "Counter")

store Visits: Int on redis("URL")

database Cache on redis("URL") {
    counter Hits(page: String)
}

fun bump(count: Int?) -> Int {
    (count ?? 0) + 1
}

@app.post("/visit/{page}")
fun visit(page: String) -> Int ! RedisError {
    Visits.change(page, bump)
    Hits(page).add()!
}

@app.get("/count/{page}")
fun count(page: String) -> String ! RedisError {
    "{Visits.get(page) ?? 0} {Hits(page).get()!}"
}

app.serve(port = 0)!
"#;

struct Served {
    child: Child,
    port: u16,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn serve(program: &Path) -> Served {
    let mut child = Command::new(program)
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
    Served { child, port }
}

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
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    BufReader::new(stream)
}

#[test]
fn two_servers_share_keys_and_lose_no_change() {
    let Some(url) = url() else { return };
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let work = work("servers");
    let flush = build(&work.path, "flush", FLUSH, &url);
    stdout(&run(&flush));
    let program = build(&work.path, "counter", SERVER, &url);
    let first = serve(&program);
    let second = serve(&program);
    let clients = 8;
    let each = 50;
    let threads: Vec<_> = (0..clients)
        .map(|client| {
            let port = if client % 2 == 0 {
                first.port
            } else {
                second.port
            };
            std::thread::spawn(move || {
                let mut stream = connect(port);
                for _ in 0..each {
                    let (status, body) = send(&mut stream, "POST", "/visit/home");
                    assert_eq!(status, 201, "{body}");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let total = clients * each;
    let mut stream = connect(first.port);
    assert_eq!(
        send(&mut stream, "GET", "/count/home"),
        (200, format!("{total} {total}"))
    );
}

const SORTED_AND_STREAMS: &str = r#"from redis import redis, RedisError
from time import Duration

class Order {
    item: String
    count: Int
}

database Cache on redis("URL") {
    sorted Leaders: String
    stream Events: Order
    list Jobs: String
}

fun follow_until_later() {
    for entry in Events.follow(after = "0") {
        print("followed {entry.second.item}")
        if entry.second.item == "later" {
            return
        }
    }
}

fun main() -> Unit ! RedisError {
    Cache.run(["FLUSHDB"])!
    Leaders.add("ana", 10.0)!
    Leaders.add("ben", 3.5)!
    Leaders.add("cy", 7.0)!
    print(Leaders.increase("ben", 10.0)!)
    print(Leaders.score("ana")! ?? -1.0)
    print(Leaders.score("zed")! ? "yes" : "no")
    print(Leaders.rank("cy")! ?? -1)
    print(Leaders.rank("zed")! ?? -1)
    print(Leaders.lowest(2)!)
    print(Leaders.highest(1)!)
    print(Leaders.between(5.0, 11.0)!)
    Leaders.remove("cy")!
    print(Leaders.size()!)

    Events.add(Order("tea", 2))!
    Events.add(Order("cake", 1))!
    all = Events.read()!
    print(all.length())
    first = all.get(0) ?? Pair("", Order("", 0))
    print(first.second.item)
    after = Events.read(after = first.first)!
    print(after.length())
    print(Events.size()!)
    got = Events.read_group("cooks", "c1")!
    print(got.length())
    again = Events.read_group("cooks", "c2")!
    print(again.length())
    for entry in got {
        Events.acknowledge("cooks", entry.first)!
    }

    print(Jobs.wait_pop(Duration.of_milliseconds(200))! ?? "nothing")
    Jobs.push("build")!
    print(Jobs.wait_pop(Duration.of_seconds(1))! ?? "nothing")

    Events.add(Order("later", 5))!
    follow_until_later()
}

main()!
"#;

#[test]
fn sorted_sets_streams_and_waiting_pops() {
    let Some(url) = url() else { return };
    let _turn = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let work = work("sorted");
    let program = build(&work.path, "sorted", SORTED_AND_STREAMS, &url);
    assert_eq!(
        stdout(&run(&program)),
        "13.5\n10.0\nno\n0\n-1\n[\"cy\" -> 7.0, \"ana\" -> 10.0]\n[\"ben\" -> 13.5]\n\
         [\"cy\", \"ana\"]\n2\n2\ntea\n1\n2\n2\n0\nnothing\nbuild\nfollowed tea\n\
         followed cake\nfollowed later\n"
    );
}

const CLUSTER: &str = r#"from redis import redis, RedisError

database Cache on redis("URL") {
    counter Hits(page: String)
    list Inbox(user: Int): String
    counter Cart(user: String)
    counter Seen(user: String)
    sorted Board: String
}

fun pages() -> Unit ! RedisError {
    for page in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        Hits(page).add(1)!
        Hits(page).add(2)!
    }
    for page in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        print("{page} {Hits(page).get()!}")
    }
}

fun together(user: String) -> Unit ! RedisError {
    atomic {
        seen = Seen(user).get()!
        Cart(user).add(1)!
        Seen(user).put(seen + 1)!
    }
}

fun main() -> Unit ! RedisError {
    // A command without a key reaches one node only: each key is cleared.
    for page in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        Hits(page).forget()!
    }
    for user in 1..=6 {
        Inbox(user).forget()!
    }
    Cart("\{7}").forget()!
    Seen("\{7}").forget()!
    Board.forget()!
    pages()!
    for user in 1..=6 {
        Inbox(user).push("hello {user}")!
    }
    print(Inbox(4).pop()! ?? "none")
    together("\{7}")!
    together("\{7}")!
    print(Seen("\{7}").get()!)
    print(Cart("\{7}").get()!)
    Board.add("x", 1.0)!
    print(Board.size()!)
}

main()!
"#;

/// Against a Redis Cluster (`DESTRIER_REDIS_CLUSTER_URL`, any node): keys
/// spread over its nodes, MOVED redirects followed and learned, atomic
/// blocks on keys sharing a slot.
#[test]
fn a_cluster_spreads_the_keys() {
    let Ok(url) = std::env::var("DESTRIER_REDIS_CLUSTER_URL") else {
        eprintln!("skipped: set DESTRIER_REDIS_CLUSTER_URL to test a Redis Cluster");
        return;
    };
    let work = work("cluster");
    let program = build(&work.path, "cluster", CLUSTER, &url);
    assert_eq!(
        stdout(&run(&program)),
        "a 3\nb 3\nc 3\nd 3\ne 3\nf 3\ng 3\nh 3\nhello 4\n2\n2\n1\n"
    );
}
