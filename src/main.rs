//! The `dst` command line tool.

use destrier::diagnostic::render_all;
use destrier::driver::{self, BuildError};
use destrier::source::{SourceFile, SourceMap, shown_path};
use destrier::{format, graph, json, lexer, lift, modules, parser, tree};
use std::process::ExitCode;

mod bundle;
mod dev;
mod new_project;
mod package_commands;
mod repl;

/// Rust's allocations go to mimalloc (built by build.rs), as do LLVM's on
/// Linux, where it replaces malloc.
struct Mimalloc;

unsafe extern "C" {
    fn mi_malloc_aligned(size: usize, alignment: usize) -> *mut u8;
    fn mi_zalloc_aligned(size: usize, alignment: usize) -> *mut u8;
    fn mi_realloc_aligned(pointer: *mut u8, size: usize, alignment: usize) -> *mut u8;
    fn mi_free(pointer: *mut u8);
}

// SAFETY: mimalloc's aligned functions honour the layout's size and
// alignment, and free what they gave.
unsafe impl std::alloc::GlobalAlloc for Mimalloc {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        unsafe { mi_malloc_aligned(layout.size(), layout.align()) }
    }
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        unsafe { mi_zalloc_aligned(layout.size(), layout.align()) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        unsafe { mi_realloc_aligned(pointer, size, layout.align()) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, _layout: std::alloc::Layout) {
        unsafe { mi_free(pointer) }
    }
}

#[global_allocator]
static ALLOCATOR: Mimalloc = Mimalloc;

const USAGE: &str = "\
Usage: dst <command> <file.dst>
       dst <command> --help
       dst new [--template program|server|app] <folder>
       dst repl
       dst run <file.dst> [arguments for the program]...
       dst build [--output <path>] <file.dst>
       dst migrations make [--name label] <file.dst>
       dst build --target web [--api <url> | --data <folder> [--copy-data]]
                [--site <url>] <file.dst>
       dst build --target windows|android|android-x86_64|ios|ios-simulator
                <file.dst>
       dst dev [--port 8000] [--target web] <file.dst>
       dst bundle [--name <name>] [--icon <icon.png>] [--id <id>]
                  [--version <1.0.0>] <app.dst>
       dst coverage [--lcov <file>] [--html <folder>] <file.dst> [arguments]...
       dst debug
       dst admin user add <file.dst> <name>
       dst add <git URL>[@version] [--name name] [--allow effect,...]
       dst add --path <folder> [--name name] [--allow effect,...]
       dst remove <name>...
       dst update [name]...
       dst format [--check] <file.dst or folder>...
       dst fix <file.dst, file.md or folder>...
       dst test [file.dst or folder] [--match words] [--jobs n]
       dst bench [file.dst or folder] [--match words] [--save file]
                 [--compare file]
       dst docs [--output <folder>] [file.dst or folder]
       dst lsp
       dst --version

Commands:
  new      Make a folder with a first program, its tests and its
           destrier.toml: a command line program, or with --template a web
           API with a database (server) or an app with widgets (app)
  repl     Run what is typed at once, each value shown with its type
  check    Check the file's types and print what was inferred
  graph    Print each function's effects and dependency graph
  parse    Parse the file and print its syntax tree
  tokens   Print the tokens of the file
  build    Compile the file to a native program, named after the file;
           with --target web, to a page: a folder `<name>-web` holding
           index.html, <name>.wasm and destrier.js (see docs/library/browser.md);
           --api <url> or --data <folder> answers the pages' fetches while
           they are rendered, so each path's HTML holds its content;
           --copy-data copies the data folder into the site; --site gives
           the site's address, for absolute canonical links on redirects;
           --target windows, android (phones), android-x86_64 (the
           emulator), ios (iPhones and iPads) or ios-simulator builds the
           program for that system; --output <path> (or -o) writes the
           program, or the page's folder, there instead
  dev      Build a page (or a server with a frontend), serve it, and rebuild
           and reload it each time one of its files is saved; an app of the
           graphics module opens its window instead, closed and opened again
           after each rebuild (--target web serves its page)
  bundle   Build an app to hand out: on macOS an .app bundle, on Linux a
           folder with a .desktop entry and install.sh; the libraries it
           loads (SDL3, wgpu-native) go in it, and --icon (a square PNG)
  run      Compile the file and run it
  coverage Run the file like `run`, then print which of its lines ran;
           --lcov also writes them as an LCOV file (for editors and CI),
           --html as an HTML report (index.html in the folder)
  debug    Run the debugger for an editor: speaks the Debug Adapter
           Protocol on standard input and output (see docs/tools/debugging.md)
  llvm     Print the LLVM IR generated for the file
  migrate  Apply the pending migrations of the file's databases
  admin user add
           Add an account that may sign in to the file's admin (/admin);
           asks for its password, or reads DESTRIER_ADMIN_PASSWORD
  openapi  Print the OpenAPI document of the file's web server
  migrations make [--name label]
           Write the migrations that take the file's databases from their
           last migration to the schema declared
  format   Rewrite files in the Destrier style; with --check, only list the
           files that would change (exit code 1 if any). A folder means
           every .dst file in it.
  fix      Apply the fixes the compiler suggests, such as `?` to `!` on
           a value that can fail. A folder means every .dst and .md file
           in it; in a .md file, the code of each destrier block is fixed.
  test     Run every function marked `@test` in the .dst files below the
           folder (default: the current one), or in the file given, each
           in its own process, several at once; --match keeps the tests
           whose name or file contains the words, --jobs sets how many
           run at once (default: one per core)
  bench    Run every function marked `@benchmark` again and again, one at a
           time, and print how long a call takes; --save keeps the results
           in a file, --compare tells what changed since those kept
  docs     Write the documentation of the public declarations of a project,
           from the comments above them, as a folder of pages (default:
           docs-html)
  add      Add a package to the project's destrier.toml: a git repository
           (its newest version tag, or the version given) or a folder;
           --allow lets it use the console, files, network, database,
           mail, environment or foreign (C code)
  remove   Remove packages from destrier.toml
  update   Move packages (all, or those named) to their newest version with
           the same first number
  lsp      Run the language server on standard input and output, for
           editors (see editors/vscode)
  --version
           Print the version of dst
