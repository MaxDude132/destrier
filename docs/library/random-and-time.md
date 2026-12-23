# Random numbers and time

## `random`

```destrier
from random import Random, Draw
```

Random numbers are values like everything else. A `Random` generator never changes; each draw gives a `Draw<T>` holding the `value` drawn and the generator to draw the next value from, `next`. Passing `next` along by hand is what makes a program's random numbers the same on every run with the same seed, whatever the number of threads.

| Function or method | Gives | Notes |
| --- | --- | --- |
| `Random.seeded(seed)` | `Random` | Pure: the same seed always gives the same draws. Seeds next to each other (1, 2, 3...) give draws that have nothing in common |
| `Random.from_system()` | `Random` | Seeded by the operating system, different on every run (an effect) |
| `int_between(low, high)` | `Draw<Int>` | Both bounds included; any size of `Int` |
| `float()` | `Draw<Float>` | From 0.0 (included) to 1.0 (not included) |
| `bool()` | `Draw<Bool>` | |
| `pick(items)` | `Draw<T?>` | Each item equally likely; `none` for an empty list |
| `shuffled(items)` | `Draw<List<T>>` | Each order equally likely |
| `chance(probability)` | `Draw<Bool>` | `true` with the probability given: never for 0.0, always for 1.0 |
| `pick_weighted(items, weights)` | `Draw<T?>` | Each item as likely as its `Int` weight is large; an item with a weight of 0 or less, or without one, never comes; `none` when no item can |
| `stream(name)` | `Random` | A generator of its own for the name: what it gives depends on this generator and the name only |
| `split()` | `Draw<Random>` | A generator of its own as `value`, and the one to go on with as `next` |

`Draw<T>` has the fields `value: T` and `next: Random`.

```destrier
from random import Random

start = Random.seeded(42)
die = start.int_between(1, 6)
coin = die.next.bool()
color = coin.next.pick(["red", "green", "blue"])
print(die.value)
print(coin.value)
print(color.value ?? "nothing")
again = Random.seeded(42).int_between(1, 6)
print(again.value == die.value)          // same seed, same draws
```

```text output
5
false
red
true
```

To draw many values, thread the generator through a `fold` or a recursive function, carrying the `Draw` along:

```destrier
from random import Random, Draw

fun text(number: Int) -> String { "{number}" }

fun roll(drawn: Draw<List<Int>>, turn: Int) -> Draw<List<Int>> {
    die = drawn.next.int_between(1, 6)
    Draw(value = drawn.value.append(die.value), next = die.next)
}

empty: List<Int> = []
rolls = (1..=10).fold(Draw(value = empty, next = Random.seeded(7)), roll)
print(rolls.value.length())
print(rolls.value.all(on_a_die))

fun on_a_die(value: Int) -> Bool { value >= 1 && value <= 6 }

deck = Random.from_system().shuffled([1, 2, 3, 4, 5])
print(deck.value.sorted().map(text).join(" "))
```

```text output
10
true
1 2 3 4 5
```

A program with several stages that each draw numbers (the chords of a song, then its rhythm, then its melody) gives each stage its own stream. With one generator passed through all of them, a stage that starts drawing one more number would change everything the later stages give for the same seed:

```destrier
from random import Random

fun melody(random: Random) -> String {
    note = random.pick_weighted(["C", "D", "E", "G"], [8, 1, 8, 4])
    note.value ?? "rest"
}

start = Random.seeded(42)
rhythm = start.stream("rhythm")
print(rhythm.chance(0.5).value == start.stream("rhythm").chance(0.5).value)
print(melody(start.stream("melody")) == melody(Random.seeded(42).stream("melody")))
parts = start.split()
print(parts.value.state != parts.next.state)
```

```text output
true
true
true
```

The generator is a 48-bit linear congruential generator written in Destrier ([library/random.dst](../../library/random.dst)). It suits games, simulations and tests, not passwords or keys.

## `time`

```destrier
from time import now, sleep, Instant, Duration, Date, Time, DateTime, Zone, ZonedDateTime, Weekday, TimeError
```

The `time` module has instants, durations, calendar dates, times of day and time zones. Every type is a plain value. Only `now()`, `sleep`, `Zone.named` and `Zone.local` act on the outside world.

### Functions and effects

