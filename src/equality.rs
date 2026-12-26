//! The `equals` and `compare` methods the compiler writes.
//!
//! In a class, a method declared without a body, `fun equals(other: Point)
//! -> Bool` or `fun compare(other: Point) -> Int`, gets one that goes
//! through the fields in the order they are declared. The parser asks for it
//! ([`write_body`]), so everything after it sees an ordinary method.
//!
//! An enum needs no declaration for `==`. The type checker accepts such a comparison when every field of every
//! variant compares with `==`, and records the enum (and the enums its
//! fields compare). For each, this module writes the method
//! `fun equals(other: E) -> Bool`, which matches the variant and compares
//! the fields, adds it to the enum, and checks the program again: the
//! comparison then calls it as it calls a written `equals`. An enum used
//! as a map key, or sorted, gets `compare` the same way.

use crate::checker::{self, Checked};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::types::{EnumId, Types};
use crate::web::visit::{self, Visitor};
use std::fmt::Write;

/// Where the generated methods are shown to come from.
pub const GENERATED_FILE: &str = "<equality>";

/// The built-in function ordering two values of one type, called by the
/// `compare` methods written here: a negative number when the first comes
/// first, zero when they are equal. No program can write its name.
pub const ORDER: &str = "order#compared";

/// The methods a class may declare without a body.
pub fn is_written(method: &str) -> bool {
    matches!(method, "equals" | "compare")
}

/// Writes the body of a method declared without one, from the fields of its
/// class. Errors in it are shown at the field they are about.
pub fn write_body(method: &mut Function, fields: &[Field]) -> Result<(), Diagnostic> {
    let [Parameter::Named { name, .. }] = method.parameters.as_slice() else {
        return Err(Diagnostic::error(
            format!("`{}` needs a body", method.name.name),
            method.name.span,
        )
        .with_label("only one parameter lets the compiler write it")
        .with_help(
            "without a body, `equals` and `compare` take the other object: \
             `fun equals(other: Point) -> Bool`",
        ));
    };
    let other = &name.name;
    // The text, and where each piece of it ends and what it is for.
    let mut text = "fun written() {\n".to_string();
    let mut pieces = vec![(text.len(), method.name.span)];
    let last = fields.len().saturating_sub(1);
    if method.name.name == "equals" {
        if fields.is_empty() {
            text.push_str("true\n");
        }
        for (index, Field { name, .. }) in fields.iter().enumerate() {
            let and = if index < last { " &&" } else { "" };
            let _ = writeln!(text, "self.{0} == {other}.{0}{and}", name.name);
            pieces.push((text.len(), name.span));
        }
    } else {
        if fields.is_empty() {
            text.push_str("0\n");
        }
        for (index, field) in fields.iter().enumerate() {
            let mine = format!("self.{}", field.name.name);
            let theirs = format!("{other}.{}", field.name.name);
            // The difference of two `Int`s, which maps know to keep in their
            // nodes (`leading_fields` in codegen/library.rs).
            let plain = matches!(
                &field.type_expression.kind,
                TypeKind::Named { name, arguments } if name.name == "Int" && arguments.is_empty()
            );
            let _ = match (plain, index == last) {
                (true, true) => writeln!(text, "{mine} - {theirs}"),
                (true, false) => {
                    writeln!(
                        text,
                        "if {mine} != {theirs} {{ {mine} - {theirs} }} else {{"
                    )
                }
                (false, true) => writeln!(text, "{ORDER}({mine}, {theirs})"),
                (false, false) => writeln!(
                    text,
                    "order#{index} = {ORDER}({mine}, {theirs})\n\
                     if order#{index} != 0 {{ order#{index} }} else {{"
                ),
            };
            pieces.push((text.len(), field.name.span));
        }
        for _ in 0..last {
            text.push_str("}\n");
        }
    }
    text.push_str("}\n");
    pieces.push((text.len(), method.name.span));
    let (generated, errors) = parser::parse_generated_at(&text, 0);
    debug_assert!(errors.is_empty(), "{errors:?} in {text}");
    if let Some(Item::Function(written)) = generated.items.into_iter().next() {
        method.body = written.body;
    }
    let mut placed = Placed {
        pieces,
        spans: HashMap::default(),
    };
    visit::walk_block(&mut placed, &mut method.body);
    method
        .parameters
        .insert(0, Parameter::SelfParameter(method.name.span));
    Ok(())
}

/// Gives each span of a written body one of its own, shown where the piece
/// of text it is in is for.
struct Placed {
    pieces: Vec<(usize, Span)>,
    spans: HashMap<Span, Span>,
}

