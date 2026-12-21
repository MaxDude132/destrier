//! Forms read into a class in the browser: `on_submit_form(Msg.Saved)` of
//! the `browser` module, where `Saved { login: Login }` (or a function
//! taking one `Login`) names the class the form's fields fill.
//!
//! The class is known here, before checking, from the message's variant or
//! function, so each call gets a reading function written for its class,
//! which reads the field texts the page's script sends into the class's
//! JSON and parses it, as a server's `Form<T>` does:
//!
//! ```text
//! fun form#read1(fields: String) -> Login ! browser.FormInvalid {
//!     browser.form_read(json.parse<Login>(browser.form_json(fields, "name:string,age:number")))
//! }
//! ```
//!
//! and the call becomes `browser.form_event(Msg.Saved, form#read1, ...)`.

use super::visit::{self, Visitor};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::SourceMap;
use crate::source::{SourceFile, Span};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::tree::type_text;
use std::fmt::Write;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<forms>";

const CALLED: &str = "browser.on_submit_form";

/// Rewrites each `on_submit_form(...)` call of the program.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let mut classes: HashMap<String, Class> = HashMap::default();
    let mut functions: HashMap<String, Function> = HashMap::default();
    // Enums whose variants carry nothing: a form gives them as text.
    let mut plain_enums: Vec<String> = Vec::new();
    for item in &program.items {
        match item {
            Item::Class(class) => {
                classes.insert(class.name.name.clone(), class.clone());
            }
            Item::Function(function) => {
                functions.insert(function.name.name.clone(), function.clone());
            }
            _ => {}
        }
    }
    for item in &program.items {
        if let Item::Enum(declaration) = item {
            let plain = declaration.variants.iter().all(|variant| {
                classes
                    .get(&format!("{}.{}", declaration.name.name, variant.name))
                    .is_some_and(|class| class.fields.is_empty())
            });
            if plain && declaration.type_parameters.is_empty() {
                plain_enums.push(declaration.name.name.clone());
            }
        }
    }
    let mut rewriter = Rewriter {
        classes,
        functions,
        plain_enums,
        readers: HashMap::default(),
        names: HashMap::default(),
        source: String::new(),
        count: 0,
        diagnostics: Vec::new(),
    };
    for item in &mut program.items {
        visit::walk_item(&mut rewriter, item);
    }
    let mut diagnostics = std::mem::take(&mut rewriter.diagnostics);
    if !diagnostics.is_empty() || rewriter.source.is_empty() {
        return diagnostics;
    }
    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_program_at(&rewriter.source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, rewriter.source.clone()).at(base));
    if !errors.is_empty() {
        diagnostics.extend(errors);
        return diagnostics;
    }
    let mut names: HashMap<String, String> = rewriter
        .readers
        .values()
        .map(|full| (placeholder(full), full.clone()))
        .collect();
    names.extend(rewriter.names.clone());
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    program.items.extend(generated.items);
    diagnostics
}

/// How a reading function is named in the generated text, before it is
/// renamed to its full name (which the parser would not take).
fn placeholder(full: &str) -> String {
    full.replace('#', "Reader")
}

struct Rewriter {
    classes: HashMap<String, Class>,
    functions: HashMap<String, Function>,
    plain_enums: Vec<String>,
    /// Reading function by class.
    readers: HashMap<String, String>,
    /// Placeholder -> full name, for the generated text.
    names: HashMap<String, String>,
    source: String,
    count: usize,
    diagnostics: Vec<Diagnostic>,
}

