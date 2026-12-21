//! `dst fix` for pages written with the browser module's HTML elements,
//! which widgets replace (spec item 203).
//!
//! ```text
//! fun view(counter: Counter) -> Html<Msg> {
//!     div(classes = "counter") {
//!         h1 { "Count: {counter.count}" }
//!         button(on_click = Msg.Reset) { "Reset" }
//!     }
//! }
//! Page(Counter(), view, update).start()
//! ```
//!
//! becomes
//!
//! ```text
//! fun view(counter: Counter) -> Ui<Msg> {
//!     column(style = counter_style()) {
//!         heading("Count: {counter.count}")
//!         button("Reset", on_click = Msg.Reset)
//!     }
//! }
//! App(Counter(), view, update).start()
//! ```
//!
//! Tables, `select`s and labelled fields are taken apart into their
//! widgets (spec item 211). An element or attribute with no widget (a
//! spanning cell, `aria`...) is left as it was, the rest of the file
//! rewritten all the same, and `dst fix` names what it left (spec item
//! 221). Each CSS class becomes a function giving
//! a `Style`, written empty at the end of the file for the look to be
//! filled in: classes have no meaning off the web.

use crate::stable::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::parser;
use crate::source::Span;
use crate::syntax::*;

/// What the rewrite gives: the new text and how many calls it rewrote, or
/// the calls it could not rewrite, with why.
pub enum Migrated {
    /// The text, the calls rewritten, and notes on what is left to do by
    /// hand (an inline style's properties with no `Style` field...).
    Done(String, usize, Vec<(Span, String)>),
    Kept(Vec<(Span, String)>),
}

/// The names the browser module gave a page that are now the `ui`
/// module's.
const RENAMED_TYPES: [(&str, &str); 4] = [
    ("Html", "Ui"),
    ("Page", "App"),
    ("PageTest", "AppTest"),
    ("PageRoute", "Route"),
];

/// Browser names that no longer have a use once the elements are gone.
const DROPPED: [&str; 4] = ["Attribute", "Handler", "classes", "on_click"];

/// The named parameters of each public function of the ui module, and the
/// names it passes on from the browser module.
type Widgets = (HashMap<String, HashSet<String>>, HashSet<String>);

