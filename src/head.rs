//! A page's head, read when the page is built.
//!
//! `Page(..., head = Head(title = "Shop", tags = [stylesheet("/site.css")]))`
//! gives the page's title, language and head tags. The build writes them
//! into index.html, so that styles and scripts load before the page's first
//! view and link previews and search engines see the meta tags. So the head
//! must be known without running the program: strings (interpolating only
//! such values), `+` of strings, lists, pairs, the head functions of the
//! `browser` module, a file's bytes in base64 (`asset("icon.png")
//! .to_base64()`), and top-level names of the entry script bound to these.
//! The page can still change its title and meta tags as it runs, with the
//! `title` and `set_meta` commands.
//!
//! What this file computes must match `head_text` in library/browser.dst,
//! which gives the same HTML for `PageTest.head_html()`.
//!
//! The fonts an app brings (`Font("Name", asset("name.woff2"))`) are read
//! here too: the build writes their files beside the page and an
//! `@font-face` rule for each into its head.

use crate::diagnostic::Diagnostic;
use crate::source::{SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::{
    Argument, BinaryOperator, Expression, ExpressionKind, Item, Program, Statement, StringPart,
};
use crate::web::visit::{self, Visitor};

/// A page's head, as the build writes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageHead {
    /// Kept for offline, as `[web]` in destrier.toml says (read where the
    /// page is built, not here).
    pub offline: Option<crate::offline::Offline>,
    /// Empty for the program's name.
    pub title: String,
    /// The `lang` of `<html>`; empty for `en`.
    pub language: String,
    pub tags: Vec<HeadTag>,
    /// The fonts the program brings, for text to be in from the first paint.
    pub fonts: Vec<HeadFont>,
}

/// A `ui` `Font` whose values are all written in the program.
#[derive(Clone, Debug, PartialEq)]
pub struct HeadFont {
    pub family: String,
    pub weight: i64,
    pub italic: bool,
    /// Its file's extension, in lower case.
    pub extension: String,
    pub bytes: Vec<u8>,
}

impl HeadFont {
    /// The name of its file beside the page `page`, as font number `index`.
    pub fn file(&self, page: &str, index: usize) -> String {
        format!("{page}-font-{}.{}", index + 1, self.extension)
    }

    fn kind(&self) -> String {
        format!("font/{}", self.extension)
    }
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

    /// The tags for the page's fonts, one a line, each after `indent`: their
    /// files asked for at once, and the rules naming them. Text waits for its
    /// font a moment (`block`) rather than show in another first.
    pub fn fonts_html(&self, page: &str, root: &str, indent: &str) -> String {
        let mut html = String::new();
        let mut rules = String::new();
        for (index, font) in self.fonts.iter().enumerate() {
            let at = format!("{root}{}", font.file(page, index));
            html.push_str(&format!(
                "{indent}<link rel=\"preload\" href=\"{}\" as=\"font\" type=\"{}\" crossorigin>\n",
                escape(&at),
                font.kind()
            ));
            rules.push_str(&format!(
                "@font-face{{font-family:{};src:url({});font-weight:{};font-style:{};font-display:block}}",
                css_string(&font.family),
                css_string(&at),
                font.weight,
                if font.italic { "italic" } else { "normal" }
            ));
        }
        if !rules.is_empty() {
            html.push_str(&format!("{indent}<style>{rules}</style>\n"));
        }
        html
    }
}

/// Text as a CSS string, which cannot end the string nor the `<style>`
/// around it.
fn css_string(text: &str) -> String {
    let mut written = String::from("\"");
    for c in text.chars() {
        if c.is_control() || matches!(c, '"' | '\\' | '<' | '>') {
            written.push_str(&format!("\\{:x} ", c as u32));
        } else {
            written.push(c);
        }
    }
    written.push('"');
    written
}

