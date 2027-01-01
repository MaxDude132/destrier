//! Compiler diagnostics and their rendering.

use crate::source::{SourceFile, SourceMap, Span};
use std::fmt::Write;

/// How the message of a mistake in the compiler starts, unlike one in the
/// program.
pub const INTERNAL: &str = "internal error";

/// What to do about a mistake in the compiler.
pub const REPORT: &str = "this is a mistake in `dst`, not in your program: please report it, with the code it points at, \
     at https://github.com/MaxDude132/destrier/issues";

/// What is said when the compiler itself stops (a Rust panic): `place` is in
/// its source, `command` what it was asked.
pub fn crash_message(message: &str, place: &str, command: &str) -> String {
    format!(
        "error: {INTERNAL}: {message}\n \
         --> {place}\n  \
         = help: {REPORT}\n  \
         = note: dst {} on {} {}, running `{command}`; RUST_BACKTRACE=1 shows how it got there\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// Makes a panic of the compiler say that it is one, and what to do.
pub fn explain_crashes() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let payload = panic.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("stopped without a message");
        // `dst check app.dst | head`: who was reading left.
        if message.contains("Broken pipe") {
            return;
        }
        let place = panic
            .location()
            .map_or_else(|| "unknown".to_string(), |place| place.to_string());
        // (The command alone: what follows may hold what is not to be shared.)
        let command = std::env::args().nth(1).unwrap_or_default();
        eprint!(
            "{}",
            crash_message(message, &place, &format!("dst {command}"))
        );
        if std::env::var_os("RUST_BACKTRACE").is_some_and(|shown| shown != "0") {
            usual(panic);
        }
    }));
}

/// An error found in a Destrier program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// One-line summary, shown after `error:`.
    pub message: String,
    /// Where the problem is.
    pub span: Span,
    /// Short text printed under the caret.
    pub label: String,
    /// Extra lines, each printed as `= help: ...`.
    pub help: Vec<String>,
    /// Related places and fixes, boxed since most diagnostics have none:
    /// it keeps `Diagnostic` small enough to return in a `Result`.
    extra: Option<Box<Extra>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Extra {
    /// Other places worth pointing at, such as an unclosed opening bracket.
    related: Vec<(Span, String)>,
    /// Text replacements that fix the problem, which `dst fix` and the
    /// language server can apply: the span to replace and its new text.
    fixes: Vec<(Span, String)>,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>, span: Span) -> Self {
        Diagnostic {
            message: message.into(),
            span,
            label: String::new(),
            help: Vec::new(),
            extra: None,
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help.push(help.into());
        self
    }

    /// Moves every span `offset` bytes forward.
    pub fn shift(&mut self, offset: usize) {
        self.span = Span::new(self.span.start + offset, self.span.end + offset);
        if let Some(extra) = &mut self.extra {
            for (span, _) in extra.related.iter_mut().chain(&mut extra.fixes) {
                *span = Span::new(span.start + offset, span.end + offset);
            }
        }
    }

    /// Changes every span of the diagnostic with `map`.
    pub fn map_spans(&mut self, map: impl Fn(Span) -> Span) {
        self.span = map(self.span);
        if let Some(extra) = &mut self.extra {
            for (span, _) in extra.related.iter_mut().chain(&mut extra.fixes) {
                *span = map(*span);
            }
        }
    }

    /// A replacement of the text at `span` that fixes the problem.
    pub fn with_fix(mut self, span: Span, replacement: impl Into<String>) -> Self {
        let extra = self.extra.get_or_insert_with(Box::default);
        extra.fixes.push((span, replacement.into()));
        self
    }

    /// The replacements that fix the problem (see `with_fix`).
    pub fn fixes(&self) -> &[(Span, String)] {
        self.extra.as_ref().map_or(&[], |extra| &extra.fixes)
    }

    pub fn with_related(mut self, span: Span, label: impl Into<String>) -> Self {
        let extra = self.extra.get_or_insert_with(Box::default);
        extra.related.push((span, label.into()));
        self
    }

    /// Other places worth pointing at, such as an unclosed opening bracket.
    pub fn related(&self) -> &[(Span, String)] {
        self.extra.as_ref().map_or(&[], |extra| &extra.related)
    }

    /// Renders the diagnostic in the style of rustc:
    ///
    /// ```text
    /// error: expected `)` to close the argument list
    ///  --> example.dst:3:12
    ///   |
    /// 3 |     add(1, 2
    ///   |             ^ expected `)`
    /// ```
    ///
    /// A related place in another file gets its own `-->` line.
    pub fn render(&self, sources: &SourceMap) -> String {
        let mut out = String::new();
        let source = sources.file(self.span.start);
        let (line, column) = source.line_column(self.span.start);
        let mut lines = vec![self.span.start];
        lines.extend(self.related().iter().map(|(span, _)| span.start));
        let width = lines
            .iter()
            .map(|&position| {
                sources
                    .file(position)
                    .line_column(position)
                    .0
                    .to_string()
                    .len()
            })
            .max()
            .unwrap_or(1);
        let pad = " ".repeat(width);

        writeln!(out, "error: {}", self.message).unwrap();
        writeln!(out, "{pad}--> {}:{line}:{column}", source.name).unwrap();
        writeln!(out, "{pad} |").unwrap();
        let mut previous = None;
        for (span, label) in std::iter::once((&self.span, &self.label))
            .chain(self.related().iter().map(|(span, label)| (span, label)))
        {
            let file = sources.file(span.start);
            let line = file.line_index(span.start);
            if previous.is_some_and(|(name, _)| name != file.name.as_str()) {
                let (line, column) = file.line_column(span.start);
                writeln!(out, "{pad}--> {}:{line}:{column}", file.name).unwrap();
                writeln!(out, "{pad} |").unwrap();
            }
            render_snippet(
                &mut out,
                file,
                *span,
                label,
                width,
                previous != Some((file.name.as_str(), line)),
            );
            previous = Some((file.name.as_str(), line));
        }
        for help in &self.help {
            writeln!(out, "{pad} = help: {help}").unwrap();
        }
        if self.message.starts_with(INTERNAL) {
            writeln!(out, "{pad} = help: {REPORT}").unwrap();
        }
        out
    }
}

