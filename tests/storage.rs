//! Tests of the `storage` module and of servers keeping uploads in a bucket,
//! against a small S3-compatible server started by the test itself: it
//! checks every request's signature (signature version 4, in headers or in
//! a presigned URL) the way S3 does, and keeps objects in memory.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const KEY_ID: &str = "TESTKEYID";
const SECRET: &str = "test/secret+key";
const BUCKET: &str = "site-files";

// ----- SHA-256 and HMAC, to check signatures ---------------------------------

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 64];
        for (index, word) in block.chunks(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (index, word) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha256(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = block.iter().map(|byte| byte ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = block.iter().map(|byte| byte ^ 0x5c).collect();
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The signature of a canonical request, as S3 computes it.
fn signature(stamp: &str, scope: &str, canonical: &str) -> String {
    let parts: Vec<&str> = scope.split('/').collect();
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&sha256(canonical.as_bytes()))
    );
    let mut key = hmac(format!("AWS4{SECRET}").as_bytes(), parts[0].as_bytes());
    for part in &parts[1..] {
        key = hmac(&key, part.as_bytes());
    }
    hex(&hmac(&key, to_sign.as_bytes()))
}

// ----- The fake bucket service -----------------------------------------------

#[derive(Default)]
struct Store {
    objects: HashMap<String, (String, Vec<u8>)>,
    /// The `cache-control` each was stored with.
    kept: HashMap<String, String>,
    /// One line per request: method, path, and whether it was signed well.
    log: Vec<String>,
}

fn serve_bucket() -> (String, Arc<Mutex<Store>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let store = Arc::new(Mutex::new(Store::default()));
    let shared = Arc::clone(&store);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let store = Arc::clone(&shared);
            std::thread::spawn(move || answer_bucket(stream, &store));
        }
    });
    (base, store)
}

fn answer_bucket(stream: TcpStream, store: &Mutex<Store>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut words = line.split_whitespace();
        let method = words.next().unwrap_or("").to_string();
        let target = words.next().unwrap_or("").to_string();
        let mut headers: Vec<(String, String)> = Vec::new();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                headers.push((name.trim().to_lowercase(), value.trim().to_string()));
            }
        }
        let header = |name: &str| {
            headers
                .iter()
                .find(|(given, _)| given == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        let length: usize = header("content-length").parse().unwrap_or(0);
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let signed = check_signature(&method, path, query, &headers, &body);
        let mut store = store.lock().unwrap();
        store.log.push(format!(
            "{method} {path} {}",
            if signed { "signed" } else { "BAD" }
        ));
        let key = decode(path.strip_prefix(&format!("/{BUCKET}/")).unwrap_or(""));
        let (status, extra, answer): (&str, String, Vec<u8>) = if !signed {
            (
                "403 Forbidden",
                String::new(),
                b"<Error><Code>SignatureDoesNotMatch</Code></Error>".to_vec(),
            )
        } else if key.is_empty() {
            (
                "404 Not Found",
                String::new(),
                b"<Error><Code>NoSuchBucket</Code></Error>".to_vec(),
            )
        } else {
            match method.as_str() {
                "PUT" => {
                    let kind = header("content-type");
                    store.kept.insert(key.clone(), header("cache-control"));
                    store.objects.insert(key, (kind, body));
                    ("200 OK", String::new(), Vec::new())
                }
                "DELETE" => {
                    store.objects.remove(&key);
                    ("204 No Content", String::new(), Vec::new())
                }
                "GET" | "HEAD" => match store.objects.get(&key) {
                    None => (
                        "404 Not Found",
                        String::new(),
                        b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
                    ),
                    Some((kind, bytes)) => {
                        let etag = format!("\"{}\"", &hex(&sha256(bytes))[..16]);
                        if header("if-none-match") == etag {
                            ("304 Not Modified", format!("ETag: {etag}\r\n"), Vec::new())
                        } else {
                            (
                                "200 OK",
                                format!("ETag: {etag}\r\nContent-Type: {kind}\r\n"),
                                bytes.clone(),
                            )
                        }
                    }
                },
                _ => ("405 Method Not Allowed", String::new(), Vec::new()),
            }
        };
        drop(store);
        let mut out = format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\n\r\n",
            answer.len()
        )
        .into_bytes();
        if method != "HEAD" {
            out.extend_from_slice(&answer);
        }
        let mut writer = &stream;
        if writer.write_all(&out).is_err() {
            return;
        }
    }
}

