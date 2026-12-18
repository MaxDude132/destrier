// Independent work: twelve slow calls that depend on nothing but their
// argument, one after the other (what a plain Rust program does).
// black_box keeps the twelve calls: without it LLVM sees that `fibonacci`
// has no effects and makes only one call per distinct argument.
use std::hint::black_box;

fn fibonacci(n: i64) -> i64 {
    if n < 2 {
        n
    } else {
        fibonacci(n - 1) + fibonacci(n - 2)
    }
}

fn main() {
    let results: Vec<i64> = [30, 31, 30, 31, 30, 31, 30, 31, 30, 31, 30, 31]
        .into_iter()
        .map(|n| fibonacci(black_box(n)))
        .collect();
    println!("{}", results.iter().sum::<i64>());
}