fn widgets() -> &'static Widgets {
    static WIDGETS: OnceLock<Widgets> = OnceLock::new();
    WIDGETS.get_or_init(|| {
        let source = crate::modules::library_module("ui").unwrap_or_default();
        let (program, _) = parser::parse_as_written(source);
        let private: HashSet<&str> = program
            .private
            .iter()
            .map(|name| name.name.as_str())
            .collect();
        let mut functions = HashMap::default();
        let mut exported = HashSet::default();
        for item in &program.items {
            match item {
                Item::Function(function) if !private.contains(function.name.name.as_str()) => {
                    let names = function
                        .parameters
                        .iter()
                        .filter_map(|parameter| match parameter {
                            Parameter::Named { name, .. } => Some(name.name.clone()),
                            Parameter::SelfParameter(_) => None,
                        })
                        .collect();
                    functions.insert(function.name.name.clone(), names);
                }
                Item::Import(import)
                    if import.path.len() == 1 && import.path[0].name == "browser" =>
                {
                    // Passed on: the same as the browser module's.
                    for name in &import.names {
                        if name.alias.is_none() {
                            exported.insert(name.name.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        (functions, exported)
    })
}

/// Whether `name` of the library module `module` belongs to the web layer
/// under widgets, which programs no longer import (spec item 203): `Page`,
/// `Html` and the functions giving elements or attributes. Library modules
/// still use them; the browser module's own tests set `DESTRIER_WEB_LAYER`.
pub fn is_web_layer(module: &str, name: &str) -> bool {
    static LAYER: OnceLock<HashSet<(String, String)>> = OnceLock::new();
    LAYER
        .get_or_init(|| {
            let mut found = HashSet::default();
            for module in ["browser", "graphics"] {
                let source = crate::modules::library_module(module).unwrap_or_default();
                let (program, _) = parser::parse_as_written(source);
                for item in &program.items {
                    let Item::Function(function) = item else {
                        continue;
                    };
                    let gives = function
                        .return_type
                        .as_ref()
                        .map(crate::tree::type_text)
                        .unwrap_or_default();
                    if gives.starts_with("Html") || gives.starts_with("Attribute") {
                        found.insert((module.to_string(), function.name.name.clone()));
                    }
                }
            }
            for name in [
                "Page",
                "PageTest",
                "PageRoute",
                "Html",
                "Attribute",
                "Handler",
            ] {
                found.insert(("browser".to_string(), name.to_string()));
            }
            found
        })
        .contains(&(module.to_string(), name.to_string()))
}

/// The functions of the browser module that make HTML elements.
fn elements() -> HashSet<String> {
    crate::pages_fix::element_names()
}

/// The text with its browser elements rewritten as widgets. `None` when
/// the file has none (or does not parse).
pub fn migrate(text: &str, folder: &Path) -> Option<Migrated> {
    if !text.contains("browser") && !text.contains("canvas") {
        return None;
    }
    let (mut program, diagnostics) = parser::parse_as_written(text);
    if !diagnostics.is_empty() {
        return None;
    }
    let elements = elements();
    // Local name -> module name, for each module's imports.
    let mut browser: HashMap<String, String> = HashMap::default();
    let mut canvas: Option<String> = None;
    for item in &program.items {
        let Item::Import(import) = item else {
            continue;
        };
        if import.path.len() != 1 {
            continue;
        }
        for name in &import.names {
            let bound = name.bound().0.to_string();
            match import.path[0].name.as_str() {
                "browser" => {
                    browser.insert(bound, name.name.clone());
                }
                "graphics" if name.name == "canvas" => canvas = Some(bound),
                _ => {}
            }
        }
    }
    let pages = browser
        .values()
        .any(|name| elements.contains(name) || RENAMED_TYPES.iter().any(|(old, _)| old == name));
    if !pages && canvas.is_none() {
        return None;
    }
    let mut rewriter = Rewriter {
        browser,
        canvas,
        elements,
        used: Vec::new(),
        styles: Vec::new(),
        kept: Vec::new(),
        notes: Vec::new(),
        left: Vec::new(),
        left_names: HashSet::default(),
        source: text.to_string(),
        count: 0,
        loose: Vec::new(),
    };
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut rewriter, item);
    }
    for (span, name) in std::mem::take(&mut rewriter.loose) {
        let holder = if name == "option" {
            "a `select`"
        } else {
            "a `table`"
        };
        rewriter
            .left
            .push((span, format!("`{name}` outside {holder}")));
        rewriter.left_names.insert(name);
    }
    // A widget's name the file also gives something of its own would
    // call that instead.
    for item in &program.items {
        let (name, span) = match item {
            Item::Function(function) => (&function.name.name, function.name.span),
            Item::Class(class) => (&class.name.name, class.name.span),
            Item::Enum(declared) => (&declared.name.name, declared.name.span),
            Item::Statement(Statement::Binding { name, .. }) => (&name.name, name.span),
            _ => continue,
        };
        if rewriter.used.contains(name) {
            rewriter.kept.push((
                span,
                format!("`{name}` is a widget's name: give this one another name first"),
            ));
        }
    }
    if !rewriter.kept.is_empty() {
        return Some(Migrated::Kept(rewriter.kept));
    }
    if rewriter.count == 0 {
        return (!rewriter.left.is_empty()).then(|| Migrated::Kept(rewriter.left.clone()));
    }
    // What is left is said first, in the order of the file.
    let mut notes: Vec<(Span, String)> = std::mem::take(&mut rewriter.left)
        .into_iter()
        .map(|(span, why)| {
            (
                span,
                format!("left as an HTML element, to write with widgets by hand: {why}"),
            )
        })
        .collect();
    notes.append(&mut rewriter.notes);
    notes.sort_by_key(|(span, _)| span.start);
    rewriter.notes = notes;
    // The classes' looks, from the site's stylesheets.
    let classes: Vec<String> = rewriter
        .styles
        .iter()
        .map(|(class, _)| class.clone())
        .collect();
    let looks = if classes.is_empty() {
        Default::default()
    } else {
        crate::css_styles::class_looks(&crate::css_styles::stylesheets(folder), &classes)
    };
    if !rewriter.styles.is_empty() {
        rewriter.use_name("Style");
    }
    for look in looks.values() {
        for name in look.style().1 {
            rewriter.use_name(name);
        }
    }
    let clashes = rewriter.imports(&mut program);
    if !clashes.is_empty() {
        return Some(Migrated::Kept(
            clashes
                .into_iter()
                .map(|(span, name)| {
                    (
                        span,
                        format!("the browser's `{name}` and the widget `{name}`: import one `as` another name first"),
                    )
                })
                .collect(),
        ));
    }
    let mut formatted = crate::format::format_program(&program, text);
    for (class, function) in &rewriter.styles {
        formatted.push_str(&style_function(class, function, looks.get(class)));
    }
    Some(Migrated::Done(formatted, rewriter.count, rewriter.notes))
}

struct Rewriter {
    /// Local name -> the browser module's name.
    browser: HashMap<String, String>,
    /// The local name of graphics' `canvas`, when imported.
    canvas: Option<String>,
    elements: HashSet<String>,
    /// The ui names the rewrite wrote, in order.
    used: Vec<String>,
    /// Each CSS class met, and the function that stands for it.
    styles: Vec<(String, String)>,
    /// What could not be rewritten.
    kept: Vec<(Span, String)>,
    /// What was rewritten but leaves something to do by hand.
    notes: Vec<(Span, String)>,
    /// The elements left as they were (no widget for them), with why: the
    /// rest of the file is rewritten all the same.
    left: Vec<(Span, String)>,
    /// The browser names those elements call, kept in its import.
    left_names: HashSet<String>,
    /// The file's text.
    source: String,
    count: usize,
    /// Rows, cells and options not (yet) taken by their table or list.
    loose: Vec<(Span, String)>,
}

/// A call taken apart: positional values, named values, the block.
struct Parts {
    positional: Vec<Expression>,
    named: Vec<(String, Expression)>,
    block: Option<Block>,
}

/// Elements that mean something only inside another (a table's rows and
/// cells, a `select`'s options): left for that one to take apart.
const INNER: [&str; 8] = [
    "tr", "td", "th", "thead", "tbody", "tfoot", "caption", "option",
];

/// The fields that a `label` can name (`label_for`) or hold.
const LABELLED: [&str; 3] = ["input", "textarea", "select"];

fn parts_of(arguments: &[Argument]) -> Parts {
    let mut parts = Parts {
        positional: Vec::new(),
        named: Vec::new(),
        block: None,
    };
    for argument in arguments {
        match &argument.name {
            Some(label) if label.name == crate::items::BLOCK_ARGUMENT => {
                if let ExpressionKind::Block(block) = &argument.value.kind {
                    parts.block = Some(block.clone());
                }
            }
            Some(label) => parts
                .named
                .push((label.name.clone(), argument.value.clone())),
            None => parts.positional.push(argument.value.clone()),
        }
    }
    parts
}

impl Rewriter {
    fn use_name(&mut self, name: &str) {
        if !self.used.iter().any(|used| used == name) {
            self.used.push(name.to_string());
        }
    }

    /// The browser element (or `canvas`) a callee names.
    fn element(&self, callee: &Expression) -> Option<String> {
        let ExpressionKind::Name(name) = &callee.kind else {
            return None;
        };
        if self.canvas.as_deref() == Some(name.as_str()) {
            return Some("canvas".to_string());
        }
        let real = self.browser.get(name)?;
        (self.elements.contains(real) || real == "text").then(|| real.clone())
    }

    /// Whether `expression` makes a widget (so it cannot be a text value).
    fn is_widget(&self, expression: &Expression) -> bool {
        match &expression.kind {
            ExpressionKind::Call { callee, .. } => match &callee.kind {
                ExpressionKind::Name(name) => {
                    self.element(callee).is_some()
                        || (self.used.contains(name) && widgets().0.contains_key(name))
                }
                _ => false,
            },
            ExpressionKind::For { .. } => true,
            ExpressionKind::If {
                then_block,
                else_branch,
                ..
            } => {
                block_value(then_block).is_none_or(|value| self.is_widget(value))
                    || else_branch.as_ref().is_some_and(|other| match &other.kind {
                        ExpressionKind::Block(block) => {
                            block_value(block).is_none_or(|value| self.is_widget(value))
                        }
                        _ => self.is_widget(other),
                    })
            }
            _ => false,
        }
    }

    /// The one text value of a block, when it holds only that.
    fn text_of(&self, block: &Option<Block>) -> Option<Expression> {
        let value = block_value(block.as_ref()?)?;
        (!self.is_widget(value)).then(|| value.clone())
    }

    /// The style standing for the CSS classes in `value`: written out
    /// (`"card big"`), chosen by an `if` or `match` whose branches are, or
    /// with classes made from values (`"card {kind}"`, whose made classes
    /// are named in a note).
    fn style_of(&mut self, value: &Expression) -> Result<Expression, String> {
        let not_written = || "classes that are not written out".to_string();
        match &value.kind {
            ExpressionKind::String(parts) => Ok(self.classes_style(parts, value.span)),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch: Some(other),
            } => {
                let then_block = self.block_style(then_block)?;
                let other = self.style_of(other)?;
                Ok(Expression {
                    kind: ExpressionKind::If {
                        condition: condition.clone(),
                        then_block,
                        else_branch: Some(Box::new(other)),
                    },
                    span: value.span,
                })
            }
            ExpressionKind::Block(block) => Ok(Expression {
                kind: ExpressionKind::Block(self.block_style(block)?),
                span: value.span,
            }),
            ExpressionKind::Match { subject, arms } => {
                let mut styled = Vec::new();
                for arm in arms {
                    let mut arm = arm.clone();
                    arm.body = self.style_of(&arm.body)?;
                    styled.push(arm);
                }
                Ok(Expression {
                    kind: ExpressionKind::Match {
                        subject: subject.clone(),
                        arms: styled,
                    },
                    span: value.span,
                })
            }
            _ => Err(not_written()),
        }
    }

    /// A block giving classes, giving their style instead.
    fn block_style(&mut self, block: &Block) -> Result<Block, String> {
        let value =
            block_value(block).ok_or_else(|| "classes that are not written out".to_string())?;
        let mut block = block.clone();
        block.statements = vec![Statement::Expression(self.style_of(value)?)];
        Ok(block)
    }

    /// The style of a classes text: its written-out classes' functions
    /// merged, `Style()` when it has none. A class made from a value
    /// (`"card-{kind}"`) has no function to stand for it: a note names it.
    fn classes_style(&mut self, parts: &[StringPart], span: Span) -> Expression {
        let mut template = String::new();
        let mut holes: Vec<String> = Vec::new();
        for part in parts {
            match part {
                StringPart::Text(text) => template.push_str(text),
                StringPart::Interpolation(inner) => {
                    template.push_str(&format!("\u{1}{}\u{1}", holes.len()));
                    let written = self.source.get(inner.span.start..inner.span.end);
                    holes.push(written.unwrap_or("...").to_string());
                }
            }
        }
        let mut written = Vec::new();
        for word in template.split_whitespace() {
            if !word.contains('\u{1}') {
                written.push(word.to_string());
                continue;
            }
            let mut shown = word.to_string();
            for (index, hole) in holes.iter().enumerate() {
                shown = shown.replace(&format!("\u{1}{index}\u{1}"), &format!("{{{hole}}}"));
            }
            self.notes.push((
                span,
                format!(
                    "the class `{shown}` is made from a value, so it has no style function: \
                     add its look by hand"
                ),
            ));
        }
        if written.is_empty() {
            self.use_name("Style");
            return call("Style", Vec::new(), span);
        }
        self.written_classes(&written, span)
    }

    /// The functions standing for written-out CSS classes, merged.
    fn written_classes(&mut self, classes: &[String], span: Span) -> Expression {
        let value = Expression {
            kind: ExpressionKind::Unit,
            span,
        };
        let mut style: Option<Expression> = None;
        for class in classes {
            let mut function: String = class
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            if function.starts_with(|c: char| c.is_ascii_digit()) {
                function.insert(0, '_');
            }
            function.push_str("_style");
            if !self.styles.iter().any(|(_, known)| *known == function) {
                self.styles.push((class.to_string(), function.clone()));
            }
            let call = call(&function, Vec::new(), value.span);
            style = Some(match style {
                None => call,
                Some(before) => Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(Expression {
                            kind: ExpressionKind::Field {
                                object: Box::new(before),
                                field: Identifier {
                                    name: "merge".to_string(),
                                    span: value.span,
                                },
                            },
                            span: value.span,
                        }),
                        arguments: vec![Argument {
                            name: None,
                            value: call,
                        }],
                    },
                    span: value.span,
                },
            });
        }
        style.unwrap_or_else(|| call("Style", Vec::new(), span))
    }

    /// The `Style` an inline `style` text gives: what has a field goes in
    /// it, an interpolated whole number of pixels too (`"width: {w}px"`),
    /// and the rest is named in a note, to carry over by hand.
    fn inline_style(&mut self, value: &Expression) -> Result<Expression, String> {
        let ExpressionKind::String(parts) = &value.kind else {
            return Err("a `style` that is not written out".to_string());
        };
        // The text with each interpolation as a mark: \u{1}index\u{1}.
        let mut template = String::new();
        let mut holes: Vec<&Expression> = Vec::new();
        for part in parts {
            match part {
                StringPart::Text(text) => template.push_str(text),
                StringPart::Interpolation(inner) => {
                    template.push_str(&format!("\u{1}{}\u{1}", holes.len()));
                    holes.push(inner);
                }
            }
        }
        let shown = |text: &str| -> String {
            let mut out = text.to_string();
            for (index, hole) in holes.iter().enumerate() {
                let written = self
                    .source
                    .get(hole.span.start..hole.span.end)
                    .unwrap_or("...");
                out = out.replace(&format!("\u{1}{index}\u{1}"), &format!("{{{written}}}"));
            }
            out
        };
        let mut written: Vec<String> = Vec::new();
        let mut given: Vec<(String, Expression)> = Vec::new();
        let mut left: Vec<String> = Vec::new();
        for (property, text) in crate::css_styles::inline_declarations(&template) {
            if !text.contains('\u{1}') {
                let values = crate::css_styles::declaration(&property, &text);
                if values.is_empty() {
                    left.push(format!("{property}: {text}"));
                }
                for (name, value) in values {
                    written.retain(|known| !known.starts_with(&format!("{name} = ")));
                    written.push(format!("{name} = {value}"));
                }
                continue;
            }
            // `{w}px` or `{w}` for a field in whole pixels.
            let hole = text
                .strip_suffix("px")
                .unwrap_or(&text)
                .strip_prefix('\u{1}')
                .and_then(|rest| rest.strip_suffix('\u{1}'))
                .and_then(|index| index.parse::<usize>().ok())
                .and_then(|index| holes.get(index));
            let field = match crate::css_styles::declaration(&property, "7px").as_slice() {
                [(name, seven)] if seven == "7" => Some(name.clone()),
                _ => None,
            };
            match (hole, field) {
                (Some(hole), Some(field)) => given.push((field, (*hole).clone())),
                _ => left.push(format!("{property}: {}", shown(&text))),
            }
        }
        if !left.is_empty() {
            self.notes.push((
                value.span,
                format!(
                    "this `style` text has no `Style` field for `{}`: carry it over by hand",
                    left.join("; ")
                ),
            ));
        }
        let code = format!("Style({})", written.join(", "));
        let mut used = Vec::new();
        crate::css_styles::note_names(&code, &mut used);
        for name in used {
            self.use_name(name);
        }
        self.use_name("Style");
        let (program, problems) = parser::parse_as_written(&format!("x = {code}\n"));
        let style = match program.items.first() {
            Some(Item::Statement(Statement::Binding { value: style, .. }))
                if problems.is_empty() =>
            {
                style.clone()
            }
            _ => return Err("a `style` text".to_string()),
        };
        let mut style = respanned(style, Span::at(value.span.start));
        if let ExpressionKind::Call { arguments, .. } = &mut style.kind {
            for (name, hole) in given {
                arguments.retain(|argument| {
                    argument
                        .name
                        .as_ref()
                        .is_none_or(|known| known.name != name)
                });
                arguments.push(named_argument(&name, hole));
            }
        }
        Ok(style)
    }

    /// The widget call for the element call `name(...)`.
    fn widget(&mut self, name: &str, parts: Parts, span: Span) -> Result<Expression, String> {
        match name {
            "table" if parts.positional.is_empty() => {
                return self.table(parts.named, parts.block, span);
            }
            "select" if parts.positional.is_empty() => {
                return self.select(parts.named, parts.block, span);
            }
            "input" if parts.positional.is_empty() => {
                if let Some(made) = self.input(&parts.named, span) {
                    return made;
                }
            }
            _ => {}
        }
        let Parts {
            positional,
            mut named,
            block,
        } = parts;
        if name == "input" {
            // A text field: its kind, when not plain text.
            if let Some(kind) = take_named(&mut named, "kind") {
                let field = match literal_text(&kind).as_deref() {
                    Some("password") => "Password",
                    Some("email") => "Email",
                    Some("number") => "Number",
                    Some("search") => "Search",
                    Some("url") => "Url",
                    Some("tel") => "Phone",
                    _ => "Text",
                };
                if field != "Text" {
                    self.use_name("FieldKind");
                    named.push(("kind".to_string(), field_of("FieldKind", field, span)));
                }
            }
        }
        let mut arguments: Vec<Argument> = Vec::new();
        let mut items = block;
        let mut given: Vec<(String, Expression)> = Vec::new();
        let heading_level = |name: &str| -> Option<i64> {
            name.strip_prefix('h')
                .and_then(|level| level.parse().ok())
                .filter(|level| (1..=6).contains(level))
        };
        let widget: &str = match name {
            "div" | "aside" | "figure" | "fieldset" | "form" | "li" => "column",
            "main" => "main_area",
            "header" => "page_header",
            "footer" => "page_footer",
            "nav" => "navigation",
            "section" | "article" => name,
            "ul" | "ol" => "list",
            "p" => "paragraph",
            "span" | "small" | "label" | "strong" | "b" | "em" | "i" | "text" => "text",
            "button" => "button",
            "a" | "link_to" => "link",
            "img" => "image",
            "hr" => "divider",
            "input" => "text_field",
            "textarea" => "text_area",
            "canvas" => "drawing",
            "unsafe_html" => "on_target",
            _ if heading_level(name).is_some() => "heading",
            _ => return Err(format!("`{name}` has no widget")),
        };
        // The element's own values first.
        match (name, positional.as_slice()) {
            ("text", [value]) => arguments.push(positional_argument(value.clone())),
            ("link_to", [to]) => given.push(("to".to_string(), to.clone())),
            ("canvas", [scene]) => arguments.push(positional_argument(scene.clone())),
            ("unsafe_html", [markup]) => {
                let tag = named
                    .iter()
                    .find(|(name, _)| name == "tag")
                    .map(|(_, tag)| tag.clone());
                let mut web = vec![positional_argument(markup.clone())];
                if let Some(tag) = tag {
                    web.push(named_argument("tag", tag));
                }
                self.use_name("web_html");
                self.use_name("text");
                let empty = Expression {
                    kind: ExpressionKind::String(Vec::new()),
                    span: Span::default(),
                };
                arguments.push(named_argument("web", call("web_html", web, span)));
                arguments.push(named_argument(
                    "other",
                    call("text", vec![positional_argument(empty)], span),
                ));
                if named.iter().any(|(name, _)| name != "tag") {
                    return Err("`unsafe_html` with attributes".to_string());
                }
                self.use_name(widget);
                return Ok(call(widget, arguments, span));
            }
            (_, []) => {}
            _ => return Err(format!("`{name}` called this way")),
        }
        // Text widgets take their one value from the block.
        match widget {
            "heading" | "paragraph" | "text" if name != "text" => match self.text_of(&items) {
                Some(value) => {
                    arguments.push(positional_argument(value));
                    items = None;
                }
                None if widget == "text"
                    && (items.is_some() || named.iter().any(|(name, _)| name == "children")) =>
                {
                    // Several pieces side by side, in its block or given as
                    // a list (`children`, which becomes the row's `items`).
                    return self.finish("row", arguments, given, named, items, span);
                }
                None => return Err(format!("`{name}` whose content is not one text")),
            },
            "button" | "link" => {
                if let Some(value) = self.text_of(&items) {
                    arguments.push(positional_argument(value));
                    items = None;
                }
            }
            _ => {}
        }
        if let Some(level) = heading_level(name)
            && level != 1
        {
            given.push((
                "level".to_string(),
                Expression {
                    kind: ExpressionKind::Integer(level),
                    span: Span::default(),
                },
            ));
        }
        match name {
            "strong" | "b" => given.push(("bold".to_string(), boolean(true, span))),
            "ol" => given.push(("ordered".to_string(), boolean(true, span))),
            _ => {}
        }
        if widget == "list"
            && let Some(block) = &mut items
        {
            // Each `li` is already a column: one holding a single widget is
            // that widget (the list makes each an item).
            for statement in &mut block.statements {
                if let Statement::Expression(item) = statement {
                    unwrap_single(item);
                }
            }
        }
        if name == "form" {
            let submit = named
                .iter()
                .find(|(name, _)| name == "on_submit")
                .map(|(_, message)| message.clone());
            if let (Some(message), Some(block)) = (&submit, &mut items) {
                submitted(block, message);
            }
            let named: Vec<(String, Expression)> = named
                .into_iter()
                .filter(|(name, _)| name != "on_submit")
                .collect();
            return self.finish(widget, arguments, given, named, items, span);
        }
        self.finish(widget, arguments, given, named, items, span)
    }

    /// The browser element an expression calls, when it calls one.
    fn called(&self, expression: &Expression) -> Option<String> {
        match &expression.kind {
            ExpressionKind::Call { callee, .. } => self.element(callee),
            _ => None,
        }
    }

    /// The parts of an inner element's call, now taken by its holder.
    fn taken(&mut self, expression: &Expression) -> Parts {
        self.loose.retain(|(span, _)| *span != expression.span);
        match &expression.kind {
            ExpressionKind::Call { arguments, .. } => parts_of(arguments),
            _ => parts_of(&[]),
        }
    }

    /// An `input` that is not a text field: a box to tick, or a button.
    /// `None` for the text fields, which `widget` writes.
    fn input(
        &mut self,
        named: &[(String, Expression)],
        span: Span,
    ) -> Option<Result<Expression, String>> {
        let kind = named
            .iter()
            .find(|(name, _)| name == "kind")
            .map(|(_, kind)| literal_text(kind));
        let kind = match kind {
            None => return None,
            Some(None) => return Some(Err("an `input` whose kind is not written out".to_string())),
            Some(Some(kind)) => kind,
        };
        let rest: Vec<(String, Expression)> = named
            .iter()
            .filter(|(name, _)| name != "kind")
            .cloned()
            .collect();
        match kind.as_str() {
            "" | "text" | "password" | "email" | "number" | "search" | "url" | "tel" => None,
            "checkbox" => Some(self.finish("checkbox", Vec::new(), Vec::new(), rest, None, span)),
            "submit" | "button" => {
                // Its text is its value.
                let mut rest = rest;
                let text = take_named(&mut rest, "value").unwrap_or_else(|| {
                    let words = if kind == "submit" { "Submit" } else { "" };
                    string_literal(words, span)
                });
                Some(self.finish(
                    "button",
                    vec![positional_argument(text)],
                    Vec::new(),
                    rest,
                    None,
                    span,
                ))
            }
            other => Some(Err(format!("an `input` of kind \"{other}\""))),
        }
    }

    /// A table of elements as the `table` widget: its header row as the
    /// headers, its other rows (written out, or made by a `for`) as lists
    /// of cells, its caption as its label.
    fn table(
        &mut self,
        named: Vec<(String, Expression)>,
        block: Option<Block>,
        span: Span,
    ) -> Result<Expression, String> {
        let mut table = Table {
            headers: None,
            label: None,
            rows: Vec::new(),
            columns: 0,
        };
        if let Some(block) = block {
            self.table_part(&block.statements, &mut table)?;
        }
        let headers = table.headers.unwrap_or_else(|| {
            (0..table.columns.max(1))
                .map(|_| string_literal("", span))
                .collect()
        });
        let list = |items: Vec<Expression>| Expression {
            kind: ExpressionKind::List(items),
            span,
        };
        let mut given = Vec::new();
        if let Some(label) = table.label {
            given.push(("label".to_string(), label));
        }
        let arguments = vec![
            named_argument("headers", list(headers)),
            named_argument("rows", list(table.rows)),
        ];
        self.finish("table", arguments, given, named, None, span)
    }

    fn table_part(&mut self, statements: &[Statement], table: &mut Table) -> Result<(), String> {
        for statement in statements {
            let Statement::Expression(item) = statement else {
                return Err("a binding among a table's rows".to_string());
            };
            match self.called(item).as_deref() {
                Some("caption") => {
                    let parts = self.taken(item);
                    let text = self
                        .text_of(&parts.block)
                        .ok_or("a `caption` whose content is not one text")?;
                    table.label = Some(text);
                }
                Some(part @ ("thead" | "tbody" | "tfoot")) => {
                    let parts = self.taken(item);
                    if !parts.named.is_empty() {
                        return Err(format!("attributes on `{part}`"));
                    }
                    if let Some(block) = parts.block {
                        self.table_part(&block.statements, table)?;
                    }
                }
                Some("tr") => {
                    if table.headers.is_none()
                        && table.rows.is_empty()
                        && let Some(headers) = self.header_row(item)
                    {
                        self.taken(item);
                        table.columns = headers.len();
                        table.headers = Some(headers);
                    } else {
                        let row = self.table_row(item, table)?;
                        table.rows.push(row);
                    }
                }
                _ => {
                    let rows = self.rows_made(item, table)?;
                    table.rows.push(rows);
                }
            }
        }
        Ok(())
    }

    /// A row of header cells holding one text each, as those texts.
    fn header_row(&mut self, row: &Expression) -> Option<Vec<Expression>> {
        let ExpressionKind::Call { arguments, .. } = &row.kind else {
            return None;
        };
        let parts = parts_of(arguments);
        if !parts.named.is_empty() {
            return None;
        }
        let mut headers = Vec::new();
        for statement in &parts.block?.statements {
            let Statement::Expression(cell) = statement else {
                return None;
            };
            if self.called(cell).as_deref() != Some("th") {
                return None;
            }
            let ExpressionKind::Call { arguments, .. } = &cell.kind else {
                return None;
            };
            let parts = parts_of(arguments);
            if !parts.named.is_empty() {
                return None;
            }
            headers.push(self.text_of(&parts.block)?);
        }
        for statement in &parts_of(arguments).block?.statements {
            if let Statement::Expression(cell) = statement {
                self.taken(cell);
            }
        }
        (!headers.is_empty()).then_some(headers)
    }

    /// A `tr` as the list of its cells' widgets.
    fn table_row(&mut self, row: &Expression, table: &mut Table) -> Result<Expression, String> {
        let parts = self.taken(row);
        if !parts.named.is_empty() {
            return Err("attributes on `tr`".to_string());
        }
        let mut cells = Vec::new();
        for statement in parts
            .block
            .map(|block| block.statements)
            .unwrap_or_default()
        {
            let Statement::Expression(cell) = statement else {
                return Err("a binding among a row's cells".to_string());
            };
            let name = self.called(&cell).unwrap_or_default();
            if name != "td" && name != "th" {
                return Err("a row's cell that is not a `td` or `th`".to_string());
            }
            let parts = self.taken(&cell);
            if let Some((attribute, _)) = parts.named.first() {
                return Err(format!("`{attribute}` on `{name}`"));
            }
            cells.push(self.cell(parts.block, cell.span));
        }
        if table.columns == 0 {
            table.columns = cells.len();
        }
        Ok(Expression {
            kind: ExpressionKind::List(cells),
            span: row.span,
        })
    }

    /// What a cell holds as one widget: its widget, its text, a row of
    /// several, or empty text.
    fn cell(&mut self, block: Option<Block>, span: Span) -> Expression {
        let Some(block) = block.filter(|block| !block.statements.is_empty()) else {
            self.use_name("text");
            return call(
                "text",
                vec![positional_argument(string_literal("", span))],
                span,
            );
        };
        if let Some(value) = block_value(&block) {
            if self.is_widget(value) {
                return value.clone();
            }
            self.use_name("text");
            return call("text", vec![positional_argument(value.clone())], span);
        }
        self.use_name("row");
        call(
            "row",
            vec![Argument {
                name: Some(Identifier {
                    name: crate::items::BLOCK_ARGUMENT.to_string(),
                    span: block.span,
                }),
                value: Expression {
                    span: block.span,
                    kind: ExpressionKind::Block(block),
                },
            }],
            span,
        )
    }

    /// Rows made by a `for` (or an `if`): the same, each `tr` as a list.
    fn rows_made(&mut self, item: &Expression, table: &mut Table) -> Result<Expression, String> {
        let mut made = item.clone();
        let body = match &mut made.kind {
            ExpressionKind::For { body, .. } => body,
            ExpressionKind::If {
                then_block,
                else_branch: None,
                ..
            } => then_block,
            _ => return Err("something other than rows in a table".to_string()),
        };
        for statement in &mut body.statements {
            let Statement::Expression(inner) = statement else {
                continue;
            };
            *inner = if self.called(inner).as_deref() == Some("tr") {
                self.table_row(inner, table)?
            } else {
                self.rows_made(inner, table)?
            };
        }
        Ok(made)
    }

    /// A `select` of `option`s as the `select` widget: the options' values,
    /// and their texts when they differ.
    fn select(
        &mut self,
        mut named: Vec<(String, Expression)>,
        block: Option<Block>,
        span: Span,
    ) -> Result<Expression, String> {
        let mut options = Options {
            values: Vec::new(),
            names: Vec::new(),
            chosen: None,
        };
        let statements = block.map(|block| block.statements).unwrap_or_default();
        for statement in &statements {
            let Statement::Expression(item) = statement else {
                return Err("a binding among a `select`'s options".to_string());
            };
            let value = self.option_value(item, &mut options, false)?;
            options.values.push(value);
        }
        let selected = take_named(&mut named, "value")
            .or(options.chosen)
            .unwrap_or_else(|| string_literal("", span));
        let mut given = Vec::new();
        if !options.names.is_empty() {
            let pairs = options
                .names
                .into_iter()
                .map(|(value, text)| {
                    positional_argument(Expression {
                        span: value.span,
                        kind: ExpressionKind::Binary {
                            operator: BinaryOperator::Pair,
                            left: Box::new(value),
                            right: Box::new(text),
                        },
                    })
                })
                .collect();
            given.push(("names".to_string(), call("Map", pairs, span)));
        }
        let arguments = vec![
            positional_argument(selected),
            positional_argument(Expression {
                kind: ExpressionKind::List(options.values),
                span,
            }),
        ];
        self.finish("select", arguments, given, named, None, span)
    }

    /// An `option` as its value (or a `for` of options as a `for` of
    /// values), noting its text when it is not its value.
    fn option_value(
        &mut self,
        item: &Expression,
        options: &mut Options,
        repeated: bool,
    ) -> Result<Expression, String> {
        if self.called(item).as_deref() != Some("option") {
            let mut made = item.clone();
            let body = match &mut made.kind {
                ExpressionKind::For { body, .. } => body,
                ExpressionKind::If {
                    then_block,
                    else_branch: None,
                    ..
                } => then_block,
                _ => return Err("something other than options in a `select`".to_string()),
            };
            for statement in &mut body.statements {
                if let Statement::Expression(inner) = statement {
                    *inner = self.option_value(inner, options, true)?;
                }
            }
            return Ok(made);
        }
        let mut parts = self.taken(item);
        let text = self.text_of(&parts.block);
        let value = take_named(&mut parts.named, "value");
        let selected = take_named(&mut parts.named, "selected");
        if let Some((attribute, _)) = parts.named.first() {
            return Err(format!("`{attribute}` on `option`"));
        }
        let (value, text) = match (value, text) {
            (Some(value), Some(text)) => (value, Some(text)),
            (Some(value), None) if parts.block.is_none() => (value, None),
            (None, Some(text)) => (text.clone(), Some(text)),
            _ => return Err("an `option` whose text is not one text".to_string()),
        };
        if let Some(text) = text
            && !same(&value, &text)
        {
            if repeated {
                return Err("options made by a `for` whose text is not their value".to_string());
            }
            options.names.push((value.clone(), text));
        }
        if selected.is_some_and(|on| matches!(on.kind, ExpressionKind::Bool(true))) {
            options.chosen = Some(value.clone());
        }
        Ok(value)
    }

    /// In `block`, a `label` naming a field (`label_for`) or holding one
    /// becomes that field's `label`: widgets show their own labels.
    fn labels(&mut self, block: &mut Block) {
        let mut index = 0;
        while index < block.statements.len() {
            let Statement::Expression(item) = &block.statements[index] else {
                index += 1;
                continue;
            };
            let item = item.clone();
            let item = &item;
            if self.called(item).as_deref() != Some("label") {
                index += 1;
                continue;
            }
            let ExpressionKind::Call { arguments, .. } = &item.kind else {
                index += 1;
                continue;
            };
            let parts = parts_of(arguments);
            let named_for = parts
                .named
                .iter()
                .find(|(name, _)| name == "label_for")
                .and_then(|(_, value)| literal_text(value));
            let others = parts.named.iter().any(|(name, _)| name != "label_for");
            if others {
                index += 1;
                continue;
            }
            // `label(label_for = "name") { "Name" }` and a field with that id.
            if let (Some(target), Some(text)) = (named_for, self.text_of(&parts.block)) {
                let found = block.statements.iter().position(|statement| {
                    let Statement::Expression(field) = statement else {
                        return false;
                    };
                    let ExpressionKind::Call { arguments, .. } = &field.kind else {
                        return false;
                    };
                    self.called(field)
                        .is_some_and(|name| LABELLED.contains(&name.as_str()))
                        && parts_of(arguments).named.iter().any(|(name, value)| {
                            name == "id" && literal_text(value).as_deref() == Some(&target)
                        })
                });
                if let Some(at) = found
                    && let Statement::Expression(Expression {
                        kind: ExpressionKind::Call { arguments, .. },
                        ..
                    }) = &mut block.statements[at]
                {
                    arguments.retain(|argument| {
                        argument
                            .name
                            .as_ref()
                            .is_none_or(|name| name.name != "label")
                    });
                    arguments.push(named_argument("label", text));
                    block.statements.remove(index);
                    continue;
                }
            }
            // `label { input(...) "Name" }`: the field, with the text as
            // its label.
            if let Some(inner) = &parts.block {
                let fields: Vec<&Expression> = inner
                    .statements
                    .iter()
                    .filter_map(|statement| match statement {
                        Statement::Expression(value) => Some(value),
                        _ => None,
                    })
                    .collect();
                let field = fields.iter().find(|value| {
                    self.called(value)
                        .is_some_and(|name| LABELLED.contains(&name.as_str()))
                });
                let texts: Vec<&&Expression> = fields
                    .iter()
                    .filter(|value| !self.is_widget(value))
                    .collect();
                if let (Some(field), [text]) = (field, texts.as_slice())
                    && fields.len() == 2
                    && inner.statements.len() == 2
                {
                    let mut field = (*field).clone();
                    // Where the label was, for the lines around it.
                    field.span = item.span;
                    let text = trimmed((**text).clone());
                    if let ExpressionKind::Call { arguments, .. } = &mut field.kind {
                        arguments.push(named_argument("label", text));
                    }
                    block.statements[index] = Statement::Expression(field);
                }
            }
            index += 1;
        }
    }

    /// The widget call with the element's attributes as its arguments.
    fn finish(
        &mut self,
        widget: &str,
        mut arguments: Vec<Argument>,
        mut given: Vec<(String, Expression)>,
        named: Vec<(String, Expression)>,
        items: Option<Block>,
        span: Span,
    ) -> Result<Expression, String> {
        let accepts = widgets()
            .0
            .get(widget)
            .ok_or_else(|| format!("`{widget}` is not a widget"))?;
        for (attribute, value) in named {
            let renamed = match (widget, attribute.as_str()) {
                (_, "classes") => {
                    let style = self.style_of(&value)?;
                    given.push(("style".to_string(), style));
                    continue;
                }
                // What only a submitted HTML form reads, and labels' links
                // to their fields (a field takes its label itself).
                (_, "name" | "autocomplete" | "label_for") => continue,
                // `disabled = x` is `enabled = !x`.
                (_, "disabled") if accepts.contains("enabled") => {
                    given.push(("enabled".to_string(), negated(value)));
                    continue;
                }
                (_, "on_submit_form") => {
                    return Err("`on_submit_form` (a form read into a class): widgets send \
                                their own messages, so give each field `on_change`"
                        .to_string());
                }
                ("checkbox", "on_check") => "on_change",
                (_, "children") => "items",
                (_, "style") => {
                    let style = self.inline_style(&value)?;
                    given.push(("style".to_string(), style));
                    continue;
                }
                ("link", "href") => "to",
                ("image", "src") => "source",
                ("image", "alt") => "description",
                ("text_field" | "text_area", "on_input") => "on_change",
                (_, "title") => "tooltip",
                (_, other) => other,
            };
            if !accepts.contains(renamed) {
                return Err(format!("`{attribute}` on `{widget}`"));
            }
            given.push((renamed.to_string(), value));
        }
        // Classes and a `style` text: one style, the text's over the
        // classes' as in CSS.
        let mut styles = given.iter().filter(|(name, _)| name == "style").count();
        while styles > 1 {
            let first = given
                .iter()
                .position(|(name, _)| name == "style")
                .unwrap_or(0);
            let (_, base) = given.remove(first);
            let next = given
                .iter()
                .position(|(name, _)| name == "style")
                .unwrap_or(0);
            let over = std::mem::replace(&mut given[next].1, boolean(false, span));
            given[next].1 = merged(base, over);
            styles -= 1;
        }
        if widget == "checkbox" && !given.iter().any(|(name, _)| name == "checked") {
            given.insert(0, ("checked".to_string(), boolean(false, span)));
        }
        if widget == "text_field" && !given.iter().any(|(name, _)| name == "value") {
            given.insert(
                0,
                (
                    "value".to_string(),
                    Expression {
                        kind: ExpressionKind::String(Vec::new()),
                        span: Span::default(),
                    },
                ),
            );
        }
        // `value` (a box's `checked`) goes first, by position, as the
        // widgets are written.
        let first = if widget == "checkbox" {
            "checked"
        } else {
            "value"
        };
        if let Some(index) = given.iter().position(|(name, _)| name == first) {
            let (_, value) = given.remove(index);
            arguments.insert(0, positional_argument(value));
        }
        for (name, value) in given {
            arguments.push(named_argument(&name, value));
        }
        if let Some(block) = items {
            if !accepts.contains("items") {
                return Err(format!("children of `{widget}`"));
            }
            if !block.statements.is_empty() {
                arguments.push(Argument {
                    name: Some(Identifier {
                        name: crate::items::BLOCK_ARGUMENT.to_string(),
                        span: block.span,
                    }),
                    value: Expression {
                        kind: ExpressionKind::Block(block.clone()),
                        span: block.span,
                    },
                });
            }
        }
        self.use_name(widget);
        Ok(call(widget, arguments, span))
    }

    fn rewrite(&mut self, expression: &mut Expression) {
        match &mut expression.kind {
            ExpressionKind::Name(name) => {
                if let Some(new) = self.renamed_type(name) {
                    *name = new.to_string();
                    self.use_name(new);
                }
            }
            ExpressionKind::Call { callee, arguments } => {
                let Some(name) = self.element(callee) else {
                    return;
                };
                if INNER.contains(&name.as_str()) {
                    // Its table or `select` takes it apart.
                    self.loose.push((expression.span, name));
                    return;
                }
                let parts = parts_of(arguments);
                // What a rewrite that fails wrote is taken back.
                let before = (self.used.len(), self.styles.len(), self.notes.len());
                let made = self.widget(&name, parts, expression.span);
                if made.is_err() {
                    self.used.truncate(before.0);
                    self.styles.truncate(before.1);
                    self.notes.truncate(before.2);
                }
                match made {
                    Ok(widget) => {
                        *expression = widget;
                        self.count += 1;
                    }
                    Err(why) => {
                        // Left as it is, and the rows, cells or options in
                        // it with it.
                        let span = expression.span;
                        self.loose
                            .retain(|(inner, _)| inner.start < span.start || span.end < inner.end);
                        let mut called = Called(self, HashSet::default());
                        crate::web::visit::Visitor::expression(&mut called, expression);
                        let names = called.1;
                        self.left_names.extend(names);
                        self.left_names.insert(name);
                        self.left.push((span, why));
                    }
                }
            }
            _ => {}
        }
    }

    /// The ui name for a browser type name, when the file imports it.
    fn renamed_type(&self, name: &str) -> Option<&'static str> {
        let real = self.browser.get(name)?;
        RENAMED_TYPES
            .iter()
            .find(|(old, _)| old == real)
            .map(|(_, new)| *new)
    }

    /// The browser imports without the names the rewrite replaced, the ui
    /// names moved into a `from ui import` where the first one was.
    fn imports(&self, program: &mut Program) -> Vec<(Span, String)> {
        let mut clashes = Vec::new();
        let exported = &widgets().1;
        let gone: HashSet<&str> = self
            .elements
            .iter()
            .map(String::as_str)
            .chain(RENAMED_TYPES.iter().map(|(old, _)| *old))
            .chain(DROPPED)
            .chain(["text"])
            .collect();
        let mut ui: Vec<ImportName> = Vec::new();
        let mut placed: Option<(usize, Span)> = None;
        let mut index = 0;
        while index < program.items.len() {
            let Item::Import(import) = &mut program.items[index] else {
                index += 1;
                continue;
            };
            let module = import.path.first().map(|part| part.name.clone());
            if import.path.len() == 1 && module.as_deref() == Some("graphics") {
                import.names.retain(|name| name.name != "canvas");
                if import.names.is_empty() {
                    program.items.remove(index);
                    continue;
                }
            }
            if import.path.len() != 1 || module.as_deref() != Some("browser") {
                index += 1;
                continue;
            }
            let span = import.span;
            let names = std::mem::take(&mut import.names);
            let mut kept = Vec::new();
            for name in names {
                if gone.contains(name.name.as_str())
                    && name.alias.is_none()
                    && !self.left_names.contains(&name.name)
                {
                    continue;
                }
                if exported.contains(&name.name) && name.alias.is_none() {
                    ui.push(name);
                } else {
                    kept.push(name);
                }
            }
            if placed.is_none() {
                placed = Some((index, span));
            }
            for name in &kept {
                if self.used.contains(&name.name) && name.alias.is_none() {
                    clashes.push((name.span, name.name.clone()));
                }
            }
            if kept.is_empty() {
                program.items.remove(index);
                continue;
            }
            import.names = kept;
            import.span = span;
            index += 1;
        }
        for name in &self.used {
            if !ui.iter().any(|known| known.name == *name) {
                ui.push(ImportName {
                    name: name.clone(),
                    span: Span::default(),
                    alias: None,
                });
            }
        }
        // Types first, then functions, each in the order met.
        ui.sort_by_key(|name| !name.name.starts_with(|c: char| c.is_ascii_uppercase()));
        let (at, span) = placed.unwrap_or_default();
        let at = at.min(program.items.len());
        program.items.insert(
            at,
            Item::Import(Import {
                private: false,
                level: 0,
                path: vec![Identifier {
                    name: "ui".to_string(),
                    span,
                }],
                names: ui,
                span,
            }),
        );
        clashes
    }
}