/// A path's %XX escapes decoded: the object's key.
fn decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&path[index + 1..index + 3], 16)
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a request carries a good signature, in its `Authorization`
/// header or in its query (a presigned URL).
fn check_signature(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> bool {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(given, _)| given == name)
            .map(|(_, value)| value.clone())
    };
    if let Some(authorization) = header("authorization") {
        let Some(rest) = authorization.strip_prefix("AWS4-HMAC-SHA256 ") else {
            return false;
        };
        let mut fields = HashMap::new();
        for part in rest.split(", ") {
            if let Some((name, value)) = part.split_once('=') {
                fields.insert(name.to_string(), value.to_string());
            }
        }
        let credential = fields.get("Credential").cloned().unwrap_or_default();
        let Some((key_id, scope)) = credential.split_once('/') else {
            return false;
        };
        let payload = header("x-amz-content-sha256").unwrap_or_default();
        if key_id != KEY_ID || payload != hex(&sha256(body)) {
            return false;
        }
        let names = fields.get("SignedHeaders").cloned().unwrap_or_default();
        if !names.split(';').any(|name| name == "host") {
            return false;
        }
        let lines: Vec<String> = names
            .split(';')
            .map(|name| format!("{name}:{}", header(name).unwrap_or_default()))
            .collect();
        let canonical = format!(
            "{method}\n{path}\n{query}\n{}\n\n{names}\n{payload}",
            lines.join("\n")
        );
        let stamp = header("x-amz-date").unwrap_or_default();
        fields.get("Signature").map(String::as_str) == Some(&signature(&stamp, scope, &canonical))
    } else {
        let mut pairs: Vec<(&str, &str)> = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .collect();
        let Some(given) = pairs
            .iter()
            .find(|(name, _)| *name == "X-Amz-Signature")
            .map(|(_, value)| value.to_string())
        else {
            return false;
        };
        pairs.retain(|(name, _)| *name != "X-Amz-Signature");
        pairs.sort();
        let value = |wanted: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == wanted)
                .map(|(_, value)| value.to_string())
                .unwrap_or_default()
        };
        let credential = value("X-Amz-Credential").replace("%2F", "/");
        let Some((key_id, scope)) = credential.split_once('/') else {
            return false;
        };
        if key_id != KEY_ID || value("X-Amz-SignedHeaders") != "host" {
            return false;
        }
        let canonical_query: Vec<String> = pairs
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let canonical = format!(
            "{method}\n{path}\n{}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
            canonical_query.join("&"),
            header("host").unwrap_or_default()
        );
        given == signature(&value("X-Amz-Date"), scope, &canonical)
    }
}

// ----- Running programs -------------------------------------------------------

fn work_folder(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-storage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    work
}

