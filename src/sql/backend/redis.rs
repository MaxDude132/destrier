//! Tables kept in Redis, run by the runtime (`runtime/redis_tables.c`).
//!
//! Redis runs no queries, so its driver runs the statements' SQL itself,
//! reading each text once (`runtime/statements.c`). What is Redis's own is
//! written here: the schema's description (what the driver enforces:
//! defaults, references, unique keys; and what it compares an existing
//! database with) and the commands of a migration. A new table needs no
//! command: its keys are made with its rows. Views, triggers and raw SQL
//! are not Redis's: a schema with them does not run there (see
//! [`excluded`]).

use super::Backend;
use crate::sql::analyze::Kind;
use crate::sql::migrate::{Change, Link, schema_table, sql_column};
use crate::sql::schema::{Schema, Table, TableColumn};
use crate::syntax::OnDelete;
use std::fmt::Write;

pub struct Redis;

/// The start of the Redis section of a schema that cannot run on Redis: the runtime fails at connecting, with the rest as the reason.
pub const EXCLUDED: char = '!';

/// The Redis section of a schema that has what Redis does not run.
pub fn excluded(reason: &str) -> String {
    format!("{EXCLUDED}{reason}")
}

/// Why a schema cannot run on `database` (Redis), when it cannot.
pub fn unsupported(schema: &Schema, database: &str) -> Option<String> {
    if !schema.views.is_empty() {
        return Some(format!(
            "the database {} has views, which {database} does not run",
            schema.short
        ));
    }
    if !schema.triggers.is_empty() {
        return Some(format!(
            "the database {} has triggers, which {database} does not run",
            schema.short
        ));
    }
    None
}

/// `text` as a JSON string.
fn json(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if (other as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", other as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// How the description names a column's kind. Existing databases hold these
/// words, which their schema is compared by: they stay as they are.
fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Int => "long",
        Kind::Float | Kind::Decimal(_) => "double",
        Kind::Bool => "bool",
        Kind::Vector(_) => "array",
        Kind::String | Kind::Date | Kind::Instant | Kind::Uuid => "string",
    }
}

/// The letter of the runtime's values for a kind.
fn kind_letter(kind: Kind) -> char {
    match kind {
        Kind::Int => 'i',
        Kind::Float | Kind::Decimal(_) => 'r',
        Kind::String => 't',
        Kind::Bool => 'b',
        Kind::Date => 'd',
        Kind::Instant => 's',
        Kind::Uuid => 'u',
        Kind::Vector(_) => 'v',
    }
}

/// The columns of a table kept as fields of its hashes (its `id` is their
/// key).
fn fields(table: &Table) -> impl Iterator<Item = &TableColumn> {
    table.columns.iter().filter(|column| column.name != "id")
}

/// The unique keys of a table: its unique columns, then those unique
/// together.
fn unique_keys(table: &Table) -> Vec<Vec<String>> {
    let mut keys: Vec<Vec<String>> = fields(table)
        .filter(|column| column.unique)
        .map(|column| vec![column.name.clone()])
        .collect();
    keys.extend(table.unique_together.iter().cloned());
    keys
}

impl Redis {
    /// The lines describing the schema to the runtime: what it enforces
    /// (`#` lines), then what it compares an existing database with.
    pub fn description(&self, schema: &Schema) -> String {
        let mut lines = Vec::new();
        for table in &schema.tables {
            let has_id = table.columns.iter().any(|column| column.name == "id");
            lines.push(format!("# table {} {}", table.sql, u8::from(has_id)));
            for column in fields(table) {
                let (reference, on_delete) = match &column.reference {
                    Some(reference) => (
                        schema.tables[reference.table].sql.clone(),
                        match reference.on_delete {
                            OnDelete::Cascade => 'c',
                            OnDelete::Clear => 'n',
                            OnDelete::Restrict => 'r',
                        },
                    ),
                    None => ("-".to_string(), '-'),
                };
                let fallback = column
                    .default
                    .as_ref()
                    .and_then(|default| self.literal(default, column.kind))
                    .map(|literal| sql_to_json(&literal, column.kind))
                    .unwrap_or_default();
                lines.push(format!(
                    "# column {} {} {} {} {reference} {on_delete} {fallback}",
                    column.name,
                    kind_letter(column.kind),
                    u8::from(column.optional),
                    u8::from(column.unique),
                ));
            }
            for key in &table.unique_together {
                lines.push(format!("# together {}", key.join(",")));
            }
        }
        for table in &schema.tables {
            lines.push(format!("collection {}", table.sql));
            for column in fields(table) {
                let kind = kind_word(column.kind);
                if column.optional {
                    lines.push(format!(
                        "field {}.{} {kind}|null optional",
                        table.sql, column.name
                    ));
                } else {
                    lines.push(format!(
                        "field {}.{} {kind} required",
                        table.sql, column.name
                    ));
                }
            }
            for key in unique_keys(table) {
                lines.push(format!("unique {} {}", table.sql, key.join(",")));
            }
        }
        lines.join("\n")
    }