";

/// What `dst <command> --help` prints: the usage lines of the command and
/// its entry in the list of commands, both taken from [`USAGE`].
fn command_help(command: &str) -> Option<String> {
    let (usage, commands) = USAGE.split_once("\nCommands:\n")?;
    let mut lines: Vec<&str> = Vec::new();
    let mut taking = false;
    for line in usage.lines() {
        let text = line.strip_prefix("Usage: ").unwrap_or(line.trim_start());
        // A usage line starts at column 7; what is deeper carries on the
        // line above.
        let carries_on = line.starts_with("        ");
        if !carries_on {
            taking = text
                .strip_prefix("dst ")
                .and_then(|rest| rest.strip_prefix(command))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
        }
        if taking {
            lines.push(line.strip_prefix("Usage: ").unwrap_or(line.trim_start()));
        }
    }
    let mut about: Vec<&str> = Vec::new();
    let mut taking = false;
    for line in commands.lines() {
        if !line.starts_with("   ") {
            taking = line
                .strip_prefix("  ")
                .and_then(|rest| rest.strip_prefix(command))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
        }
        if taking {
            about.push(line);
        }
    }
    if about.is_empty() {
        return None;
    }
    if lines.is_empty() {
        lines.push("");
    }
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate() {
        let start = if index == 0 { "Usage: " } else { "       " };
        if line.is_empty() {
            text.push_str(&format!("{start}dst {command} <file.dst>\n"));
        } else if line.starts_with("dst ") {
            text.push_str(&format!("{start}{line}\n"));
        } else {
            text.push_str(&format!("{start}    {line}\n"));
        }
    }
    text.push('\n');
    for line in about {
        text.push_str(line);
        text.push('\n');
    }
    Some(text)
}

/// Where `dst build --output <path>` writes the program.
static OUTPUT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn main() -> ExitCode {
    destrier::diagnostic::explain_crashes();
    // How `dst debug` builds the program it debugs.
    if std::env::var("DESTRIER_PROBES").is_ok_and(|probes| probes == "debug") {
        destrier::probes::set_mode(destrier::probes::Mode::Debug);
    }
    // Every program built for Android and run here, for the test suites on
    // a Linux that runs Android programs (docs/tools/phones.md): `x86_64`, or
    // `arm64` on an ARM Linux.
    if let Ok(abi) = std::env::var("DESTRIER_RUN_ON_ANDROID") {
        let abi = if abi == "arm64" {
            destrier::android::Abi::Arm64
        } else {
            destrier::android::Abi::X86_64
        };
        driver::cross_build_for_android(abi);
    }
    run_with(std::env::args().skip(1).collect())
}

/// Where `dst coverage --lcov <file>` writes its LCOV report.
static LCOV_FILE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
/// Where `dst coverage --html <folder>` writes its HTML report.
static HTML_FOLDER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `dst coverage [--lcov file] [--html folder] app.dst [arguments]`: runs
/// the program with a counter on each line of code, then reports the lines
/// that ran.
fn coverage_command(arguments: &[String]) -> ExitCode {
    let mut rest = arguments.to_vec();
    while let Some(option) = rest
        .first()
        .filter(|argument| *argument == "--lcov" || *argument == "--html")
        .cloned()
    {
        let Some(value) = rest.get(1).cloned() else {
            eprintln!(
                "error: `{option}` needs a {}",
                if option == "--lcov" { "file" } else { "folder" }
            );
            return ExitCode::from(2);
        };
        let _ = if option == "--lcov" {
            LCOV_FILE.set(value)
        } else {
            HTML_FOLDER.set(value)
        };
        rest.drain(..2);
    }
    if rest.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    destrier::probes::set_mode(destrier::probes::Mode::Coverage);
    run_with(std::iter::once("run".to_string()).chain(rest).collect())
}

/// `dst docs [file.dst or folder] [--output folder]`
fn write_docs(arguments: &[String]) -> ExitCode {
    let mut path = None;
    let mut output = "docs-html".to_string();
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--output" | "-o" => match rest.next() {
                Some(folder) => output = folder.clone(),
                None => {
                    eprintln!("error: `{argument}` needs a folder");
                    return ExitCode::from(2);
                }
            },
            other if path.is_none() && !other.starts_with('-') => path = Some(other.to_string()),
            other => {
                eprintln!("error: unexpected `{other}`\n");
                eprint!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let path = path.unwrap_or_else(|| ".".to_string());
    let output = std::path::Path::new(&output);
    match destrier::document::write(std::path::Path::new(&path), output) {
        Ok(0) => {
            println!("nothing to document: no file declares anything public");
            ExitCode::SUCCESS
        }
        Ok(_) => {
            println!("wrote {}", shown_path(&output.join("index.html")));
            ExitCode::SUCCESS
        }
        Err(problem) => {
            eprintln!("error: {problem}");
            ExitCode::FAILURE
        }
    }
}

/// Whether Ctrl-C (SIGINT) ended the program.
fn interrupted(status: &std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal() == Some(2)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

/// Makes `dst` ignore Ctrl-C (SIGINT) while `child` runs, and the child
/// take it as usual.
#[cfg(not(unix))]
fn ignore_interrupts(_child: &mut std::process::Command) {
    // Windows sends Ctrl-C to the whole console: the program gets it too.
}

#[cfg(unix)]
fn ignore_interrupts(child: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe extern "C" {
        fn signal(signal: i32, handler: usize) -> usize;
    }
    const SIGINT: i32 = 2;
    const DEFAULT: usize = 0;
    const IGNORE: usize = 1;
    // SAFETY: `signal` with the default and ignore dispositions; in the
    // child, between fork and exec, it is async-signal-safe.
    unsafe {
        if signal(SIGINT, IGNORE) == IGNORE {
            return; // started to run in the background: so is the program
        }
        child.pre_exec(|| {
            signal(SIGINT, DEFAULT);
            Ok(())
        });
    }
}

/// After a run with coverage probes: prints the summary on standard error
/// and writes the LCOV file asked for.
fn report_coverage(
    program: &destrier::syntax::Program,
    source: &SourceMap,
    counts: &std::path::Path,
) -> Result<(), String> {
    let lines = destrier::probes::Lines::of(program, source);
    let text = std::fs::read_to_string(counts).unwrap_or_default();
    let coverage = destrier::coverage::Coverage::read(&lines, source, &text);
    eprint!("\n{}", coverage.summary());
    if let Some(file) = LCOV_FILE.get() {
        std::fs::write(file, coverage.lcov())
            .map_err(|error| format!("cannot write `{file}`: {error}"))?;
        eprintln!("wrote {file}");
    }
    if let Some(folder) = HTML_FOLDER.get() {
        let folder = std::path::Path::new(folder);
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("cannot create `{}`: {error}", shown_path(folder)))?;
        for (name, page) in coverage.html() {
            let path = folder.join(name);
            std::fs::write(&path, page)
                .map_err(|error| format!("cannot write `{}`: {error}", shown_path(&path)))?;
        }
        eprintln!("wrote {}", shown_path(&folder.join("index.html")));
    }
    Ok(())
}

