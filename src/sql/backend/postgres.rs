//! Postgres, spoken to over its wire protocol by the runtime.

use super::{Backend, has_vectors, on_delete_sql, trigger_body, trigger_timing, vector_index_name};
use crate::sql::analyze::{Kind, Operation};
use crate::sql::indexes::Key;
use crate::sql::migrate::{Change, Link, schema_table, sql_column};
use crate::sql::query::{Distance, Total, Value};
use crate::sql::schema::{Schema, Table, quote};
use crate::syntax::{MigrationStep, OnDelete, StepKind, UniqueKey};

pub struct Postgres;

impl Backend for Postgres {
    /// Postgres adds Ints up as `numeric`, and gives their average so.
    fn total(&self, total: Total, kind: Kind) -> String {
        match (total, kind) {
            (Total::Sum, Kind::Int) => "CAST(SUM(\"v\") AS BIGINT)".to_string(),
            (Total::Average, Kind::Int) => "AVG(CAST(\"v\" AS DOUBLE PRECISION))".to_string(),
            _ => format!("{}(\"v\")", total.function()),
        }
    }

    fn indexes_query(&self, tables: &[String]) -> String {
        format!(
            "SELECT indexname, tablename FROM pg_indexes WHERE schemaname = current_schema() AND indexname LIKE {} AND tablename IN ({})",
            super::prefix_pattern(),
            super::text_list(tables)
        )
    }

