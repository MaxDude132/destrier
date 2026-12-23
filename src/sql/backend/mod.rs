//! The kinds of database, each a [`Backend`] writing its own text for the
//! database-neutral statements of [`super::query`], for the schemas of
//! [`super::schema`] and for the migrations of [`super::migrate`]: SQLite
//! ([`Sqlite`]), Postgres ([`Postgres`]), MySQL and MariaDB ([`Mysql`]),
//! MongoDB ([`Mongo`]) and Redis ([`Redis`]). A new kind of database is one
//! more backend here, listed in [`BACKENDS`], with its driver in the runtime
//! (`runtime/sql.c`).

mod mongo;
mod mysql;
mod postgres;
mod redis;
mod sqlite;

pub use mongo::{Mongo, excluded, unsupported};
pub use mysql::{EACH, MARIADB, MYSQL, Mysql, THEN};
pub use postgres::Postgres;
pub use redis::Redis;
pub use sqlite::Sqlite;

use super::analyze::{Kind, Operation};
use super::indexes::{self, Index, Key};
use super::migrate::Change;
use super::query::*;
use super::schema::{Schema, Table, TableColumn, plain_text, quote};
use crate::syntax::{Expression, ExpressionKind, OnDelete, UnaryOperator};
use std::fmt::Write;

/// A kind of database: how it writes statements, creates a schema and
/// applies a migration. Functions with a body hold the SQL that SQLite and
/// Postgres share; a backend writes its own where its database differs.
pub trait Backend: Sync {
    /// The driver of a `sql.Location` this backend serves.
    fn driver(&self) -> &'static str;

    /// Whether the database runs SQL of its own: raw SQL, views and
    /// triggers. MongoDB and Redis do not (their drivers run the
    /// statements' SQL themselves).
    fn runs_sql(&self) -> bool {
        true
    }

