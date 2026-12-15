//! Checks `dst format` on every case file that parses: formatting keeps the
//! syntax tree, keeps every comment, and formatting twice changes nothing.
//! Also runs the formatter's own cases in `tests/format`: each `name.dst`
//! must format to `name.formatted` (`DESTRIER_BLESS=1` records them).

use destrier::{format, lexer, parser, tree};
use std::path::{Path, PathBuf};

fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("readable folder") {
        let path = entry.expect("readable entry").path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "dst") {
            files.push(path);
        }
    }
    files.sort();
}

fn comments(text: &str) -> Vec<String> {
    lexer::comments(text)
        .into_iter()
        .map(|span| text[span.range()].to_string())
        .collect()
}

/// The problems with formatting `text`, if any.
fn check(text: &str) -> Result<String, String> {
    let formatted = format::format(text).map_err(|_| "does not parse".to_string())?;
    let (before, _) = parser::parse_program(text);
    let (after, errors) = parser::parse_program(&formatted);
    if !errors.is_empty() {
        return Err(format!(
            "the formatted text does not parse: {}\n{formatted}",
            errors[0].message
        ));
    }
    if tree::print_program(&before) != tree::print_program(&after) {
        return Err(format!("formatting changed the syntax tree:\n{formatted}"));
    }
    if comments(text) != comments(&formatted) {
        return Err(format!(
            "formatting changed the comments: {:?} became {:?}\n{formatted}",
            comments(text),
            comments(&formatted)
        ));
    }
    let again = format::format(&formatted).expect("formatted text parses");
    if again != formatted {
        return Err(format!(
            "formatting twice changed the text:\n--- once\n{formatted}--- twice\n{again}"
        ));
    }
    if let Some(line) = formatted
        .lines()
        .find(|line| line.chars().count() > format::WIDTH)
        && !line.contains('"')
        && !line.contains("//")
    {
        return Err(format!(
            "a line is longer than {} columns: {line}",
            format::WIDTH
        ));
    }
    Ok(formatted)
}

#[test]
fn formatting_keeps_every_case_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    collect(&root.join("cases"), &mut files);
    collect(&root.join("parallel"), &mut files);
    let mut failures = Vec::new();
    let mut checked = 0;
    for file in &files {
        let text = std::fs::read_to_string(file).expect("readable case");
        if parser::parse_program(&text).1.is_empty() {
            checked += 1;
            if let Err(problem) = check(&text) {
                failures.push(format!("{}: {problem}", file.display()));
            }
        }
    }
    assert!(checked > 50, "only {checked} files were checked");
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn format_cases() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("format");
    let bless = std::env::var_os("DESTRIER_BLESS").is_some();
    let mut files = Vec::new();
    collect(&root, &mut files);
    assert!(!files.is_empty());
    let mut failures = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("readable case");
        let expected_path = file.with_extension("formatted");
        let formatted = match check(&text) {
            Ok(formatted) => formatted,
            Err(problem) => {
                failures.push(format!("{}: {problem}", file.display()));
                continue;
            }
        };
        if bless {
            std::fs::write(&expected_path, &formatted).expect("writable");
            continue;
        }
        let expected = std::fs::read_to_string(&expected_path).unwrap_or_default();
        if expected != formatted {
            failures.push(format!(
                "{}: expected\n{expected}--- found\n{formatted}",
                file.display()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// The ```destrier blocks of a Markdown file.
fn destrier_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        match &mut current {
            None if line.trim_start().starts_with("```destrier") => current = Some(String::new()),
            Some(block) if line.trim_start().starts_with("```") => {
                blocks.push(std::mem::take(block));
                current = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None => {}
        }
    }
    blocks
}

#[test]
fn formatting_keeps_examples_and_documentation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut files = Vec::new();
    collect(&root.join("examples"), &mut files);
    collect(&root.join("library"), &mut files);
    for file in &files {
        let text = std::fs::read_to_string(file).expect("readable example");
        sources.push((file.display().to_string(), text));
    }
    let mut documents = vec![root.join("README.md")];
    for folder in [root.join("docs"), root.join("docs").join("library")] {
        for entry in std::fs::read_dir(folder).expect("readable folder") {
            let path = entry.expect("readable entry").path();
            if path.extension().is_some_and(|extension| extension == "md") {
                documents.push(path);
            }
        }
    }
    documents.sort();
    for document in &documents {
        let text = std::fs::read_to_string(document).expect("readable document");
        for (number, block) in destrier_blocks(&text).into_iter().enumerate() {
            sources.push((
                format!("{} block {}", document.display(), number + 1),
                block,
            ));
        }
    }
    let mut failures = Vec::new();
    let mut checked = 0;
    for (name, text) in &sources {
        if parser::parse_program(text).1.is_empty() {
            checked += 1;
            if let Err(problem) = check(text) {
                failures.push(format!("{name}: {problem}"));
            }
        }
    }
    assert!(checked > 50, "only {checked} programs were checked");
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
