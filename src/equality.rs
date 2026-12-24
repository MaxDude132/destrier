//! `==` on two values of an enum without an `equals` method.
//!
//! The type checker accepts such a comparison when every field of every
//! variant compares with `==`, and records the enum (and the enums its
//! fields compare). For each, this module writes the method
//! `fun equals(other: E) -> Bool`, which matches the variant and compares
//! the fields, adds it to the enum, and checks the program again: the
//! comparison then calls it as it calls a written `equals`.

use crate::checker::{self, Checked};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::types::Types;
use std::fmt::Write;

/// Where the generated methods are shown to come from.
pub const GENERATED_FILE: &str = "<equality>";

/// Checks the program, adding the `equals` methods its enum comparisons
/// need first.
pub fn check_with(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::items::check_with(program, sources, known);
    if !diagnostics.is_empty() || checked.equality_requests.is_empty() {
        return (checked, diagnostics);
    }
    let mut source = String::new();
    let mut names = HashMap::default();
    let mut methods = Vec::new();
    for &enumeration in &checked.equality_requests {
        let placeholder = format!("Name{}", names.len());
        let full = checked.types.enums[enumeration].name.clone();
        source.push_str(&method_text(&checked.types, enumeration, &placeholder));
        methods.push((placeholder.clone(), full.clone()));
        names.insert(placeholder, full);
    }
    let base = sources.end() + 1;
    let (generated, errors) = parser::parse_generated_at(&source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, source.clone()).at(base));
    if !errors.is_empty() {
        return (checked, errors);
    }
    let mut items: Vec<Item> = generated
        .items
        .into_iter()
        .filter_map(|item| match item {
            Item::Function(mut function) => {
                let (_, full) = methods
                    .iter()
                    .find(|(placeholder, _)| function.name.name == format!("{placeholder}.equals"))
                    .expect("a generated method");
                function.name.name = format!("{full}.equals");
                Some(Item::Function(function))
            }
            _ => None,
        })
        .collect();
    crate::modules::rename_items(&mut items, names, HashMap::default());
    for item in &mut program.items {
        if let Item::Enum(enumeration) = item
            && methods
                .iter()
                .any(|(_, full)| *full == enumeration.name.name)
        {
            enumeration.methods.push(Identifier {
                name: "equals".to_string(),
                span: enumeration.name.span,
            });
        }
    }
    program.items.extend(items);
    crate::enums::resolve(program);
    checker::check_again(program, checked)
}

/// `enum E { fun equals(other: E) -> Bool { ... } }` for one enum, with
/// `placeholder` standing for its name.
fn method_text(types: &Types, enumeration: crate::types::EnumId, placeholder: &str) -> String {
    let info = &types.enums[enumeration];
    let variants = &info.variants;
    let mut arms = String::new();
    for &variant in variants {
        let class = &types.classes[variant];
        let short = class
            .name
            .strip_prefix(&format!("{}.", info.name))
            .unwrap_or(&class.name);
        if class.fields.is_empty() {
            let _ = writeln!(
                arms,
                "            {placeholder}.{short} => other is {placeholder}.{short}"
            );
            continue;
        }
        let bind = |side: &str| {
            class
                .fields
                .iter()
                .enumerate()
                .map(|(index, (field, _))| format!("{field}: {side}{index}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let compared = (0..class.fields.len())
            .map(|index| format!("left{index} == right{index}"))
            .collect::<Vec<_>>()
            .join(" && ");
        let otherwise = if variants.len() > 1 {
            "                _ => false\n"
        } else {
            ""
        };
        let _ = write!(
            arms,
            "            {placeholder}.{short} {{ {} }} => match other {{\n                {placeholder}.{short} {{ {} }} => {compared}\n{otherwise}            }}\n",
            bind("left"),
            bind("right"),
        );
    }
    format!(
        "enum {placeholder} {{\n    fun equals(other: {placeholder}) -> Bool {{\n        match self {{\n{arms}        }}\n    }}\n}}\n"
    )
}