impl crate::web::visit::Visitor for Rewriter {
    fn block(&mut self, block: &mut Block) {
        self.labels(block);
        crate::web::visit::walk_block(self, block);
    }

    fn expression(&mut self, expression: &mut Expression) {
        crate::web::visit::walk_expression(self, expression);
        self.rewrite(expression);
    }

    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        crate::web::visit::walk_type_expression(self, type_expression);
        if let TypeKind::Named { name, .. } = &mut type_expression.kind
            && let Some(new) = self.renamed_type(&name.name)
        {
            name.name = new.to_string();
            self.use_name(new);
        }
    }
}

/// The value of a block holding one expression and nothing else.
fn block_value(block: &Block) -> Option<&Expression> {
    match block.statements.as_slice() {
        [Statement::Expression(value)] => Some(value),
        _ => None,
    }
}

/// `column { x }` (an `li` holding one widget) as `x`.
fn unwrap_single(item: &mut Expression) {
    match &mut item.kind {
        ExpressionKind::Call { callee, arguments }
            if matches!(&callee.kind, ExpressionKind::Name(name) if name == "column")
                && arguments.len() == 1 =>
        {
            if let ExpressionKind::Block(block) = &arguments[0].value.kind
                && let Some(value) = block_value(block)
            {
                *item = value.clone();
            }
        }
        ExpressionKind::For { body, .. } => {
            for statement in &mut body.statements {
                if let Statement::Expression(inner) = statement {
                    unwrap_single(inner);
                }
            }
        }
        ExpressionKind::If {
            then_block,
            else_branch,
            ..
        } => {
            for statement in &mut then_block.statements {
                if let Statement::Expression(inner) = statement {
                    unwrap_single(inner);
                }
            }
            if let Some(other) = else_branch {
                unwrap_single(other);
            }
        }
        ExpressionKind::Block(block) => {
            for statement in &mut block.statements {
                if let Statement::Expression(inner) = statement {
                    unwrap_single(inner);
                }
            }
        }
        _ => {}
    }
}

