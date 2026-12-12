//! Compiler diagnostics and their rendering.

use crate::source::{SourceFile, SourceMap, Span};
use std::fmt::Write;

/// An error found in a Murmur program.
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
    /// Other places worth pointing at, such as an unclosed opening bracket.
    pub related: Vec<(Span, String)>,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>, span: Span) -> Self {
        Diagnostic {
            message: message.into(),
            span,
            label: String::new(),
            help: Vec::new(),
            related: Vec::new(),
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
        for (span, _) in &mut self.related {
            *span = Span::new(span.start + offset, span.end + offset);
        }
    }

    pub fn with_related(mut self, span: Span, label: impl Into<String>) -> Self {
        self.related.push((span, label.into()));
        self
    }

    /// Renders the diagnostic in the style of rustc:
    ///
    /// ```text
    /// error: expected `)` to close the argument list
    ///  --> example.mur:3:12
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
        lines.extend(self.related.iter().map(|(span, _)| span.start));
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
            .chain(self.related.iter().map(|(span, label)| (span, label)))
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
