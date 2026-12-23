//! Tests of upload validation over a real network, with real file bytes:
//! kinds read from content, image sizes, the server's limits, `only` and
//! `limit` in `validate`, storing in the media folder and serving it.

mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const PROGRAM: &str = r#"from server import Server, Form, Upload, Image, Invalid, kilobytes
from http import Request
from storage import Folder

app = Server(upload_limit = kilobytes(64), image_pixels = 1000000, media = Folder("uploaded"))

class Post {
    title: String
    photo: Image

    fun validate() -> Post ! Invalid {
        self.photo.limit(min_width = 2, max_width = 1000)!
        self
    }
}

@app.post("/posts")
fun post(form: Form<Post>) -> String {
    stored = match form.photo.store("photos") {
        Failure(_) => panic("not stored")
        succeeded => succeeded
    }
    "{form.photo.kind} {form.photo.media_type} {form.photo.width}x{form.photo.height} {stored}"
}

class Document {
    file: Upload

    fun validate() -> Document ! Invalid {
        self.file.only(["pdf", "zip"])!.limit(max_size = kilobytes(1))!
        self
    }
}

@app.post("/documents")
fun document(form: Form<Document>) -> String {
    "{form.file.kind} {form.file.media_type} {form.file.safe_name()}"
}

class Gallery {
    pictures: List<Image>
    attachment: Upload?
}

@app.post("/gallery")
fun gallery(form: Form<Gallery>) -> String {
    fun describe(image: Image) -> String {
        "{image.kind} {image.width}x{image.height}"
    }
    attached = form.attachment? { form.attachment.kind } else { "none" }
    "{form.pictures.map(describe).join(", ")}; {attached}"
}

class Echo {
    a: String
    c: String
}

@app.post("/echo")
fun echo(form: Form<Echo>) -> String {
    "[{form.a}] [{form.c}]"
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
            std::env::temp_dir().join(format!("destrier-uploads-{name}-{}", std::process::id()));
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

    fn request(&self, method: &str, path: &str, headers: &str, body: &[u8]) -> Answer {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("the server accepts");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(&request).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        Answer::parse(answer)
    }

    /// Posts a multipart form: (field, file name or none, bytes) per part.
    fn form(&self, path: &str, parts: &[(&str, Option<&str>, &[u8])]) -> Answer {
        let mut body = Vec::new();
        for (name, file_name, bytes) in parts {
            body.extend_from_slice(b"--EDGE\r\n");
            match file_name {
                Some(file_name) => body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\nContent-Type: image/png\r\n\r\n"
                    )
                    .as_bytes(),
                ),
                None => body.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                ),
            }
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--EDGE--\r\n");
        self.request(
            "POST",
            path,
            "Content-Type: multipart/form-data; boundary=EDGE\r\n",
            &body,
        )
    }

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
    /// In small letters, for searching.
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn parse(bytes: Vec<u8>) -> Answer {
        let split = bytes
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or(bytes.len());
        let head = String::from_utf8_lossy(&bytes[..split]).to_lowercase();
        let body = bytes.get(split + 4..).unwrap_or_default().to_vec();
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or_else(|| panic!("not an HTTP answer: {head:?}"));
        Answer { status, head, body }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

fn jpeg(width: u16, height: u16) -> Vec<u8> {
    // SOI, an APP1 (Exif) segment to skip, then a progressive frame.
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x08];
    bytes.extend_from_slice(b"Exif\0\0");
    bytes.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x11, 0x08]);
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    bytes
}

fn webp_lossless(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
    let bits = (width - 1) | (height - 1) << 14;
    bytes.extend_from_slice(&bits.to_le_bytes());
    bytes
}

fn webp_extended(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
    bytes.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    bytes.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    bytes
}

fn avif(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf".to_vec();
    bytes.extend_from_slice(b"\0\0\0\x14ispe\0\0\0\0");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes
}

fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = b"GIF89a".to_vec();
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0, 0, 0]);
    bytes
}

