//! Tests of the parallel runtime (build step 5 of the spec).
//!
//! - Every program under `tests/cases/run` is compiled once and run many
//!   times with 1, 2, 4 and 8 threads. Each run must print exactly the
//!   expected output and errors, exit the same way, and free every value
//!   (`DESTRIER_CHECK_LEAKS`). Set `DESTRIER_STRESS_RUNS` to change how many
//!   times each program runs per thread count (default 25).
//! - The programs under `tests/parallel` check that work really overlaps,
//!   using the statistics the runtime prints when `DESTRIER_STATS` is set:
//!   "peak busy threads" counts threads running statements at the same time.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// A temporary directory, removed when dropped.
struct Work(PathBuf);

impl Work {
    fn new(name: &str) -> Work {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "destrier-parallel-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temporary directory");
        Work(path)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Compiles a program into `work`, returning the executable.
fn build(source: &Path, work: &Work) -> PathBuf {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dst"));
    // The browser module's own cases use the web layer under widgets,
    // which programs no longer import, as in tests/cases.rs (spec item 203).
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if name.starts_with("browser_") || name.starts_with("page_") {
        command.env("DESTRIER_WEB_LAYER", "1");
    }
    let output = command
        .arg("build")
        .arg(source)
        .current_dir(&work.0)
        .output()
        .expect("the dst binary runs");
    assert!(
        output.status.success(),
        "{} does not compile:\n{}",
        source.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    work.0.join(source.file_stem().expect("a file name"))
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(executable: &Path, work: &Work, threads: usize, stats: bool) -> Run {
    let mut command = Command::new(executable);
    command
        .current_dir(&work.0)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .env("DESTRIER_THREADS", threads.to_string())
        // Text as wide on every machine.
        .env("DESTRIER_SYSTEM_FONTS", "0")
        .stdin(Stdio::null());
    if stats {
        command.env("DESTRIER_STATS", "1");
    }
    let output = command.output().expect("the program runs");
    Run {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// A number from the statistics line, such as "peak busy threads".
fn statistic(stderr: &str, name: &str) -> i64 {
    let line = stderr
        .lines()
        .find(|line| line.starts_with("stats: "))
        .unwrap_or_else(|| panic!("no statistics in:\n{stderr}"));
    line.trim_start_matches("stats: ")
        .split(", ")
        .find_map(|part| part.strip_prefix(name)?.trim().parse().ok())
        .unwrap_or_else(|| panic!("no `{name}` in `{line}`"))
}

#[test]
fn programs_give_the_same_output_with_any_number_of_threads() {
    let runs: usize = std::env::var("DESTRIER_STRESS_RUNS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(25);
    let directory = root().join("cases").join("run");
    let mut cases: Vec<PathBuf> = std::fs::read_dir(&directory)
        .expect("tests/cases/run")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "dst"))
        .collect();
    cases.sort();
    // The programs are built and run by one worker per core, each taking
    // the next program from the list; one program's runs stay in order.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let work = Work::new("stress");
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(case) = cases.get(index) else { break };
                    stress(case, &work, runs);
                }
            });
        }
    });
}

