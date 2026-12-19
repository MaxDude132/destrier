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
//! A file is rewritten whole or not at all: an element or attribute with
//! no widget (a table, `aria`, a `style` text...) leaves it as it was, and
//! `dst fix` names what it kept. Each CSS class becomes a function giving
//! a `Style`, written empty at the end of the file for the look to be
//! filled in: classes have no meaning off the web.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::parser;
use crate::source::Span;
use crate::syntax::*;

/// What the rewrite gives: the new text and how many calls it rewrote, or
/// the calls it could not rewrite, with why.
pub enum Migrated {
    Done(String, usize),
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
        let mut functions = HashMap::new();
        let mut exported = HashSet::new();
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
            let mut found = HashSet::new();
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
pub fn migrate(text: &str) -> Option<Migrated> {
    if !text.contains("browser") && !text.contains("canvas") {
        return None;
    }
    let (mut program, diagnostics) = parser::parse_as_written(text);
    if !diagnostics.is_empty() {
        return None;
    }
    let elements = elements();
    // Local name -> module name, for each module's imports.
    let mut browser: HashMap<String, String> = HashMap::new();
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
        count: 0,
    };
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut rewriter, item);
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
        return None;
    }
    if !rewriter.styles.is_empty() {
        rewriter.use_name("Style");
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
        formatted.push_str(&format!(
            "\n// The look of the CSS class \"{class}\", written by `dst fix`: fill it in.\n\
             fun {function}() -> Style {{\n    Style()\n}}\n"
        ));
    }
    Some(Migrated::Done(formatted, rewriter.count))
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
    count: usize,
}

/// A call taken apart: positional values, named values, the block.
struct Parts {
    positional: Vec<Expression>,
    named: Vec<(String, Expression)>,
    block: Option<Block>,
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

    /// The function standing for the CSS classes in `value`.
    fn style_of(&mut self, value: &Expression) -> Result<Expression, String> {
        let ExpressionKind::String(parts) = &value.kind else {
            return Err("classes that are not written out".to_string());
        };
        let [StringPart::Text(classes)] = parts.as_slice() else {
            return Err("classes that are not written out".to_string());
        };
        let mut style: Option<Expression> = None;
        for class in classes.split_whitespace() {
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
        style.ok_or_else(|| "empty classes".to_string())
    }

    /// The widget call for the element call `name(...)`.
    fn widget(&mut self, name: &str, parts: Parts, span: Span) -> Result<Expression, String> {
        let Parts {
            positional,
            named,
            block,
        } = parts;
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
                None if widget == "text" && items.is_some() => {
                    // Several pieces side by side.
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
                // `disabled = x` is `enabled = !x`.
                (_, "disabled") if accepts.contains("enabled") => {
                    given.push(("enabled".to_string(), negated(value)));
                    continue;
                }
                (_, "children") => "items",
                (_, "style") => return Err("a `style` text".to_string()),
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
        // `value` goes first, by position, as the widgets are written.
        if let Some(index) = given.iter().position(|(name, _)| name == "value") {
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
                let mut parts = Parts {
                    positional: Vec::new(),
                    named: Vec::new(),
                    block: None,
                };
                for argument in arguments.iter() {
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
                match self.widget(&name, parts, expression.span) {
                    Ok(widget) => {
                        *expression = widget;
                        self.count += 1;
                    }
                    Err(why) => self.kept.push((expression.span, why)),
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
                if gone.contains(name.name.as_str()) && name.alias.is_none() {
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
