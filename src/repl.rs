//! `dst repl`: what is typed runs at once, with everything typed before it
//! in scope.
//!
//! Each entry is compiled with the session so far: a whole program, which
//! runs from its start. The declarations and bindings typed before come
//! first and run again; other statements (`print(...)`, a `for`) ran once
//! and are not kept. What the program prints before it reaches the entry is
//! not shown. The program is built for the debugger (`destrier::debug`),
//! which stops after the entry and sends the values of the bindings: that is
//! how a value without a `to_string` is shown too.

use destrier::debug;
use destrier::debug_values::Tree;
use destrier::parser;
use destrier::syntax::{Item, Statement};
use std::io::{BufRead, BufReader, IsTerminal, Read, Write};
use std::process::{ExitCode, Stdio};

/// The name errors give the session's program.
const NAME: &str = "session.dst";

const HELP: &str = "\
Type a value, a binding, a declaration or any statement: it runs at once.
What is not finished goes on with the next line.

  :type <value>   the type of a value
  :show           the declarations and bindings kept so far
  :save <file>    write them to a file
  :forget <name>  leave one out
  :clear          leave all out
  :help           this text
  :quit           leave (or Ctrl-D)

The bindings kept run again with each entry: one that reads a file reads it
again. Other statements run once.
";

#[derive(Clone, PartialEq)]
enum Kind {
    Import,
    Declaration,
    Binding,
    /// Runs once: a value, a `print`, a loop.
    Once,
}

/// One thing typed.
#[derive(Clone, PartialEq)]
struct Entry {
    kind: Kind,
    /// What it declares, if anything.
    name: String,
    text: String,
}

#[derive(Default)]
struct Session {
    kept: Vec<Entry>,
}

pub fn run() -> ExitCode {
    let mut session = Session::default();
    if !std::io::stdin().is_terminal() {
        // Entries from a file or a pipe: no prompt.
        let mut entry = String::new();
        for line in std::io::stdin().lines().map_while(Result::ok) {
            entry.push_str(&line);
            entry.push('\n');
            if unfinished(&entry) {
                continue;
            }
            if !session.take(std::mem::take(&mut entry).trim_end()) {
                return ExitCode::SUCCESS;
            }
        }
        if !entry.trim().is_empty() {
            session.take(entry.trim_end());
        }
        return ExitCode::SUCCESS;
    }
    let mut editor = match rustyline::DefaultEditor::new() {
        Ok(editor) => editor,
        Err(error) => {
            eprintln!("error: cannot read the terminal: {error}");
            return ExitCode::FAILURE;
        }
    };
    let history = destrier::driver::cache_folder().map(|folder| folder.join("repl-history"));
    if let Some(history) = &history {
        let _ = editor.load_history(history);
    }
    println!(
        "dst {}: type `:help` for help, `:quit` to leave",
        env!("CARGO_PKG_VERSION")
    );
    let mut entry = String::new();
    loop {
        let prompt = if entry.is_empty() { "> " } else { "  " };
        match editor.readline(prompt) {
            Ok(line) => {
                // An empty line ends an entry that is not finished: its
                // errors are then shown.
                let ends = line.trim().is_empty() && !entry.is_empty();
                entry.push_str(&line);
                entry.push('\n');
                if !ends && unfinished(&entry) {
                    continue;
                }
                let whole = std::mem::take(&mut entry);
                let whole = whole.trim_end();
                if whole.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(whole);
                if !session.take(whole) {
                    break;
                }
            }
            // Ctrl-C drops what is being typed.
            Err(rustyline::error::ReadlineError::Interrupted) => entry.clear(),
            Err(_) => break,
        }
    }
    if let Some(history) = &history {
        if let Some(folder) = history.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let _ = editor.save_history(history);
    }
    ExitCode::SUCCESS
}

/// Whether more lines are to come: a bracket is open, or the last line ends
/// with an operator.
fn unfinished(entry: &str) -> bool {
    use destrier::lexer::TokenKind;
    if entry.trim_start().starts_with(':') {
        return false;
    }
    let (tokens, _) = destrier::lexer::lex(entry);
    let mut open = 0;
    let mut last = None;
    for token in &tokens {
        match token.kind {
            TokenKind::LeftBrace | TokenKind::LeftParenthesis | TokenKind::LeftBracket => open += 1,
            TokenKind::RightBrace | TokenKind::RightParenthesis | TokenKind::RightBracket => {
                open -= 1;
            }
            _ => {}
        }
        if !matches!(token.kind, TokenKind::Newline | TokenKind::EndOfFile) {
            last = Some(&token.kind);
        }
    }
    // An annotation goes with the function on the next line.
    let annotation = entry
        .trim_end()
        .lines()
        .last()
        .is_some_and(|line| line.starts_with('@'));
    open > 0
        || annotation
        || matches!(
            last,
            Some(
                TokenKind::Equal
                    | TokenKind::Plus
                    | TokenKind::Minus
                    | TokenKind::Star
                    | TokenKind::Comma
                    | TokenKind::Dot
            )
        )
}

