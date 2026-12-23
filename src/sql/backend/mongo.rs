//! MongoDB, spoken to over its wire protocol by the runtime
//! (`runtime/mongo.c`).
//!
//! Statements are the SQL every backend shares: the runtime reads each
//! text once and runs it as MongoDB commands (aggregation pipelines,
//! inserts, updates, deletes), so a query chained when the program runs
//! (`filter` in an `if`) combines as on the SQL databases. What is
//! MongoDB's own is written here: the collections with their `$jsonSchema`
//! validators and unique indexes, the description the runtime compares an
//! existing database with (and reads the schema's references and defaults
//! from, which it enforces itself), and migrations as MongoDB commands.
//!
//! Views, triggers and raw SQL are not MongoDB's: a schema with them does
//! not run there (see [`excluded`]).

use super::Backend;
use crate::sql::analyze::Kind;
use crate::sql::indexes::{Index, PREFIX};
use crate::sql::migrate::{Change, Link, schema_table, sql_column};
use crate::sql::schema::{Schema, Table, TableColumn};
use crate::syntax::OnDelete;
use std::fmt::Write;

pub struct Mongo;

/// The start of a schema's MongoDB section when the schema cannot run on
/// MongoDB: the runtime fails at connecting, with the rest as the reason.
pub const EXCLUDED: char = '!';

/// The MongoDB section of a schema that has what MongoDB does not run.
pub fn excluded(reason: &str) -> String {
    format!("{EXCLUDED}{reason}")
}

/// Why a schema cannot run on `database` (MongoDB or Redis), when it
/// cannot.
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

/// The BSON type a column's values have.
fn bson_type(kind: Kind) -> &'static str {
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

/// The columns of a table kept as fields (its `id` is `_id`).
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

fn index_name(key: &[String]) -> String {
    format!("unique_{}", key.join("_"))
}

impl Mongo {
    /// The `$jsonSchema` validator of a table.
    fn validator(&self, table: &Table) -> String {
        let required: Vec<String> = fields(table)
            .filter(|column| !column.optional)
            .map(|column| json(&column.name))
            .collect();
        let properties: Vec<String> = fields(table)
            .map(|column| {
                let kind = bson_type(column.kind);
                let types = if column.optional {
                    format!("[{}, \"null\"]", json(kind))
                } else {
                    json(kind)
                };
                format!("{}: {{\"bsonType\": {types}}}", json(&column.name))
            })
            .collect();
        // MongoDB takes no empty list of required fields.
        let required = if required.is_empty() {
            String::new()
        } else {
            format!("\"required\": [{}], ", required.join(", "))
        };
        format!(
            "{{\"$jsonSchema\": {{\"bsonType\": \"object\", {required}\"properties\": {{{}}}}}}}",
            properties.join(", ")
        )
    }

    /// The command that makes a table's unique indexes. A key holding a
    /// null is left out of its index, so that several rows may have none,
    /// as in SQL.
    fn create_indexes(&self, table: &Table) -> Option<String> {
        let keys = unique_keys(table);
        if keys.is_empty() {
            return None;
        }
        let indexes: Vec<String> = keys
            .iter()
            .map(|key| {
                let fields: Vec<String> = key.iter().map(|name| format!("{}: 1", json(name))).collect();
                let present: Vec<String> = key
                    .iter()
                    .map(|name| {
                        let kind = table
                            .columns
                            .iter()
                            .find(|column| column.name == *name)
                            .map_or("string", |column| bson_type(column.kind));
                        format!("{}: {{\"$type\": {}}}", json(name), json(kind))
                    })
                    .collect();
                format!(
                    "{{\"key\": {{{}}}, \"name\": {}, \"unique\": true, \"partialFilterExpression\": {{{}}}}}",
                    fields.join(", "),
                    json(&index_name(key)),
                    present.join(", ")
                )
            })
            .collect();
        Some(format!(
            "{{\"createIndexes\": {}, \"indexes\": [{}]}}",
            json(&table.sql),
            indexes.join(", ")
        ))
    }

    /// The commands that make a table: its collection with its validator,
    /// then its unique indexes.
    fn table_commands(&self, table: &Table) -> Vec<String> {
        let mut commands = vec![format!(
            "{{\"create\": {}, \"validator\": {}, \"validationLevel\": \"strict\"}}",
            json(&table.sql),
            self.validator(table)
        )];
        commands.extend(self.create_indexes(table));
        commands
    }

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
                let kind = bson_type(column.kind);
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

    /// `{"update": table, "updates": [{q: filter, u: change, multi: true}]}`.
    fn update_all(&self, table: &str, filter: &str, change: &str) -> String {
        format!(
            "{{\"update\": {}, \"updates\": [{{\"q\": {filter}, \"u\": {change}, \"multi\": true}}]}}",
            json(table)
        )
    }

    fn rename_collection(&self, from: &str, to: &str) -> String {
        format!(
            "{{\"renameCollection\": {}, \"to\": {}}}",
            json(from),
            json(to)
        )
    }

