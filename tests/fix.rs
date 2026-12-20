//! `dst fix`: old `?` on failures, and `??` on failures, rewritten with
//! the types in hand.

use destrier::fix::{fix_destrier, fix_markdown};
use std::path::PathBuf;

fn place(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("destrier-fix-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder.join("main.dst")
}

const BEFORE: &str = r#"fun find(id: Int) -> String? {
    if id == 1 { "Max" }
}

fun parse(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

fun load(id: Int) -> String? ! String {
    if id < 0 { fail "negative" }
    find(id)
}

fun total(first: String, second: String) -> Int ! String {
    a = parse(first)?
    name = find(1)?
    b = (load(2)?)?
    parse(second)? + a
}

fun fallbacks(items: List<Int>) -> Int {
    parsed = parse("3")
    a = parse("1") ?? 0
    b = parsed ?? 0
    c = items[3] ?? 0
    d = parsed? { parsed } else { 0 }
    e = parsed ? parsed : 0
    a + b + c + d + e + (parse("4") ?? 1) * 2
}
"#;

const AFTER: &str = r#"fun find(id: Int) -> String? {
    if id == 1 { "Max" }
}

fun parse(text: String) -> Int ! String {
    text.to_int() ?? fail "not a number: {text}"
}

fun load(id: Int) -> String? ! String {
    if id < 0 { fail "negative" }
    find(id)
}

fun total(first: String, second: String) -> Int ! String {
    a = parse(first)!
    name = find(1)?
    b = (load(2)!)?
    parse(second)! + a
}

fun fallbacks(items: List<Int>) -> Int {
    parsed = parse("3")
    a = match parse("1") {
        Failure(_) => 0
        succeeded => succeeded
    }
    b = parsed ! parsed : 0
    c = items.get(3) ?? 0
    d = parsed! { parsed } else { 0 }
    e = parsed ! parsed : 0
    a + b + c + d + e + (match parse("4") {
        Failure(_) => 1
        succeeded => succeeded
    }) * 2
}
"#;

#[test]
fn fixes_pass_up_blocks_choices_and_fallbacks() {
    let path = place("destrier");
    let (fixed, count) = fix_destrier(&path, BEFORE);
    assert_eq!(fixed, AFTER);
    assert_eq!(count, 9);
    // Fixed code has nothing left to fix.
    assert_eq!(fix_destrier(&path, &fixed), (AFTER.to_string(), 0));
}

#[test]
fn fixes_destrier_blocks_in_markdown() {
    let path = place("markdown").with_extension("md");
    let text = "# Notes\n\n```destrier\nfun parse(text: String) -> Int ! String {\n    text.to_int() ?? fail \"no\"\n}\n\nfun twice(text: String) -> Int ! String {\n    parse(text)? * 2\n}\n```\n\nText with `value?` stays.\n";
    let (fixed, count) = fix_markdown(&path, text);
    assert_eq!(count, 1);
    assert_eq!(fixed, text.replace("parse(text)? * 2", "parse(text)! * 2"));
}

#[test]
fn fixes_a_servers_media_folder_text() {
    // Since spec item 135 `media` takes a `Folder(...)` or a `Bucket`.
    let path = place("media");
    let before = "from server import Server\nfrom http import Request\n\napp = Server(media = \"uploads\", title = \"Shop\")\n\nprint(app.test(Request.get(\"/docs\")).status)\n";
    let (fixed, count) = fix_destrier(&path, before);
    assert_eq!(count, 1);
    assert_eq!(
        fixed,
        "from server import Server\nfrom http import Request\nfrom storage import Folder\n\napp = Server(media = Folder(\"uploads\"), title = \"Shop\")\n\nprint(app.test(Request.get(\"/docs\")).status)\n"
    );
    // An import of the storage module gets `Folder` added to it.
    let before =
        "from server import Server\nfrom storage import Bucket\n\napp = Server(media = \"\")\n";
    let (fixed, _) = fix_destrier(&path, before);
    assert_eq!(
        fixed,
        "from server import Server\nfrom storage import Bucket, Folder\n\napp = Server(media = Folder(\"\"))\n"
    );
}

