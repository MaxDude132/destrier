// Class keys: count 500,000 points among 20,000 distinct ones, then read the
// counts back. The key is a struct that derives Hash and Eq (by its fields).
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Point {
    x: i64,
    y: i64,
}

fn point(n: i64) -> Point {
    let m = n * 7919 % 20000;
    Point {
        x: m / 100,
        y: m % 100,
    }
}

fn main() {
    let mut counts: HashMap<Point, i64> = HashMap::new();
    for n in 0..500_000 {
        *counts.entry(point(n)).or_insert(0) += 1;
    }
    println!("{}", counts.len());
    println!(
        "{}",
        (0..500_000)
            .map(|n| counts.get(&point(n)).copied().unwrap_or(0))
            .sum::<i64>()
    );
}
