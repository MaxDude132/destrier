//! Tests of the `push` module over a real network, against stand-ins for
//! Apple's push service and Firebase Cloud Messaging served by the test.
//! The keys are made by the `openssl` command, which also checks the
//! signatures of the tokens the module sends; without it the test is
//! skipped.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const PROGRAM: &str = r#"from push import Pusher, Apple, PushServers, Notification, SendError, google_account
from files import read_file
from system import environment

fun text(path: String) -> String {
    match read_file(path) {
        Failure(error) => panic("{error}")
        found => found
    }
}

base = "http://127.0.0.1:{environment("PUSH_PORT") ?? "1"}"
google = match google_account(text("account.json")) {
    Failure(error) => panic(error.message)
    found => found
}
pusher = Pusher(
    apple = Apple("TEAM123456", "KEY1234567", text("AuthKey.p8"), "org.example.app"),
    google = google,
    servers = PushServers(
        apple = "{base}/apple",
        apple_development = "{base}/sandbox",
        google = "{base}/google",
        google_token = "{base}/token",
    ),
)

fun show(sent: Unit ! SendError) {
    match sent {
        Failure(error) => print("failed: {error.message} ({error.status ?? 0}, gone {error.gone})")
        _ => print("sent")
    }
}

show(pusher.send("apple:production:a1b2", Notification(title = "Ann", body = "See you at 8", badge = 2, data = Map("room" -> "7"))))
show(pusher.send("apple:development:c3d4", Notification(data = Map("sync" -> "1"))))
show(pusher.send("apple:production:gone", Notification(title = "Hi", group = "chat")))
show(pusher.send("google:tok-1", Notification(title = "Ann", body = "See you at 8", data = Map("room" -> "7"))))
show(pusher.send("google:tok-2", Notification(data = Map("sync" -> "1"))))
show(pusher.send("google:gone", Notification(title = "Hi")))
show(pusher.send("elsewhere", Notification(title = "Hi")))
show(Pusher().send("apple:production:a1b2", Notification(title = "Hi")))
match google_account("\{\"project_id\": \"p\"}") {
    Failure(error) => print("account: {error.message}")
    _ => print("account read")
}
"#;

const OUTPUT: &str = "sent
sent
failed: Apple: Unregistered (410, gone true)
sent
sent
failed: Google: Requested entity was not found. (404, gone true)
failed: not a push token (0, gone true)
failed: an Apple token, and no Apple key (0, gone false)
account: a service account's file has project_id, client_email and private_key
";

/// A request the stand-in got: its path, headers (names lowercase) and body.
#[derive(Clone, Debug)]
struct Received {
    path: String,
    headers: Vec<(String, String)>,
    body: String,
    bytes: Vec<u8>,
}

impl Received {
    fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or("")
    }
}

type Log = Arc<Mutex<Vec<Received>>>;

fn serve() -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log: Log = Arc::default();
    let shared = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let shared = shared.clone();
            std::thread::spawn(move || answer(stream, &shared));
        }
    });
    (port, log)
}

fn answer(mut stream: TcpStream, log: &Log) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let path = first.split(' ').nth(1).unwrap_or("").to_string();
        let mut headers = Vec::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            let name = name.to_lowercase();
            if name == "content-length" {
                length = value.trim().parse().unwrap();
            }
            headers.push((name, value.trim().to_string()));
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let bytes = body;
        let body = String::from_utf8_lossy(&bytes).into_owned();
        let (status, reply) = if path == "/token" {
            (
                200,
                r#"{"access_token":"ya29.stand-in","expires_in":3599,"token_type":"Bearer"}"#,
            )
        } else if path.ends_with("/gone") {
            (410, r#"{"reason":"Unregistered"}"#)
        } else if path.starts_with("/google") && body.contains("\"gone\"") {
            (
                404,
                r#"{"error":{"code":404,"message":"Requested entity was not found.","status":"NOT_FOUND","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}"#,
            )
        } else if path.starts_with("/google") {
            (200, r#"{"name":"projects/p-1/messages/1"}"#)
        } else {
            (200, "")
        };
        log.lock().unwrap().push(Received {
            path,
            headers,
            body,
            bytes,
        });
        let response = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{reply}",
            reply.len()
        );
        if stream.write_all(response.as_bytes()).is_err() {
            return;
        }
    }
}