    /// How a kept table's rows change: from `old` (the start schema's)
    /// to `new`, with the field names `renames` gives (new name -> old).
    fn table_change(
        &self,
        old: &Table,
        new: &Table,
        renames: &dyn Fn(&str) -> Option<String>,
        commands: &mut Vec<String>,
    ) {
        if old.sql != new.sql {
            commands.push(format!("TABLE RENAME {} {}", old.sql, new.sql));
        }
        let mut renamed = Vec::new();
        let mut added = Vec::new();
        let mut kept = Vec::new();
        for column in fields(new) {
            match renames(&column.name) {
                Some(origin) if old.columns.iter().any(|found| found.name == origin) => {
                    if origin != column.name {
                        renamed.push((origin.clone(), column.name.clone()));
                    }
                    kept.push(origin);
                }
                _ => added.push(column),
            }
        }
        let dropped: Vec<String> = fields(old)
            .filter(|column| !kept.contains(&column.name))
            .map(|column| column.name.clone())
            .collect();
        // Dropped first: a field renamed may take a dropped one's name.
        for field in dropped {
            commands.push(format!("FIELD DROP {} {field}", new.sql));
        }
        for (from, to) in renamed {
            commands.push(format!("FIELD RENAME {} {from} {to}", new.sql));
        }
        for column in added {
            let value = column
                .default
                .as_ref()
                .and_then(|default| self.literal(default, column.kind))
                .map_or("null".to_string(), |literal| {
                    sql_to_json(&literal, column.kind)
                });
            commands.push(format!("FIELD ADD {} {} {value}", new.sql, column.name));
        }
    }
}

/// The command dropping a table.
fn drop_table(name: &str) -> String {
    format!("TABLE DROP {name}")
}

/// A literal as the SQL backends write it (`'text'`, `12`, `TRUE`), as JSON.
fn sql_to_json(literal: &str, kind: Kind) -> String {
    if let Some(inner) = literal
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return json(&inner.replace("''", "'"));
    }
    match literal {
        "TRUE" => "true".to_string(),
        "FALSE" => "false".to_string(),
        number if kind == Kind::Float && !number.contains(['.', 'e', 'E']) => format!("{number}.0"),
        other => other.to_string(),
    }
}

