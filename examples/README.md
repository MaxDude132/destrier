# Murmur examples

Small but complete programs, each using a different part of the language and
its library. Run them from the repository root:

| Program | What it shows | Run it with |
| --- | --- | --- |
| [word_count.mur](word_count.mur) | command-line arguments, strings, maps, `fold`, `sorted_by_descending` | `mur run examples/word_count.mur examples/data/poem.txt 3` |
| [inventory.mur](inventory.mur) | `parse<T>` and `to_json` on classes, the `Json` enum | `mur run examples/inventory.mur` |
| [sales_report.mur](sales_report.mur) | CSV lines, failures as values, an enum of good and bad rows | `mur run examples/sales_report.mur` |
| [meeting_planner.mur](meeting_planner.mur) | time zones, dates, weekdays | `mur run examples/meeting_planner.mur` |
| [dice.mur](dice.mur) | random numbers as plain values | `mur run examples/dice.mur` |
| [note_index.mur](note_index.mur) | folders, `path`, an all-or-nothing `atomic` block | `mur run examples/note_index.mur` |
| [todo.mur](todo.mur) | commands read from standard input, a class that never changes | `mur run examples/todo.mur < examples/data/todo-commands.txt` |
| [library.mur](library.mur) | a `database` block (SQLite, or Postgres by its URL), table functions, references, `atomic` transactions, raw SQL over several lines, and the [migrations](migrations/Library/) that built its schema | `mur run examples/library.mur` |
| [task_board.mur](task_board.mur) | a web API with the `server` module: routes from annotations, path, query, header and JSON body parameters, validation, failures that carry their status, a dependency for signing in, middleware, a streamed CSV, a websocket, a `database` with its [migrations](migrations/Board/), atomic handlers, and `app.test` for the scripted session it runs | `mur run examples/task_board.mur`, or `mur run examples/task_board.mur serve` to serve it on port 8000 |
| [fetch_status.mur](fetch_status.mur) | HTTP requests and their failures | `printf 'https://example.com/\n' \| mur run examples/fetch_status.mur` |
| [counter.mur](counter.mur) | a page in the browser: state, `view`, `update` and messages, built to WebAssembly | `mur dev examples/counter.mur`, then open http://127.0.0.1:8000/ |
| [notes/](notes/) | a page talking to its own server: `Server(frontend = ...)`, classes shared by both, `fetch` commands and their answers | `mur run examples/notes/notes.mur`, then open http://127.0.0.1:8000/ |

`cargo test --test examples` runs them all and checks what they print against
`tests/examples/`. What writing them taught us about the language is item 71
of [docs/spec-questions.md](../docs/spec-questions.md), what the library
program taught us about databases is item 83, and what the task board taught
us about web servers is item 88, and what the browser pages taught us is item 89.
