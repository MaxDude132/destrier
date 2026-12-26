//! `dst migrations make`: writes the migrations that take a database from
//! the schema its migrations lead to, to the schema declared.
//!
//! Changes that can run as they are go in one file. A change that would
//! have to fill or convert existing rows is split, expand then contract:
//!
//! 1. the new column is added as optional (`full_name: String?`, or
//!    `age_new: Float?` beside the column whose type changes);
//! 2. a `data` block gives the existing rows their value, in a file of its
//!    own;
//! 3. the column is made required, the old column dropped and the new one
//!    renamed, with the other drops.
//!
//! The three files apply one after the other in one `dst migrate`, each in
//! a short transaction of its own. A value the generator cannot work out is
//! left as `TODO_...`, which does not compile until it is written.

use super::migrate::{base_type_name, translated_inner};
use super::schema::{quote, snake_case};
use crate::syntax::*;
use crate::tree::type_text;
use std::fmt::Write;

/// A migration file to write: its name (without `.dst`) and text.
pub struct Planned {
    pub name: String,
    pub text: String,
    /// Whether it holds a `TODO_` value to fill in.
    pub todo: bool,
}

/// A Destrier string literal holding `text`.
fn string_literal(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '{' => out.push_str("\\{"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn plain_text(expression: &Expression) -> Option<String> {
    let ExpressionKind::String(parts) = &expression.kind else {
        return None;
    };
    let mut text = String::new();
    for part in parts {
        match part {
            StringPart::Text(piece) => text.push_str(piece),
            StringPart::Interpolation(_) => return None,
        }
    }
    Some(text)
}

/// A default value as Destrier, when it is a literal (the only defaults the
/// database holds).
fn literal_text(expression: &Expression) -> Option<String> {
    match &expression.kind {
        ExpressionKind::Integer(value) => Some(value.to_string()),
        ExpressionKind::Float(value) => Some(format!("{value:?}")),
        ExpressionKind::Bool(value) => Some(value.to_string()),
        ExpressionKind::String(_) => plain_text(expression).map(|text| string_literal(&text)),
        ExpressionKind::Unary {
            operator: UnaryOperator::Negate,
            operand,
        } => literal_text(operand).map(|text| format!("-{text}")),
        _ => None,
    }
}

fn is_optional(column: &Column) -> bool {
    matches!(column.field.type_expression.kind, TypeKind::Optional(_))
}

/// `name: Type unique = default on delete cascade`, with `type_override`
/// for the type when given.
fn column_text(column: &Column, name: &str, type_override: Option<&str>) -> String {
    let mut written =
        type_override.map_or_else(|| type_text(&column.field.type_expression), str::to_string);
    // `Vector(1536)`: its size, and its index when it is not optional.
    if let Some((size, _)) = column.dimensions
        && let Some(rest) = written.strip_prefix("Vector").map(str::to_string)
        && (rest.is_empty() || rest == "?")
    {
        written = format!("Vector({size}){rest}");
        if let Some((distance, _)) = &column.index
            && rest.is_empty()
        {
            match distance {
                Some(distance) => {
                    let _ = write!(written, " (index = {})", distance.name);
                }
                None => written.push_str(" (index)"),
            }
        }
    }
    // `Decimal(2)`: its digits after the point.
    if let Some((places, _)) = column.dimensions
        && let Some(rest) = written.strip_prefix("Decimal").map(str::to_string)
        && (rest.is_empty() || rest == "?")
    {
        written = format!("Decimal({places}){rest}");
    }
    let mut text = format!("{name}: {written}");
    if let Some(default) = column.field.default.as_ref().and_then(literal_text) {
        let _ = write!(text, " = {default}");
    }
    if column.unique {
        text.push_str(" unique");
    }
    if let Some((action, _)) = column.on_delete {
        let _ = write!(text, " on delete {}", action.word());
    }
    if let Some(through) = &column.through {
        let _ = write!(text, " through {}", through.name);
    }
    if let Some(back) = &column.back {
        let _ = write!(text, " back {}", back.name);
    }
    text
}

fn is_relation(column: &Column) -> bool {
    super::schema::relation_target(&column.field.type_expression).is_some()
}

/// What a relation links: its rows' table and its link table.
fn relation_key(column: &Column) -> Option<(Option<&str>, Option<&str>)> {
    is_relation(column).then(|| {
        (
            base_type_name(&column.field.type_expression),
            column.through.as_ref().map(|through| through.name.as_str()),
        )
    })
}

/// What the database holds of a column: comparing two of them.
fn column_key(column: &Column) -> String {
    column_text(column, "", None)
}

fn table_text(table: &Table) -> String {
    let mut text = format!("create table {} {{\n", table.name.name);
    for column in &table.columns {
        let _ = writeln!(
            text,
            "{}",
            column_text(column, &column.field.name.name, None)
        );
    }
    for key in &table.unique {
        let _ = writeln!(text, "unique {}", key.text());
    }
    text.push('}');
    text
}

fn view_text(view: &View) -> String {
    format!(
        "create view {} {{ {} }}",
        view.name.name,
        string_literal(&plain_text(&view.query).unwrap_or_default())
    )
}

fn trigger_text(trigger: &Trigger) -> String {
    format!(
        "create trigger {} {} {} on {} {{ {} }}",
        trigger.name.name,
        trigger.timing.name,
        trigger.event.name,
        trigger.table.name,
        string_literal(&plain_text(&trigger.body).unwrap_or_default())
    )
}

fn tables(database: &Database) -> Vec<&Table> {
    database
        .members
        .iter()
        .filter_map(|member| match member {
            DatabaseMember::Table(table) => Some(table),
            _ => None,
        })
        .collect()
}

fn views(database: &Database) -> Vec<&View> {
    database
        .members
        .iter()
        .filter_map(|member| match member {
            DatabaseMember::View(view) => Some(view),
            _ => None,
        })
        .collect()
}

fn triggers(database: &Database) -> Vec<&Trigger> {
    database
        .members
        .iter()
        .filter_map(|member| match member {
            DatabaseMember::Trigger(trigger) => Some(trigger),
            _ => None,
        })
        .collect()
}

/// The steps found, by phase.
#[derive(Default)]
struct Plan {
    /// Applied at once: new tables, renames, added columns, changes.
    expand: Vec<String>,
    /// `data` lines giving existing rows their values.
    backfill: Vec<String>,
    /// After the backfill: required columns, drops.
    contract: Vec<String>,
    /// Drops of columns and tables, which go in the contract file when
    /// there is one.
    drops: Vec<String>,
    /// Columns made unique together, once they are there and filled.
    keys: Vec<String>,
    /// Columns put back in their declared order, after the drops.
    moves: Vec<String>,
    /// Views and triggers created again, last.
    last: Vec<String>,
    /// Words for the file's name.
    summary: Vec<String>,
    todo: bool,
}

/// How a value of `from` becomes one of `to`, for a backfill, when there is
/// an obvious way.
fn conversion(value: &str, from: &str, to: &str) -> Option<String> {
    match (from, to) {
        ("Int", "Float") => Some(format!("{value}.to_float()")),
        (_, "String") if matches!(from, "Int" | "Float" | "Bool" | "Date" | "Instant") => {
            Some(format!("{value}.to_string()"))
        }
        ("Bool", "Int") => Some(format!("if {value} {{ 1 }} else {{ 0 }}")),
        _ => None,
    }
}

/// Works out the migrations from `state` to `declared`. `ask` puts a
/// yes-or-no question to the person (whether something was renamed).
pub fn plan(
    state: &Database,
    declared: &Database,
    number: usize,
    label: Option<&str>,
    ask: &mut dyn FnMut(&str) -> bool,
) -> Vec<Planned> {
    let database = &declared.name.name;
    let mut plan = Plan::default();
    // The default language, which a column that becomes translated keeps
    // its values in.
    let default_language = declared
        .languages
        .as_ref()
        .and_then(|(list, _)| match &list.kind {
            ExpressionKind::List(items) => items.first().and_then(plain_text),
            _ => None,
        })
        .unwrap_or_else(|| "en".to_string());
    let old_tables = tables(state);
    let new_tables = tables(declared);

    // Views and triggers that change are dropped and made again.
    for view in views(state) {
        let kept = views(declared).iter().any(|other| {
            other.name.name == view.name.name && plain_text(&other.query) == plain_text(&view.query)
        });
        if !kept {
            plan.expand.push(format!("drop view {}", view.name.name));
            plan.summary
                .push(format!("drop_{}", view.name.name.to_lowercase()));
        }
    }
    for trigger in triggers(state) {
        let kept = triggers(declared)
            .iter()
            .any(|other| trigger_text(other) == trigger_text(trigger));
        if !kept {
            plan.expand
                .push(format!("drop trigger {}", trigger.name.name));
            plan.summary
                .push(format!("drop_{}", trigger.name.name.to_lowercase()));
        }
    }

    // Tables: by name, then renames the person confirms.
    let mut matched: Vec<(&Table, &Table)> = Vec::new();
    let mut added: Vec<&Table> = Vec::new();
    let mut removed: Vec<&Table> = old_tables
        .iter()
        .copied()
        .filter(|old| !new_tables.iter().any(|new| new.name.name == old.name.name))
        .collect();
    for new in &new_tables {
        if let Some(old) = old_tables.iter().find(|old| old.name.name == new.name.name) {
            matched.push((old, new));
            continue;
        }
        let renamed = removed.iter().position(|old| {
            ask(&format!(
                "Was table {}.{} renamed to {}?",
                database, old.name.name, new.name.name
            ))
        });
        match renamed {
            Some(index) => {
                let old = removed.remove(index);
                plan.expand.push(format!(
                    "rename table {} to {}",
                    old.name.name, new.name.name
                ));
                plan.summary
                    .push(format!("rename_{}", new.name.name.to_lowercase()));
                matched.push((old, new));
            }
            None => added.push(new),
        }
    }

    // New tables, each after the new tables it refers to.
    let mut ordered: Vec<&Table> = Vec::new();
    while ordered.len() < added.len() {
        let before = ordered.len();
        for table in &added {
            if ordered.iter().any(|done| done.name.name == table.name.name) {
                continue;
            }
            let waits = table.columns.iter().any(|column| {
                base_type_name(&column.field.type_expression).is_some_and(|name| {
                    name != table.name.name
                        && added.iter().any(|other| other.name.name == name)
                        && !ordered.iter().any(|done| done.name.name == name)
                })
            });
            if !waits {
                ordered.push(table);
            }
        }
        if ordered.len() == before {
            // A cycle: the compiler reports it.
            for table in &added {
                if !ordered.iter().any(|done| done.name.name == table.name.name) {
                    ordered.push(table);
                }
            }
        }
    }
    for table in ordered {
        plan.expand.push(table_text(table));
        plan.summary
            .push(format!("create_{}", table.name.name.to_lowercase()));
    }

    for (old, new) in &matched {
        let table = &new.name.name;
        let lower = table.to_lowercase();
        let mut gone: Vec<&Column> = old
            .columns
            .iter()
            .filter(|column| {
                !new.columns
                    .iter()
                    .any(|other| other.field.name.name == column.field.name.name)
            })
            .collect();
        // Columns as they stand once renames and additions are done, to
        // place each added column after the one before it.
        let mut present: Vec<String> = old
            .columns
            .iter()
            .map(|column| column.field.name.name.clone())
            .collect();
        let mut previous = "id".to_string();
        // Where the table's own steps start, and its columns renamed.
        let start = plan.expand.len();
        let mut renames: Vec<(String, String)> = Vec::new();
        // Columns whose type changes, and the columns that take their place.
        let mut retyped: Vec<(String, String)> = Vec::new();
        for column in &new.columns {
            let name = &column.field.name.name;
            let place = |present: &[String], previous: &str| {
                let at_end = match present.last() {
                    Some(end) => end == previous,
                    None => previous == "id",
                };
                if at_end {
                    String::new()
                } else {
                    format!(" after {previous}")
                }
            };
            let existing = old
                .columns
                .iter()
                .find(|other| other.field.name.name == *name);
            let existing = match existing {
                Some(existing) => Some(existing),
                None => {
                    let same_type = |other: &&Column| {
                        base_type_name(&other.field.type_expression)
                            == base_type_name(&column.field.type_expression)
                            && translated_inner(&other.field.type_expression).map(type_text)
                                == translated_inner(&column.field.type_expression).map(type_text)
                            && relation_key(other) == relation_key(column)
                    };
                    let renamed = gone.iter().position(|other| {
                        same_type(other)
                            && ask(&format!(
                                "Was {}.{} renamed to {}.{}?",
                                table, other.field.name.name, table, name
                            ))
                    });
                    renamed.map(|index| {
                        let other = gone.remove(index);
                        plan.expand.push(format!(
                            "rename {table}.{} to {name}",
                            other.field.name.name
                        ));
                        plan.summary.push(format!("rename_{lower}_{name}"));
                        renames.push((other.field.name.name.clone(), name.clone()));
                        for entry in &mut present {
                            if *entry == other.field.name.name {
                                *entry = name.clone();
                            }
                        }
                        other
                    })
                }
            };
            // A relation that now links other rows (or a column that became
            // a relation, or stopped being one) is dropped and added again.
            let existing = match existing {
                Some(existing) if relation_key(existing) != relation_key(column) => {
                    plan.expand.push(format!("destructive drop {table}.{name}"));
                    present.retain(|entry| entry != name);
                    None
                }
                other => other,
            };
            let translated_now = translated_inner(&column.field.type_expression);
            let translated_before =
                existing.and_then(|existing| translated_inner(&existing.field.type_expression));
            match existing {
                None if translated_now.is_some() => {
                    // Its values are rows of the translation table: rows
                    // that exist need a value in the default language when
                    // it is required.
                    plan.summary.push(format!("add_{lower}_{name}"));
                    plan.expand.push(format!(
                        "add {table}.{}{}",
                        column_text(column, name, None),
                        place(&present, &previous)
                    ));
                    let index = present
                        .iter()
                        .position(|entry| *entry == previous)
                        .map_or(0, |index| index + 1);
                    present.insert(index.min(present.len()), name.clone());
                    let optional = translated_now
                        .is_some_and(|inner| matches!(inner.kind, TypeKind::Optional(_)));
                    if !optional {
                        // Written so that every database runs it: each
                        // row gets a translation row in the default
                        // language when it has none, then the value.
                        let sql = snake_case(table);
                        let translation = quote(&format!("{sql}_translation"));
                        let main = quote(&sql);
                        let column = quote(name);
                        let insert = string_literal(&format!(
                            "INSERT INTO {translation} (\"row_id\", \"language\") SELECT \"id\" AS \"row_id\", '{default_language}' AS \"language\" FROM {main} WHERE NOT EXISTS (SELECT \"t\".\"id\" FROM {translation} AS \"t\" WHERE \"t\".\"row_id\" = {main}.\"id\" AND \"t\".\"language\" = '{default_language}')"
                        ));
                        let update =
                            string_literal(&format!("UPDATE {translation} SET {column} = "));
                        let update_rest =
                            string_literal(&format!(" WHERE \"language\" = '{default_language}'"));
                        plan.backfill.push(format!(
                            "// Every {table} row that exists needs its {name} in {default_language}.\n\
                             {database}.execute({insert})!\n{database}.execute({}{{TODO_{name}}}{})!",
                            &update[..update.len() - 1],
                            &update_rest[1..]
                        ));
                        plan.todo = true;
                    }
                }
                Some(existing) if translated_now.is_some() != translated_before.is_some() => {
                    // A column that becomes translated, or stops being: a
                    // new column beside it, filled in SQL from the default
                    // language, then swapped in.
                    let temporary = format!("{name}_new");
                    let index = present
                        .iter()
                        .position(|entry| entry == name)
                        .map_or(present.len(), |index| index + 1);
                    present.insert(index, temporary.clone());
                    retyped.push((name.clone(), temporary.clone()));
                    let sql = snake_case(table);
                    let translation = quote(&format!("{sql}_translation"));
                    let main = quote(&sql);
                    let statement = if translated_now.is_some() {
                        plan.expand.push(format!(
                            "add {table}.{} after {name}",
                            column_text(column, &temporary, None)
                        ));
                        // Every database runs it: rows with a translation
                        // already get the value, the others a new row.
                        format!(
                            "UPDATE {translation} SET {new} = (SELECT \"m\".{old} FROM {main} AS \"m\" WHERE \"m\".\"id\" = {translation}.\"row_id\") WHERE \"language\" = '{default_language}'\x1fINSERT INTO {translation} (\"row_id\", \"language\", {new}) SELECT \"id\" AS \"row_id\", '{default_language}' AS \"language\", {old} AS {new} FROM {main} WHERE {old} IS NOT NULL AND NOT EXISTS (SELECT \"t\".\"id\" FROM {translation} AS \"t\" WHERE \"t\".\"row_id\" = {main}.\"id\" AND \"t\".\"language\" = '{default_language}')",
                            new = quote(&temporary),
                            old = quote(name),
                        )
                    } else {
                        let base = type_text(&column.field.type_expression);
                        let base = base.trim_end_matches('?');
                        let mut loose = column.clone();
                        loose.unique = false;
                        plan.expand.push(format!(
                            "add {table}.{} after {name}",
                            column_text(&loose, &temporary, Some(&format!("{base}?")))
                        ));
                        format!(
                            "UPDATE {main} SET {new} = (SELECT \"t\".{old} FROM {translation} AS \"t\" WHERE \"t\".\"row_id\" = {main}.\"id\" AND \"t\".\"language\" = '{default_language}')",
                            new = quote(&temporary),
                            old = quote(name),
                        )
                    };
                    let _ = existing;
                    let what = if translated_now.is_some() {
                        format!("Copies each {table} row's {name} to its {default_language} value.")
                    } else {
                        format!("Gives each {table} row its {name} in {default_language}.")
                    };
                    let calls: Vec<String> = statement
                        .split('\u{1f}')
                        .map(|part| format!("{database}.execute({})!", string_literal(part)))
                        .collect();
                    plan.backfill
                        .push(format!("// {what}\n{}", calls.join("\n")));
                    plan.contract
                        .push(format!("destructive drop {table}.{name}"));
                    plan.contract
                        .push(format!("rename {table}.{temporary} to {name}"));
                    if translated_now.is_none()
                        && (!is_optional(column) || column.unique || column.on_delete.is_some())
                    {
                        plan.contract.push(format!(
                            "change {table}.{}",
                            column_text(column, name, None)
                        ));
                    }
                    plan.summary.push(format!("change_{lower}_{name}"));
                }
                None => {
                    let required = !is_relation(column)
                        && !is_optional(column)
                        && column
                            .field
                            .default
                            .as_ref()
                            .and_then(literal_text)
                            .is_none();
                    let at = place(&present, &previous);
                    let insert = |present: &mut Vec<String>| {
                        let index = present
                            .iter()
                            .position(|entry| *entry == previous)
                            .map_or(0, |index| index + 1);
                        present.insert(index.min(present.len()), name.clone());
                    };
                    plan.summary.push(format!("add_{lower}_{name}"));
                    if required {
                        let optional = format!("{}?", type_text(&column.field.type_expression));
                        let mut loose = column.clone();
                        loose.unique = false;
                        plan.expand.push(format!(
                            "add {table}.{}{at}",
                            column_text(&loose, name, Some(&optional))
                        ));
                        plan.backfill.push(format!(
                            "// The rows that exist all get the same {name}, in one statement.\n\
                             // For a value of each row's own, compute it from its columns\n\
                             // (`{name} = {table}.other + 1`) or save the rows one by one.\n\
                             {table}.filter({table}.{name} == none).update({name} = TODO_{name})!"
                        ));
                        plan.todo = true;
                        plan.contract.push(format!(
                            "change {table}.{}",
                            column_text(column, name, None)
                        ));
                    } else {
                        plan.expand.push(format!(
                            "add {table}.{}{at}",
                            column_text(column, name, None)
                        ));
                    }
                    insert(&mut present);
                }
                Some(existing) => {
                    let old_type = base_type_name(&existing.field.type_expression);
                    let new_type = base_type_name(&column.field.type_expression);
                    if old_type != new_type {
                        // A new column beside it, filled, then swapped in.
                        let temporary = format!("{name}_new");
                        let index = present
                            .iter()
                            .position(|entry| entry == name)
                            .map_or(present.len(), |index| index + 1);
                        present.insert(index, temporary.clone());
                        retyped.push((name.clone(), temporary.clone()));
                        let base = new_type.unwrap_or("Int").to_string();
                        let mut loose = column.clone();
                        loose.unique = false;
                        plan.expand.push(format!(
                            "add {table}.{} after {name}",
                            column_text(&loose, &temporary, Some(&format!("{base}?")))
                        ));
                        let value = format!("row.{name}");
                        let converted = if is_optional(existing) {
                            None
                        } else {
                            conversion(&value, old_type.unwrap_or(""), &base)
                        };
                        let converted = converted.unwrap_or_else(|| {
                            plan.todo = true;
                            format!("TODO_{name}_as_{}", base.to_lowercase())
                        });
                        plan.backfill.push(format!(
                            "// Gives every {table} row its {name} as {base}.\nfor row in {table}.all()! {{\n\
                             row.with({temporary} = {converted}).save()!\n}}"
                        ));
                        plan.contract
                            .push(format!("destructive drop {table}.{name}"));
                        plan.contract
                            .push(format!("rename {table}.{temporary} to {name}"));
                        if !is_optional(column) || column.unique || column.on_delete.is_some() {
                            plan.contract.push(format!(
                                "change {table}.{}",
                                column_text(column, name, None)
                            ));
                        }
                        plan.summary.push(format!("change_{lower}_{name}"));
                    } else if column_key(existing) != column_key(column) {
                        let tightened = is_optional(existing) && !is_optional(column);
                        let step = format!("change {table}.{}", column_text(column, name, None));
                        if tightened {
                            plan.contract.push(step);
                        } else {
                            plan.expand.push(step);
                        }
                        plan.summary.push(format!("change_{lower}_{name}"));
                    }
                }
            }
            // A column whose type changes ends where its new column is.
            previous = retyped
                .iter()
                .find(|(original, _)| original == name)
                .map_or_else(|| name.clone(), |(_, temporary)| temporary.clone());
        }
        // Columns unique together: kept while their columns are, and
        // otherwise dropped before anything else happens to them.
        let mut keys: Vec<&UniqueKey> = new.unique.iter().collect();
        for key in &old.unique {
            let names: Option<Vec<&str>> = key
                .columns
                .iter()
                .map(|column| {
                    let name = column.name.as_str();
                    let lost = gone.iter().any(|column| column.field.name.name == name)
                        || retyped.iter().any(|(original, _)| original == name);
                    let renamed = renames.iter().find(|(from, _)| from == name);
                    (!lost).then_some(renamed.map_or(name, |(_, to)| to.as_str()))
                })
                .collect();
            let kept = names.and_then(|names| {
                keys.iter().position(|key| {
                    let columns: Vec<&str> = key
                        .columns
                        .iter()
                        .map(|column| column.name.as_str())
                        .collect();
                    columns == names
                })
            });
            match kept {
                Some(index) => {
                    keys.remove(index);
                }
                None => {
                    plan.expand
                        .insert(start, format!("drop unique {table} {}", key.text()));
                    plan.summary.push(format!("unique_{lower}"));
                }
            }
        }
        for key in keys {
            plan.keys.push(format!("add unique {table} {}", key.text()));
            plan.summary.push(format!("unique_{lower}"));
        }
        // The order the columns end in, put back to the declared one.
        let mut order: Vec<String> = present
            .iter()
            .filter(|entry| {
                !gone.iter().any(|column| column.field.name.name == **entry)
                    && !retyped.iter().any(|(original, _)| original == *entry)
            })
            .map(|entry| {
                retyped
                    .iter()
                    .find(|(_, temporary)| temporary == entry)
                    .map_or_else(|| entry.clone(), |(original, _)| original.clone())
            })
            .collect();
        for (index, column) in new.columns.iter().enumerate() {
            let name = &column.field.name.name;
            if order.get(index) == Some(name) {
                continue;
            }
            let after = if index == 0 {
                "id".to_string()
            } else {
                new.columns[index - 1].field.name.name.clone()
            };
            plan.moves
                .push(format!("move {table}.{name} after {after}"));
            order.retain(|entry| entry != name);
            order.insert(index.min(order.len()), name.clone());
        }
        for column in gone {
            plan.drops.push(format!(
                "destructive drop {table}.{}",
                column.field.name.name
            ));
            plan.summary
                .push(format!("drop_{lower}_{}", column.field.name.name));
        }
    }
    for table in &removed {
        plan.drops
            .push(format!("destructive drop table {}", table.name.name));
        plan.summary
            .push(format!("drop_{}", table.name.name.to_lowercase()));
    }

    for view in views(declared) {
        let kept = views(state).iter().any(|other| {
            other.name.name == view.name.name && plain_text(&other.query) == plain_text(&view.query)
        });
        if !kept {
            plan.last.push(view_text(view));
            plan.summary
                .push(format!("view_{}", view.name.name.to_lowercase()));
        }
    }
    for trigger in triggers(declared) {
        let kept = triggers(state)
            .iter()
            .any(|other| trigger_text(other) == trigger_text(trigger));
        if !kept {
            plan.last.push(trigger_text(trigger));
            plan.summary
                .push(format!("trigger_{}", trigger.name.name.to_lowercase()));
        }
    }

    write_files(database, plan, number, label, tables(state).is_empty())
}

fn write_files(
    database: &str,
    plan: Plan,
    number: usize,
    label: Option<&str>,
    first: bool,
) -> Vec<Planned> {
    let Plan {
        expand,
        backfill,
        mut contract,
        drops,
        keys,
        moves,
        last,
        summary,
        todo,
    } = plan;
    if expand.is_empty()
        && backfill.is_empty()
        && contract.is_empty()
        && drops.is_empty()
        && keys.is_empty()
        && moves.is_empty()
        && last.is_empty()
    {
        return Vec::new();
    }
    let base = match label {
        Some(label) => label.to_string(),
        None if first => "initial".to_string(),
        None => match summary.as_slice() {
            [] => "changes".to_string(),
            [only] => only.clone(),
            [first, ..] => format!("{first}_and_more"),
        },
    };
    let file = |steps: &[String], data: Option<&[String]>, note: Option<&str>| {
        let mut text = String::from("// Written by `dst migrations make`.\n");
        if let Some(note) = note {
            let _ = writeln!(text, "// {note}");
        }
        let _ = writeln!(text, "\nmigration {database} {{");
        for step in steps {
            let _ = writeln!(text, "{step}");
        }
        if let Some(lines) = data {
            text.push_str("data {\n");
            for line in lines {
                let _ = writeln!(text, "{line}");
            }
            text.push_str("}\n");
        }
        text.push_str("}\n");
        // The formatter gives it the usual layout.
        crate::format::format(&text).unwrap_or(text)
    };
    let mut files = Vec::new();
    let split = !backfill.is_empty() || !contract.is_empty();
    if !split {
        let mut steps = expand;
        steps.extend(drops);
        steps.extend(keys);
        steps.extend(moves);
        steps.extend(last);
        files.push(Planned {
            name: format!("{number:04}_{base}"),
            text: file(&steps, None, None),
            todo: false,
        });
        return files;
    }
    files.push(Planned {
        name: format!("{number:04}_{base}"),
        text: file(
            &expand,
            None,
            Some("Expand: new columns start optional; the files after this one fill and tighten them."),
        ),
        todo: false,
    });
    let mut next = number + 1;
    if !backfill.is_empty() {
        files.push(Planned {
            name: format!("{next:04}_{base}_backfill"),
            text: file(
                &[],
                Some(&backfill),
                Some("Backfill: gives the rows that exist their values. Replace each TODO_ value."),
            ),
            todo,
        });
        next += 1;
    }
    contract.extend(drops);
    contract.extend(keys);
    contract.extend(moves);
    contract.extend(last);
    files.push(Planned {
        name: format!("{next:04}_{base}_contract"),
        text: file(
            &contract,
            None,
            Some("Contract: makes the new columns required and drops what is no longer declared."),
        ),
        todo: false,
    });
    files
}
