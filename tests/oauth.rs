//! Tests of the `oauth` module over a real network, against a fake provider
//! served by the test: an OpenID Connect one with its endpoints given, one
//! found through its discovery document, and one shaped like GitHub. The
//! test plays the browser: it follows the redirect to the provider by
//! hand, approves, and comes back to the app's callback.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PROGRAM: &str = r#"from server import Server, SignIn, SignedIn, sessions
from oauth import oauth, oidc, Provider, OAuthUser
from system import environment

app = Server(middleware = [
    sessions("a secret of at least thirty-two characters"),
    oauth(
        [
            Provider(
                "fake",
                "client-1",
                "shh",
                ["openid", "email"],
                authorize_url = "http://127.0.0.1:{environment("FAKE_PORT") ?? "1"}/authorize",
                token_url = "http://127.0.0.1:{environment("FAKE_PORT") ?? "1"}/token",
                issuer = "https://fake.example",
                parameters = Map("prompt" -> "select_account"),
            ),
            oidc("found", "http://127.0.0.1:{environment("FAKE_PORT") ?? "1"}"),
            Provider(
                "hub",
                "client-1",
                "shh",
                ["read:user", "user:email"],
                kind = "github",
                authorize_url = "http://127.0.0.1:{environment("FAKE_PORT") ?? "1"}/authorize",
                token_url = "http://127.0.0.1:{environment("FAKE_PORT") ?? "1"}/token",
                issuer = "http://127.0.0.1:{environment("FAKE_PORT") ?? "1"}",
            ),
        ],
        "a secret of at least thirty-two characters",
        failed = "/sign-in",
    ),
])

@app.get("/oauth/{provider}/callback")
fun signed_in(provider: String, who: OAuthUser) -> SignIn<String> {
    SignIn("{provider}|{who.provider}|{who.subject}|{who.email ?? "-"}|{who.email_verified}|{who.name ?? "-"}", redirect = who.next)
}

@app.get("/me")
fun me(user: SignedIn<String>) -> String {
    user
}

// Elsewhere, no one signed in with a provider.
@app.get("/elsewhere")
fun elsewhere(who: OAuthUser) -> String {
    who.subject
}

app.serve(port = 0)!
"#;

// ----- The fake provider ------------------------------------------------------

/// What the browser was sent to the provider with, by the code the
/// provider then gives back.
#[derive(Clone, Default)]
struct Approval {
    challenge: String,
    nonce: String,
    redirect_uri: String,
    /// Claims to change in the ID token, to test the app's checks.
    nonce_override: Option<String>,
    audience: Option<String>,
}

type Approvals = Arc<Mutex<HashMap<String, Approval>>>;

fn serve_provider() -> (u16, Approvals) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let approvals: Approvals = Arc::default();
    let shared = approvals.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let shared = shared.clone();
            std::thread::spawn(move || provider_answer(stream, port, &shared));
        }
    });
    (port, approvals)
}

fn provider_answer(mut stream: TcpStream, port: u16, approvals: &Approvals) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut length = 0;
    let mut authorization = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let lower = line.to_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if lower.starts_with("authorization:") {
            authorization = line["authorization:".len()..].trim().to_string();
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).unwrap();
    let body = String::from_utf8(body).unwrap();
    let target = first.split(' ').nth(1).unwrap_or("/").to_string();
    let issuer = format!("http://127.0.0.1:{port}");
    let (status, answer) = match target.as_str() {
        "/.well-known/openid-configuration" => (
            200,
            format!(
                "{{\"issuer\":\"{issuer}\",\"authorization_endpoint\":\"{issuer}/authorize\",\"token_endpoint\":\"{issuer}/token\"}}"
            ),
        ),
        "/token" => token(&form(&body), approvals),
        "/user" if authorization == "Bearer hub-access" => (
            200,
            "{\"id\":4242,\"login\":\"octo\",\"name\":null,\"avatar_url\":\"https://avatars/octo\",\"email\":null}".to_string(),
        ),
        "/user/emails" if authorization == "Bearer hub-access" => (
            200,
            "[{\"email\":\"old@example.com\",\"primary\":false,\"verified\":true},{\"email\":\"octo@example.com\",\"primary\":true,\"verified\":true}]".to_string(),
        ),
        _ => (404, "{\"message\":\"not found\"}".to_string()),
    };
    let reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = stream.write_all(reply.as_bytes());
}