impl Session {
    /// Runs what was typed. False when it asks to leave.
    fn take(&mut self, typed: &str) -> bool {
        if let Some(command) = typed.trim().strip_prefix(':') {
            let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
            return self.command(name, rest.trim());
        }
        let entries = match entries(typed) {
            Ok(entries) => entries,
            Err(problems) => {
                eprint!("{problems}");
                return true;
            }
        };
        for entry in entries {
            if !self.enter(entry) {
                break;
            }
        }
        true
    }

    fn command(&mut self, name: &str, rest: &str) -> bool {
        match name {
            "quit" | "q" | "exit" => return false,
            "help" | "h" | "?" => print!("{HELP}"),
            "show" => print!("{}", self.program()),
            "clear" => self.kept.clear(),
            "forget" => {
                let before = self.kept.len();
                self.kept.retain(|entry| entry.name != rest);
                if self.kept.len() == before {
                    eprintln!("error: nothing called `{rest}` is kept");
                }
            }
            "save" if !rest.is_empty() => match std::fs::write(rest, self.program()) {
                Ok(()) => println!("wrote {rest}"),
                Err(error) => eprintln!("error: cannot write `{rest}`: {error}"),
            },
            "type" if !rest.is_empty() => {
                let entry = Entry {
                    kind: Kind::Once,
                    name: String::new(),
                    text: rest.to_string(),
                };
                match self.shown_type(&entry) {
                    Ok(ty) => println!("{ty}"),
                    Err(problems) => eprint!("{problems}"),
                }
            }
            _ => eprintln!("error: unknown command `:{name}`: type `:help`"),
        }
        true
    }

    /// The type `dst check` finds for a value, once it is a binding.
    fn shown_type(&self, entry: &Entry) -> Result<String, String> {
        let name = self.free_name();
        let text = format!("{}{name} = {}\n", self.program(), entry.text);
        let work = destrier::driver::WorkDirectory::new().map_err(|_| no_folder())?;
        let file = work.path.join(NAME);
        std::fs::write(&file, text).map_err(|_| no_folder())?;
        let dst = std::env::current_exe().map_err(|error| format!("error: {error}\n"))?;
        let output = std::process::Command::new(dst)
            .args(["check", NAME])
            .env("DESTRIER_SESSION", &file)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("error: cannot run dst check: {error}\n"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        let start = format!("  {name}: ");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix(&start).map(str::to_string))
            .ok_or_else(|| "()\n".to_string())
    }

    /// What is kept, as a program: imports, declarations, then bindings.
    fn program(&self) -> String {
        let mut text = String::new();
        for kind in [Kind::Import, Kind::Declaration, Kind::Binding] {
            for entry in self.kept.iter().filter(|entry| entry.kind == kind) {
                text.push_str(&entry.text);
                text.push('\n');
            }
        }
        text
    }

    /// A name for the value of an entry that is not a binding.
    fn free_name(&self) -> String {
        let mut name = "it".to_string();
        while self.kept.iter().any(|entry| entry.name == name) {
            name.push('_');
        }
        name
    }

    /// Runs an entry, and keeps it if it declares something. False when it
    /// does not compile.
    fn enter(&mut self, entry: Entry) -> bool {
        // Declared again: it takes the place of the first, so that what was
        // written with the first now uses it.
        let mut next = Session {
            kept: self.kept.clone(),
        };
        let known = next
            .kept
            .iter_mut()
            .find(|kept| !entry.name.is_empty() && kept.name == entry.name);
        let ran = match (&entry.kind, known) {
            (Kind::Once, _) => return self.once(&entry),
            (_, Some(kept)) => {
                *kept = entry.clone();
                let ran = next.shows(&entry);
                if ran.is_err() {
                    // It may use what came after the first.
                    next.kept.retain(|kept| kept.name != entry.name);
                    next.kept.push(entry.clone());
                    next.shows(&entry)
                } else {
                    ran
                }
            }
            (_, None) => {
                next.kept.push(entry.clone());
                next.shows(&entry)
            }
        };
        match ran {
            Ok(()) => {
                *self = next;
                true
            }
            Err(problems) => {
                eprint!("{problems}");
                false
            }
        }
    }