#[test]
fn fixes_text_given_where_bytes_are_wanted() {
    // Since spec item 146 bodies are `Bytes`: text built by hand gets
    // `.to_bytes()`, inside parentheses only when it is more than one
    // operand.
    let path = place("bytes");
    let before = "from http import Request, Response\n\nname = \"Ada\"\nfirst = Response(200, \"OK\", Map(), \"hello\")\nsecond = Request(\"PUT\", \"/users/1\", Map(), \"\\{\\\"name\\\": \\\"\" + name + \"\\\"}\")\nthird = Response(200, \"OK\", Map(), name)\nprint(first.status + third.status)\nprint(second.method)\n";
    let (fixed, count) = fix_destrier(&path, before);
    assert_eq!(count, 3);
    assert_eq!(
        fixed,
        "from http import Request, Response\n\nname = \"Ada\"\nfirst = Response(200, \"OK\", Map(), \"hello\".to_bytes())\nsecond = Request(\"PUT\", \"/users/1\", Map(), (\"\\{\\\"name\\\": \\\"\" + name + \"\\\"}\").to_bytes())\nthird = Response(200, \"OK\", Map(), name.to_bytes())\nprint(first.status + third.status)\nprint(second.method)\n"
    );
}

#[test]
fn fixes_pages_built_with_lists_in_lists() {
    // Since spec item 159 elements take their attributes by name and their
    // children as a block.
    let path = place("pages");
    let before = r#"from browser import Html, div, h2, p, a, input, unsafe_html, text, classes, href, aria, data, on_click, attribute

fun card(title: String, body: String, more: List<Html<String>>) -> Html<String> {
    div([classes("card"), aria("label", "Post"), data("id", "7"), attribute("lang", "en")], [
        h2([], [text(title)]),
        p([on_click("open")], [text("Read"), a([href("/post")], [text("more")])]),
        input([classes("search")]),
        unsafe_html("article", [classes("prose")], body),
        div([], more),
    ])
}
"#;
    // The elements with a widget are rewritten into widgets as well; the
    // rest is left (spec item 221).
    let after = r#"from ui import Ui, Style, heading, link, text_field, column
from browser import div, p, unsafe_html, attribute

fun card(title: String, body: String, more: List<Ui<String>>) -> Ui<String> {
    div(
        classes = "card",
        aria = Map("label" -> "Post"),
        data = Map("id" -> "7"),
        attributes = [attribute("lang", "en")],
    ) {
        heading(title, level = 2)
        p(on_click = "open") {
            "Read"
            link("more", to = "/post")
        }
        text_field("", style = search_style())
        unsafe_html(body, tag = "article", classes = "prose")
        column(items = more)
    }
}

// The look of the CSS class "search", written by `dst fix`: fill it in.
fun search_style() -> Style {
    Style()
}
"#;
    let (fixed, count) = fix_destrier(&path, before);
    assert_eq!(fixed, after);
    assert_eq!(count, 11);
    assert_eq!(fix_destrier(&path, &fixed), (after.to_string(), 0));
}

#[test]
fn fixes_pages_into_widgets() {
    // Since spec item 203 pages are written with the ui module's widgets.
    let path = place("widgets");
    let before = r#"from browser import Page,
    Html,
    Step,
    PageTest,
    div,
    h1,
    h2,
    p,
    ul,
    li,
    a,
    img,
    form,
    input,
    button,
    unsafe_html,
    span,
    strong,
    fetch

enum Msg {
    Typed { text: String }
    Add
}

fun view(items: List<String>) -> Html<Msg> {
    div(classes = "card wide", id = "main") {
        h1 { "Items ({items.length()})" }
        h2 { "Add one" }
        form(on_submit = Msg.Add) {
            input(value = "", placeholder = "New item", on_input = Msg.Typed)
            button { "Add" }
        }
        ul {
            for item in items {
                li { item }
            }
        }
        p { if items.is_empty() { "Nothing yet." } else { "Keep going." } }
        span {
            strong { "Note:" }
            " saved on the server"
        }
        a(href = "/help") { "Help" }
        img(src = "/logo.png", alt = "Logo")
        unsafe_html("<b>bold</b>")
    }
}

fun update(items: List<String>, message: Msg) -> Step<List<String>, Msg> {
    Step(items)
}

empty: List<String> = []
tested: PageTest<List<String>, Msg> = Page(empty, view, update).test()
"#;
    let after = r#"from ui import Step,
    Ui,
    AppTest,
    App,
    Style,
    fetch,
    heading,
    text_field,
    button,
    column,
    list,
    paragraph,
    text,
    row,
    link,
    image,
    web_html,
    on_target

enum Msg {
    Typed { text: String }
    Add
}

fun view(items: List<String>) -> Ui<Msg> {
    column(style = card_style().merge(wide_style()), id = "main") {
        heading("Items ({items.length()})")
        heading("Add one", level = 2)
        column {
            text_field("", placeholder = "New item", on_change = Msg.Typed, on_submit = Msg.Add)
            button("Add", on_click = Msg.Add)
        }
        list {
            for item in items {
                item
            }
        }
        paragraph(if items.is_empty() { "Nothing yet." } else { "Keep going." })
        row {
            text("Note:", bold = true)
            " saved on the server"
        }
        link("Help", to = "/help")
        image(source = "/logo.png", description = "Logo")
        on_target(web = web_html("<b>bold</b>"), other = text(""))
    }
}

fun update(items: List<String>, message: Msg) -> Step<List<String>, Msg> {
    Step(items)
}

empty: List<String> = []
tested: AppTest<List<String>, Msg> = App(empty, view, update).test()

// The look of the CSS class "card", written by `dst fix`: fill it in.
fun card_style() -> Style {
    Style()
}

// The look of the CSS class "wide", written by `dst fix`: fill it in.
fun wide_style() -> Style {
    Style()
}
"#;
    let (fixed, count) = fix_destrier(&path, before);
    assert_eq!(fixed, after);
    assert_eq!(count, 14);
    assert_eq!(fix_destrier(&path, &fixed), (after.to_string(), 0));
}

