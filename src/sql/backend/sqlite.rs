//! SQLite, bundled in the runtime. Its connections make `LIKE` care about
//! case, as on Postgres, and give `lower` the runtime's Unicode lowercase,
//! so the shared spelling of statements holds.

use super::{Backend, trigger_body, trigger_timing};
use crate::sql::analyze::Kind;
use crate::sql::migrate::{Change, Followed, Link, schema_table, sql_column};
use crate::sql::query::{Conflict, Rows, Value};
use crate::sql::schema::{self, Schema, quote};
use std::fmt::Write;

pub struct Sqlite;

/// Separates an insert from the select the runtime runs after it, whose
/// row is the result (`RETURNING`).
const THEN: char = '\u{1d}';

impl Backend for Sqlite {
    fn indexes_query(&self, tables: &[String]) -> String {
        format!(
            "SELECT name, tbl_name FROM sqlite_master WHERE type = 'index' AND name LIKE {} AND tbl_name IN ({})",
            super::prefix_pattern(),
            super::text_list(tables)
        )
    }

    fn driver(&self) -> &'static str {
        "sqlite"
    }

    fn column_type(&self, kind: Kind) -> String {
        match kind {
            Kind::Int | Kind::Bool => "INTEGER",
            Kind::Float => "REAL",
            // Kept as a number (NUMERIC affinity), 15 digits of it exactly.
            Kind::Decimal(places) => return format!("DECIMAL(18, {places})"),
            // A vector as its text, `[1,2.5,3]`.
            Kind::String | Kind::Date | Kind::Instant | Kind::Uuid | Kind::Vector(_) => "TEXT",
        }
        .to_string()
    }

    fn id_column(&self) -> &'static str {
        "INTEGER PRIMARY KEY"
    }

    /// A vector's text has its column's number of dimensions.
    fn column_check(&self, column: &crate::sql::schema::TableColumn) -> Option<String> {
        let Kind::Vector(size) = column.kind else {
            return None;
        };
        Some(format!(
            "CHECK (json_array_length({}) = {size})",
            quote(&column.name)
        ))
    }

    /// One row inserted gives back its row read right after (the select
    /// after \x1d, see `sqlite_execute_gated` in runtime/sql.c) rather
    /// than through `RETURNING`, which SQLite runs as a trigger: it fills a
    /// table of its own and opens a statement journal for every insert,
    /// four times the cost of the insert itself. An insert that may add no
    /// row (a conflict clause) or several (rows of a select) keeps
    /// `RETURNING`.
    fn insert_returning(
        &self,
        out: &mut String,
        table: &str,
        rows: &Rows,
        conflict: &Option<Conflict>,
        returning: &[Value],
    ) {
        if returning.is_empty() {
            return;
        }
        if conflict.is_some() || matches!(rows, Rows::Select(_)) {
            self.returning(out, returning);
            return;
        }
        let _ = write!(
            out,
            "{THEN}SELECT {} FROM {} WHERE \"id\" = last_insert_rowid()",
            self.values(returning),
            quote(table)
        );
    }

    fn bool_literal(&self, value: bool) -> &'static str {
        if value { "1" } else { "0" }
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

    /// SQLite changes little of a table in place: the tables whose text
    /// changed are built again, for the whole file at once.
    fn migration(&self, change: &Change) -> Vec<String> {
        rebuild(change)
    }
}

