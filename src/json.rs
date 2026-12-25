//! `parse<T>(text)` and `to_json(value)` of the `json` module.
//!
//! The type checker records each such call with its type. For each type this
//! module writes Destrier functions that read it from a `Json` value and write
//! it as one, from the fields of its classes, then points the calls at them.
//! The program is then checked again with the new functions. Generated code
//! names the program's classes and the `json` module's helpers through
//! placeholders (`Name3`), renamed to their full names after parsing.

use crate::checker::{self, Checked};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::Program;
use crate::types::{Type, Types};
use std::fmt::Write;

/// Where the generated functions are shown to come from.
pub const GENERATED_FILE: &str = "<json>";

/// Checks the program, generating the JSON code its `parse<T>` and
/// `to_json` calls need first.
pub fn check(program: &mut Program, sources: &mut SourceMap) -> (Checked, Vec<Diagnostic>) {
    let (mut checked, mut diagnostics) = check_json(program, sources);
    if diagnostics.is_empty() {
        checker::finish(program, &mut checked);
        diagnostics = crate::assets::read(&mut checked, sources);
    }
    (checked, diagnostics)
}

fn check_json(program: &mut Program, sources: &mut SourceMap) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::defaults::check(program, sources);
    if !diagnostics.is_empty() || checked.json_requests.is_empty() {
        return (checked, diagnostics);
    }
    let mut generator = Generator {
        types: &checked.types,
        source: String::new(),
        names: HashMap::default(),
        readers: HashMap::default(),
        writers: HashMap::default(),
        count: 0,
    };
    let mut calls = HashMap::default();
    for request in &checked.json_requests {
        let entry = if request.reads {
            generator.parse_entry(&request.ty)
        } else {
            generator.write_entry(&request.ty)
        };
        calls.insert(request.span, generator.full_name(&entry));
    }
    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_generated_at(&generator.source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, generator.source.clone()).at(base));
    if !errors.is_empty() {
        return (checked, errors);
    }
    let names = generator.names.clone();
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    crate::modules::rename_items(&mut program.items, HashMap::default(), calls);
    program.items.extend(generated.items);
    crate::enums::resolve(program);
    // A class read with fields left out calls its constructor without
    // them, which needs the defaults' helpers.
    crate::defaults::check_defaults(program, sources, Some(checked))
}

struct Generator<'a> {
    types: &'a Types,
    source: String,
    /// Placeholder -> full name.
    names: HashMap<String, String>,
    /// Functions already written, by the type's text.
    readers: HashMap<String, String>,
    writers: HashMap<String, String>,
    count: usize,
}