#[test]
fn fixes_disabled_and_max_length_into_widgets() {
    // Issue #224: `disabled = x` is `enabled = !x`, and `max_length` is a
    // field's own.
    let path = place("widgets-disabled");
    let before = r#"from browser import Html, div, input, button

fun view(name: String) -> Html<String> {
    div {
        input(value = name, max_length = 20, on_input = String.from, disabled = name == "")
        button(disabled = true) { "Save" }
        button(disabled = !name.is_empty()) { "Clear" }
    }
}
"#;
    let after = r#"from ui import Ui, text_field, button, column

fun view(name: String) -> Ui<String> {
    column {
        text_field(name, max_length = 20, on_change = String.from, enabled = name != "")
        button("Save", enabled = false)
        button("Clear", enabled = name.is_empty())
    }
}
"#;
    let (fixed, count) = fix_destrier(&path, before);
    assert_eq!(fixed, after);
    assert_eq!(count, 4);
}

#[test]
fn leaves_an_element_that_has_no_widget_and_rewrites_the_rest() {
    // A cell spanning two columns has no widget, so the table stays as it
    // is, its rows and cells with it, and the rest is rewritten (issue
    // #240; until then the whole file was kept).
    let path = place("kept-widgets");
    let before = r#"from browser import Html, div, h1, table, tr, td

fun view(rows: List<String>) -> Html<String> {
    div {
        h1 { "Rows" }
        table {
            for row in rows {
                tr { td(colspan = 2) { row } }
            }
        }
    }
}
"#;
    let after = r#"from ui import Ui, heading, column
from browser import table, tr, td

fun view(rows: List<String>) -> Ui<String> {
    column {
        heading("Rows")
        table {
            for row in rows {
                tr { td(colspan = 2) { row } }
            }
        }
    }
}
"#;
    assert_eq!(fix_destrier(&path, before), (after.to_string(), 2));
    assert_eq!(fix_destrier(&path, after), (after.to_string(), 0));
}