impl Backend for Redis {
    fn driver(&self) -> &'static str {
        "redis"
    }

    fn runs_sql(&self) -> bool {
        false
    }

    fn title(&self) -> &'static str {
        "Redis"
    }

    fn column_type(&self, kind: Kind) -> String {
        kind_word(kind).to_string()
    }

    fn id_column(&self) -> &'static str {
        "long"
    }

    fn create_trigger(&self, _schema: &Schema, _trigger: usize) -> Vec<String> {
        Vec::new()
    }

    fn drop_trigger(&self, _schema: &Schema, _trigger: usize) -> Vec<String> {
        Vec::new()
    }

    fn view_statements(&self, _schema: &Schema) -> Vec<String> {
        Vec::new()
    }

    fn drop_views_and_triggers(&self, _schema: &Schema) -> Vec<String> {
        Vec::new()
    }

    /// Tables need no creating: only why the schema cannot run, if so.
    fn creation(&self, schema: &Schema, _order: &[usize]) -> Vec<String> {
        unsupported(schema, self.title())
            .map(|reason| excluded(&reason))
            .into_iter()
            .collect()
    }

    fn create_table(&self, _schema: &Schema, _index: usize) -> String {
        String::new()
    }

    fn migration(&self, change: &Change) -> Vec<String> {
        let (start, end) = (change.start, change.end);
        // Tables are dropped first: one renamed may take a dropped one's name.
        let mut dropped: Vec<String> = change
            .links
            .dropped
            .iter()
            .map(|sql| drop_table(sql))
            .collect();
        let mut reshaping = Vec::new();
        // The declared tables, followed through the file's steps, with
        // their translation tables.
        let mut kept_start: Vec<usize> = Vec::new();
        for followed in &change.followed {
            let Some((_, new)) = schema_table(end, &followed.name) else {
                continue;
            };
            let Some((old_index, old)) = followed
                .origin
                .as_ref()
                .and_then(|origin| schema_table(start, origin))
            else {
                continue;
            };
            kept_start.push(old_index);
            let field_origin = |field: &str| -> Option<String> {
                followed
                    .columns
                    .iter()
                    .find(|(name, _)| name == field)
                    .and_then(|(_, origin)| origin.clone())
            };
            // Column names: a reference's field (`user`) names the
            // column `user_id`.
            let renames = |column: &str| -> Option<String> {
                let field = new
                    .columns
                    .iter()
                    .chain(&new.translated)
                    .find(|found| found.name == column)
                    .map(|found| {
                        found
                            .reference
                            .as_ref()
                            .map_or(found.name.clone(), |reference| reference.name.clone())
                    })?;
                let origin = field_origin(&field)?;
                sql_column(old, &origin)
                    .or_else(|| old.translated.iter().find(|found| found.name == origin))
                    .map(|found| found.name.clone())
            };
            self.table_change(old, new, &renames, &mut reshaping);
            match (old.translation, new.translation) {
                (Some(translation), None) => {
                    kept_start.push(translation);
                    dropped.push(drop_table(&start.tables[translation].sql));
                }
                (Some(old_translation), Some(new_translation)) => {
                    kept_start.push(old_translation);
                    let (old_t, new_t) =
                        (&start.tables[old_translation], &end.tables[new_translation]);
                    let translated_renames = |column: &str| -> Option<String> {
                        if matches!(column, "row_id" | "language") {
                            return Some(column.to_string());
                        }
                        let origin = field_origin(column)?;
                        old_t
                            .columns
                            .iter()
                            .find(|found| found.name == origin)
                            .map(|found| found.name.clone())
                    };
                    self.table_change(old_t, new_t, &translated_renames, &mut reshaping);
                }
                (None, _) => {}
            }
        }
        // Declared tables the file drops, with their translation tables.
        for (index, table) in start.tables.iter().enumerate() {
            let declared = table.translation_of.is_none() && table.made_for.is_none();
            if declared && !kept_start.contains(&index) {
                dropped.push(drop_table(&table.sql));
                if let Some(translation) = table.translation
                    && !kept_start.contains(&translation)
                {
                    dropped.push(drop_table(&start.tables[translation].sql));
                }
            }
        }
        for link in &change.links.links {
            let Link::Kept { old, new } = *link else {
                continue;
            };
            let (old, table) = (&start.tables[old], &end.tables[new]);
            let pairs: Vec<(String, String)> = old
                .columns
                .iter()
                .zip(&table.columns)
                .map(|(before, after)| (before.name.clone(), after.name.clone()))
                .collect();
            let renames = |column: &str| -> Option<String> {
                pairs
                    .iter()
                    .find(|(_, after)| after == column)
                    .map(|(before, _)| before.clone())
            };
            self.table_change(old, table, &renames, &mut reshaping);
        }
        let mut commands = dropped;
        commands.extend(reshaping);
        // What the runtime enforces from now on, for the `data` block.
        commands.push(self.description(end));
        commands
    }

    fn catalog_check(&self, schema: &Schema) -> Option<(String, String)> {
        Some((String::new(), self.description(schema)))
    }
}