    fn driver(&self) -> &'static str {
        "postgres"
    }

    /// Postgres sorts `NULL` last going up and first going down, the other
    /// way from the orders Destrier asks for (none first going up, see
    /// [`Backend::order`]). A column that may be none says where its
    /// `NULL`s go, so that the index gives rows in the order's own order,
    /// read forwards or backwards, with no sort after it (spec item 162).
    fn index_key(&self, table: &Table, key: &Key) -> String {
        let column = quote(&key.name);
        let optional = table
            .columns
            .iter()
            .any(|column| column.name == key.name && column.optional);
        match (key.descending, optional) {
            (false, false) => column,
            (true, false) => format!("{column} DESC"),
            (false, true) => format!("{column} NULLS FIRST"),
            (true, true) => format!("{column} DESC NULLS LAST"),
        }
    }

    /// `ILIKE`, which ignores case by itself (and can use a trigram index,
    /// where `lower(column)` needs an index on that expression).
    fn like(&self, value: &Value, pattern: &Value, ignore_case: bool) -> String {
        format!(
            "{} {} {} ESCAPE '\\'",
            self.value(value),
            if ignore_case { "ILIKE" } else { "LIKE" },
            self.value(pattern)
        )
    }

    /// pgvector's operators, the vector given as text.
    fn distance(&self, column: &Value, distance: Distance, vector: &Value) -> String {
        let operator = match distance {
            Distance::Cosine => "<=>",
            Distance::L2 => "<->",
            Distance::InnerProduct => "<#>",
        };
        format!(
            "({} {operator} {}::vector)",
            self.value(column),
            self.value(vector)
        )
    }

    fn column_type(&self, kind: Kind) -> String {
        match kind {
            Kind::Int => "BIGINT".to_string(),
            Kind::Float => "DOUBLE PRECISION".to_string(),
            Kind::String => "TEXT".to_string(),
            Kind::Bool => "BOOLEAN".to_string(),
            Kind::Date => "DATE".to_string(),
            Kind::Instant => "TIMESTAMPTZ".to_string(),
            Kind::Uuid => "UUID".to_string(),
            Kind::Vector(size) => format!("vector({size})"),
            Kind::Decimal(places) => format!("NUMERIC(18, {places})"),
        }
    }

    /// pgvector, for vector columns.
    fn setup(&self, schema: &Schema) -> Vec<String> {
        if has_vectors(schema) {
            vec!["CREATE EXTENSION IF NOT EXISTS vector".to_string()]
        } else {
            Vec::new()
        }
    }

    /// An HNSW index for each vector column declared with `(index)`.
    fn vector_indexes(&self, schema: &Schema) -> Vec<(String, String, Distance)> {
        let mut indexes = Vec::new();
        for table in &schema.tables {
            for column in &table.columns {
                if let Some(distance) = column.vector_index {
                    indexes.push((table.sql.clone(), column.name.clone(), distance));
                }
            }
        }
        indexes
    }

    fn create_vector_index(&self, table: &str, column: &str, distance: Distance) -> String {
        let operators = match distance {
            Distance::Cosine => "vector_cosine_ops",
            Distance::L2 => "vector_l2_ops",
            Distance::InnerProduct => "vector_ip_ops",
        };
        format!(
            "CREATE INDEX IF NOT EXISTS {} ON {} USING hnsw ({} {operators})",
            quote(&vector_index_name(table, column, distance)),
            quote(table),
            quote(column)
        )
    }

    fn drop_vector_index(&self, table: &str, column: &str, distance: Distance) -> String {
        format!(
            "DROP INDEX IF EXISTS {}",
            quote(&vector_index_name(table, column, distance))
        )
    }

    fn id_column(&self) -> &'static str {
        "BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY"
    }

    /// A function running the statements, and the trigger calling it.
    fn create_trigger(&self, schema: &Schema, index: usize) -> Vec<String> {
        let trigger = &schema.triggers[index];
        let (timing, event) = trigger_timing(schema, index);
        let function = format!("{}_function", trigger.name);
        vec![
            format!(
                "CREATE FUNCTION {}() RETURNS trigger LANGUAGE plpgsql AS $destrier${}$destrier$",
                quote(&function),
                function_body(&trigger_body(schema, index))
            ),
            format!(
                "CREATE TRIGGER {} {timing} {event} ON {} FOR EACH ROW EXECUTE FUNCTION {}()",
                quote(&trigger.name),
                quote(&schema.tables[trigger.table].sql),
                quote(&function)
            ),
        ]
    }

    fn drop_trigger(&self, schema: &Schema, index: usize) -> Vec<String> {
        let trigger = &schema.triggers[index];
        vec![
            format!(
                "DROP TRIGGER IF EXISTS {} ON {}",
                quote(&trigger.name),
                quote(&schema.tables[trigger.table].sql)
            ),
            format!(
                "DROP FUNCTION IF EXISTS {}()",
                quote(&format!("{}_function", trigger.name))
            ),
        ]
    }

    /// Each step in place, with `ALTER TABLE`, inside the views and
    /// triggers, which are made again for the whole file.
    fn migration(&self, change: &Change) -> Vec<String> {
        let mut statements = self.setup(change.end);
        statements.extend(self.drop_views_and_triggers(change.start));
        statements.extend(
            change
                .links
                .dropped
                .iter()
                .map(|sql| format!("DROP TABLE {}", quote(sql))),
        );
        for (before, after, step) in &change.steps {
            statements.extend(postgres_step(before, after, step));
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

/// The body of the function a trigger runs.
fn function_body(statements: &str) -> String {
    format!(" BEGIN {statements}IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; RETURN NEW; END ")
}

/// A `DO` block that drops the constraint of `kind` (`u` unique, `f`
/// foreign key) on exactly `columns` of `table`, in that order, whatever it
/// is named.
fn drop_constraint(table: &str, columns: &[&str], kind: char) -> String {
    let text = |value: &str| format!("'{}'", value.replace('\'', "''"));
    let relation = text(&quote(table));
    let numbers: Vec<String> = columns
        .iter()
        .map(|column| {
            format!(
                "(SELECT attnum FROM pg_attribute WHERE attrelid = {relation}::regclass AND attname = {})",
                text(column)
            )
        })
        .collect();
    format!(
        "DO $destrier$ DECLARE found text; BEGIN SELECT conname INTO found FROM pg_constraint \
         WHERE conrelid = {relation}::regclass AND contype = '{kind}' AND conkey = \
         ARRAY[{}]::smallint[]; \
         IF found IS NOT NULL THEN EXECUTE format('ALTER TABLE %I DROP CONSTRAINT %I', {}, found); \
         END IF; END $destrier$",
        numbers.join(", "),
        text(table)
    )
}

/// What one step does on Postgres, from the schema before it to the schema
/// after it. Views and triggers are recreated for the whole file instead.
fn postgres_step(before: &Schema, after: &Schema, step: &MigrationStep) -> Vec<String> {
    let (first, then) = translation_step(before, after, step);
    let mut statements = first;
    statements.extend(table_step(before, after, step));
    statements.extend(then);
    statements
}

/// What one step does to the translation table of the table it changes,
/// on Postgres: the statements before the table's own and after them.
fn translation_step(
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
        (None, Some(_)) => then.push(Postgres.create_table(after, new_index.expect("present"))),
        (Some(old), None) => first.push(format!("DROP TABLE {}", quote(&old.sql))),
        (Some(old), Some(new)) => {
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
                        Postgres.column_definition(after, column)
                    ));
                }
            }
        }
        (None, None) => {}
    }
    (first, then)
}