#[test]
fn fixes_tables_selects_and_labelled_fields() {
    // Spec item 211: a table of elements becomes the `table` widget (its
    // header row the headers, a caption its label), a `select` of options
    // the `select` widget, a `label` its field's label, and inputs of other
    // kinds (a box to tick, an email, a submit button) their widgets.
    let path = place("tables");
    let before = r##"from browser import Page, Html, Step, div, h1, table, caption, thead, tbody, tr, th, td, form, label,
    input, select, option, button, strong, textarea

class Shop {
    name: String
    size: String
    gift: Bool
    note: String
    items: List<String>
}

enum Msg {
    Named { text: String }
    Sized { size: String }
    Gift { on: Bool }
    Noted { text: String }
    Order
}

fun view(shop: Shop) -> Html<Msg> {
    div {
        h1 { "Shop" }
        table(classes = "grid") {
            caption { "Basket" }
            thead {
                tr {
                    th { "Item" }
                    th { "Price" }
                }
            }
            tbody {
                for item in shop.items {
                    tr {
                        td { item }
                        td { strong { "free" } }
                    }
                }
                tr {
                    td { "Total" }
                    td {}
                }
            }
        }
        form(on_submit = Msg.Order) {
            label(label_for = "name") { "Name" }
            input(id = "name", name = "name", value = shop.name, on_input = Msg.Named)
            select(value = shop.size, on_change = Msg.Sized) {
                option(value = "s") { "Small" }
                option(value = "l") { "Large" }
                for extra in ["xl", "xxl"] {
                    option { extra }
                }
            }
            label {
                input(kind = "checkbox", checked = shop.gift, on_check = Msg.Gift)
                " Gift wrap"
            }
            textarea(value = shop.note, on_input = Msg.Noted, disabled = shop.gift)
            input(kind = "email", value = "", placeholder = "Email")
            input(kind = "submit", value = "Order")
        }
    }
}

fun update(shop: Shop, message: Msg) -> Step<Shop, Msg> {
    Step(shop)
}

Page(Shop("", "s", false, "", ["tea"]), view, update).start()
"##;
    let after = r##"from ui import Step,
    Ui,
    FieldKind,
    App,
    Style,
    heading,
    text,
    table,
    text_field,
    select,
    checkbox,
    text_area,
    button,
    column

class Shop {
    name: String
    size: String
    gift: Bool
    note: String
    items: List<String>
}

enum Msg {
    Named { text: String }
    Sized { size: String }
    Gift { on: Bool }
    Noted { text: String }
    Order
}

fun view(shop: Shop) -> Ui<Msg> {
    column {
        heading("Shop")
        table(
            headers = ["Item", "Price"],
            rows = [
                for item in shop.items {
                    [text(item), text("free", bold = true)]
                },
                [text("Total"), text("")],
            ],
            label = "Basket",
            style = grid_style(),
        )
        column {
            text_field(
                shop.name,
                id = "name",
                on_change = Msg.Named,
                label = "Name",
                on_submit = Msg.Order,
            )
            select(
                shop.size,
                [
                    "s",
                    "l",
                    for extra in ["xl", "xxl"] {
                        extra
                    },
                ],
                names = Map("s" -> "Small", "l" -> "Large"),
                on_change = Msg.Sized,
            )
            checkbox(shop.gift, on_change = Msg.Gift, label = "Gift wrap")
            text_area(shop.note, on_change = Msg.Noted, enabled = !shop.gift)
            text_field("", placeholder = "Email", kind = FieldKind.Email, on_submit = Msg.Order)
            button("Order", on_click = Msg.Order)
        }
    }
}

fun update(shop: Shop, message: Msg) -> Step<Shop, Msg> {
    Step(shop)
}

App(Shop("", "s", false, "", ["tea"]), view, update).start()

// The look of the CSS class "grid", written by `dst fix`: fill it in.
fun grid_style() -> Style {
    Style()
}
"##;
    let (fixed, count) = fix_destrier(&path, before);
    assert_eq!(fixed, after);
    assert_eq!(count, 11);
    assert_eq!(fix_destrier(&path, &fixed), (after.to_string(), 0));
}

#[test]
fn fills_class_looks_from_the_sites_stylesheets() {
    // Spec item 211: a class's function gets the look its stylesheet gives
    // it (states and narrow screens too), naming what has no widget value.
    let path = place("looks");
    let folder = path.parent().unwrap();
    std::fs::create_dir_all(folder.join("static")).unwrap();
    std::fs::write(
        folder.join("static/site.css"),
        ".card { padding: 16px; background: #fff; border-radius: 8px; display: flex; }\n\
         .card:hover { box-shadow: 0 4px 16px rgba(0, 0, 0, 0.2); }\n\
         @media (max-width: 600px) { .card { padding: 8px; } }\n\
         .title { font-weight: 700; color: #333; }\n",
    )
    .unwrap();
    let before = r##"from browser import Html, div, h1

fun view(name: String) -> Html<String> {
    div(classes = "card") {
        h1(classes = "title") { name }
    }
}
"##;
    let after = r##"from ui import Ui, Style, Color, heading, column

fun view(name: String) -> Ui<String> {
    column(style = card_style()) {
        heading(name, style = title_style())
    }
}

// The look of the CSS class "title" (static/site.css), written by `dst fix`.
fun title_style() -> Style {
    Style(bold = true, color = Color.hex("#333333"))
}

// The look of the CSS class "card" (static/site.css), written by `dst fix`.
// Not carried over: display: flex
fun card_style() -> Style {
    Style(
        padding = 16,
        background = Color.hex("#ffffff"),
        corner = 8,
        hover = Style(shadow = 2),
        narrow = Style(padding = 8),
    )
}
"##;
    assert_eq!(fix_destrier(&path, before), (after.to_string(), 2));
}

