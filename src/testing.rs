//! `dst test` (spec item 148): finds the `@test` functions of a project,
//! writes one program that can run any of them, and runs each test in a
//! process of its own, several at once.
//!
//! The program written imports every test, private ones included, and
//! calls the one its first argument names:
//!
//! ```text
//! from system import arguments
//! from shop.prices import adds_two_prices
//! from shop.orders import refunds as refunds_1
//! which = arguments().get(0) ?? ""
//! if which == "0" { adds_two_prices() }
//! if which == "1" { refunds_1()! }
//! ```
//!
//! A test passes when its process ends with code 0: no `expect` failed
//! (the runtime then ends with code 1), it did not fail (`!` ends the
//! script with code 1) and did not panic.

use crate::stable::{HashMap, HashSet};
use crate::syntax::{Item, TypeKind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The name the test program's entry script is given, in the root folder.
pub const ENTRY: &str = "dst-test.dst";

/// One `@test` function.
#[derive(Clone, Debug)]
pub struct Test {
    /// The file, as shown: relative to the folder `dst test` was given.
    pub file: String,
    /// The function's name.
    pub name: String,
    /// The name it is imported as in the test program.
    pub alias: String,
    /// Its module (`shop.prices`).
    pub module: String,
    /// Whether it can fail (`-> () ! E`).
    pub fallible: bool,
    /// Whether it gives a function: for a benchmark, what to measure.
    pub gives_function: bool,
}

/// What `dst test` runs: the root folder module paths start from, and the
/// tests found below it.
#[derive(Debug)]
pub struct Found {
    pub root: PathBuf,
    pub tests: Vec<Test>,
    /// Files that hold tests but cannot be imported, with why.
    pub skipped: Vec<String>,
}

/// Finds the tests of `path`: a `.dst` file, or every `.dst` file below a
/// folder. `filter` keeps the tests whose name or file contains it. `mark`
/// is the annotation looked for: `test`, or `benchmark` for `dst bench`.
pub fn discover(path: &Path, filter: Option<&str>, mark: &str) -> Result<Found, String> {
    let (folder, files) = if path.is_dir() {
        let mut files = Vec::new();
        crate::modules::project_files(path, 0, &mut files);
        files.sort();
        (path.to_path_buf(), files)
    } else if path.is_file() {
        let folder = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        (folder, vec![path.to_path_buf()])
    } else {
        return Err(format!("cannot find `{}`", crate::source::shown_path(path)));
    };
    let written = format!("@{mark}");
    let (root, below) = project_root(&folder, &files, &written);
    let mut tests = Vec::new();
    let mut skipped = Vec::new();
    let mut aliases: HashSet<String> =
        HashSet::from_iter(["arguments", "which", "measure"].map(String::from));
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        // A quick look first: most files hold no tests.
        if !text.contains(&written) {
            continue;
        }
        let (program, _) = crate::parser::parse_program_at(&text, 0);
        let relative = below.join(file.strip_prefix(&folder).unwrap_or(&file));
        let shown = crate::source::shown_path(&relative);
        let parts: Vec<String> = relative
            .with_extension("")
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        let found: Vec<(String, bool, bool)> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Annotated(annotated)
                    if annotated
                        .annotations
                        .iter()
                        .any(|annotation| crate::web::annotations::is_marked(annotation, mark)) =>
                {
                    match annotated.item.as_ref() {
                        Item::Function(function) => {
                            let given = function.return_type.as_ref().map(|given| &given.kind);
                            let (given, fallible) = match given {
                                Some(TypeKind::Fallible { success, .. }) => {
                                    (Some(&success.kind), true)
                                }
                                given => (given, false),
                            };
                            Some((
                                function.name.name.clone(),
                                fallible,
                                matches!(given, Some(TypeKind::Function { .. })),
                            ))
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect();
        if found.is_empty() {
            continue;
        }
        if let Some(part) = parts.iter().find(|part| !is_identifier(part)) {
            skipped.push(format!(
                "{shown}: `{part}` is not a name a module path can hold, so its {mark}s cannot be imported"
            ));
            continue;
        }
        let module = parts.join(".");
        for (name, fallible, gives_function) in found {
            let words = filter.unwrap_or("");
            if !name.contains(words) && !shown.contains(words) {
                continue;
            }
            let mut alias = name.clone();
            let mut number = 1;
            while aliases.contains(&alias) {
                alias = format!("{name}_{number}");
                number += 1;
            }
            aliases.insert(alias.clone());
            tests.push(Test {
                file: shown.clone(),
                name,
                alias,
                module: module.clone(),
                fallible,
                gives_function,
            });
        }
    }
    Ok(Found {
        root,
        tests,
        skipped,
    })
}

/// The folder the module paths of the test files below `folder` start from,
/// and the path from it to `folder`. `dst test`, `dst test tests` and
/// `dst test tests/a_test.dst` see the same program: module paths start
/// from the current folder, unless more imports are found from another
/// folder at or above `folder`, the nearest first. A folder below the
/// current one with a `destrier.toml` is a project of its own.
fn project_root(folder: &Path, files: &[PathBuf], written: &str) -> (PathBuf, PathBuf) {
    let given = (folder.to_path_buf(), PathBuf::new());
    let (Ok(full), Ok(current)) = (
        std::fs::canonicalize(folder),
        std::env::current_dir().and_then(std::fs::canonicalize),
    ) else {
        return given;
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(project) = crate::packages::find_manifest(&full)
        && !current.starts_with(&project)
    {
        candidates.push(project);
    }
    if full.starts_with(&current) {
        candidates.push(current.clone());
    }
    candidates.extend(full.ancestors().map(Path::to_path_buf));
    let files = files
        .iter()
        .map(|file| full.join(file.strip_prefix(folder).unwrap_or(file)))
        .filter(|file| std::fs::read_to_string(file).is_ok_and(|text| text.contains(written)))
        .collect::<Vec<_>>();
    match best_root(&full, candidates, &files) {
        // Shown as it was given, or from the current folder, when it can be.
        Some((root, _)) if root == full && root != current => given,
        Some((root, below)) => (shown_root(root, &current), below),
        None => given,
    }
}

/// The folder the module paths of `file` start from, for `dst check`: its
/// own, as `dst run` has it, unless more imports are found from the
/// project's folder (the nearest with a `destrier.toml`), the current one
/// or another above. So a module is checked as the program that imports it
/// sees it.
pub fn root_of(file: &Path) -> PathBuf {
    let folder = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let (Ok(full), Ok(current), Some(name)) = (
        std::fs::canonicalize(&folder),
        std::env::current_dir().and_then(std::fs::canonicalize),
        file.file_name(),
    ) else {
        return folder;
    };
    let mut candidates = vec![full.clone()];
    candidates.extend(crate::packages::find_manifest(&full));
    if full.starts_with(&current) {
        candidates.push(current.clone());
    }
    candidates.extend(full.ancestors().skip(1).map(Path::to_path_buf));
    match best_root(&full, candidates, &[full.join(name)]) {
        Some((root, _)) if root != full => shown_root(root, &current),
        _ => folder,
    }
}

/// `root` from the current folder, when it is inside it.
fn shown_root(root: PathBuf, current: &Path) -> PathBuf {
    match root.strip_prefix(current) {
        Ok(inside) if inside.as_os_str().is_empty() => PathBuf::from("."),
        Ok(inside) => inside.to_path_buf(),
        Err(_) => root,
    }
}

/// The first of `candidates`, folders at or above `full`, from which the
/// fewest imports of `files` cannot be found, and the path from it to
/// `full`.
fn best_root(
    full: &Path,
    candidates: Vec<PathBuf>,
    files: &[PathBuf],
) -> Option<(PathBuf, PathBuf)> {
    let mut imports = Imports::default();
    let mut best: Option<(usize, PathBuf, PathBuf)> = None;
    for root in candidates {
        let Ok(below) = full.strip_prefix(&root) else {
            continue;
        };
        // A module path cannot name a file below `my-project/`.
        if !below
            .components()
            .all(|part| is_identifier(&part.as_os_str().to_string_lossy()))
        {
            continue;
        }
        let missing = imports.missing(&root, files.to_vec());
        if best.as_ref().is_none_or(|(fewest, ..)| missing < *fewest) {
            best = Some((missing, root.clone(), below.to_path_buf()));
        }
        if missing == 0 {
            break;
        }
    }
    best.map(|(_, root, below)| (root, below))
}

/// The imports of the files read so far, by file: the parts of each module
/// path, and how many dots it starts with.
#[derive(Default)]
struct Imports {
    files: HashMap<PathBuf, Vec<(usize, Vec<String>)>>,
}

impl Imports {
    fn of(&mut self, file: &Path) -> &[(usize, Vec<String>)] {
        self.files.entry(file.to_path_buf()).or_insert_with(|| {
            let text = std::fs::read_to_string(file).unwrap_or_default();
            let (program, _) = crate::parser::parse_program_at(&text, 0);
            program
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Import(import) => Some((
                        import.level,
                        import.path.iter().map(|part| part.name.clone()).collect(),
                    )),
                    _ => None,
                })
                .collect()
        })
    }

    /// How many imports of `files`, and of the files they import, name a
    /// file that is not there, or both a file and a library module, when
    /// module paths start from `root`.
    fn missing(&mut self, root: &Path, files: Vec<PathBuf>) -> usize {
        let mut missing = 0;
        let mut seen: HashSet<PathBuf> = HashSet::default();
        let mut waiting = files;
        while let Some(file) = waiting.pop() {
            if !seen.insert(file.clone()) {
                continue;
            }
            for (level, parts) in self.of(&file) {
                // `from .shapes` starts from the file's own folder, and
                // each further dot one folder up, not above the root.
                let start = if *level == 0 {
                    Some(root)
                } else {
                    file.ancestors()
                        .nth(*level)
                        .filter(|start| start.starts_with(root))
                };
                let found = start.map(|start| {
                    let mut target = start.to_path_buf();
                    target.extend(parts);
                    target.set_extension("dst");
                    target
                });
                let library =
                    *level == 0 && crate::modules::library_module(&parts.join(".")).is_some();
                match found.filter(|target| target.is_file()) {
                    Some(_) if library => missing += 1,
                    Some(target) => waiting.push(target),
                    None if library => {}
                    None => missing += 1,
                }
            }
        }
        missing
    }
}

/// Whether a module path can hold `text` as one of its parts.
pub fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// The test program's entry script; for `benchmarks`, one that measures the
/// one its first argument names.
pub fn program_text(tests: &[Test], benchmarks: bool) -> String {
    let mut text = String::from("from system import arguments\n");
    if benchmarks {
        text.push_str("from system import measure\n");
    }
    for test in tests {
        if test.alias == test.name {
            text.push_str(&format!("from {} import {}\n", test.module, test.name));
        } else {
            text.push_str(&format!(
                "from {} import {} as {}\n",
                test.module, test.name, test.alias
            ));
        }
    }
    text.push_str("which = arguments().get(0) ?? \"\"\n");
    for (index, test) in tests.iter().enumerate() {
        let pass_up = if test.fallible { "!" } else { "" };
        let call = match (benchmarks, test.gives_function) {
            (false, _) => format!("{}(){pass_up}", test.alias),
            (true, true) => format!("measure({}(){pass_up})", test.alias),
            (true, false) => format!("measure({})", test.alias),
        };
        text.push_str(&format!("if which == \"{index}\" {{\n    {call}\n}}\n"));
    }
    text
}

/// How one test went.
struct Outcome {
    passed: bool,
    /// What failed `expect` checks reported.
    report: String,
    /// What the test printed, standard error after standard output.
    output: String,
    /// Why the process ended badly, when it did not simply fail checks.
    ending: Option<String>,
    time: Duration,
}

/// Runs each test of `tests` in its own process of `executable`, `jobs` at
/// once, and prints how they went. Returns whether all passed.
pub fn run(executable: &Path, tests: &[Test], jobs: usize, work: &Path) -> bool {
    let started = Instant::now();
    let noun = if tests.len() == 1 { "test" } else { "tests" };
    let files: HashSet<&str> = tests.iter().map(|test| test.file.as_str()).collect();
    let file_noun = if files.len() == 1 { "file" } else { "files" };
    println!(
        "running {} {noun} from {} {file_noun}",
        tests.len(),
        files.len()
    );
    let next = AtomicUsize::new(0);
    let outcomes: Mutex<Vec<Option<Outcome>>> =
        Mutex::new((0..tests.len()).map(|_| None).collect());
    let printed = Mutex::new(());
    std::thread::scope(|scope| {
        for _ in 0..jobs.max(1).min(tests.len().max(1)) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(test) = tests.get(index) else {
                        break;
                    };
                    let outcome = run_one(executable, index, work);
                    {
                        let _lock = printed.lock().unwrap_or_else(|error| error.into_inner());
                        let status = if outcome.passed { "ok  " } else { "FAIL" };
                        println!(
                            "{status}  {}  {} ({})",
                            test.file,
                            test.name,
                            duration_text(outcome.time)
                        );
                    }
                    outcomes.lock().unwrap_or_else(|error| error.into_inner())[index] =
                        Some(outcome);
                }
            });
        }
    });
    let outcomes = outcomes
        .into_inner()
        .unwrap_or_else(|error| error.into_inner());
    let mut failed = 0;
    for (test, outcome) in tests.iter().zip(outcomes) {
        let Some(outcome) = outcome else { continue };
        if outcome.passed {
            continue;
        }
        failed += 1;
        println!("\n---- {}  {} ----", test.file, test.name);
        if !outcome.report.is_empty() {
            print!("{}", outcome.report);
        }
        if let Some(ending) = &outcome.ending {
            println!("{ending}");
        }
        if !outcome.output.is_empty() {
            println!("output:");
            for line in outcome.output.lines() {
                println!("  {line}");
            }
        }
    }
    let passed = tests.len() - failed;
    println!(
        "\n{} {noun}: {passed} passed, {failed} failed ({})",
        tests.len(),
        duration_text(started.elapsed())
    );
    failed == 0
}