fn render_snippet(
    out: &mut String,
    source: &SourceFile,
    span: Span,
    label: &str,
    width: usize,
    show_line: bool,
) {
    let line_index = source.line_index(span.start);
    let text = source.line_text(line_index);
    let (line, column) = source.line_column(span.start);
    // Underline at most to the end of the first line of the span.
    let line_end_column = text.chars().count() + 1;
    let end_column = if source.line_index(span.end) == line_index {
        source.line_column(span.end).1
    } else {
        line_end_column
    };
    let carets = end_column.saturating_sub(column).max(1);
    let display_text = text.replace('\t', " ");
    if show_line {
        writeln!(out, "{line:>width$} | {display_text}").unwrap();
    }
    let mut marker = format!(
        "{} | {}{}",
        " ".repeat(width),
        " ".repeat(column - 1),
        "^".repeat(carets)
    );
    if !label.is_empty() {
        marker.push(' ');
        marker.push_str(label);
    }
    writeln!(out, "{marker}").unwrap();
}

/// Renders every diagnostic, separated by blank lines, followed by a summary line.
pub fn render_all(diagnostics: &[Diagnostic], sources: &SourceMap) -> String {
    let mut out = String::new();
    for diagnostic in diagnostics {
        out.push_str(&diagnostic.render(sources));
        out.push('\n');
    }
    let count = diagnostics.len();
    let noun = if count == 1 { "error" } else { "errors" };
    let mut names: Vec<&str> = Vec::new();
    for diagnostic in diagnostics {
        let name = sources.file(diagnostic.span.start).name.as_str();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        names.push(&sources.entry().name);
    }
    writeln!(out, "{count} {noun} found in {}", names.join(", ")).unwrap();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mistake_in_the_compiler_says_so() {
        assert_eq!(
            crash_message("index out of bounds", "src/graph.rs:12:5", "dst run")
                .lines()
                .take(3)
                .collect::<Vec<_>>(),
            [
                "error: internal error: index out of bounds",
                " --> src/graph.rs:12:5",
                &format!("  = help: {REPORT}"),
            ]
        );
        let sources = SourceMap::single(SourceFile::new("app.dst", "a = 1\n"));
        let shown = Diagnostic::error("internal error: no code", Span::new(0, 1)).render(&sources);
        assert!(shown.contains(REPORT), "{shown}");
        let shown = Diagnostic::error("unknown name `b`", Span::new(0, 1)).render(&sources);
        assert!(!shown.contains(REPORT), "{shown}");
    }
}
