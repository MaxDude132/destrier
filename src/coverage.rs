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
                .map(|path| path.display().to_string())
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
