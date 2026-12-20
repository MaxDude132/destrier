//! A page's head, read when the page is built.
//!
//! `Page(..., head = Head(title = "Shop", tags = [stylesheet("/site.css")]))`
//! gives the page's title, language and head tags. The build writes them
//! into index.html, so that styles and scripts load before the page's first
//! view and link previews and search engines see the meta tags. So the head
//! must be known without running the program: strings (interpolating only
//! such values), `+` of strings, lists, pairs, the head functions of the
//! `browser` module, and top-level names of the entry script bound to these.
//! The page can still change its title and meta tags as it runs, with the
//! `title` and `set_meta` commands.
//!
//! What this file computes must match `head_text` in library/browser.dst,
//! which gives the same HTML for `PageTest.head_html()`.

use crate::diagnostic::Diagnostic;
use crate::source::Span;
use crate::syntax::{
    Argument, BinaryOperator, Expression, ExpressionKind, Item, Program, Statement, StringPart,
};
use crate::web::visit::{self, Visitor};
use std::collections::HashMap;

/// A page's head, as the build writes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageHead {
    /// Empty for the program's name.
    pub title: String,
    /// The `lang` of `<html>`; empty for `en`.
    pub language: String,
    pub tags: Vec<HeadTag>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HeadTag {
    pub tag: String,
    pub attributes: Vec<(String, String)>,
    pub text: String,
}

impl PageHead {
    /// The `<html lang>` value.
    pub fn language(&self) -> &str {
        if self.language.is_empty() {
            "en"
        } else {
            &self.language
        }
    }

    /// The head's tags as HTML, one a line, each after `indent`.
    pub fn tags_html(&self, indent: &str) -> String {
        let mut html = String::new();
        for tag in &self.tags {
            html.push_str(indent);
            html.push('<');
            html.push_str(&tag.tag);
            for (name, value) in &tag.attributes {
                if value.is_empty() {
                    html.push_str(&format!(" {name}"));
                } else {
                    html.push_str(&format!(" {name}=\"{}\"", escape(value)));
                }
            }
            html.push('>');
            if !matches!(tag.tag.as_str(), "meta" | "link" | "base") {
                html.push_str(&tag.text);
                html.push_str(&format!("</{}>", tag.tag));
            }
            html.push('\n');
        }
        html
    }
}

/// Text for HTML, `&`, `<`, `>` and `"` escaped.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The head of the page `program` declares: the `head` of its
/// `Page(...)`, or the default head when it gives none.
pub fn read(program: &Program) -> Result<PageHead, Vec<Diagnostic>> {
    let mut finder = Finder { found: Vec::new() };
    let mut items = program.items.clone();
    for item in &mut items {
        visit::walk_item(&mut finder, item);
    }
    let names: HashMap<&str, &Expression> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Statement(Statement::Binding { name, value, .. }) => {
                Some((name.name.as_str(), value))
            }
            _ => None,
        })
        .collect();
    let mut reader = Reader { names, depth: 0 };
    let mut heads: Vec<(PageHead, Span)> = Vec::new();
    let mut problems = Vec::new();
    for expression in &finder.found {
        match reader.value(expression).and_then(|value| match value {
            Value::Head(head) => Ok(head),
            _ => Err(not_a(expression.span, "a `Head`")),
        }) {
            Ok(head) => heads.push((head, expression.span)),
            Err(problem) => problems.push(problem),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    if let [(first, _), rest @ ..] = heads.as_slice() {
        if let Some((_, span)) = rest.iter().find(|(head, _)| head != first) {
            return Err(vec![
                Diagnostic::error("a program has one page head", *span)
                    .with_label("a second, different head")
                    .with_help("a build writes one index.html: give every `Page` the same head"),
            ]);
        }
        return Ok(first.clone());
    }
    Ok(PageHead::default())
}

/// Finds the `head` argument of every `Page(...)` call.
struct Finder {
    found: Vec<Expression>,
}

impl Visitor for Finder {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Call { callee, arguments } = &expression.kind
            && let ExpressionKind::Name(name) = &callee.kind
            && (name == "browser.Page" || name == "ui.App")
        {
            let named = arguments.iter().find(|argument| {
                argument
                    .name
                    .as_ref()
                    .is_some_and(|name| name.name == "head")
            });
            // `Page(state, view, update, run, head)`;
            // `App(state, view, update, run, opened, routes, head)`.
            let positional = arguments
                .iter()
                .filter(|argument| argument.name.is_none())
                .nth(if name == "ui.App" { 6 } else { 4 });
            if let Some(argument) = named.or(positional) {
                self.found.push(argument.value.clone());
            }
        }
        visit::walk_expression(self, expression);
    }
}

