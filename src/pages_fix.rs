//! `dst fix` for pages written before elements took named attributes and a
//! block of children (spec item 159).
//!
//! `div([classes("card"), on_click(Msg.Open)], [h2([], [text(post.title)])])`
//! becomes
//!
//! ```text
//! div(classes = "card", on_click = Msg.Open) {
//!     h2 { post.title }
//! }
//! ```
//!
//! The file is read as written, each call of an element of the `browser`
//! module with its old positional lists is rewritten, and the file is
//! printed again by the formatter, which keeps its comments. An attribute
//! the element takes by name becomes a named argument (`aria` and `data`
//! become maps); any other goes in `attributes = [...]`. A list of
//! children written as a list literal becomes a block, its `text(x)` items
//! plain `x`; children given any other way stay `children = ...`.

use crate::stable::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::parser;
use crate::source::Span;
use crate::syntax::*;

/// The named parameters of each element function of the browser module.
fn elements() -> &'static HashMap<String, Vec<String>> {
    static ELEMENTS: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    ELEMENTS.get_or_init(|| {
        let source = crate::modules::library_module("browser").unwrap_or_default();
        let (program, _) = parser::parse_as_written(source);
        let mut found = HashMap::default();
        for item in &program.items {
            let Item::Function(function) = item else {
                continue;
            };
            let names: Vec<String> = function
                .parameters
                .iter()
                .filter_map(|parameter| match parameter {
                    Parameter::Named { name, .. } => Some(name.name.clone()),
                    Parameter::SelfParameter(_) => None,
                })
                .collect();
            if names.iter().any(|name| name == "attributes")
                && function
                    .return_type
                    .as_ref()
                    .is_some_and(|ty| crate::tree::type_text(ty).starts_with("Html"))
            {
                found.insert(function.name.name.clone(), names);
            }
        }
        found
    })
}

/// The names of the browser module's element functions.
pub fn element_names() -> HashSet<String> {
    elements().keys().cloned().collect()
}

/// The text with every old-style element call rewritten, and how many were.
/// `None` when the file has none (or does not parse).
pub fn migrate(text: &str) -> Option<(String, usize)> {
    let (mut program, rewriter, before) = rewritten(text)?;
    // The attribute helpers and `text` the rewrite took out are no longer
    // imported when nothing else uses them (a name used nowhere before
    // stays, as it was).
    let mut used = Used(HashSet::default());
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut used, item);
    }
    program.items.retain_mut(|item| {
        let Item::Import(import) = item else {
            return true;
        };
        if import.path.len() != 1 || import.path[0].name != "browser" || import.names.is_empty() {
            return true;
        }
        import.names.retain(|name| {
            let bound = name.bound().0;
            !before.0.contains(bound) || used.0.contains(bound)
        });
        !import.names.is_empty()
    });
    let formatted = crate::format::format_program(&program, text);
    Some((formatted, rewriter.count))
}

/// Where the first element call written the old way is in `text`, if any:
/// the checker points there, with `dst fix`, rather than at the argument
/// types that no longer fit.
pub fn first_old_call(text: &str) -> Option<Span> {
    let (_, rewriter, _) = rewritten(text)?;
    rewriter.found.into_iter().min_by_key(|span| span.start)
}

/// The file read as written with its old element calls rewritten, the
/// rewriter (what it found), and the names the file used before.
fn rewritten(text: &str) -> Option<(Program, Rewriter, Used)> {
    if !text.contains("browser") {
        return None;
    }
    let (mut program, diagnostics) = parser::parse_as_written(text);
    if !diagnostics.is_empty() {
        return None;
    }
    let mut names: HashMap<String, String> = HashMap::default();
    let mut qualified = false;
    for item in &program.items {
        if let Item::Import(import) = item
            && import.path.len() == 1
            && import.path[0].name == "browser"
        {
            if import.names.is_empty() {
                qualified = true;
            }
            for name in &import.names {
                names.insert(name.bound().0.to_string(), name.name.clone());
            }
        }
    }
    if names.is_empty() && !qualified {
        return None;
    }
    let mut rewriter = Rewriter {
        names,
        qualified,
        count: 0,
        found: Vec::new(),
    };
    let mut before = Used(HashSet::default());
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut before, item);
    }
    for item in &mut program.items {
        crate::web::visit::walk_item(&mut rewriter, item);
    }
    if rewriter.count == 0 {
        return None;
    }
    Some((program, rewriter, before))
}