impl Visitor for Placed {
    fn span(&mut self, span: &mut Span) {
        let source = self
            .pieces
            .iter()
            .find(|(end, _)| span.start < *end)
            .or(self.pieces.last())
            .map_or(*span, |(_, source)| *source);
        *span = *self
            .spans
            .entry(*span)
            .or_insert_with(|| crate::items::written_span(source));
    }
}

/// Checks the program, adding the `equals` methods its enum comparisons
/// need first, and the `compare` methods of the enums it puts in order.
pub fn check_with(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::items::check_with(program, sources, known);
    let requests: Vec<(EnumId, &str)> = checked
        .equality_requests
        .iter()
        .map(|&enumeration| (enumeration, "equals"))
        .chain(
            checked
                .order_requests
                .iter()
                .map(|&enumeration| (enumeration, "compare")),
        )
        .collect();
    if !diagnostics.is_empty() || requests.is_empty() {
        return (checked, diagnostics);
    }
    let mut source = String::new();
    let mut names = HashMap::default();
    let mut methods = Vec::new();
    for (enumeration, method) in requests {
        let placeholder = format!("Name{}", names.len());
        let full = checked.types.enums[enumeration].name.clone();
        source.push_str(&if method == "equals" {
            method_text(&checked.types, enumeration, &placeholder)
        } else {
            compare_text(&checked.types, enumeration, &placeholder)
        });
        methods.push((format!("{placeholder}.{method}"), full.clone(), method));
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
                let (_, full, method) = methods
                    .iter()
                    .find(|(written, _, _)| function.name.name == *written)
                    .expect("a generated method");
                function.name.name = format!("{full}.{method}");
                Some(Item::Function(function))
            }
            _ => None,
        })
        .collect();
    crate::modules::rename_items(&mut items, names, HashMap::default());
    for item in &mut program.items {
        if let Item::Enum(enumeration) = item {
            for (_, full, method) in &methods {
                if *full == enumeration.name.name {
                    enumeration.methods.push(Identifier {
                        name: method.to_string(),
                        span: enumeration.name.span,
                    });
                }
            }
        }
    }
    program.items.extend(items);
    crate::enums::resolve(program);
    checker::check_again(program, checked)
}

/// `enum E { fun equals(other: E) -> Bool { ... } }` for one enum, with
/// `placeholder` standing for its name.
fn method_text(types: &Types, enumeration: EnumId, placeholder: &str) -> String {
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

/// `enum E { fun compare(other: E) -> Int { ... } }` for one enum: the
/// variants in the order they are declared, then the fields.
fn compare_text(types: &Types, enumeration: EnumId, placeholder: &str) -> String {
    let info = &types.enums[enumeration];
    let mut places = String::new();
    let mut arms = String::new();
    for (place, &variant) in info.variants.iter().enumerate() {
        let class = &types.classes[variant];
        let short = class
            .name
            .strip_prefix(&format!("{}.", info.name))
            .unwrap_or(&class.name);
        let _ = writeln!(places, "            {placeholder}.{short} => {place}");
        if class.fields.is_empty() {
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
        let last = class.fields.len() - 1;
        let mut compared = String::new();
        for index in 0..last {
            let _ = writeln!(
                compared,
                "order{index} = {ORDER}(left{index}, right{index})\n\
                 if order{index} != 0 {{ return order{index} }}"
            );
        }
        let otherwise = if info.variants.len() > 1 {
            "                _ => 0\n"
        } else {
            ""
        };
        let _ = write!(
            arms,
            "            {placeholder}.{short} {{ {} }} => match other {{\n                {placeholder}.{short} {{ {} }} => {{\n{compared}{ORDER}(left{last}, right{last})\n}}\n{otherwise}            }}\n",
            bind("left"),
            bind("right"),
        );
    }
    let body = if arms.is_empty() {
        "0".to_string()
    } else {
        let rest = if info
            .variants
            .iter()
            .any(|&variant| types.classes[variant].fields.is_empty())
        {
            "            _ => 0\n"
        } else {
            ""
        };
        format!("match self {{\n{arms}{rest}        }}")
    };
    format!(
        "enum {placeholder} {{\n    fun compare(other: {placeholder}) -> Int {{\n        \
         mine = match self {{\n{places}        }}\n        \
         theirs = match other {{\n{places}        }}\n        \
         if mine != theirs {{ return mine - theirs }}\n        {body}\n    }}\n}}\n"
    )
}
