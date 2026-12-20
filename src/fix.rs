//! `dst fix`: applies the fixes the compiler suggests (see
//! [`Diagnostic::fixes`]) to files, until none is left.
//!
//! It turns `value?` on a value that can fail into `value!`, the operator
//! that passes failures up since spec item 100: the change needs the types,
//! because `?` on an optional stays `?`. In Markdown files, it fixes the
//! code of each ```` ```destrier ```` block.

use crate::diagnostic::Diagnostic;
use crate::modules;
use crate::source::Span;
use std::path::Path;

/// The most rounds of checking and fixing for one file: a fix can uncover
/// another, such as `(x?)?` on a `T? ! E`.
const ROUNDS: usize = 8;

/// The text with every fix applied, and how many were applied. `path` is
/// where the file is (imports are found from its folder).
pub fn fix_destrier(path: &Path, text: &str) -> (String, usize) {
    let root = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| Path::new(".").to_path_buf(), Path::to_path_buf);
    let formatted = crate::format::format(text).is_ok_and(|formatted| formatted == text);
    let mut text = text.to_string();
    let mut applied = 0;
    if let Some((migrated, count)) = crate::pages_fix::migrate(&text) {
        text = migrated;
        applied += count;
    }
    match crate::widgets_fix::migrate(&text, &root) {
        Some(crate::widgets_fix::Migrated::Done(migrated, count, notes)) => {
            for (span, why) in notes {
                let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                eprintln!("note: {}:{line}: {why}", path.display());
            }
            text = migrated;
            applied += count;
        }
        Some(crate::widgets_fix::Migrated::Kept(kept)) => {
            // The file keeps its browser elements: written as widgets by
            // hand, with what has none (spec item 203).
            for (span, why) in kept {
                let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                eprintln!(
                    "note: {}:{line}: kept the HTML elements of this file: {why}",
                    crate::source::shown_path(path)
                );
            }
        }
        None => {}
    }
    for _ in 0..ROUNDS {
        let (fixes, count) = fixes_for(path, &text, &root);
        if fixes.is_empty() {
            break;
        }
        applied += count;
        let wrote_folder = fixes
            .iter()
            .any(|(_, replacement)| replacement == "Folder(");
        text = apply(&text, fixes);
        if wrote_folder {
            text = import_folder(&text);
        }
    }
    // Some fixes write a `match` on one column: a file that was in the
    // Destrier style is put back in it.
    if formatted
        && applied > 0
        && let Ok(again) = crate::format::format(&text)
    {
        text = again;
    }
    (text, applied)
}

/// The text of a Markdown file with the code of every ```` ```destrier ````
/// block fixed, and how many fixes were applied.
pub fn fix_markdown(path: &Path, text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut applied = 0;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        out.push_str(line);
        let fence = line.trim_start();
        if !fence.starts_with("```destrier") {
            continue;
        }
        let indent = &line[..line.len() - fence.len()];
        let mut code = String::new();
        let mut closing = None;
        for line in lines.by_ref() {
            if line.trim_start().starts_with("```") {
                closing = Some(line);
                break;
            }
            code.push_str(line.strip_prefix(indent).unwrap_or(line));
        }
        let (fixed, count) = fix_destrier(&path.with_extension("dst"), &code);
        applied += count;
        for line in fixed.split_inclusive('\n') {
            if !line.trim().is_empty() {
                out.push_str(indent);
            }
            out.push_str(line);
        }
        if let Some(closing) = closing {
            out.push_str(closing);
        }
    }
    (out, applied)
}

/// The edits of the diagnostics that fall inside the entry file, and how
/// many diagnostics they fix.
fn fixes_for(path: &Path, text: &str, root: &Path) -> (Vec<(Span, String)>, usize) {
    let shown = crate::source::shown_path(path);
    let diagnostics: Vec<Diagnostic> =
        match modules::load_with(&shown, text.to_string(), root, &|file| {
            std::fs::read_to_string(file)
        }) {
            Ok(mut loaded) => crate::json::check(&mut loaded.program, &mut loaded.sources).1,
            Err((diagnostics, _)) => diagnostics,
        };
    // A diagnostic's fixes go in together or not at all, and never
    // overlap another's: the rest waits for the next round.
    let mut kept: Vec<(Span, String)> = Vec::new();
    let mut count = 0;
    for diagnostic in diagnostics {
        let fixes = diagnostic.fixes();
        if fixes.is_empty() || fixes.iter().any(|(span, _)| span.end > text.len()) {
            continue;
        }
        let clashes = fixes.iter().any(|(span, _)| {
            kept.iter().any(|(other, _)| {
                span.start < other.end && other.start < span.end
                    || span.start == other.start && (span.is_empty() || other.is_empty())
            })
        });
        if !clashes {
            kept.extend(tidy(text, fixes.to_vec()));
            count += 1;
        }
    }
    kept.sort_by_key(|(span, _)| (span.start, span.end));
    (kept, count)
}

