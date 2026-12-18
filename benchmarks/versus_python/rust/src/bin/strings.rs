// Text: build 200,000 lines, join them, split them, and change their words.
fn main() {
    let text = (0..200_000)
        .map(|n| format!("Line {n}: the quick brown fox jumps over the lazy dog"))
        .collect::<Vec<_>>()
        .join("\n");
    let lines: Vec<&str> = text.lines().collect();
    let loud: Vec<String> = lines
        .iter()
        .map(|line| line.replace("fox", "cat").to_uppercase())
        .collect();
    println!("{}", text.len());
    println!(
        "{}",
        loud.iter()
            .map(|line| line.split_whitespace().count())
            .sum::<usize>()
    );
    println!("{}", loud.iter().filter(|line| line.contains('7')).count());
    println!("{}", loud[123]);
}
