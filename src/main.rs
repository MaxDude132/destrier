//! The `maxlang` command line tool.

use maxlang::diagnostic::render_all;
use maxlang::source::SourceFile;
use maxlang::{checker, lexer, parser, tree};
use std::process::ExitCode;

const USAGE: &str = "\
Usage: maxlang <command> <file.max>

Commands:
  check    Check the file's types and print what was inferred
  parse    Parse the file and print its syntax tree
  tokens   Print the tokens of the file
  build    Compile the file to a native program (not implemented yet)
  run      Compile and run the file (not implemented yet)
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
    if !matches!(command, "check" | "parse" | "tokens" | "build" | "run") {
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

    let (program, diagnostics) = parser::parse_program(&source.text);
    if !diagnostics.is_empty() {
        eprint!("{}", render_all(&diagnostics, &source));
        return ExitCode::FAILURE;
    }
    if command == "parse" {
        print!("{}", tree::print_program(&program));
        return ExitCode::SUCCESS;
    }

    let (checked, diagnostics) = checker::check_program(&program);
    if !diagnostics.is_empty() {
        eprint!("{}", render_all(&diagnostics, &source));
        return ExitCode::FAILURE;
    }
    match command {
        "check" => {
            print!("{}", checked.summary);
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "error: `maxlang {command}` is not implemented yet: the compiler currently stops after type checking"
            );
            ExitCode::from(3)
        }
    }
}