/// A fix that wraps code in parentheses drops them where the code stands
/// alone (after `=`, `(`, `,`, `=>` or at the start of a line, and before
/// the end of the line, `)`, `,` or `}`), and the lines of a `match` it
/// writes are indented like the line it starts on.
fn tidy(text: &str, mut fixes: Vec<(Span, String)>) -> Vec<(Span, String)> {
    // `(code).method()` drops the parentheses when the code is one operand
    // (a name, a call, a literal): `"Hello".to_bytes()`.
    if let [(open, paren), (close, call)] = fixes.as_slice()
        && paren == "("
        && open.is_empty()
        && close.is_empty()
        && call.starts_with(").")
        && one_operand(&text[open.start..close.end])
    {
        let call = call[1..].to_string();
        fixes = vec![(*close, call)];
    }
    let wraps = fixes.len() >= 2
        && fixes[0].0.is_empty()
        && fixes[0].1.starts_with('(')
        && fixes.last().is_some_and(|(span, text)| {
            span.is_empty() && text.ends_with(')') && !text.starts_with(").")
        });
    if wraps {
        let start = fixes[0].0.start;
        let end = fixes.last().map_or(start, |(span, _)| span.end);
        let before = text[..start].trim_end_matches([' ', '\t']);
        let after = text[end..].trim_start_matches([' ', '\t']);
        let alone_before = before.is_empty()
            || before.ends_with(['=', '(', ',', '\n', '{'])
            || before.ends_with("=>")
            || before.ends_with("return");
        let alone_after = after.is_empty() || after.starts_with(['\n', ')', ',', '}', '/']);
        if alone_before && alone_after {
            fixes[0].1.remove(0);
            if let Some(last) = fixes.last_mut() {
                last.1.pop();
            }
        }
    }
    let line_start = |position: usize| text[..position].rfind('\n').map_or(0, |at| at + 1);
    for (span, replacement) in &mut fixes {
        if !replacement.contains('\n') {
            continue;
        }
        let line = &text[line_start(span.start)..];
        let indent: String = line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let mut lines = replacement.split('\n');
        let mut out = lines.next().unwrap_or_default().to_string();
        for next in lines {
            out.push('\n');
            out.push_str(&indent);
            if !next.starts_with(['}', ')']) && !next.is_empty() {
                out.push_str("    ");
            }
            out.push_str(next);
        }
        *replacement = out;
    }
    fixes
}

/// Whether code is a single operand, which a method call can follow without
/// parentheses: no operator or space outside brackets and quotes.
fn one_operand(code: &str) -> bool {
    let mut depth = 0i32;
    let mut quoted = false;
    let mut escaped = false;
    for c in code.chars() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if depth > 0 => {}
            '.' | '_' => {}
            _ if c.is_alphanumeric() => {}
            _ => return false,
        }
    }
    !code.is_empty() && depth == 0 && !quoted
}

/// `text` importing `Folder` from `storage`, for the fix of a server's
/// `media = "..."` (spec item 135): added to a `from storage import` line
/// when there is one, or as a line of its own after the other imports.
fn import_folder(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let is_import =
        |line: &str| line.trim_start().starts_with("from ") && line.contains(" import ");
    if let Some(index) = lines
        .iter()
        .position(|line| line.trim_start().starts_with("from storage import "))
    {
        let line = lines[index];
        let names = &line[line.find(" import ").map_or(0, |at| at + 8)..];
        if names.split(',').any(|name| name.trim() == "Folder") {
            return text.to_string();
        }
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        let mut out: String = lines[..index].concat();
        out.push_str(&format!("{body}, Folder{ending}"));
        out.push_str(&lines[index + 1..].concat());
        return out;
    }
    let after = lines
        .iter()
        .rposition(|line| is_import(line))
        .map_or(0, |index| index + 1);
    let mut out: String = lines[..after].concat();
    if after > 0 && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("from storage import Folder\n");
    out.push_str(&lines[after..].concat());
    out
}

/// `text` with each span replaced; the spans are sorted and do not overlap.
fn apply(text: &str, fixes: Vec<(Span, String)>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut position = 0;
    for (span, replacement) in fixes {
        out.push_str(&text[position..span.start]);
        out.push_str(&replacement);
        position = span.end;
    }
    out.push_str(&text[position..]);
    out
}