| Function | Gives | Notes |
| --- | --- | --- |
| `now()` | `Instant` | Reads the clock |
| `sleep(duration)` | `Unit` | Pauses its block |
| `within(limit, work)` | `T ! TimedOut` | What the function `work` gives, or a failure once `limit` has passed |
| `first_of(works)` | `T` | Runs every function of the list at the same time and gives the result of the first to finish |

`now()` waits for every statement above it in its block, so a clock read sees the work written before it done, even work whose result it does not read. Statements below it do not wait for it, unless they use what it read. Timing some work is just two clock reads around it:

```destrier
from time import now

fun fibonacci(n: Int) -> Int {
    if n < 2 { n } else { fibonacci(n - 1) + fibonacci(n - 2) }
}

start = now()
a = fibonacci(25)
b = fibonacci(25)                       // runs at the same time as `a`
took = now().since(start)               // waits for both
print("{a + b}, measured: {took.nanoseconds > 0}")
```

```text output
150050, measured: true
```

A call to a function that reads the clock waits the same way in the block of the call.

`sleep(duration)` is a barrier: every statement above it in its block happens first, and every statement below it waits for it.

```destrier
from time import now, sleep, Duration

start = now()
sleep(Duration.of_milliseconds(20))
waited = now().since(start)
print(waited.whole_milliseconds() >= 20)
```

```text output
true
```

### Time limits

`within` puts a limit on any piece of work, given as a function without parameters. A nested function takes what it needs from around it:

```destrier
from time import within, sleep, Duration, TimedOut

fun report(rows: Int) -> String ! TimedOut {
    fun build() -> String {
        sleep(Duration.of_milliseconds(rows))
        "{rows} rows"
    }
    within(Duration.of_seconds(2), build)!
}

print(report(5)!)
match report(60000) {
    Failure(late) => print(late)
    text => print(text)
}
```

```text output
5 rows
not done within 2s
```

- **Past the limit, `within` answers at once.** No effect of the work starts any more, in its nested limits and overlapping statements too. An effect that is already running (a request being sent, a file being written) finishes behind the program, unless the program ends first; `sleep` stops at once.
- **Computing is not interrupted:** a long calculation without effects goes on until its next effect, and its result is dropped.
- **A `with` block of the work still closes** what it opened.
- **The work's own failure is its result.** With `fetch` failing with an `HttpError`, `within(limit, fetch)!` is what `fetch` gave, a value or an `HttpError`, so `within(limit, fetch)!!` passes both failures up (as with any two calls, a function that does so needs an error type both turn into).
- **In an `atomic` block** the work stays part of the block: the limit is looked at before each of its effects and once it is done, and what it wrote is kept or undone with the block. Pages do the same, as they have one thread.
- **What work left behind held** (its lists and texts) is not given back to the system before the program ends, as after a panic. In a server, prefer the limits of the calls themselves (`timeout` in `http`) where they exist.

`first_of` runs several functions and gives the first result; the others are left behind the same way:

```destrier
from time import first_of, sleep, Duration

fun near() -> String {
    sleep(Duration.of_milliseconds(10))
    "near"
}

fun far() -> String {
    sleep(Duration.of_seconds(30))
    "far"
}

print(first_of([far, near]))
```

```text output
near
```

### `Duration`

A length of time in nanoseconds; it may be negative. It prints like `1h 2m 5.5s`, `250ms` or `0s`.

| Method | Gives |
| --- | --- |
| `Duration.of_nanoseconds(n)`, `of_milliseconds`, `of_seconds`, `of_minutes`, `of_hours`, `of_days` | `Duration` |
| `plus(other)`, `minus(other)`, `times(factor)` | `Duration` |
| `whole_milliseconds()`, `whole_seconds()`, `whole_minutes()`, `whole_hours()`, `whole_days()` | `Int`, rounded toward zero |
| `total_seconds()` | `Float` |
| `is_negative()`, `is_shorter_than(other)`, `equals(other)` | `Bool` |

The field `nanoseconds: Int` holds the length.

### `Instant`

A moment in time, independent of any zone. It prints in UTC, in ISO 8601: `2026-12-13T15:04:01.25Z`.

| Method | Gives | Notes |
| --- | --- | --- |
| `Instant.parse(text)` | `Instant ! TimeError` | Needs an offset: `Z` or `+01:00` |
| `Instant.of_unix_seconds(seconds)` | `Instant` | |
| `unix_seconds()` | `Int` | |
| `plus(duration)`, `minus(duration)` | `Instant` | |
| `since(earlier)` | `Duration` | |
| `is_before(other)`, `is_after(other)`, `equals(other)` | `Bool` | |
| `in_zone(zone)` | `ZonedDateTime` | The date and time shown in that zone |