    fn drop_collection(&self, name: &str) -> String {
        format!("{{\"drop\": {}}}", json(name))
    }

    /// Fields renamed, added and dropped in `name`'s documents: `renamed`
    /// pairs, the columns `added` (with their default), the fields
    /// `dropped`.
    fn reshape(
        &self,
        name: &str,
        renamed: &[(String, String)],
        added: &[&TableColumn],
        dropped: &[String],
        commands: &mut Vec<String>,
    ) {
        // Dropped first: a field renamed may take a dropped one's name.
        if !dropped.is_empty() {
            let fields: Vec<String> = dropped
                .iter()
                .map(|field| format!("{}: \"\"", json(field)))
                .collect();
            commands.push(self.update_all(
                name,
                "{}",
                &format!("{{\"$unset\": {{{}}}}}", fields.join(", ")),
            ));
        }
        if !renamed.is_empty() {
            let pairs: Vec<String> = renamed
                .iter()
                .map(|(from, to)| format!("{}: {}", json(from), json(to)))
                .collect();
            commands.push(self.update_all(
                name,
                "{}",
                &format!("{{\"$rename\": {{{}}}}}", pairs.join(", ")),
            ));
        }
        for column in added {
            let value = column
                .default
                .as_ref()
                .and_then(|default| self.literal(default, column.kind))
                .map_or("null".to_string(), |literal| {
                    sql_to_json(&literal, column.kind)
                });
            commands.push(self.update_all(
                name,
                &format!("{{{}: {{\"$exists\": false}}}}", json(&column.name)),
                &format!("{{\"$set\": {{{}: {value}}}}}", json(&column.name)),
            ));
        }
    }

    /// How a kept table's documents change: from `old` (the start schema's)
    /// to `new`, with the field names `renames` gives (new name -> old).
    fn table_change(
        &self,
        old: &Table,
        new: &Table,
        renames: &dyn Fn(&str) -> Option<String>,
        commands: &mut Vec<String>,
    ) {
        if old.sql != new.sql {
            commands.push(self.rename_collection(&old.sql, &new.sql));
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
        self.reshape(&new.sql, &renamed, &added, &dropped, commands);
    }

    /// Unique indexes the table had and no longer has, dropped.
    fn drop_old_indexes(&self, old: &Table, new: &Table, commands: &mut Vec<String>) {
        let wanted: Vec<String> = unique_keys(new).iter().map(|key| index_name(key)).collect();
        for key in unique_keys(old) {
            let name = index_name(&key);
            if !wanted.contains(&name) {
                commands.push(format!(
                    "{{\"dropIndexes\": {}, \"index\": {}}}",
                    json(&new.sql),
                    json(&name)
                ));
            }
        }
    }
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

impl Backend for Mongo {
    fn driver(&self) -> &'static str {
        "mongo"
    }

    fn runs_sql(&self) -> bool {
        false
    }

    fn title(&self) -> &'static str {
        "MongoDB"
    }

    fn column_type(&self, kind: Kind) -> String {
        bson_type(kind).to_string()
    }

