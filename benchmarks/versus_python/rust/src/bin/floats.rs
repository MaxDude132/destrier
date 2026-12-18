// Float arithmetic: a 600 x 400 Mandelbrot set, up to 200 steps per point.
fn escape(cr: f64, ci: f64) -> i64 {
    let (mut zr, mut zi) = (0.0f64, 0.0f64);
    let mut steps = 0;
    while steps < 200 && zr * zr + zi * zi <= 4.0 {
        (zr, zi) = (zr * zr - zi * zi + cr, 2.0 * zr * zi + ci);
        steps += 1;
    }
    steps
}

fn main() {
    let mut total = 0;
    for y in 0..400 {
        let ci = y as f64 / 200.0 - 1.0;
        for x in 0..600 {
            total += escape(x as f64 / 200.0 - 2.0, ci);
        }
    }
    println!("{total}");
}