/// The columns of a table's `unique (a, b)`, in the order they were made.
fn key_of<'a>(table: &'a Table, key: &UniqueKey) -> Option<&'a Vec<String>> {
    let wanted: Vec<&str> = key
        .columns
        .iter()
        .filter_map(|name| sql_column(table, &name.name))
        .map(|column| column.name.as_str())
        .collect();
    table.unique_together.iter().find(|columns| {
        columns.len() == wanted.len() && columns.iter().all(|name| wanted.contains(&name.as_str()))
    })
}

/// What one step does to the table it names, on Postgres.
fn table_step(before: &Schema, after: &Schema, step: &MigrationStep) -> Vec<String> {
    let mut statements = Vec::new();
    match &step.kind {
        StepKind::CreateTable(table) => {
            if let Some((index, _)) = schema_table(after, &table.name.name) {
                statements.push(Postgres.create_table(after, index));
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
            if let Some((_, found)) = schema_table(after, &table.name)
                && let Some(added) = sql_column(found, &column.field.name.name)
            {
                statements.push(format!(
                    "ALTER TABLE {} ADD COLUMN {}",
                    quote(&found.sql),
                    Postgres.column_definition(after, added)
                ));
            }
        }
        StepKind::DropColumn { table, column } => {
            if let Some((_, found)) = schema_table(before, &table.name)
                && let Some(dropped) = sql_column(found, &column.name)
            {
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
            if let (Some((_, old_table)), Some((_, new_table))) = (
                schema_table(before, &table.name),
                schema_table(after, &table.name),
            ) && let (Some(old), Some(new)) =
                (sql_column(old_table, name), sql_column(new_table, name))
            {
                let alter = format!("ALTER TABLE {}", quote(&new_table.sql));
                let target = quote(&new.name);
                if old.optional && !new.optional {
                    statements.push(format!("{alter} ALTER COLUMN {target} SET NOT NULL"));
                }
                if !old.optional && new.optional {
                    statements.push(format!("{alter} ALTER COLUMN {target} DROP NOT NULL"));
                }
                if Postgres.default_value(old) != Postgres.default_value(new) {
                    statements.push(match Postgres.default_value(new) {
                        Some(default) => {
                            format!("{alter} ALTER COLUMN {target} SET DEFAULT {default}")
                        }
                        None => format!("{alter} ALTER COLUMN {target} DROP DEFAULT"),
                    });
                }
                if old.unique && !new.unique {
                    statements.push(drop_constraint(&new_table.sql, &[&new.name], 'u'));
                }
                if !old.unique && new.unique {
                    statements.push(format!("{alter} ADD UNIQUE ({target})"));
                }
                let old_action = old.reference.as_ref().map(|reference| reference.on_delete);
                let new_action = new.reference.as_ref().map(|reference| reference.on_delete);
                if old_action != new_action
                    && let Some(reference) = &new.reference
                {
                    statements.push(drop_constraint(&new_table.sql, &[&new.name], 'f'));
                    statements.push(format!(
                        "{alter} ADD FOREIGN KEY ({target}) REFERENCES {} (\"id\") ON DELETE {}",
                        quote(&after.tables[reference.table].sql),
                        on_delete_sql(reference.on_delete)
                    ));
                }
            }
        }
        StepKind::AddUnique { table, key } => {
            if let Some((_, found)) = schema_table(after, &table.name)
                && let Some(columns) = key_of(found, key)
            {
                let names: Vec<String> = columns.iter().map(|name| quote(name)).collect();
                statements.push(format!(
                    "ALTER TABLE {} ADD UNIQUE ({})",
                    quote(&found.sql),
                    names.join(", ")
                ));
            }
        }
        StepKind::DropUnique { table, key } => {
            if let Some((_, found)) = schema_table(before, &table.name)
                && let Some(columns) = key_of(found, key)
            {
                let names: Vec<&str> = columns.iter().map(String::as_str).collect();
                statements.push(drop_constraint(&found.sql, &names, 'u'));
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

impl Postgres {
    /// How an existing database is compared with the schema: a
    /// query describing the declared tables and views as they are, one line
    /// per column, key, unique column, reference, trigger and rule, and the
    /// description the schema gives. The query also counts the declared
    /// tables and views that exist: none means the database is empty.
    pub fn catalog(&self, schema: &Schema) -> (String, String) {
        let text = |value: &str| format!("('{}')", value.replace('\'', "''"));
        let mut names: Vec<String> = schema.tables.iter().map(|table| text(&table.sql)).collect();
        names.extend(schema.views.iter().map(|view| text(&view.sql)));
        if names.is_empty() {
            names.push("(NULL)".to_string());
        }
        let query = format!(
            "WITH relation AS (SELECT c.oid, c.relname, c.relkind FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = current_schema() AND c.relname IN (SELECT name FROM (VALUES {}) AS declared(name))) \
             SELECT (SELECT count(*) FROM relation), coalesce((SELECT string_agg(line, E'\\n' ORDER BY line COLLATE \"C\") FROM (\
             SELECT 'relation ' || relname || ' ' || relkind::text AS line FROM relation \
             UNION ALL SELECT 'column ' || r.relname || '.' || a.attname || ' ' || format_type(a.atttypid, a.atttypmod) \
             || CASE WHEN a.attnotnull THEN ' not null' ELSE '' END FROM relation r \
             JOIN pg_attribute a ON a.attrelid = r.oid WHERE r.relkind <> 'v' AND a.attnum > 0 AND NOT a.attisdropped \
             UNION ALL SELECT 'constraint ' || r.relname || ' ' || co.contype::text || ' (' || \
             (SELECT string_agg(a.attname, ',' ORDER BY a.attname) FROM pg_attribute a WHERE a.attrelid = r.oid AND a.attnum = ANY(co.conkey)) \
             || ')' || CASE WHEN co.contype = 'f' THEN ' ' || (SELECT relname FROM pg_class WHERE oid = co.confrelid) || ' ' || co.confdeltype::text ELSE '' END \
             FROM relation r JOIN pg_constraint co ON co.conrelid = r.oid WHERE co.contype IN ('p', 'u', 'f') \
             UNION ALL SELECT 'trigger ' || r.relname || ' ' || t.tgname || ' ' || t.tgtype::text || ' ' || p.proname || ' ' || p.prosrc \
             FROM relation r JOIN pg_trigger t ON t.tgrelid = r.oid JOIN pg_proc p ON p.oid = t.tgfoid WHERE NOT t.tgisinternal \
             UNION ALL SELECT 'rule ' || r.relname || ' ' || w.rulename FROM relation r \
             JOIN pg_rewrite w ON w.ev_class = r.oid WHERE w.rulename <> '_RETURN') AS lines), '')",
            names.join(", ")
        );
        let mut lines = Vec::new();
        for table in &schema.tables {
            lines.push(format!("relation {} r", table.sql));
            for columns in &table.unique_together {
                let mut names = columns.clone();
                names.sort();
                lines.push(format!("constraint {} u ({})", table.sql, names.join(",")));
            }
            for column in &table.columns {
                let ty = match column.kind {
                    Kind::Int => "bigint".to_string(),
                    Kind::Float => "double precision".to_string(),
                    Kind::String => "text".to_string(),
                    Kind::Bool => "boolean".to_string(),
                    Kind::Date => "date".to_string(),
                    Kind::Instant => "timestamp with time zone".to_string(),
                    Kind::Uuid => "uuid".to_string(),
                    Kind::Vector(size) => format!("vector({size})"),
                    Kind::Decimal(places) => format!("numeric(18,{places})"),
                };
                let not_null = if column.optional { "" } else { " not null" };
                lines.push(format!(
                    "column {}.{} {ty}{not_null}",
                    table.sql, column.name
                ));
                if column.name == "id" {
                    lines.push(format!("constraint {} p (id)", table.sql));
                }
                if column.unique {
                    lines.push(format!("constraint {} u ({})", table.sql, column.name));
                }
                if let Some(reference) = &column.reference {
                    let action = match reference.on_delete {
                        OnDelete::Cascade => 'c',
                        OnDelete::Clear => 'n',
                        OnDelete::Restrict => 'r',
                    };
                    lines.push(format!(
                        "constraint {} f ({}) {} {action}",
                        table.sql, column.name, schema.tables[reference.table].sql
                    ));
                }
            }
        }
        for view in &schema.views {
            lines.push(format!("relation {} v", view.sql));
        }
        for trigger in &schema.triggers {
            // Row level, before or after, and the event, as Postgres counts.
            let kind = 1
                + if trigger.before { 2 } else { 0 }
                + match trigger.event {
                    Operation::Insert => 4,
                    Operation::Delete => 8,
                    _ => 16,
                };
            let body: String = trigger
                .statements
                .iter()
                .map(|statement| format!("{statement}; "))
                .collect();
            lines.push(format!(
                "trigger {} {} {kind} {}_function {}",
                schema.tables[trigger.table].sql,
                trigger.name,
                trigger.name,
                function_body(&body)
            ));
        }
        lines.sort();
        (query, lines.join("\n"))
    }
}