struct Rewriter {
    /// Local name -> the browser module's name, for `from browser import`.
    names: HashMap<String, String>,
    /// Whether `import browser` makes `browser.div` available.
    qualified: bool,
    count: usize,
    /// Where each rewritten call was.
    found: Vec<Span>,
}

/// The names a file uses.
struct Used(HashSet<String>);

impl crate::web::visit::Visitor for Used {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Name(name) = &expression.kind {
            self.0.insert(name.clone());
        }
        crate::web::visit::walk_expression(self, expression);
    }
}

impl Rewriter {
    /// The browser function a callee names.
    fn browser_name(&self, callee: &Expression) -> Option<String> {
        match &callee.kind {
            ExpressionKind::Name(name) => self.names.get(name).cloned(),
            ExpressionKind::Field { object, field }
                if self.qualified
                    && matches!(&object.kind, ExpressionKind::Name(module) if module == "browser") =>
            {
                Some(field.name.clone())
            }
            _ => None,
        }
    }

    /// An attribute call in an old attribute list: its browser name and
    /// arguments.
    fn attribute<'a>(&self, expression: &'a Expression) -> Option<(String, &'a [Argument])> {
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return None;
        };
        Some((self.browser_name(callee)?, arguments.as_slice()))
    }

    /// Whether `expression` is `text(x)` of the browser module: its `x`.
    fn text_of(&self, expression: &Expression) -> Option<Expression> {
        let (name, arguments) = self.attribute(expression)?;
        match (name.as_str(), arguments) {
            ("text", [argument]) if argument.name.is_none() => Some(argument.value.clone()),
            _ => None,
        }
    }

    fn rewrite(&mut self, expression: &mut Expression) {
        let ExpressionKind::Call { callee, arguments } = &mut expression.kind else {
            return;
        };
        let Some(name) = self.browser_name(callee) else {
            return;
        };
        if arguments.iter().any(|argument| argument.name.is_some()) {
            return;
        }
        let Some(parameters) = elements().get(&name) else {
            return;
        };
        let accepts: HashSet<&str> = parameters.iter().map(String::as_str).collect();
        let old: Vec<Expression> = arguments
            .iter()
            .map(|argument| argument.value.clone())
            .collect();
        // The old positional forms: what comes before the attributes, the
        // attributes, the children (or the markup).
        let (leading, attributes, rest): (Vec<Expression>, Expression, Option<Expression>) =
            match (name.as_str(), old.as_slice()) {
                ("link_to", [to, children]) => (
                    vec![to.clone()],
                    empty_list(to.span),
                    Some(children.clone()),
                ),
                ("element", [tag, attributes, children]) => (
                    vec![tag.clone()],
                    attributes.clone(),
                    Some(children.clone()),
                ),
                ("element", [tag, attributes]) => (vec![tag.clone()], attributes.clone(), None),
                ("unsafe_html", [_, attributes, _]) => (Vec::new(), attributes.clone(), None),
                // `unsafe_html(markup)`, as written since spec item 159.
                ("unsafe_html", [_]) => return,
                (_, [attributes, children]) if accepts.contains("children") => {
                    (Vec::new(), attributes.clone(), Some(children.clone()))
                }
                (_, [attributes]) if !accepts.contains("children") => {
                    (Vec::new(), attributes.clone(), None)
                }
                _ => return,
            };
        let mut new: Vec<Argument> = leading
            .into_iter()
            .map(|value| Argument { name: None, value })
            .collect();
        if name == "unsafe_html"
            && let [tag, _, markup] = old.as_slice()
        {
            new = vec![Argument {
                name: None,
                value: markup.clone(),
            }];
            if !matches!(&tag.kind, ExpressionKind::String(parts) if string_is(parts, "div")) {
                new.push(named("tag", tag.clone(), tag.span));
            }
        }
        new.extend(self.named_attributes(&attributes, &accepts));
        if name != "unsafe_html"
            && let Some(children) = rest
        {
            match &children.kind {
                ExpressionKind::List(items) if items.is_empty() => {}
                ExpressionKind::List(items) => {
                    let statements = items
                        .iter()
                        .map(|item| {
                            Statement::Expression(
                                self.text_of(item).unwrap_or_else(|| item.clone()),
                            )
                        })
                        .collect();
                    new.push(Argument {
                        name: Some(Identifier {
                            name: crate::items::BLOCK_ARGUMENT.to_string(),
                            span: children.span,
                        }),
                        value: Expression {
                            kind: ExpressionKind::Block(Block {
                                statements,
                                span: children.span,
                            }),
                            span: children.span,
                        },
                    });
                }
                _ => new.push(named("children", children.clone(), children.span)),
            }
        }
        *arguments = new;
        self.count += 1;
        self.found.push(expression.span);
    }

    /// The old attribute list as named arguments.
    fn named_attributes(&self, attributes: &Expression, accepts: &HashSet<&str>) -> Vec<Argument> {
        let ExpressionKind::List(items) = &attributes.kind else {
            return vec![named("attributes", attributes.clone(), attributes.span)];
        };
        let mut given: Vec<Argument> = Vec::new();
        let mut taken: HashSet<String> = HashSet::default();
        let mut maps: Vec<(String, Vec<Expression>, Span)> = Vec::new();
        let mut others: Vec<Expression> = Vec::new();
        for item in items {
            let Some((name, arguments)) = self.attribute(item) else {
                others.push(item.clone());
                continue;
            };
            let positional: Vec<&Expression> = arguments
                .iter()
                .filter(|argument| argument.name.is_none())
                .map(|argument| &argument.value)
                .collect();
            match (name.as_str(), positional.as_slice()) {
                ("aria" | "data", [key, value]) if accepts.contains(name.as_str()) => {
                    let pair = Expression {
                        kind: ExpressionKind::Binary {
                            operator: BinaryOperator::Pair,
                            left: Box::new((*key).clone()),
                            right: Box::new((*value).clone()),
                        },
                        span: item.span,
                    };
                    match maps.iter_mut().find(|(map, ..)| *map == name) {
                        Some((_, pairs, _)) => pairs.push(pair),
                        None => maps.push((name.clone(), vec![pair], item.span)),
                    }
                }
                ("on_submit_form", [message]) if accepts.contains("on_submit_form") => {
                    given.push(named("on_submit_form", (*message).clone(), item.span));
                    taken.insert(name.clone());
                    if let Some(invalid) = arguments.iter().find(|argument| {
                        argument.name.as_ref().is_some_and(|n| n.name == "invalid")
                    }) {
                        given.push(named(
                            "on_invalid",
                            invalid.value.clone(),
                            invalid.value.span,
                        ));
                    }
                }
                (_, [value])
                    if arguments.len() == 1
                        && accepts.contains(name.as_str())
                        && !matches!(name.as_str(), "attributes" | "children")
                        && !taken.contains(&name) =>
                {
                    taken.insert(name.clone());
                    given.push(named(&name, (*value).clone(), item.span));
                }
                _ => others.push(item.clone()),
            }
        }
        for (name, pairs, span) in maps {
            let map = Expression {
                kind: ExpressionKind::Call {
                    callee: Box::new(Expression {
                        kind: ExpressionKind::Name("Map".to_string()),
                        span,
                    }),
                    arguments: pairs
                        .into_iter()
                        .map(|value| Argument { name: None, value })
                        .collect(),
                },
                span,
            };
            given.push(named(&name, map, span));
        }
        if !others.is_empty() {
            given.push(named(
                "attributes",
                Expression {
                    kind: ExpressionKind::List(others),
                    span: attributes.span,
                },
                attributes.span,
            ));
        }
        given
    }
}

fn string_is(parts: &[StringPart], wanted: &str) -> bool {
    matches!(parts, [StringPart::Text(text)] if text == wanted)
}

fn empty_list(span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::List(Vec::new()),
        span,
    }
}

fn named(name: &str, value: Expression, span: Span) -> Argument {
    Argument {
        name: Some(Identifier {
            name: name.to_string(),
            span,
        }),
        value,
    }
}

impl crate::web::visit::Visitor for Rewriter {
    fn expression(&mut self, expression: &mut Expression) {
        crate::web::visit::walk_expression(self, expression);
        self.rewrite(expression);
    }
}
