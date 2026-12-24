//! Runs every Destrier snippet in the Markdown files under `docs/` (except
//! `spec-questions.md`, a record of decisions whose snippets are often
//! fragments), so that the documentation cannot drift from the compiler.
//!
//! A fenced block whose info string starts with `destrier` is a whole program.
//! Words after `destrier` change what is done with it:
//!
//! - nothing: `dst run` must succeed.
//! - `fails`: `dst run` must compile the program, which must then exit with a
//!   failure (a failure passed up at the top level, or a panic).
//! - `error`: `dst check` must reject the program.
//! - `check`: `dst check` must accept the program, which is not run. For
//!   requests to servers that are only examples (`https://example.com`).
//! - `file=a/b.dst`: not a program but a file of one, written next to the
//!   next program of the same Markdown file before that program runs.
//! - `network`: the program makes web requests; it is only run when
//!   `DESTRIER_DOCS_NETWORK` is set, since tests do not assume network access.
//!
//! A ```` ```text output ```` block right after a program is what it must
//! print: its standard output, or, with `fails` or `error`, its standard
//! error. Each program runs in a new folder, as `example.dst`, so snippets
//! that write files start from nothing and error messages name
//! `example.dst`; the folder holds only `images/`, `models/` and `sounds/`,
//! copies of `examples/images`, `examples/models` and `examples/sounds`, for
//! the snippets that draw or play them (graphics `asset`).
//!
//! Pass a filter to run only the files whose path contains it:
//! `cargo test --test docs -- http`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, PartialEq)]
enum Expect {
    Success,
    Fails,
    Error,
    Checks,
}

struct Snippet {
    line: usize,
    code: String,
    expect: Expect,
    network: bool,
    files: Vec<(String, String)>,
    output: Option<String>,
}

fn main() {
    let filter: Option<String> = std::env::args()
        .skip(1)
        .find(|argument| !argument.starts_with('-'));
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut documents = Vec::new();
    collect(&root.join("docs"), &mut documents);
    documents.sort();

    let network = std::env::var_os("DESTRIER_DOCS_NETWORK").is_some();
    let mut skipped = 0;
    let mut to_run = Vec::new();
    for document in &documents {
        let name = document
            .strip_prefix(root)
            .unwrap_or(document)
            .display()
            .to_string();
        if let Some(filter) = &filter
            && !name.contains(filter.as_str())
        {
            continue;
        }
        let text = std::fs::read_to_string(document).expect("a readable document");
        for snippet in snippets(&text) {
            let label = format!("{name}:{}", snippet.line);
            if snippet.network && !network {
                skipped += 1;
                println!("skipped {label} (network)");
                continue;
            }
            to_run.push((label, snippet));
        }
    }

    // One worker per core, each taking the next program from the list. The
    // programs that write under /tmp or listen on a port, where two of them
    // may use the same one, run one after another on a lane of their own.
    let (alone, together): (Vec<_>, Vec<_>) = to_run
        .into_iter()
        .partition(|(_, snippet)| shares_something(snippet));
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get());
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let report = |label: &String, snippet: &Snippet| {
        let result = run(label, snippet);
        match &result {
            Ok(()) => println!("ok      {label}"),
            Err(_) => println!("FAILED  {label}"),
        }
        results
            .lock()
            .expect("no worker panicked")
            .push((label.clone(), result));
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for (label, snippet) in &alone {
                report(label, snippet);
            }
        });
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some((label, snippet)) =
                    together.get(next.fetch_add(1, Ordering::Relaxed))
                {
                    report(label, snippet);
                }
            });
        }
    });
    let mut results = results.into_inner().expect("no worker panicked");
    results.sort_by(|left, right| left.0.cmp(&right.0));
    let passed = results.iter().filter(|(_, result)| result.is_ok()).count();
    let failures: Vec<(String, String)> = results
        .into_iter()
        .filter_map(|(label, result)| result.err().map(|message| (label, message)))
        .collect();

    for (label, message) in &failures {
        println!("\n---- {label} ----\n{message}");
    }
    println!(
        "\n{passed} passed, {} failed, {skipped} skipped",
        failures.len()
    );
    if !failures.is_empty() {
        std::process::exit(1);
    }
}

/// Whether a program may use something another one uses at the same time.
fn shares_something(snippet: &Snippet) -> bool {
    snippet.expect != Expect::Checks
        && (snippet.code.contains("/tmp") || snippet.code.contains(".serve("))
}

fn collect(directory: &Path, documents: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("docs/ is readable") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            collect(&path, documents);
        } else if path.extension().is_some_and(|extension| extension == "md")
            && path
                .file_name()
                .is_some_and(|name| name != "spec-questions.md")
        {
            documents.push(path);
        }
    }
}