/// The text fields of a form's block sending `message` on Enter, and its
/// buttons that send nothing sending it when pressed: what submitting the
/// form did.
fn submitted(block: &mut Block, message: &Expression) {
    for statement in &mut block.statements {
        let Statement::Expression(expression) = statement else {
            continue;
        };
        match &mut expression.kind {
            ExpressionKind::Call { callee, arguments } => {
                let ExpressionKind::Name(name) = &callee.kind else {
                    continue;
                };
                let wanted = match name.as_str() {
                    "text_field" => "on_submit",
                    "button" => "on_click",
                    _ => {
                        if let Some(Argument {
                            value:
                                Expression {
                                    kind: ExpressionKind::Block(inner),
                                    ..
                                },
                            ..
                        }) = arguments.last_mut()
                        {
                            submitted(inner, message);
                        }
                        continue;
                    }
                };
                let given = arguments
                    .iter()
                    .any(|argument| argument.name.as_ref().is_some_and(|n| n.name == wanted));
                if !given {
                    let at = arguments
                        .iter()
                        .position(|argument| {
                            argument
                                .name
                                .as_ref()
                                .is_some_and(|n| n.name == crate::items::BLOCK_ARGUMENT)
                        })
                        .unwrap_or(arguments.len());
                    arguments.insert(at, named_argument(wanted, message.clone()));
                }
            }
            ExpressionKind::Block(inner) => submitted(inner, message),
            _ => {}
        }
    }
}

