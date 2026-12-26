//! `Mood.variants()`: every variant of an enum, in the order they are
//! declared (spec-questions item 295), `mood.name()`: the name of one, and
//! `Mood.named(text)`: the variant of a name (item 400).
//!
//! Before checking, each enum asked for them, all of its variants without
//! fields, gets the functions it would be written by hand as:
//!
//! ```text
//! enum Mood {
//!     fun variants() -> List<Mood> { [Mood.Calm, Mood.VeryDark] }
//!     fun name() -> String {
//!         match self {
//!             Mood.Calm => "calm"
//!             Mood.VeryDark => "very-dark"
//!         }
//!     }
//!     fun named(text: String) -> Mood? { ... }
//! }
//! ```
//!
//! An enum with a variant or a function of its own of one of these names
//! keeps it. What `mood` is in `mood.name()` is not known yet, so a program
//! that calls some `name()` has it on every enum it fits.

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::tree::type_text;
use crate::web::visit::{self, Visitor};
use std::fmt::Write;

/// Where the generated functions are shown to come from.
pub const GENERATED_FILE: &str = "<variants>";

const VARIANTS: &str = "variants";
const NAME: &str = "name";
const NAMED: &str = "named";

/// `HarmonicMinor` as `name()` gives it, and as an argument of the command
/// line does: `harmonic-minor`.
pub fn shown_name(name: &str) -> String {
    let mut shown = String::new();
    for (index, character) in name.chars().enumerate() {
        if character.is_uppercase() && index > 0 {
            shown.push('-');
        }
        shown.extend(character.to_lowercase());
    }
    shown.replace('_', "-")
}

/// Writes the functions the program asks of its enums.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let enums: HashMap<String, Enum> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Enum(enumeration) => Some((enumeration.name.name.clone(), enumeration.clone())),
            _ => None,
        })
        .collect();
    let mut finder = Finder {
        enums: &enums,
        used: Vec::new(),
        names: false,
    };
    for item in &mut program.items {
        visit::walk_item(&mut finder, item);
    }
    let Finder {
        mut used, names, ..
    } = finder;
    if used.is_empty() && !names {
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
    let with_field = |enumeration: &Enum| {
        enumeration.variants.iter().find_map(|variant| {
            holds_fields
                .get(format!("{}.{}", enumeration.name.name, variant.name).as_str())
                .map(|field| (variant.name.clone(), *field))
        })
    };
    if names {
        for item in &program.items {
            if let Item::Enum(enumeration) = item
                && enumeration.type_parameters.is_empty()
                && !enumeration.variants.is_empty()
                && !has_own(enumeration, NAME)
                && with_field(enumeration).is_none()
            {
                used.push((enumeration.name.name.clone(), NAME, enumeration.name.span));
            }
        }
    }
    let mut diagnostics = Vec::new();
    let mut source = String::new();
    let mut names = HashMap::default();
    let mut written: HashSet<(String, &str)> = HashSet::default();
    for (name, member, span) in used {
        let enumeration = &enums[&name];
        let shown = name.rsplit('.').next().unwrap_or(&name).to_string();
        if let Some((variant, field)) = with_field(enumeration) {
            let (title, help) = match member {
                VARIANTS => (
                    format!("the variants of `{shown}` cannot be listed"),
                    "`variants()` is for enums whose variants all hold nothing",
                ),
                _ => (
                    format!("the variants of `{shown}` have no names to go by"),
                    "`name()` and `named(text)` are for enums whose variants all hold nothing",
                ),
            };
            diagnostics.push(
                Diagnostic::error(title, span)
                    .with_label(format!("`{shown}.{variant}` needs a value for `{field}`"))
                    .with_help(help),
            );
            continue;
        }
        if !written.insert((name.clone(), member)) {
            continue;
        }
        let placeholder = format!("Name{}", names.len());
        let variants = enumeration.variants.iter().map(|variant| &variant.name);
        let function = match member {
            VARIANTS => {
                let list: Vec<String> = variants
                    .map(|variant| format!("{placeholder}.{variant}"))
                    .collect();
                format!(
                    "fun {VARIANTS}() -> List<{placeholder}> {{ [{}] }}",
                    list.join(", ")
                )
            }
            NAME => {
                let arms: Vec<String> = variants
                    .map(|variant| {
                        format!("{placeholder}.{variant} => \"{}\"", shown_name(variant))
                    })
                    .collect();
                format!(
                    "fun {NAME}() -> String {{\n        match self {{\n            {}\n        }}\n    }}",
                    arms.join("\n            ")
                )
            }
            // The names an enum gives itself are the ones it is found by.
            _ if names_itself(program, &name) => {
                let tests: String = variants
                    .map(|variant| {
                        format!(
                            "        if {placeholder}.{variant}.{NAME}() == text {{\n            \
                             return {placeholder}.{variant}\n        }}\n"
                        )
                    })
                    .collect();
                format!(
                    "fun {NAMED}(text: String) -> {placeholder}? {{\n{tests}        none\n    }}"
                )
            }
            _ => {
                let tests: String = variants
                    .map(|variant| {
                        format!(
                            "        if plain == \"{}\" {{\n            \
                             return {placeholder}.{variant}\n        }}\n",
                            variant.to_lowercase().replace('_', "")
                        )
                    })
                    .collect();
                format!(
                    "fun {NAMED}(text: String) -> {placeholder}? {{\n        \
                     plain = text.lowercase().replace(\"-\", \"\").replace(\"_\", \"\")\n\
                     {tests}        none\n    }}"
                )
            }
        };
        let _ = writeln!(source, "enum {placeholder} {{\n    {function}\n}}");
        names.insert(placeholder, name);
    }
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    if written.is_empty() {
        return Vec::new();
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
                let (placeholder, member) = function.name.name.split_once('.')?;
                function.name.name = format!("{}.{member}", names.get(placeholder)?);
                Some(Item::Function(function))
            }
            _ => None,
        })
        .collect();
    crate::modules::rename_items(&mut items, names, HashMap::default());
    for item in &mut program.items {
        if let Item::Enum(enumeration) = item {
            for member in [VARIANTS, NAME, NAMED] {
                if written.contains(&(enumeration.name.name.clone(), member)) {
                    enumeration.methods.push(Identifier {
                        name: member.to_string(),
                        span: enumeration.name.span,
                    });
                }
            }
        }
    }
    program.items.extend(items);
    crate::enums::resolve(program);
    Vec::new()
}

