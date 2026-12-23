//! `dst dev app.dst`: builds a page, serves it, and rebuilds it and
//! reloads the browser each time one of its files is saved.
//!
//! A page program is served as static files from its build folder on
//! `--port` (8000). A server program with a frontend (`Server(frontend =
//! ...)`) is run instead, and restarted after each rebuild; it serves its
//! page itself. Either way the page built by `dst dev` listens for reloads
//! on the next port (8001), as server-sent events.
//!
//! An app of the `graphics` module opens its window instead: it is built
//! natively and run, then closed and run again after each rebuild (`--target
//! web` serves its page, as for a page).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub fn run(arguments: &[String]) -> ExitCode {
    let mut port: u16 = 8000;
    let mut path = None;
    let mut web = false;
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--target" => {
                if arguments.get(index + 1).map(String::as_str) != Some("web") {
                    eprintln!("error: `--target` takes `web`");
                    return ExitCode::from(2);
                }
                web = true;
                index += 1;
            }
            "--port" => {
                match arguments.get(index + 1).and_then(|text| text.parse().ok()) {
                    Some(number) => port = number,
                    None => {
                        eprintln!("error: `--port` needs a number");
                        return ExitCode::from(2);
                    }
                }
                index += 1;
            }
            other if path.is_none() => path = Some(other.to_string()),
            _ => {
                eprintln!("usage: dst dev [--port 8000] [--target web] <file.dst>");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }
    let Some(path) = path else {
        eprintln!("usage: dst dev [--port 8000] [--target web] <file.dst>");
        return ExitCode::from(2);
    };
    if !web && is_app(&path) {
        return run_app(&path);
    }
    let reload_port = port.wrapping_add(1);
    let listeners = match reload_server(reload_port) {
        Ok(listeners) => listeners,
        Err(error) => {
            eprintln!("error: cannot listen on port {reload_port} for reloads: {error}");
            return ExitCode::FAILURE;
        }
    };
    let server = is_server(&path);
    let folder = destrier::frontend::default_folder(&path);
    let mut child: Option<Child> = None;
    let mut files = build(&path, &folder, reload_port, server, port, &mut child);
    if !server {
        let root = folder.clone();
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                std::thread::spawn(move || serve_files(listener, root));
            }
            Err(error) => {
                eprintln!("error: cannot listen on port {port}: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    println!("serving http://127.0.0.1:{port}/ (rebuilds when a file changes; Ctrl-C stops)");
    let mut seen = stamps(&files);
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let now = stamps(&files);
        if now == seen {
            continue;
        }
        // Let the editor finish writing.
        std::thread::sleep(Duration::from_millis(100));
        println!("rebuilding {path}");
        let built = build(&path, &folder, reload_port, server, port, &mut child);
        if !built.is_empty() {
            files = built;
            // Give a restarted server a moment to listen before reloading.
            if server {
                std::thread::sleep(Duration::from_millis(500));
            }
            notify(&listeners);
        }
        seen = stamps(&files);
    }
}

/// Whether the program is an app with a window of its own: of the
/// `graphics` module (not a page drawing scenes), or of `ui`, which opens a
/// window natively.
fn is_app(path: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| {
        let imports = |module: &str| {
            text.lines().any(|line| {
                line.trim_start()
                    .starts_with(&format!("from {module} import"))
            })
        };
        (imports("graphics") || imports("ui")) && !imports("browser") && text.contains("App(")
    })
}

/// An app: built, run in its window, and run again after each rebuild.
fn run_app(path: &str) -> ExitCode {
    // A path with no folder in it would be looked for on PATH.
    let executable = std::path::absolute(Path::new(path).with_extension("dev"))
        .unwrap_or_else(|_| Path::new(path).with_extension("dev"));
    let mut child: Option<Child> = None;
    let mut files = build_app(path, &executable, &mut child);
    println!("running {path} (rebuilds and opens again when a file changes; Ctrl-C stops)");
    let mut seen = stamps(&files);
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let now = stamps(&files);
        if now == seen {
            continue;
        }
        std::thread::sleep(Duration::from_millis(100));
        println!("rebuilding {path}");
        let built = build_app(path, &executable, &mut child);
        if !built.is_empty() {
            files = built;
        }
        seen = stamps(&files);
    }
}

/// Builds the app and, when it built, closes the one running and runs the
/// new one; the files to watch (none when the build failed: the app running
/// stays open).
fn build_app(path: &str, executable: &Path, child: &mut Option<Child>) -> Vec<PathBuf> {
    let dst = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dst"));
    let status = Command::new(&dst)
        .arg("build")
        .arg(path)
        .env("DESTRIER_DEV_OUTPUT", executable)
        .env(
            "DESTRIER_OPTIMIZE",
            std::env::var("DESTRIER_OPTIMIZE").unwrap_or_else(|_| "light".to_string()),
        )
        .status();
    if !status.is_ok_and(|status| status.success()) {
        return Vec::new();
    }
    if let Some(mut running) = child.take() {
        let _ = running.kill();
        let _ = running.wait();
    }
    match Command::new(executable).spawn() {
        Ok(started) => *child = Some(started),
        Err(error) => eprintln!("error: cannot start the app: {error}"),
    }
    let mut files = watched_files(path);
    files.extend(asset_files(path));
    files
}