    fn id_column(&self) -> &'static str {
        "long"
    }

    /// A derived index: `createIndexes` with the columns' fields (`id` is
    /// `_id`), 1 going up and -1 going down, then `_id`. The runtime runs it outside
    /// any transaction, as it does every change of the schema.
    fn create_index(&self, schema: &Schema, index: &Index) -> String {
        let table = &schema.tables[index.table];
        let mut keys: Vec<String> = index
            .columns
            .iter()
            .map(|key| {
                let field = if key.name == "id" {
                    "_id"
                } else {
                    key.name.as_str()
                };
                format!("{}: {}", json(field), if key.descending { -1 } else { 1 })
            })
            .collect();
        // Rows that tie come in the order they were made (`_id`): a SQL
        // database's index holds its key already, a MongoDB one must be
        // given it to serve the order with no sort.
        if !index.columns.iter().any(|key| key.name == "id") {
            keys.push(format!("{}: 1", json("_id")));
        }
        format!(
            "{{\"createIndexes\": {}, \"indexes\": [{{\"key\": {{{}}}, \"name\": {}}}]}}",
            json(&table.sql),
            keys.join(", "),
            json(&index.name)
        )
    }

    /// MongoDB has no query listing indexes across collections: the
    /// runtime reads `destrierIndexes` as `listIndexes` of each one, giving
    /// the name and collection of those starting with [`PREFIX`].
    fn indexes_query(&self, tables: &[String]) -> String {
        let names: Vec<String> = tables.iter().map(|table| json(table)).collect();
        format!(
            "{{\"destrierIndexes\": [{}], \"prefix\": {}}}",
            names.join(", "),
            json(PREFIX)
        )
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

    fn creation(&self, schema: &Schema, order: &[usize]) -> Vec<String> {
        if let Some(reason) = unsupported(schema, self.title()) {
            return vec![excluded(&reason)];
        }
        let mut commands: Vec<String> = order
            .iter()
            .flat_map(|index| self.table_commands(&schema.tables[*index]))
            .collect();
        commands.push("{\"create\": \"destrier_counters\"}".to_string());
        commands.push("{\"create\": \"destrier_lock\"}".to_string());
        commands.push("{\"create\": \"destrier_running\"}".to_string());
        commands
    }

    /// A table's commands, as one statement (the runtime runs each part
    /// separated by \x1c).
    fn create_table(&self, schema: &Schema, index: usize) -> String {
        self.table_commands(&schema.tables[index]).join("\x1c")
    }

    fn migration(&self, change: &Change) -> Vec<String> {
        let (start, end) = (change.start, change.end);
        let mut first = Vec::new();
        let mut reshaping = Vec::new();
        let mut then = Vec::new();
        for sql in &change.links.dropped {
            first.push(self.drop_collection(sql));
        }
        // The declared tables, followed through the file's steps, with
        // their translation tables.
        let mut kept_start: Vec<usize> = Vec::new();
        for followed in &change.followed {
            let Some((new_index, new)) = schema_table(end, &followed.name) else {
                continue;
            };
            let old = followed
                .origin
                .as_ref()
                .and_then(|origin| schema_table(start, origin));
            let field_origin = |field: &str| -> Option<String> {
                followed
                    .columns
                    .iter()
                    .find(|(name, _)| name == field)
                    .and_then(|(_, origin)| origin.clone())
            };
            match old {
                None => {
                    then.extend(self.table_commands(new));
                    if let Some(translation) = new.translation {
                        then.extend(self.table_commands(&end.tables[translation]));
                    }
                }
                Some((old_index, old)) => {
                    kept_start.push(old_index);
                    // Column names: a reference's field (`user`) names the
                    // column `user_id`.
                    let old_table = old;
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
                        sql_column(old_table, &origin)
                            .or_else(|| {
                                old_table
                                    .translated
                                    .iter()
                                    .find(|found| found.name == origin)
                            })
                            .map(|found| found.name.clone())
                    };
                    reshaping.push(format!(
                        "{{\"collMod\": {}, \"validationLevel\": \"off\"}}",
                        json(&old.sql)
                    ));
                    self.table_change(old, new, &renames, &mut reshaping);
                    self.drop_old_indexes(old, new, &mut then);
                    then.push(format!(
                        "{{\"collMod\": {}, \"validator\": {}, \"validationLevel\": \"strict\"}}",
                        json(&new.sql),
                        self.validator(new)
                    ));
                    then.extend(self.create_indexes(new));
                    match (old.translation, new.translation) {
                        (None, Some(translation)) => {
                            then.extend(self.table_commands(&end.tables[translation]));
                        }
                        (Some(translation), None) => {
                            kept_start.push(translation);
                            first.push(self.drop_collection(&start.tables[translation].sql));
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
                            reshaping.push(format!(
                                "{{\"collMod\": {}, \"validationLevel\": \"off\"}}",
                                json(&old_t.sql)
                            ));
                            self.table_change(old_t, new_t, &translated_renames, &mut reshaping);
                            self.drop_old_indexes(old_t, new_t, &mut then);
                            then.push(format!(
                                "{{\"collMod\": {}, \"validator\": {}, \"validationLevel\": \"strict\"}}",
                                json(&new_t.sql),
                                self.validator(new_t)
                            ));
                            then.extend(self.create_indexes(new_t));
                        }
                        (None, None) => {}
                    }
                    let _ = new_index;
                }
            }
        }
        // Declared tables the file drops, with their translation tables.
        for (index, table) in start.tables.iter().enumerate() {
            let declared = table.translation_of.is_none() && table.made_for.is_none();
            if declared && !kept_start.contains(&index) {
                first.push(self.drop_collection(&table.sql));
                if let Some(translation) = table.translation
                    && !kept_start.contains(&translation)
                {
                    first.push(self.drop_collection(&start.tables[translation].sql));
                }
            }
        }
        for link in &change.links.links {
            match *link {
                Link::Made(index) => then.extend(self.table_commands(&end.tables[index])),
                Link::Kept { old, new } => {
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
                    reshaping.push(format!(
                        "{{\"collMod\": {}, \"validationLevel\": \"off\"}}",
                        json(&old.sql)
                    ));
                    self.table_change(old, table, &renames, &mut reshaping);
                    self.drop_old_indexes(old, table, &mut then);
                    then.push(format!(
                        "{{\"collMod\": {}, \"validator\": {}, \"validationLevel\": \"strict\"}}",
                        json(&table.sql),
                        self.validator(table)
                    ));
                    then.extend(self.create_indexes(table));
                }
            }
        }
        let mut commands = first;
        commands.extend(reshaping);
        commands.extend(then);
        // What the runtime enforces from now on, for the `data` block.
        commands.push(self.description(end));
        commands
    }

    fn catalog_check(&self, schema: &Schema) -> Option<(String, String)> {
        Some((String::new(), self.description(schema)))
    }
}