/// Builds one run case and runs it `runs` times with each thread count. A
/// program that takes long (most of them wait, on `sleep` or on another
/// program) runs with the four thread counts side by side, each in a folder
/// of its own, unless it names files under /tmp.
fn stress(case: &Path, work: &Work, runs: usize) {
    let expected_output = std::fs::read_to_string(case.with_extension("output"))
        .expect("every run case has an .output file");
    let expected_errors = std::fs::read_to_string(case.with_extension("errors")).ok();
    let executable = build(case, work);
    let repeat = |threads: usize, work: &Work| {
        for attempt in 0..runs {
            let result = run(&executable, work, threads, false);
            let context = format!(
                "{} with {threads} threads, run {}",
                case.display(),
                attempt + 1
            );
            assert_eq!(result.stdout, expected_output, "{context}: output differs");
            match &expected_errors {
                Some(errors) => {
                    // `expect` names its file as the program was built:
                    // here by its full path, in `tests/cases` from there.
                    // Windows shows the path with backslashes.
                    let cases = format!("{}/", root().join("cases").display()).replace('\\', "/");
                    let stderr = result.stderr.replace('\\', "/").replace(&cases, "");
                    assert_eq!(&stderr, errors, "{context}: errors differ");
                    assert_ne!(result.code, Some(0), "{context}: should fail");
                }
                None => assert_eq!(
                    result.code,
                    Some(0),
                    "{context}: failed (a leak exits with 3):\n{}",
                    result.stderr
                ),
            }
        }
    };
    let counts = [1, 2, 4, 8];
    let started = std::time::Instant::now();
    run(&executable, work, 1, false);
    let long = started.elapsed() > std::time::Duration::from_millis(200);
    let shares_files = std::fs::read_to_string(case).is_ok_and(|source| source.contains("/tmp"));
    if long && !shares_files {
        std::thread::scope(|scope| {
            for threads in counts {
                let repeat = &repeat;
                scope.spawn(move || repeat(threads, &Work::new("stress-long")));
            }
        });
    } else {
        for threads in counts {
            repeat(threads, work);
        }
    }
}

fn overlap_program(name: &str) -> (Work, PathBuf) {
    let work = Work::new(name);
    let executable = build(&root().join("parallel").join(format!("{name}.dst")), &work);
    (work, executable)
}

/// Runs a program until a run shows what `check` wants, at most a few times:
/// a thread can be slow to wake on a loaded machine.
fn eventually(name: &str, threads: usize, check: impl Fn(&Run) -> bool) -> Run {
    let (work, executable) = overlap_program(name);
    let mut last = None;
    for _ in 0..5 {
        let result = run(&executable, &work, threads, true);
        assert_eq!(result.code, Some(0), "{name} failed:\n{}", result.stderr);
        if check(&result) {
            return result;
        }
        last = Some(result);
    }
    let last = last.expect("ran at least once");
    panic!("{name}: no run showed what was expected:\n{}", last.stderr);
}

