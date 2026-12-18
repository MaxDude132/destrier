// Lists: build a million numbers, map, filter, sort and sum them.
fn main() {
    let numbers: Vec<i64> = (0..1_000_000i64).map(|n| (n * 7919) % 1_000_003).collect();
    let mut ordered: Vec<i64> = numbers
        .iter()
        .filter(|&&n| n % 2 == 1)
        .map(|n| n / 2)
        .collect();
    ordered.sort();
    println!("{}", ordered.len());
    println!("{}", ordered.iter().sum::<i64>());
    println!("{}", ordered[ordered.len() / 2]);
    let reversed: Vec<i64> = numbers.iter().rev().copied().collect();
    println!(
        "{}",
        reversed[..3].iter().sum::<i64>() + numbers.iter().max().unwrap()
    );
}
