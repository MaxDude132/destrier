//! `dst bench`: runs the `@benchmark` functions of a project and says how
//! long a call of each takes. They are found, imported and compiled as tests
//! are (`crate::testing`); the program written calls `measure` on the one
//! its first argument names, and the runtime (`destrier_measured`) calls it
//! again and again and writes how long that took, a sample a line. One runs
//! at a time, in a process of its own.

use crate::testing::Test;
use serde_json::{Value, json};
use std::path::Path;

/// What `dst bench` was asked.
#[derive(Default)]
pub struct Options {
    /// Where to write the results.
    pub save: Option<String>,
    /// Results saved before, to compare with.
    pub compare: Option<String>,
}

/// How long a call takes, in nanoseconds: the median of the samples, and how
/// far from it half of them are, at most.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Measure {
    median: f64,
    spread: f64,
}

impl Measure {
    /// From the runtime's report: `<calls> <nanoseconds>` lines.
    fn read(report: &str) -> Option<Measure> {
        let mut samples: Vec<f64> = report
            .lines()
            .filter_map(|line| {
                let (calls, time) = line.split_once(' ')?;
                Some(time.parse::<f64>().ok()? / calls.parse::<f64>().ok()?)
            })
            .collect();
        let median = middle(&mut samples)?;
        let mut distances: Vec<f64> = samples
            .iter()
            .map(|sample| (sample - median).abs())
            .collect();
        Some(Measure {
            median,
            spread: middle(&mut distances)?,
        })
    }

    /// `faster`, `slower` or `same` than `before`, and by how many percent.
    /// A change within three times what the samples of either differ by, or
    /// within 2%, is noise.
    fn change(&self, before: &Measure) -> String {
        let percent = (self.median / before.median - 1.0) * 100.0;
        let noise = 3.0 * self.spread.max(before.spread) / before.median * 100.0;
        if percent.abs() < noise.max(2.0) {
            "about the same".to_string()
        } else if percent < 0.0 {
            format!("{:.0}% faster", -percent)
        } else {
            format!("{percent:.0}% slower")
        }
    }
}

fn middle(values: &mut [f64]) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let half = values.len() / 2;
    match values.len() {
        0 => None,
        length if length % 2 == 1 => Some(values[half]),
        _ => Some((values[half - 1] + values[half]) / 2.0),
    }
}

/// `12.3 µs`: three digits, in the unit that fits.
fn time_text(nanoseconds: f64) -> String {
    let (value, unit) = [(1e9, "s"), (1e6, "ms"), (1e3, "µs")]
        .into_iter()
        .find(|(size, _)| nanoseconds >= *size)
        .map_or((nanoseconds, "ns"), |(size, unit)| {
            (nanoseconds / size, unit)
        });
    let digits = if value < 10.0 {
        2
    } else {
        usize::from(value < 100.0)
    };
    format!("{value:.digits$} {unit}")
}

/// Runs each benchmark in its own process of `executable` and prints how
/// long a call takes. Returns whether all ran.
pub fn run(
    executable: &Path,
    benchmarks: &[Test],
    options: &Options,
    work: &Path,
) -> Result<bool, String> {
    let before = match &options.compare {
        None => None,
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|error| format!("cannot read `{path}`: {error}"))?;
            let saved: Value = serde_json::from_str(&text)
                .map_err(|_| format!("`{path}` holds no results saved by `dst bench --save`"))?;
            Some(saved)
        }
    };
    let width = |text: fn(&Test) -> &str| {
        benchmarks
            .iter()
            .map(|one| text(one).chars().count())
            .max()
            .unwrap_or(0)
    };
    let (files, names) = (width(|one| &one.file), width(|one| &one.name));
    let mut all_ran = true;
    let mut results = serde_json::Map::new();
    for (index, benchmark) in benchmarks.iter().enumerate() {
        let report = work.join("benchmark.txt");
        let _ = std::fs::remove_file(&report);
        let mut command = std::process::Command::new(executable);
        crate::driver::libraries_beside_dst(&mut command);
        let output = command
            .arg(index.to_string())
            .env("DESTRIER_BENCHMARK_REPORT", &report)
            .env("DESTRIER_TEST_FOLDER", work)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| format!("cannot run the benchmarks: {error}"))?;
        let start = format!("{:files$}  {:names$}", benchmark.file, benchmark.name);
        let measure = Measure::read(&std::fs::read_to_string(&report).unwrap_or_default())
            .filter(|_| output.status.success());
        let Some(measure) = measure else {
            all_ran = false;
            let errors = String::from_utf8_lossy(&output.stderr);
            println!("{start}  FAIL  {}", errors.trim_end());
            continue;
        };
        let key = format!("{}  {}", benchmark.file, benchmark.name);
        let change = before.as_ref().map_or(String::new(), |before| {
            let number = |name| before[&key][name].as_f64();
            match (number("nanoseconds"), number("spread")) {
                (Some(median), Some(spread)) => {
                    format!("  {}", measure.change(&Measure { median, spread }))
                }
                _ => "  new".to_string(),
            }
        });
        println!(
            "{start}  {:>9}  ±{:.1}%{change}",
            time_text(measure.median),
            measure.spread / measure.median * 100.0
        );
        results.insert(
            key,
            json!({"nanoseconds": measure.median, "spread": measure.spread}),
        );
    }
    if let Some(path) = &options.save {
        let text = serde_json::to_string_pretty(&Value::Object(results)).unwrap_or_default();
        std::fs::write(path, text + "\n")
            .map_err(|error| format!("cannot write `{path}`: {error}"))?;
    }
    Ok(all_ran)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_give_a_median_and_a_spread() {
        let measure = Measure::read("10 1000\n10 1100\n10 1020\n10 990\n10 5000\n").unwrap();
        assert_eq!(measure.median, 102.0);
        assert_eq!(measure.spread, 3.0);
        let of = |median| Measure {
            median,
            spread: 1.0,
        };
        assert_eq!(of(100.0).change(&of(102.0)), "about the same");
        assert_eq!(of(50.0).change(&of(100.0)), "50% faster");
        assert_eq!(of(150.0).change(&of(100.0)), "50% slower");
    }

    #[test]
    fn times_have_three_digits() {
        let texts = [1.234, 45.67, 999.0, 1500.0, 2.5e7, 3e9].map(time_text);
        assert_eq!(
            texts,
            [
                "1.23 ns", "45.7 ns", "999 ns", "1.50 µs", "25.0 ms", "3.00 s"
            ]
        );
    }
}
