//! MySQL and MariaDB, spoken to over their (shared) client/server protocol
//! by the runtime (`runtime/mysql.c`). Two backends, one per server, as they
//! differ: MariaDB has `INSERT ... RETURNING` and refers to the values an
//! upsert would have inserted with `VALUES(column)`; MySQL has neither, and
//! names those values with a row alias. Neither has `UPDATE ... RETURNING`.
//!
//! Every session runs in ANSI mode with standard string literals, in UTC,
//! comparing text exactly (`utf8mb4_bin`), so statements are written as for
//! the other databases. What differs:
//!
//! - A `String` column is `TEXT`, or `VARCHAR(255)` where it must be
//!   indexed: unique, alone or with others.
//! - References are table constraints (`FOREIGN KEY`), as MySQL ignores
//!   them on a column.
//! - `RETURNING` the server lacks is a second statement, after `\x1d`, that
//!   the runtime runs right after the first on the same connection: the row
//!   of `LAST_INSERT_ID()` after an insert, the rows of the same condition
//!   after an update.
//! - A statement run in the runtime once per row of a query (after `\x1c`)
//!   stands for what Postgres does in a `DO` block: dropping a constraint
//!   whose name the server chose.
//! - Schema changes are not transactional: a migration runs its statements
//!   one by one, and one that fails says which were applied.

use super::{
    Backend, condition_text, json_distance, on_delete_sql, trigger_body, trigger_timing,
    value_text, vector_index_name,
};
use crate::sql::analyze::{Kind, Operation};
use crate::sql::migrate::{Change, Link, schema_table, sql_column};
use crate::sql::query::*;
use crate::sql::schema::{Schema, TableColumn, quote};
use crate::syntax::{MigrationStep, OnDelete, StepKind};
use std::fmt::Write;

/// Separates a statement from the one the runtime runs after it, whose
/// rows are the result (`RETURNING`).
pub const THEN: char = '\u{1d}';

/// Starts a query whose rows are statements the runtime runs in turn.
pub const EACH: char = '\u{1c}';

pub struct Mysql {
    mariadb: bool,
}

pub static MYSQL: Mysql = Mysql { mariadb: false };
pub static MARIADB: Mysql = Mysql { mariadb: true };

/// The options every table is created with.
const TABLE_OPTIONS: &str = " ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin";

impl Backend for Mysql {
    fn indexes_query(&self, tables: &[String]) -> String {
        format!(
            "SELECT DISTINCT INDEX_NAME, TABLE_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND INDEX_NAME LIKE {} AND TABLE_NAME IN ({})",
            super::prefix_pattern(),
            super::text_list(tables)
        )
    }

    /// Neither server has `IF NOT EXISTS` for every version (MySQL has
    /// none): the runtime creates only the indexes the database lacks.
    fn create_index(&self, schema: &Schema, index: &crate::sql::indexes::Index) -> String {
        let table = &schema.tables[index.table];
        let columns: Vec<String> = index
            .columns
            .iter()
            .map(|key| self.index_key(table, key))
            .collect();
        format!(
            "CREATE INDEX {} ON {} ({})",
            quote(&index.name),
            quote(&table.sql),
            columns.join(", ")
        )
    }

    /// A `TEXT` column is indexed by its first 191 characters, which keeps
    /// four of them within InnoDB's 3072 bytes.
    fn index_column(&self, table: &crate::sql::schema::Table, name: &str) -> String {
        let text = table
            .columns
            .iter()
            .any(|column| column.name == name && column.kind == Kind::String && !column.unique);
        if text {
            format!("{}(191)", quote(name))
        } else {
            quote(name)
        }
    }

