//! `parse_arguments<Options>(arguments())` of the `cli` module: a class
//! filled from the command line.
//!
//! The class is known here, before checking, so each class gets a reading
//! function written from its fields, which turns the arguments into the
//! class's JSON and parses it:
//!
//! ```text
//! fun cli#read1(arguments: List<String>) -> Options ! cli.ArgumentError {
//!     options = cli.argument_options(["key:string:o:", "tempo:int:o:"], ["C", "120"], ["The key.", ""])
//!     cli.arguments_read(json.parse<Options>(cli.arguments_json(arguments, options)!), options)
//! }
//! ```
//!
//! and the call becomes `cli#read1(arguments())`.

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::tree::type_text;
use crate::web::visit::{self, Visitor};
use std::fmt::Write;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<cli>";

const CALLED: &str = "cli.parse_arguments";

/// Rewrites each `parse_arguments<T>(...)` call of the program.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let mut classes: HashMap<String, Class> = HashMap::default();
    for item in &program.items {
        if let Item::Class(class) = item {
            classes.insert(class.name.name.clone(), class.clone());
        }
    }
    // Enums whose variants carry nothing: an argument names a variant.
    let mut plain_enums: HashMap<String, Vec<String>> = HashMap::default();
    for item in &program.items {
        if let Item::Enum(declaration) = item {
            let plain = declaration.variants.iter().all(|variant| {
                classes
                    .get(&format!("{}.{}", declaration.name.name, variant.name))
                    .is_some_and(|class| class.fields.is_empty())
            });
            if plain && declaration.type_parameters.is_empty() {
                plain_enums.insert(
                    declaration.name.name.clone(),
                    declaration
                        .variants
                        .iter()
                        .map(|variant| variant.name.clone())
                        .collect(),
                );
            }
        }
    }
    let mut rewriter = Rewriter {
        classes,
        plain_enums,
        sources,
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
    let Rewriter {
        readers,
        names: placeholders,
        source,
        ..
    } = rewriter;
    if !diagnostics.is_empty() || source.is_empty() {
        return diagnostics;
    }
    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_program_at(&source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, source).at(base));
    if !errors.is_empty() {
        diagnostics.extend(errors);
        return diagnostics;
    }
    let mut names: HashMap<String, String> = readers
        .values()
        .map(|full| (placeholder(full), full.clone()))
        .collect();
    names.extend(placeholders);
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    program.items.extend(generated.items);
    diagnostics
}

/// How a reading function is named in the generated text, before it is
/// renamed to its full name (which the parser would not take).
fn placeholder(full: &str) -> String {
    full.replace('#', "Reader")
}

struct Rewriter<'a> {
    classes: HashMap<String, Class>,
    /// Enum -> its variants' names.
    plain_enums: HashMap<String, Vec<String>>,
    sources: &'a SourceMap,
    /// Reading function by class.
    readers: HashMap<String, String>,
    /// Placeholder -> full name, for the generated text.
    names: HashMap<String, String>,
    source: String,
    count: usize,
    diagnostics: Vec<Diagnostic>,
}

/// `HarmonicMinor` as an argument gives it: `harmonic-minor`.
fn shown_variant(name: &str) -> String {
    let mut shown = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_uppercase() && index > 0 {
            shown.push('-');
        }
        shown.extend(character.to_lowercase());
    }
    shown.replace('_', "-")
}

/// Text as it is written inside a Destrier string literal.
fn literal(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('{', "\\{");
    format!("\"{escaped}\"")
}