impl Generator<'_> {
    /// A placeholder standing for a full name in generated code.
    fn name(&mut self, full: &str) -> String {
        if let Some((placeholder, _)) = self.names.iter().find(|(_, name)| *name == full) {
            return placeholder.clone();
        }
        let placeholder = format!("Name{}", self.names.len());
        self.names.insert(placeholder.clone(), full.to_string());
        placeholder
    }

    fn full_name(&self, placeholder: &str) -> String {
        self.names[placeholder].clone()
    }

    /// A placeholder for a new generated function.
    fn function(&mut self, kind: &str) -> String {
        self.count += 1;
        let full = format!("json.generated.{kind}{}", self.count);
        self.name(&full)
    }

    fn helper(&mut self, name: &str) -> String {
        self.name(&format!("json.{name}"))
    }

    /// `ty` as written in Destrier, with placeholders for class names.
    fn type_text(&mut self, ty: &Type) -> String {
        match ty {
            Type::Int => "Int".to_string(),
            Type::Float => "Float".to_string(),
            Type::Bool => "Bool".to_string(),
            Type::String => "String".to_string(),
            Type::List(item) => format!("List<{}>", self.type_text(item)),
            Type::Set(item) => format!("Set<{}>", self.type_text(item)),
            Type::Map(key, value) => {
                format!("Map<{}, {}>", self.type_text(key), self.type_text(value))
            }
            Type::Optional(inner) => format!("{}?", self.type_text(inner)),
            Type::Class(id) => {
                let info = &self.types.classes[*id];
                match info.instance_of.clone() {
                    Some((template, arguments)) => {
                        let name = self.types.classes[template].name.clone();
                        let arguments: Vec<String> =
                            arguments.iter().map(|ty| self.type_text(ty)).collect();
                        format!("{}<{}>", self.name(&name), arguments.join(", "))
                    }
                    None => {
                        let name = info.name.clone();
                        self.name(&name)
                    }
                }
            }
            Type::Enum(id) => {
                let name = self.types.enums[*id].name.clone();
                self.name(&name)
            }
            // Only written: the fields it requires are all the writer reads.
            Type::Shape(shape) => {
                let fields: Vec<String> = shape
                    .fields
                    .iter()
                    .map(|(name, ty)| format!("{name}: {}", self.type_text(ty)))
                    .collect();
                format!("{{ {} }}", fields.join(", "))
            }
            other => unreachable!("the checker refuses JSON for {other:?}"),
        }
    }

    /// Whether an enum is the `json` module's own `Json`.
    fn is_json(&self, id: crate::types::EnumId) -> bool {
        self.types.enums[id].name == "json.Json"
    }

    /// A variant's own name: `Open` for the class `Status.Open`.
    fn variant_name(&self, variant: crate::types::ClassId) -> String {
        let name = &self.types.classes[variant].name;
        name.rsplit('.').next().unwrap_or(name).to_string()
    }

    /// The name that builds a class: a generic class's own name, whose type
    /// arguments the fields give.
    fn constructor(&mut self, id: crate::types::ClassId) -> String {
        let info = &self.types.classes[id];
        let name = match &info.instance_of {
            Some((template, _)) => self.types.classes[*template].name.clone(),
            None => info.name.clone(),
        };
        self.name(&name)
    }

    /// The key of a type for the tables of written functions.
    fn key(&mut self, ty: &Type) -> String {
        self.type_text(ty)
    }

    fn parse_entry(&mut self, ty: &Type) -> String {
        let entry = self.function("parse");
        let text = self.type_text(ty);
        let error = self.helper("JsonError");
        let parse = self.helper("parse");
        let read = self.reader(ty);
        let at = self.helper("at");
        // The runtime reads the value directly when it can (`json_decode`,
        // spec item 185); otherwise, and for any problem, the text is read
        // into a `Json` value first, which words the message.
        let fast = if !matches!(ty, Type::Optional(_)) && self.decodes(ty, &mut Vec::new()) {
            let decode = self.helper("json_decode");
            format!(
                "    like: List<{text}> = []\n    decoded = {decode}(text, like).get(0)\n    decoded? {{\n        return decoded\n    }}\n"
            )
        } else {
            String::new()
        };
        let _ = writeln!(
            self.source,
            "fun {entry}(text: String) -> {text} ! {error} {{\n{fast}    value = {parse}(text)!\n    {at}({read}(value), \"$\")\n}}\n"
        );
        entry
    }

    /// Whether the runtime reads a type directly (codegen/json_plan.rs):
    /// numbers, `Bool`, `String`, optionals, lists and plain classes of
    /// those. `seen` holds the classes being looked at, for classes that
    /// hold themselves.
    fn decodes(&self, ty: &Type, seen: &mut Vec<crate::types::ClassId>) -> bool {
        match ty {
            Type::Int | Type::Float | Type::Bool | Type::String => true,
            Type::Optional(inner) => {
                !matches!(**inner, Type::Optional(_)) && self.decodes(inner, seen)
            }
            Type::List(item) => self.decodes(item, seen),
            Type::Class(id) if seen.contains(id) => true,
            Type::Class(id) => {
                if self.translated(*id).is_some() || is_time_text(&self.types.classes[*id].name) {
                    return false;
                }
                let fields = self.types.classes[*id].fields.clone();
                seen.push(*id);
                let decodes = fields
                    .iter()
                    .all(|(field, ty)| !field.contains('#') && self.decodes(ty, seen));
                seen.pop();
                decodes
            }
            _ => false,
        }
    }

    fn write_entry(&mut self, ty: &Type) -> String {
        let entry = self.function("to_json");
        let text = self.type_text(ty);
        // A list of objects (or lists) is written an item at a time, each
        // into a text of its own, joined at the end: `map` writes the items
        // on the pool when there are enough. Everything inside an item, and
        // any other value, is written into one growing text.
        if let Type::List(item) | Type::Set(item) = ty
            && !matches!(**item, Type::Int | Type::Float | Type::Bool | Type::String)
        {
            let write = self.writer(item);
            let item_text = self.type_text(item);
            let one = self.function("item");
            let list = if matches!(ty, Type::Set(_)) {
                ".to_list()"
            } else {
                ""
            };
            let _ = writeln!(
                self.source,
                "fun {one}(item: {item_text}) -> String {{\n    {write}(\"\", item)\n}}\n"
            );
            let _ = writeln!(
                self.source,
                "fun {entry}(value: {text}) -> String {{\n    joined = value{list}.map({one}).join(\",\")\n    \"[{{joined}}]\"\n}}\n"
            );
            return entry;
        }
        let write = self.writer(ty);
        let _ = writeln!(
            self.source,
            "fun {entry}(value: {text}) -> String {{\n    {write}(\"\", value)\n}}\n"
        );
        entry
    }

    /// A function `(value: Json) -> T ! JsonError`. The path of a failure
    /// is relative to the value (`.items[2].name`, or empty for the value
    /// itself): each container puts its own step before the paths of what
    /// it reads only when that fails, so that a read that succeeds builds
    /// no path.
    fn reader(&mut self, ty: &Type) -> String {
        let primitive = match ty {
            Type::Int => Some("read_int"),
            Type::Float => Some("read_float"),
            Type::Bool => Some("read_bool"),
            Type::String => Some("read_text"),
            Type::Enum(id) if self.is_json(*id) => Some("read_json"),
            _ => None,
        };
        if let Some(helper) = primitive {
            return self.helper(helper);
        }
        let key = self.key(ty);
        if let Some(name) = self.readers.get(&key) {
            return name.clone();
        }
        let name = self.function("read");
        self.readers.insert(key, name.clone());
        let json = self.helper("Json");
        let error = self.helper("JsonError");
        let text = self.type_text(ty);
        let header = format!("fun {name}(value: {json}) -> {text} ! {error} {{");
        let body = match ty {
            Type::Optional(inner) => {
                let read = self.reader(inner);
                format!(
                    "    if value.is_null() {{\n        return none\n    }}\n    {read}(value)!"
                )
            }
            Type::List(item) | Type::Set(item) => {
                let items = self.helper("read_items");
                let prefixed = self.helper("prefixed");
                let each = self.function("items");
                let read = self.reader(item);
                let item_text = self.type_text(item);
                let _ = writeln!(
                    self.source,
                    "fun {each}(items: List<{json}>, index: Int, done: List<{item_text}>) -> List<{item_text}> ! {error} {{\n    item = items.get(index) ?? return done\n    read = match {read}(item) {{\n        Failure(problem) => fail {prefixed}(problem, \"[{{index}}]\")\n        got => got\n    }}\n    {each}(items, index + 1, done.append(read))\n}}\n"
                );
                let finish = if matches!(ty, Type::Set(_)) {
                    ".to_set()"
                } else {
                    ""
                };
                format!(
                    "    items = {items}(value)!\n    empty: List<{item_text}> = []\n    read = {each}(items, 0, empty)!\n    read{finish}"
                )
            }
            Type::Map(key_type, item) => {
                let fields = self.helper("read_fields");
                let prefixed = self.helper("prefixed");
                let each = self.function("entries");
                let read = self.reader(item);
                let item_text = self.type_text(item);
                let key_text = self.type_text(key_type);
                // A key that is not text is read from it: a problem with it
                // has the path of its entry.
                let (key_read, key) = if **key_type == Type::Int {
                    let read_key = self.helper("read_int_key");
                    (
                        format!(
                            "    key = match {read_key}(field.first) {{\n        Failure(problem) => fail {prefixed}(problem, \".{{field.first}}\")\n        got => got\n    }}\n"
                        ),
                        "key",
                    )
                } else {
                    (String::new(), "field.first")
                };
                let _ = writeln!(
                    self.source,
                    "fun {each}(fields: List<Pair<String, {json}>>, index: Int, done: Map<{key_text}, {item_text}>) -> Map<{key_text}, {item_text}> ! {error} {{\n    field = fields.get(index) ?? return done\n{key_read}    read = match {read}(field.second) {{\n        Failure(problem) => fail {prefixed}(problem, \".{{field.first}}\")\n        got => got\n    }}\n    {each}(fields, index + 1, done.with({key}, read))\n}}\n"
                );
                format!(
                    "    fields = {fields}(value)!\n    empty: Map<{key_text}, {item_text}> = Map()\n    {each}(fields, 0, empty)"
                )
            }
            // A variant without fields is its name; one with fields, an
            // object with its name under "type" and its fields.
            Type::Enum(id) => {
                let variant_of = self.helper("variant_of");
                let unknown = self.helper("unknown_variant");
                let enum_name = self.types.enums[*id].name.clone();
                let enum_text = self.name(&enum_name);
                let variants = self.types.enums[*id].variants.clone();
                let mut body = format!("    variant = {variant_of}(value)!\n");
                let mut names = Vec::new();
                for variant in variants {
                    let short = self.variant_name(variant);
                    names.push(short.clone());
                    let read = if self.types.classes[variant].fields.is_empty() {
                        format!("{enum_text}.{short}")
                    } else {
                        let read = self.reader(&Type::Class(variant));
                        format!("{read}(value)!")
                    };
                    let _ = writeln!(
                        body,
                        "    if variant == \"{short}\" {{\n        return {read}\n    }}"
                    );
                }
                let listed = match names.as_slice() {
                    [] => String::new(),
                    [only] => only.clone(),
                    [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
                };
                let _ = write!(body, "    fail {unknown}(variant, \"{listed}\")");
                body
            }
            // A translated value: an object of languages, or one value,
            // the default language's.
            Type::Class(id) if let Some(inner) = self.translated(*id) => {
                let class = self.name(&self.types.classes[*id].name.clone());
                let read = self.reader(&inner);
                let values =
                    self.reader(&Type::Map(Box::new(Type::String), Box::new(inner.clone())));
                let inner_text = self.type_text(&inner);
                let empty = format!("        empty: Map<String, {inner_text}> = Map()\n");
                let template = self.name(crate::checker::TRANSLATED_CLASS);
                let _ = class;
                format!(
                    "    match value.as_object() {{\n        none => {{\n    {empty}        {template}(empty.with(\"\", {read}(value)!), \"\", none)\n        }}\n        _ => {template}({values}(value)!, \"\", none)\n    }}"
                )
            }
            // The `time` module's values are text, as their `parse` reads.
            Type::Class(id) if is_time_text(&self.types.classes[*id].name) => {
                let class = self.name(&self.types.classes[*id].name.clone());
                let read_text = self.helper("read_text");
                format!(
                    "    text = {read_text}(value)!\n    match {class}.parse(text) {{\n        Failure(problem) => fail {error}(path = \"\", message = problem.message)\n        parsed => parsed\n    }}"
                )
            }
            Type::Class(id) => {
                let fields = self.helper("read_fields");
                let field_of = self.helper("field_of");
                let class_fields = self.types.classes[*id].fields.clone();
                // Fields with a default may be left out of the JSON: they
                // then take the default, from a value built with the
                // required fields alone.
                let required = self.types.classes[*id]
                    .defaults
                    .as_ref()
                    .map_or(class_fields.len(), |defaults| defaults.required);
                // Every field is read before any problem is passed up, so
                // that all of them are reported together.
                let mut body = format!("    fields = {fields}(value)!\n");
                let errors = self.helper("errors_of");
                let failed = self.helper("failed_fields");
                let has_field = self.helper("has_field");
                let at = self.helper("at");
                let mut checks = Vec::new();
                for (index, (field, field_type)) in class_fields.iter().enumerate() {
                    if field.contains('#') {
                        continue;
                    }
                    let read = self.reader(field_type);
                    let read =
                        format!("{at}({read}({field_of}(fields, \"{field}\")), \".{field}\")");
                    if index < required {
                        let _ = writeln!(body, "    read{index} = {read}");
                        checks.push(format!("{errors}(read{index})"));
                    } else {
                        let error_type = self.helper("JsonError");
                        let _ = writeln!(
                            body,
                            "    empty{index}: List<{error_type}> = []\n    check{index} = if {has_field}(fields, \"{field}\") {{ {errors}({read}) }} else {{ empty{index} }}"
                        );
                        checks.push(format!("check{index}"));
                    }
                }
                // The problems are gathered only when there are some.
                if !checks.is_empty() {
                    let is_failure = self.helper("is_failure");
                    let tests: Vec<String> = checks
                        .iter()
                        .enumerate()
                        .map(|(index, check)| {
                            if index < required {
                                format!("{is_failure}(read{index})")
                            } else {
                                format!("!{check}.is_empty()")
                            }
                        })
                        .collect();
                    let _ = writeln!(
                        body,
                        "    if {} {{\n        {failed}([{}])!\n    }}",
                        tests.join(" || "),
                        checks.join(", ")
                    );
                }
                let mut arguments = Vec::new();
                for (index, (field, field_type)) in class_fields.iter().enumerate() {
                    let read = if field.contains('#') {
                        String::new()
                    } else {
                        self.reader(field_type)
                    };
                    let at = self.helper("at");
                    if index == required {
                        let constructor = self.constructor(*id);
                        let _ = writeln!(
                            body,
                            "    defaulted = {constructor}({})",
                            arguments.join(", ")
                        );
                    }
                    if field.contains('#') {
                        let _ = writeln!(body, "    field{index} = defaulted.{field}");
                    } else if index >= required {
                        let _ = writeln!(
                            body,
                            "    field{index} = if {has_field}(fields, \"{field}\") {{ {at}({read}({field_of}(fields, \"{field}\")), \".{field}\")! }} else {{ defaulted.{field} }}"
                        );
                    } else {
                        let _ = writeln!(body, "    field{index} = read{index}!");
                    }
                    arguments.push(format!("{field} = field{index}"));
                }
                let constructor = self.constructor(*id);
                let _ = write!(body, "    {constructor}({})", arguments.join(", "));
                body
            }
            other => unreachable!("the checker refuses JSON for {other:?}"),
        };
        let _ = writeln!(self.source, "{header}\n{body}\n}}\n");
        name
    }

    /// A function `(out: String, value: T) -> String` giving `out` followed
    /// by the value's compact JSON text: the text `Json.to_string` gives for
    /// the `Json` value the type stands for, written directly, without
    /// making that value first. Each step hands the text written so far to
    /// the next as the first part of a string (`"{out},"`) or as `out`, so
    /// that it grows in place (lower.rs, `lower_string_onto`) instead of
    /// each value making a string of its own that its container copies.
    fn writer(&mut self, ty: &Type) -> String {
        let primitive = match ty {
            Type::Int => Some("write_int"),
            Type::Float => Some("write_float"),
            Type::Bool => Some("write_bool"),
            Type::String => Some("write_text"),
            Type::Enum(id) if self.is_json(*id) => Some("write_json"),
            _ => None,
        };
        if let Some(helper) = primitive {
            return self.helper(helper);
        }
        let key = self.key(ty);
        if let Some(name) = self.writers.get(&key) {
            return name.clone();
        }
        let name = self.function("write");
        self.writers.insert(key, name.clone());
        let text = self.type_text(ty);
        let header = format!("fun {name}(out: String, value: {text}) -> String {{");
        let body = match ty {
            Type::Optional(inner) => {
                let write = self.writer(inner);
                format!(
                    "    match value {{\n        none => \"{{out}}null\"\n        present => {write}(\"{{out}}\", present)\n    }}"
                )
            }
            Type::List(item) | Type::Set(item) => {
                let write = self.writer(item);
                let item_text = self.type_text(item);
                let each = self.function("items");
                let _ = writeln!(
                    self.source,
                    "fun {each}(out: String, items: List<{item_text}>, index: Int) -> String {{\n    match items.get(index) {{\n        none => \"{{out}}]\"\n        item => {each}({write}(\"{{out}},\", item), items, index + 1)\n    }}\n}}\n"
                );
                let list = if matches!(ty, Type::Set(_)) {
                    "value.to_list()"
                } else {
                    "value"
                };
                format!(
                    "    items = {list}\n    match items.get(0) {{\n        none => \"{{out}}[]\"\n        first => {each}({write}(\"{{out}}[\", first), items, 1)\n    }}"
                )
            }
            Type::Map(key_type, item) => {
                let write = self.writer(item);
                let each = self.function("entries");
                let item_text = self.type_text(item);
                let key_text = self.type_text(key_type);
                let quoted = self.helper("quoted");
                let text = if **key_type == Type::Int {
                    ".to_string()"
                } else {
                    ""
                };
                let _ = writeln!(
                    self.source,
                    "fun {each}(out: String, entries: List<Pair<{key_text}, {item_text}>>, index: Int) -> String {{\n    match entries.get(index) {{\n        none => \"{{out}}}}\"\n        entry => {each}({write}(\"{{out}},{{{quoted}(entry.first{text})}}:\", entry.second), entries, index + 1)\n    }}\n}}\n"
                );
                format!(
                    "    entries = value.entries()\n    match entries.get(0) {{\n        none => \"{{out}}\\{{}}\"\n        first => {each}({write}(\"{{out}}\\{{{{{quoted}(first.first{text})}}:\", first.second), entries, 1)\n    }}"
                )
            }
            Type::Enum(id) => {
                let enum_name = self.types.enums[*id].name.clone();
                let enum_text = self.name(&enum_name);
                let variants = self.types.enums[*id].variants.clone();
                // An enum whose variants all lack fields is written as names;
                // otherwise every variant is an object, so that readers find
                // "type" on each.
                let names_only = variants
                    .iter()
                    .all(|variant| self.types.classes[*variant].fields.is_empty());
                let mut arms = Vec::new();
                for variant in variants {
                    let short = self.variant_name(variant);
                    let fields = self.types.classes[variant].fields.clone();
                    if fields.is_empty() && names_only {
                        arms.push(format!(
                            "        {enum_text}.{short} => \"{{out}}{}\"",
                            literal_part(&quoted(&short))
                        ));
                        continue;
                    }
                    let mut entries = vec![(String::from("type"), Entry::Text(quoted(&short)))];
                    let mut bound = Vec::new();
                    for (index, (field, field_type)) in fields.iter().enumerate() {
                        let write = self.writer(field_type);
                        bound.push(format!("{field}: field{index}"));
                        entries.push((field.clone(), Entry::Write(write, format!("field{index}"))));
                    }
                    let pattern = if fields.is_empty() {
                        format!("{enum_text}.{short}")
                    } else {
                        format!("{enum_text}.{short} {{ {} }}", bound.join(", "))
                    };
                    arms.push(format!(
                        "        {pattern} => {{\n{}\n        }}",
                        object_onto(&entries, "            ")
                    ));
                }
                format!("    match value {{\n{}\n    }}", arms.join("\n"))
            }
            Type::Class(id) if is_time_text(&self.types.classes[*id].name) => {
                let quoted = self.helper("quoted");
                format!("    \"{{out}}{{{quoted}(value.to_string())}}\"")
            }
            // A translated value: the language a query read, or every
            // language by its code.
            Type::Class(id) if let Some(inner) = self.translated(*id) => {
                let write = self.writer(&inner);
                let values = self.writer(&Type::Map(Box::new(Type::String), Box::new(inner)));
                format!(
                    "    match value.language {{\n        none => {values}(\"{{out}}\", value.values)\n        language => {write}(\"{{out}}\", value.in(language))\n    }}"
                )
            }
            // A single variant is written as its enum is.
            Type::Class(id) if self.types.classes[*id].enumeration.is_some() => {
                let enumeration = self.types.classes[*id].enumeration.expect("checked");
                let write = self.writer(&Type::Enum(enumeration));
                format!("    {write}(\"{{out}}\", value)")
            }
            Type::Class(id) => {
                let class_fields = self.types.classes[*id].fields.clone();
                let mut entries = Vec::new();
                // Generated code's own fields (`batch#` of a table's rows)
                // are left out.
                for (field, field_type) in
                    class_fields.iter().filter(|(name, _)| !name.contains('#'))
                {
                    let write = self.writer(field_type);
                    entries.push((field.clone(), Entry::Write(write, format!("value.{field}"))));
                }
                object_onto(&entries, "    ")
            }
            Type::Shape(shape) => {
                let mut entries = Vec::new();
                for (field, field_type) in &shape.fields {
                    let write = self.writer(field_type);
                    entries.push((field.clone(), Entry::Write(write, format!("value.{field}"))));
                }
                object_onto(&entries, "    ")
            }
            other => unreachable!("the checker refuses JSON for {other:?}"),
        };
        let _ = writeln!(self.source, "{header}\n{body}\n}}\n");
        name
    }
}