/// The link tables of relations after the other tables: those made, and
/// those built again when their text changed.
fn link_tables(change: &Change) -> Vec<String> {
    let (start, end) = (change.start, change.end);
    let mut statements = Vec::new();
    for link in &change.links.links {
        let (old_index, index) = match *link {
            Link::Made(index) => {
                statements.push(Sqlite.create_table(end, index));
                continue;
            }
            Link::Kept { old, new } => (old, new),
        };
        let (old, table) = (&start.tables[old_index], &end.tables[index]);
        let text = Sqlite.create_table(end, index);
        if text == Sqlite.create_table(start, old_index) {
            continue;
        }
        let rebuild = "destrier_rebuild";
        let prefix = format!("CREATE TABLE {} ", quote(&table.sql));
        let body = text.strip_prefix(&prefix).unwrap_or(&text);
        let names = |table: &schema::Table| {
            table
                .columns
                .iter()
                .map(|column| quote(&column.name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        statements.extend([
            format!("CREATE TABLE {} {body}", quote(rebuild)),
            format!(
                "INSERT INTO {} ({}) SELECT {} FROM {}",
                quote(rebuild),
                names(table),
                names(old),
                quote(&old.sql)
            ),
            format!("DROP TABLE {}", quote(&old.sql)),
            format!(
                "ALTER TABLE {} RENAME TO {}",
                quote(rebuild),
                quote(&table.sql)
            ),
        ]);
    }
    statements
}

/// What a file does on SQLite, from the schema it starts from to the one
/// it ends with: tables whose text changed are built again.
fn rebuild(change: &Change) -> Vec<String> {
    let (start, end) = (change.start, change.end);
    let followed = &change.followed;
    let links = &change.links;
    let mut statements = Sqlite.drop_views_and_triggers(start);
    // A translation table follows its table: it is kept when its table
    // is and had one, and its columns follow the translated ones.
    let mut followed = followed.to_vec();
    for table in &end.tables {
        let Some(main) = table.translation_of else {
            continue;
        };
        let main_table = &end.tables[main];
        let Some(follow) = followed
            .iter()
            .find(|follow| follow.name == main_table.short)
            .cloned()
        else {
            continue;
        };
        let origin = follow
            .origin
            .as_deref()
            .and_then(|origin| schema_table(start, origin))
            .and_then(|(_, old)| old.translation)
            .map(|index| start.tables[index].short.clone());
        let mut columns = vec![
            ("row".to_string(), Some("row".to_string())),
            ("language".to_string(), Some("language".to_string())),
        ];
        columns.extend(
            follow
                .columns
                .iter()
                .filter(|(name, _)| {
                    main_table
                        .translated
                        .iter()
                        .any(|column| column.name == *name)
                })
                .cloned(),
        );
        followed.push(Followed {
            name: table.short.clone(),
            origin,
            columns,
        });
    }
    let followed = followed.as_slice();
    statements.extend(
        links
            .dropped
            .iter()
            .map(|sql| format!("DROP TABLE {}", quote(sql))),
    );
    let kept: Vec<&str> = followed
        .iter()
        .filter_map(|table| table.origin.as_deref())
        .collect();
    // Translation tables first, before the tables they refer to.
    let mut dropped: Vec<&schema::Table> = start.tables.iter().collect();
    dropped.sort_by_key(|table| table.translation_of.is_none());
    for table in dropped {
        if table.made_for.is_none() && !kept.contains(&table.short.as_str()) {
            statements.push(format!("DROP TABLE {}", quote(&table.sql)));
        }
    }
    let mut created = Vec::new();
    for (index, table) in end.tables.iter().enumerate() {
        let Some(follow) = followed.iter().find(|follow| follow.name == table.short) else {
            continue;
        };
        let Some(origin) = &follow.origin else {
            created.push(Sqlite.create_table(end, index));
            continue;
        };
        let Some((old_index, old)) = schema_table(start, origin) else {
            continue;
        };
        let text = Sqlite.create_table(end, index);
        if text == Sqlite.create_table(start, old_index) {
            continue;
        }
        let rebuild = "destrier_rebuild";
        let prefix = format!("CREATE TABLE {} ", quote(&table.sql));
        let body = text.strip_prefix(&prefix).unwrap_or(&text);
        statements.push(format!("CREATE TABLE {} {body}", quote(rebuild)));
        let mut targets = Vec::new();
        let mut sources = Vec::new();
        for column in &table.columns {
            let source = if column.name == "id" {
                Some("id".to_string())
            } else {
                let field = column
                    .reference
                    .as_ref()
                    .map_or(column.name.as_str(), |reference| reference.name.as_str());
                follow
                    .columns
                    .iter()
                    .find(|(name, _)| name == field)
                    .and_then(|(_, origin)| origin.as_ref())
                    .and_then(|origin| sql_column(old, origin))
                    .map(|column| column.name.clone())
            };
            if let Some(source) = source {
                targets.push(quote(&column.name));
                sources.push(quote(&source));
            }
        }
        statements.push(format!(
            "INSERT INTO {} ({}) SELECT {} FROM {}",
            quote(rebuild),
            targets.join(", "),
            sources.join(", "),
            quote(&old.sql)
        ));
        statements.push(format!("DROP TABLE {}", quote(&old.sql)));
        statements.push(format!(
            "ALTER TABLE {} RENAME TO {}",
            quote(rebuild),
            quote(&table.sql)
        ));
    }
    statements.extend(created);
    statements.extend(link_tables(change));
    statements.extend(Sqlite.view_statements(end));
    statements.extend(Sqlite.trigger_statements(end));
    statements
}