/// `!value`, or the other literal for `true` and `false`.
fn negated(value: Expression) -> Expression {
    match value.kind {
        ExpressionKind::Bool(literal) => boolean(!literal, value.span),
        ExpressionKind::Unary {
            operator: UnaryOperator::Not,
            operand,
        } => *operand,
        ExpressionKind::Binary {
            operator: operator @ (BinaryOperator::Equal | BinaryOperator::NotEqual),
            left,
            right,
        } => Expression {
            kind: ExpressionKind::Binary {
                operator: if operator == BinaryOperator::Equal {
                    BinaryOperator::NotEqual
                } else {
                    BinaryOperator::Equal
                },
                left,
                right,
            },
            span: value.span,
        },
        _ => {
            let span = value.span;
            Expression {
                kind: ExpressionKind::Unary {
                    operator: UnaryOperator::Not,
                    operand: Box::new(value),
                },
                span,
            }
        }
    }
}

fn boolean(value: bool, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Bool(value),
        span,
    }
}

fn call(name: &str, arguments: Vec<Argument>, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Call {
            callee: Box::new(Expression {
                kind: ExpressionKind::Name(name.to_string()),
                span,
            }),
            arguments,
        },
        span,
    }
}

fn positional_argument(value: Expression) -> Argument {
    Argument { name: None, value }
}