/// Text for HTML, `&`, `<`, `>` and `"` escaped.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The head of the page `program` declares: the `head` of its
/// `Page(...)`, or the default head when it gives none. `sources` are its
/// files, which the paths of assets are relative to.
pub fn read(program: &Program, sources: &SourceMap) -> Result<PageHead, Vec<Diagnostic>> {
    let mut finder = Finder {
        found: Vec::new(),
        fonts: Vec::new(),
    };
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
    let mut reader = Reader {
        names,
        depth: 0,
        sources,
    };
    // A font made from values known only as the page runs is loaded by the
    // page then (`Command.Font`), as every font is in a window.
    let mut fonts: Vec<HeadFont> = Vec::new();
    for (arguments, span) in &finder.fonts {
        if let Some(font) = reader.font(arguments, *span)
            && !fonts.contains(&font)
        {
            fonts.push(font);
        }
    }
    let mut heads: Vec<(PageHead, Span)> = Vec::new();
    // `app = App(...)` with routes attached to it is an item of its own. Its
    // pages are rendered when built, which works out any head; this one is
    // for `404.html`, and is left as it was when it cannot be read here.
    for item in &items {
        if let Item::App(app) = item
            && let Some(head) = head_argument(&app.callee, &app.arguments)
            && let Ok(Value::Head(read)) = reader.value(head)
        {
            heads.push((read, head.span));
        }
    }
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
        return Ok(PageHead {
            fonts,
            ..first.clone()
        });
    }
    Ok(PageHead {
        fonts,
        ..PageHead::default()
    })
}

/// Finds the `head` argument of every `Page(...)` call, and the arguments
/// of every `Font(...)`.
struct Finder {
    found: Vec<Expression>,
    fonts: Vec<(Vec<Argument>, Span)>,
}

/// The `head` given to `Page(...)` or `App(...)`.
fn head_argument<'a>(callee: &Expression, arguments: &'a [Argument]) -> Option<&'a Expression> {
    // `Page(state, view, update, run, head)`;
    // `App(state, view, update, run, opened, routes, head)`.
    let position = match &callee.kind {
        ExpressionKind::Name(name) if name == "browser.Page" => 4,
        ExpressionKind::Name(name) if name == "ui.App" => 6,
        _ => return None,
    };
    let named = arguments.iter().find(|argument| {
        argument
            .name
            .as_ref()
            .is_some_and(|name| name.name == "head")
    });
    let positional = arguments
        .iter()
        .filter(|argument| argument.name.is_none())
        .nth(position);
    named.or(positional).map(|argument| &argument.value)
}

impl Visitor for Finder {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Call { callee, arguments } = &expression.kind
            && let Some(head) = head_argument(callee, arguments)
        {
            self.found.push(head.clone());
        }
        if let ExpressionKind::Call { callee, arguments } = &expression.kind
            && matches!(&callee.kind, ExpressionKind::Name(name) if name == "ui.Font")
        {
            self.fonts.push((arguments.clone(), expression.span));
        }
        visit::walk_expression(self, expression);
    }
}

#[derive(Clone, Debug)]
enum Value {
    Text(String),
    Number(i64),
    Truth(bool),
    /// A file read by `asset`: its extension and its bytes.
    File(String, Vec<u8>),
    List(Vec<Value>),
    Pair(Box<Value>, Box<Value>),
    Head(PageHead),
    Tag(HeadTag),
}

struct Reader<'a> {
    /// The entry script's top-level bindings.
    names: HashMap<&'a str, &'a Expression>,
    depth: usize,
    sources: &'a SourceMap,
}