#[test]
fn independent_slow_calls_overlap() {
    let result = eventually("overlapping_calls", 4, |run| {
        statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(result.stdout, "4356618\n");
}

#[test]
fn the_first_script_computes_both_fibonacci_numbers_at_once() {
    let work = Work::new("first-script");
    let executable = build(
        &root().join("cases").join("run").join("first_script.dst"),
        &work,
    );
    let mut overlapped = false;
    for _ in 0..5 {
        let result = run(&executable, &work, 4, true);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        if statistic(&result.stderr, "peak busy threads") >= 2 {
            overlapped = true;
            break;
        }
    }
    assert!(
        overlapped,
        "fibonacci(30) and fibonacci(31) never ran together"
    );
}

#[test]
fn the_calls_of_one_statement_overlap() {
    let result = eventually("split_recursion", 4, |run| {
        statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(result.stdout, "2178309\n");
    // Only calls made while a thread is idle split, near the top of the
    // recursion: not millions of tiny blocks.
    let parallel = statistic(&result.stderr, "parallel blocks");
    let sequential = statistic(&result.stderr, "sequential blocks");
    assert!(
        parallel + sequential < 100_000,
        "{parallel} blocks used the pool and {sequential} ran in order"
    );
}

#[test]
fn one_thread_never_splits_a_statement() {
    let (work, executable) = overlap_program("split_recursion");
    let result = run(&executable, &work, 1, true);
    assert_eq!(result.stdout, "2178309\n");
    assert_eq!(statistic(&result.stderr, "parallel blocks"), 0);
    assert_eq!(statistic(&result.stderr, "sequential blocks"), 0);
}

#[test]
fn calls_of_small_leaf_functions_never_split() {
    let (work, executable) = overlap_program("small_leaf_calls");
    let result = run(&executable, &work, 4, true);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(result.stdout, "29141773494.0\n");
    // `distance(start, end) + area(...)`, 100,000 times: no block at all.
    assert_eq!(statistic(&result.stderr, "parallel blocks"), 0);
    assert_eq!(statistic(&result.stderr, "sequential blocks"), 0);
}

#[test]
fn effects_on_different_targets_overlap() {
    let result = eventually("overlapping_targets", 4, |run| {
        statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(result.stdout, "console 2178309\nfile 2178309\n");
}

#[test]
fn a_branch_without_the_target_releases_the_next_effect_early() {
    let result = eventually("branch_release", 4, |run| {
        statistic(&run.stderr, "edges dropped early") >= 1
    });
    assert_eq!(result.stdout, "report\n75025\n");
}

#[test]
fn one_thread_never_uses_the_pool() {
    let (work, executable) = overlap_program("overlapping_calls");
    let result = run(&executable, &work, 1, true);
    assert_eq!(result.stdout, "4356618\n");
    assert_eq!(statistic(&result.stderr, "parallel blocks"), 0);
    assert_eq!(statistic(&result.stderr, "peak busy threads"), 1);
}

#[test]
fn small_blocks_stop_using_the_pool() {
    let (work, executable) = overlap_program("small_blocks");
    let result = run(&executable, &work, 4, true);
    assert_eq!(result.stdout, "80000400000\n");
    let parallel = statistic(&result.stderr, "parallel blocks");
    let sequential = statistic(&result.stderr, "sequential blocks");
    assert!(
        parallel * 100 < sequential,
        "{parallel} blocks used the pool and {sequential} did not"
    );
}

#[test]
fn loop_iterations_run_ahead_in_order() {
    let result = eventually("loop_iterations", 4, |run| {
        statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(
        result.stdout,
        "0 196418\n1 317811\n2 196418\n3 317811\n4 196418\n5 317811\n6 196418\n7 317811\n"
    );
}

#[test]
fn mapping_a_pure_function_computes_items_at_once() {
    let result = eventually("mapped_list", 4, |run| {
        statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(result.stdout, "2056916\n");
}

#[test]
fn mapping_a_nested_function_computes_items_at_once() {
    let result = eventually("mapped_list_nested", 4, |run| {
        statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(result.stdout, "2056916\n");
}

#[test]
fn items_that_only_read_a_table_are_never_compared() {
    let (work, executable) = overlap_program("table_reads");
    let result = run(&executable, &work, 4, true);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(result.stdout, "5920\na.txt\n");
    // 2,000 reads by key compare no pair; the 4 file writes compare all 6.
    assert_eq!(statistic(&result.stderr, "item pairs compared"), 6);
}

#[test]
fn writes_to_paths_that_differ_at_run_time_overlap() {
    let result = eventually("paths_at_run_time", 4, |run| {
        statistic(&run.stderr, "edges dropped early") >= 1
            && statistic(&run.stderr, "peak busy threads") >= 2
    });
    assert_eq!(result.stdout, "2178309 2178309\n514229\n");
}

#[test]
fn values_are_freed_after_their_last_use() {
    let (work, executable) = overlap_program("last_use");
    let result = run(&executable, &work, 1, true);
    assert_eq!(result.stdout, "2000\n");
    let peak = statistic(&result.stderr, "peak objects");
    // Each list holds 2001 objects; keeping all three would need 6003.
    assert!(peak < 4100, "{peak} objects were alive at once");
}

#[test]
fn values_are_freed_after_their_last_use_on_the_pool() {
    let (work, executable) = overlap_program("last_use_parallel");
    let result = run(&executable, &work, 1, true);
    assert_eq!(result.stdout, "834040\n");
    let peak = statistic(&result.stderr, "peak objects");
    assert!(peak < 4100, "{peak} objects were alive at once");
    // On several threads a small task frees each list: when its thread wakes
    // late, the third list may already have begun. Lists that are never freed
    // take 6003 objects in every run.
    let result = eventually("last_use_parallel", 4, |run| {
        statistic(&run.stderr, "peak objects") < 4100
    });
    assert_eq!(result.stdout, "834040\n");
}
