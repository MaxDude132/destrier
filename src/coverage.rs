//! Coverage reports: which lines of code of the program's own files ran, from
//! the counters a program built with coverage probes writes at exit (see
//! `crate::probes`).

use crate::probes::Lines;
use crate::source::SourceMap;
use std::fmt::Write as _;

/// How many times each line of code ran, per file.
pub struct Coverage {
    pub files: Vec<FileCoverage>,
}

pub struct FileCoverage {
    pub name: String,
    /// The file's text, for the HTML report.
    pub text: String,
    /// `(line, times it ran)`, in line order.
    pub lines: Vec<(usize, u64)>,
}

impl FileCoverage {
    pub fn run(&self) -> usize {
        self.lines.iter().filter(|(_, count)| *count > 0).count()
    }
}

impl Coverage {
    /// Reads the counters written by the program (one number per line of
    /// code, in the order of `lines`). Counters missing from the text (a
    /// program that never reached its end) count as zero.
    pub fn read(lines: &Lines, source: &SourceMap, counts: &str) -> Coverage {
        let counts: Vec<u64> = counts
            .lines()
            .map(|line| line.trim().parse().unwrap_or(0))
            .collect();
        Coverage::from_counts(lines, source, &counts)
    }

    pub fn from_counts(lines: &Lines, source: &SourceMap, counts: &[u64]) -> Coverage {
        let mut files: Vec<FileCoverage> = Vec::new();
        for (probe, (file, line)) in lines.lines.iter().enumerate() {
            let count = counts.get(probe).copied().unwrap_or(0);
            let name = &source.files[*file].name;
            match files.last_mut() {
                Some(last) if last.name == *name => last.lines.push((*line, count)),
                _ => files.push(FileCoverage {
                    name: name.clone(),
                    text: source.files[*file].text.clone(),
                    lines: vec![(*line, count)],
                }),
            }
        }
        Coverage { files }
    }

    /// Adds the counts of another run of the same program.
    pub fn add(&mut self, other: &Coverage) {
        for (mine, theirs) in self.files.iter_mut().zip(&other.files) {
            for (line, count) in mine.lines.iter_mut().zip(&theirs.lines) {
                line.1 += count.1;
            }
        }
    }

    /// The summary `dst coverage` prints: a line per file, with the lines
    /// that never ran, then the total.
    pub fn summary(&self) -> String {
        let width = self
            .files
            .iter()
            .map(|file| file.name.chars().count())
            .max()
            .unwrap_or(0)
            .max("total".len());
        let mut text = String::new();
        let (mut all, mut run) = (0, 0);
        for file in &self.files {
            all += file.lines.len();
            run += file.run();
            let _ = write!(
                text,
                "{:width$}  {:>6}  {}/{}",
                file.name,
                percent(file.run(), file.lines.len()),
                file.run(),
                file.lines.len(),
            );
            let missed = missed_ranges(&file.lines);
            if !missed.is_empty() {
                let _ = write!(text, "  not run: {missed}");
            }
            text.push('\n');
        }
        let _ = writeln!(
            text,
            "{:width$}  {:>6}  {}/{}",
            "total",
            percent(run, all),
            run,
            all
        );
        text
    }

    /// The report in LCOV's tracefile format, which editors (Coverage
    /// Gutters), Codecov, Coveralls and `genhtml` read.
    pub fn lcov(&self) -> String {
        let mut text = String::new();
        for file in &self.files {
            let path = std::fs::canonicalize(&file.name)
                .map(|path| crate::source::shown_path(&path))
                .unwrap_or_else(|_| file.name.clone());
            let _ = writeln!(text, "TN:");
            let _ = writeln!(text, "SF:{path}");
            for (line, count) in &file.lines {
                let _ = writeln!(text, "DA:{line},{count}");
            }
            let _ = writeln!(text, "LF:{}", file.lines.len());
            let _ = writeln!(text, "LH:{}", file.run());
            let _ = writeln!(text, "end_of_record");
        }
        text
    }
}