fn not_known(span: Span) -> Diagnostic {
    Diagnostic::error(
        "a page's head is written into index.html when the page is built",
        span,
    )
    .with_label("not known until the page runs")
    .with_help(
        "write the head with strings, lists and the head functions of `browser` \
             (`meta`, `stylesheet`, `script`, ...), a file as \
             `asset(\"icon.png\").to_base64()`, or a top-level name bound to them; \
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
            ExpressionKind::Integer(value) => Ok(Value::Number(*value)),
            ExpressionKind::Bool(value) => Ok(Value::Truth(*value)),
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
                // `asset("icon.png").to_base64()`
                if let ExpressionKind::Field { object, field } = &callee.kind
                    && field.name == "to_base64"
                    && arguments.is_empty()
                {
                    return match self.value(object)? {
                        Value::File(_, bytes) => Ok(Value::Text(base64(&bytes))),
                        _ => Err(not_known(span)),
                    };
                }
                let ExpressionKind::Name(function) = &callee.kind else {
                    return Err(not_known(span));
                };
                if function == "graphics.asset" {
                    return self.asset(arguments, span);
                }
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
                            offline: None,
                            title: text(0)?,
                            language: text(1)?,
                            tags,
                            fonts: Vec::new(),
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

    /// `asset("icon.png")`: the file, read now. One that cannot be read is
    /// reported where the program is checked (see [`crate::assets`]).
    fn asset(&mut self, arguments: &[Argument], span: Span) -> Result<Value, Diagnostic> {
        let [argument] = arguments else {
            return Err(not_known(span));
        };
        let literal = self.text(&argument.value)?;
        let path = crate::assets::resolve(&self.sources.file(span.start).name, &literal);
        let bytes = std::fs::read(&path).map_err(|_| not_known(span))?;
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        Ok(Value::File(extension, bytes))
    }

    /// `Font(family, source, weight, italic)`, when its values are known.
    fn font(&mut self, arguments: &[Argument], span: Span) -> Option<HeadFont> {
        let parameters = [
            ("family", false),
            ("source", false),
            ("weight", true),
            ("italic", true),
        ];
        let given = self.bind(&parameters, arguments, span).ok()?;
        let mut given = given.into_iter();
        let (Some(Value::Text(family)), Some(Value::File(extension, bytes))) =
            (given.next()?, given.next()?)
        else {
            return None;
        };
        let weight = match given.next()? {
            None => 400,
            Some(Value::Number(weight)) => weight,
            Some(_) => return None,
        };
        let italic = match given.next()? {
            None => false,
            Some(Value::Truth(italic)) => italic,
            Some(_) => return None,
        };
        matches!(extension.as_str(), "ttf" | "otf" | "woff" | "woff2").then_some(HeadFont {
            family,
            weight,
            italic,
            extension,
            bytes,
        })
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

/// The scripts written out in a page, each as a content security policy names
/// it: `'sha256-...'`. Those loaded from a file (`src`) and data (`type` other
/// than a module) are not among them.
pub fn script_hashes(html: &str) -> Vec<String> {
    use sha2::{Digest, Sha256};
    let mut hashes = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        rest = &rest[start + "<script".len()..];
        let Some((attributes, after)) = rest.split_once('>') else {
            break;
        };
        let Some((code, after)) = after.split_once("</script>") else {
            break;
        };
        if attributes.is_empty() || attributes == " type=\"module\"" {
            hashes.push(format!(
                "'sha256-{}'",
                base64(&Sha256::digest(code.as_bytes()))
            ));
        }
        rest = after;
    }
    hashes
}

/// Bytes in base64, as `Bytes.to_base64()` writes them.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let bits = group
            .iter()
            .fold(0u32, |bits, byte| bits << 8 | u32::from(*byte))
            << (8 * (3 - group.len()));
        for place in 0..4 {
            if place <= group.len() {
                text.push(DIGITS[(bits >> (18 - 6 * place)) as usize & 63] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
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

#[cfg(test)]
mod tests {
    use super::{base64, css_string};

    #[test]
    fn base64_pads_the_last_group() {
        for (bytes, text) in [("", ""), ("M", "TQ=="), ("Ma", "TWE="), ("Man", "TWFu")] {
            assert_eq!(base64(bytes.as_bytes()), text);
        }
        assert_eq!(base64(&[0xff, 0xfe, 0xfd, 0xfb]), "//79+w==");
    }

    #[test]
    fn a_css_string_stays_a_string() {
        assert_eq!(css_string("Fira Code"), "\"Fira Code\"");
        assert_eq!(css_string("a\"</style>"), "\"a\\22 \\3c /style\\3e \"");
    }
}