impl Rewriter {
    /// The class a message maker takes: a variant with one field, or a
    /// function with one parameter, whose type is a class.
    fn class_of(&mut self, maker: &Expression) -> Option<String> {
        let help = "give a message variant holding the form's class, `Msg.Saved` for \
                    `Saved { login: Login }`, or a function taking one: `fun saved(login: Login) -> Msg`";
        let name = match &maker.kind {
            ExpressionKind::Name(name) => name.clone(),
            ExpressionKind::Field { object, field } => match &object.kind {
                ExpressionKind::Name(owner) => format!("{owner}.{}", field.name),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let taken: Option<TypeExpression> = if let Some(variant) = self.classes.get(&name) {
            match variant.fields.as_slice() {
                [field] => Some(field.type_expression.clone()),
                _ => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "the form's message takes the form's class only",
                            maker.span,
                        )
                        .with_label(format!("{} values", variant.fields.len()))
                        .with_help(help),
                    );
                    return None;
                }
            }
        } else if let Some(function) = self.functions.get(&name) {
            let named: Vec<&TypeExpression> = function
                .parameters
                .iter()
                .filter_map(|parameter| match parameter {
                    Parameter::Named {
                        type_expression, ..
                    } => Some(type_expression),
                    Parameter::SelfParameter(_) => None,
                })
                .collect();
            match named.as_slice() {
                [only] => Some((*only).clone()),
                _ => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "the form's message takes the form's class only",
                            maker.span,
                        )
                        .with_label(format!("{} values", named.len()))
                        .with_help(help),
                    );
                    return None;
                }
            }
        } else {
            None
        };
        let Some(taken) = taken else {
            self.diagnostics.push(
                Diagnostic::error("`on_submit_form` reads the form into a class", maker.span)
                    .with_label("the class is not known from this")
                    .with_help(help),
            );
            return None;
        };
        let class = type_text(&taken);
        if !self.classes.contains_key(&class) {
            self.diagnostics.push(
                Diagnostic::error("a form is read into a class", taken.span)
                    .with_label("not a class")
                    .with_help("declare a class with a field for each named input of the form"),
            );
            return None;
        }
        Some(class)
    }

    /// The fields of a class as `name:kind`, `?` after the kind when the
    /// field may be left empty (optional or with a default).
    fn kinds(&mut self, class: &str, span: Span) -> Option<String> {
        let declaration = self.classes.get(class)?.clone();
        let mut kinds = Vec::new();
        for field in declaration
            .fields
            .iter()
            .filter(|field| !field.name.name.contains('#'))
        {
            let (inner, optional) = match &field.type_expression.kind {
                TypeKind::Optional(inner) => (type_text(inner), true),
                _ => (type_text(&field.type_expression), false),
            };
            let text_like = |name: &str| {
                matches!(name, "String" | "time.Date" | "time.Instant")
                    || self.plain_enums.iter().any(|plain| plain == name)
            };
            let element = inner
                .strip_prefix("List<")
                .and_then(|rest| rest.strip_suffix('>'));
            let kind = match (inner.as_str(), element) {
                (name, _) if text_like(name) => "string",
                ("Int" | "Float", _) => "number",
                ("Bool", _) => "bool",
                (_, Some(element)) if text_like(element) => "strings",
                (_, Some("Int" | "Float")) => "numbers",
                (_, Some("Bool")) => "bools",
                _ => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            format!("a form cannot fill the field `{}`", field.name.name),
                            field.type_expression.span,
                        )
                        .with_label("not a form value")
                        .with_related(span, "read as a form here")
                        .with_help(
                            "a form in the page gives texts, numbers, true or false, dates, \
                             enums without fields, and lists of them",
                        ),
                    );
                    return None;
                }
            };
            let empty = if optional || field.default.is_some() {
                "?"
            } else {
                ""
            };
            kinds.push(format!("{}:{kind}{empty}", field.name.name));
        }
        Some(kinds.join(","))
    }

    /// The reading function for a class; written once per class.
    fn reader(&mut self, class: &str, span: Span) -> Option<String> {
        if let Some(found) = self.readers.get(class) {
            return Some(found.clone());
        }
        let kinds = self.kinds(class, span)?;
        self.count += 1;
        let full = format!("form#read{}", self.count);
        let index = self.count;
        let class_name = format!("FormClass{index}");
        self.names.insert(class_name.clone(), class.to_string());
        for (short, full_name) in [
            ("FormParse", "json.parse"),
            ("FormRead", "browser.form_read"),
            ("FormJson", "browser.form_json"),
            ("FormInvalid", "browser.FormInvalid"),
        ] {
            self.names.insert(short.to_string(), full_name.to_string());
        }
        let _ = write!(
            self.source,
            "fun {}(fields: String) -> ({class_name} ! FormInvalid) {{\n    \
             FormRead(FormParse<{class_name}>(FormJson(fields, \"{kinds}\")))\n}}\n\n",
            placeholder(&full),
        );
        self.readers.insert(class.to_string(), full.clone());
        Some(full)
    }
}