#[derive(Clone, Debug)]
enum Value {
    Text(String),
    List(Vec<Value>),
    Pair(Box<Value>, Box<Value>),
    Head(PageHead),
    Tag(HeadTag),
}

struct Reader<'a> {
    /// The entry script's top-level bindings.
    names: HashMap<&'a str, &'a Expression>,
    depth: usize,
}

fn not_known(span: Span) -> Diagnostic {
    Diagnostic::error(
        "a page's head is written into index.html when the page is built",
        span,
    )
    .with_label("not known until the page runs")
    .with_help(
        "write the head with strings, lists and the head functions of `browser` \
             (`meta`, `stylesheet`, `script`, ...), or a top-level name bound to them; \
             to change the title or a meta tag as the page runs, give back the \
             `title(...)` or `set_meta(...)` command from `update`",
    )
}

fn not_a(span: Span, what: &str) -> Diagnostic {
    Diagnostic::error(format!("expected {what} here"), span).with_label("in the page's head")
}

/// The parameters of each function that builds a head, by full name, and
/// whether each has a default.
fn parameters(function: &str) -> Option<&'static [(&'static str, bool)]> {
    Some(match function {
        "browser.Head" => &[("title", true), ("language", true), ("tags", true)],
        "browser.HeadTag" => &[("tag", false), ("attributes", true), ("text", true)],
        "browser.head_tag" => &[("tag", false), ("attributes", false), ("text", true)],
        "browser.meta" => &[("name", false), ("content", false)],
        "browser.meta_property" => &[("property", false), ("content", false)],
        "browser.stylesheet" | "browser.icon" => &[("href", false)],
        "browser.link" => &[("rel", false), ("href", false)],
        "browser.script" => &[("src", false)],
        "browser.inline_script" => &[("code", false)],
        "browser.inline_style" => &[("css", false)],
        _ => return None,
    })
}