fn named_argument(name: &str, value: Expression) -> Argument {
    let span = value.span;
    Argument {
        name: Some(Identifier {
            name: name.to_string(),
            span,
        }),
        value,
    }
}

/// What `table` gathers from a table's elements.
struct Table {
    headers: Option<Vec<Expression>>,
    label: Option<Expression>,
    rows: Vec<Expression>,
    columns: usize,
}

/// What `select` gathers from its options.
struct Options {
    values: Vec<Expression>,
    names: Vec<(Expression, Expression)>,
    chosen: Option<Expression>,
}

/// The named value `name`, taken out of `named`.
fn take_named(named: &mut Vec<(String, Expression)>, name: &str) -> Option<Expression> {
    let at = named.iter().position(|(given, _)| given == name)?;
    Some(named.remove(at).1)
}

/// The text of a string written out, without `{...}` parts.
fn literal_text(value: &Expression) -> Option<String> {
    match &value.kind {
        ExpressionKind::String(parts) => match parts.as_slice() {
            [] => Some(String::new()),
            [StringPart::Text(text)] => Some(text.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// A string written by the fix (its span empty, so that it is printed
/// from its value, not from the source).
fn string_literal(text: &str, _span: Span) -> Expression {
    let span = Span::default();
    let parts = if text.is_empty() {
        Vec::new()
    } else {
        vec![StringPart::Text(text.to_string())]
    };
    Expression {
        kind: ExpressionKind::String(parts),
        span,
    }
}

/// A label's text without the spaces kept beside its field: `" Tea"`.
fn trimmed(value: Expression) -> Expression {
    match literal_text(&value) {
        Some(text) if text.trim() != text => string_literal(text.trim(), value.span),
        _ => value,
    }
}

/// `Type.Variant`.
fn field_of(type_name: &str, variant: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Field {
            object: Box::new(Expression {
                kind: ExpressionKind::Name(type_name.to_string()),
                span,
            }),
            field: Identifier {
                name: variant.to_string(),
                span,
            },
        },
        span,
    }
}

/// Whether two values are written the same (names, fields, strings).
fn same(left: &Expression, right: &Expression) -> bool {
    match (&left.kind, &right.kind) {
        (ExpressionKind::Name(a), ExpressionKind::Name(b)) => a == b,
        (
            ExpressionKind::Field {
                object: a,
                field: x,
            },
            ExpressionKind::Field {
                object: b,
                field: y,
            },
        ) => x.name == y.name && same(a, b),
        (ExpressionKind::String(_), ExpressionKind::String(_)) => {
            literal_text(left).is_some() && literal_text(left) == literal_text(right)
        }
        _ => false,
    }
}

/// The function giving the look of the CSS class `class`: filled from the
/// stylesheets when they have it, empty (to fill in) otherwise.
fn style_function(
    class: &str,
    function: &str,
    look: Option<&crate::css_styles::ClassLook>,
) -> String {
    let Some(look) = look.filter(|look| !look.is_empty() || !look.left_out.is_empty()) else {
        return format!(
            "\n// The look of the CSS class \"{class}\", written by `dst fix`: fill it in.\n\
             fun {function}() -> Style {{\n    Style()\n}}\n"
        );
    };
    let mut text = format!(
        "\n// The look of the CSS class \"{class}\" ({}), written by `dst fix`.\n",
        look.files.join(", ")
    );
    if !look.left_out.is_empty() {
        let mut line = "// Not carried over:".to_string();
        for (index, part) in look.left_out.iter().enumerate() {
            let piece = if index + 1 < look.left_out.len() {
                format!(" {part};")
            } else {
                format!(" {part}")
            };
            if line.len() + piece.len() > 96 {
                text.push_str(&line);
                text.push('\n');
                line = "//".to_string();
            }
            line.push_str(&piece);
        }
        text.push_str(&line);
        text.push('\n');
    }
    let (style, _) = look.style();
    let body = if style.len() + 4 <= 100 {
        format!("    {style}")
    } else {
        // One value a line.
        let inner = &style["Style(".len()..style.len() - 1];
        let mut lines = vec!["    Style(".to_string()];
        let mut depth = 0;
        let mut current = String::new();
        for character in inner.chars() {
            match character {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if character == ',' && depth == 0 {
                lines.push(format!("        {},", current.trim()));
                current.clear();
            } else {
                current.push(character);
            }
        }
        lines.push(format!("        {},", current.trim()));
        lines.push("    )".to_string());
        lines.join("\n")
    };
    text.push_str(&format!("fun {function}() -> Style {{\n{body}\n}}\n"));
    text
}

/// `base.merge(over)`.
fn merged(base: Expression, over: Expression) -> Expression {
    let span = base.span;
    Expression {
        kind: ExpressionKind::Call {
            callee: Box::new(Expression {
                kind: ExpressionKind::Field {
                    object: Box::new(base),
                    field: Identifier {
                        name: "merge".to_string(),
                        span,
                    },
                },
                span,
            }),
            arguments: vec![positional_argument(over)],
        },
        span,
    }
}

/// Code parsed apart from the file, its places moved to `span`: an empty
/// one, so the formatter writes its literals from their values and finds
/// no comments in it.
fn respanned(mut expression: Expression, span: Span) -> Expression {
    struct Respan(Span);
    impl crate::web::visit::Visitor for Respan {
        fn expression(&mut self, expression: &mut Expression) {
            crate::web::visit::walk_expression(self, expression);
            expression.span = self.0;
            if let ExpressionKind::Field { field, .. } = &mut expression.kind {
                field.span = self.0;
            }
            if let ExpressionKind::Call { arguments, .. } = &mut expression.kind {
                for argument in arguments {
                    if let Some(name) = &mut argument.name {
                        name.span = self.0;
                    }
                }
            }
        }
    }
    crate::web::visit::Visitor::expression(&mut Respan(span), &mut expression);
    expression
}

/// The browser elements an expression calls, by their browser names.
struct Called<'a>(&'a Rewriter, HashSet<String>);

impl crate::web::visit::Visitor for Called<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        crate::web::visit::walk_expression(self, expression);
        if let Some(name) = self.0.called(expression) {
            self.1.insert(name);
        }
    }
}