/// The value of an object's entry, as a writer writes it.
enum Entry {
    /// JSON text known in advance.
    Text(String),
    /// A writer and the expression it writes.
    Write(String, String),
}

/// Statements adding an object's JSON text to `out`, each indented by
/// `indent`: one writer call per entry, given the text so far with the
/// entry's key (and any text known in advance) added to its end.
fn object_onto(entries: &[(String, Entry)], indent: &str) -> String {
    let mut lines = Vec::new();
    let mut written = String::from("out");
    let mut pending = String::from("\\{");
    for (index, (key, value)) in entries.iter().enumerate() {
        if index > 0 {
            pending.push(',');
        }
        pending.push_str(&literal_part(&quoted(key)));
        pending.push(':');
        match value {
            Entry::Text(text) => pending.push_str(&literal_part(text)),
            Entry::Write(write, expression) => {
                let next = format!("out{}", lines.len() + 1);
                lines.push(format!(
                    "{indent}{next} = {write}(\"{{{written}}}{pending}\", {expression})"
                ));
                written = next;
                pending.clear();
            }
        }
    }
    pending.push('}');
    lines.push(format!("{indent}\"{{{written}}}{pending}\""));
    lines.join("\n")
}

/// `text` in JSON quotes. Only for names (fields, variants), which have no
/// character JSON escapes.
fn quoted(text: &str) -> String {
    format!("\"{text}\"")
}

