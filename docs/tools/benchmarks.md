# Benchmarks

A benchmark is a function marked `@benchmark`. `dst bench` calls it again and again and says how long a call takes:

```destrier check
fun total(prices: List<Int>) -> Int {
    prices.sum()
}

@benchmark
fun totals_a_basket() -> Int {
    total([3, 5, 8, 13])
}
```

```text
$ dst bench
prices.dst  totals_a_basket  41.3 ns  ±1.2%
```

The time is the median of many samples, and `±` is how far from it half of the samples are at most. Programs are optimized as by `dst build`, and benchmarks run one at a time, each in its own process.

A benchmark takes no parameters, and gives back what it worked out, so that the work is not removed as unused.

## Setting up

A benchmark that needs data first returns a **function**. Its body runs once and is not measured; the function it returns is:

```destrier check
@benchmark
fun sorts_ten_thousand() -> () -> List<Int> {
    fun mixed(n: Int) -> Int {
        n * 7919 % 10007
    }
    numbers = (0..10000).to_list().map(mixed)
    fun work() -> List<Int> {
        numbers.sorted()
    }
    work
}
```

## Comparing

```sh
dst bench --save before.json      # keeps the results in a file
# ... change the program ...
dst bench --compare before.json   # and says what changed
```

```text
sorts.dst  sorts_ten_thousand  88.3 µs  ±4.1%  33% slower
sorts.dst  sums                6.57 µs  ±7.2%  about the same
```

A change smaller than what the samples vary by is `about the same`. Compare only results of one machine, with little else running on it.

`dst bench shop/` runs the benchmarks below a folder, `dst bench shop/prices.dst` those of one file, and `--match sort` those whose name or file contains the word. As under `dst test`, databases are fresh ones, and `dst run` and `dst build` leave benchmarks alone. `dst bench` exits with code 1 when a benchmark failed or panicked.