    fn driver(&self) -> &'static str {
        if self.mariadb { "mariadb" } else { "mysql" }
    }

    fn statement(&self, statement: &Statement) -> String {
        match statement {
            Statement::Insert {
                table,
                columns,
                rows,
                conflict,
                returning,
            } => {
                let mut out = format!("INSERT INTO {}", quote(table));
                let names: Vec<String> = columns.iter().map(|name| quote(name)).collect();
                let _ = write!(out, " ({})", names.join(", "));
                match rows {
                    Rows::Values(values) => {
                        let _ = write!(out, " VALUES ({})", self.values(values));
                        if !self.mariadb && matches!(conflict, Some(Conflict::Update { .. })) {
                            out.push_str(" AS \"excluded\"");
                        }
                    }
                    Rows::Defaults => out.push_str(" VALUES ()"),
                    Rows::Splice(index) => {
                        let _ = write!(out, " VALUES {}", self.value(&Value::Splice(*index)));
                    }
                    Rows::Select(select) => {
                        let _ = write!(out, " {}", self.select(select));
                    }
                }
                // MySQL takes any unique key as the conflict's. The id is
                // set to itself through `LAST_INSERT_ID` so that the row
                // updated is the one `RETURNING` reads.
                let keep_id = if !returning.is_empty() && !self.mariadb {
                    "\"id\" = LAST_INSERT_ID(\"id\")"
                } else {
                    ""
                };
                match conflict {
                    None => {}
                    Some(Conflict::Ignore) => {
                        let first = columns.first().map(|name| quote(name));
                        let set = if !keep_id.is_empty() {
                            keep_id.to_string()
                        } else {
                            let name = first.unwrap_or_else(|| "\"id\"".to_string());
                            format!("{name} = {name}")
                        };
                        let _ = write!(out, " ON DUPLICATE KEY UPDATE {set}");
                    }
                    Some(Conflict::Update { set, .. }) => {
                        let mut assignments = self.assignments(set);
                        if !keep_id.is_empty() {
                            assignments = format!("{keep_id}, {assignments}");
                        }
                        let _ = write!(out, " ON DUPLICATE KEY UPDATE {assignments}");
                    }
                }
                if !returning.is_empty() {
                    if self.mariadb {
                        let _ = write!(out, " RETURNING {}", self.values(returning));
                    } else {
                        let _ = write!(
                            out,
                            "{THEN}SELECT {} FROM {} WHERE \"id\" = LAST_INSERT_ID()",
                            self.values(returning),
                            quote(table)
                        );
                    }
                }
                out
            }
            Statement::Update {
                table,
                set,
                condition,
                returning,
            } => {
                let set = match set {
                    Assignments::Columns(set) => self.assignments(set),
                    Assignments::Splice(index) => self.value(&Value::Splice(*index)),
                };
                let mut out = format!("UPDATE {} SET {set}", quote(table));
                let condition = condition
                    .as_ref()
                    .map(|condition| self.condition(condition));
                if let Some(condition) = &condition {
                    let _ = write!(out, " WHERE {condition}");
                }
                if !returning.is_empty() {
                    let _ = write!(
                        out,
                        "{THEN}SELECT {} FROM {}",
                        self.values(returning),
                        quote(table)
                    );
                    if let Some(condition) = &condition {
                        let _ = write!(out, " WHERE {condition}");
                    }
                }
                out
            }
            Statement::Select(select) => self.select(select),
            Statement::Delete { table, condition } => {
                let mut out = format!("DELETE FROM {}", quote(table));
                if let Some(condition) = condition {
                    let _ = write!(out, " WHERE {}", self.condition(condition));
                }
                out
            }
        }
    }

    /// Both put `NULL` first going up and last going down, as asked.
    fn order(&self, keys: &[OrderKey]) -> String {
        keys.iter()
            .map(|key| {
                let direction = if key.descending { " DESC" } else { "" };
                format!("{}{direction}", self.value(&key.value))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn value(&self, value: &Value) -> String {
        match value {
            Value::Excluded(name) if self.mariadb => format!("VALUES({})", quote(name)),
            Value::Excluded(name) => format!("\"excluded\".{}", quote(name)),
            _ => value_text(self, value),
        }
    }

    /// `VEC_ToText` on MariaDB, `VECTOR_TO_STRING` on MySQL.
    fn vector_text(&self, column: &Value) -> String {
        let function = if self.mariadb {
            "VEC_ToText"
        } else {
            "VECTOR_TO_STRING"
        };
        format!("{function}({})", self.value(column))
    }

    /// MariaDB's own functions for cosine and Euclidean distances (which
    /// its vector index serves); plain SQL otherwise. The runtime binds a
    /// vector as the database's binary form, four bytes a number.
    fn distance(&self, column: &Value, distance: Distance, vector: &Value) -> String {
        match (self.mariadb, distance) {
            (true, Distance::Cosine) => format!(
                "VEC_DISTANCE_COSINE({}, {})",
                self.value(column),
                self.value(vector)
            ),
            (true, Distance::L2) => format!(
                "VEC_DISTANCE_EUCLIDEAN({}, {})",
                self.value(column),
                self.value(vector)
            ),
            _ => json_distance(
                &self.vector_text(column),
                distance,
                &self.vector_text(vector),
            ),
        }
    }

    fn condition(&self, condition: &Condition) -> String {
        match condition {
            // The rows are read into a table of their own: MySQL neither
            // reads the table a statement changes in a subquery nor takes
            // a `LIMIT` in an `IN`.
            Condition::InRows { value, rows } => format!(
                "{} IN (SELECT * FROM ({}) AS \"destrier_rows\")",
                self.value(value),
                self.value(rows)
            ),
            _ => condition_text(self, condition),
        }
    }

    // ----- Schemas -------------------------------------------------------

    fn column_type(&self, kind: Kind) -> String {
        match kind {
            Kind::Int => "BIGINT".to_string(),
            Kind::Float => "DOUBLE".to_string(),
            Kind::String => "TEXT".to_string(),
            Kind::Bool => "BOOLEAN".to_string(),
            Kind::Date => "DATE".to_string(),
            Kind::Instant => "DATETIME(6)".to_string(),
            // Lowercase text, as SQLite keeps it (spec item 147).
            Kind::Uuid => "CHAR(36)".to_string(),
            Kind::Vector(size) => format!("VECTOR({size})"),
            Kind::Decimal(places) => format!("DECIMAL(18, {places})"),
        }
    }

    /// On MariaDB, which allows one vector index a table and builds none
    /// for the inner product: the first indexed vector column of each
    /// table by cosine or Euclidean distance. MySQL's come only with
    /// HeatWave: none.
    fn vector_indexes(&self, schema: &Schema) -> Vec<(String, String, Distance)> {
        let mut indexes = Vec::new();
        if !self.mariadb {
            return indexes;
        }
        for table in &schema.tables {
            let found = table.columns.iter().find(|column| {
                matches!(column.vector_index, Some(Distance::Cosine | Distance::L2))
            });
            if let Some(column) = found {
                indexes.push((
                    table.sql.clone(),
                    column.name.clone(),
                    column.vector_index.expect("indexed"),
                ));
            }
        }
        indexes
    }

    fn create_vector_index(&self, table: &str, column: &str, distance: Distance) -> String {
        let word = if distance == Distance::L2 {
            "euclidean"
        } else {
            "cosine"
        };
        format!(
            "CREATE VECTOR INDEX IF NOT EXISTS {} ON {} ({}) DISTANCE={word}",
            quote(&vector_index_name(table, column, distance)),
            quote(table),
            quote(column)
        )
    }

    fn drop_vector_index(&self, table: &str, column: &str, distance: Distance) -> String {
        format!(
            "DROP INDEX IF EXISTS {} ON {}",
            quote(&vector_index_name(table, column, distance)),
            quote(table)
        )
    }

    fn id_column(&self) -> &'static str {
        "BIGINT AUTO_INCREMENT PRIMARY KEY"
    }

    fn create_table(&self, schema: &Schema, index: usize) -> String {
        let table = &schema.tables[index];
        let mut parts: Vec<String> = table
            .columns
            .iter()
            .map(|column| self.definition(schema, index, column))
            .collect();
        for columns in &table.unique_together {
            let names: Vec<String> = columns.iter().map(|name| quote(name)).collect();
            parts.push(format!("UNIQUE ({})", names.join(", ")));
        }
        for column in &table.columns {
            if let Some(reference) = foreign_key(schema, column) {
                parts.push(reference);
            }
        }
        format!(
            "CREATE TABLE {} ({}){TABLE_OPTIONS}",
            quote(&table.sql),
            parts.join(", ")
        )
    }

    /// A column for `ADD COLUMN`: its reference is added after it.
    fn column_definition(&self, schema: &Schema, column: &TableColumn) -> String {
        let index = schema
            .tables
            .iter()
            .position(|table| {
                table
                    .columns
                    .iter()
                    .any(|found| std::ptr::eq(found, column))
            })
            .unwrap_or(usize::MAX);
        self.definition(schema, index, column)
    }

    fn create_trigger(&self, schema: &Schema, index: usize) -> Vec<String> {
        let trigger = &schema.triggers[index];
        let (timing, event) = trigger_timing(schema, index);
        vec![format!(
            "CREATE TRIGGER {} {timing} {event} ON {} FOR EACH ROW BEGIN {}END",
            quote(&trigger.name),
            quote(&schema.tables[trigger.table].sql),
            trigger_body(schema, index)
        )]
    }

    fn drop_trigger(&self, schema: &Schema, index: usize) -> Vec<String> {
        vec![format!(
            "DROP TRIGGER IF EXISTS {}",
            quote(&schema.triggers[index].name)
        )]
    }

    /// Each step in place, with `ALTER TABLE`, inside the views and
    /// triggers, which are made again for the whole file.
    fn migration(&self, change: &Change) -> Vec<String> {
        let mut statements = self.drop_views_and_triggers(change.start);
        for sql in &change.links.dropped {
            statements.push(format!("DROP TABLE {}", quote(sql)));
        }
        for (before, after, step) in &change.steps {
            statements.extend(self.step(before, after, step));
        }
        let (start, end) = (change.start, change.end);
        for link in &change.links.links {
            match *link {
                Link::Made(index) => statements.push(self.create_table(end, index)),
                Link::Kept { old, new } => {
                    let (old, table) = (&start.tables[old], &end.tables[new]);
                    if old.sql != table.sql {
                        statements.push(format!(
                            "ALTER TABLE {} RENAME TO {}",
                            quote(&old.sql),
                            quote(&table.sql)
                        ));
                    }
                    for (before, after) in old.columns.iter().zip(&table.columns) {
                        if before.name != after.name {
                            statements.push(format!(
                                "ALTER TABLE {} RENAME COLUMN {} TO {}",
                                quote(&table.sql),
                                quote(&before.name),
                                quote(&after.name)
                            ));
                        }
                    }
                }
            }
        }
        statements.extend(self.vector_index_changes(change));
        statements.extend(self.view_statements(end));
        statements.extend(self.trigger_statements(end));
        statements
    }

    fn catalog_check(&self, schema: &Schema) -> Option<(String, String)> {
        Some(self.catalog(schema))
    }
}

/// A table's `FOREIGN KEY` for a column that refers to a row.
fn foreign_key(schema: &Schema, column: &TableColumn) -> Option<String> {
    let reference = column.reference.as_ref()?;
    Some(format!(
        "FOREIGN KEY ({}) REFERENCES {} (\"id\") ON DELETE {}",
        quote(&column.name),
        quote(&schema.tables[reference.table].sql),
        on_delete_sql(reference.on_delete)
    ))
}

/// Whether a column of the table is indexed by a unique key, so that it
/// cannot be `TEXT`.
fn keyed(schema: &Schema, table: usize, column: &TableColumn) -> bool {
    column.unique
        || schema.tables.get(table).is_some_and(|table| {
            table
                .unique_together
                .iter()
                .any(|columns| columns.contains(&column.name))
        })
}

impl Mysql {
    /// A column's type, `VARCHAR(255)` for keyed text.
    fn type_of(&self, schema: &Schema, table: usize, column: &TableColumn) -> String {
        if column.kind == Kind::String && keyed(schema, table, column) {
            "VARCHAR(255)".to_string()
        } else {
            self.column_type(column.kind)
        }
    }

    /// A column without its reference (a table constraint instead).
    fn definition(&self, schema: &Schema, table: usize, column: &TableColumn) -> String {
        let mut part = quote(&column.name);
        if column.name == "id" {
            part.push(' ');
            part.push_str(self.id_column());
            return part;
        }
        part.push(' ');
        part.push_str(&self.type_of(schema, table, column));
        if !column.optional {
            part.push_str(" NOT NULL");
        }
        if column.unique {
            part.push_str(" UNIQUE");
        }
        if let Some(default) = self.column_default(schema, table, column) {
            part.push_str(" DEFAULT ");
            part.push_str(&default);
        }
        part
    }

    /// A default value; MySQL takes one for `TEXT` only as an expression.
    fn column_default(
        &self,
        schema: &Schema,
        table: usize,
        column: &TableColumn,
    ) -> Option<String> {
        let value = self.default_value(column)?;
        if !self.mariadb && self.type_of(schema, table, column) == "TEXT" {
            Some(format!("({value})"))
        } else {
            Some(value)
        }
    }

    /// A column as `MODIFY COLUMN` gives it again: its type, whether it may
    /// be empty, its default.
    fn modified(&self, schema: &Schema, table: usize, column: &TableColumn) -> String {
        let mut part = format!(
            "{} {}",
            quote(&column.name),
            self.type_of(schema, table, column)
        );
        if !column.optional {
            part.push_str(" NOT NULL");
        }
        if let Some(default) = self.column_default(schema, table, column) {
            part.push_str(" DEFAULT ");
            part.push_str(&default);
        }
        part
    }

    /// The statement that drops what of `table`'s keys `kind` names on the
    /// column (`f` its foreign key, `u` its unique key), whatever the
    /// server named it: a query giving the statements (after [`EACH`]).
    fn drop_key(&self, table: &str, column: &str, kind: char) -> String {
        let text = |value: &str| format!("'{}'", value.replace('\'', "''"));
        let alter = format!("ALTER TABLE {} ", quote(table)).replace('\'', "''");
        if kind == 'f' {
            format!(
                "{EACH}SELECT DISTINCT CONCAT('{alter}DROP FOREIGN KEY \"', CONSTRAINT_NAME, '\"') \
                 FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = DATABASE() \
                 AND TABLE_NAME = {} AND COLUMN_NAME = {} AND REFERENCED_TABLE_NAME IS NOT NULL",
                text(table),
                text(column)
            )
        } else {
            format!(
                "{EACH}SELECT CONCAT('{alter}DROP INDEX \"', INDEX_NAME, '\"') \
                 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() \
                 AND TABLE_NAME = {} AND NON_UNIQUE = 0 AND INDEX_NAME <> 'PRIMARY' \
                 GROUP BY INDEX_NAME HAVING COUNT(*) = 1 AND MAX(COLUMN_NAME) = {}",
                text(table),
                text(column)
            )
        }
    }

    /// What one step does, from the schema before it to the one after it.
    fn step(&self, before: &Schema, after: &Schema, step: &MigrationStep) -> Vec<String> {
        let (first, then) = self.translation_step(before, after, step);
        let mut statements = first;
        statements.extend(self.table_step(before, after, step));
        statements.extend(then);
        statements
    }

    /// What one step does to the translation table of the table it
    /// changes: the statements before the table's own and after them.
    fn translation_step(
        &self,
        before: &Schema,
        after: &Schema,
        step: &MigrationStep,
    ) -> (Vec<String>, Vec<String>) {
        let (old_name, new_name) = match &step.kind {
            StepKind::CreateTable(table) => (None, Some(&table.name.name)),
            StepKind::DropTable(name) => (Some(&name.name), None),
            StepKind::RenameTable { from, to } => (Some(&from.name), Some(&to.name)),
            StepKind::AddColumn { table, .. }
            | StepKind::DropColumn { table, .. }
            | StepKind::RenameColumn { table, .. }
            | StepKind::ChangeColumn { table, .. } => (Some(&table.name), Some(&table.name)),
            _ => (None, None),
        };
        let translation = |schema: &Schema, name: Option<&String>| {
            let (_, table) = schema_table(schema, name?)?;
            table.translation
        };
        let old = translation(before, old_name).map(|index| &before.tables[index]);
        let new_index = translation(after, new_name);
        let new = new_index.map(|index| &after.tables[index]);
        let mut first = Vec::new();
        let mut then = Vec::new();
        match (old, new) {
            (None, Some(_)) => then.push(self.create_table(after, new_index.expect("present"))),
            (Some(old), None) => first.push(format!("DROP TABLE {}", quote(&old.sql))),
            (Some(old), Some(new)) => {
                let new_index = new_index.expect("present");
                if old.sql != new.sql {
                    then.push(format!(
                        "ALTER TABLE {} RENAME TO {}",
                        quote(&old.sql),
                        quote(&new.sql)
                    ));
                }
                let alter = format!("ALTER TABLE {}", quote(&new.sql));
                let renamed = match &step.kind {
                    StepKind::RenameColumn { from, to, .. }
                        if old.column(&from.name).is_some() && new.column(&to.name).is_some() =>
                    {
                        then.push(format!(
                            "{alter} RENAME COLUMN {} TO {}",
                            quote(&from.name),
                            quote(&to.name)
                        ));
                        Some((from.name.clone(), to.name.clone()))
                    }
                    _ => None,
                };
                for column in &old.columns {
                    let kept = new.column(&column.name).is_some()
                        || renamed
                            .as_ref()
                            .is_some_and(|(from, _)| *from == column.name);
                    if !kept {
                        then.push(format!("{alter} DROP COLUMN {}", quote(&column.name)));
                    }
                }
                for column in &new.columns {
                    let had = old.column(&column.name).is_some()
                        || renamed.as_ref().is_some_and(|(_, to)| *to == column.name);
                    if !had {
                        then.push(format!(
                            "{alter} ADD COLUMN {}",
                            self.definition(after, new_index, column)
                        ));
                    }
                }
            }
            (None, None) => {}
        }
        (first, then)
    }

    /// What one step does to the table it names.
    fn table_step(&self, before: &Schema, after: &Schema, step: &MigrationStep) -> Vec<String> {
        let mut statements = Vec::new();
        match &step.kind {
            StepKind::CreateTable(table) => {
                if let Some((index, _)) = schema_table(after, &table.name.name) {
                    statements.push(self.create_table(after, index));
                }
            }
            StepKind::DropTable(name) => {
                if let Some((_, table)) = schema_table(before, &name.name) {
                    statements.push(format!("DROP TABLE {}", quote(&table.sql)));
                }
            }
            StepKind::RenameTable { from, to } => {
                if let (Some((_, old)), Some((_, new))) = (
                    schema_table(before, &from.name),
                    schema_table(after, &to.name),
                ) && old.sql != new.sql
                {
                    statements.push(format!(
                        "ALTER TABLE {} RENAME TO {}",
                        quote(&old.sql),
                        quote(&new.sql)
                    ));
                }
            }
            StepKind::AddColumn { table, column, .. } => {
                if let Some((index, found)) = schema_table(after, &table.name)
                    && let Some(added) = sql_column(found, &column.field.name.name)
                {
                    let alter = format!("ALTER TABLE {}", quote(&found.sql));
                    statements.push(format!(
                        "{alter} ADD COLUMN {}",
                        self.definition(after, index, added)
                    ));
                    if let Some(key) = foreign_key(after, added) {
                        statements.push(format!("{alter} ADD {key}"));
                    }
                }
            }
            StepKind::DropColumn { table, column } => {
                if let Some((_, found)) = schema_table(before, &table.name)
                    && let Some(dropped) = sql_column(found, &column.name)
                {
                    if dropped.reference.is_some() {
                        statements.push(self.drop_key(&found.sql, &dropped.name, 'f'));
                    }
                    statements.push(format!(
                        "ALTER TABLE {} DROP COLUMN {}",
                        quote(&found.sql),
                        quote(&dropped.name)
                    ));
                }
            }
            StepKind::RenameColumn { table, from, to } => {
                if let (Some((_, old_table)), Some((_, new_table))) = (
                    schema_table(before, &table.name),
                    schema_table(after, &table.name),
                ) && let (Some(old), Some(new)) = (
                    sql_column(old_table, &from.name),
                    sql_column(new_table, &to.name),
                ) {
                    statements.push(format!(
                        "ALTER TABLE {} RENAME COLUMN {} TO {}",
                        quote(&new_table.sql),
                        quote(&old.name),
                        quote(&new.name)
                    ));
                }
            }
            StepKind::ChangeColumn { table, column } => {
                let name = &column.field.name.name;
                if let (Some((old_index, old_table)), Some((new_index, new_table))) = (
                    schema_table(before, &table.name),
                    schema_table(after, &table.name),
                ) && let (Some(old), Some(new)) =
                    (sql_column(old_table, name), sql_column(new_table, name))
                {
                    let alter = format!("ALTER TABLE {}", quote(&new_table.sql));
                    let target = quote(&new.name);
                    if old.unique && !new.unique {
                        statements.push(self.drop_key(&new_table.sql, &new.name, 'u'));
                    }
                    if self.modified(before, old_index, old) != self.modified(after, new_index, new)
                    {
                        statements.push(format!(
                            "{alter} MODIFY COLUMN {}",
                            self.modified(after, new_index, new)
                        ));
                    }
                    if !old.unique && new.unique {
                        statements.push(format!("{alter} ADD UNIQUE ({target})"));
                    }
                    let old_action = old.reference.as_ref().map(|reference| reference.on_delete);
                    let new_action = new.reference.as_ref().map(|reference| reference.on_delete);
                    if old_action != new_action
                        && let Some(key) = foreign_key(after, new)
                    {
                        statements.push(self.drop_key(&new_table.sql, &new.name, 'f'));
                        statements.push(format!("{alter} ADD {key}"));
                    }
                }
            }
            StepKind::MoveColumn { .. }
            | StepKind::CreateView(_)
            | StepKind::DropView(_)
            | StepKind::CreateTrigger(_)
            | StepKind::DropTrigger(_) => {}
        }
        statements
    }

    /// How an existing database is compared with the schema: a query giving
    /// one line per declared table and view that exists, column, key,
    /// reference and trigger, and the lines this schema gives (in any
    /// order). No `relation` line means the database is empty.
    fn catalog(&self, schema: &Schema) -> (String, String) {
        let text = |value: &str| format!("'{}'", value.replace('\'', "''"));
        let mut names: Vec<String> = schema.tables.iter().map(|table| text(&table.sql)).collect();
        names.extend(schema.views.iter().map(|view| text(&view.sql)));
        if names.is_empty() {
            names.push("NULL".to_string());
        }
        let names = names.join(", ");
        let tables = format!("TABLE_SCHEMA = DATABASE() AND TABLE_NAME IN ({names})");
        let query = format!(
            "SELECT CONCAT('relation ', TABLE_NAME, ' ', IF(TABLE_TYPE = 'VIEW', 'v', 'r')) FROM \
             information_schema.TABLES WHERE {tables} \
             UNION ALL SELECT CONCAT('column ', c.TABLE_NAME, '.', c.COLUMN_NAME, ' ', \
             IF(c.DATA_TYPE = 'varchar', CONCAT('varchar(', c.CHARACTER_MAXIMUM_LENGTH, ')'), \
             IF(c.DATA_TYPE = 'datetime', CONCAT('datetime(', c.DATETIME_PRECISION, ')'), \
             IF(c.DATA_TYPE = 'vector', c.COLUMN_TYPE, c.DATA_TYPE))), \
             IF(c.IS_NULLABLE = 'NO', ' not null', '')) FROM information_schema.COLUMNS c \
             JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND \
             t.TABLE_NAME = c.TABLE_NAME AND t.TABLE_TYPE <> 'VIEW' \
             WHERE c.TABLE_SCHEMA = DATABASE() AND c.TABLE_NAME IN ({names}) \
             UNION ALL SELECT CONCAT(IF(INDEX_NAME = 'PRIMARY', 'primary ', 'unique '), TABLE_NAME, \
             ' (', GROUP_CONCAT(COLUMN_NAME ORDER BY COLUMN_NAME SEPARATOR ','), ')') FROM \
             information_schema.STATISTICS WHERE {tables} AND NON_UNIQUE = 0 \
             GROUP BY TABLE_NAME, INDEX_NAME \
             UNION ALL SELECT CONCAT('foreign ', k.TABLE_NAME, ' (', k.COLUMN_NAME, ') ', \
             k.REFERENCED_TABLE_NAME, ' ', r.DELETE_RULE) FROM information_schema.KEY_COLUMN_USAGE k \
             JOIN information_schema.REFERENTIAL_CONSTRAINTS r ON r.CONSTRAINT_SCHEMA = \
             k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = \
             k.TABLE_NAME WHERE k.TABLE_SCHEMA = DATABASE() AND k.TABLE_NAME IN ({names}) AND \
             k.REFERENCED_TABLE_NAME IS NOT NULL \
             UNION ALL SELECT CONCAT('trigger ', EVENT_OBJECT_TABLE, ' ', TRIGGER_NAME, ' ', \
             ACTION_TIMING, ' ', EVENT_MANIPULATION) FROM information_schema.TRIGGERS WHERE \
             EVENT_OBJECT_SCHEMA = DATABASE() AND EVENT_OBJECT_TABLE IN ({names})"
        );
        let mut lines = Vec::new();
        for (index, table) in schema.tables.iter().enumerate() {
            lines.push(format!("relation {} r", table.sql));
            for columns in &table.unique_together {
                let mut names = columns.clone();
                names.sort();
                lines.push(format!("unique {} ({})", table.sql, names.join(",")));
            }
            for column in &table.columns {
                let ty = match (column.kind, self.type_of(schema, index, column).as_str()) {
                    (_, "VARCHAR(255)") => "varchar(255)".to_string(),
                    (Kind::Int, _) => "bigint".to_string(),
                    (Kind::Float, _) => "double".to_string(),
                    (Kind::String, _) => "text".to_string(),
                    (Kind::Bool, _) => "tinyint".to_string(),
                    (Kind::Date, _) => "date".to_string(),
                    (Kind::Instant, _) => "datetime(6)".to_string(),
                    (Kind::Uuid, _) => "char(36)".to_string(),
                    (Kind::Vector(size), _) => format!("vector({size})"),
                    (Kind::Decimal(places), _) => format!("decimal(18,{places})"),
                };
                let not_null = if column.optional && column.name != "id" {
                    ""
                } else {
                    " not null"
                };
                lines.push(format!(
                    "column {}.{} {ty}{not_null}",
                    table.sql, column.name
                ));
                if column.name == "id" {
                    lines.push(format!("primary {} (id)", table.sql));
                }
                if column.unique {
                    lines.push(format!("unique {} ({})", table.sql, column.name));
                }
                if let Some(reference) = &column.reference {
                    let action = match reference.on_delete {
                        OnDelete::Cascade => "CASCADE",
                        OnDelete::Clear => "SET NULL",
                        OnDelete::Restrict => "RESTRICT",
                    };
                    lines.push(format!(
                        "foreign {} ({}) {} {action}",
                        table.sql, column.name, schema.tables[reference.table].sql
                    ));
                }
            }
        }
        for view in &schema.views {
            lines.push(format!("relation {} v", view.sql));
        }
        for trigger in &schema.triggers {
            let event = match trigger.event {
                Operation::Insert => "INSERT",
                Operation::Delete => "DELETE",
                _ => "UPDATE",
            };
            lines.push(format!(
                "trigger {} {} {} {event}",
                schema.tables[trigger.table].sql,
                trigger.name,
                if trigger.before { "BEFORE" } else { "AFTER" }
            ));
        }
        lines.sort();
        (query, lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert() -> Statement {
        Statement::Insert {
            table: "user".into(),
            columns: vec!["name".into()],
            rows: Rows::Values(vec![Value::Numbered(1)]),
            conflict: None,
            returning: vec![column(None, "id"), column(None, "name")],
        }
    }

    #[test]
    fn returning_is_read_back_on_mysql() {
        assert_eq!(
            MARIADB.statement(&insert()),
            "INSERT INTO \"user\" (\"name\") VALUES ($1) RETURNING \"id\", \"name\""
        );
        assert_eq!(
            MYSQL.statement(&insert()),
            "INSERT INTO \"user\" (\"name\") VALUES ($1)\u{1d}SELECT \"id\", \"name\" FROM \"user\" WHERE \"id\" = LAST_INSERT_ID()"
        );
    }

    #[test]
    fn upserts_and_changed_rows() {
        let upsert = Statement::Insert {
            table: "t".into(),
            columns: vec!["k".into(), "v".into()],
            rows: Rows::Values(vec![Value::Numbered(1), Value::Numbered(2)]),
            conflict: Some(Conflict::Update {
                key: vec!["k".into()],
                set: vec![("v".into(), Value::Excluded("v".into()))],
            }),
            returning: Vec::new(),
        };
        assert_eq!(
            MYSQL.statement(&upsert),
            "INSERT INTO \"t\" (\"k\", \"v\") VALUES ($1, $2) AS \"excluded\" ON DUPLICATE KEY UPDATE \"v\" = \"excluded\".\"v\""
        );
        assert_eq!(
            MARIADB.statement(&upsert),
            "INSERT INTO \"t\" (\"k\", \"v\") VALUES ($1, $2) ON DUPLICATE KEY UPDATE \"v\" = VALUES(\"v\")"
        );
        let delete = Statement::Delete {
            table: "t".into(),
            condition: Some(Condition::InRows {
                value: column(None, "id"),
                rows: Value::Splice(0),
            }),
        };
        assert_eq!(
            MYSQL.statement(&delete),
            "DELETE FROM \"t\" WHERE \"id\" IN (SELECT * FROM (\u{2}0\u{3}) AS \"destrier_rows\")"
        );
    }
}
