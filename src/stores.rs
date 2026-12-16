//! Stores: `store Visits: Int (limit = 1000)`.
//!
//! A store keeps values of one type by text key, in the program's memory,
//! shared by everything that runs (every request of a server). Before the
//! program is checked, this pass turns each `store` item into ordinary
//! Destrier: a class of the store's name whose functions need no object
//! (`Visits.get(key)`, `put`, `change`, `forget`), and a class holding one
//! value, which is what the runtime keeps (runtime.c, "Stores"):
//!
//! ```text
//! class Visits {
//!     fun get(key: String) -> Int? { ... }
//!     fun put(key: String, value: Int, expires: Duration? = none) { ... }
//!     fun change(key: String, step: (Int?) -> Int, expires: Duration? = none) -> Int { ... }
//!     fun forget(key: String) { ... }
//! }
//! class Visits#Entry { value: Int }
//! ```
//!
//! The functions reach the runtime through the compiler's own
//! `#store.store_get`, `store_put`, `store_swap` and `store_forget`, whose
//! first argument is the store's full name, a literal: the type checker
//! reads the entry class from it, and the effect analysis makes each store
//! a target of its own.

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap};
use crate::syntax::*;
use crate::web::visit::{self, Visitor};
use std::collections::HashMap;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<stores>";

/// The pseudo-module of the runtime functions stores use.
pub const MODULE: &str = "#store";

/// The functions of the pseudo-module [`MODULE`].
pub const FUNCTIONS: [&str; 4] = ["store_get", "store_put", "store_swap", "store_forget"];

/// The suffix of the class holding a store's value: `Visits#Entry`.
pub const ENTRY: &str = "#Entry";

/// Expands the program's `store` items.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let mut stores = Vec::new();
    let mut index = 0;
    while index < program.items.len() {
        if matches!(program.items[index], Item::Store(_)) {
            let Item::Store(store) = program.items.remove(index) else {
                unreachable!("just matched");
            };
            stores.push(store);
        } else {
            index += 1;
        }
    }
    if stores.is_empty() {
        return Vec::new();
    }
    let mut errors = Vec::new();
    let mut limits = Vec::new();
    for store in &stores {
        let limit = match &store.limit {
            None => 0,
            Some(expression) => match &expression.kind {
                ExpressionKind::Integer(value) if *value > 0 => *value,
                _ => {
                    errors.push(
                        Diagnostic::error(
                            "a store's limit is a whole number above zero",
                            expression.span,
                        )
                        .with_label("not a positive Int literal")
                        .with_help("write the most keys the store keeps: `limit = 1000`"),
                    );
                    0
                }
            },
        };
        limits.push(limit);
    }
    let has_duration = program
        .items
        .iter()
        .any(|item| matches!(item, Item::Class(class) if class.name.name == "time.Duration"));
    if !has_duration {
        errors.push(
            Diagnostic::error(
                "internal error: stores need the `time` module",
                stores[0].span,
            )
            .with_label("in this store"),
        );
    }
    if !errors.is_empty() {
        return errors;
    }

    let mut source = String::new();
    let mut names: HashMap<String, String> = HashMap::new();
    names.insert("Duration#".to_string(), "time.Duration".to_string());
    for function in FUNCTIONS {
        names.insert(format!("{function}#"), format!("{MODULE}.{function}"));
    }
    for (index, store) in stores.iter().enumerate() {
        let full = &store.name.name;
        let entry = format!("Entry#{index}");
        let class = format!("Store#{index}");
        let value = format!("Value#{index}");
        names.insert(entry.clone(), format!("{full}{ENTRY}"));
        names.insert(class.clone(), full.clone());
        let name = format!("{full:?}");
        let limit = limits[index];
        let common = format!("{name}, {limit}, key");
        source.push_str(&format!(
            r#"class {class} {{
    fun get(key: String) -> {value}? {{
        found = store_get#({common}) ?? return none
        found.value
    }}

    fun put(key: String, value: {value}, expires: Duration#? = none) {{
        nanoseconds = expires? {{ expires.nanoseconds }} else {{ 0 - 1 }}
        store_put#({common}, {entry}(value), nanoseconds)
    }}

    fun change(key: String, step: ({value}?) -> {value}, expires: Duration#? = none) -> {value} {{
        old = store_get#({common})
        current = old? {{ old.value }} else {{ none }}
        new = {entry}(step(current))
        nanoseconds = expires? {{ expires.nanoseconds }} else {{ 0 - 2 }}
        if store_swap#({common}, old, new, nanoseconds) {{
            new.value
        }} else {{
            {class}.change(key, step, expires)
        }}
    }}

    fun forget(key: String) {{
        store_forget#({common})
    }}
}}

class {entry} {{
    value: {value}
}}

"#
        ));
    }
    let base = sources.end() + 1;
    let (mut generated, problems) = parser::parse_generated_at(&source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, source.clone()).at(base));
    if !problems.is_empty() {
        return problems;
    }
    crate::modules::rename_items(&mut generated.items, names, HashMap::new());
    let mut substitute = Substitute {
        types: stores
            .iter()
            .enumerate()
            .map(|(index, store)| (format!("Value#{index}"), store.value_type.clone()))
            .collect(),
    };
    for item in &mut generated.items {
        visit::walk_item(&mut substitute, item);
    }
    // The store's name in errors about its functions: the class's span is
    // the declaration's.
    for item in &mut generated.items {
        if let Item::Class(class) = item
            && let Some(store) = stores
                .iter()
                .find(|store| store.name.name == class.name.name)
        {
            class.name.span = store.name.span;
            class.span = store.span;
        }
    }
    program.items.extend(generated.items);
    Vec::new()
}

/// Puts each store's value type where the generated code names it.
struct Substitute {
    types: HashMap<String, TypeExpression>,
}

impl Visitor for Substitute {
    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        if let TypeKind::Named { name, arguments } = &type_expression.kind
            && arguments.is_empty()
            && let Some(ty) = self.types.get(&name.name)
        {
            *type_expression = ty.clone();
            return;
        }
        visit::walk_type_expression(self, type_expression);
    }
}