### `Date`, `Time` and `DateTime`

A `Date` is a day of the calendar, a `Time` a time of day, and a `DateTime` both, with no zone: what a calendar and a wall clock show.

| Method | Gives | Notes |
| --- | --- | --- |
| `Date.of(year, month, day)` | `Date ! TimeError` | Fails for days that do not exist, such as February 30 |
| `Date.parse(text)` | `Date ! TimeError` | `2026-12-13` |
| `plus_days(n)`, `plus_months(n)`, `plus_years(n)` | `Date` | A day past the end of the month becomes its last day |
| `days_until(other)`, `days_since_epoch()`, `day_of_year()` | `Int` | |
| `weekday()` | `Weekday` | `Weekday.Monday` to `Weekday.Sunday` |
| `is_leap_year()`, `is_before(other)`, `is_after(other)`, `equals(other)` | `Bool` | |
| `at(time)` | `DateTime` | |
| `Time.of(hour, minute, second)` | `Time ! TimeError` | |
| `Time.parse(text)`, `Time.midnight()` | `Time ! TimeError`, `Time` | `07:05:09.120` |
| `DateTime.parse(text)` | `DateTime ! TimeError` | `2026-12-13T15:04:01`, or with a space instead of the `T` |
| `DateTime.plus(duration)` | `DateTime` | |
| `DateTime.in_zone(zone)` | `Instant` | The moment that wall clock time happens in the zone |

`Date` has the fields `year`, `month` and `day`; `Time` has `hour`, `minute`, `second` and `nanosecond`; `DateTime` has `date` and `time`.

### `Zone` and `ZonedDateTime`

| Method | Gives | Notes |
| --- | --- | --- |
| `Zone.named(name)` | `Zone ! TimeError` | From the system's zone database, such as `Europe/Paris` (an effect: it reads a file; in a page, the browser's database) |
| `Zone.local()` | `Zone ! TimeError` | This computer's zone: `TZ` when set, else the system's; in a page, the browser's (the player's wall clock) |
| `Zone.utc()` | `Zone` | |
| `Zone.fixed(offset)` | `Zone` | A fixed offset from UTC, given as a `Duration` |
| `offset_at(instant)` | `Duration` | |
| `ZonedDateTime.to_instant()`, `date()`, `time()` | `Instant`, `Date`, `Time` | |

A page has no zone files: there `Zone.local()` is the browser's zone, by its name in the database (`America/Toronto`), and both it and `Zone.named` take their changes from the browser's own database (`Intl`), from 1970 to 2100, so a program gives the same wall clock times natively and in a page.

A `ZonedDateTime` prints with its offset: `2026-07-01T14:00:00+02:00`. A wall clock time skipped when summer time starts uses the offset from before the change, and a time that happens twice when it ends uses the first one.

```destrier
from time import Instant, Duration, Date, Time, DateTime, Zone, Weekday

paris = Zone.named("Europe/Paris")!
moment = Instant.parse("2026-07-01T12:00:00Z")!
print(moment.in_zone(paris))
print(moment.in_zone(paris).time())
print(moment.plus(Duration.of_hours(36)))
print(moment.since(Instant.parse("2026-07-01T09:30:00Z")!))

leap = Date.of(2024, 2, 29)!
print(leap.plus_years(1))
print(leap.plus_days(366))
print(leap.weekday() is Weekday.Thursday)
print(leap.days_until(Date.of(2025, 1, 1)!))
print(leap.at(Time.of(9, 30, 0)!))
print(DateTime.parse("2026-12-24 18:00")!.in_zone(paris))
print(Duration.of_seconds(3725).plus(Duration.of_milliseconds(500)))

print(match Date.of(2026, 2, 30) {
    Failure(error) => error.to_string()
    date => date.to_string()
})
```

```text output
2026-07-01T14:00:00+02:00
14:00:00
2026-07-03T00:00:00Z
2h 30m
2025-02-28
2025-03-01
true
307
2024-02-29T09:30:00
2026-12-24T17:00:00Z
1h 2m 5.5s
there is no day 30 in 2026-02
```

A failure is a `TimeError { message }`.