/// The files the program's `.dst` files read with `asset("...")` (images,
/// models, fonts, sounds; the path is relative to the file naming it): an
/// edit to one rebuilds the app too.
fn asset_files(path: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for file in watched_files(path) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let folder = file.parent().unwrap_or(Path::new("."));
        for piece in text.split("asset(\"").skip(1) {
            if let Some((named, _)) = piece.split_once('"') {
                let asset = folder.join(named);
                if asset.is_file() && !found.contains(&asset) {
                    found.push(asset);
                }
            }
        }
    }
    found
}

/// Whether the program serves (a server with a frontend) rather than being a
/// page itself.
fn is_server(path: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.contains("Server("))
}

/// Builds (and, for a server, restarts) the program; the files to watch, or
/// none when the build failed (its problems are printed).
fn build(
    path: &str,
    folder: &Path,
    reload_port: u16,
    server: bool,
    port: u16,
    child: &mut Option<Child>,
) -> Vec<PathBuf> {
    if !server {
        return match destrier::frontend::build(path, folder, Some(reload_port)) {
            Ok(built) => built.files,
            Err(report) => {
                eprint!("{report}");
                Vec::new()
            }
        };
    }
    // A server: built natively with its frontend, then run.
    let executable = std::path::absolute(folder.with_extension("dev"))
        .unwrap_or_else(|_| folder.with_extension("dev"));
    let dst = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dst"));
    let status = Command::new(&dst)
        .arg("build")
        .arg(path)
        .env("DESTRIER_DEV_RELOAD", reload_port.to_string())
        .env("DESTRIER_DEV_OUTPUT", &executable)
        // Optimized less while developing, unless asked otherwise.
        .env(
            "DESTRIER_OPTIMIZE",
            std::env::var("DESTRIER_OPTIMIZE").unwrap_or_else(|_| "light".to_string()),
        )
        .status();
    if !status.is_ok_and(|status| status.success()) {
        return Vec::new();
    }
    if let Some(mut running) = child.take() {
        let _ = running.kill();
        let _ = running.wait();
    }
    match Command::new(&executable)
        .env("DESTRIER_PORT", port.to_string())
        .spawn()
    {
        Ok(started) => *child = Some(started),
        Err(error) => eprintln!("error: cannot start the server: {error}"),
    }
    watched_files(path)
}

/// The `.dst` files in the program's folder and below: a server's own files
/// and its frontend's.
fn watched_files(path: &str) -> Vec<PathBuf> {
    let root = Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let mut found = Vec::new();
    let mut folders = vec![root];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !name.starts_with('.') && !name.ends_with("-web") && name != "target" {
                    folders.push(path);
                }
            } else if name.ends_with(".dst") {
                found.push(path);
            }
        }
    }
    found
}

fn stamps(files: &[PathBuf]) -> Vec<Option<SystemTime>> {
    files
        .iter()
        .map(|file| {
            std::fs::metadata(file)
                .and_then(|meta| meta.modified())
                .ok()
        })
        .collect()
}

// ----- Reloads -------------------------------------------------------------------

type Listeners = Arc<Mutex<Vec<TcpStream>>>;

/// Pages connected for reloads (server-sent events).
fn reload_server(port: u16) -> std::io::Result<Listeners> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let listeners: Listeners = Arc::new(Mutex::new(Vec::new()));
    let kept = listeners.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(clone) => clone,
                Err(_) => continue,
            });
            // The request's head, which says nothing we need.
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                line.clear();
            }
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                        cache-control: no-cache\r\naccess-control-allow-origin: *\r\n\r\n: ready\n\n";
            if stream.write_all(head.as_bytes()).is_ok() {
                kept.lock().expect("listeners").push(stream);
            }
        }
    });
    Ok(listeners)
}

fn notify(listeners: &Listeners) {
    let mut streams = listeners.lock().expect("listeners");
    streams.retain_mut(|stream| stream.write_all(b"data: reload\n\n").is_ok());
}

// ----- Static files ------------------------------------------------------------------

fn serve_files(listener: TcpListener, root: PathBuf) {
    for stream in listener.incoming().flatten() {
        let root = root.clone();
        std::thread::spawn(move || {
            let _ = answer(stream, &root);
        });
    }
}

fn answer(mut stream: TcpStream, root: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let target = target.split('?').next().unwrap_or("/");
    let relative = target.trim_start_matches('/');
    let relative = if relative.is_empty() {
        "index.html"
    } else {
        relative
    };
    let file = root.join(relative);
    let inside = !relative.split('/').any(|part| part == "..");
    let mut body = Vec::new();
    let found = inside
        && std::fs::File::open(&file)
            .and_then(|mut opened| opened.read_to_end(&mut body))
            .is_ok();
    // A path with no file (`/blog/hello`): 404.html, the page itself for a
    // page with routes, as static hosts do.
    let fallback = root.join("404.html");
    let (status, kind) = if found {
        ("200 OK", media_type(&file))
    } else if !relative.contains('.')
        && std::fs::File::open(&fallback)
            .and_then(|mut opened| {
                body.clear();
                opened.read_to_end(&mut body)
            })
            .is_ok()
    {
        ("200 OK", media_type(&fallback))
    } else {
        body = b"not found".to_vec();
        ("404 Not Found", "text/plain")
    };
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)
}

fn media_type(file: &Path) -> &'static str {
    match file.extension().and_then(|extension| extension.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}