#[test]
fn uploads_are_checked_by_their_bytes() {
    let served = Served::start("all");

    // An image is read from its bytes, whatever the client says, stored
    // under a random name with its own extension, and served back.
    let picture = png(640, 480);
    let posted = served.form(
        "/posts",
        &[
            ("title", None, b"Sunset"),
            ("photo", Some("../../etc/passwd.exe"), &picture),
        ],
    );
    assert_eq!(posted.status, 201, "{}", posted.text());
    let text = posted.text();
    let stored = text
        .strip_prefix("png image/png 640x480 photos/")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(stored.ends_with(".png"), "{stored}");
    assert!(
        stored[..stored.len() - 4]
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_".contains(character)),
        "{stored}"
    );
    let on_disk = served.work.join("uploaded/photos").join(stored);
    assert_eq!(std::fs::read(&on_disk).unwrap(), picture);
    let served_back = served.request("GET", &format!("/media/photos/{stored}"), "", b"");
    assert_eq!(served_back.status, 200);
    assert_eq!(served_back.body, picture);
    assert!(
        served_back.head.contains("content-type: image/png"),
        "{}",
        served_back.head
    );
    assert!(served_back.head.contains("x-content-type-options: nosniff"));

    // Every image kind, with its size.
    for (bytes, expected) in [
        (jpeg(800, 600), "jpeg image/jpeg 800x600"),
        (gif(16, 9), "gif image/gif 16x9"),
        (webp_lossless(300, 200), "webp image/webp 300x200"),
        (webp_extended(1000, 1000), "webp image/webp 1000x1000"),
        (avif(120, 90), "avif image/avif 120x90"),
    ] {
        let answer = served.form(
            "/posts",
            &[("title", None, b"t"), ("photo", Some("p.png"), &bytes)],
        );
        assert_eq!(answer.status, 201, "{expected}: {}", answer.text());
        assert!(answer.text().starts_with(expected), "{}", answer.text());
    }

    // What is not an image is a 422 for its field, whatever its name says.
    let html = b"<html><script>alert(1)</script></html>";
    let refused = served.form(
        "/posts",
        &[("title", None, b"t"), ("photo", Some("cat.png"), html)],
    );
    assert_eq!(refused.status, 422);
    assert_eq!(
        refused.text(),
        r#"{"detail":[{"location":"body","field":"photo","message":"expected an image (PNG, JPEG, GIF, WebP or AVIF), found txt"}]}"#
    );
    let svg = b"<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>";
    let refused = served.form(
        "/posts",
        &[("title", None, b"t"), ("photo", Some("cat.svg"), svg)],
    );
    assert!(refused.text().contains("found svg"), "{}", refused.text());

    // The server's limits: too many pixels, too many bytes. Both problems
    // of one form are listed, with the form's own problems.
    let bomb = png(20000, 20000);
    let refused = served.form("/posts", &[("photo", Some("big.png"), &bomb)]);
    assert_eq!(refused.status, 422);
    let text = refused.text();
    assert!(
        text.contains(
            r#""field":"photo","message":"the image is larger than 1000000 pixels (20000 × 20000)""#
        ),
        "{text}"
    );
    assert!(text.contains(r#""field":"title""#), "{text}");
    let mut heavy = png(10, 10);
    heavy.resize(70 * 1024, 0);
    let refused = served.form(
        "/posts",
        &[("title", None, b"t"), ("photo", Some("heavy.png"), &heavy)],
    );
    assert!(
        refused
            .text()
            .contains(r#""field":"photo","message":"the file is larger than 64 KB""#),
        "{}",
        refused.text()
    );

    // `limit` in `validate`.
    let refused = served.form(
        "/posts",
        &[
            ("title", None, b"t"),
            ("photo", Some("wide.gif"), &gif(1001, 1)),
        ],
    );
    assert_eq!(
        refused.text(),
        r#"{"detail":[{"location":"body","field":"photo","message":"the image must be at most 1000 pixels wide"}]}"#
    );

    // An `Upload` takes any kind; `only` narrows it; `safe_name` cleans the
    // client's name.
    let pdf = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n";
    let taken = served.form(
        "/documents",
        &[("file", Some("..\\\\..\\\\.hidden report (v2).pdf"), pdf)],
    );
    assert_eq!(taken.status, 201, "{}", taken.text());
    assert_eq!(taken.text(), "pdf application/pdf hidden_report__v2_.pdf");
    let taken = served.form("/documents", &[("file", Some("a.zip"), b"PK\x03\x04rest")]);
    assert_eq!(taken.text(), "zip application/zip a.zip");
    let refused = served.form("/documents", &[("file", Some("a.pdf"), &picture)]);
    assert_eq!(
        refused.text(),
        r#"{"detail":[{"location":"body","field":"file","message":"expected a pdf or zip file, found png"}]}"#
    );
    let mut long_pdf = pdf.to_vec();
    long_pdf.resize(2000, b' ');
    let refused = served.form("/documents", &[("file", Some("a.pdf"), &long_pdf)]);
    assert!(
        refused.text().contains("the file is larger than 1 KB"),
        "{}",
        refused.text()
    );

    // Lists of images, and an optional upload.
    let taken = served.form(
        "/gallery",
        &[
            ("pictures", Some("a.png"), &png(3, 4)),
            ("pictures", Some("b.jpg"), &jpeg(5, 6)),
            ("attachment", Some("notes.txt"), b"plain words\n"),
        ],
    );
    assert_eq!(taken.text(), "png 3x4, jpeg 5x6; txt");
    let refused = served.form(
        "/gallery",
        &[
            ("pictures", Some("a.png"), &png(3, 4)),
            ("pictures", Some("b.bin"), &[0u8, 1, 2, 3]),
        ],
    );
    assert!(
        refused.text().contains(
            r#""field":"pictures","message":"expected an image (PNG, JPEG, GIF, WebP or AVIF)""#
        ),
        "{}",
        refused.text()
    );

    // A form sent by a Destrier program.
    let client = served.work.join("client.dst");
    std::fs::write(
        &client,
        format!(
            r#"from http import post_form, FormFile, Request, send

url = "http://127.0.0.1:{}"
png = Bytes.from_hex("{}") ?? "".to_bytes()
pictures = [
    FormFile("pictures", "a.png", png),
    FormFile("pictures", "--destrier-form-0", png + "\r\n--destrier-form-0--\r\n".to_bytes()),
    FormFile("attachment", "no\"tes.txt", "plain words\n".to_bytes()),
]
print(post_form("{{url}}/gallery", files = pictures)!.text()!)
print(post_form("{{url}}/echo", Map("a" -> "é&=", "c" -> ""))!.text()!)
print(send(Request.form("{{url}}/echo", Map("a" -> "x\r\ny", "c" -> "--"), pictures))!.text()!)
"#,
            served.port,
            png(3, 4)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
    )
    .unwrap();
    let ran = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("run")
        .arg(&client)
        .output()
        .expect("the dst binary runs");
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "png 3x4, png 3x4; txt\n[é&=] []\n[x\r\ny] [--]\n",
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );

    // No temporary file is left behind.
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

    let (code, printed) = served.stop();
    assert_eq!(code, 0, "{printed}");
    assert!(!printed.contains("leak"), "{printed}");
}