#[test]
fn says_when_a_file_does_not_parse() {
    // Issue #243: not "nothing to fix" and exit code 0.
    let file = place("unparsed");
    std::fs::write(&file, "fun f() -> Int { 1 2 }\n").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("fix")
        .arg(file.parent().unwrap())
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{errors}");
    assert!(errors.contains("expected a new line"), "{errors}");
    assert!(
        errors.contains("main.dst` was not fixed: it does not parse"),
        "{errors}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fun f() -> Int { 1 2 }\n"
    );
}

#[test]
fn fixes_a_span_given_its_pieces_as_a_list() {
    // Issue #242: `children =` is the same as pieces in its block.
    let path = place("span-children");
    let before = r#"from browser import Html, span, strong

fun list_of(names: List<String>) -> Html<String> {
    fun one(name: String) -> Html<String> { strong { name } }
    span(children = names.map(one))
}
"#;
    let after = r#"from ui import Ui, text, row

fun list_of(names: List<String>) -> Ui<String> {
    fun one(name: String) -> Ui<String> { text(name, bold = true) }
    row(items = names.map(one))
}
"#;
    assert_eq!(fix_destrier(&path, before), (after.to_string(), 2));
}

#[test]
fn fixes_inline_style_texts_into_styles() {
    // Issue #241: what has a `Style` field is carried over, an interpolated
    // number of pixels too, and the classes' style merged under it.
    let path = place("inline-style");
    let before = r##"from browser import Html, div

fun view() -> Html<String> {
    div(style = "color: red; padding: 8px; opacity: 1; line-height: 1.5") { "hi" }
}

fun meter(filled: Int) -> Html<String> {
    div(classes = "bar", style = "height: {filled}px; width: {filled}%") { "x" }
}
"##;
    let after = r##"from ui import Ui, Color, Style, column

fun view() -> Ui<String> {
    column(
        style = Style(color = Color.hex("#ff0000"), padding = 8, opacity = 1.0, line_height = 1.5),
    ) { "hi" }
}

fun meter(filled: Int) -> Ui<String> {
    column(style = bar_style().merge(Style(height = filled))) { "x" }
}

// The look of the CSS class "bar", written by `dst fix`: fill it in.
fun bar_style() -> Style {
    Style()
}
"##;
    assert_eq!(fix_destrier(&path, before), (after.to_string(), 2));
}

#[test]
fn fixes_classes_chosen_by_if_or_match_or_made_from_values() {
    // Issue #240: classes chosen by an `if` or a `match` become the same
    // choice over styles; a class made from a value is left out (with a
    // note), the written-out ones kept.
    let path = place("chosen-classes");
    let before = r#"from browser import Html, div, span, h1

fun view(on: Bool, kind: String) -> Html<String> {
    div(classes = if on { "a" } else { "b" }) {
        span(classes = "card card-{kind}") { "there" }
        h1(classes = match kind {
            "big" => "large"
            _ => "small"
        }) { "Title" }
    }
}
"#;
    let after = r#"from ui import Ui, Style, text, heading, column

fun view(on: Bool, kind: String) -> Ui<String> {
    column(style = if on { a_style() } else { b_style() }) {
        text("there", style = card_style())
        heading(
            "Title",
            style = match kind {
                "big" => large_style()
                _ => small_style()
            },
        )
    }
}

// The look of the CSS class "card", written by `dst fix`: fill it in.
fun card_style() -> Style {
    Style()
}

// The look of the CSS class "large", written by `dst fix`: fill it in.
fun large_style() -> Style {
    Style()
}

// The look of the CSS class "small", written by `dst fix`: fill it in.
fun small_style() -> Style {
    Style()
}

// The look of the CSS class "a", written by `dst fix`: fill it in.
fun a_style() -> Style {
    Style()
}

// The look of the CSS class "b", written by `dst fix`: fill it in.
fun b_style() -> Style {
    Style()
}
"#;
    assert_eq!(fix_destrier(&path, before), (after.to_string(), 3));
}
