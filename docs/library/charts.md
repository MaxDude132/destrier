# Charts

The `charts` module draws columns, lines and rings from numbers. A chart is a widget of the [`ui`](ui.md) module: it goes anywhere another does, in a page and in a window, takes a `style`, and follows the theme, light or dark.

```destrier
from ui import App, Ui, Step, column
from charts import Series, bar_chart, line_chart, ring_chart, chart_table

enum Msg {
    Nothing
}

fun dollars(value: Float) -> String {
    match value.round().to_int() {
        Failure(_) => "?"
        whole => "{whole} $"
    }
}

fun view(state: Int) -> Ui<Msg> {
    months = ["Jan", "Feb", "Mar"]
    series = [Series("Sales", [1200.0, 1900.0, 700.0]), Series("Costs", [800.0, 900.0, 930.0])]
    column(gap = 24) {
        bar_chart(months, series, label = "Sales and costs", format = dollars)
        line_chart(months, series, label = "The same, as lines", area = true)
        ring_chart(["Rent" -> 900.0, "Food" -> 300.0], label = "Spending")
        chart_table(months, series, format = dollars)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

app = App(0, view, update)
print(app.test().ui_text().contains("Sales and costs"))
```

Output:

```text
true
```

| Function | What it shows |
|---|---|
| `bar_chart(labels, series, label, height = 200, stacked = false, format)` | A group of columns for each label; with `stacked`, one column of them all. Values under zero go down from the zero line |
| `line_chart(labels, series, label, height = 200, area = false, from_zero = false, format)` | A line for each series; with `area`, the room under it tinted. Its axis starts near the lowest value, unless `from_zero` or `area` |
| `ring_chart(parts, label, size = 180, format)` | The parts of one whole, each with its value and its share |
| `chart_table(labels, series, format)` | The same numbers as a table |

A `Series` has a `name`, its `values` (one for each label; a missing one is left out) and, if wanted, its `color`. Without it, series take the colors of `chart_colors()` in their order: eight that stay apart for people who see colors differently, on light and dark backgrounds. With more than eight, cut the chart into several.

`format` writes a value on the axis and in the tooltips. Without it, `12500.0` is `12.5K`.

The pointer over a column tells its value; over a line chart, those of every series at that place. A line chart and a ring read all their numbers to a screen reader; columns are best given with a `chart_table` near them.
