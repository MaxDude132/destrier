// Independent work: the same twelve calls as parallel.rs, spread over one
// thread per core (DESTRIER_THREADS, like Python's parallel_processes.py),
// each thread taking the next call left.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

fn fibonacci(n: i64) -> i64 {
    if n < 2 {
        n
    } else {
        fibonacci(n - 1) + fibonacci(n - 2)
    }
}

fn main() {
    let inputs = [30, 31, 30, 31, 30, 31, 30, 31, 30, 31, 30, 31];
    let workers = std::env::var("DESTRIER_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| thread::available_parallelism().map_or(1, |count| count.get()));
    let next = AtomicUsize::new(0);
    let total: i64 = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut sum = 0;
                    while let Some(&n) = inputs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        sum += fibonacci(n);
                    }
                    sum
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .sum()
    });
    println!("{total}");
}
