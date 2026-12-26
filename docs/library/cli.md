# Command-line options

`from cli import parse_arguments, option, ArgumentError`

`parse_arguments<Options>(arguments())` fills a class of yours from the command line, the way `parse<User>(text)` of [`json`](json.md) fills one from JSON. It gives `Options ! ArgumentError`. The fields are the options, their types say what each takes, their defaults are the defaults, and the comments above them are the help.

```destrier
from cli import parse_arguments

enum Mode {
    Major
    Minor
}

class Options {
    // How many bars to write.
    bars: Int
    // The file to write.
    output: String?
    // Major or minor.
    mode: Mode = Mode.Major
    // Beats per minute.
    tempo: Int = 120
    verbose: Bool = false
}

fun shown(arguments: List<String>) -> String {
    match parse_arguments<Options>(arguments) {
        Failure(problem) => problem.message
        options => "{options.bars} bars at {options.tempo}, to {options.output ?? "nowhere"}"
    }
}

print(shown(["--bars", "16", "--tempo=90", "-o", "song.mid"]))
print(shown(["--bars", "many"]))
print(shown(["--bras", "16"]))

match parse_arguments<Options>(["--help"]) {
    Failure(problem) => print(problem.usage)
    options => print("no help")
}
```

```text output
16 bars at 90, to song.mid
`--bars` takes a whole number, not `many`
unknown option `--bras`
Options:
  -b, --bars <number>       How many bars to write. (required)
  -o, --output <text>       The file to write.
  -m, --mode <major|minor>  Major or minor. (default: major)
  -t, --tempo <number>      Beats per minute. (default: 120)
  -v, --verbose
  -h, --help                Shows this help
```

## A program's start

The program decides what a mistake does. This prints the help when it was asked for, or the mistake followed by the help, and stops:

```destrier
from cli import parse_arguments
from system import arguments, exit

class Options {
    // Who to greet.
    name: String = "world"
}

match parse_arguments<Options>(arguments()) {
    Failure(problem) => {
        if problem.help {
            print(problem)
            exit(0)
        }
        eprint(problem)
        exit(2)
    }
    options => print("Hello, {options.name}")
}
```

```text output
Hello, world
```

## Fields

| Field | On the command line |
| --- | --- |
| `tempo: Int` | `--tempo 90` or `--tempo=90`; required |
| `output_file: String` | `--output-file song.mid` |
| `swing: Float = 0.0` | `--swing 0.25`; may be left out, as any field with a default |
| `output: String?` | May be left out: `none` |
| `mode: Mode` | An enum whose variants hold nothing, by a variant's name: `--mode harmonic-minor` for `HarmonicMinor` (any case, with or without the dash). One with a `name() -> String` of its own goes by what that gives, `--meter 6/8`, in the help and the mistakes too |
| `verbose: Bool` | `--verbose`, `--no-verbose` or `--verbose=false`; false when left out |
| `track: List<String>` | Given several times: `--track piano --track bass`; also lists of `Int`, `Float` and enums |
| `arguments: List<String>` | The arguments that are not options, and all of those after `--` |

- The first letter of a field is its short name (`-t 90`). When several fields start with it, the first one declared keeps it, so an option added at the end never takes a short name away. `-h` is always the help.
- A field gives its own short name with `option`, below.
- When an option is given twice, the last one counts.
- A class without a field `arguments` refuses arguments that are not options.
- A negative number is a value, not an option: `--shift -3`.

## Choosing a short name

`option(default, short)`, written as a field's default value, gives the option's default and its short name: a letter or a digit, or `""` for none. A required option leaves the default out: `bars: Int = option(short = "n")`.

```destrier
from cli import parse_arguments, option

enum Mood {
    Calm
    Upbeat
}

class Options {
    // Beats per minute.
    tempo: Int = option(120, short = "b")
    // How the piece feels.
    mood: Mood? = option(none, short = "o")
}

match parse_arguments<Options>(["-b", "90"]) {
    Failure(problem) => print(problem)
    options => print(options.tempo)
}
match parse_arguments<Options>(["--help"]) {
    Failure(problem) => print(problem)
    options => print("no help")
}
```

```text output
90
Options:
  -b, --tempo <number>      Beats per minute. (default: 120)
  -o, --mood <calm|upbeat>  How the piece feels.
  -h, --help                Shows this help
```

## Headings

`option(default, short, heading)` with a `heading` starts a group of the help: the option and those declared after it are listed under it, until the next heading. Options before the first heading are under `Options`.

```destrier
from cli import parse_arguments, option

class Options {
    // The tonic.
    key: String = option("C", heading = "Music")
    // Beats per minute.
    tempo: Int = 120
    // Where the file goes.
    output: String = option("song.mid", heading = "Files")
}

match parse_arguments<Options>(["--help"]) {
    Failure(problem) => print(problem)
    options => print("no help")
}
```

```text output
Music:
  -k, --key <text>      The tonic. (default: C)
  -t, --tempo <number>  Beats per minute. (default: 120)
  -h, --help            Shows this help

Files:
  -o, --output <text>   Where the file goes. (default: song.mid)
```

## Options several commands share

A field whose type is a class made of such fields is not an option itself: its fields are, beside the others. The class is written once, and each command that takes these options has a field of it. In the options read, they are together, ready to be passed on. The field takes a `heading`, for the options of the class and those after it, and is given the class with its own defaults, `Details()`, or nothing.

`only_with` says which options may be given with one that stands apart: `only_with = ["output"]` refuses all others but `output`, and `only_with = []` refuses every other. It names fields, and a field of a class stands for all of its options.

```destrier
from cli import parse_arguments, option

class Details {
    // Tonic, such as C.
    key: String? = none
    // Beats per minute.
    tempo: Int? = option(none, short = "b")
}

class Options {
    // Composes a saved project again.
    project: String? = option(none, only_with = ["output"])
    details: Details = option(Details(), heading = "Details")
    // Where the file goes.
    output: String = option("song.mid", heading = "Files")
}

fun run(given: List<String>) {
    match parse_arguments<Options>(given) {
        Failure(problem) => print(problem.message)
        options => print("{options.details.key ?? "any key"}, {options.output}")
    }
}

run(["--key", "C", "-b", "90"])
run(["--project", "a.json", "--output", "a.mid"])
run(["--project", "a.json", "--key", "C"])
```

```text output
C, song.mid
any key, a.mid
`--key` does not go with `--project`, which only takes `--output`
```

Two options with the same name, or a short name given twice, are compile errors, whichever classes they come from.

## `ArgumentError`

| Member | Type | |
| --- | --- | --- |
| `message` | `String` | What is wrong, naming the option; empty when help was asked for |
| `usage` | `String` | The options with what they take, their descriptions and defaults |
| `help` | `Bool` | Whether the arguments held `--help` or `-h` |
| `to_string()` | `String` | The help when it was asked for; the message and the help otherwise |
