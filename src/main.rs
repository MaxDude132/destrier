//! The `mur` command line tool.

use murmur::diagnostic::render_all;
use murmur::driver::{self, BuildError};
use murmur::source::SourceFile;
use murmur::{checker, graph, lexer, lift, parser, tree};
use std::process::ExitCode;

const USAGE: &str = "\
Usage: mur <command> <file.mur>

Commands:
  check    Check the file's types and print what was inferred
  graph    Print each function's effects and dependency graph
  parse    Parse the file and print its syntax tree
  tokens   Print the tokens of the file
  build    Compile the file to a native program, named after the file
  run      Compile the file and run it
  llvm     Print the LLVM IR generated for the file
";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (command, path) = match arguments.as_slice() {
        [flag] if flag == "--help" || flag == "-h" || flag == "help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        [command, path] => (command.as_str(), path.as_str()),
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if !matches!(
        command,
        "check" | "graph" | "parse" | "tokens" | "build" | "run" | "llvm"
    ) {
        eprintln!("error: unknown command `{command}`\n");
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("error: cannot read `{path}`: {error}");
            return ExitCode::from(2);
        }
    };
    let source = SourceFile::new(path, text);

    if command == "tokens" {
        let (tokens, diagnostics) = lexer::lex(&source.text);
        for token in &tokens {
            let (line, column) = source.line_column(token.span.start);
            println!("{line}:{column} {token}");
        }
        if !diagnostics.is_empty() {
            eprint!("{}", render_all(&diagnostics, &source));
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    let (mut program, diagnostics) = parser::parse_program(&source.text);
    if !diagnostics.is_empty() {
        eprint!("{}", render_all(&diagnostics, &source));
        return ExitCode::FAILURE;
    }
    if command == "parse" {
        print!("{}", tree::print_program(&program));
        return ExitCode::SUCCESS;
    }

    let (mut checked, diagnostics) = checker::check_program(&program);
    if !diagnostics.is_empty() {
        eprint!("{}", render_all(&diagnostics, &source));
        return ExitCode::FAILURE;
    }
    lift::lift(&mut program, &mut checked);
    let report = |error: BuildError| {
        match error {
            BuildError::Program(diagnostic) => eprint!("{}", render_all(&[diagnostic], &source)),
            BuildError::Tool(message) => eprintln!("error: {message}"),
        }
        ExitCode::FAILURE
    };
    match command {
        "check" => {
            print!("{}", checked.summary);
            ExitCode::SUCCESS
        }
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
            Err(error) => report(error),
        },
        "build" => {
            let stem = std::path::Path::new(path)
                .file_stem()
                .map_or_else(|| "program".into(), |stem| stem.to_owned());
            match driver::build(&program, &checked, std::path::Path::new(&stem)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => report(error),
            }
        }
        _ => {
            let work = match driver::WorkDirectory::new() {
                Ok(work) => work,
                Err(error) => return report(error),
            };
            let executable = work.path.join("program");
            if let Err(error) = driver::build(&program, &checked, &executable) {
                return report(error);
            }
            match std::process::Command::new(&executable).status() {
                Ok(status) => match status.code() {
                    Some(code) => ExitCode::from(code.clamp(0, 255) as u8),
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
}
