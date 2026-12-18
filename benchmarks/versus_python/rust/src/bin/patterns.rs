// Patterns and hashes: 200,000 log lines searched with two regular
// expressions (the regex crate), then each line's SHA-256 (the sha2 crate).
use regex::Regex;
use sha2::{Digest, Sha256};
use std::fmt::Write;

fn main() {
    let paid = Regex::new(r"user(\d+)@example\.com paid (\d+) EUR").unwrap();
    let sevens = Regex::new(r"user\d*7@").unwrap();
    let lines: Vec<String> = (0..200_000)
        .map(|n| {
            format!(
                "2026-12-{} user{n}@example.com paid {} EUR",
                n % 28 + 1,
                n % 997
            )
        })
        .collect();
    let total: i64 = lines
        .iter()
        .map(|line| {
            paid.captures(line)
                .map_or(0, |found| found[2].parse::<i64>().unwrap())
        })
        .sum();
    println!("{total}");
    println!(
        "{}",
        lines.iter().filter(|line| sevens.is_match(line)).count()
    );
    let hashes: Vec<String> = lines
        .iter()
        .map(|line| {
            Sha256::digest(line.as_bytes()).iter().fold(
                String::with_capacity(64),
                |mut hex, byte| {
                    write!(hex, "{byte:02x}").unwrap();
                    hex
                },
            )
        })
        .collect();
    println!(
        "{}",
        hashes.iter().filter(|value| value.starts_with('0')).count()
    );
    println!("{}", hashes[7]);
}