fn openssl(arguments: &[&str], work: &Path) -> Option<Vec<u8>> {
    let output = Command::new("openssl")
        .args(arguments)
        .current_dir(work)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn unbase64url(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for byte in text.bytes() {
        let value = ALPHABET.iter().position(|&found| found == byte).unwrap() as u32;
        bits = bits << 6 | value;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

/// A DER INTEGER of a big-endian unsigned number.
fn der_integer(bytes: &[u8]) -> Vec<u8> {
    let mut number: Vec<u8> = bytes
        .iter()
        .copied()
        .skip_while(|&byte| byte == 0)
        .collect();
    if number.first().is_none_or(|&byte| byte >= 0x80) {
        number.insert(0, 0);
    }
    let mut out = vec![2, number.len() as u8];
    out.extend(number);
    out
}

/// Checks a JSON Web Token's signature with the public key in `public`,
/// and gives its header and claims.
fn check_token(token: &str, public: &Path, ecdsa: bool, work: &Path) -> (String, String) {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3, "a JSON Web Token: {token}");
    let mut signature = unbase64url(parts[2]);
    if ecdsa {
        // JOSE gives r and s side by side; openssl takes them as DER.
        assert_eq!(signature.len(), 64, "ES256 signs with 64 bytes");
        let mut both = der_integer(&signature[..32]);
        both.extend(der_integer(&signature[32..]));
        signature = vec![0x30, both.len() as u8];
        signature.extend(both);
    }
    std::fs::write(
        work.join("signed.txt"),
        format!("{}.{}", parts[0], parts[1]),
    )
    .unwrap();
    std::fs::write(work.join("signature.bin"), signature).unwrap();
    let public = public.to_str().unwrap();
    let checked = openssl(
        &[
            "dgst",
            "-sha256",
            "-verify",
            public,
            "-signature",
            "signature.bin",
            "signed.txt",
        ],
        work,
    );
    assert!(checked.is_some(), "the signature of {token} is right");
    (
        String::from_utf8(unbase64url(parts[0])).unwrap(),
        String::from_utf8(unbase64url(parts[1])).unwrap(),
    )
}

fn json_text(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[test]
fn notifications_go_to_apple_and_google() {
    let work: PathBuf = std::env::temp_dir().join(format!("destrier-push-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let made = openssl(
        &[
            "genpkey",
            "-algorithm",
            "EC",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-out",
            "AuthKey.p8",
        ],
        &work,
    )
    .and_then(|_| {
        openssl(
            &[
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
                "google.pem",
            ],
            &work,
        )
    })
    .and_then(|_| {
        openssl(
            &["pkey", "-in", "AuthKey.p8", "-pubout", "-out", "apple.pub"],
            &work,
        )
    })
    .and_then(|_| {
        openssl(
            &["pkey", "-in", "google.pem", "-pubout", "-out", "google.pub"],
            &work,
        )
    });
    if made.is_none() {
        eprintln!("skipped: no openssl command to make keys with");
        return;
    }
    let google_key = std::fs::read_to_string(work.join("google.pem")).unwrap();
    std::fs::write(
        work.join("account.json"),
        format!(
            "{{\"type\": \"service_account\", \"project_id\": \"p-1\", \"client_email\": \"pusher@p-1.iam.gserviceaccount.com\", \"private_key\": {}}}",
            json_text(&google_key)
        ),
    )
    .unwrap();
    std::fs::write(work.join("send.dst"), PROGRAM).unwrap();
    let (port, log) = serve();
    let ran = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["run", "send.dst"])
        .env("PUSH_PORT", port.to_string())
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        OUTPUT,
        "errors:\n{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(ran.status.success());
    let received = log.lock().unwrap().clone();
    let paths: Vec<&str> = received.iter().map(|each| each.path.as_str()).collect();
    // One access token for every message to Google, one provider token for
    // every message to Apple.
    assert_eq!(
        paths,
        [
            "/apple/3/device/a1b2",
            "/sandbox/3/device/c3d4",
            "/apple/3/device/gone",
            "/token",
            "/google/v1/projects/p-1/messages:send",
            "/google/v1/projects/p-1/messages:send",
            "/google/v1/projects/p-1/messages:send",
        ]
    );
    let alert = &received[0];
    let bearer = alert
        .header("authorization")
        .strip_prefix("bearer ")
        .unwrap();
    let (header, claims) = check_token(bearer, &work.join("apple.pub"), true, &work);
    assert_eq!(header, r#"{"alg":"ES256","kid":"KEY1234567"}"#);
    assert!(
        claims.starts_with(r#"{"iss":"TEAM123456","iat":"#),
        "{claims}"
    );
    assert_eq!(
        received[1].header("authorization"),
        alert.header("authorization")
    );
    assert_eq!(alert.header("apns-topic"), "org.example.app");
    assert_eq!(alert.header("apns-push-type"), "alert");
    assert_eq!(alert.header("apns-priority"), "10");
    assert_eq!(
        alert.body,
        r#"{"aps":{"alert":{"title":"Ann","body":"See you at 8"},"badge":2,"sound":"default"},"room":"7"}"#
    );
    assert_eq!(received[1].header("apns-push-type"), "background");
    assert_eq!(received[1].header("apns-priority"), "5");
    assert_eq!(
        received[1].body,
        r#"{"aps":{"content-available":1},"sync":"1"}"#
    );
    assert_eq!(received[2].header("apns-collapse-id"), "chat");

    let token = &received[3];
    assert_eq!(
        token.header("content-type"),
        "application/x-www-form-urlencoded"
    );
    let assertion = token
        .body
        .strip_prefix("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=")
        .unwrap();
    let (header, claims) = check_token(assertion, &work.join("google.pub"), false, &work);
    assert_eq!(header, r#"{"alg":"RS256","typ":"JWT"}"#);
    let aud = format!("\"aud\":\"http://127.0.0.1:{port}/token\"");
    assert!(
        claims.starts_with(r#"{"iss":"pusher@p-1.iam.gserviceaccount.com","scope":"https://www.googleapis.com/auth/firebase.messaging","#)
            && claims.contains(&aud),
        "{claims}"
    );
    for message in &received[4..] {
        assert_eq!(message.header("authorization"), "Bearer ya29.stand-in");
    }
    assert_eq!(
        received[4].body,
        r#"{"message":{"token":"tok-1","data":{"destrier_body":"See you at 8","destrier_title":"Ann","room":"7"},"android":{"priority":"high"}}}"#
    );
    assert_eq!(
        received[5].body,
        r#"{"message":{"token":"tok-2","data":{"sync":"1"},"android":{"priority":"normal"}}}"#
    );
    let _ = std::fs::remove_dir_all(&work);
}

const WEB_PROGRAM: &str = r#"from push import Pusher, Web, PushServers, Notification, SendError, web_keys
from system import arguments, environment

keys = web_keys()
print(keys.first)
base = "http://127.0.0.1:{environment("PUSH_PORT") ?? "1"}"
pusher = Pusher(
    web = Web(keys.first, keys.second, "mailto:ann@example.com"),
    servers = PushServers(web = [base, "push.example.com"]),
)
browser = arguments().first() ?? ""

fun show(sent: Unit ! SendError) {
    match sent {
        Failure(error) => print("failed: {error.message} ({error.status ?? 0}, gone {error.gone})")
        _ => print("sent")
    }
}

hello = Notification(title = "Ann", body = "See you at 8 ☕", data = Map("room" -> "7"), badge = 2, group = "chat")
show(pusher.send("web:{browser}:{base}/send/1", hello))
show(pusher.send("web:{browser}:{base}/gone", hello))
show(pusher.send("web:{browser}:https://elsewhere.example.org/1", hello))
show(pusher.send("web:{browser}:https://push.example.com.evil.org/1", hello))
show(pusher.send("web:{browser}:https://a@push.example.com/1", hello))
show(pusher.send("web:AAAA:BBBB:{base}/send/1", hello))
show(pusher.send("web:{browser}:{base}/send/1", Notification(body = "x".repeat(4000))))
show(Pusher().send("web:{browser}:{base}/send/1", hello))
"#;

/// Makes a browser's keys, or opens what was sent to it: the other end of
/// RFC 8291 and 8292, with Node's own cryptography.
const BROWSER: &str = r#"
const crypto = require("crypto");
const fs = require("fs");
if (process.argv[2] === "keys") {
  const one = crypto.createECDH("prime256v1");
  one.generateKeys();
  const secret = crypto.randomBytes(16);
  fs.writeFileSync("browser.json", JSON.stringify({ private: one.getPrivateKey("hex"), secret: secret.toString("hex") }));
  console.log(`${one.getPublicKey("base64url")}:${secret.toString("base64url")}`);
} else {
  const kept = JSON.parse(fs.readFileSync("browser.json"));
  const one = crypto.createECDH("prime256v1");
  one.setPrivateKey(Buffer.from(kept.private, "hex"));
  const body = fs.readFileSync("body");
  const [salt, theirs] = [body.subarray(0, 16), body.subarray(21, 86)];
  const hkdf = (salt, key, info, size) => Buffer.from(crypto.hkdfSync("sha256", key, salt, info, size));
  const info = Buffer.concat([Buffer.from("WebPush: info\0"), one.getPublicKey(), theirs]);
  const key = hkdf(Buffer.from(kept.secret, "hex"), one.computeSecret(theirs), info, 32);
  const opener = crypto.createDecipheriv("aes-128-gcm",
    hkdf(salt, key, "Content-Encoding: aes128gcm\0", 16), hkdf(salt, key, "Content-Encoding: nonce\0", 12));
  opener.setAuthTag(body.subarray(-16));
  const text = Buffer.concat([opener.update(body.subarray(86, -16)), opener.final()]);
  if (text.at(-1) !== 2) throw new Error("not the last record");
  console.log(text.subarray(0, -1).toString());
  const [, token, used] = /^vapid t=(.*), k=(.*)$/.exec(process.argv[3]);
  const point = Buffer.from(used, "base64url");
  const server = crypto.createPublicKey({ format: "jwk", key: { kty: "EC", crv: "P-256",
    x: point.subarray(1, 33).toString("base64url"), y: point.subarray(33).toString("base64url") } });
  const [header, claims, signature] = token.split(".");
  const right = crypto.verify("sha256", `${header}.${claims}`, { key: server, dsaEncoding: "ieee-p1363" }, Buffer.from(signature, "base64url"));
  const said = JSON.parse(Buffer.from(claims, "base64url"));
  console.log(right, used, said.aud, said.sub, said.exp - Date.now() / 1000 > 3600);
}
"#;

#[test]
fn notifications_go_to_browsers() {
    let work: PathBuf =
        std::env::temp_dir().join(format!("destrier-web-push-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("browser.cjs"), BROWSER).unwrap();
    let node = |arguments: &[&str]| {
        let output = Command::new("node")
            .arg("browser.cjs")
            .args(arguments)
            .current_dir(&work)
            .output()
            .ok()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Some(String::from_utf8(output.stdout).unwrap())
    };
    let Some(keys) = node(&["keys"]) else {
        eprintln!("skipped: no node here");
        return;
    };
    std::fs::write(work.join("web.dst"), WEB_PROGRAM).unwrap();
    let (port, log) = serve();
    let ran = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["run", "web.dst", keys.trim()])
        .current_dir(&work)
        .env("PUSH_PORT", port.to_string())
        .env("DESTRIER_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&ran.stdout).replace("\r\n", "\n");
    let (public, shown) = output.split_once('\n').unwrap_or_default();
    assert_eq!(
        shown,
        "sent
failed: the browser's push service: 410 X (410, gone true)
failed: not the address of a browser's push service (0, gone true)
failed: not the address of a browser's push service (0, gone true)
failed: not the address of a browser's push service (0, gone true)
failed: not a push token: not a browser's keys (0, gone true)
failed: a notification to a page holds 3993 bytes at most (0, gone false)
failed: a page's token, and no web keys (0, gone false)
",
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let log = log.lock().unwrap();
    let sent = &log[0];
    assert_eq!(sent.path, "/send/1");
    assert_eq!(sent.header("content-encoding"), "aes128gcm");
    assert_eq!(sent.header("ttl"), "2419200");
    std::fs::write(work.join("body"), &sent.bytes).unwrap();
    let opened = node(&["open", sent.header("authorization")]).unwrap();
    assert_eq!(
        opened,
        format!(
            "{{\"title\":\"Ann\",\"body\":\"See you at 8 \u{2615}\",\"data\":{{\"room\":\"7\"}},\
             \"sound\":true,\"badge\":2,\"group\":\"chat\"}}\n\
             true {public} http://127.0.0.1:{port} mailto:ann@example.com true\n"
        )
    );
    let _ = std::fs::remove_dir_all(&work);
}
