// Maps: count 500,000 words drawn from 20,000 distinct ones, one key at a
// time, then read every count back.
use std::collections::HashMap;

fn word(n: i64) -> String {
    format!("w{}", (n * 7919) % 20000)
}

fn main() {
    let mut counts: HashMap<String, i64> = HashMap::new();
    for n in 0..500_000 {
        *counts.entry(word(n)).or_insert(0) += 1;
    }
    let mut total = 0;
    for n in 0..200_000 {
        total += counts.get(&word(n)).copied().unwrap_or(0);
    }
    println!("{}", counts.len());
    println!("{total}");
    println!("{}", counts.keys().min().unwrap());
}
