//! `Mood.variants()`: every variant of an enum, in the order they are
//! declared (spec-questions item 295).
//!
//! Before checking, each enum asked for its variants, all without fields,
//! gets the function it would be written by hand as:
//!
//! ```text
//! enum Mood {
//!     fun variants() -> List<Mood> { [Mood.Calm, Mood.Upbeat] }
//! }
//! ```
//!
//! An enum with a variant or a function of its own named `variants` keeps
//! it.

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::web::visit::{self, Visitor};
use std::fmt::Write;

/// Where the generated functions are shown to come from.
pub const GENERATED_FILE: &str = "<variants>";

const NAME: &str = "variants";

/// Writes the function of each enum whose variants the program lists.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let enums: HashMap<String, Enum> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Enum(enumeration)
                if !enumeration
                    .variants
                    .iter()
                    .chain(&enumeration.methods)
                    .any(|member| member.name == NAME) =>
            {
                Some((enumeration.name.name.clone(), enumeration.clone()))
            }
            _ => None,
        })
        .collect();
    let mut finder = Finder {
        enums: &enums,
        used: Vec::new(),
    };
    for item in &mut program.items {
        visit::walk_item(&mut finder, item);
    }
    let used = finder.used;
    if used.is_empty() {
        return Vec::new();
    }
    let holds_fields: HashMap<&str, &str> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Class(class) => {
                let field = class.fields.first()?;
                Some((class.name.name.as_str(), field.name.name.as_str()))
            }
            _ => None,
        })
        .collect();
    let mut diagnostics = Vec::new();
    let mut source = String::new();
    let mut names = HashMap::default();
    let mut written: HashSet<String> = HashSet::default();
    for (name, span) in used {
        let enumeration = &enums[&name];
        let shown = name.rsplit('.').next().unwrap_or(&name).to_string();
        let with_field = enumeration.variants.iter().find_map(|variant| {
            holds_fields
                .get(format!("{name}.{}", variant.name).as_str())
                .map(|field| (&variant.name, *field))
        });
        if let Some((variant, field)) = with_field {
            diagnostics.push(
                Diagnostic::error(format!("the variants of `{shown}` cannot be listed"), span)
                    .with_label(format!("`{shown}.{variant}` needs a value for `{field}`"))
                    .with_help("`variants()` is for enums whose variants all hold nothing"),
            );
            continue;
        }
        if !written.insert(name.clone()) {
            continue;
        }
        let placeholder = format!("Name{}", names.len());
        let list: Vec<String> = enumeration
            .variants
            .iter()
            .map(|variant| format!("{placeholder}.{}", variant.name))
            .collect();
        let _ = writeln!(
            source,
            "enum {placeholder} {{\n    fun {NAME}() -> List<{placeholder}> {{ [{}] }}\n}}",
            list.join(", ")
        );
        names.insert(placeholder, name);
    }
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    let base = sources.end() + 1;
    let (generated, errors) = parser::parse_generated_at(&source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, source).at(base));
    if !errors.is_empty() {
        return errors;
    }
    let mut items: Vec<Item> = generated
        .items
        .into_iter()
        .filter_map(|item| match item {
            Item::Function(mut function) => {
                let placeholder = function.name.name.split('.').next()?;
                function.name.name = format!("{}.{NAME}", names.get(placeholder)?);
                Some(Item::Function(function))
            }
            _ => None,
        })
        .collect();
    crate::modules::rename_items(&mut items, names, HashMap::default());
    for item in &mut program.items {
        if let Item::Enum(enumeration) = item
            && written.contains(&enumeration.name.name)
        {
            enumeration.methods.push(Identifier {
                name: NAME.to_string(),
                span: enumeration.name.span,
            });
        }
    }
    program.items.extend(items);
    crate::enums::resolve(program);
    Vec::new()
}

struct Finder<'a> {
    enums: &'a HashMap<String, Enum>,
    /// The enums listed, with where.
    used: Vec<(String, Span)>,
}

impl Visitor for Finder<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Field { object, field } = &expression.kind
            && field.name == NAME
            && let ExpressionKind::Name(name) = &object.kind
            && self.enums.contains_key(name)
        {
            self.used.push((name.clone(), expression.span));
        }
        visit::walk_expression(self, expression);
    }
}
