//! Source files and byte spans.

use std::ops::Range;
use std::path::Path;

/// A path as messages show it: with `/` between folders everywhere, so a
/// message reads the same on Windows as on Linux and macOS, and without the
/// `\\?\` start Windows gives a path made whole (`canonicalize`), which C
/// compilers do not read.
pub fn shown_path(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        text.strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .replace('\\', "/")
    } else {
        text
    }
}

/// Source text with Windows line endings (`\r\n`) made plain `\n`, so a
/// file saved on Windows reads as the same program: a `\r` would otherwise
/// end up in multiline strings and in the columns of messages.
pub fn plain_lines(text: String) -> String {
    if text.contains("\r\n") {
        text.replace("\r\n", "\n")
    } else {
        text
    }
}

/// What went wrong reading a file, the same on every system when it is
/// missing (Windows says "the path" or "the file" depending on which part
/// is missing).
pub fn read_problem(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        "no such file".to_string()
    } else {
        error.to_string()
    }
}

/// A byte range in a source file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }

    /// A zero-width span at `position`.
    pub fn at(position: usize) -> Self {
        Span::new(position, position)
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// The smallest span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }

    pub fn range(self) -> Range<usize> {
        self.start..self.end
    }
}

/// A source file with its name and a line index for error reporting.
pub struct SourceFile {
    pub name: String,
    pub text: String,
    /// Where the file's positions start. Each file of a program gets its own
    /// range of positions, so a span names its file: see [`SourceMap`].
    pub base: usize,
    line_starts: Vec<usize>,
}

impl SourceFile {
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        let mut line_starts = vec![0];
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        SourceFile {
            name: name.into(),
            text,
            base: 0,
            line_starts,
        }
    }

    /// The file with its positions starting at `base`.
    pub fn at(mut self, base: usize) -> Self {
        self.base = base;
        self
    }

    /// The first position after the file, where the next file can start.
    pub fn end(&self) -> usize {
        self.base + self.text.len()
    }

    /// Zero-based line index containing byte `position`.
    pub fn line_index(&self, position: usize) -> usize {
        let position = position.saturating_sub(self.base);
        match self.line_starts.binary_search(&position) {
            Ok(line) => line,
            Err(next) => next - 1,
        }
    }

    /// One-based line and column (in characters) of byte `position`.
    pub fn line_column(&self, position: usize) -> (usize, usize) {
        let line = self.line_index(position);
        let start = self.line_starts[line];
        let position = position.saturating_sub(self.base).min(self.text.len());
        let column = self.text[start..position].chars().count() + 1;
        (line + 1, column)
    }

    /// Text of the zero-based `line`, without its line ending.
    pub fn line_text(&self, line: usize) -> &str {
        let start = self.line_starts[line];
        let end = self
            .line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.text.len());
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// The text of `span`, or `None` when it is not within this file.
    pub fn get(&self, span: Span) -> Option<&str> {
        let start = span.start.checked_sub(self.base)?;
        let end = span.end.checked_sub(self.base)?;
        self.text.get(start..end)
    }

    pub fn slice(&self, span: Span) -> &str {
        &self.text[span.start - self.base..span.end - self.base]
    }
}

/// Every file of a program. Each covers its own range of positions, so the
/// file of a span is found from its start.
pub struct SourceMap {
    pub files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn single(file: SourceFile) -> Self {
        SourceMap { files: vec![file] }
    }

    /// The entry script: the first file.
    pub fn entry(&self) -> &SourceFile {
        &self.files[0]
    }

    /// The file that holds `position`.
    pub fn file(&self, position: usize) -> &SourceFile {
        self.files
            .iter()
            .rev()
            .find(|file| file.base <= position)
            .unwrap_or(&self.files[0])
    }

    /// The position just after the last file.
    pub fn end(&self) -> usize {
        self.files.last().map_or(0, SourceFile::end)
    }
}
