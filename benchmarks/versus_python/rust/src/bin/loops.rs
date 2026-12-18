// Integer loops: 20 million steps of arithmetic folded into one total.
fn main() {
    let mut total: i64 = 0;
    for n in 0..20_000_000i64 {
        total += (n * n + 3 * n) % 1000;
    }
    println!("{total}");
}