/// The token endpoint: checks the client, the redirect URI and the PKCE
/// verifier against what the browser was sent with.
fn token(given: &HashMap<String, String>, approvals: &Approvals) -> (u16, String) {
    let field = |name: &str| given.get(name).cloned().unwrap_or_default();
    let refused = |error: &str| (400, format!("{{\"error\":\"{error}\"}}"));
    if field("grant_type") != "authorization_code"
        || field("client_id") != "client-1"
        || field("client_secret") != "shh"
    {
        return refused("invalid_client");
    }
    let Some(approval) = approvals.lock().unwrap().remove(&field("code")) else {
        return refused("invalid_grant");
    };
    if approval.redirect_uri != field("redirect_uri")
        || base64url(&sha256(field("code_verifier").as_bytes())) != approval.challenge
    {
        return refused("invalid_grant");
    }
    if field("code") == "hub-code" {
        return (
            200,
            "{\"access_token\":\"hub-access\",\"token_type\":\"bearer\",\"scope\":\"read:user,user:email\"}".to_string(),
        );
    }
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 300;
    let claims = format!(
        "{{\"iss\":\"{}\",\"aud\":\"{}\",\"sub\":\"u-42\",\"exp\":{expires},\"nonce\":\"{}\",\"email\":\"ada@example.com\",\"email_verified\":true,\"name\":\"Ada\"}}",
        approval_issuer(&field("code")),
        approval.audience.clone().unwrap_or("client-1".to_string()),
        approval
            .nonce_override
            .clone()
            .unwrap_or(approval.nonce.clone()),
    );
    let id_token = format!(
        "{}.{}.not-checked",
        base64url(b"{\"alg\":\"RS256\"}"),
        base64url(claims.as_bytes())
    );
    (
        200,
        format!("{{\"access_token\":\"a\",\"token_type\":\"Bearer\",\"id_token\":\"{id_token}\"}}"),
    )
}

/// The issuer the ID token names: the discovered provider's own address
/// (kept by the test in `ISSUER`), or the fake one's.
fn approval_issuer(code: &str) -> String {
    if code.starts_with("found") {
        ISSUER.lock().unwrap().clone()
    } else {
        "https://fake.example".to_string()
    }
}

static ISSUER: Mutex<String> = Mutex::new(String::new());

fn form(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (decode(name), decode(value))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                out.push(u8::from_str_radix(&text[index + 1..index + 3], 16).unwrap());
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let group = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for position in 0..chunk.len() + 1 {
            out.push(ALPHABET[(group >> (18 - 6 * position) & 63) as usize] as char);
        }
    }
    out
}