impl Coverage {
    /// The HTML report: `index.html`, a table of the files, and a page per
    /// file (`<n>.html`) with its text, each line of code marked as run (with
    /// its count) or not. `(file name, contents)` pairs, to write into a
    /// folder. The pages need nothing else: their style is inside.
    pub fn html(&self) -> Vec<(String, String)> {
        let mut pages = Vec::new();
        let (mut all, mut run) = (0, 0);
        let mut rows = String::new();
        for (index, file) in self.files.iter().enumerate() {
            all += file.lines.len();
            run += file.run();
            let page = format!("{index}.html");
            let share = share(file.run(), file.lines.len());
            let _ = writeln!(
                rows,
                "<tr><td><a href=\"{page}\">{}</a></td><td class=\"bar\"><span style=\"width:{share:.1}%\"></span></td><td>{}</td><td>{}/{}</td></tr>",
                escape(&file.name),
                percent(file.run(), file.lines.len()),
                file.run(),
                file.lines.len()
            );
            pages.push((page, file_page(file)));
        }
        let index = format!(
            "{HEAD}<title>Coverage</title></head><body><h1>Coverage</h1>\n<p>{} of {} lines of code ran ({}).</p>\n<table class=\"files\"><tr><th>File</th><th></th><th>Lines run</th><th></th></tr>\n{rows}</table></body></html>\n",
            run,
            all,
            percent(run, all)
        );
        pages.insert(0, ("index.html".to_string(), index));
        pages
    }
}

const HEAD: &str = "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><style>\
body{font:14px/1.5 system-ui,sans-serif;margin:2rem;color:#1f2328;background:#fff}\
a{color:#0969da}table.files{border-collapse:collapse}table.files td,table.files th{padding:.25rem .75rem;text-align:left}\
td.bar{width:12rem}td.bar span{display:block;height:.6rem;background:#2da44e;border-radius:.3rem}\
td.bar{background:linear-gradient(#f0f0f0,#f0f0f0) no-repeat center/100% .6rem}\
pre{font:13px/1.45 ui-monospace,monospace;margin:0}table.code{border-collapse:collapse;width:100%}\
table.code td{padding:0 .5rem;vertical-align:top;white-space:pre}td.number,td.count{color:#8c959f;text-align:right;user-select:none}\
tr.run td.text{background:#dafbe1}tr.missed td.text{background:#ffebe9}tr.missed td.count{color:#cf222e}\
@media (prefers-color-scheme:dark){body{background:#0d1117;color:#e6edf3}a{color:#4493f8}\
tr.run td.text{background:#12261e}tr.missed td.text{background:#2d1214}}</style>";

fn file_page(file: &FileCoverage) -> String {
    let counts: std::collections::HashMap<usize, u64> = file.lines.iter().copied().collect();
    let mut rows = String::new();
    for (index, text) in file.text.lines().enumerate() {
        let line = index + 1;
        let (class, count) = match counts.get(&line) {
            Some(0) => ("missed", "0".to_string()),
            Some(count) => ("run", format!("{count}×")),
            None => ("", String::new()),
        };
        let _ = writeln!(
            rows,
            "<tr class=\"{class}\" id=\"L{line}\"><td class=\"number\">{line}</td><td class=\"count\">{count}</td><td class=\"text\">{}</td></tr>",
            escape(text)
        );
    }
    format!(
        "{HEAD}<title>{name}: coverage</title></head><body><p><a href=\"index.html\">All files</a></p><h1>{name}</h1>\n<p>{} of {} lines of code ran ({}).</p>\n<pre><table class=\"code\">\n{rows}</table></pre></body></html>\n",
        file.run(),
        file.lines.len(),
        percent(file.run(), file.lines.len()),
        name = escape(&file.name),
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn share(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        100.0
    } else {
        part as f64 * 100.0 / whole as f64
    }
}

fn percent(part: usize, whole: usize) -> String {
    if whole == 0 {
        return "100.0%".into();
    }
    format!("{:.1}%", part as f64 * 100.0 / whole as f64)
}

/// The lines that never ran, as `3, 7-9, 12`: a range joins lines of code
/// that follow one another (blank lines and comments between them do not
/// break it, as they are not lines of code).
fn missed_ranges(lines: &[(usize, u64)]) -> String {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut open = false;
    for (line, count) in lines {
        if *count > 0 {
            open = false;
            continue;
        }
        match ranges.last_mut() {
            Some(range) if open => range.1 = *line,
            _ => ranges.push((*line, *line)),
        }
        open = true;
    }
    ranges
        .iter()
        .map(|(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}-{last}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_lines_are_joined_into_ranges() {
        let lines = [(1, 1), (2, 0), (4, 0), (5, 3), (7, 0)];
        assert_eq!(missed_ranges(&lines), "2-4, 7");
        assert_eq!(missed_ranges(&[(1, 2)]), "");
    }
}