impl Reader<'_> {
    fn value(&mut self, expression: &Expression) -> Result<Value, Diagnostic> {
        let span = expression.span;
        match &expression.kind {
            ExpressionKind::String(parts) => {
                let mut text = String::new();
                for part in parts {
                    match part {
                        StringPart::Text(part) => text.push_str(part),
                        StringPart::Interpolation(inner) => text.push_str(&self.text(inner)?),
                    }
                }
                Ok(Value::Text(text))
            }
            ExpressionKind::List(items) => Ok(Value::List(
                items
                    .iter()
                    .map(|item| self.value(item))
                    .collect::<Result<_, _>>()?,
            )),
            ExpressionKind::Binary {
                operator: BinaryOperator::Pair,
                left,
                right,
            } => Ok(Value::Pair(
                Box::new(self.value(left)?),
                Box::new(self.value(right)?),
            )),
            ExpressionKind::Binary {
                operator: BinaryOperator::Add,
                left,
                right,
            } => match (self.value(left)?, self.value(right)?) {
                (Value::Text(left), Value::Text(right)) => Ok(Value::Text(left + &right)),
                (Value::List(mut left), Value::List(right)) => {
                    left.extend(right);
                    Ok(Value::List(left))
                }
                _ => Err(not_known(span)),
            },
            ExpressionKind::Name(name) => {
                let Some(bound) = self.names.get(name.as_str()).copied() else {
                    return Err(not_known(span));
                };
                if self.depth > 64 {
                    return Err(not_known(span));
                }
                self.depth += 1;
                let value = self.value(bound);
                self.depth -= 1;
                value.map_err(|problem| {
                    if problem.message.starts_with("a page's head") {
                        not_known(span)
                    } else {
                        problem
                    }
                })
            }
            ExpressionKind::Call { callee, arguments } => {
                let ExpressionKind::Name(function) = &callee.kind else {
                    return Err(not_known(span));
                };
                let Some(parameters) = parameters(function) else {
                    return Err(not_known(span));
                };
                let given = self.bind(parameters, arguments, span)?;
                let text = |at: usize| match &given[at] {
                    Some(Value::Text(text)) => Ok(text.clone()),
                    Some(_) => Err(not_a(span, "a string")),
                    None => Ok(String::new()),
                };
                let pairs = |at: usize| -> Result<Vec<(String, String)>, Diagnostic> {
                    match &given[at] {
                        None => Ok(Vec::new()),
                        Some(Value::List(items)) => items
                            .iter()
                            .map(|item| match item {
                                Value::Pair(name, value) => match (&**name, &**value) {
                                    (Value::Text(name), Value::Text(value)) => {
                                        Ok((name.clone(), value.clone()))
                                    }
                                    _ => Err(not_a(span, "`\"name\" -> \"value\"` pairs")),
                                },
                                _ => Err(not_a(span, "`\"name\" -> \"value\"` pairs")),
                            })
                            .collect(),
                        Some(_) => Err(not_a(span, "a list of attributes")),
                    }
                };
                let tag = |tag: &str, attributes: &[(&str, String)], text: String| {
                    Value::Tag(HeadTag {
                        tag: tag.to_string(),
                        attributes: attributes
                            .iter()
                            .map(|(name, value)| (name.to_string(), value.clone()))
                            .collect(),
                        text,
                    })
                };
                let value = match function.as_str() {
                    "browser.Head" => {
                        let tags = match &given[2] {
                            None => Vec::new(),
                            Some(Value::List(items)) => items
                                .iter()
                                .map(|item| match item {
                                    Value::Tag(tag) => Ok(tag.clone()),
                                    _ => Err(not_a(span, "head tags")),
                                })
                                .collect::<Result<_, _>>()?,
                            Some(_) => return Err(not_a(span, "a list of head tags")),
                        };
                        Value::Head(PageHead {
                            title: text(0)?,
                            language: text(1)?,
                            tags,
                        })
                    }
                    "browser.HeadTag" | "browser.head_tag" => Value::Tag(HeadTag {
                        tag: text(0)?,
                        attributes: pairs(1)?,
                        text: text(2)?,
                    }),
                    "browser.meta" => tag(
                        "meta",
                        &[("name", text(0)?), ("content", text(1)?)],
                        String::new(),
                    ),
                    "browser.meta_property" => tag(
                        "meta",
                        &[("property", text(0)?), ("content", text(1)?)],
                        String::new(),
                    ),
                    "browser.stylesheet" => tag(
                        "link",
                        &[("rel", "stylesheet".to_string()), ("href", text(0)?)],
                        String::new(),
                    ),
                    "browser.icon" => tag(
                        "link",
                        &[("rel", "icon".to_string()), ("href", text(0)?)],
                        String::new(),
                    ),
                    "browser.link" => tag(
                        "link",
                        &[("rel", text(0)?), ("href", text(1)?)],
                        String::new(),
                    ),
                    "browser.script" => tag("script", &[("src", text(0)?)], String::new()),
                    "browser.inline_script" => tag("script", &[], text(0)?),
                    "browser.inline_style" => tag("style", &[], text(0)?),
                    _ => unreachable!("every head function is above"),
                };
                if let Value::Tag(tag) = &value {
                    check_tag(tag, span)?;
                }
                Ok(value)
            }
            _ => Err(not_known(span)),
        }
    }

    fn text(&mut self, expression: &Expression) -> Result<String, Diagnostic> {
        match self.value(expression)? {
            Value::Text(text) => Ok(text),
            _ => Err(not_a(expression.span, "a string")),
        }
    }

    /// The arguments of a call, by parameter.
    fn bind(
        &mut self,
        parameters: &[(&str, bool)],
        arguments: &[Argument],
        span: Span,
    ) -> Result<Vec<Option<Value>>, Diagnostic> {
        let mut given: Vec<Option<Value>> = vec![None; parameters.len()];
        let mut next = 0;
        for argument in arguments {
            let at = match &argument.name {
                Some(name) => parameters
                    .iter()
                    .position(|(parameter, _)| *parameter == name.name)
                    .ok_or_else(|| not_known(name.span))?,
                None => {
                    next += 1;
                    next - 1
                }
            };
            if at >= parameters.len() {
                return Err(not_known(argument.value.span));
            }
            given[at] = Some(self.value(&argument.value)?);
        }
        if given
            .iter()
            .zip(parameters)
            .any(|(value, (_, defaulted))| value.is_none() && !defaulted)
        {
            return Err(not_known(span));
        }
        Ok(given)
    }
}

/// A tag the build can write as given.
fn check_tag(tag: &HeadTag, span: Span) -> Result<(), Diagnostic> {
    let name_ok = |name: &str| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':')
    };
    if !name_ok(&tag.tag) || tag.attributes.iter().any(|(name, _)| !name_ok(name)) {
        return Err(Diagnostic::error("not a tag or attribute name", span)
            .with_label("in the page's head")
            .with_help("names are letters, digits, `-`, `_` and `:`"));
    }
    let end = format!("</{}", tag.tag.to_ascii_lowercase());
    if tag.text.to_ascii_lowercase().contains(&end) {
        return Err(Diagnostic::error(
            format!("the text of a `{}` cannot hold `{end}`", tag.tag),
            span,
        )
        .with_label("it would end the tag early")
        .with_help("load it from a file instead (`script(src)`, `stylesheet(href)`)"));
    }
    Ok(())
}