    /// Compiles and runs the session, `entry` the last thing added to it,
    /// and shows the value it is bound to.
    fn shows(&self, entry: &Entry) -> Result<(), String> {
        if entry.kind != Kind::Binding {
            // Declares only: nothing to run, but errors to tell.
            return compile(&self.program()).map(|_| ());
        }
        self.runs(entry, Some(&entry.name))
    }

    /// Runs an entry that is not kept: as a value to show when it is one.
    fn once(&self, entry: &Entry) -> bool {
        let name = self.free_name();
        let value = Entry {
            text: format!("{name} = {}", entry.text),
            ..entry.clone()
        };
        let ran = self
            .runs(&value, Some(&name))
            .or_else(|_| self.runs(entry, None));
        match ran {
            Ok(()) => true,
            Err(problems) => {
                eprint!("{problems}");
                false
            }
        }
    }

    /// Compiles the session with `entry`, where it is among what is kept or
    /// last, runs it, and shows the value of the binding `name`. An error
    /// when it does not compile.
    fn runs(&self, entry: &Entry, name: Option<&str>) -> Result<(), String> {
        let mark = format!("dst-repl {}", std::process::id());
        let marked = format!("print(\"{mark}\")\n{}\nprint(\"{mark}\")\n", entry.text);
        let mut text = String::new();
        let mut placed = false;
        for kind in [Kind::Import, Kind::Declaration, Kind::Binding] {
            for kept in self.kept.iter().filter(|kept| kept.kind == kind) {
                if kept == entry {
                    text.push_str(&marked);
                    placed = true;
                } else {
                    text.push_str(&format!("{}\n", kept.text));
                }
            }
        }
        if !placed {
            text.push_str(&marked);
        }
        // The line the debugger stops at.
        text.push_str(&format!("print(\"{mark}\")\n"));
        let built = compile(&text)?;
        if let Err(problem) = built.run(&mark, name) {
            eprintln!("error: {problem}");
        }
        Ok(())
    }
}

fn no_folder() -> String {
    "error: cannot make a temporary folder\n".to_string()
}

/// The things typed at once, one after the other.
fn entries(typed: &str) -> Result<Vec<Entry>, String> {
    let (program, problems) = parser::parse_program(typed);
    if !problems.is_empty() {
        let file = destrier::source::SourceFile::new(NAME.to_string(), typed.to_string());
        let source = destrier::source::SourceMap::single(file);
        return Err(destrier::diagnostic::render_all(&problems, &source));
    }
    let mut starts: Vec<(usize, Kind, String)> = Vec::new();
    for item in &program.items {
        let (kind, name, span) = match item {
            Item::Import(import) => (Kind::Import, String::new(), import.span),
            Item::Function(one) => (Kind::Declaration, one.name.name.clone(), one.span),
            Item::Class(one) => (Kind::Declaration, one.name.name.clone(), one.span),
            Item::Enum(one) => (Kind::Declaration, one.name.name.clone(), one.span),
            Item::TypeDeclaration(one) => (Kind::Declaration, one.name.name.clone(), one.span),
            Item::Database(one) => (Kind::Declaration, one.name.name.clone(), one.span),
            Item::Table(one) => (Kind::Declaration, one.name.name.clone(), one.span),
            Item::Annotated(one) => {
                let name = match one.item.as_ref() {
                    Item::Function(function) => function.name.name.clone(),
                    Item::Class(class) => class.name.name.clone(),
                    _ => String::new(),
                };
                (Kind::Declaration, name, one.span)
            }
            Item::App(one) => (Kind::Binding, one.name.name.clone(), one.span),
            Item::Statement(Statement::Binding { name, span, .. }) => {
                (Kind::Binding, name.name.clone(), *span)
            }
            Item::Statement(Statement::Expression(one)) => (Kind::Once, String::new(), one.span),
            Item::Statement(Statement::Function(one)) => {
                (Kind::Declaration, one.name.name.clone(), one.span)
            }
            _ => {
                return Err(
                    "error: this cannot be typed here: write it in a file and import it\n"
                        .to_string(),
                );
            }
        };
        // The variants and methods of an enum are items of their own.
        if name.contains('.') {
            continue;
        }
        // From the start of its line: `private` and annotations are before
        // an item's own text.
        let line = typed[..span.start].rfind('\n').map_or(0, |at| at + 1);
        starts.push((line, kind, name));
    }
    let ends: Vec<usize> = starts
        .iter()
        .skip(1)
        .map(|(start, ..)| *start)
        .chain([typed.len()])
        .collect();
    Ok(starts
        .into_iter()
        .zip(ends)
        .map(|((start, kind, name), end)| Entry {
            kind,
            name,
            text: typed[start..end].trim_end().to_string(),
        })
        .collect())
}