/// Whether an enum has a variant or a function of its own of this name.
fn has_own(enumeration: &Enum, name: &str) -> bool {
    enumeration
        .variants
        .iter()
        .chain(&enumeration.methods)
        .any(|member| member.name == name)
}

/// Whether the program wrote the enum's `name() -> String`.
pub fn names_itself(program: &Program, enumeration: &str) -> bool {
    let method = format!("{enumeration}.{NAME}");
    program.items.iter().any(|item| {
        matches!(item, Item::Function(function)
            if function.name.name == method
                && function.parameters.iter().all(|parameter| match parameter {
                    Parameter::SelfParameter(_) => true,
                    Parameter::Named { name, .. } => name.name == "self",
                })
                && function.return_type.as_ref().is_some_and(|ty| type_text(ty) == "String"))
    })
}

struct Finder<'a> {
    enums: &'a HashMap<String, Enum>,
    /// The enums whose functions are named (`Mood.variants`), with where.
    used: Vec<(String, &'static str, Span)>,
    /// Whether some value is asked for its `name()`.
    names: bool,
}

impl Visitor for Finder<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        match &expression.kind {
            ExpressionKind::Field { object, field } => {
                if let ExpressionKind::Name(name) = &object.kind
                    && let Some(enumeration) = self.enums.get(name)
                    && let Some(member) = [VARIANTS, NAME, NAMED]
                        .into_iter()
                        .find(|member| *member == field.name)
                    && !has_own(enumeration, member)
                {
                    self.used.push((name.clone(), member, expression.span));
                }
            }
            ExpressionKind::Call { callee, arguments } if arguments.is_empty() => {
                if let ExpressionKind::Field { field, .. } = &callee.kind {
                    self.names |= field.name == NAME;
                }
            }
            _ => {}
        }
        visit::walk_expression(self, expression);
    }
}
