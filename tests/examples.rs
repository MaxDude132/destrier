//! Runs the sample programs in `examples/` and compares what they print with
//! `tests/examples/<name>.output`. A `tests/examples/<name>.input` file is
//! given to the program on standard input. Programs run from the repository
//! root, as the examples' comments say, with `DESTRIER_CHECK_LEAKS` set, and
//! get the lines of `tests/examples/<name>.arguments` as their arguments.
//!
//! `fetch_status.dst` is run against a small server started by the test; the
//! server's address and the timings it prints are left out of the comparison.
//!
//! Apps (examples that import `ui`, `browser` or `graphics`) are tried by
//! tests/browser.rs and tests/graphics.rs.
//!
//! To record the current output, run `DESTRIER_BLESS=1 cargo test --test
//! examples` and review the diff.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bless = std::env::var_os("DESTRIER_BLESS").is_some();
    let mut names: Vec<String> = std::fs::read_dir(root.join("examples"))
        .expect("examples/ is readable")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension()? != "dst" {
                return None;
            }
            // Pages run in a browser and apps in a window: tests/browser.rs
            // and tests/graphics.rs try them.
            let text = std::fs::read_to_string(&path).ok()?;
            if [
                "from ui import",
                "from browser import",
                "from graphics import",
            ]
            .iter()
            .any(|import| text.contains(import))
            {
                return None;
            }
            Some(path.file_stem()?.to_string_lossy().into_owned())
        })
        .collect();
    names.sort();

    let mut failures = Vec::new();
    for name in &names {
        match check(root, name, bless) {
            Ok(()) => println!("ok      {name}"),
            Err(message) => {
                println!("FAILED  {name}");
                failures.push((name, message));
            }
        }
    }
    for (name, message) in &failures {
        println!("\n---- {name} ----\n{message}");
    }
    println!(
        "\n{} passed, {} failed",
        names.len() - failures.len(),
        failures.len()
    );
    if !failures.is_empty() {
        std::process::exit(1);
    }
}

fn check(root: &Path, name: &str, bless: bool) -> Result<(), String> {
    let expected_path = root.join("tests/examples").join(format!("{name}.output"));
    let base = serve();
    let input = if name == "fetch_status" {
        format!("{base}/first\n{base}/second\n{base}/missing\n")
    } else {
        std::fs::read_to_string(root.join("tests/examples").join(format!("{name}.input")))
            .unwrap_or_default()
    };

    let program_arguments: Vec<String> = std::fs::read_to_string(
        root.join("tests/examples")
            .join(format!("{name}.arguments")),
    )
    .unwrap_or_default()
    .lines()
    .map(str::to_string)
    .collect();
    let mut child = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("run")
        .arg(format!("examples/{name}.dst"))
        .args(&program_arguments)
        .current_dir(root)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the dst binary runs");
    child
        .stdin
        .take()
        .expect("standard input is piped")
        .write_all(input.as_bytes())
        .expect("the input is written");
    let output = child.wait_with_output().expect("the program finishes");
    if !output.status.success() {
        return Err(format!(
            "the program failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let mut actual = String::from_utf8_lossy(&output.stdout).into_owned();
    if name == "fetch_status" {
        actual = without_timings(&actual).replace(&base, "<server>");
    }

    if bless {
        std::fs::write(&expected_path, &actual).expect("the expectation is written");
    }
    let expected = std::fs::read_to_string(&expected_path).map_err(|_| {
        format!("no tests/examples/{name}.output: run with DESTRIER_BLESS=1 to record it")
    })?;
    if expected != actual {
        return Err(format!(
            "expected:\n{expected}\nbut the program printed:\n{actual}"
        ));
    }
    Ok(())
}

/// The output with each line's ending " in <n> ms" removed.
fn without_timings(output: &str) -> String {
    output
        .lines()
        .map(|line| match line.rsplit_once(" in ") {
            Some((start, end)) if end.ends_with(" ms") => start,
            _ => line,
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// A server that answers 404 for `/missing` and echoes the path otherwise.
/// Gives its base URL.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let base = format!("http://{}", listener.local_addr().expect("an address"));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream));
        }
    });
    base
}

fn answer(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("a stream"));
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
    }
    let (status, body) = if path == "/missing" {
        ("404 Not Found", String::from("no such page"))
    } else {
        ("200 OK", format!("you asked for {path}"))
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
}
