# Destrier examples

Small but complete programs, each using a different part of the language and
its library. Run them from the repository root:

| Program | What it shows | Run it with |
| --- | --- | --- |
| [word_count.dst](word_count.dst) | command-line arguments, strings, maps, `fold`, `sorted_by_descending` | `dst run examples/word_count.dst examples/data/poem.txt 3` |
| [inventory.dst](inventory.dst) | `parse<T>` and `to_json` on classes, the `Json` enum | `dst run examples/inventory.dst` |
| [sales_report.dst](sales_report.dst) | CSV lines, failures as values, an enum of good and bad rows | `dst run examples/sales_report.dst` |
| [meeting_planner.dst](meeting_planner.dst) | time zones, dates, weekdays | `dst run examples/meeting_planner.dst` |
| [dice.dst](dice.dst) | random numbers as plain values | `dst run examples/dice.dst` |
| [note_index.dst](note_index.dst) | folders, `path`, an all-or-nothing `atomic` block | `dst run examples/note_index.dst` |
| [todo.dst](todo.dst) | commands read from standard input, a class that never changes | `dst run examples/todo.dst < examples/data/todo-commands.txt` |
| [library.dst](library.dst) | a `database` block (SQLite, or Postgres by its URL), table functions, references, `atomic` transactions, raw SQL over several lines, and the [migrations](migrations/Library/) that built its schema | `dst run examples/library.dst` |
| [task_board.dst](task_board.dst) | a web API with the `server` module: routes from annotations, path, query, header and JSON body parameters, validation, failures that carry their status, a dependency for signing in, middleware, a streamed CSV, a websocket, a `database` with its [migrations](migrations/Board/), atomic handlers, and `app.test` for the scripted session it runs | `dst run examples/task_board.dst`, or `dst run examples/task_board.dst serve` to serve it on port 8000 |
| [fetch_status.dst](fetch_status.dst) | HTTP requests and their failures | `printf 'https://example.com/\n' \| dst run examples/fetch_status.dst` |
| [counter.dst](counter.dst) | a page in the browser: state, `view`, `update` and messages, built to WebAssembly | `dst dev examples/counter.dst`, then open http://127.0.0.1:8000/ |
| [notes/](notes/) | a page talking to its own server: `Server(frontend = ...)`, classes shared by both, `fetch` commands and their answers | `dst run examples/notes/notes.dst`, then open http://127.0.0.1:8000/ |

`cargo test --test examples` runs them all and checks what they print against
`tests/examples/`. What writing them taught us about the language is item 71
of [docs/spec-questions.md](../docs/spec-questions.md), what the library
program taught us about databases is item 83, and what the task board taught
us about web servers is item 88, and what the browser pages taught us is item 89.