fn build(work: &PathBuf, source: &str) {
    std::fs::write(work.join("live.dst"), source).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg("live.dst")
        .current_dir(work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "live.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
}

fn bucket_environment(command: &mut Command, endpoint: &str) {
    command
        .env("TEST_ENDPOINT", endpoint)
        .env("TEST_BUCKET", BUCKET)
        .env("TEST_ACCESS_KEY_ID", KEY_ID)
        .env("TEST_SECRET_ACCESS_KEY", SECRET)
        .env("TEST_REGION", "us-test-1")
        .env("TEST_BUCKET_PATH_STYLE", "true")
        .env("DESTRIER_CHECK_LEAKS", "1");
}

#[test]
fn signed_urls_match_the_aws_example() {
    // The presigned URL of the S3 documentation's example ("Authenticating
    // Requests: Using Query Parameters"), with its keys, time and signature.
    let work = work_folder("example");
    build(
        &work,
        r#"from storage import Bucket
from time import Instant

bucket = Bucket(
    "https://s3.amazonaws.com",
    "examplebucket",
    "AKIAIOSFODNN7EXAMPLE",
    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    region = "us-east-1",
)
print(bucket.signed_url_at("test.txt", 86400, Instant.of_unix_seconds(1369353600)))
print(bucket.with(path_style = true, folder = "site").signed_url_at("a b/é.txt", 60, Instant.of_unix_seconds(1369353600)))
print(bucket)
"#,
    );
    let output = Command::new(work.join("live")).output().unwrap();
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(
        lines[0],
        "https://examplebucket.s3.amazonaws.com/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256\
         &X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request\
         &X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host\
         &X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
    );
    assert!(
        lines[1].starts_with("https://s3.amazonaws.com/examplebucket/site/a%20b/%C3%A9.txt?"),
        "{}",
        lines[1]
    );
    // The secret key is never printed.
    assert_eq!(
        lines[2],
        "Bucket(examplebucket at https://s3.amazonaws.com)"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn the_client_puts_gets_and_deletes() {
    let (endpoint, store) = serve_bucket();
    let work = work_folder("client");
    // Bytes that are not text: every byte value, NUL included.
    let bytes: Vec<u8> = (0..=255u8).chain(0..=255u8).collect();
    std::fs::write(work.join("blob.bin"), &bytes).unwrap();
    build(
        &work,
        r#"from storage import Bucket
from files import read_bytes, write_file
from http import get

bucket = Bucket.from_environment(prefix = "TEST_") ?? panic("no bucket")
blob = read_bytes("blob.bin")!
bucket.put("files/blob.bin", blob)!
bucket.put("notes/hello world.txt", "Hello, bucket", content_type = "text/plain")!
read = bucket.get("files/blob.bin")!
write_file("back.bin", read.body)!
note = bucket.get("notes/hello world.txt")!
print("{note.text()!} {note.content_type}")
print(bucket.get_if_changed("notes/hello world.txt", note.etag)! ? "changed" : "unchanged")
print(get(bucket.signed_url("notes/hello world.txt"))!.text()!)
bucket.delete("notes/hello world.txt")!
match bucket.get("notes/hello world.txt") {
    Failure(error) => print("{error.status ?? 0} {error}")
    _ => print("still there")
}
wrong = bucket.with(secret_access_key = "not the secret")
match wrong.put("x.txt", "x") {
    Failure(error) => print("{error.status ?? 0} {error}")
    _ => print("stored with a wrong key")
}
print(Bucket.from_environment(prefix = "NOT_SET_") ? "found" : "none")
"#,
    );
    let mut command = Command::new(work.join("live"));
    command.current_dir(&work);
    bucket_environment(&mut command, &endpoint);
    let output = command.output().unwrap();
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{printed}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        printed,
        "Hello, bucket text/plain\n\
         unchanged\n\
         Hello, bucket\n\
         404 notes/hello world.txt: no such file in the bucket\n\
         403 x.txt: the bucket refused the keys (403)\n\
         none\n"
    );
    assert_eq!(std::fs::read(work.join("back.bin")).unwrap(), bytes);
    let store = store.lock().unwrap();
    assert_eq!(store.objects["files/blob.bin"].1, bytes);
    assert_eq!(
        store.objects["files/blob.bin"].0,
        "application/octet-stream"
    );
    assert!(
        store
            .log
            .contains(&format!("PUT /{BUCKET}/notes/hello%20world.txt signed")),
        "{:?}",
        store.log
    );
    // Only the request made with the wrong key was refused.
    let refused: Vec<&String> = store
        .log
        .iter()
        .filter(|line| line.ends_with("BAD"))
        .collect();
    assert_eq!(refused, [&format!("PUT /{BUCKET}/x.txt BAD")]);
    drop(store);
    let _ = std::fs::remove_dir_all(&work);
}

// ----- A server keeping its uploads in the bucket ---------------------------------

const SERVER: &str = r#"from server import Server, Form, Image
from storage import Bucket, Folder

app = Server(
    media = Bucket.from_environment(prefix = "TEST_") ?? Folder("media"),
    cache_control = Map("/media" -> "public, max-age=86400"),
)

class Post {
    photo: Image
}

@app.post("/posts")
fun post(form: Form<Post>) -> String {
    match form.photo.store("photos") {
        Failure(error) => "failed: {error.message}"
        stored => stored
    }
}

app.serve(port = 0)!
"#;

struct Served {
    child: Child,
    port: u16,
    work: PathBuf,
}

impl Served {
    fn start(endpoint: &str) -> Served {
        let work = work_folder("server");
        build(&work, SERVER);
        let mut command = Command::new(work.join("live"));
        command
            .current_dir(&work)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        bucket_environment(&mut command, endpoint);
        let mut child = command.spawn().expect("the server starts");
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

    fn request(
        &self,
        method: &str,
        path: &str,
        headers: &str,
        body: &[u8],
    ) -> (u16, String, Vec<u8>) {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(&request).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        let split = answer
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or(answer.len());
        let head = String::from_utf8_lossy(&answer[..split]).to_lowercase();
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (
            status,
            head,
            answer.get(split + 4..).unwrap_or_default().to_vec(),
        )
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

#[test]
fn uploads_go_to_the_bucket_and_are_served_from_it() {
    let (endpoint, store) = serve_bucket();
    let served = Served::start(&endpoint);
    let mut picture = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    picture.extend_from_slice(&64u32.to_be_bytes());
    picture.extend_from_slice(&48u32.to_be_bytes());
    picture.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0x80, 0xC3]);
    let mut body = b"--EDGE\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"me.png\"\r\nContent-Type: image/png\r\n\r\n".to_vec();
    body.extend_from_slice(&picture);
    body.extend_from_slice(b"\r\n--EDGE--\r\n");
    let (status, _, answer) = served.request(
        "POST",
        "/posts",
        "Content-Type: multipart/form-data; boundary=EDGE\r\n",
        &body,
    );
    let stored = String::from_utf8_lossy(&answer).into_owned();
    assert_eq!(status, 201, "{stored}");
    assert!(
        stored.starts_with("photos/") && stored.ends_with(".png"),
        "{stored}"
    );

    // The bucket holds it under the same path a media folder would, with its
    // type; nothing was written to the server's disk.
    {
        let store = store.lock().unwrap();
        let (kind, bytes) = &store.objects[&stored];
        assert_eq!(kind, "image/png");
        assert_eq!(bytes, &picture);
        assert_eq!(store.kept[&stored], "public, max-age=86400");
    }
    assert!(!served.work.join("media").exists());

    // `/media/<path>` answers it from the bucket, through the server.
    let (status, head, bytes) = served.request("GET", &format!("/media/{stored}"), "", b"");
    assert_eq!(status, 200, "{head}");
    assert_eq!(bytes, picture);
    assert!(head.contains("content-type: image/png"), "{head}");
    assert!(
        head.contains("cache-control: public, max-age=86400"),
        "{head}"
    );
    assert!(head.contains("x-content-type-options: nosniff"), "{head}");
    let etag = head
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .expect("an etag")
        .to_string();

    // A client holding that version gets a 304.
    let (status, _, bytes) = served.request(
        "GET",
        &format!("/media/{stored}"),
        &format!("If-None-Match: {etag}\r\n"),
        b"",
    );
    assert_eq!(status, 304);
    assert!(bytes.is_empty());

    // Missing files and paths leaving the folder are 404s.
    assert_eq!(
        served.request("GET", "/media/photos/none.png", "", b"").0,
        404
    );
    assert_eq!(served.request("GET", "/media/photos/../x", "", b"").0, 404);

    // A file copied into the bucket from a media folder is served the same.
    store.lock().unwrap().objects.insert(
        "old/a b.txt".into(),
        ("text/plain".into(), b"moved".to_vec()),
    );
    let (status, _, bytes) = served.request("GET", "/media/old/a%20b.txt", "", b"");
    assert_eq!((status, bytes.as_slice()), (200, &b"moved"[..]));

    let log = store.lock().unwrap().log.clone();
    assert!(log.iter().all(|line| line.ends_with("signed")), "{log:?}");
}
