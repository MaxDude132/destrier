// Objects: make 300,000 small objects, copy them with changes, and walk a
// point 2 million steps, one new value per step.
#[derive(Clone)]
struct Point {
    x: i64,
    y: i64,
    label: String,
}

fn main() {
    let points: Vec<Point> = (0..300_000)
        .map(|n| Point {
            x: n,
            y: n * 2,
            label: format!("point {n}"),
        })
        .collect();
    let copies: Vec<Point> = points
        .iter()
        .map(|point| Point {
            x: point.x + 1,
            ..point.clone()
        })
        .collect();
    let mut walked = Point {
        x: 0,
        y: 0,
        label: "start".to_string(),
    };
    for step in 0..2_000_000 {
        walked = Point {
            x: walked.x + step,
            y: walked.y - step,
            ..walked
        };
    }
    let size = |p: &Point| p.x + p.y + p.label.len() as i64;
    println!(
        "{}",
        points.iter().map(size).sum::<i64>() + copies.iter().map(size).sum::<i64>()
    );
    println!("{}", walked.x + walked.y);
}