/// SHA-256 (FIPS 180-4), to check PKCE challenges.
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
        for index in 0..16 {
            w[index] = u32::from_be_bytes(block[index * 4..index * 4 + 4].try_into().unwrap());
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

// ----- The app ------------------------------------------------------------------

struct Served {
    child: Child,
    port: u16,
    work: PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

impl Served {
    fn start(provider_port: u16) -> Served {
        let work = std::env::temp_dir().join(format!("destrier-oauth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("app.dst"), PROGRAM).unwrap();
        let built = Command::new(env!("CARGO_BIN_EXE_dst"))
            .arg("build")
            .arg("app.dst")
            .current_dir(&work)
            .output()
            .expect("the dst binary runs");
        assert!(
            built.status.success(),
            "app.dst does not compile:\n{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let mut child = Command::new(work.join("app"))
            .current_dir(&work)
            .env("DESTRIER_CHECK_LEAKS", "1")
            .env("FAKE_PORT", provider_port.to_string())
            .env("FOUND_CLIENT_ID", "client-1")
            .env("FOUND_CLIENT_SECRET", "shh")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the app starts");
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
        let first: String = lines
            .recv_timeout(Duration::from_secs(20))
            .expect("the app says where it listens");
        let port = first
            .rsplit(':')
            .next()
            .and_then(|rest| rest.split(' ').next())
            .and_then(|port| port.parse().ok())
            .unwrap_or_else(|| panic!("no port in `{first}`"));
        Served { child, port, work }
    }

    /// A GET with extra header lines; the answer's status, headers (names
    /// in small letters, values as sent) and body.
    fn get(&self, target: &str, headers: &str) -> Answer {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{headers}Connection: close\r\n\r\n",
            self.port
        )
        .unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|status| status.parse().ok())
            .unwrap_or_else(|| panic!("not an HTTP answer: {text:?}"));
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_lowercase(), value.trim().to_string()))
            .collect();
        Answer {
            status,
            headers,
            body: body.to_string(),
        }
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, value)| value.as_str())
    }

    /// The `name=value` of a cookie the answer sets.
    fn cookie(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .filter(|(found, _)| found == "set-cookie")
            .map(|(_, value)| value.split(';').next().unwrap_or("").to_string())
            .find(|pair| pair.starts_with(&format!("{name}=")))
    }
}

/// The query of a URL, decoded.
fn query(url: &str) -> HashMap<String, String> {
    form(url.split_once('?').map(|(_, query)| query).unwrap_or(""))
}

/// Starts signing in at `start`; gives the provider's sign-in URL's values
/// and the cookie carrying the sign-in, after checking the redirect.
fn begin(served: &Served, start: &str, provider: &str) -> (HashMap<String, String>, String) {
    let answer = served.get(start, "");
    assert_eq!(answer.status, 303, "{}", answer.body);
    let location = answer.header("location").expect("a location");
    let values = query(location);
    let cookie = answer
        .cookie(&format!("oauth_{provider}"))
        .expect("a sign-in cookie");
    (values, cookie)
}

fn approve(approvals: &Approvals, code: &str, values: &HashMap<String, String>, change: Approval) {
    approvals.lock().unwrap().insert(
        code.to_string(),
        Approval {
            challenge: values["code_challenge"].clone(),
            nonce: values.get("nonce").cloned().unwrap_or_default(),
            redirect_uri: values["redirect_uri"].clone(),
            ..change
        },
    );
}