/// The programs of a Markdown file, each with the files written before it
/// and the output that follows it.
fn snippets(text: &str) -> Vec<Snippet> {
    let mut found: Vec<Snippet> = Vec::new();
    let mut files = Vec::new();
    let mut lines = text.lines().enumerate().peekable();
    // Whether the last fenced block was a program, so that an output block
    // may follow it.
    let mut after_program = false;
    while let Some((number, line)) = lines.next() {
        let trimmed = line.trim_start();
        let Some(info) = trimmed.strip_prefix("```") else {
            if !line.trim().is_empty() && !after_program_text(line) {
                after_program = false;
            }
            continue;
        };
        let indent = line.len() - trimmed.len();
        let mut body = String::new();
        for (_, inner) in lines.by_ref() {
            if inner.trim_start().starts_with("```") {
                break;
            }
            body.push_str(inner.get(indent..).unwrap_or(inner.trim_start()));
            body.push('\n');
        }
        let words: Vec<&str> = info.split_whitespace().collect();
        match words.first() {
            Some(&"destrier") => {
                if let Some(file) = words.iter().find_map(|word| word.strip_prefix("file=")) {
                    files.push((file.to_string(), body));
                    after_program = false;
                    continue;
                }
                let expect = if words.contains(&"fails") {
                    Expect::Fails
                } else if words.contains(&"error") {
                    Expect::Error
                } else if words.contains(&"check") {
                    Expect::Checks
                } else {
                    Expect::Success
                };
                found.push(Snippet {
                    line: number + 1,
                    code: body,
                    expect,
                    network: words.contains(&"network"),
                    files: std::mem::take(&mut files),
                    output: None,
                });
                after_program = true;
            }
            Some(&"text") if words.contains(&"output") => {
                if after_program && let Some(last) = found.last_mut() {
                    last.output = Some(body);
                } else {
                    panic!("line {}: an output block must follow a program", number + 1);
                }
                after_program = false;
            }
            _ => after_program = false,
        }
    }
    found
}

/// Short prose between a program and its output, such as "It prints:".
fn after_program_text(line: &str) -> bool {
    let line = line.trim();
    line.ends_with(':') && line.len() < 80
}

fn run(label: &str, snippet: &Snippet) -> Result<(), String> {
    let folder = std::env::temp_dir().join(format!(
        "destrier-docs-{}-{}",
        std::process::id(),
        label.replace(['/', '\\', ':', '.'], "-")
    ));
    let _ = std::fs::remove_dir_all(&folder);
    for kind in ["images", "models", "sounds"] {
        std::fs::create_dir_all(folder.join(kind)).map_err(|error| error.to_string())?;
        let files = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples")
            .join(kind);
        for entry in std::fs::read_dir(&files).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            std::fs::copy(entry.path(), folder.join(kind).join(entry.file_name()))
                .map_err(|error| error.to_string())?;
        }
    }
    for (name, text) in &snippet.files {
        let path = folder.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&path, text).map_err(|error| error.to_string())?;
    }
    std::fs::write(folder.join("example.dst"), &snippet.code).map_err(|e| e.to_string())?;

    let command = if matches!(snippet.expect, Expect::Error | Expect::Checks) {
        "check"
    } else {
        "run"
    };
    let result = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args([command, "example.dst"])
        .current_dir(&folder)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .env("DESTRIER_SYSTEM_FONTS", "0")
        // No window opens, as on a machine with no display: with SDL3 and
        // wgpu-native installed (Homebrew's, on a Mac), one would, and wait
        // for someone to close it.
        .env("SDL_VIDEO_DRIVER", "none")
        .env("TZ", "Europe/Paris")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    let _ = std::fs::remove_dir_all(&folder);

    let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    let report = |problem: &str| format!("{problem}\n--- stdout\n{stdout}--- stderr\n{stderr}");
    match snippet.expect {
        Expect::Success | Expect::Checks if !result.status.success() => {
            return Err(report("the program failed"));
        }
        Expect::Fails | Expect::Error if result.status.success() => {
            return Err(report("the program was expected to fail"));
        }
        // A program expected to fail at run time must still compile.
        Expect::Fails if stderr.starts_with("error:") && stderr.contains(" --> ") => {
            return Err(report("the program does not compile"));
        }
        _ => {}
    }
    if let Some(expected) = &snippet.output {
        let actual = if matches!(snippet.expect, Expect::Success | Expect::Checks) {
            &stdout
        } else {
            &stderr
        };
        if actual.trim_end() != expected.trim_end() {
            return Err(format!(
                "output differs\n--- expected\n{expected}--- actual\n{actual}--- stderr\n{stderr}"
            ));
        }
    }
    Ok(())
}