/// A session's program, compiled.
struct Built {
    work: destrier::driver::WorkDirectory,
    program: std::path::PathBuf,
    /// The number of its last line of code.
    last: usize,
}

/// Compiles a session's program, or gives its errors.
fn compile(text: &str) -> Result<Built, String> {
    let work = destrier::driver::WorkDirectory::new().map_err(|_| no_folder())?;
    let file = work.path.join(NAME);
    std::fs::write(&file, text).map_err(|_| no_folder())?;
    let folder = std::path::Path::new(".");
    let (built, errors) = debug::build(NAME, folder, &work, &[("DESTRIER_SESSION", &file)])
        .map_err(|problem| format!("error: {problem}\n"))?;
    let Some((program, probes)) = built else {
        return Err(errors);
    };
    eprint!("{errors}");
    let last = probes
        .iter()
        .enumerate()
        .filter(|(_, probe)| probe.file.ends_with(NAME) && probe.function == "script")
        .max_by_key(|(_, probe)| probe.line)
        .map_or(0, |(number, _)| number);
    Ok(Built {
        work,
        program,
        last,
    })
}

impl Built {
    /// Runs the program: shows what it prints between the two `mark`s, then
    /// the value of the binding `name` at its last line.
    fn run(&self, mark: &str, name: Option<&str>) -> Result<(), String> {
        let (listener, address) = debug::debug_listener(&self.work.path)
            .map_err(|error| format!("cannot open the debugger's socket: {error}"))?;
        let mut command = std::process::Command::new(&self.program);
        destrier::driver::libraries_beside_dst(&mut command);
        command
            .env("DESTRIER_DEBUG", &address)
            .env("DESTRIER_THREADS", "1")
            .stdout(Stdio::piped());
        // Ctrl-C stops what is running, not the session.
        crate::ignore_interrupts(&mut command);
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start the program: {error}"))?;
        let printed = child.stdout.take();
        let mark = format!("{mark}\n").into_bytes();
        let shower = std::thread::spawn(move || {
            if let Some(printed) = printed {
                show_between(printed, &mark);
            }
        });
        let mut socket = debug::accept(&listener, &mut child)?;
        let _ = socket.write_all(format!("break {}\nrun\n", self.last).as_bytes());
        let mut tree = Tree::default();
        if let Ok(reader) = socket.try_clone() {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                if let Some(variable) = line.strip_prefix("var ") {
                    tree.add(variable);
                } else if line == "end" {
                    break;
                }
            }
        }
        // The rest of the program: its bindings end, `with` blocks close.
        let _ = socket.write_all(b"break\ncontinue\n");
        let _ = child.wait();
        let _ = shower.join();
        let value = name.and_then(|name| {
            tree.roots
                .iter()
                .find(|place| tree.nodes[**place].name == name)
        });
        if let Some(place) = value {
            let node = &tree.nodes[*place];
            println!("{}: {}", tree.shown(*place), node.ty);
        }
        Ok(())
    }
}

/// Shows what `printed` holds between two lines `mark`, as it comes.
fn show_between(mut printed: impl Read, mark: &[u8]) {
    let mut held: Vec<u8> = Vec::new();
    let mut started = false;
    let mut buffer = [0; 8192];
    let find = |held: &[u8]| held.windows(mark.len()).position(|part| part == mark);
    while let Ok(count @ 1..) = printed.read(&mut buffer) {
        held.extend_from_slice(&buffer[..count]);
        if !started {
            let Some(at) = find(&held) else { continue };
            held.drain(..at + mark.len());
            started = true;
        }
        let mut out = std::io::stdout().lock();
        if let Some(at) = find(&held) {
            let _ = out.write_all(&held[..at]);
            let _ = out.flush();
            // Read to the end, so that the program is not held up.
            let _ = std::io::copy(&mut printed, &mut std::io::sink());
            return;
        } else {
            // What may be the start of the mark waits.
            let kept = (1..mark.len())
                .rev()
                .find(|length| held.ends_with(&mark[..*length]))
                .unwrap_or(0);
            let shown = held.len() - kept;
            let _ = out.write_all(&held[..shown]);
            held.drain(..shown);
        }
        let _ = out.flush();
    }
    if started {
        // The program ended before the entry did.
        let _ = std::io::stdout().write_all(&held);
    }
}