/// Text as it is written inside a Destrier string literal.
fn literal_part(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('{', "\\{")
}

impl Generator<'_> {
    /// The `T` of a `sql.Translated<T>`.
    fn translated(&self, id: crate::types::ClassId) -> Option<Type> {
        let (template, arguments) = self.types.classes[id].instance_of.as_ref()?;
        match arguments.as_slice() {
            [inner] if self.types.classes[*template].name == crate::checker::TRANSLATED_CLASS => {
                Some(inner.clone())
            }
            _ => None,
        }
    }
}

/// The library classes that JSON holds as text, read with their `parse`:
/// the `time` module's in ISO 8601 form (`"2026-12-14"`, `"09:30:00"`,
/// `"2026-12-14T09:30:00"`, `"2026-12-14T09:30:00Z"`) `uuid.Uuid`
/// (spec item 147) and `decimal.Decimal`.
pub fn is_time_text(name: &str) -> bool {
    matches!(
        name,
        "time.Date"
            | "time.Time"
            | "time.DateTime"
            | "time.Instant"
            | "uuid.Uuid"
            | "decimal.Decimal"
    )
}

/// Whether a span is in generated code.
pub fn is_generated(sources: &SourceMap, span: Span) -> bool {
    sources.file(span.start).name == GENERATED_FILE
}