#[test]
fn signing_in_with_providers() {
    let (provider_port, approvals) = serve_provider();
    *ISSUER.lock().unwrap() = format!("http://127.0.0.1:{provider_port}");
    let served = Served::start(provider_port);

    // ----- An OpenID Connect provider with its endpoints given.
    let (values, cookie) = begin(&served, "/oauth/fake?next=/inbox", "fake");
    assert_eq!(values["response_type"], "code");
    assert_eq!(values["client_id"], "client-1");
    assert_eq!(values["scope"], "openid email");
    assert_eq!(values["code_challenge_method"], "S256");
    assert_eq!(values["prompt"], "select_account");
    let callback = format!("http://127.0.0.1:{}/oauth/fake/callback", served.port);
    assert_eq!(values["redirect_uri"], callback);
    approve(&approvals, "c1", &values, Approval::default());
    let state = &values["state"];
    let done = served.get(
        &format!("/oauth/fake/callback?code=c1&state={state}"),
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(done.status, 303, "{}", done.body);
    assert_eq!(done.header("location"), Some("/inbox"));
    // The sign-in cookie is cleared, the session's set.
    assert_eq!(done.cookie("oauth_fake").as_deref(), Some("oauth_fake="));
    let session = done.cookie("session").expect("a session");
    let me = served.get("/me", &format!("Cookie: {session}\r\n"));
    assert_eq!(
        (me.status, me.body.as_str()),
        (200, "fake|fake|u-42|ada@example.com|true|Ada")
    );

    // A code can be traded once: coming back again fails, and the browser
    // goes to the `failed` page.
    let again = served.get(
        &format!("/oauth/fake/callback?code=c1&state={state}"),
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(again.status, 303);
    assert_eq!(
        again.header("location"),
        Some("/sign-in?error=invalid_grant")
    );

    // ----- What is refused.
    let (values, cookie) = begin(&served, "/oauth/fake?next=https://evil.example/", "fake");
    let state = values["state"].clone();
    // Other ways browsers read another site's address.
    for (index, next) in ["//evil.example", "/%5Cevil.example", "/%09/evil.example"]
        .into_iter()
        .enumerate()
    {
        let (values, cookie) = begin(&served, &format!("/oauth/fake?next={next}"), "fake");
        let code = format!("next{index}");
        approve(&approvals, &code, &values, Approval::default());
        let back = served.get(
            &format!("/oauth/fake/callback?code={code}&state={}", values["state"]),
            &format!("Cookie: {cookie}\r\n"),
        );
        assert_eq!(back.header("location"), Some("/"), "{next}");
    }
    // A wrong state.
    approve(&approvals, "c2", &values, Approval::default());
    let wrong = served.get(
        "/oauth/fake/callback?code=c2&state=other",
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(wrong.header("location"), Some("/sign-in?error=state"));
    // No cookie: the sign-in was not started in this browser.
    let lost = served.get(&format!("/oauth/fake/callback?code=c2&state={state}"), "");
    assert_eq!(lost.header("location"), Some("/sign-in?error=expired"));
    // The user said no.
    let denied = served.get(
        "/oauth/fake/callback?error=access_denied",
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(
        denied.header("location"),
        Some("/sign-in?error=access_denied")
    );
    // A token for another sign-in (its nonce), or another app.
    approve(
        &approvals,
        "c3",
        &values,
        Approval {
            nonce_override: Some("replayed".to_string()),
            ..Approval::default()
        },
    );
    let replayed = served.get(
        &format!("/oauth/fake/callback?code=c3&state={state}"),
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(replayed.header("location"), Some("/sign-in?error=token"));
    approve(
        &approvals,
        "c4",
        &values,
        Approval {
            audience: Some("client-2".to_string()),
            ..Approval::default()
        },
    );
    let other_app = served.get(
        &format!("/oauth/fake/callback?code=c4&state={state}"),
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(other_app.header("location"), Some("/sign-in?error=token"));
    // `next` to another site is dropped.
    approve(&approvals, "c5", &values, Approval::default());
    let home = served.get(
        &format!("/oauth/fake/callback?code=c5&state={state}"),
        &format!("Cookie: {cookie}\r\n"),
    );
    assert_eq!(home.header("location"), Some("/"), "{}", home.body);

    // ----- A provider found through its discovery document.
    let (values, cookie) = begin(&served, "/oauth/found", "found");
    approve(&approvals, "found-1", &values, Approval::default());
    let done = served.get(
        &format!(
            "/oauth/found/callback?code=found-1&state={}",
            values["state"]
        ),
        &format!("Cookie: {cookie}\r\n"),
    );
    let session = done.cookie("session").expect("a session");
    let me = served.get("/me", &format!("Cookie: {session}\r\n"));
    assert_eq!(me.body, "found|found|u-42|ada@example.com|true|Ada");

    // ----- GitHub's way: the user from its API.
    let (values, cookie) = begin(&served, "/oauth/hub", "hub");
    assert!(!values.contains_key("nonce"));
    approve(&approvals, "hub-code", &values, Approval::default());
    let done = served.get(
        &format!(
            "/oauth/hub/callback?code=hub-code&state={}",
            values["state"]
        ),
        &format!("Cookie: {cookie}\r\n"),
    );
    let session = done.cookie("session").expect("a session");
    let me = served.get("/me", &format!("Cookie: {session}\r\n"));
    assert_eq!(me.body, "hub|hub|4242|octo@example.com|true|octo");

    // ----- Elsewhere, `OAuthUser` is a 400; unknown providers are the
    // app's own paths.
    let elsewhere = served.get("/elsewhere", "");
    assert_eq!(elsewhere.status, 400, "{}", elsewhere.body);
    assert_eq!(served.get("/oauth/nobody", "").status, 404);
}