/// `dst admin user add app.dst <name>`: builds the program as one that adds
/// the account, and runs it.
fn admin_command(arguments: &[String]) -> ExitCode {
    let [what, action, path, name] = arguments else {
        eprintln!("error: write `dst admin user add <file.dst> <name>`");
        return ExitCode::from(2);
    };
    if what != "user" || action != "add" {
        eprintln!("error: write `dst admin user add <file.dst> <name>`");
        return ExitCode::from(2);
    }
    let password = match std::env::var("DESTRIER_ADMIN_PASSWORD") {
        Ok(password) => password,
        Err(_) => match ask_password() {
            Some(password) => password,
            None => {
                eprintln!("error: no password given");
                return ExitCode::FAILURE;
            }
        },
    };
    if password.chars().count() < 8 {
        eprintln!("error: a password needs at least 8 characters");
        return ExitCode::FAILURE;
    }
    // SAFETY: the tool runs one thread here, before the program starts.
    unsafe {
        std::env::set_var("DESTRIER_ADMIN_NAME", name);
        std::env::set_var("DESTRIER_ADMIN_PASSWORD", password);
    }
    run_with(vec!["admin-account".to_string(), path.clone()])
}

/// Asks for a password on the terminal, twice, without showing it.
fn ask_password() -> Option<String> {
    use std::io::{BufRead, Write};
    let terminal = std::io::IsTerminal::is_terminal(&std::io::stdin());
    let echo = |on: bool| {
        if terminal {
            let _ = std::process::Command::new("stty")
                .arg(if on { "echo" } else { "-echo" })
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    };
    let read = |prompt: &str| -> Option<String> {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        echo(false);
        let mut line = String::new();
        let got = std::io::stdin().lock().read_line(&mut line);
        echo(true);
        if terminal {
            eprintln!();
        }
        got.ok().filter(|count| *count > 0)?;
        Some(line.trim_end_matches(['\n', '\r']).to_string())
    };
    let first = read("Password: ")?;
    if terminal {
        let second = read("Again: ")?;
        if first != second {
            eprintln!("error: the passwords differ");
            return None;
        }
    }
    Some(first)
}

/// `dst build --target web app.dst`: the page in `app-web/`.
fn build_page(path: &str, options: destrier::frontend::StaticOptions) -> ExitCode {
    let folder = match OUTPUT.get() {
        Some(output) => output.into(),
        None => destrier::frontend::default_folder(path),
    };
    match destrier::frontend::build_static(path, &folder, options) {
        Ok(built) => {
            for note in &built.notes {
                eprintln!("{note}");
            }
            println!("built {}", shown_path(&folder));
            ExitCode::SUCCESS
        }
        Err(report) => {
            eprint!("{report}");
            ExitCode::FAILURE
        }
    }
}

/// Runs what was asked: one function for each command.
fn run_with(mut arguments: Vec<String>) -> ExitCode {
    if let Some(code) = help_asked(&arguments).or_else(|| take_output(&mut arguments)) {
        return code;
    }
    let command = arguments.first().map_or("", String::as_str);
    // What programs speak to, rather than people: no download on the way.
    match command {
        "lsp" => return ended("language server", destrier::server::run()),
        // Commands may download the packages the program uses.
        _ => destrier::packages::allow_downloads(true),
    }
    let rest = arguments.get(1..).unwrap_or_default();
    match command {
        "add" => package_commands::add(rest),
        "remove" => package_commands::remove(rest),
        "update" => package_commands::update(rest),
        "format" => format_files(rest),
        "fix" => fix_files(rest),
        "build" if rest.iter().any(|argument| argument == "--target") => build_for_target(rest),
        "admin" => admin_command(rest),
        "dev" => dev::run(rest),
        "new" => new_project::run(rest),
        "repl" => repl::run(),
        "docs" => write_docs(rest),
        "bundle" => bundle::run(rest),
        "coverage" => coverage_command(rest),
        "debug" => ended("debugger", destrier::debug::run()),
        "migrations" => make_migrations(rest),
        _ => program_command(&arguments),
    }
}

/// How a command that speaks with an editor ended.
fn ended<E: std::fmt::Display>(name: &str, result: Result<(), E>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {name}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Prints the usage of a command, when that is what was asked.
fn help_asked(arguments: &[String]) -> Option<ExitCode> {
    // `dst build --help`, `dst help build`: the command's own usage. After
    // `dst run file.dst`, `--help` is the program's.
    let asks_help = |argument: &String| argument == "--help" || argument == "-h";
    let wanted = match arguments {
        [help, command] if help == "help" => Some(command),
        [command, first, ..] if command == "run" => asks_help(first).then_some(command),
        [command, rest @ ..] if rest.iter().any(asks_help) => Some(command),
        _ => None,
    };
    wanted.map(|command| match command_help(command) {
        Some(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("error: unknown command `{command}`\n");
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
    })
}

/// Keeps where `dst build` is to write the program, and takes it out of
/// `arguments`; how `dst` ends when it is not written well.
fn take_output(arguments: &mut Vec<String>) -> Option<ExitCode> {
    // `dst build --output bin/app app.dst` (or `-o`).
    if arguments.first().is_some_and(|command| command == "build")
        && let Some(at) = arguments
            .iter()
            .position(|argument| argument == "--output" || argument == "-o")
    {
        let Some(value) = arguments.get(at + 1).cloned() else {
            eprintln!("error: `{}` needs a path", arguments[at]);
            return Some(ExitCode::from(2));
        };
        if OUTPUT.set(value).is_err() {
            eprintln!("error: give `--output` once");
            return Some(ExitCode::from(2));
        }
        arguments.drain(at..at + 2);
    }
    None
}

/// `dst build --target web app.dst`: a page, or a program for another system.
fn build_for_target(arguments: &[String]) -> ExitCode {
    let mut rest: Vec<&String> = arguments.iter().collect();
    let mut target = None;
    if let Some(at) = rest.iter().position(|argument| *argument == "--target") {
        target = rest.get(at + 1).map(|name| name.as_str());
        rest.drain(at..(at + 2).min(rest.len()));
    }
    let options = match static_options(&mut rest, target) {
        Ok(options) => options,
        Err(code) => return code,
    };
    let native = |path: &String| program_command(&["build".to_string(), path.clone()]);
    match (target, rest.as_slice()) {
        (Some("web"), [path]) => build_page(path, options),
        (Some("native"), [path]) => native(path),
        // A Windows program built on Linux or macOS, with MinGW-w64.
        (Some("windows"), [path]) => {
            driver::cross_build_for_windows();
            native(path)
        }
        // A program for Android phones (or, `android-x86_64`, the
        // emulator), with the Android NDK.
        (Some(target), [path]) if destrier::android::Abi::from_target(target).is_some() => {
            if let Some(abi) = destrier::android::Abi::from_target(target) {
                driver::cross_build_for_android(abi);
            }
            native(path)
        }
        // A program for iPhones and iPads (or, `ios-simulator`, the
        // simulator), with Xcode on a Mac.
        (Some(target), [path]) if destrier::ios::Platform::from_target(target).is_some() => {
            if let Some(platform) = destrier::ios::Platform::from_target(target) {
                driver::cross_build_for_ios(platform);
            }
            native(path)
        }
        (Some(other), _)
            if !["web", "native", "windows"].contains(&other)
                && destrier::android::Abi::from_target(other).is_none()
                && destrier::ios::Platform::from_target(other).is_none() =>
        {
            eprintln!(
                "error: unknown target `{other}`: use `web`, `native`, `windows`, `android`, \
                 `android-x86_64`, `ios` or `ios-simulator`"
            );
            ExitCode::from(2)
        }
        _ => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Takes the settings of a static site out of a build's arguments.
fn static_options(
    rest: &mut Vec<&String>,
    target: Option<&str>,
) -> Result<destrier::frontend::StaticOptions, ExitCode> {
    // Where the pages' fetches are answered while they are rendered.
    let mut source = None;
    while let Some(found) = rest
        .iter()
        .position(|argument| *argument == "--api" || *argument == "--data")
    {
        let Some(value) = rest.get(found + 1) else {
            eprintln!("error: `{}` needs a value", rest[found]);
            return Err(ExitCode::from(2));
        };
        if source.is_some() {
            eprintln!("error: give either `--api <url>` or `--data <folder>`, once");
            return Err(ExitCode::from(2));
        }
        source = Some(if rest[found] == "--api" {
            destrier::frontend::Source::Api(value.to_string())
        } else {
            destrier::frontend::Source::Data(value.into())
        });
        rest.drain(found..found + 2);
    }
    let mut site = None;
    if let Some(found) = rest.iter().position(|argument| *argument == "--site") {
        let Some(value) = rest.get(found + 1) else {
            eprintln!("error: `--site` needs a value");
            return Err(ExitCode::from(2));
        };
        site = Some(value.to_string());
        rest.drain(found..found + 2);
    }
    let copy_data = rest.iter().any(|argument| *argument == "--copy-data");
    rest.retain(|argument| *argument != "--copy-data");
    if (source.is_some() || site.is_some() || copy_data) && target != Some("web") {
        eprintln!("error: `--api`, `--data`, `--copy-data` and `--site` are for `--target web`");
        return Err(ExitCode::from(2));
    }
    Ok(destrier::frontend::StaticOptions {
        source,
        site,
        copy_data,
    })
}

/// The commands on a whole program: `check`, `run`, `build`, `test` and the
/// others that read it, and `--version`.
fn program_command(arguments: &[String]) -> ExitCode {
    // `dst test [path] [--match words] [--jobs n]`: the program written to
    // run the tests found, from the folder they are below.
    let mut testing: Option<Testing> = None;
    let test_path: String;
    if let Some(command @ ("test" | "bench")) = arguments.first().map(String::as_str) {
        let mark = if command == "test" {
            "test"
        } else {
            "benchmark"
        };
        match test_options(mark, &arguments[1..]) {
            Ok(asked) => {
                let found = &asked.found;
                for skipped in &found.skipped {
                    eprintln!("warning: {skipped}");
                }
                if found.tests.is_empty() {
                    println!("no {mark}s found (a {mark} is a function marked `@{mark}`)");
                    return ExitCode::SUCCESS;
                }
                test_path = found
                    .root
                    .join(destrier::testing::ENTRY)
                    .display()
                    .to_string();
                testing = Some(asked);
            }
            Err(code) => return code,
        }
    } else {
        test_path = String::new();
    }
    let (command, path) = match arguments {
        _ if testing.is_some() => (arguments[0].as_str(), test_path.as_str()),
        [flag] if flag == "--help" || flag == "-h" || flag == "help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        [flag] if flag == "--version" || flag == "-V" || flag == "version" => {
            // Nightly builds say which commit they were built from.
            match option_env!("DESTRIER_BUILD") {
                Some(build) if !build.is_empty() => {
                    println!("dst {} ({build})", env!("CARGO_PKG_VERSION"))
                }
                _ => println!("dst {}", env!("CARGO_PKG_VERSION")),
            }
            return ExitCode::SUCCESS;
        }
        [command, path] => (command.as_str(), path.as_str()),
        // `dst run file.dst a b` passes `a b` to the program.
        [command, path, ..] if command == "run" => (command.as_str(), path.as_str()),
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if !matches!(
        command,
        "check"
            | "graph"
            | "parse"
            | "tokens"
            | "build"
            | "run"
            | "llvm"
            | "migrate"
            | "openapi"
            | "admin-account"
            | "test"
            | "bench"
    ) {
        eprintln!("error: unknown command `{command}`\n");
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    let text = match &testing {
        Some(asked) => Ok(destrier::testing::program_text(
            &asked.found.tests,
            asked.measured.is_some(),
        )),
        // What `dst repl` compiles is in a file of its own, but imports from
        // the current folder.
        None => match std::env::var_os("DESTRIER_SESSION") {
            Some(session) => std::fs::read_to_string(session),
            None => std::fs::read_to_string(path),
        },
    };
    let text = match text {
        Ok(text) => text,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };
    if command == "tokens" || command == "parse" {
        return single_file(command, &SourceMap::single(SourceFile::new(path, text)));
    }

    // The other commands work on the whole program: the entry script and
    // the files it imports.
    let started = std::time::Instant::now();
    let loaded = match &testing {
        Some(asked) => modules::load_tests(path, text, &asked.found.root),
        // A module of a project is looked at as the program sees it.
        None if matches!(command, "check" | "graph") => {
            let root = destrier::testing::root_of(std::path::Path::new(path));
            modules::load_with(path, text, &root, &|file| std::fs::read_to_string(file))
        }
        None => modules::load(path, text),
    };
    let (mut program, mut source) = match loaded {
        Ok(loaded) => (loaded.program, loaded.sources),
        Err((diagnostics, sources)) => {
            eprint!("{}", render_all(&diagnostics, &sources));
            return ExitCode::FAILURE;
        }
    };

    // Pages that servers build in (`Server(frontend = "web/app.dst")`).
    let pages = match destrier::frontend::frontends(&program, path) {
        Ok(pages) => pages,
        Err(diagnostics) => {
            eprint!("{}", render_all(&diagnostics, &source));
            return ExitCode::FAILURE;
        }
    };
    // The admin's page is built from the program as loaded.
    let builds_admin = destrier::admin_page::builds_page(&program);
    let loaded_program = builds_admin.then(|| program.clone());
    // Whether the server will serve files built in: the runtime starts
    // compiling before they are built.
    let serves_files = !pages.is_empty() || builds_admin;
    let embedded =
        |loaded_sources: &destrier::source::SourceMap| -> Result<Vec<(String, Vec<u8>)>, ExitCode> {
            // `dst dev` runs servers with a page that reloads itself.
            let reload = std::env::var("DESTRIER_DEV_RELOAD")
                .ok()
                .and_then(|port| port.parse().ok());
            let mut files = if pages.is_empty() {
                Vec::new()
            } else {
                destrier::frontend::embedded_files(&pages, reload).map_err(|report| {
                    eprint!("{report}");
                    ExitCode::FAILURE
                })?
            };
            if let Some(loaded) = &loaded_program {
                let admin = destrier::admin_page::embedded_files(loaded, loaded_sources, reload);
                files.extend(admin.map_err(|report| {
                    eprint!("{report}");
                    ExitCode::FAILURE
                })?);
            }
            // (`dst dev` rebuilds on each save, for one browser.)
            Ok(if reload.is_some() {
                files
            } else {
                destrier::frontend::with_packed(files)
            })
        };

    if command == "migrate" {
        // A program that applies the migrations and does nothing else.
        let mut any = false;
        for migrations in &mut program.migrations {
            if !migrations.files.is_empty() {
                migrations.run = true;
                migrations.report = true;
                any = true;
            }
        }
        if !any {
            println!(
                "no database of `{path}` has migrations: write the first with `dst migrations make {path}`"
            );
            return ExitCode::SUCCESS;
        }
        let (statements, items) = std::mem::take(&mut program.items)
            .into_iter()
            .partition(|item| matches!(item, destrier::syntax::Item::Statement(_)));
        program.items = items;
        program.set_aside = statements;
    }
    if command == "admin-account"
        && let Err(problem) = destrier::web::admin::adding_account(&mut program, &mut source)
    {
        eprintln!("error: {problem}");
        return ExitCode::FAILURE;
    }
    let (mut checked, diagnostics) = json::check(&mut program, &mut source);
    if !diagnostics.is_empty() {
        eprint!("{}", render_all(&diagnostics, &source));
        return ExitCode::FAILURE;
    }
    driver::timed("program: loaded and checked", started);
    lift::lift(&mut program, &mut checked);
    driver::timed("program: lifted", started);
    // What the program is made from, for the cache: its files as checked.
    // `migrate` and `admin-account` change it, and are not kept.
    let key = matches!(command, "build" | "run" | "test" | "bench").then(|| {
        let mut parts: Vec<&[u8]> = vec![b"program", destrier::probes::mode_key()];
        let bases: Vec<[u8; 8]> = source
            .files
            .iter()
            .map(|file| (file.base as u64).to_le_bytes())
            .collect();
        for (file, base) in source.files.iter().zip(&bases) {
            parts.push(file.name.as_bytes());
            parts.push(base);
            parts.push(file.text.as_bytes());
        }
        parts.extend(destrier::assets::contents(&checked));
        driver::cache_key(&parts)
    });
    // A program kept in the cache was checked when it was built.
    let kept = key.is_some_and(driver::program_cached);
    if !kept
        && matches!(
            command,
            "build" | "run" | "test" | "bench" | "migrate" | "admin-account" | "llvm"
        )
    {
        destrier::early::read_early(&mut program, &mut checked);
    }
    if !kept && destrier::sql::uses_databases(&checked) {
        let program_graph = graph::build(&program, &checked);
        let problems = destrier::sql::atomic_problems(&program_graph);
        if !problems.is_empty() {
            eprint!("{}", render_all(&problems, &source));
            return ExitCode::FAILURE;
        }
        // Code generation needs the same graph.
        if matches!(
            command,
            "build" | "run" | "test" | "bench" | "migrate" | "admin-account"
        ) {
            graph::keep(&program, &checked, program_graph);
        }
    }
    driver::timed("program: atomic blocks checked", started);
    let ready = Ready {
        program: &program,
        checked: &checked,
        source: &source,
        key,
        serves_files,
    };
    match command {
        "check" => {
            if let Some(loaded) = &loaded_program
                && let Err(report) = destrier::admin_page::check(loaded, &source)
            {
                eprint!("{report}");
                return ExitCode::FAILURE;
            }
            print!("{}", checked.summary);
            ExitCode::SUCCESS
        }
        "openapi" => print_openapi(&program, path),
        "graph" => {
            let program_graph = graph::build(&program, &checked);
            print!("{}", graph::print(&program_graph, &source));
            ExitCode::SUCCESS
        }
        "llvm" => match driver::llvm_ir(&program, &checked) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => report(error, &source),
        },
        "build" => ready.build(path, &embedded),
        // `run`, `migrate` and the others.
        _ => ready.run(
            command,
            arguments.get(2..).unwrap_or_default(),
            &testing,
            &embedded,
        ),
    }
}

/// Says why a build failed.
fn report(error: BuildError, source: &SourceMap) -> ExitCode {
    match error {
        BuildError::Program(diagnostic) => eprint!("{}", render_all(&[diagnostic], source)),
        BuildError::Tool(message) => eprintln!("error: {message}"),
    }
    ExitCode::FAILURE
}

/// `dst openapi`: the document of the program's server, or of each of them.
fn print_openapi(program: &destrier::syntax::Program, path: &str) -> ExitCode {
    match program.openapi.as_slice() {
        [] => {
            eprintln!("error: `{path}` declares no web server (`app = Server(...)`)");
            ExitCode::FAILURE
        }
        [(_, document)] => {
            println!("{}", pretty_json(document));
            ExitCode::SUCCESS
        }
        documents => {
            // Several servers: one document each, by name.
            let mut all = serde_json::Map::new();
            for (name, document) in documents {
                let value = serde_json::from_str(document).unwrap_or(serde_json::Value::Null);
                all.insert(name.clone(), value);
            }
            println!(
                "{}",
                pretty_json(&serde_json::Value::Object(all).to_string())
            );
            ExitCode::SUCCESS
        }
    }
}

/// A checked program, ready to be compiled.
struct Ready<'a> {
    program: &'a destrier::syntax::Program,
    checked: &'a destrier::checker::Checked,
    source: &'a SourceMap,
    /// What names it in the cache, for the commands that keep it there.
    key: Option<u64>,
    /// Whether its server serves files built in.
    serves_files: bool,
}

impl Ready<'_> {
    /// `dst build`: writes the program beside where `dst` runs.
    fn build(&self, path: &str, embedded: &Embedded) -> ExitCode {
        let stem = std::path::Path::new(path)
            .file_stem()
            .map_or_else(|| "program".into(), |stem| stem.to_owned());
        let mut output = match OUTPUT.get() {
            Some(output) => output.into(),
            None => std::env::var_os("DESTRIER_DEV_OUTPUT").unwrap_or(stem),
        };
        // `--output bin/app` makes `bin` when it is missing.
        if let Some(folder) = std::path::Path::new(&output).parent()
            && !folder.as_os_str().is_empty()
            && let Err(error) = std::fs::create_dir_all(folder)
        {
            eprintln!("error: cannot create `{}`: {error}", shown_path(folder));
            return ExitCode::FAILURE;
        }
        // Windows runs programs by their `.exe`.
        if driver::for_windows() && std::path::Path::new(&output).extension().is_none() {
            output.push(".exe");
        }
        let (files, compiled) = pages_beside_program(embedded, self);
        let files = match files {
            Ok(files) => files,
            Err(code) => return code,
        };
        if let Some(table) = std::env::var_os("DESTRIER_PROBES_LINES")
            && let Err(error) = std::fs::write(
                &table,
                destrier::debug::lines_table(self.program, self.source),
            )
        {
            eprintln!("error: cannot write the table of lines: {error}");
            return ExitCode::FAILURE;
        }
        match compiled.and_then(|compiled| {
            driver::link_program(&compiled, std::path::Path::new(&output), &files)
        }) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => report(error, self.source),
        }
    }

    /// Compiles the program in a folder of its own, and runs it there: the
    /// program itself, or its tests.
    fn run(
        &self,
        command: &str,
        arguments: &[String],
        testing: &Option<Testing>,
        embedded: &Embedded,
    ) -> ExitCode {
        let work = match driver::WorkDirectory::new() {
            Ok(work) => work,
            Err(error) => return report(error, self.source),
        };
        let executable = work.path.join(if cfg!(windows) {
            "program.exe"
        } else {
            "program"
        });
        let (files, compiled) = if command == "admin-account" {
            (
                Ok(Vec::new()),
                driver::compile_program(
                    self.program,
                    self.checked,
                    Some(self.source),
                    self.key,
                    false,
                ),
            )
        } else {
            pages_beside_program(embedded, self)
        };
        let files = match files {
            Ok(files) => files,
            Err(code) => return code,
        };
        if let Err(error) =
            compiled.and_then(|compiled| driver::link_program(&compiled, &executable, &files))
        {
            return report(error, self.source);
        }
        if let Some(asked) = testing {
            let tests = &asked.found.tests;
            let passed = match &asked.measured {
                None => destrier::testing::run(&executable, tests, asked.jobs, &work.path),
                Some(options) => {
                    match destrier::benchmarks::run(&executable, tests, options, &work.path) {
                        Ok(ran) => ran,
                        Err(problem) => {
                            eprintln!("error: {problem}");
                            false
                        }
                    }
                }
            };
            return if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        self.start(
            &executable,
            if command == "run" { arguments } else { &[] },
            &work.path,
        )
    }

    /// Runs the compiled program until it ends, and says how it did.
    fn start(
        &self,
        executable: &std::path::Path,
        arguments: &[String],
        work: &std::path::Path,
    ) -> ExitCode {
        let counts = work.join("coverage.txt");
        let mut child = std::process::Command::new(executable);
        destrier::driver::libraries_beside_dst(&mut child);
        child.args(arguments);
        let covering = destrier::probes::mode() == Some(destrier::probes::Mode::Coverage);
        if covering {
            child.env("DESTRIER_COVERAGE_FILE", &counts);
        }
        // Ctrl-C stops the program, not `dst`: a server ends, `with`
        // blocks close, counters are written. `dst` then reports them.
        ignore_interrupts(&mut child);
        let status = child.status();
        if covering
            && status.is_ok()
            && let Err(error) = report_coverage(self.program, self.source, &counts)
        {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
        match status {
            Ok(status) => match status.code() {
                // On Windows a crash ends a program with the exception's
                // code, such as 0xC0000005 for a bad memory access.
                Some(code) if !(0..=255).contains(&code) => {
                    eprintln!(
                        "error: the program crashed (exception {:#010x})",
                        code as u32
                    );
                    ExitCode::FAILURE
                }
                Some(code) => ExitCode::from(code as u8),
                None if interrupted(&status) => ExitCode::from(130),
                None => {
                    eprintln!("error: the program was stopped by a signal");
                    ExitCode::FAILURE
                }
            },
            Err(error) => {
                eprintln!("error: cannot run the compiled program: {error}");
                ExitCode::FAILURE
            }
        }
    }
}

/// The files a server serves from memory, `(served path, bytes)`, or how
/// building them failed (reported already).
type PageFiles = Result<Vec<(String, Vec<u8>)>, ExitCode>;

/// Builds a program's served files.
type Embedded<'a> = dyn Fn(&SourceMap) -> PageFiles + Sync + 'a;

/// Builds a server's pages (`embedded`: its frontend and admin) on a thread
/// of their own while the program itself compiles: neither waits for the
/// other, and only linking needs both.
fn pages_beside_program(
    embedded: &Embedded,
    ready: &Ready,
) -> (PageFiles, Result<driver::ProgramObject, BuildError>) {
    std::thread::scope(|scope| {
        let pages = scope.spawn(|| {
            let started = std::time::Instant::now();
            let files = embedded(ready.source);
            driver::timed("pages (frontend and admin)", started);
            files
        });
        let compiled = driver::compile_program(
            ready.program,
            ready.checked,
            Some(ready.source),
            ready.key,
            ready.serves_files,
        );
        let files = pages.join().unwrap_or_else(|_| {
            eprintln!("error: building the pages stopped unexpectedly");
            Err(ExitCode::FAILURE)
        });
        (files, compiled)
    })
}

/// What `dst test` or `dst bench` was asked.
struct Testing {
    found: destrier::testing::Found,
    /// How many tests run at once.
    jobs: usize,
    /// For `dst bench`.
    measured: Option<destrier::benchmarks::Options>,
}

/// The functions `dst test` or `dst bench` runs, those marked `mark`, and
/// how, from its arguments.
fn test_options(mark: &str, arguments: &[String]) -> Result<Testing, ExitCode> {
    let mut measured = (mark == "benchmark").then(destrier::benchmarks::Options::default);
    let mut path = None;
    let mut filter = None;
    let mut jobs = std::thread::available_parallelism().map_or(4, |count| count.get());
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--match" | "--jobs" | "--save" | "--compare"
                if argument == "--match" || (argument == "--jobs") == measured.is_none() =>
            {
                let Some(value) = rest.next() else {
                    eprintln!("error: `{argument}` needs a value");
                    return Err(ExitCode::from(2));
                };
                if argument == "--match" {
                    filter = Some(value.clone());
                } else if let Some(measured) = &mut measured {
                    let kept = if argument == "--save" {
                        &mut measured.save
                    } else {
                        &mut measured.compare
                    };
                    *kept = Some(value.clone());
                } else {
                    match value.parse::<usize>() {
                        Ok(count) if count > 0 => jobs = count,
                        _ => {
                            eprintln!("error: `--jobs` takes a number of tests, 1 or more");
                            return Err(ExitCode::from(2));
                        }
                    }
                }
            }
            other if path.is_none() && !other.starts_with("--") => path = Some(other.to_string()),
            other => {
                eprintln!("error: unexpected `{other}`\n");
                eprint!("{USAGE}");
                return Err(ExitCode::from(2));
            }
        }
    }
    let path = path.unwrap_or_else(|| ".".to_string());
    match destrier::testing::discover(std::path::Path::new(&path), filter.as_deref(), mark) {
        Ok(found) => Ok(Testing {
            found,
            jobs,
            measured,
        }),
        Err(problem) => {
            eprintln!("error: {problem}");
            Err(ExitCode::from(2))
        }
    }
}

/// `tokens` and `parse` look at the one file given, without its imports.
fn single_file(command: &str, source: &SourceMap) -> ExitCode {
    let file = source.entry();
    if command == "tokens" {
        let (tokens, diagnostics) = lexer::lex(&file.text);
        for token in &tokens {
            let (line, column) = file.line_column(token.span.start);
            println!("{line}:{column} {token}");
        }
        if !diagnostics.is_empty() {
            eprint!("{}", render_all(&diagnostics, source));
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    let (program, diagnostics) = parser::parse_program(&file.text);
    if !diagnostics.is_empty() {
        eprint!("{}", render_all(&diagnostics, source));
        return ExitCode::FAILURE;
    }
    print!("{}", tree::print_program(&program));
    ExitCode::SUCCESS
}

/// `dst format [--check] paths...`
fn format_files(arguments: &[String]) -> ExitCode {
    let check = arguments.iter().any(|argument| argument == "--check");
    let paths: Vec<&String> = arguments
        .iter()
        .filter(|argument| *argument != "--check")
        .collect();
    if paths.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    let mut files = Vec::new();
    for path in paths {
        let path = std::path::Path::new(path);
        if path.is_dir() {
            collect_destrier_files(path, &mut files);
        } else {
            files.push(path.to_path_buf());
        }
    }
    let mut failed = false;
    let mut unformatted = false;
    for file in files {
        let shown = shown_path(&file);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("error: cannot read `{shown}`: {error}");
                failed = true;
                continue;
            }
        };
        let formatted = match format::format(&text) {
            Ok(formatted) => formatted,
            Err(diagnostics) => {
                let source = SourceMap::single(SourceFile::new(shown, text));
                eprint!("{}", render_all(&diagnostics, &source));
                failed = true;
                continue;
            }
        };
        if formatted == text {
            continue;
        }
        if check {
            println!("{shown}");
            unformatted = true;
        } else if let Err(error) = std::fs::write(&file, formatted) {
            eprintln!("error: cannot write `{shown}`: {error}");
            failed = true;
        }
    }
    if failed || unformatted {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `dst fix paths...`
fn fix_files(paths: &[String]) -> ExitCode {
    if paths.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    let mut files = Vec::new();
    for path in paths {
        let path = std::path::Path::new(path);
        if path.is_dir() {
            collect_files(path, &["dst", "md"], &mut files);
        } else {
            files.push(path.to_path_buf());
        }
    }
    let mut failed = false;
    for file in files {
        let shown = shown_path(&file);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("error: cannot read `{shown}`: {error}");
                failed = true;
                continue;
            }
        };
        let markdown = file.extension().is_some_and(|extension| extension == "md");
        if !markdown {
            // A file that does not parse cannot be fixed: say why, rather
            // than leave it as if it had nothing to fix.
            let (_, problems) = parser::parse_program(&text);
            if !problems.is_empty() {
                let source = SourceMap::single(SourceFile::new(shown.clone(), text));
                eprint!("{}", render_all(&problems, &source));
                eprintln!("error: `{shown}` was not fixed: it does not parse");
                failed = true;
                continue;
            }
        }
        let (fixed, count) = if markdown {
            destrier::fix::fix_markdown(&file, &text)
        } else {
            destrier::fix::fix_destrier(&file, &text)
        };
        if count == 0 || fixed == text {
            continue;
        }
        match std::fs::write(&file, fixed) {
            Ok(()) => println!("{shown}: {count} fixed"),
            Err(error) => {
                eprintln!("error: cannot write `{shown}`: {error}");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Every `.dst` file under `directory`, in a stable order.
fn collect_destrier_files(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    collect_files(directory, &[modules::EXTENSION], files);
}

/// Every file under `directory` with one of `extensions`, in a stable order.
fn collect_files(
    directory: &std::path::Path,
    extensions: &[&str],
    files: &mut Vec<std::path::PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files(&path, extensions, files);
        } else if path
            .extension()
            .is_some_and(|extension| extensions.iter().any(|wanted| extension == *wanted))
        {
            files.push(path);
        }
    }
}

/// `dst migrations make [--name label] file.dst`
fn make_migrations(arguments: &[String]) -> ExitCode {
    let mut label = None;
    let mut path = None;
    let mut rest = arguments.iter();
    let Some(sub) = rest.next().filter(|sub| *sub == "make") else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    let _ = sub;
    while let Some(argument) = rest.next() {
        if argument == "--name" {
            match rest.next() {
                Some(name) => label = Some(name.clone()),
                None => {
                    eprint!("{USAGE}");
                    return ExitCode::from(2);
                }
            }
        } else if path.is_none() {
            path = Some(argument.clone());
        } else {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    let Some(path) = path else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    if let Some(label) = &label
        && !label
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        eprintln!("error: a migration's name holds letters, digits and `_` only");
        return ExitCode::from(2);
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };
    let mut program = match modules::load(&path, text) {
        Ok(loaded) => loaded.program,
        Err((diagnostics, sources)) => {
            eprint!("{}", render_all(&diagnostics, &sources));
            return ExitCode::FAILURE;
        }
    };
    // The admin adds its accounts table (and its history's) to the database
    // it shows, which the migrations then make like any table.
    if let Some(admin) = destrier::web::admin::admin_database(&program) {
        let own = destrier::web::admin::own_tables(&program);
        for migrations in &mut program.migrations {
            if migrations.database == admin {
                destrier::web::admin::add_own_tables(&mut migrations.declared, &own);
            }
        }
    }
    // So do servers keeping their jobs in a database.
    for database in destrier::web::generate::job_databases(&program) {
        for migrations in &mut program.migrations {
            if migrations.database == database {
                destrier::web::generate::add_job_tables_to(&mut migrations.declared);
            }
        }
    }
    if program.migrations.is_empty() {
        println!("`{path}` declares no database");
        return ExitCode::SUCCESS;
    }
    let mut ask = |question: &str| -> bool {
        use std::io::Write;
        eprint!("{question} [y/N] ");
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            eprintln!();
            return false;
        }
        matches!(answer.trim(), "y" | "Y" | "yes" | "Yes")
    };
    for migrations in &program.migrations {
        let number = migrations
            .files
            .iter()
            .filter_map(|file| {
                file.name
                    .split('_')
                    .next()
                    .and_then(|digits| digits.parse::<usize>().ok())
            })
            .max()
            .unwrap_or(0)
            + 1;
        let planned = destrier::sql::make::plan(
            &migrations.state,
            &migrations.declared,
            number,
            label.as_deref(),
            &mut ask,
        );
        if planned.is_empty() {
            println!("{}: no changes", migrations.short);
            continue;
        }
        if let Err(error) = std::fs::create_dir_all(&migrations.folder) {
            eprintln!(
                "error: cannot create `{}`: {error}",
                shown_path(&migrations.folder)
            );
            return ExitCode::FAILURE;
        }
        for file in planned {
            let target = migrations
                .folder
                .join(format!("{}.{}", file.name, modules::EXTENSION));
            if let Err(error) = std::fs::write(&target, &file.text) {
                eprintln!("error: cannot write `{}`: {error}", shown_path(&target));
                return ExitCode::FAILURE;
            }
            println!("{}: wrote {}", migrations.short, shown_path(&target));
            if file.todo {
                println!("  replace each TODO_ value in it with the value existing rows get");
            }
        }
    }
    ExitCode::SUCCESS
}

/// JSON text, indented.
fn pretty_json(text: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(value) => serde_json::to_string_pretty(&value).unwrap_or_else(|_| text.to_string()),
        Err(_) => text.to_string(),
    }
}