    /// The database's name, for messages.
    fn title(&self) -> &'static str {
        "SQL"
    }

    // ----- Statements ----------------------------------------------------

    fn statement(&self, statement: &Statement) -> String {
        let mut out = String::new();
        match statement {
            Statement::Select(select) => out.push_str(&self.select(select)),
            Statement::Insert {
                table,
                columns,
                rows,
                conflict,
                returning,
            } => {
                let _ = write!(out, "INSERT INTO {}", quote(table));
                if !columns.is_empty() {
                    let names: Vec<String> = columns.iter().map(|name| quote(name)).collect();
                    let _ = write!(out, " ({})", names.join(", "));
                }
                match rows {
                    Rows::Values(values) => {
                        let _ = write!(out, " VALUES ({})", self.values(values));
                    }
                    Rows::Defaults => out.push_str(" DEFAULT VALUES"),
                    Rows::Select(select) => {
                        let _ = write!(out, " {}", self.select(select));
                    }
                    Rows::Splice(index) => {
                        let _ = write!(out, " VALUES {}", self.value(&Value::Splice(*index)));
                    }
                }
                match conflict {
                    None => {}
                    Some(Conflict::Ignore) => out.push_str(" ON CONFLICT DO NOTHING"),
                    Some(Conflict::Update { key, set }) => {
                        let key: Vec<String> = key.iter().map(|name| quote(name)).collect();
                        let _ = write!(
                            out,
                            " ON CONFLICT ({}) DO UPDATE SET {}",
                            key.join(", "),
                            self.assignments(set)
                        );
                    }
                }
                self.insert_returning(&mut out, table, rows, conflict, returning);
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
                let _ = write!(out, "UPDATE {} SET {set}", quote(table));
                if let Some(condition) = condition {
                    let _ = write!(out, " WHERE {}", self.condition(condition));
                }
                self.returning(&mut out, returning);
            }
            Statement::Delete { table, condition } => {
                let _ = write!(out, "DELETE FROM {}", quote(table));
                if let Some(condition) = condition {
                    let _ = write!(out, " WHERE {}", self.condition(condition));
                }
            }
        }
        out
    }

    /// The rows an insert gives back: `RETURNING`, unless the database
    /// has a faster way.
    fn insert_returning(
        &self,
        out: &mut String,
        table: &str,
        rows: &Rows,
        conflict: &Option<Conflict>,
        returning: &[Value],
    ) {
        let _ = (table, rows, conflict);
        self.returning(out, returning);
    }

    fn returning(&self, out: &mut String, returning: &[Value]) {
        if !returning.is_empty() {
            let _ = write!(out, " RETURNING {}", self.values(returning));
        }
    }

    /// `"name" = value, ...`.
    fn assignments(&self, set: &[(String, Value)]) -> String {
        set.iter()
            .map(|(name, value)| format!("{} = {}", quote(name), self.value(value)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn values(&self, values: &[Value]) -> String {
        values
            .iter()
            .map(|value| self.value(value))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn select(&self, select: &Select) -> String {
        let mut out = format!("SELECT {}", self.values(&select.columns));
        if let Some(from) = &select.from {
            let _ = write!(out, " FROM {}", self.source(from));
        }
        for join in &select.joins {
            let _ = write!(
                out,
                " {}JOIN {} ON {}",
                if join.keep { "LEFT " } else { "" },
                self.source(&join.source),
                self.condition(&join.on)
            );
        }
        if let Some(condition) = &select.condition {
            let _ = write!(out, " WHERE {}", self.condition(condition));
        }
        if !select.order.is_empty() {
            let _ = write!(out, " ORDER BY {}", self.order(&select.order));
        }
        out
    }

    fn source(&self, source: &Source) -> String {
        match source {
            Source::Table { name, alias: None } => quote(name),
            Source::Table {
                name,
                alias: Some(alias),
            } => format!("{} AS {}", quote(name), quote(alias)),
            Source::Select { select, alias } => {
                format!("({}) AS {}", self.value(select), quote(alias))
            }
        }
    }

    /// The keys of an `ORDER BY`.
    fn order(&self, keys: &[OrderKey]) -> String {
        keys.iter()
            .map(|key| {
                let direction = match (key.descending, key.nullable) {
                    (false, false) => "",
                    (true, false) => " DESC",
                    (false, true) => " NULLS FIRST",
                    (true, true) => " DESC NULLS LAST",
                };
                format!("{}{direction}", self.value(&key.value))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn value(&self, value: &Value) -> String {
        value_text(self, value)
    }

    fn condition(&self, condition: &Condition) -> String {
        condition_text(self, condition)
    }

    /// A total of the values `v` of the rows selected, which are of `kind`:
    /// an Int or a Float as the language has them, whatever wider type the
    /// database adds numbers up in.
    fn total(&self, total: Total, kind: Kind) -> String {
        let _ = kind;
        format!("{}(\"v\")", total.function())
    }

    /// A `LIKE` pattern match. Ignoring case, both sides are put in
    /// lowercase by the database.
    fn like(&self, value: &Value, pattern: &Value, ignore_case: bool) -> String {
        if ignore_case {
            format!(
                "lower({}) LIKE lower({}) ESCAPE '\\'",
                self.value(value),
                self.value(pattern)
            )
        } else {
            format!(
                "{} LIKE {} ESCAPE '\\'",
                self.value(value),
                self.value(pattern)
            )
        }
    }

    /// A vector column read as text, `[1,2.5,3]`: as SQLite keeps it and
    /// Postgres gives it.
    fn vector_text(&self, column: &Value) -> String {
        self.value(column)
    }

    /// The distance between a vector column and a bound vector (text
    /// `[1,2.5,3]`): on SQLite, by a function of the runtime's.
    fn distance(&self, column: &Value, distance: Distance, vector: &Value) -> String {
        let name = match distance {
            Distance::Cosine => "cosine",
            Distance::L2 => "l2",
            Distance::InnerProduct => "inner_product",
        };
        format!(
            "destrier_vector_distance({}, {}, '{name}')",
            self.value(column),
            self.value(vector)
        )
    }

    // ----- Schemas -------------------------------------------------------

    /// The type a column of `kind` is declared with.
    fn column_type(&self, kind: Kind) -> String;

    /// What a schema needs before its tables: Postgres's `vector`
    /// extension, for a schema with a vector column.
    fn setup(&self, schema: &Schema) -> Vec<String> {
        let _ = schema;
        Vec::new()
    }

    /// The vector search indexes this backend makes for a schema: table,
    /// column and distance. None where the database has none.
    fn vector_indexes(&self, schema: &Schema) -> Vec<(String, String, Distance)> {
        let _ = schema;
        Vec::new()
    }

    /// The statement that makes a vector index, when it does not exist.
    fn create_vector_index(&self, table: &str, column: &str, distance: Distance) -> String {
        let _ = (table, column, distance);
        String::new()
    }

    /// The statement that drops a vector index, when it exists.
    fn drop_vector_index(&self, table: &str, column: &str, distance: Distance) -> String {
        let _ = (table, column, distance);
        String::new()
    }

    /// After a migration's steps: the vector indexes the schema no longer
    /// has are dropped, and those it has are made where missing.
    fn vector_index_changes(&self, change: &Change) -> Vec<String> {
        let before = self.vector_indexes(change.start);
        let after = self.vector_indexes(change.end);
        let mut statements = Vec::new();
        for (table, column, distance) in &before {
            let kept = after.contains(&(table.clone(), column.clone(), *distance));
            let table_kept = change.end.tables.iter().any(|found| found.sql == *table);
            if !kept && table_kept {
                statements.push(self.drop_vector_index(table, column, *distance));
            }
        }
        for (table, column, distance) in &after {
            statements.push(self.create_vector_index(table, column, *distance));
        }
        statements
    }

    /// The declaration of the `id` column, after its name.
    fn id_column(&self) -> &'static str;

    /// A Bool literal.
    fn bool_literal(&self, value: bool) -> &'static str {
        if value { "TRUE" } else { "FALSE" }
    }

    /// The statements that create a trigger of the schema.
    fn create_trigger(&self, schema: &Schema, trigger: usize) -> Vec<String>;

    /// The statements that drop a trigger of the schema, when it exists.
    fn drop_trigger(&self, schema: &Schema, trigger: usize) -> Vec<String>;

    /// The statements that create the schema, its tables in `order` (each
    /// after those it refers to).
    fn creation(&self, schema: &Schema, order: &[usize]) -> Vec<String> {
        let mut statements = self.setup(schema);
        statements.extend(order.iter().map(|index| self.create_table(schema, *index)));
        for (table, column, distance) in self.vector_indexes(schema) {
            statements.push(self.create_vector_index(&table, &column, distance));
        }
        statements.extend(self.view_statements(schema));
        statements.extend(self.trigger_statements(schema));
        statements
    }

    fn create_table(&self, schema: &Schema, index: usize) -> String {
        let table = &schema.tables[index];
        let mut parts: Vec<String> = table
            .columns
            .iter()
            .map(|column| self.column_definition(schema, column))
            .collect();
        for columns in &table.unique_together {
            let names: Vec<String> = columns.iter().map(|name| quote(name)).collect();
            parts.push(format!("UNIQUE ({})", names.join(", ")));
        }
        format!("CREATE TABLE {} ({})", quote(&table.sql), parts.join(", "))
    }

    /// A column as `CREATE TABLE` and `ADD COLUMN` write it.
    fn column_definition(&self, schema: &Schema, column: &TableColumn) -> String {
        let mut part = quote(&column.name);
        if column.name == "id" {
            part.push(' ');
            part.push_str(self.id_column());
            return part;
        }
        part.push(' ');
        part.push_str(&self.column_type(column.kind));
        if !column.optional {
            part.push_str(" NOT NULL");
        }
        if column.unique {
            part.push_str(" UNIQUE");
        }
        if let Some(check) = self.column_check(column) {
            part.push(' ');
            part.push_str(&check);
        }
        if let Some(default) = self.default_value(column) {
            part.push_str(" DEFAULT ");
            part.push_str(&default);
        }
        if let Some(reference) = &column.reference {
            let _ = write!(
                part,
                " REFERENCES {} (\"id\") ON DELETE {}",
                quote(&schema.tables[reference.table].sql),
                on_delete_sql(reference.on_delete)
            );
        }
        part
    }

    /// A `CHECK` on a column's values, where the type does not check them.
    fn column_check(&self, column: &TableColumn) -> Option<String> {
        let _ = column;
        None
    }

    /// A column's default value as SQL, when it has a literal one.
    fn default_value(&self, column: &TableColumn) -> Option<String> {
        column
            .default
            .as_ref()
            .and_then(|default| self.literal(default, column.kind))
    }

    /// A literal value of the program as SQL.
    fn literal(&self, expression: &Expression, kind: Kind) -> Option<String> {
        match (&expression.kind, kind) {
            (ExpressionKind::Integer(value), Kind::Int) => Some(value.to_string()),
            (ExpressionKind::Integer(value), Kind::Float) => Some(format!("{value}.0")),
            (ExpressionKind::Float(value), Kind::Float) => Some(format!("{value:?}")),
            (ExpressionKind::Bool(value), Kind::Bool) => {
                Some(self.bool_literal(*value).to_string())
            }
            (ExpressionKind::String(_), Kind::String) => {
                plain_text(expression).map(|text| format!("'{}'", text.replace('\'', "''")))
            }
            (
                ExpressionKind::Unary {
                    operator: UnaryOperator::Negate,
                    operand,
                },
                Kind::Int | Kind::Float,
            ) => self.literal(operand, kind).map(|text| format!("-{text}")),
            _ => None,
        }
    }

    /// `CREATE VIEW` for each view, in order.
    fn view_statements(&self, schema: &Schema) -> Vec<String> {
        schema
            .views
            .iter()
            .map(|view| format!("CREATE VIEW {} AS {}", quote(&view.sql), view.query.trim()))
            .collect()
    }

    fn trigger_statements(&self, schema: &Schema) -> Vec<String> {
        (0..schema.triggers.len())
            .flat_map(|trigger| self.create_trigger(schema, trigger))
            .collect()
    }

    /// The statements that drop every view and trigger, before a migration
    /// changes the tables under them.
    fn drop_views_and_triggers(&self, schema: &Schema) -> Vec<String> {
        let mut statements: Vec<String> = (0..schema.triggers.len())
            .flat_map(|trigger| self.drop_trigger(schema, trigger))
            .collect();
        for view in schema.views.iter().rev() {
            statements.push(format!("DROP VIEW IF EXISTS {}", quote(&view.sql)));
        }
        statements
    }

    // ----- Derived indexes -----------------------------------------------

    /// The statement that creates a derived index when the database does
    /// not have it yet (spec item 158).
    fn create_index(&self, schema: &Schema, index: &Index) -> String {
        let table = &schema.tables[index.table];
        let columns: Vec<String> = index
            .columns
            .iter()
            .map(|key| self.index_key(table, key))
            .collect();
        format!(
            "CREATE INDEX IF NOT EXISTS {} ON {} ({})",
            quote(&index.name),
            quote(&table.sql),
            columns.join(", ")
        )
    }

    /// A column of an index with its direction. Where `NULL` already sorts
    /// first going up and last going down, as [`Backend::order`] asks for
    /// columns that may be none, the direction alone says it.
    fn index_key(&self, table: &Table, key: &Key) -> String {
        let column = self.index_column(table, &key.name);
        if key.descending {
            format!("{column} DESC")
        } else {
            column
        }
    }

    /// A column of an index, as `CREATE INDEX` names it.
    fn index_column(&self, table: &Table, name: &str) -> String {
        let _ = table;
        quote(name)
    }

    /// A query giving the name and table of each index of these tables
    /// whose name starts with [`indexes::PREFIX`]: those the compiler
    /// derived, for this program or another. Empty for a backend that does
    /// not keep the derived indexes (yet): the runtime then makes none.
    fn indexes_query(&self, tables: &[String]) -> String {
        let _ = tables;
        String::new()
    }

    // ----- Migrations ----------------------------------------------------

    /// The statements that apply one migration file's change to the schema.
    fn migration(&self, change: &Change) -> Vec<String>;

    /// How the runtime compares an existing database with the schema: a
    /// query describing it and the description the schema gives. None
    /// where the runtime reads the database's own text (SQLite).
    fn catalog_check(&self, schema: &Schema) -> Option<(String, String)> {
        let _ = schema;
        None
    }
}

/// The spelling of a value the backends share; each part is written by
/// `backend`, which may write some values its own way.
pub fn value_text<B: Backend + ?Sized>(backend: &B, value: &Value) -> String {
    match value {
        Value::Column { table: None, name } => quote(name),
        Value::Column {
            table: Some(table),
            name,
        } => format!("{}.{}", quote(table), quote(name)),
        Value::Parameter => "?".to_string(),
        Value::Numbered(number) => format!("${number}"),
        Value::Text(text) => format!("'{}'", text.replace('\'', "''")),
        Value::Integer(number) => number.to_string(),
        Value::True => "TRUE".to_string(),
        Value::Operation {
            left,
            operator,
            right,
        } => {
            let symbol = match operator {
                Arithmetic::Add => "+",
                Arithmetic::Subtract => "-",
                Arithmetic::Multiply => "*",
                Arithmetic::Divide => "/",
                Arithmetic::Concatenate => "||",
            };
            format!(
                "({} {symbol} {})",
                backend.value(left),
                backend.value(right)
            )
        }
        Value::Negate(value) => format!("(-{})", backend.value(value)),
        Value::Coalesce(values) => format!("COALESCE({})", backend.values(values)),
        Value::Minimum(value) => format!("MIN({})", backend.value(value)),
        Value::CountAll => "COUNT(*)".to_string(),
        Value::Select(select) => format!("({})", backend.select(select)),
        Value::Excluded(name) => format!("excluded.{}", quote(name)),
        Value::Splice(index) => format!("{SPLICE_START}{index}{SPLICE_END}"),
        Value::VectorText(column) => backend.vector_text(column),
        Value::Round(value, places) => format!("ROUND({}, {places})", backend.value(value)),
        Value::Distance {
            column,
            distance,
            vector,
        } => backend.distance(column, *distance, vector),
    }
}

/// The name of a vector index: `doc_embedding_cosine`.
pub fn vector_index_name(table: &str, column: &str, distance: Distance) -> String {
    let word = match distance {
        Distance::Cosine => "cosine",
        Distance::L2 => "l2",
        Distance::InnerProduct => "ip",
    };
    format!("{table}_{column}_{word}")
}

/// Whether a schema has a vector column.
pub fn has_vectors(schema: &Schema) -> bool {
    schema.tables.iter().any(|table| {
        table
            .columns
            .iter()
            .any(|column| matches!(column.kind, Kind::Vector(_)))
    })
}

/// The distance as plain SQL over the vectors' numbers, read from their
/// text with `JSON_TABLE`: for MySQL, whose `DISTANCE` comes only with
/// HeatWave, and MariaDB's inner product. `column` and `vector` are JSON
/// arrays as text.
pub fn json_distance(column: &str, distance: Distance, vector: &str) -> String {
    let numbers = |text: &str, alias: &str| {
        format!(
            "JSON_TABLE({text}, '$[*]' COLUMNS (\"destrier_v\" DOUBLE PATH '$', \"destrier_i\" FOR ORDINALITY)) AS \"{alias}\""
        )
    };
    let (a, b) = (
        "\"destrier_a\".\"destrier_v\"",
        "\"destrier_b\".\"destrier_v\"",
    );
    let value = match distance {
        Distance::Cosine => {
            format!("1 - SUM({a} * {b}) / (SQRT(SUM({a} * {a})) * SQRT(SUM({b} * {b})))")
        }
        Distance::L2 => format!("SQRT(SUM(({a} - {b}) * ({a} - {b})))"),
        Distance::InnerProduct => format!("-SUM({a} * {b})"),
    };
    format!(
        "(SELECT {value} FROM {} JOIN {} ON \"destrier_a\".\"destrier_i\" = \"destrier_b\".\"destrier_i\")",
        numbers(column, "destrier_a"),
        numbers(vector, "destrier_b")
    )
}

/// The spelling of a condition the backends share, as [`value_text`].
pub fn condition_text<B: Backend + ?Sized>(backend: &B, condition: &Condition) -> String {
    match condition {
        Condition::And(left, right) => {
            format!(
                "({} AND {})",
                backend.condition(left),
                backend.condition(right)
            )
        }
        Condition::Or(left, right) => {
            format!(
                "({} OR {})",
                backend.condition(left),
                backend.condition(right)
            )
        }
        Condition::Not(inner) => format!("NOT ({})", backend.condition(inner)),
        Condition::Compare {
            left,
            comparison,
            right,
        } => {
            let symbol = match comparison {
                Comparison::Equal => "=",
                Comparison::NotEqual => "<>",
                Comparison::Less => "<",
                Comparison::LessOrEqual => "<=",
                Comparison::Greater => ">",
                Comparison::GreaterOrEqual => ">=",
            };
            format!("{} {symbol} {}", backend.value(left), backend.value(right))
        }
        Condition::IsNull { value, negated } => format!(
            "{} IS {}NULL",
            backend.value(value),
            if *negated { "NOT " } else { "" }
        ),
        Condition::Like {
            value,
            pattern,
            ignore_case,
        } => backend.like(value, pattern, *ignore_case),
        Condition::InList { value, list, plain } => {
            if *plain {
                format!("{} IN ({})", backend.value(value), backend.value(list))
            } else {
                format!(
                    "COALESCE({} IN ({}), FALSE)",
                    backend.value(value),
                    backend.value(list)
                )
            }
        }
        Condition::In {
            value,
            values,
            negated,
        } => format!(
            "{} {}IN ({})",
            backend.value(value),
            if *negated { "NOT " } else { "" },
            backend.values(values)
        ),
        Condition::InRows { value, rows } => {
            format!("{} IN ({})", backend.value(value), backend.value(rows))
        }
        Condition::InSelect { value, select } => {
            format!("{} IN ({})", backend.value(value), backend.select(select))
        }
        Condition::Exists { select, negated } => format!(
            "{}EXISTS ({})",
            if *negated { "NOT " } else { "" },
            backend.select(select)
        ),
        Condition::IsTrue(value) => format!("{} = TRUE", backend.value(value)),
        Condition::Holds(value) => backend.value(value),
    }
}

/// The action of `ON DELETE`.
pub fn on_delete_sql(action: OnDelete) -> &'static str {
    match action {
        OnDelete::Cascade => "CASCADE",
        OnDelete::Clear => "SET NULL",
        OnDelete::Restrict => "RESTRICT",
    }
}

/// A trigger's statements, each ended by `;`.
fn trigger_body(schema: &Schema, trigger: usize) -> String {
    schema.triggers[trigger]
        .statements
        .iter()
        .map(|statement| format!("{statement}; "))
        .collect()
}

/// `BEFORE`/`AFTER` and the event of a trigger.
fn trigger_timing(schema: &Schema, trigger: usize) -> (&'static str, &'static str) {
    let trigger = &schema.triggers[trigger];
    let timing = if trigger.before { "BEFORE" } else { "AFTER" };
    let event = match trigger.event {
        Operation::Insert => "INSERT",
        Operation::Update => "UPDATE",
        _ => "DELETE",
    };
    (timing, event)
}

/// Every backend, in the order of the runtime's sections for them (the
/// creation statements, the statements of a migration) and the order the
/// generated code tries them.
pub static BACKENDS: [&dyn Backend; 6] = [&Sqlite, &Postgres, &MYSQL, &MARIADB, &Mongo, &Redis];

/// The backend of a driver.
pub fn backend(driver: &str) -> Option<&'static dyn Backend> {
    BACKENDS
        .iter()
        .copied()
        .find(|backend| backend.driver() == driver)
}

/// The names of `tables` as SQL text literals, joined by commas.
pub fn text_list(tables: &[String]) -> String {
    tables
        .iter()
        .map(|name| format!("'{}'", name.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `LIKE` pattern of a derived index's name.
pub fn prefix_pattern() -> String {
    format!("'{}%' ESCAPE '!'", indexes::PREFIX.replace('_', "!_"))
}
