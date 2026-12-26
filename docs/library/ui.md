# Widgets: one interface for every target

```destrier check
from ui import App, Ui, Step, Style, Border, Align, Justify, Theme, Color, theme
from ui import column, row, stack, scroll, spacer, divider, list, text, heading, paragraph
from ui import image, button, link, page_header, page_footer, navigation, main_area, section, article
from ui import ui_text, fetch, after, go, Head, meta
```

The `ui` module builds screens from **widgets**: `column`, `row`, `text`, `button` and the rest. A program never names an HTML tag. It gives a tree of widgets, styled with `Style` values and a `Theme`, and the build target decides how the tree is shown. Built with `dst build --target web`, widgets become HTML elements with a generated stylesheet, rendered ahead for search engines like any [page](browser.md). Built natively (`dst run`, `dst build`, `dst dev`, `dst bundle`), the same program opens a window of the [graphics](graphics.md) engine and draws the same widgets there.

> Widgets replace the [browser](browser.md) module's HTML elements and `Page`: `dst fix` rewrites a page written with elements (see [From HTML elements to widgets](browser.md#from-html-elements-to-widgets)). The [design](../spec-questions.md#item-198) explains the choices.

[Emails](mail.md#messages-made-of-widgets) are written with the same widgets: a component that takes any message (`fun card<M>(...) -> Ui<M>`) serves both.

An app is Elm style, as pages are: a **state**, a pure **view** from the state to widgets, and a pure **update** from the state and a **message** to a `Step` (the next state, and commands such as `fetch`, `after`, `save` or `go`).

```destrier
from ui import App, Ui, Step, Style, theme, column, row, heading, text, button, ui_text

enum Msg {
    Add
    Clear
}

class Counter {
    count: Int = 0
}

fun view(counter: Counter) -> Ui<Msg> {
    column(gap = 12, padding = 24) {
        heading("Counter")
        row(gap = 8) {
            text("{counter.count}", size = 24, id = "count")
            button("Add", on_click = Msg.Add)
            button("Clear", on_click = Msg.Clear, enabled = counter.count > 0)
        }
    }
}

fun update(counter: Counter, message: Msg) -> Step<Counter, Msg> {
    match message {
        Msg.Add => Step(counter.with(count = counter.count + 1))
        Msg.Clear => Step(Counter())
    }
}

app = App(Counter(), view, update)
tried = app.test().click("Add").click("Add")
print(tried.state.count)
print(tried.ui_text())
```

```text output
2
column
  heading 1 "Counter"
  row
    text "2" [#count]
    button [clickable]
      text "Add"
    button [clickable]
      text "Clear"
```

`app.start()` shows it: in a page with `dst build --target web counter.dst` (or `dst dev --target web counter.dst`), inside a server with `Server(frontend = "web/app.dst")`, or in a window with `dst run counter.dst` (`dst dev counter.dst` opens it again after each change).

## Widgets

Every widget takes its content as a block, and a string written where a widget goes is `text`.

| Widget | What it is | On the web |
| --- | --- | --- |
| `column`, `row` | Widgets one under the other, or side by side | `div` with flexbox |
| `stack` | Widgets over each other, the last on top | `div` with a grid |
| `scroll` | A column that scrolls when its content does not fit | `div` with `overflow: auto` |
| `spacer(grow = 1)`, `spacer(size = 8)` | Room taking a share of what is left, or a fixed size | empty `div` |
| `divider()` | A thin line | `hr` |
| `list(ordered = false)` | Its widgets as the items of a list | `ul` or `ol`, `li` |
| `text(value)` | Text; `"\n"` starts a line | `span` |
| `heading(value, level = 1)` | A heading, levels 1 to 6 | `h1` to `h6` |
| `paragraph(value)` | A paragraph | `p` |
| `image(source, description)` | An image from a URL or path; the description is read by screen readers | `img` |
| `button(value, on_click, enabled)` | A button; turned off, it is shown so and sends nothing | `button` |
| `button(value, to = "/page", new_tab)` | A link that looks like a button: it opens a page of the app or an address, as `link` does (in a new tab too), and sends no message, even with `on_click`. An [email](mail.md#messages-made-of-widgets) can show it | `a` |
| `link(value, to, new_tab)` | A link to a page of the app (`url_for(post, slug = "x")`) or elsewhere. With `new_tab = true`, a browser opens it in a new tab (`target="_blank" rel="noopener"`), and the page stays as it is | `a` |
| `page_header`, `page_footer`, `navigation`, `main_area`, `section`, `article` | Columns that say which part of the page they are | `header`, `footer`, `nav`, `main`, `section`, `article` |

Every widget also takes `id` (a stable name, for tests and lists), `tooltip`, `hidden`, and most take `label` (what a screen reader says when the content does not tell) and `on_click`.

## Inputs

Inputs are kept in the state, as everything else is: `value` comes from the state, and `on_change` sends what the person typed, ticked, chose or slid, for `update` to keep. Without `on_change` an input shows its value and cannot be changed; `enabled = false` greys it out.

| Widget | What it is | On the web |
| --- | --- | --- |
| `text_field(value, on_change, label, placeholder, kind, on_submit, error, max_length)` | A line of text. `kind` is `FieldKind.Text`, `Password` (shown as dots), `Email`, `Number`, `Search`, `Url` or `Phone`; `on_submit` is sent on Enter; `error` shows under it in the theme's error color; no more than `max_length` characters can be typed | `label` around `input` |
| `text_area(value, on_change, label, placeholder, lines = 4, error)` | Several lines of text; Enter starts a line | `label` around `textarea` |
| `checkbox(checked, on_change, label)` | A box to tick; `on_change` gets the new `Bool` | `label` around `input type="checkbox"` |
| `choice(selected, options, on_change, label, names, look)` | One of `options`, as round buttons, or as a row of buttons with `look = ChoiceLook.Buttons`; `names` maps an option to the text shown for it | `fieldset` of `input type="radio"` |
| `slider(value, on_change, minimum = 0, maximum = 100, step = 1, label)` | A number set by dragging or with the arrow keys; `on_change` gets the `Float` | `input type="range"` |
| `date_field(value, on_change, label, first, last, error)` | A day: `value` is a `Date?`, and `on_change` gets the day chosen, or `none` when it was cleared. Days before `first` or after `last` cannot be chosen | `input type="date"`: the browser's calendar |

```destrier check
from ui import App, Ui, Step, FieldKind, column, text_field, checkbox, choice, slider, button

enum Msg {
    Email { text: String }
    Agreed { on: Bool }
    Plan { option: String }
    Seats { count: Float }
    Sent
}

class Signup {
    email: String = ""
    agreed: Bool = false
    plan: String = "free"
    seats: Float = 1.0
}

fun view(form: Signup) -> Ui<Msg> {
    error = if form.email != "" && !form.email.contains("@") { "Not an email address" } else { "" }
    column(gap = 12, padding = 24) {
        text_field(form.email, on_change = Msg.Email, label = "Email", kind = FieldKind.Email, on_submit = Msg.Sent, error = error)
        choice(form.plan, ["free", "team"], on_change = Msg.Plan, label = "Plan", names = Map("free" -> "Free", "team" -> "Team"))
        slider(form.seats, on_change = Msg.Seats, minimum = 1.0, maximum = 50.0, label = "Seats", enabled = form.plan == "team")
        checkbox(form.agreed, on_change = Msg.Agreed, label = "I agree to the terms")
        button("Sign up", on_click = Msg.Sent, enabled = form.agreed && error == "")
    }
}

fun update(form: Signup, message: Msg) -> Step<Signup, Msg> {
    match message {
        Msg.Email { text } => Step(form.with(email = text))
        Msg.Agreed { on } => Step(form.with(agreed = on))
        Msg.Plan { option } => Step(form.with(plan = option))
        Msg.Seats { count } => Step(form.with(seats = count))
        Msg.Sent => Step(form)
    }
}

App(Signup(), view, update)
```

With `look = ChoiceLook.Buttons`, a choice is a row of buttons, the chosen one filled in, going on to a next line when they do not fit. `option_style` changes its buttons, `style_of` gives each option a style of its own over that (a function of the option), and `chosen_style` changes the chosen one besides. For a keyboard and a screen reader it is the same group as with round buttons. `label_style` changes the label of a choice, whatever its look:

```destrier check
from ui import App, Ui, Step, Style, Color, ChoiceLook, choice

fun chosen(part: String) -> String {
    part
}

fun colored(part: String) -> Style {
    match part {
        "Verse" => Style(background = Color.hex("#2b6cb0"), color = Color.hex("#ffffff"))
        "Chorus" => Style(background = Color.hex("#c05621"), color = Color.hex("#ffffff"))
        _ => Style()
    }
}

fun view(part: String) -> Ui<String> {
    choice(
        part,
        ["Verse", "Chorus", "Bridge"],
        on_change = chosen,
        label = "Part",
        look = ChoiceLook.Buttons,
        option_style = Style(corner = 999),
        style_of = colored,
        chosen_style = Style(bold = true, underline = true),
        label_style = Style(size = 20, bold = true),
    )
}

fun update(part: String, message: String) -> Step<String, String> {
    Step(message)
}

App("Verse", view, update)
```

Each input also takes a `name`, for a page a server answers without a program: inside a `form`, the inputs with a name are filled in and sent to the server (see [Pages of widgets](server.md#pages-of-widgets)). In an app, use `on_change`.

A date field's calendar, on the desktop, has the month's and the days' names in the app's language (its head's `language`), and starts the week on the day it starts there. Its arrows turn the month; with the focus, the arrow keys go to the next day or week, Backspace clears the field and Enter opens the calendar.

On the desktop the inputs are drawn by Destrier and work as text boxes do elsewhere: a click puts the caret, Tab and Shift+Tab move the focus from input to input (and to buttons and links, which Enter and Space then press), Escape lets go of it. In a text field the arrows, Home and End move the caret (with Shift they select), Backspace and Delete erase, letters come as the keyboard layout makes them (accents and capitals included), and Ctrl+A, Ctrl+C, Ctrl+X and Ctrl+V (Command on a Mac) select all, copy, cut and paste with the system clipboard. The arrows also move a focused slider or choice.

### A list put in order by hand

`reorderable_list(items, view, on_move)` shows a list whose items the person puts in order. Each row has a handle beside what `view` gives for its item, so the rest of the row still scrolls and clicks. `on_move` gets the place the item had and the one it has now, from 0, and `reordered(items, from, to)` gives the items in their new order:

```destrier
from ui import App, Ui, Step, reorderable_list, reordered, text

class State {
    gifts: List<String>
}

enum Msg {
    Moved { from: Int, to: Int }
}

fun same(gift: String) -> String {
    gift
}

fun row(gift: String) -> Ui<Msg> {
    text(gift)
}

fun view(state: State) -> Ui<Msg> {
    reorderable_list(state.gifts, row, Msg.Moved, label = same, key = same)
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Moved { from, to } => Step(State(reordered(state.gifts, from, to)))
    }
}

app = App(State(["Lamp", "Book", "Vase"]), view, update)
print(app.test().move_item("Lamp", 2).state.gifts)
```

```text
["Book", "Vase", "Lamp"]
```

The handle is dragged with the mouse or a finger, the other rows make room, and what scrolls the list scrolls when the item is held near its top or bottom; Escape puts the item back. With the focus on a handle, the arrow keys move the item by one place, Home and End to the start and the end, and the focus follows it.

| Setting | What it does |
| --- | --- |
| `label` | What an item is, for screen readers ("Move Lamp, 2 of 5", said again after each move with the keys) and for `move_item` in tests |
| `handle_label` | Those words in another language, from the item's label, its place from 1 and how many there are |
| `key` | A name of its own for each item, its row's `id`: the focus and what else the page keeps of a row's widgets follow the item |
| `enabled` | `false` keeps the order as it is |
| `gap`, `style`, `id`, `hidden` | As for a `column` |

The new order is the program's to keep: `on_move` is where to save it.

## Collections and overlays

| Widget | What it is | On the web |
| --- | --- | --- |
| `grid(columns = 2, gap)` | Its widgets in equal columns, row after row; see [Grids that share a height](#grids-that-share-a-height). With `arrow_keys = true`, the arrow keys go through its widgets (see [Keys](#keys-on-a-board)) | `div` with a CSS grid |
| `table(headers, rows)` | A table: a header cell for each header, then each row, a list of one widget a column | `table`, `thead`, `tbody`, `th`, `td` |
| `lazy_list(items, view, row_height = 40, height)` | A long list that scrolls, `view` making each item's row; every row is `row_height` pixels tall, so only the rows in sight are built and drawn in a window, and a page skips drawing the others | `div` of rows with `content-visibility: auto` |
| `switch(on, on_change, label)` | A switch for a setting that takes effect at once | `input type="checkbox" role="switch"` |
| `select(selected, options, on_change, label, names)` | One of `options` in a drop-down list | `select` |
| `menu(label, style, content, list_style, align) { menu_item(text, on_click, style) ... }` | A button opening a list of items under it; choosing one, a click elsewhere or Escape closes it. `style` is the button's, as `button`'s; `content` is a widget it shows in place of the label (an icon, a row), the label then naming it for screen readers; the list takes `list_style`, and `align` says which of its sides is at the button's (`Align.Start` the left, `Align.End` the right, for a menu at the right of the window, `Align.Center`, `Align.Stretch`) | `details` and `summary` |
| `disclosure(title, open, on_toggle) { ... }` | A button that shows and hides the widgets of its block: they are there while `open`, and a press sends `on_toggle`. Screen readers say whether it is open. `title_style` is the button's style; `id` is the whole's, and stands for the button in `focus(id)` and in a test's `click(id)` | a `button` with `aria-expanded`, its content under it |
| `dialog(on_close, title) { ... }` | A dialog in the middle of the window, over a dimmed page that does nothing until it closes; `on_close` is sent on Escape or a click beside it. It takes the keyboard's focus when it is shown (a field with `autofocus` in it keeps it), Tab stays in it, and the focus goes back to what opened it when it closes | a fixed `div role="dialog"` over a backdrop |
| `toast(on_close) { ... }` | A short note at the bottom of the window; the page under it still works, and a click sends `on_close` | a fixed `div role="status"` |

A dialog and a toast are shown while the view gives them, so the state says when they are open, as everything else: `if state.asking { dialog(on_close = Msg.Cancel, title = "Delete?") { ... } }`. To hide a toast after a while, send a message later with `after(3000, Msg.Hide)`. Menus and drop-down lists open and close by themselves: their being open is kept by the renderer, as the caret is.

```destrier check
from ui import App, Ui, Step, column, row, table, lazy_list, select, menu, menu_item, dialog, button, text

enum Msg {
    Sort { by: String }
    Ask
    Cancel
    Delete
}

class Files {
    names: List<String> = ["notes.txt", "photo.png"]
    sort: String = "name"
    asking: Bool = false
}

fun view(files: Files) -> Ui<Msg> {
    column(gap = 12, padding = 24) {
        row(gap = 12) {
            select(files.sort, ["name", "size"], on_change = Msg.Sort, label = "Sort by")
            menu("File") {
                menu_item("Delete all", on_click = Msg.Ask)
            }
        }
        table(["Name", "Kind"], files.names.map(line))
        lazy_list((1..10001).to_list(), number, row_height = 24, height = 240)
        if files.asking {
            dialog(on_close = Msg.Cancel, title = "Delete all files?") {
                text("This cannot be undone.")
                button("Delete", on_click = Msg.Delete)
            }
        }
    }
}

fun line(name: String) -> List<Ui<Msg>> {
    [text(name), text(name.split(".").last() ?? "")]
}

fun number(value: Int) -> Ui<Msg> {
    text("Line {value}")
}

fun update(files: Files, message: Msg) -> Step<Files, Msg> {
    match message {
        Msg.Sort { by } => Step(files.with(sort = by))
        Msg.Ask => Step(files.with(asking = true))
        Msg.Cancel => Step(files.with(asking = false))
        Msg.Delete => Step(files.with(names = [], asking = false))
    }
}

App(Files(), view, update)
```

### The menu bar

`App(menus = ...)` gives the app's menu bar: a function from the state to its `menu`s. On a Mac they are in the system's menu bar, between the app's own menu and Window. Elsewhere, pages included, they are in a bar over the view, whatever route it shows.

```destrier check
from ui import App, Ui, Step, Key, text, menu, menu_item, divider

enum Msg {
    New
    Save
    SaveAs
    Dark
}

class Draft {
    changed: Bool = false
    dark: Bool = false
}

fun menus(draft: Draft) -> List<Ui<Msg>> {
    [
        menu("File") {
            menu_item("New", Msg.New, shortcut = Key.Letter("n"))
            divider()
            menu_item("Save", Msg.Save, shortcut = Key.Letter("s"), enabled = draft.changed)
            menu_item("Save as...", Msg.SaveAs, shortcut = Key.Letter("s"), shift = true)
        },
        menu("View") {
            menu_item("Dark", Msg.Dark, checked = draft.dark)
        },
    ]
}

fun view(draft: Draft) -> Ui<Msg> {
    text(if draft.changed { "Not saved" } else { "Saved" })
}

fun update(draft: Draft, message: Msg) -> Step<Draft, Msg> {
    match message {
        Msg.New => Step(Draft(changed = true, dark = draft.dark))
        Msg.Save => Step(draft.with(changed = false))
        Msg.SaveAs => Step(draft.with(changed = false))
        Msg.Dark => Step(draft.with(dark = !draft.dark))
    }
}

App(Draft(), view, update, menus = menus)
```

An item's `shortcut` is a key that chooses it with Control, or Command on a Mac, and with Shift too when `shift` is true. It works while the menu is closed, for the items of any `menu` in sight, in the bar or not. An item turned off is not chosen, an open dialog hides the items behind it, and a text field with the focus keeps the keys that edit it (A, C, V and X). Browsers keep some shortcuts for themselves, such as Control+N, W and T: a page never gets those.

`menu_lines(menus)` gives the menus as text, for a test; `app.test().window().press(Key.Letter("s"), shortcut = true)` presses a shortcut.

### Tabs and progress

`tabs(selected, options, on_change, names)` shows one of several parts: a row of names, the one shown underlined, over the content of its block. The app keeps which one, as for a `choice`; for a keyboard and a screen reader it is a choice too. `option_style` and `chosen_style` change the names' look.

`progress(value, maximum = 1.0, label)` says how far something is; without a `value`, only that work goes on.

```destrier
from ui import App, Ui, Step, column, text, tabs, progress, date_field
from time import Date

class State {
    tab: String = "trip"
    day: Date? = none
}

enum Msg {
    Shown { tab: String }
    Picked { day: Date? }
}

fun view(state: State) -> Ui<Msg> {
    tabs(state.tab, ["trip", "files"], on_change = Msg.Shown, names = Map("trip" -> "Your trip", "files" -> "Files")) {
        match state.tab {
            "files" => column(gap = 12) {
                progress(3.0, maximum = 8.0, label = "Sending 8 files")
                progress(label = "Checking")
            }
            _ => date_field(state.day, on_change = Msg.Picked, label = "Leaving", first = Date(2026, 6, 1))
        }
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Shown { tab } => Step(state.with(tab = tab))
        Msg.Picked { day } => Step(state.with(day = day))
    }
}

app = App(State(), view, update)
test = app.test().pick_date("Leaving", Date(2026, 7, 14))
print(test.state.day is none)
print(test.choose("", "files").state.tab)
```

Output:

```text
false
files
```

Charts are widgets as well: see [charts](charts.md).

## Rich content

| Widget | What it is | On the web |
| --- | --- | --- |
| `rich_text { "Read " span("this", bold = true) ... }` | A paragraph in pieces that look different: `span(text, bold, italic, code, strike, link)`; a string is a plain piece | `p` with `strong`, `em`, `code`, `s`, `a` |
| `markdown(text)` | Markdown shown with widgets: headings, paragraphs, bold, italic, code, links, lists, quotations, code blocks, rules and images on their own line. HTML in it is shown as text, so Markdown from anyone is safe to show | the matching elements |
| `drawing(scene, width, height)` | A [graphics](graphics.md) scene: shapes, sprites, text, 3D, their messages sent to the app, with its own [frames, keys and pointers](graphics.md#drawings-among-widgets) | `canvas` |
| `fitted_drawing(scene, height)` | A drawing as wide as its place: `scene` is a function making the scene for the `Size` it has (see below) | `canvas` |
| `video(source, description)`, `audio(source)` | A video or a sound with the browser's controls (in a window, Destrier's: play and pause, a track to click, the time; see below) | `video`, `audio` |
| `on_target(web = ..., other = ...)` | Raw HTML on the web, a widget everywhere else | the HTML as written |

A `drawing` has the size it is given. `fitted_drawing(scene, height)` takes all the width there is, and calls `scene(size)` with the `Size` it got, again when that changes: a score puts more bars on a line where there is room. It is `height(width)` high, or as high as its style says (`height`, `grow`); 150 pixels without either:

```destrier check
from ui import App, Ui, Step, fitted_drawing
from graphics import Scene, Size, scene, rectangle, Color

// Sixteen bars, four on a line where they fit, else two.
fun per_line(width: Float) -> Int {
    if width >= 480.0 { 4 } else { 2 }
}

fun high(width: Float) -> Float {
    16.0 / per_line(width).to_float() * 40.0
}

fun bars(size: Size) -> Scene<Int> {
    each = per_line(size.width)
    wide = size.width / each.to_float()
    scene {
        for bar in 0..16 {
            rectangle(
                x = (bar % each.maximum(1)).to_float() * wide,
                y = (bar / each.maximum(1)).to_float() * 40.0,
                width = wide - 2.0,
                height = 38.0,
                fill = Color.hex("#dbe4ff"),
            )
        }
    }
}

fun view(state: Int) -> Ui<Int> {
    fitted_drawing(bars, height = high)
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(message)
}

App(0, view, update)
```

A page draws a drawing again only when its scene changed, and not while it is hidden.

Raw HTML and CSS exist only for the web, so they go through `on_target`, which also takes what to show on the other targets: a program always builds and shows something everywhere. `web_html(markup, tag = "div", css = "")` is HTML written as is (never put text from users in it: use `text` or `markdown` for that), and `web_style(css)` adds rules to the page's stylesheet. Neither is a widget, so neither can be used anywhere else.

```destrier check
from ui import App, Ui, Step, column, rich_text, span, markdown, drawing, on_target, web_html, link
from graphics import scene, circle, Color

enum Msg {
    Clicked
}

fun view(clicks: Int) -> Ui<Msg> {
    column(gap = 12, padding = 24) {
        rich_text {
            "Clicked "
            span("{clicks}", bold = true)
            " times. See "
            span("the guide", link = "/guide")
            "."
        }
        markdown("## Notes\n\n- **Fast**: builds in seconds\n- Runs `everywhere`")
        drawing(scene(background = Color.hex("#f1f3f5")) {
            circle(x = 50.0, y = 50.0, radius = 30.0, fill = Color.hex("#3b5bdb"), on_click = Msg.Clicked)
        }, width = 100.0, height = 100.0)
        on_target(
            web = web_html("<iframe src=\"https://www.youtube.com/embed/xyz\" allowfullscreen></iframe>"),
            other = link("Watch the video", to = "https://www.youtube.com/watch?v=xyz"),
        )
    }
}

fun update(clicks: Int, message: Msg) -> Step<Int, Msg> {
    Step(clicks + 1)
}

App(0, view, update)
```

## Styles

A `Style` sets how a widget looks and takes room. Every field is optional: a style sets only what it names. Sizes are whole logical pixels.

| Fields | What they do |
| --- | --- |
| `padding`, `padding_x`, `padding_y`, `margin`, `gap` | Room inside, outside, and between a layout's widgets |
| `width`, `height`, `min_width`, `max_width`, `min_height`, `max_height` | Sizes |
| `fill_width`, `fill_height`, `grow` | Take all the room, or a share of what is left (`grow = 1` on two widgets splits it evenly) |
| `align`, `justify`, `wrap` | Where a layout puts its widgets across it (`Align.Center`), how it spreads them along it (`Justify.SpaceBetween`), and whether a row goes on to a next line |
| `background`, `color`, `border`, `corner`, `shadow`, `opacity` | Colors, a `Border(width, color)`, round corners, a shadow from 0 to 3 |
| `gradient`, `texture`, `frame`, `shadows`, `outline` | Colors blending into each other (`Gradient(colors, angle, stops, radial, center_x, center_y)`), an image behind the content, tiled, stretched or cut to fill the widget (`Texture(source, size, tile, fit, center_x, center_y)`), a painted frame over both (`Frame(source, slice, width)`), several shadows, inset ones too (`Shadow(color, x, y, blur, spread, inset)`, in the place of `shadow`), and a line around the widget that takes no room (`Outline(width, color, offset)`) |
| `size`, `bold`, `italic`, `underline`, `strike`, `font`, `line_height`, `text_align`, `letter_spacing`, `text_case`, `text_shadows` | Text; `letter_spacing` adds pixels after each letter, `text_case` shows it `TextCase.Upper`, `Lower`, `Capitalize` or `AsWritten`, `text_shadows` puts shadows or glows under its letters (`Shadow`s; their `spread` and `inset` are not used) and passes on to the widgets inside |
| `sticky` | Kept in sight while the page (or the `scroll` holding it) scrolls, that many pixels under the top, as long as the widget holding it shows |
| `scroll_color`, `contain_scroll` | The color of the bar of a `scroll`, a `lazy_list` or a `dialog`, which is thin, and see-through in the color of the area's text when not set, so that it suits a dark panel; and whether a scroll that reaches the area's end stops there instead of going on to the page around it (in a window it always does) |
| `saturation`, `accent` | How colorful the widget and all inside it are (1.0 as they are, 0.0 grey), and the color `theme().accent` stands for inside it |
| `hover`, `pressed`, `focused`, `disabled` | Styles laid over this one in those states |
| `columns`, `min_column` | A grid's number of columns, or as many columns at least `min_column` pixels wide as fit |
| `window_height`, `max_window_height` | A share of the window's height (1.0 is all of it), whatever the widget holds; on a phone, what the browser's bars leave of it. `max_window_height` is the most it takes: `0.36` lets a picture have its own height in a tall window and give way in a low one; with `max_height` too, the smaller of the two counts |
| `short` | A style laid over this one, and over `narrow` and `wide`, in windows lower than the theme's `short` height (500): a phone held sideways |
| `under_height` | Styles for several heights of the window: `under_height = [700 -> Style(zoom = 0.9), 630 -> Style(zoom = 0.86)]`; see [Fitting a dense screen](#fitting-a-dense-screen) |
| `narrow`, `wide` | Styles laid over this one on screens narrower than the theme's `narrow` width (600) or at least its `wide` width (1,024) |
| `under` | Styles for the width of the widget's own place, whatever the window's: `under = [440 -> Style(columns = 4)]`; see [Styles for a widget's own width](#styles-for-a-widgets-own-width) |
| `under_around` | The same for the width of the nearest widget around it that has `under` |
| `zoom` | The widget and all inside it larger or smaller (1.0 as they are): sizes, text, gaps and borders are multiplied, and so is the room they take; see [Fitting a dense screen](#fitting-a-dense-screen) |
| `shift_x`, `shift_y`, `scale`, `rotate` | The widget drawn moved by so many pixels, scaled (1.0 as it is) and turned by so many degrees clockwise around its middle, without changing the room it takes or moving the widgets around it (`zoom` changes both) |
| `transition`, `appear`, `animation` | How it changes look, the look it starts from when it shows, and a look it goes to and back, over and over; see [Animations](#animations) |
| `order`, `hidden` | Where the widget goes among its siblings (lowest first, 0 when not set, the order written among equals), and whether it is left out, taking no room. Set in `narrow` or `wide`, they move a widget or show it only at some widths: `Style(narrow = Style(order = 1))` puts it after the others on phones, `Style(hidden = true, narrow = Style(hidden = false))` shows it only there |

The fields used most are also arguments of the widgets themselves (`column(gap = 12, padding = 24)`), laid over `style`. A look used in many places is a function, and `merge` or `with` change it:

```destrier
from ui import Style, Border, Color, theme

fun card() -> Style {
    Style(padding = 16, background = theme().card, border = Border(1, theme().outline), corner = 8, shadow = 1)
}

hovered = card().merge(Style(hover = Style(shadow = 2), narrow = Style(padding = 8)))
print(hovered.padding ?? 0)
print(card().with(padding = 4).padding ?? 0)
```

```text output
16
4
```

Each event of `on_pointer` holds the `size` its drawing has, so that a point can be told in the program's own units, whatever the width of the drawing: `pointer.at.x / pointer.size.width * 400.0` is where it is on a canvas 400 wide.

Fields apply in one fixed order (margin, border, background, padding, content), so the order they are written in never changes the result. On the web each distinct style is one generated CSS class, written once in the page's stylesheet; `narrow` and `wide` are media queries, so a page rendered ahead is already right for the screen before its script runs.

### Styles for a widget's own width

`narrow` and `wide` follow the width of the window. A widget beside others, or over a `fitted_drawing`, may need to follow the width of its own place: `under` holds styles for when the widget is narrower than so many pixels, and the narrowest one that fits wins. Here a score has 16 bars a line, 8 when it is narrower than 840 pixels, and 4 when it is narrower than 440:

```destrier
from ui import App, Style, Step, Ui, button, grid

fun score(state: Int) -> Ui<Int> {
    grid(
        style = Style(columns = 16, under = [840 -> Style(columns = 8), 440 -> Style(columns = 4)]),
    ) {
        for bar in 1..=16 { button("{bar}", on_click = bar, id = "bar-{bar}") }
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(message)
}

print(App(0, score, update).test().click("bar-7").state)
```

```text output
7
```

Such a widget takes the width of its place, as with `fill_width` (up to its `max_width`). What places it among its neighbours is its own: `width`, `min_width`, `max_width`, `margin`, `grow`, `fill_width`, `fill_height`, `order`, `hidden` and `sticky` are not read from the styles of `under`. `narrow`, `wide` and `short` win over them. A dialog, a toast and a menu do not take `under`. On the web these are container queries.

A widget inside such a grid is as wide as its cell, which does not tell how many columns there are. `under_around` holds styles for the width of the nearest widget around it that has `under`. Here the names of the bars get smaller when the score has 4 bars a line, whatever the width of a bar:

```destrier
from ui import App, Style, Step, Ui, button, grid, text

fun score(state: Int) -> Ui<Int> {
    grid(style = Style(columns = 8, under = [440 -> Style(columns = 4)])) {
        for bar in 0..8 {
            button(on_click = bar) {
                text("Am", style = Style(size = 16, under_around = [440 -> Style(size = 10)]))
            }
        }
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(message)
}

fun is_name(line: String) -> Bool {
    line.contains("Am")
}

for width in [400.0, 800.0] {
    shown = App(0, score, update).test().window(width, 300.0).text()
    print(shown.split("\n").filter(is_name).first() ?? "")
}
```

```text output
  text "Am" at 41.709,8 width 16.582 size 10 line height 1.5 color #ffffff
  text "Am" at 36.734,8 width 26.531 size 16 line height 1.5 color #ffffff
```

What `under` leaves to the widget itself, `under_around` does too, and the styles of `under` win over its. A widget with both has a place of its own, and follows that one for both; with no widget with `under` around it, `under_around` does nothing.

### Grids that share a height

A grid that is taller than its rows shares what is left between them. Given a height (`height`, `window_height`, `fill_height`, or a `grow` of its own), it shares it by the `grow` of its widgets, as a column does: a row's share is the largest `grow` in it, and no row is less tall than what it holds, `min_height` included. The widgets then fill their rows, unless the grid's `align` says else. Since `columns` can change with the window, parts one under the other can go two by two in a short window, and still fill it:

```destrier
from ui import App, Color, Step, Style, Ui, column, grid, text

fun part(name: String, share: Int) -> Ui<Int> {
    column(style = Style(grow = share, min_height = 100, background = Color.hex("#ddddff"))) { text(name) }
}

fun board(state: Int) -> Ui<Int> {
    grid(style = Style(columns = 1, window_height = 1.0, short = Style(columns = 2))) {
        part("rivals", 1)
        part("market", 1)
        part("side", 1)
        part("hand", 2)
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(state)
}

fun boxes(width: Float, height: Float) -> String {
    fun is_box(line: String) -> Bool {
        line.contains("rectangle")
    }
    shown = App(0, board, update).test().window(width, height).text()
    shown.split("\n").filter(is_box).join("\n")
}

print(boxes(844.0, 900.0))
print(boxes(844.0, 390.0))
```

```text output
  rectangle 0,0 844x180 fill #ddddff
  rectangle 0,180 844x180 fill #ddddff
  rectangle 0,360 844x180 fill #ddddff
  rectangle 0,540 844x360 fill #ddddff
  rectangle 0,0 422x130 fill #ddddff
  rectangle 422,0 422x130 fill #ddddff
  rectangle 0,130 422x260 fill #ddddff
  rectangle 422,130 422x260 fill #ddddff
```

In a grid with `min_column`, whose columns depend on the room, all rows take the same share. For rows of the same height in the short window above, the last part would have `short = Style(grow = 1)`.

### Fitting a dense screen

`zoom` draws a widget and all inside it larger or smaller, and lays them out for it, so a screen made for a tall window can fit a low one without giving every size twice: `Style(window_height = 1.0, fill_width = true, short = Style(zoom = 0.8))` fills an 844 by 320 window with a layout made for 1055 by 400. `window_height` stays a share of the window, for the widget and those inside it. `scale` is for effects: it changes the drawing alone, and the widget keeps the room and the layout it had.

`short` is one height for the whole app, the theme's. When a screen needs more steps, `under_height` holds styles for windows lower than so many pixels: the lowest one that fits wins, and they win over `short`. In a `narrow` or `wide` part, they are for low windows of that width only, here a phone held upright with the browser's bars, then a smaller phone:

```destrier
from ui import App, Step, Style, Ui, column, text

fun view(state: Int) -> Ui<Int> {
    column(
        style = Style(
            window_height = 1.0,
            narrow = Style(under_height = [700 -> Style(zoom = 0.9), 630 -> Style(zoom = 0.86)]),
        ),
    ) {
        text("table", style = Style(size = 20))
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(message)
}

fun drawn(width: Float, height: Float) -> String {
    App(0, view, update).test().window(width, height).text()
}

print(drawn(390.0, 844.0).contains("scale 0.9"))
print(drawn(390.0, 664.0).contains("scale 0.9"))
print(drawn(390.0, 620.0).contains("scale 0.86"))
print(drawn(900.0, 620.0).contains("scale 0.86"))
```

```text output
false
true
true
false
```

### Animations

Widgets move as CSS moves elements: a style says how, and the view stays a plain function of the state.

- **`transition = Transition(duration, ease, delay)`**: when the widget's look changes (the view gives it another style, or the pointer, a press or the keyboard's focus lays `hover`, `pressed` or `focused` over it), its colors, opacity, sizes, room, corners, shift, scale and turn go from the look it shows to the new one over `duration` milliseconds (200 by default) instead of at once. A change while one plays starts from where it is.
- **`appear = Style(...)`**: the look the widget starts from when it shows (when the app opens, or when the view adds it), going to its own over its `transition`'s time (200 milliseconds without one). `appear = Style(opacity = 0.0, shift_y = 8)` fades it in from 8 pixels below.
- **`animation = Animation(to, duration, ease, repeat, alternate, delay)`**: a look the widget goes to over `duration` milliseconds (1,000 by default) and back, over and over, for a pulse, a glow or a spinner. `repeat` is how many times it plays one way (there and back counts two), forever when none; with `alternate = false` each time starts again from the widget's own look.
- **`Ease`** is how a change speeds up and slows down, as CSS's: `Ease.Linear`, `Ease.In`, `Ease.Out` (the default for transitions), `Ease.InOut` (for animations), or `Ease.Curve(x1, y1, x2, y2)`, a cubic Bézier curve.

```destrier
from ui import Style, Transition, Animation, Ease, theme

// A button growing a little and lighting up under the pointer.
grows = Style(transition = Transition(150), hover = Style(scale = 1.05, background = theme().accent))
// A card sliding in from below as it shows.
slides = Style(appear = Style(opacity = 0.0, shift_y = 16), transition = Transition(300))
// A spinner: a whole turn a second, always the same way.
spins = Style(animation = Animation(Style(rotate = 360.0), 1000, Ease.Linear, alternate = false))
print((grows.transition ?? Transition()).duration)
```

```text output
150
```

On the web they are CSS transitions and keyframe animations (`transition: all`, `@keyframes` from the `appear` look and to the `animation`'s), and `shift_x`, `scale` and `rotate` are CSS's `translate`, `scale` and `rotate`. In a window the renderer keeps the clock and draws a frame every 16 milliseconds while something moves, and none otherwise; a widget is known by its place in the tree (or its `id`), so one that moves to another place appears again. A widget leaving the view goes at once: there is no look to leave with. A window test's `wait(milliseconds)` moves the clock on and `moving()` says whether something still moves.

A themed look, such as a board of dark wood with a stone texture, is written with the richer fields:

```destrier
from ui import Style, Gradient, Texture, Shadow, Outline, TextCase, Color

fun board() -> Style {
    Style(
        padding = 16,
        corner = 8,
        gradient = Gradient([Color.hex("#4a3220"), Color.hex("#332115")]),
        texture = Texture("/wood.png", size = 128),
        shadows = [
            Shadow(Color(1.0, 0.93, 0.8, 0.12), y = 1, blur = 0, inset = true),
            Shadow(Color(0.0, 0.0, 0.0, 0.55), y = 10, blur = 26),
        ],
        outline = Outline(1, Color(0.0, 0.0, 0.0, 0.45), offset = -6),
    )
}

fun label() -> Style {
    Style(letter_spacing = 0.8, text_case = TextCase.Upper)
}

print(board().merge(label()).text_case == TextCase.Upper)
```

```text output
true
```

`Gradient`'s `angle` is in degrees as in CSS: 180 (the default) from top to bottom, 90 from left to right. Its colors are spread evenly, or placed at `stops` (0.0 the start, 1.0 the end, one for each color; one with none goes halfway between its neighbours), and two colors at the same stop meet in a hard line. `radial = true` spreads them in circles from a center (`center_x` and `center_y`, parts of the width and height, 0.5 by default) out to the farthest corner:

```destrier
from ui import Style, Gradient, Shadow, Color

dark = Color(0.0, 0.0, 0.0, 0.55)
light = Color(1.0, 0.94, 0.84, 0.07)
gold = Color.hex("#e6b14c")
// A line carved into stone: dark above, light below, with no blur between.
carved = Style(gradient = Gradient([dark, dark, light, light], stops = [0.0, 0.5, 0.5, 1.0]))
// A rune's socket: gold in the middle, gone half way out.
socket = Style(gradient = Gradient([gold, Color(0.0, 0.0, 0.0, 0.0)], stops = [0.0, 0.5], radial = true))
// A glow around the letters.
glowing = Style(text_shadows = [Shadow(gold.with_alpha(0.8), y = 0, blur = 10)])
merged = carved.merge(socket).merge(glowing)
print(match merged.gradient {
    none => false
    shown => shown.radial
})
```

```text output
true
```

### Pictures and painted frames

A picture in a box of another shape is stretched to it. With `fit = Fit.Cover` it fills the box and keeps its proportions, what goes over being cut; with `Fit.Contain` it shows whole, with room around it. `center_x` and `center_y` say which part is kept, as shares of the picture: 0.0 the left or the top, 0.5 (the default) the middle, 1.0 the right or the bottom. An `image` takes them, and so does a `Texture`, which is then drawn once over the widget.

A `Frame` is a painted edge: a picture of a frame, whose corners keep their size while its sides stretch between them (a nine-slice picture). `slice` is how many pixels of the picture its edges take, and `width` how thick they are drawn, 8 for both when not given. It lies over the background, the gradient and the texture, in place of the `border`'s line, and its middle is left out. It takes no room, so a `padding` keeps the content off it.

```destrier
from ui import App, Fit, Frame, Step, Style, Texture, Ui, column, image, text

fun card(state: Int) -> Ui<Int> {
    column(
        style = Style(
            width = 200,
            height = 300,
            padding = 16,
            texture = Texture("/jarl.jpg", fit = Fit.Cover, center_y = 0.2),
            frame = Frame("/oak.png", slice = 8, width = 12),
            // Thinner on small screens.
            narrow = Style(frame = Frame("/oak.png", slice = 8, width = 6)),
        ),
    ) {
        text("Harald")
        image("/crest.png", "His crest", width = 40, height = 40, fit = Fit.Contain)
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(state)
}

print(App(0, card, update).test().html().contains("border-image"))
```

```text output
true
```

In a window, the pictures of a texture and a frame must be PNG or JPEG files (an SVG shows on the web only), blurred shadows are drawn as a few soft layers, and a blurred text shadow as faint copies of the text around it. In a window `saturation` changes the colors drawn, but pictures keep theirs.

A bar kept in sight (`sticky = 8`), a grid of cards with as many columns as fit (`grid(min_column = 168)`), and cards greyed out when they cannot be bought (`saturation = 0.7` with `opacity`) need no style sheet either.

A page keeps no style sheet of its own for its widgets: they carry no class names to select. The widgets' base rules sit in a cascade layer (`@layer ui`), so element rules a page adds in its `Head` (`h1`, `input`) still win over them.

## Themes

A `Theme` holds the colors, font and shapes every widget starts from: `primary` and `on_primary` (buttons, links), `surface` and `on_surface` (the page and its text), `card` (what lies on the page: cards, panels, sheets; the color of `surface` unless given), `muted`, `outline`, `error`, `font`, `size`, `corner`, the `narrow` and `wide` widths and the `short` height. Give one to the app, and another for dark mode:

```destrier check
from ui import App, Ui, Step, Theme, Color, theme, column, text

enum Msg {
    Nothing
}

class State {
    name: String = "Ada"
}

fun view(state: State) -> Ui<Msg> {
    column(padding = 16, background = theme().surface) {
        text("Hello {state.name}", color = theme().primary)
    }
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    Step(state)
}

App(State(), view, update, theme = Theme(primary = Color.hex("#7048e8")), dark_theme = Theme.dark())
```

`theme()` gives the colors of the theme in use, whichever it is: `theme().primary` is the light theme's primary color in light mode and the dark theme's in dark mode, without a new view. A color written out (`Color.hex("#7048e8")`) stays that color. The same colors work in the scene of a `drawing` or `fitted_drawing`: `label3d("1", color = theme().on_surface)` reads on the page's background in both modes.

### A font of the app's own

A theme's `fonts` are font files the app brings, in a page and in a window: `Font(family, source, weight = 400, italic = false)`, its bytes usually embedded with `asset`. The theme's `font`, or a style's, then names the family:

```destrier check
from ui import Font, Theme

// The bytes of `asset("fonts/familjen.ttf")` and `asset("fonts/familjen-bold.ttf")`.
fun branded(plain: Bytes, bold: Bytes) -> Theme {
    Theme(
        font = "Familjen Grotesk",
        fonts = [Font("Familjen Grotesk", plain), Font("Familjen Grotesk", bold, weight = 700)],
    )
}
```

A weight or an italic without a file of its own is drawn from the nearest. TrueType and OpenType files (`.ttf`, `.otf`) work everywhere; a page takes `.woff2` too, which a window can't read.

In a page, a `Font` whose name, file, weight and italic are written out (`Font("Familjen Grotesk", asset("fonts/familjen.woff2"))`, anywhere in the program) is there from the first paint: the build writes its file beside the page and names it in the page's head. Text waits a moment for it rather than show in another font first. A font made from values known only as the program runs is loaded once it does.

### The accent

`theme().accent` is the theme's `accent` (its primary color when it sets none), or the color a widget holding it sets with its style's `accent`. One color set on a card reaches every part of it that asks for `theme().accent`, as a CSS variable would, without being passed to each piece:

```destrier check
from ui import App, Ui, Step, Style, Border, Color, theme, column, row, text

enum Msg {
    Nothing
}

fun rune(letter: String) -> Ui<Msg> {
    text(letter, style = Style(color = theme().accent, bold = true))
}

fun card(name: String, clan: Color) -> Ui<Msg> {
    column(style = Style(padding = 12, accent = clan, border = Border(2, theme().accent))) {
        text(name)
        rune("ᚱ")
    }
}

fun view(state: Int) -> Ui<Msg> {
    row(gap = 12) {
        card("Ravens", Color.hex("#4c6ef5"))
        card("Wolves", Color.hex("#e03131"))
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, view, update)
```

## Routes, head and commands

An app has routes, a head and commands exactly as a [page](browser.md) does: `@app.route("/blog/{slug}")` on a view giving `Ui<Msg>`, `url_for`, `App(..., head = Head(title = "Blog", tags = [meta("description", "...")]))`, `opened`, `paths` and `paths_from`. The `ui` module passes on the browser's commands and head functions (`fetch`, `after`, [`work`](browser.md#long-work), `save`, `load`, `go`, `title`, `status`, `Head`, `meta`, `stylesheet`...), so a program imports everything from `ui`.

### Keys, the screen and the pointer

`App(..., on_key = Msg.Key)` hears each key press that nothing with the focus uses, as a `KeyPress` of the [graphics](graphics.md#apps) module (its `key`, the keys held with it, whether it repeats): the arrows on a board made of buttons, Escape, shortcuts. A text field, a slider, a drop-down list and a drawing with key events keep their keys, except shortcuts (`press.shortcut()`: Control, or Command on a Mac), which are always heard. In a page the arrows then no longer scroll it.

### Keys on a board

`grid(arrow_keys = true)` is for a board of buttons: with the focus on one of its widgets, an arrow gives the focus to the nearest one in that direction that is enabled, first of those in the same row or column, and Home and End go to the first and the last. A text field, a slider or a list in it keeps its own keys. Anywhere else the arrows scroll the page as they always do, and Tab goes through the widgets one by one. The app's `on_key` does not hear the keys that the board uses.

A button that is turned off or goes away once it is played loses the focus. The arrows, Home and End then go on from where it was, until something else takes the focus or the pointer is pressed elsewhere.

```destrier
from ui import App, Key, Step, Ui, button, grid

fun board(chosen: Int) -> Ui<Int> {
    grid(columns = 4, arrow_keys = true) {
        for place in 0..16 { button("{place}", on_click = place, enabled = place != 5) }
    }
}

fun update(chosen: Int, place: Int) -> Step<Int, Int> {
    Step(place)
}

window = App(0, board, update).test().window(400.0, 300.0).press(Key.Tab)
print(window.press(Key.Right).press(Key.Down).press(Key.Space).state())
```

```text output
9
```

The commands `fullscreen(on, done)`, `pointer_lock(on, done)` and `preferences(done)` work as in a [graphics app](graphics.md#apps), in a page and in a window, with `on_fullscreen`, `on_pointer_lock` and `on_preferences` of `App` telling what the person changed. `pointer_lock` holds the pointer in the drawing pressed last, whose `on_pointer` gets the movements. The style and the theme follow the device by themselves (`narrow`, `wide`, `dark_theme`); `preferences` is for the rest: controls on the screen for a device used by touch, no movement for a person who asked for less.

## On the desktop

Natively, `app.start()` opens a window (960 by 720 logical pixels, titled with `head`'s title) and draws the widgets with the graphics engine. The tree is laid out as the web build's CSS lays it out: columns put their widgets one under the other and rows side by side, `grow` shares the room left, a row's widgets shrink when they do not fit, wrapping rows go on to more lines, `fill_width` takes the whole width, text wraps between words, and `scroll` areas cut off what does not fit and scroll with the mouse wheel or touchpad. The whole window scrolls when the widgets are taller than it. A scrolling area that holds more than shows (the window too) draws a thin bar at its right edge, its thumb as long as the share that shows: dragging the thumb scrolls the content as far, and pressing the bar above or below it moves by a page. Buttons light up under the pointer and darken pressed; a style's `hover` and `pressed` parts are drawn too, but on the desktop they change how a widget is painted, not its size or place. `narrow` and `wide` follow the window's width.

Links to paths of the app (`/about`) change the app's URL as in a page: routes, `opened`, `go`, `replace` and `back` work the same. Links to other sites (and `go` to one) open in the system's browser, `mailto:` and `tel:` links in the system's app for them, and the window stays where it is; other kinds of URLs (files, other apps' schemes) are not followed. A window test lists what was opened in its `opened` field. The head's `title` is the window's title, and `title(...)` changes it. Its `icon` (`icon("/favicon.png")`, read through `server` like images, or an image inside its URL) becomes the window's icon on Linux; on macOS an app's icon is its bundle's (`dst bundle --icon`). Its `language`, and `language(...)` later, tell screen readers which language the window speaks. `status`, `set_meta`, other head tags, search engines and prerendering are about pages served on the web: in a window they do nothing.

Italic text leans (the window's font has no italic face). A widget's `tooltip` shows in a small dark box under the pointer once it rests on the widget for 600 milliseconds, and goes when the pointer leaves. A `menu` among another menu's items shows as an item with an arrow and opens its list beside it, the outer one staying open; choosing an item closes both. Input methods for languages typed in several keystrokes (Chinese, Japanese, Korean) work in text fields: what one composes shows at the caret, underlined, until it is typed, and the window tells the system where the field is, so that the list of candidates shows by it. The window's own font covers Latin, Greek and Cyrillic: other scripts need their characters in a font of the app.

### Pixel art

`App(..., canvas = Size(180.0, 320.0))` lays the app out on a canvas of that many art pixels, as graphics apps do (see [Pixel art](graphics.md#pixel-art)): the window opens at the largest whole multiple of it that fits 960 by 720 and shows it scaled up by the largest whole number that fits (any scale with `canvas_whole = false`), in its middle, the rest in `canvas_border`; with `canvas_grow = true` the canvas grows to fill the window at that scale. Every size in the styles is in art pixels, the widgets' text is crisp (each letter at a whole size, without smoothing, on whole art pixels), and clicks land on the canvas. In a page, the app's root is as big as the canvas and the page's script scales it the same way, the page around it in `canvas_border`; the browser draws its text (smooth, at the scaled size), and `narrow` and `wide` still follow the browser's window.

### Files

`open_files(Msg.Opened, kinds = ["csv"], many = false)` lets the person choose files to open: the system's dialog in a window, the browser's file picker in a page (browsers open it only right after a click or a key). The message gets a `List<PickedFile>`, empty when they cancelled. `save_file(name, bytes, Msg.Saved)` saves a file: in a window through the system's dialog to save (`false` when cancelled), in a page as a download named `name`. An `AppTest`'s `choose_files(files)` and `confirm_save(saved = true)` answer the dialog the last update asked for.

`App(..., on_drop = Msg.Dropped)` takes files dropped on the app from a file manager or the desktop, in a window and in a page: the message gets a `List<PickedFile>`, each with its `name`, its `bytes` (read whole) and, in a window, its full `path` (`""` in a page, where the browser gives none). In a page the app's outermost element has the class `dragging` while files are dragged over it. An `AppTest`'s `drop(files)` sends it (`PickedFile("notes.txt", "hello".to_bytes())`). Phones send none.

### On phones

Bundled for [Android or iOS](../tools/phones.md), the app fills the screen, and its widgets stay inside the screen's safe area (out of the status bar, the notch and the home indicator) while its background fills it all. `App(..., on_back = Msg.Back)` takes Android's back button: it sends that message instead of leaving the app (an `AppTest`'s `back()` sends it). `notify_at(id, at, title, body)`, `cancel_notification(id)`, `notifications_allowed(done)` and `ask_notifications(done)` schedule local notifications, shown while the app is not running too; on Linux, Windows and from `dst run` on a Mac, when due while the app runs (see `graphics`); in a page they show while it is open. `haptic`, `share`, the secrets (`save_secret`, `load_secret`, `remove_secret`), `position`, `take_photo` and `pick_photo` reach the phone's haptic engine, share sheet, Keychain or Keystore, location and camera: see [The phone's features](device.md).

### Screen readers

A window tells screen readers what it shows (Orca on Linux, VoiceOver on macOS), as a browser does for a page: headings with their level, paragraphs and text, buttons, links, text fields with their label and text, boxes to tick and switches with their state, options, drop-down lists, sliders, images and players with their description, lists, tables, dialogs and menus, each with its place in the window, and the widget with the focus. A screen reader can press a widget, move the focus to it, type a field's text or move a slider, as the person would with the keyboard. Rows and columns that only place widgets are left out, unless their role (`navigation`, `list`, `section`...) or their `label` says what they are; a widget's `label` names it for screen readers rather than its text.

The window builds this tree only while a screen reader listens, and tells it again when it changes. It goes through the system's accessibility service with a small library shipped beside `dst` (`libdestrier_access`, made with [AccessKit](https://accesskit.dev)) and copied into apps by `dst bundle`; without it, the app works the same but screen readers do not see it.

A window test shows the tree a screen reader gets with `access_text()`, a line a node (its number, its parent's, its role, its box, its heading level, its states, its label, its value and its tooltip, separated by tabs; see graphics' [`access_tree`](graphics.md#screen-readers)), and `access(line)` gives the window after a screen reader asked for something: `"4 press"`, `"5 focus"`, `"6 set Ada"`, `"7 up"`, `"7 down"`, the number being the node's.

### Fetching in a window

`fetch` works in a window too: the request runs beside the app, which keeps drawing and taking clicks, and `done` gets the answer as in a page. A page's paths (`/api/items`) reach the server that serves it; a window has none, so `App(..., server = "https://example.com")` says where they go (`https://example.com/api/items`). Whole URLs go where they say. Without `server`, a path answers status 0 and says why. `upload` needs a file input of a page, so in a window it answers status 0 too.

Websockets (`open_socket`, `send_socket`, `close_socket`, see [Websockets](browser.md#websockets)) work in a window the same way: a path such as `/chat` goes to `server` (`https://example.com/chat` opens `wss://example.com/chat`), and without `server` the socket closes at once with code 1006 and the reason. A window test lists what was asked in `sockets` and `socket_event(url, event)` gives the app what the server said.

Videos and sounds (`video`, `audio`) play in a window too, with a bar of controls drawn by Destrier: a click plays or pauses, a click on the track moves there, and the time shows where it is. Their sources are found as fetches' are (paths through `server`). The window decodes them with the `ffmpeg` program, which plays what browsers play (MP4, WebM, MP3, Ogg...): it needs `ffmpeg` and `ffprobe` installed, or shipped inside the app (see [Shipping apps](graphics.md#shipping-apps)); without them the bar says so. A window test lists what was asked of the players in `players` (`"play https://example.com/intro.mp4"`, `"pause /intro.mp4"`, `"seek /intro.mp4 12.5"`), and `news(source, playing, position, duration)` gives the window a player's news, as the runtime does.

Images from URLs are read the same way: whole URLs as they are, paths of the site from `server`, and an image inside its URL (`data:image/png;base64,...`) at once. Until it comes (or when it is not found) an outlined box with the description stands in. It is drawn at its own size, made smaller to fit, or to the style's `width` or `height` with its shape kept, as a browser draws an `img`. A window test lists image reads among `fetched()`, and `answer_bytes(bytes)` gives the oldest its file.

## Tests

`app.test()` gives the app without a screen. `click(target)` clicks the first widget sending a message whose `id` or text is `target` (a button turned off sends nothing), `send(message)` sends a message, `open(url)` goes to a URL; `type_into(target, text)`, `submit(target)`, `check(target)`, `choose(target, option)` and `slide(target, value)` fill in the input whose `id` or label is `target`, and `move_item(item, to)` moves the item of a `reorderable_list` whose `label` is `item`. `state`, `run` (the commands the last update gave), `view()`, `ui_text()` (the tree as an outline), `html()` (the web build's HTML) and `head_html()` (the head it writes) show the result; `click_drawing(x, y)` clicks the first drawing at a point of its scene, and `pointer(pointer)`, `pointer_out()`, `key_down(key)`, `key_up(key)`, `wheel(x, y, dx, dy)` and `frame(seconds)` send a drawing its events, the first that takes them or the one whose `id` is `drawing`. `press(press)` sends `on_key`, and `fullscreen_changed(on)`, `pointer_lock_changed(on)` and `prefer(preferences)` what the person changed.

A test has a storage of its own: `app.test(storage = Map("notes" -> "Buy milk"))` answers `load` from it, those of the app's `run` too, `save` and `remove` change it, and `storage` shows it. With `storage_full = true`, `save` fails (see [When there is no room](graphics.md#when-there-is-no-room)). `run` lists these commands like the others.

```destrier
from ui import App, Ui, Step, column, text, button, save, load

enum Msg {
    Loaded { value: String? }
    Add
}

fun view(notes: String) -> Ui<Msg> {
    column {
        text(notes)
        button("Add", on_click = Msg.Add)
    }
}

fun update(notes: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Loaded { value } => Step(value ?? "")
        Msg.Add => Step(notes + ", bread", [save("notes", notes + ", bread")])
    }
}

app = App("", view, update, run = [load("notes", Msg.Loaded)])
page = app.test(storage = Map("notes" -> "Buy milk"))
print(page.state)
print(page.click("Add").storage)
```

```text output
Buy milk
Map("notes" -> "Buy milk, bread")
```

For the desktop, `window_text(width, height)` gives what the window shows at that size (960 by 720 by default), each drawing a line as graphics' `scene_text` writes them, and `click_at(x, y, width, height)` clicks where a widget is drawn:

```destrier
from ui import App, Ui, Step, column, button

enum Msg {
    Add
}

fun view(count: Int) -> Ui<Msg> {
    column(padding = 20) {
        button("Add {count}", on_click = Msg.Add)
    }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    Step(count + 1)
}

test = App(0, view, update).test()
print(test.click_at(30.0, 30.0).click_at(30.0, 30.0).state)
print(test.window_text(300.0, 200.0))
```

```text output
2
scene #ffffff
  rectangle 20,20 78.242x40 corners 6 fill #3b5bdb
  text "Add 0" at 36,28 width 46.242 size 16 line height 1.5 color #ffffff
```

`window(width, height)` goes further: it keeps what only the window knows (the focus, the caret, the selection, the scroll, open lists and menus, transitions and animations, and the clipboard) from one step to the next; `send(message)` gives it a message, `wait(milliseconds)` moves its animations' clock on, `moving()` says whether something still moves, and `scrolled()` gives how far each scrolling area is scrolled, by path. `tap(x, y)` (a drawing's `on_click` there first, as the window sends it), `drag(x, y, to_x, to_y)`, `press(key, shift, shortcut)`, `type_text(text)`, `compose(text)` (an input method's text, not typed yet), `hover(x, y)` (the pointer resting there, tooltips showing), `pointer(pointer)` (any pointer's press, move or release), `release(key)` (a key let go), `frame(seconds)` (a frame, for the drawings in sight that want them; `framing()` says whether any does), `access(line)` (a screen reader asking, see [Screen readers](#screen-readers)) and `wheel(x, y, dy)` each give the window after them; `state()`, `text()`, `access_text()`, `url()` and `clipboard` show the result. `fetched()` lists the fetches waiting for an answer (`"GET https://example.com/api/items"`), and `answer(status, body)` answers the oldest:

```destrier
from ui import App, Ui, Step, Key, column, text_field

enum Msg {
    Name { text: String }
}

fun view(name: String) -> Ui<Msg> {
    column(padding = 20) {
        text_field(name, on_change = Msg.Name)
    }
}

fun update(name: String, message: Msg) -> Step<String, Msg> {
    match message {
        Msg.Name { text } => Step(text)
    }
}

window = App("", view, update).test().window(400.0, 300.0)
typed = window.tap(40.0, 40.0).type_text("Grace").press(Key.Left, shift = true).press(Key.Backspace)
print(typed.state())
print(typed.press(Key.Letter("a"), shortcut = true).press(Key.Letter("c"), shortcut = true).clipboard)
```

```text output
Grac
Grac
```