impl Visitor for Rewriter {
    fn expression(&mut self, expression: &mut Expression) {
        named_form_message(expression);
        visit::walk_expression(self, expression);
        let span = expression.span;
        let ExpressionKind::Call { callee, arguments } = &mut expression.kind else {
            return;
        };
        let ExpressionKind::Name(called) = &callee.kind else {
            return;
        };
        if called != CALLED {
            return;
        }
        let Some(first) = arguments.first() else {
            return;
        };
        if first.name.is_some() {
            self.diagnostics.push(
                Diagnostic::error("`on_submit_form` takes the message first", first.value.span)
                    .with_label("given by name")
                    .with_help("write `on_submit_form(Msg.Saved, invalid = Msg.Invalid)`"),
            );
            return;
        }
        let Some(class) = self.class_of(&first.value) else {
            return;
        };
        let Some(reader) = self.reader(&class, span) else {
            return;
        };
        // The reader goes second, by name, so `invalid` keeps its place.
        let at = callee.span;
        callee.kind = ExpressionKind::Name("browser.form_event".to_string());
        arguments.insert(
            1,
            Argument {
                name: Some(Identifier {
                    name: "read".to_string(),
                    span: at,
                }),
                value: Expression {
                    kind: ExpressionKind::Name(reader),
                    span: at,
                },
            },
        );
    }
}

/// `form(on_submit_form = Msg.Saved, on_invalid = Msg.Invalid)`: the
/// attribute the element takes is `on_submit_form(Msg.Saved, invalid =
/// Msg.Invalid)`, which the rewriter then reads like any other.
fn named_form_message(expression: &mut Expression) {
    let ExpressionKind::Call { callee, arguments } = &mut expression.kind else {
        return;
    };
    if !matches!(&callee.kind, ExpressionKind::Name(name) if name == "browser.form") {
        return;
    }
    let named = |arguments: &Vec<Argument>, wanted: &str| {
        arguments.iter().position(|argument| {
            argument
                .name
                .as_ref()
                .is_some_and(|name| name.name == wanted)
        })
    };
    let Some(at) = named(arguments, "on_submit_form") else {
        return;
    };
    let invalid = named(arguments, "on_invalid").map(|index| arguments.remove(index));
    let at = named(arguments, "on_submit_form").unwrap_or(at);
    let message = std::mem::replace(
        &mut arguments[at].value,
        Expression {
            kind: ExpressionKind::Unit,
            span: Span::new(0, 0),
        },
    );
    let span = message.span;
    // The call stands where `on_submit_form` is written, which diagnostics
    // about the form point at.
    let written = arguments[at].name.as_ref().map_or(span, |name| name.span);
    let mut values = vec![Argument {
        name: None,
        value: message,
    }];
    if let Some(mut invalid) = invalid {
        if let Some(name) = &mut invalid.name {
            name.name = "invalid".to_string();
        }
        values.push(invalid);
    }
    arguments[at].value = Expression {
        kind: ExpressionKind::Call {
            callee: Box::new(Expression {
                kind: ExpressionKind::Name(CALLED.to_string()),
                span: crate::items::written_span(span),
            }),
            arguments: values,
        },
        span: written,
    };
}