impl Rewriter<'_> {
    /// The comment lines right above a field: what the help says of it.
    fn about(&self, field: &Field) -> String {
        let file = self.sources.file(field.name.span.start);
        let mut line = file.line_index(field.name.span.start);
        let mut lines = Vec::new();
        while line > 0 {
            line -= 1;
            let Some(comment) = file.line_text(line).trim().strip_prefix("//") else {
                break;
            };
            lines.push(comment.trim_start_matches('/').trim().to_string());
        }
        lines.reverse();
        lines.join(" ").trim().to_string()
    }

    /// The default of a field as the help shows it, when it is a plain
    /// number, text, `true`, `false` or an enum's variant.
    fn preset(&self, field: &Field, is_enum: bool) -> String {
        let Some(default) = &field.default else {
            return String::new();
        };
        let file = self.sources.file(default.span.start);
        let written = file.slice(default.span).trim();
        let inner = written
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or(written);
        let plain = !inner.is_empty()
            && inner.chars().all(|character| {
                character.is_alphanumeric() || matches!(character, '_' | '.' | '-' | ' ' | '/')
            });
        if !plain {
            return String::new();
        }
        if is_enum {
            return shown_variant(inner.rsplit('.').next().unwrap_or(inner));
        }
        inner.to_string()
    }

    /// The fields of a class as the three lists `cli.argument_options`
    /// takes.
    fn options(&mut self, class: &str, span: Span) -> Option<String> {
        let declaration = self.classes.get(class)?.clone();
        let mut kinds = Vec::new();
        let mut presets = Vec::new();
        let mut about = Vec::new();
        for field in declaration
            .fields
            .iter()
            .filter(|field| !field.name.name.contains('#'))
        {
            let (inner, optional) = match &field.type_expression.kind {
                TypeKind::Optional(inner) => (type_text(inner), true),
                _ => (type_text(&field.type_expression), false),
            };
            let element = inner
                .strip_prefix("List<")
                .and_then(|rest| rest.strip_suffix('>'));
            let kind_of = |name: &str| match name {
                "String" => Some(("string", String::new())),
                "Int" => Some(("int", String::new())),
                "Float" => Some(("float", String::new())),
                _ => self.plain_enums.get(name).map(|variants| {
                    let variants: Vec<String> = variants
                        .iter()
                        .map(|variant| format!("{variant}={}", shown_variant(variant)))
                        .collect();
                    ("enum", variants.join("|"))
                }),
            };
            let positional = field.name.name == "arguments";
            let found = match (inner.as_str(), element) {
                _ if positional => {
                    (inner == "List<String>" && !optional).then(|| ("string", String::new(), true))
                }
                ("Bool", _) => Some(("bool", String::new(), false)),
                (_, Some(element)) => {
                    kind_of(element).map(|(kind, variants)| (kind, variants, true))
                }
                (name, None) => kind_of(name).map(|(kind, variants)| (kind, variants, false)),
            };
            let Some((kind, variants, many)) = found else {
                let (label, help) = if positional {
                    (
                        "not `List<String>`",
                        "the field `arguments` takes the arguments that are not options: \
                         declare it as `arguments: List<String>`",
                    )
                } else {
                    (
                        "not an option's value",
                        "an option gives text, an `Int`, a `Float`, a `Bool`, an enum without \
                         fields, or a list of them (not of `Bool`)",
                    )
                };
                self.diagnostics.push(
                    Diagnostic::error(
                        format!("the arguments cannot fill the field `{}`", field.name.name),
                        field.type_expression.span,
                    )
                    .with_label(label)
                    .with_related(span, "read from the arguments here")
                    .with_help(help),
                );
                return None;
            };
            let may_be_left_out = optional || field.default.is_some();
            let flags = format!(
                "{}{}",
                if many { "m" } else { "" },
                if may_be_left_out { "o" } else { "" }
            );
            kinds.push(literal(&format!(
                "{}:{kind}:{flags}:{variants}",
                field.name.name
            )));
            // A flag's default goes without saying.
            let preset = if kind == "bool" {
                String::new()
            } else {
                self.preset(field, kind == "enum")
            };
            presets.push(literal(&preset));
            about.push(literal(&self.about(field)));
        }
        Some(format!(
            "[{}], [{}], [{}]",
            kinds.join(", "),
            presets.join(", "),
            about.join(", ")
        ))
    }

    /// The reading function for a class; written once per class.
    fn reader(&mut self, class: &str, class_span: Span, span: Span) -> Option<String> {
        if let Some(found) = self.readers.get(class) {
            return Some(found.clone());
        }
        match self.classes.get(class) {
            Some(declaration) if declaration.type_parameters.is_empty() => {}
            _ => {
                self.diagnostics.push(
                    Diagnostic::error("`parse_arguments` fills a class", class_span)
                        .with_label("not a class")
                        .with_help(
                            "declare a class with a field for each option: \
                             `class Options { tempo: Int = 120 }`",
                        ),
                );
                return None;
            }
        }
        let options = self.options(class, span)?;
        self.count += 1;
        let full = format!("cli#read{}", self.count);
        let class_name = format!("CliClass{}", self.count);
        self.names.insert(class_name.clone(), class.to_string());
        for (short, full_name) in [
            ("CliParse", "json.parse"),
            ("CliRead", "cli.arguments_read"),
            ("CliJson", "cli.arguments_json"),
            ("CliOptions", "cli.argument_options"),
            ("CliError", "cli.ArgumentError"),
        ] {
            self.names.insert(short.to_string(), full_name.to_string());
        }
        let _ = write!(
            self.source,
            "fun {}(arguments: List<String>) -> ({class_name} ! CliError) {{\n    \
             options = CliOptions({options})\n    \
             CliRead(CliParse<{class_name}>(CliJson(arguments, options)!), options)\n}}\n\n",
            placeholder(&full),
        );
        self.readers.insert(class.to_string(), full.clone());
        Some(full)
    }
}

impl Visitor for Rewriter<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        visit::walk_expression(self, expression);
        let span = expression.span;
        let help = "name the class to fill: `parse_arguments<Options>(arguments())`";
        let ExpressionKind::Call { callee, .. } = &mut expression.kind else {
            return;
        };
        let (class, class_span) = match &callee.kind {
            ExpressionKind::Name(called) if called == CALLED => {
                self.diagnostics.push(
                    Diagnostic::error("`parse_arguments` takes the class to fill", callee.span)
                        .with_label("no class given")
                        .with_help(help),
                );
                return;
            }
            ExpressionKind::TypeApplied { name, types } if name.name == CALLED => {
                let [only] = types.as_slice() else {
                    self.diagnostics.push(
                        Diagnostic::error("`parse_arguments` takes one class", name.span)
                            .with_label(format!("{} types given", types.len()))
                            .with_help(help),
                    );
                    return;
                };
                (type_text(only), only.span)
            }
            _ => return,
        };
        let Some(reader) = self.reader(&class, class_span, span) else {
            return;
        };
        callee.kind = ExpressionKind::Name(reader);
    }
}