fn run_one(executable: &Path, index: usize, work: &Path) -> Outcome {
    let started = Instant::now();
    let folder = work.join(format!("test-{index}"));
    let _ = std::fs::create_dir_all(&folder);
    let report_path = folder.join("expect.txt");
    let result = std::process::Command::new(executable)
        .arg(index.to_string())
        .env("DESTRIER_EXPECT_REPORT", &report_path)
        .env("DESTRIER_TEST_FOLDER", &folder)
        .stdin(std::process::Stdio::null())
        .output();
    let time = started.elapsed();
    let report = std::fs::read_to_string(&report_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&folder);
    match result {
        Err(error) => Outcome {
            passed: false,
            report,
            output: String::new(),
            ending: Some(format!("cannot run the test program: {error}")),
            time,
        },
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            let mut errors = String::from_utf8_lossy(&output.stderr).into_owned();
            let code = output.status.code();
            // The last line of standard error says how a failed or panicking
            // test ended: `error: <the failure>` or `panic: <message>`.
            let mut last = |prefix: &str| -> Option<String> {
                let trimmed = errors.trim_end_matches('\n');
                let start = trimmed.rfind('\n').map_or(0, |at| at + 1);
                let line = trimmed[start..].strip_prefix(prefix)?.to_string();
                errors.truncate(start);
                Some(line)
            };
            let ending = match code {
                Some(0) => None,
                Some(1) => match last("error: ") {
                    Some(failure) => Some(format!("the test failed: {failure}")),
                    // Failed checks only: the report says it all.
                    None if !report.is_empty() => None,
                    None => Some("the test ended with code 1".to_string()),
                },
                Some(101) => Some(match last("panic: ") {
                    Some(message) => format!("the test panicked: {message}"),
                    None => "the test panicked".to_string(),
                }),
                Some(other) => Some(format!("the test ended with code {other}")),
                None => Some("the test was stopped by a signal".to_string()),
            };
            text.push_str(&errors);
            Outcome {
                passed: code == Some(0),
                report,
                output: text,
                ending,
                time,
            }
        }
    }
}

pub fn duration_text(duration: Duration) -> String {
    let milliseconds = duration.as_millis();
    if milliseconds < 1000 {
        format!("{milliseconds} ms")
    } else {
        format!("{:.1} s", duration.as_secs_f64())
    }
}
