//! Declared databases: `database Shop on sqlite("shop.db") { table User { ... } }`.
//!
//! Before the program is checked, this pass turns each `database` item into
//! ordinary Destrier: a class per table (its rows, with the model functions
//! `filter`, `get`, `create`...), a `Query` class per table, and a class for
//! the database itself (its location, its schema, and one function per raw
//! statement the program runs). It also rewrites the calls that need the
//! compiler's help:
//!
//! - `Shop.query("SELECT ... {age}")` and `Shop.execute(...)` become calls
//!   to a function written for that statement, which binds each `{value}`
//!   as a parameter and builds rows of the type the statement gives;
//! - `User.filter(User.age > 18)` and the other model calls whose arguments
//!   name columns become calls taking the condition as SQL text with bound
//!   values.
//!
//! Every statement goes to the runtime through the private `sql.sql_run`,
//! with the tables it may reach written out as a literal, which the effect
//! analysis reads (see [`crate::graph::Target::Table`]). Generated names
//! contain `#`, which no name in a source file can.

pub mod analyze;
pub mod fetch;
pub mod make;
pub mod migrate;
pub mod schema;

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::syntax::*;
use analyze::{Column, Kind, Operation};
use schema::{Schema, quote};
use std::collections::HashMap;
use std::fmt::Write;

/// Stands for the `sql` module in generated code (see
/// [`Generator::module_names`]); no source text holds it.
const MODULE: &str = "\u{1}";

/// The schema a migration's `data` block gives its statements: they run on
/// the migration's connection, in its transaction.
const MIGRATING: &str = "\u{1d}";

/// The tables of the statements that apply migrations, which make each of
/// them a pause.
pub const MIGRATE: &str = "#migrate";

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<sql>";

/// Model calls whose names a column may not take.
const MODEL_NAMES: [&str; 15] = [
    "filter", "exclude", "order_by", "limit", "skip", "all", "first", "count", "exists", "get",
    "create", "save", "delete", "update", "query",
];

/// The creation of a migrated schema without the admin's accounts table,
/// when it has one.
fn without_accounts(state: &Database) -> Option<String> {
    let accounts = crate::web::admin::ACCOUNTS;
    let mut state = state.clone();
    let before = state.members.len();
    state.members.retain(
        |member| !matches!(member, DatabaseMember::Table(table) if table.name.name == accounts),
    );
    if state.members.len() == before {
        return None;
    }
    schema::read(&state).ok()?.creation().ok()
}

/// Expands the program's `database` items and the calls that use them.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    // The code of migration files is needed only by a program that applies
    // them.
    let unused: Vec<String> = program
        .migrations
        .iter()
        .filter(|migrations| !migrations.run)
        .flat_map(|migrations| {
            migrations
                .files
                .iter()
                .map(|file| format!("{}.", file.module))
        })
        .collect();
    if !unused.is_empty() {
        program.items.retain(|item| {
            let name = match item {
                Item::Function(function) => &function.name.name,
                Item::Class(class) => &class.name.name,
                Item::Enum(enumeration) => &enumeration.name.name,
                Item::TypeDeclaration(declaration) => &declaration.name.name,
                Item::Database(database) => &database.name.name,
                Item::Table(table) => &table.name.name,
                Item::Statement(_)
                | Item::Import(_)
                | Item::Migration(_)
                | Item::Annotated(_)
                | Item::App(_) => return true,
            };
            !unused
                .iter()
                .any(|module| name.starts_with(module.as_str()))
        });
    }
    let mut databases = Vec::new();
    let mut index = 0;
    while index < program.items.len() {
        if matches!(program.items[index], Item::Database(_)) {
            let Item::Database(database) = program.items.remove(index) else {
                unreachable!("just matched");
            };
            databases.push(database);
        } else {
            index += 1;
        }
    }
    if databases.is_empty() {
        return Vec::new();
    }
    let mut errors = Vec::new();
    let mut schemas = Vec::new();
    for database in &databases {
        match schema::read(database) {
            Ok(schema) => schemas.push(schema),
            Err(mut problems) => errors.append(&mut problems),
        }
    }
    // A column of a type that is neither basic nor a table must be an enum
    // of the program, without type parameters.
    let enums: Vec<&str> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Enum(enumeration) if enumeration.type_parameters.is_empty() => {
                Some(enumeration.name.name.as_str())
            }
            _ => None,
        })
        .collect();
    for database in &databases {
        for member in &database.members {
            let DatabaseMember::Table(table) = member else {
                continue;
            };
            for column in &table.columns {
                let base = match &column.field.type_expression.kind {
                    TypeKind::Optional(inner) => inner.as_ref(),
                    _ => &column.field.type_expression,
                };
                let TypeKind::Named { name, arguments } = &base.kind else {
                    continue;
                };
                if schema::relation_target(base).is_some() {
                    // A many-to-many relation: checked with the schema.
                    continue;
                }
                let known = matches!(
                    name.name.as_str(),
                    "Int" | "Float" | "String" | "Bool" | "Date" | "time.Date" | "Instant" | "time.Instant"
                        | "Translated" | "sql.Translated"
                )
                    || database.members.iter().any(|other| {
                        matches!(other, DatabaseMember::Table(other) if other.name.name == name.name)
                    })
                    || (arguments.is_empty() && enums.contains(&name.name.as_str()));
                if !known {
                    errors.push(
                        Diagnostic::error(
                            "a column holds an Int, Float, String, Bool, Date, Instant or enum, or refers to a table",
                            base.span,
                        )
                        .with_label("not a column type")
                        .with_help("write `T?` for a column that may be none"),
                    );
                }
            }
        }
    }
    let has_library = program
        .items
        .iter()
        .any(|item| matches!(item, Item::Class(class) if class.name.name == "sql.Location"));
    if !has_library {
        errors.push(
            Diagnostic::error(
                "a database needs the `sql` module",
                databases[0].location.span,
            )
            .with_label("where it lives")
            .with_help("import the location's function: `from sql import sqlite` (or `postgres`, or `connect` for a URL)"),
        );
    }
    for schema in &schemas {
        for relation in &schema.relations {
            let mut names = vec![(relation.owner, &relation.name)];
            if let Some(back) = &relation.back {
                names.push((relation.target, back));
            }
            for (table, name) in names {
                if MODEL_NAMES.contains(&name.as_str()) {
                    errors.push(
                        Diagnostic::error(
                            format!("a relation cannot be named `{name}`"),
                            schema.tables[table].span,
                        )
                        .with_label(format!("in table `{}`", schema.tables[table].short))
                        .with_help(format!(
                            "`{name}` is a function of every table; pick another name"
                        )),
                    );
                }
            }
        }
        for table in &schema.tables {
            for column in table.columns.iter().chain(&table.translated) {
                let taken = MODEL_NAMES.contains(&column.name.as_str())
                    || (!table.translated.is_empty()
                        && matches!(column.name.as_str(), "language" | "translate"));
                if taken && table.translation_of.is_none() {
                    errors.push(
                        Diagnostic::error(
                            format!("a column cannot be named `{}`", column.name),
                            table.span,
                        )
                        .with_label(format!("in table `{}`", table.short))
                        .with_help(format!(
                            "`{}` is a function of every table; pick another name",
                            column.name
                        )),
                    );
                }
            }
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    let mut creations = Vec::new();
    for schema in &schemas {
        match schema.creation() {
            Ok(creation) => creations.push(creation),
            Err(message) => {
                errors.push(Diagnostic::error(message, schema.span).with_label("in this database"));
                creations.push(String::new());
            }
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // Databases with migrations: their schema must be where the migrations
    // lead, and the runtime checks which of them a database has had. The
    // database a `data` block sees runs its statements as the real one.
    let mut keys: Vec<String> = schemas.iter().map(|schema| schema.name.clone()).collect();
    let mut historical = vec![false; schemas.len()];
    let mut histories: Vec<Option<migrate::DatabaseMigrations>> = vec![None; schemas.len()];
    for found in &program.migrations {
        for file in &found.files {
            let Some(data) = &file.data else { continue };
            let prefix = data.strip_suffix(migrate::DATA_FUNCTION).unwrap_or(data);
            let full = format!("{prefix}{}", found.short);
            if let Some(index) = schemas.iter().position(|schema| schema.name == full) {
                keys[index] = found.database.clone();
                historical[index] = true;
            }
        }
        let Some(index) = schemas
            .iter()
            .position(|schema| schema.name == found.database)
        else {
            continue;
        };
        if found.files.is_empty() {
            continue;
        }
        // A program without the admin (a seed script) may leave out the
        // accounts table its migrations make; the database it creates
        // still has it, as the migrations do.
        if !migrate::same_schema(&creations[index], &found.last)
            && without_accounts(&found.state)
                .is_some_and(|creation| migrate::same_schema(&creations[index], &creation))
        {
            creations[index] = found.last.clone();
        }
        if !migrate::same_schema(&creations[index], &found.last) {
            errors.push(migrate::difference(
                &creations[index],
                &found.last,
                schemas[index].span,
                &found.folder,
            ));
            continue;
        }
        let mut names = vec![found.short.clone()];
        names.extend(found.files.iter().map(|file| file.name.clone()));
        creations[index].push('\x1e');
        creations[index].push_str(&names.join("\x1f"));
        histories[index] = Some(found.clone());
    }
    if !errors.is_empty() {
        return errors;
    }
    // Without migrations, a database the program's admin shows gets the
    // accounts table when it already has the others (made by a program
    // without the admin): the runtime makes these statements, sections
    // 5 (SQLite) and 6 (Postgres), when the database differs.
    for (index, schema) in schemas.iter().enumerate() {
        if histories[index].is_some() {
            continue;
        }
        let Some(table) = schema
            .tables
            .iter()
            .position(|table| program.admin_accounts.contains(&table.class))
        else {
            continue;
        };
        if creations[index].split('\x1e').count() < 5 {
            creations[index].push('\x1e');
        }
        creations[index].push('\x1e');
        creations[index].push_str(&schema.create_table(table, false));
        creations[index].push('\x1e');
        creations[index].push_str(&schema.create_table(table, true));
    }

    let mut generator = Generator {
        schemas: &schemas,
        keys,
        historical,
        histories,
        source: String::new(),
        names: HashMap::new(),
        patches: Vec::new(),
        count: 0,
        raw: Vec::new(),
        top_level: Vec::new(),
    };

    // The calls first: raw statements add functions to their database.
    let mut rewriter = Rewriter {
        generator: &mut generator,
        scopes: Vec::new(),
        functions: HashMap::new(),
        errors: Vec::new(),
        qualifier: None,
        joins: None,
    };
    for item in &program.items {
        if let Item::Function(function) = item
            && let Some(return_type) = &function.return_type
            && let Some(table) = rewriter.table_of_type(return_type)
        {
            rewriter.functions.insert(function.name.name.clone(), table);
        }
    }
    for item in &mut program.items {
        rewriter.item(item);
    }
    let mut errors = rewriter.errors;
    if !errors.is_empty() {
        return errors;
    }
    for (index, creation) in creations.iter().enumerate() {
        generator.database(index, creation);
        for table in 0..schemas[index].tables.len() {
            generator.table(index, table);
        }
    }

    let top_level = std::mem::take(&mut generator.top_level);
    for statement in top_level {
        let _ = writeln!(generator.source, "{statement}\n");
    }
    generator.module_names();
    let base = sources.end() + 1;
    let (mut generated, problems) = parser::parse_generated_at(&generator.source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, generator.source.clone()).at(base));
    if !problems.is_empty() {
        errors.extend(problems);
        return errors;
    }
    let names = generator.names.clone();
    crate::modules::rename_items(&mut generated.items, names, HashMap::new());
    // Put the expressions of the declarations (the location, defaults) in.
    let patches: HashMap<String, Expression> = generator.patches.drain(..).collect();
    for item in &mut generated.items {
        patch_item(item, &patches);
    }
    // Applying migrations comes before the program's own statements.
    let (statements, items): (Vec<Item>, Vec<Item>) = generated
        .items
        .into_iter()
        .partition(|item| matches!(item, Item::Statement(_)));
    let first = program
        .items
        .iter()
        .position(|item| matches!(item, Item::Statement(_)))
        .unwrap_or(program.items.len());
    program.items.splice(first..first, statements);
    program.items.extend(items);
    crate::enums::resolve(program);
    Vec::new()
}

// ----- Writing the generated code ------------------------------------------------

/// A raw statement's function, written after the calls are rewritten.
struct RawStatement {
    schema: usize,
    function: String,
    text: String,
    /// The type of each parameter, in order.
    parameters: Vec<(Kind, bool)>,
    /// What the function gives: the row class, or none for a change count.
    rows: Option<String>,
    tables: String,
}

struct Generator<'a> {
    schemas: &'a [Schema],
    /// The name each database's statements run under: its own, or for the
    /// database a migration's `data` block sees, the real one's.
    keys: Vec<String>,
    /// Whether each database is one a `data` block sees.
    historical: Vec<bool>,
    /// The migrations of each database that has some.
    histories: Vec<Option<migrate::DatabaseMigrations>>,
    source: String,
    /// Placeholder -> full name.
    names: HashMap<String, String>,
    /// Marker names in the generated code, with the expression to put there.
    patches: Vec<(String, Expression)>,
    count: usize,
    raw: Vec<RawStatement>,
    /// Statements to run before the program's own: applying migrations.
    top_level: Vec<String>,
}

/// A Destrier string literal holding `text`.
fn literal(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '{' => out.push_str("\\{"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn encoder(kind: Kind, optional: bool) -> String {
    let base = match kind {
        Kind::Int => "int",
        Kind::Float => "float",
        Kind::String => "string",
        Kind::Bool => "bool",
        Kind::Date => "date",
        Kind::Instant => "instant",
    };
    if optional {
        format!("encode_optional_{base}")
    } else {
        format!("encode_{base}")
    }
}

fn reader(kind: Kind, optional: bool) -> String {
    let base = match kind {
        Kind::Int => "int",
        Kind::Float => "float",
        Kind::String => "string",
        Kind::Bool => "bool",
        Kind::Date => "date",
        Kind::Instant => "instant",
    };
    if optional {
        format!("optional_{base}")
    } else {
        base.to_string()
    }
}

/// A value of a column, as the text stored for an enum.
fn column_text(class: &str, column: &schema::TableColumn, value: &str) -> String {
    match (&column.enumeration, column.optional) {
        (Some(_), false) => format!("{class}.{}_text#({value})", column.name),
        (Some(_), true) => format!("{class}.{}_optional_text#({value})", column.name),
        (None, _) => value.to_string(),
    }
}

impl Generator<'_> {
    /// The Destrier type of a column's values: the `time` module's classes
    /// by their full names.
    fn type_text(&mut self, kind: Kind, optional: bool) -> String {
        let base = match kind {
            Kind::Date => self.name("time.Date"),
            Kind::Instant => self.name("time.Instant"),
            other => other.destrier().to_string(),
        };
        if optional { format!("{base}?") } else { base }
    }

    /// The type of a table column's field.
    fn column_type(&mut self, column: &schema::TableColumn) -> String {
        match &column.enumeration {
            Some(enumeration) => {
                let name = self.name(enumeration);
                if column.optional {
                    format!("{name}?")
                } else {
                    name
                }
            }
            None => self.type_text(column.kind, column.optional),
        }
    }

    /// A placeholder standing for a full name in generated code.
    fn name(&mut self, full: &str) -> String {
        if let Some((placeholder, _)) = self.names.iter().find(|(_, name)| *name == full) {
            return placeholder.clone();
        }
        let placeholder = format!("Name{}", self.names.len());
        self.names.insert(placeholder.clone(), full.to_string());
        placeholder
    }

    /// A marker name in generated code, replaced by `expression`.
    fn patch(&mut self, expression: &Expression) -> String {
        let marker = format!("patch#{}", self.patches.len());
        self.patches.push((marker.clone(), expression.clone()));
        marker
    }

    /// The `sql` module, whose functions are written `\u{1}.name` and given
    /// their full names by [`Generator::module_names`].
    fn sql(&mut self) -> String {
        MODULE.to_string()
    }

    /// Gives each `\u{1}.name` in the generated code a placeholder for the
    /// module's `sql.name`.
    fn module_names(&mut self) {
        let source = std::mem::take(&mut self.source);
        let mut out = String::with_capacity(source.len());
        let mut rest = source.as_str();
        let marker = format!("{MODULE}.");
        while let Some(at) = rest.find(&marker) {
            out.push_str(&rest[..at]);
            let after = &rest[at + marker.len()..];
            let length = after
                .find(|character: char| !(character.is_alphanumeric() || character == '_'))
                .unwrap_or(after.len());
            if length > 0 {
                let placeholder = self.name(&format!("sql.{}", &after[..length]));
                out.push_str(&placeholder);
                rest = &after[length..];
            } else {
                out.push_str(&marker);
                rest = after;
            }
        }
        out.push_str(rest);
        self.source = out;
    }

    /// The call that runs `statement` (Destrier text giving a String) with
    /// `parameters` (Destrier text giving a List<String>) on the database,
    /// reaching `tables`, as Destrier giving `sql.Rows ! sql.SqlError`.
    fn run(&mut self, schema: usize, tables: &str, statement: &str, parameters: &str) -> String {
        let database = self.name(&self.schemas[schema].name.clone());
        let sql = self.sql();
        let key = literal(&self.keys[schema]);
        let short = literal(&self.schemas[schema].short);
        // A `data` block's statements say so with the schema they give.
        let schema_text = if self.historical[schema] {
            literal(MIGRATING)
        } else {
            format!("{database}.schema#()")
        };
        format!(
            "{sql}.rows({short}, {sql}.sql_run({key}, location.driver, location.address, {schema_text}, {}, {statement}, {parameters}))",
            literal(tables)
        )
        .replace("location.", &format!("{database}.location()."))
    }

    /// `migrate#()`, which applies the database's pending migrations: each
    /// in a transaction of its own, skipping those it already had. Every
    /// step is a pause, so they run in order.
    fn migrator(&mut self, index: usize) -> String {
        let Some(history) = self.histories[index].clone() else {
            return String::new();
        };
        let sql = self.sql();
        let list = |values: &[&str]| {
            format!(
                "[{}]",
                values
                    .iter()
                    .map(|value| literal(value))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut names = vec![history.short.as_str()];
        names.extend(history.files.iter().map(|file| file.name.as_str()));
        let start = self.run(
            index,
            MIGRATE,
            &literal("start"),
            &list(&[
                if history.report { "1" } else { "0" },
                &names.join("\x1f"),
                &history.first,
            ]),
        );
        let mut body = format!("        {start}!\n");
        for (position, file) in history.files.iter().enumerate() {
            let begin = self.run(index, MIGRATE, &literal("begin"), &list(&[&file.name]));
            let _ = writeln!(body, "        go{position} = {begin}!");
            let _ = writeln!(body, "        if go{position}.changed == 1 {{");
            if !file.sqlite.is_empty() || !file.postgres.is_empty() {
                let ddl = self.run(
                    index,
                    MIGRATE,
                    &literal("ddl"),
                    &list(&[&file.sqlite.join("\x1f"), &file.postgres.join("\x1f")]),
                );
                let _ = writeln!(body, "            {ddl}!");
            }
            if let Some(data) = &file.data {
                let function = self.name(data);
                let _ = writeln!(body, "            {function}()!");
            }
            let end = self.run(index, MIGRATE, &literal("end"), &list(&[&file.name]));
            let _ = writeln!(body, "            {end}!");
            let _ = writeln!(body, "        }}");
        }
        let finish = self.run(index, MIGRATE, &literal("finish"), "[]");
        let _ = writeln!(body, "        {finish}!");
        format!("    fun migrate#() -> Unit ! {sql}.SqlError {{\n{body}    }}\n\n")
    }

    fn database(&mut self, index: usize, creation: &str) {
        let schema = &self.schemas[index];
        let class = self.name(&schema.name);
        let sql = self.sql();
        let location = if self.historical[index] {
            format!("{sql}.sqlite(\"\")")
        } else {
            self.patch(&schema.location.clone())
        };
        let _ = writeln!(
            self.source,
            "class {class} {{\n    fun location() -> {sql}.Location {{\n        {location}\n    }}\n\n    fun schema#() -> String {{\n        {}\n    }}\n",
            literal(creation)
        );
        if self.histories[index]
            .as_ref()
            .is_some_and(|history| history.run)
        {
            let migrator = self.migrator(index);
            self.source.push_str(&migrator);
            self.top_level.push(format!("{class}.migrate#()!"));
        }
        let statements: Vec<usize> = (0..self.raw.len())
            .filter(|statement| self.raw[*statement].schema == index)
            .collect();
        let mut rows_classes = Vec::new();
        for statement in statements {
            let raw = &self.raw[statement];
            let (function, text, parameters, rows, tables) = (
                raw.function.clone(),
                raw.text.clone(),
                raw.parameters.clone(),
                raw.rows.clone(),
                raw.tables.clone(),
            );
            let mut list = Vec::new();
            let mut declared = Vec::new();
            for (position, (kind, optional)) in parameters.iter().enumerate() {
                declared.push(format!(
                    "value{}: {}",
                    position + 1,
                    self.type_text(*kind, *optional)
                ));
                list.push(format!(
                    "{sql}.{}(value{})",
                    encoder(*kind, *optional),
                    position + 1
                ));
            }
            let call = self.run(
                index,
                &tables,
                &literal(&text),
                &format!("[{}]", list.join(", ")),
            );
            let error = format!("{sql}.SqlError");
            match rows {
                Some(row) => {
                    let row_type = self.name(&row);
                    // A table's rows get their translations.
                    let translated = schema
                        .tables
                        .iter()
                        .any(|table| table.class == row && !table.translated.is_empty());
                    let read = if translated {
                        format!(
                            "found# = {row_type}.read_all#(rows#, 0, empty#)!\n        {row_type}.translate_all#(found#, none)"
                        )
                    } else {
                        format!("{row_type}.read_all#(rows#, 0, empty#)")
                    };
                    let _ = writeln!(
                        self.source,
                        "    fun {function}({}) -> List<{row_type}> ! {error} {{\n        rows# = {call}!\n        empty#: List<{row_type}> = []\n        {read}\n    }}\n",
                        declared.join(", ")
                    );
                    rows_classes.push(row);
                }
                None => {
                    let _ = writeln!(
                        self.source,
                        "    fun {function}({}) -> Int ! {error} {{\n        rows# = {call}!\n        rows#.changed\n    }}\n",
                        declared.join(", ")
                    );
                }
            }
        }
        self.source.push_str("}\n\n");
    }

    /// The row class of a raw statement whose columns are not a table's.
    fn row_class(&mut self, full: &str, columns: &[Column]) {
        let class = self.name(full);
        let sql = self.sql();
        let mut fields = String::new();
        let mut reads = Vec::new();
        for (index, column) in columns.iter().enumerate() {
            let _ = writeln!(
                fields,
                "    {}: {}",
                column.name,
                self.type_text(column.kind, column.optional)
            );
            reads.push(format!(
                "rows.{}(row, {index})!",
                reader(column.kind, column.optional)
            ));
        }
        let _ = writeln!(
            self.source,
            "class {class} {{\n{fields}\n{}}}\n",
            self.readers(&class, &sql, &reads)
        );
    }

    /// `read#` (one row) and `read_all#` (every row) for a row class.
    fn readers(&self, class: &str, sql: &str, reads: &[String]) -> String {
        format!(
            "    fun read#(rows: {sql}.Rows, row: Int) -> {class} ! {sql}.SqlError {{\n        {class}({})\n    }}\n\n    fun read_all#(rows: {sql}.Rows, index: Int, done: List<{class}>) -> List<{class}> ! {sql}.SqlError {{\n        if index >= rows.count {{\n            return done\n        }}\n        row = {class}.read#(rows, index)!\n        {class}.read_all#(rows, index + 1, done.append(row))\n    }}\n",
            reads.join(", ")
        )
    }

    /// The tables writing a table's translations reaches.
    fn translation_writes(&self, schema_index: usize, table_index: usize) -> String {
        let schema = &self.schemas[schema_index];
        let translation =
            &schema.tables[schema.tables[table_index].translation.expect("translated")];
        schema.reach(&[
            (translation.sql.clone(), Operation::Insert),
            (translation.sql.clone(), Operation::Update),
        ])
    }

    /// The statement that writes one language of a row's translated
    /// columns, `$1` the row's id, `$2` the language, then the columns:
    /// those given as `NULL` keep their value.
    fn upsert(&self, schema_index: usize, table_index: usize) -> String {
        let schema = &self.schemas[schema_index];
        let table = &schema.tables[table_index];
        let translation = quote(&schema.tables[table.translation.expect("translated")].sql);
        let names: Vec<String> = table
            .translated
            .iter()
            .map(|column| quote(&column.name))
            .collect();
        let places: Vec<String> = (0..names.len())
            .map(|index| format!("${}", index + 3))
            .collect();
        let keep: Vec<String> = names
            .iter()
            .map(|name| format!("{name} = COALESCE(excluded.{name}, {translation}.{name})"))
            .collect();
        format!(
            "INSERT INTO {translation} (\"row_id\", \"language\", {}) VALUES ($1, $2, {}) ON CONFLICT (\"row_id\", \"language\") DO UPDATE SET {}",
            names.join(", "),
            places.join(", "),
            keep.join(", ")
        )
    }

    /// The functions of a class with translated columns that read and
    /// write its translation table.
    fn translations(&mut self, schema_index: usize, table_index: usize) -> String {
        let schema = &self.schemas[schema_index];
        let table = schema.tables[table_index].clone();
        let translation = schema.tables[table.translation.expect("translated")].clone();
        let languages = schema.languages.clone();
        let default = languages.first().cloned().unwrap_or_default();
        let class = self.name(&table.class);
        let sql = self.sql();
        let error = format!("{sql}.SqlError");
        let short = literal(&schema.short);
        let what = snake_case_words(&table.short);
        let default_text = literal(&default);
        let known = format!(
            "[{}]",
            languages
                .iter()
                .map(|code| literal(code))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut out = String::new();
        // Empty values, which reading fills.
        for column in &table.translated {
            let ty = self.type_text(column.kind, column.optional);
            let _ = writeln!(
                out,
                "    fun empty#{}() -> {sql}.Translated<{ty}> {{\n        empty: Map<String, {ty}> = Map()\n        {sql}.Translated(empty, {default_text}, none)\n    }}\n",
                column.name
            );
        }
        // A language of the database, or a failure naming them.
        let listed = languages.join(", ");
        let _ = writeln!(
            out,
            "    fun known_language#(language: String) -> Bool ! {error} {{\n        if !{known}.contains(language) {{\n            fail {sql}.SqlError({short}, \"the database has no language \\\"{{language}}\\\" (it has {listed})\")\n        }}\n        true\n    }}\n"
        );
        // Reading: every language of the rows, or one and the default.
        let mut selected = vec!["\"row_id\"".to_string(), "\"language\"".to_string()];
        selected.extend(table.translated.iter().map(|column| quote(&column.name)));
        let base = format!(
            "SELECT {} FROM {} WHERE \"row_id\" IN (",
            selected.join(", "),
            quote(&translation.sql)
        );
        let reads = schema.reach(&[(translation.sql.clone(), Operation::Read)]);
        let statement = format!(
            "{} + {sql}.parameter_list(ids.length()) + (language ? \") AND \\\"language\\\" IN ($\" + \"{{ids.length() + 1}}, $\" + \"{{ids.length() + 2}})\" : \")\")",
            literal(&base)
        );
        let parameters = format!(
            "language ? ids.map({sql}.encode_int).append({sql}.encode_string(language)).append({sql}.encode_string({default_text})) : ids.map({sql}.encode_int)"
        );
        let call = self.run(schema_index, &reads, &statement, &parameters);
        let _ = writeln!(
            out,
            "    fun translate_all#(found: List<{class}>, language: String?) -> List<{class}> ! {error} {{\n        if found.is_empty() {{\n            return found\n        }}\n        ids = {class}.ids_of#(found, 0, [])\n        rows = {call}!\n        empty: Map<Int, {class}> = Map()\n        filled = {class}.fill#(rows, 0, {class}.by_ids#(found, 0, empty))!\n        {class}.finish#(found, 0, filled, language, [])\n    }}\n"
        );
        let _ = writeln!(
            out,
            "    fun ids_of#(rows: List<{class}>, index: Int, done: List<Int>) -> List<Int> {{\n        row = rows.get(index) ?? return done\n        {class}.ids_of#(rows, index + 1, done.append(row.id))\n    }}\n"
        );
        // Each translation row into the values of its row.
        let mut fill = format!(
            "    fun fill#(rows: {sql}.Rows, index: Int, done: Map<Int, {class}>) -> Map<Int, {class}> ! {error} {{\n        if index >= rows.count {{\n            return done\n        }}\n        id = rows.int(index, 0)!\n        language = rows.string(index, 1)!\n        row0 = done.get(id) ?? return {class}.fill#(rows, index + 1, done)\n"
        );
        for (position, column) in table.translated.iter().enumerate() {
            let name = &column.name;
            let _ = writeln!(
                fill,
                "        value{position} = rows.{}(index, {})!\n        row{} = value{position} ? row{position}.with({name} = row{position}.{name}.with_language(language, value{position})) : row{position}",
                reader(column.kind, true),
                position + 2,
                position + 1
            );
        }
        let _ = writeln!(
            fill,
            "        {class}.fill#(rows, index + 1, done.with(id, row{}))\n    }}\n",
            table.translated.len()
        );
        out.push_str(&fill);
        // The rows in their order, each with the default language's values
        // (a failure when a required one has none) and the language read.
        let mut finish = format!(
            "    fun finish#(found: List<{class}>, index: Int, filled: Map<Int, {class}>, language: String?, done: List<{class}>) -> List<{class}> ! {error} {{\n        original = found.get(index) ?? return done\n        row0 = filled.get(original.id) ?? original\n"
        );
        for (position, column) in table.translated.iter().enumerate() {
            let name = &column.name;
            let next = position + 1;
            if column.optional {
                let _ = writeln!(
                    finish,
                    "        row{next} = if row{position}.{name}.values.contains_key({default_text}) {{ row{position} }} else {{ row{position}.with({name} = row{position}.{name}.with_language({default_text}, none)) }}"
                );
            } else {
                let _ = writeln!(
                    finish,
                    "        if !row{position}.{name}.values.contains_key({default_text}) {{\n            fail {sql}.SqlError({short}, \"{what} {{row{position}.id}} has no {name} in {default}\")\n        }}\n        row{next} = row{position}"
                );
            }
        }
        let last = table.translated.len();
        let picked: Vec<String> = table
            .translated
            .iter()
            .map(|column| {
                format!(
                    "{} = row{last}.{}.with(language = language)",
                    column.name, column.name
                )
            })
            .collect();
        let _ = writeln!(
            finish,
            "        picked = row{last}.with({})\n        {class}.finish#(found, index + 1, filled, language, done.append(picked))\n    }}\n",
            picked.join(", ")
        );
        out.push_str(&finish);
        // Writing: the default language's required values first.
        let mut declared = Vec::new();
        let mut names = Vec::new();
        for column in &table.translated {
            let ty = self.type_text(column.kind, column.optional);
            declared.push(format!("{}: {sql}.Translated<{ty}>", column.name));
            names.push(column.name.clone());
        }
        let mut check = format!(
            "    fun check_translations#({}) -> Bool ! {error} {{\n",
            declared.join(", ")
        );
        for column in table.translated.iter().filter(|column| !column.optional) {
            let name = &column.name;
            let _ = writeln!(
                check,
                "        if !{sql}.translated_values({name}, {default_text}).contains_key({default_text}) {{\n            fail {sql}.SqlError({short}, \"a {what} needs its {name} in {default}\")\n        }}"
            );
        }
        check.push_str("        true\n    }\n\n");
        out.push_str(&check);
        let values: Vec<String> = names
            .iter()
            .map(|name| {
                format!("        {name}#values = {sql}.translated_values({name}, {default_text})")
            })
            .collect();
        let keys: Vec<String> = names
            .iter()
            .map(|name| format!("{name}#values.keys()"))
            .collect();
        let maps: Vec<String> = names.iter().map(|name| format!("{name}#values")).collect();
        let _ = writeln!(
            out,
            "    fun write_translations#(id: Int, {}) -> Bool ! {error} {{\n{}\n        empty#: List<String> = []\n        languages# = empty#.append_all({}).to_set().to_list()\n        {class}.write_languages#(id, languages#, 0, {})\n    }}\n",
            declared.join(", "),
            values.join("\n"),
            keys.join(").append_all("),
            maps.join(", ")
        );
        let mut map_parameters = Vec::new();
        let mut encoded = vec![
            format!("{sql}.encode_int(id)"),
            format!("{sql}.encode_string(language)"),
        ];
        for column in &table.translated {
            let ty = self.type_text(column.kind, column.optional);
            map_parameters.push(format!("values_{}: Map<String, {ty}>", column.name));
            encoded.push(format!(
                "{sql}.{}(values_{}.get(language))",
                encoder(column.kind, true),
                column.name
            ));
        }
        let call = self.run(
            schema_index,
            &self.translation_writes(schema_index, table_index),
            &literal(&self.upsert(schema_index, table_index)),
            &format!("[{}]", encoded.join(", ")),
        );
        let _ = writeln!(
            out,
            "    fun write_languages#(id: Int, languages: List<String>, index: Int, {}) -> Bool ! {error} {{\n        language = languages.get(index) ?? return true\n        {class}.known_language#(language)!\n        {call}!\n        {class}.write_languages#(id, languages, index + 1, {})\n    }}\n",
            map_parameters.join(", "),
            names
                .iter()
                .map(|name| format!("values_{name}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        out
    }

    fn table(&mut self, schema_index: usize, table_index: usize) {
        let schema = &self.schemas[schema_index];
        let table = schema.tables[table_index].clone();
        // A translation table's rows are read and written by its table's
        // class.
        if table.translation_of.is_some() {
            return;
        }
        let class = self.name(&table.class);
        let query = self.name(&format!("{}.Query", table.class));
        let fetched = self.name(&format!("{}.Fetched", table.class));
        let sql = self.sql();
        let error = format!("{sql}.SqlError");
        let short = literal(&schema.short);
        let table_sql = quote(&table.sql);
        let columns = table.column_list();
        let what = snake_case_words(&table.short);

        // The tables each kind of statement reaches.
        let reads = schema.reach(&schema.referenced_from(table_index));
        let with_reads = |operation: Operation| {
            let mut touches = schema.referenced_from(table_index);
            touches.push((table.sql.clone(), operation));
            schema.reach(&touches)
        };
        let inserts = with_reads(Operation::Insert);
        let updates = with_reads(Operation::Update);
        let deletes = with_reads(Operation::Delete);
        let read_self = schema.reach(&[(table.sql.clone(), Operation::Read)]);

        let mut out = String::new();
        let _ = writeln!(out, "class {class} {{");
        for column in &table.columns {
            let ty = self.column_type(column);
            let _ = writeln!(out, "    {}: {ty}", column.name);
        }
        for column in &table.translated {
            let ty = self.type_text(column.kind, column.optional);
            let _ = writeln!(out, "    {}: {sql}.Translated<{ty}>", column.name);
        }
        out.push('\n');
        // An enum column is stored as text: the variant's name, or the JSON
        // object of a variant with fields.
        for column in &table.columns {
            let Some(enumeration) = &column.enumeration else {
                continue;
            };
            let ty = self.name(enumeration);
            let to_json = self.name("json.to_json");
            let parse = self.name("json.parse");
            let name = &column.name;
            let _ = writeln!(
                out,
                "    fun {name}_text#(value: {ty}) -> String {{\n        text = {to_json}(value)\n        if text.starts_with(\"\\\"\") {{ text.slice(1, text.length() - 1) }} else {{ text }}\n    }}\n"
            );
            let _ = writeln!(
                out,
                "    fun {name}_value#(text: String) -> {ty} {{\n        json_text = if text.starts_with(\"\\{{\") {{ text }} else {{ \"\\\"{{text}}\\\"\" }}\n        match {parse}<{ty}>(json_text) {{\n            Failure(error) => panic(\"column {name}: {{error.message}}\")\n            value => value\n        }}\n    }}\n"
            );
            let _ = writeln!(
                out,
                "    fun {name}_optional_text#(value: {ty}?) -> String? {{\n        match value {{\n            none => none\n            present => {class}.{name}_text#(present)\n        }}\n    }}\n"
            );
            let _ = writeln!(
                out,
                "    fun {name}_optional_value#(text: String?) -> {ty}? {{\n        match text {{\n            none => none\n            present => {class}.{name}_value#(present)\n        }}\n    }}\n"
            );
        }
        let reads_of: Vec<String> = table
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let read = format!(
                    "rows.{}(row, {index})!",
                    reader(column.kind, column.optional)
                );
                match (&column.enumeration, column.optional) {
                    (Some(_), false) => format!("{class}.{}_value#({read})", column.name),
                    (Some(_), true) => format!("{class}.{}_optional_value#({read})", column.name),
                    (None, _) => read,
                }
            })
            .collect();
        // Translated columns are read empty, then filled from the
        // translation table.
        let mut reads_of = reads_of;
        for column in &table.translated {
            reads_of.push(format!("{class}.empty#{}()", column.name));
        }
        out.push_str(&self.readers(&class, &sql, &reads_of));
        if !table.translated.is_empty() {
            let translations = self.translations(schema_index, table_index);
            out.push_str(&translations);
        }
        let translate_all = |list: &str, language: &str| {
            if table.translated.is_empty() {
                list.to_string()
            } else {
                format!("{class}.translate_all#({list}, {language})!")
            }
        };
        // Queries start from the table.
        let _ = writeln!(
            out,
            "\n    fun query#() -> {query} {{\n        {query}(\"\", [], \"\", none, 0, none)\n    }}\n"
        );
        for (name, call) in [
            (
                "filter#(condition: String, values: List<String>)",
                "filter#(condition, values)",
            ),
            (
                "exclude#(condition: String, values: List<String>)",
                "exclude#(condition, values)",
            ),
            ("order_by#(order: String)", "order_by#(order)"),
            ("limit(count: Int)", "limit(count)"),
            ("skip(count: Int)", "skip(count)"),
        ] {
            let _ = writeln!(
                out,
                "    fun {name} -> {query} {{\n        {class}.query#().{call}\n    }}\n"
            );
        }
        for (name, result) in [
            ("all", format!("List<{class}>")),
            ("first", format!("{class}?")),
            ("count", "Int".to_string()),
            ("exists", "Bool".to_string()),
        ] {
            let _ = writeln!(
                out,
                "    fun {name}() -> {result} ! {error} {{\n        {class}.query#().{name}()\n    }}\n"
            );
        }
        let _ = writeln!(
            out,
            "    fun get#(condition: String, values: List<String>) -> {class} ! {error} {{\n        {class}.query#().filter#(condition, values).get#()\n    }}\n"
        );
        if !table.translated.is_empty() {
            let _ = writeln!(
                out,
                "    fun language(code: String) -> {query} {{\n        {class}.query#().language(code)\n    }}\n"
            );
        }

        // create: required columns first, then those with defaults.
        let mut required = Vec::new();
        let mut defaulted = Vec::new();
        for column in table.columns.iter().skip(1) {
            let ty = self.column_type(column);
            match &column.default {
                Some(default) => {
                    let marker = self.patch(default);
                    defaulted.push(format!("{}: {ty} = {marker}", column.name));
                }
                None if column.optional => defaulted.push(format!("{}: {ty} = none", column.name)),
                None => required.push(format!("{}: {ty}", column.name)),
            }
        }
        // Translated columns after the others: a plain value is the
        // default language's.
        for column in &table.translated {
            let ty = self.type_text(column.kind, column.optional);
            if column.optional {
                defaulted.push(format!(
                    "{}: {sql}.Translated<{ty}> = {class}.empty#{}()",
                    column.name, column.name
                ));
            } else {
                required.push(format!("{}: {sql}.Translated<{ty}>", column.name));
            }
        }
        let parameters: Vec<String> = required.into_iter().chain(defaulted).collect();
        let inserted: Vec<&schema::TableColumn> = table.columns.iter().skip(1).collect();
        let names: Vec<String> = inserted.iter().map(|column| quote(&column.name)).collect();
        let placeholders: Vec<String> = (1..=inserted.len())
            .map(|index| format!("${index}"))
            .collect();
        let values: Vec<String> = inserted
            .iter()
            .map(|column| {
                format!(
                    "{sql}.{}({})",
                    encoder(column.kind, column.optional),
                    column_text(&class, column, &column.name)
                )
            })
            .collect();
        let statement = if inserted.is_empty() {
            format!("INSERT INTO {table_sql} DEFAULT VALUES RETURNING {columns}")
        } else {
            format!(
                "INSERT INTO {table_sql} ({}) VALUES ({}) RETURNING {columns}",
                names.join(", "),
                placeholders.join(", ")
            )
        };
        let call = self.run(
            schema_index,
            &inserts,
            &literal(&statement),
            &format!("[{}]", values.join(", ")),
        );
        if table.translated.is_empty() {
            let _ = writeln!(
                out,
                "    fun create({}) -> {class} ! {error} {{\n        rows# = {call}!\n        {class}.read#(rows#, 0)\n    }}\n",
                parameters.join(", ")
            );
        } else {
            let names: Vec<&str> = table
                .translated
                .iter()
                .map(|column| column.name.as_str())
                .collect();
            let names = names.join(", ");
            let _ = writeln!(
                out,
                "    fun create({}) -> {class} ! {error} {{\n        {class}.check_translations#({names})!\n        rows# = {call}!\n        created# = {class}.read#(rows#, 0)!\n        {class}.write_translations#(created#.id, {names})!\n        {class}.by_id#(created#.id)\n    }}\n",
                parameters.join(", ")
            );
        }

        // How often the table was written, for rows fetched ahead.
        let call = self.run(schema_index, &read_self, "\"\"", "[]");
        let _ = writeln!(
            out,
            "    fun version#() -> Int ! {error} {{\n        rows = {call}!\n        rows.int(0, 0)\n    }}\n"
        );
        // A row by its id, and the rows of several ids.
        let statement = format!("SELECT {columns} FROM {table_sql} WHERE \"id\" = $1");
        let call = self.run(
            schema_index,
            &read_self,
            &literal(&statement),
            &format!("[{sql}.encode_int(id)]"),
        );
        let _ = writeln!(
            out,
            "    fun by_id#(id: Int) -> {class} ! {error} {{\n        rows = {call}!\n        if rows.count == 0 {{\n            fail {sql}.SqlError({short}, \"no {what} has id {{id}}\")\n        }}\n        found = {class}.read#(rows, 0)!\n        translated = {}\n        translated.first() ?? fail {sql}.SqlError({short}, \"no {what} has id {{id}}\")\n    }}\n",
            translate_all("[found]", "none")
        );
        let statement_text = format!(
            "{} + {sql}.parameter_list(ids.length()) + \")\"",
            literal(&format!(
                "SELECT {columns} FROM {table_sql} WHERE \"id\" IN ("
            ))
        );
        let call = self.run(
            schema_index,
            &read_self,
            &statement_text,
            &format!("ids.map({sql}.encode_int)"),
        );
        let _ = writeln!(
            out,
            "    fun fetch_many#(ids: List<Int>) -> {fetched} {{\n        empty: Map<Int, {class}> = Map()\n        version = match {class}.version#() {{\n            Failure(_) => return {fetched}(empty, -1)\n            version => version\n        }}\n        if ids.is_empty() || ids.length() > 30000 {{\n            return {fetched}(empty, version)\n        }}\n        found = match {call} {{\n            Failure(_) => return {fetched}(empty, -1)\n            rows => {class}.read_all#(rows, 0, [])\n        }}\n        match found {{\n            Failure(_) => {fetched}(empty, -1)\n            list => {fetched}({class}.by_ids#(list, 0, empty), version)\n        }}\n    }}\n"
        );
        if !table.translated.is_empty() {
            // Rows fetched ahead have their translations too.
            out = out.replace(
                &format!("            list => {fetched}({class}.by_ids#(list, 0, empty), version)"),
                &format!("            list => match {class}.translate_all#(list, none) {{\n                Failure(_) => {fetched}(empty, -1)\n                translated => {fetched}({class}.by_ids#(translated, 0, empty), version)\n            }}"),
            );
        }
        let _ = writeln!(
            out,
            "    fun by_ids#(rows: List<{class}>, index: Int, done: Map<Int, {class}>) -> Map<Int, {class}> {{\n        row = rows.get(index) ?? return done\n        {class}.by_ids#(rows, index + 1, done.with(row.id, row))\n    }}\n"
        );

        // save and delete, on a row.
        let changed: Vec<&schema::TableColumn> = table.columns.iter().skip(1).collect();
        let assignments: Vec<String> = changed
            .iter()
            .enumerate()
            .map(|(index, column)| format!("{} = ${}", quote(&column.name), index + 1))
            .collect();
        let mut values: Vec<String> = changed
            .iter()
            .map(|column| {
                format!(
                    "{sql}.{}({})",
                    encoder(column.kind, column.optional),
                    column_text(&class, column, &format!("self.{}", column.name))
                )
            })
            .collect();
        values.push(format!("{sql}.encode_int(self.id)"));
        if !changed.is_empty() || !table.translated.is_empty() {
            let statement = format!(
                "UPDATE {table_sql} SET {} WHERE \"id\" = ${} RETURNING {columns}",
                assignments.join(", "),
                changed.len() + 1
            );
            let call = self.run(
                schema_index,
                &updates,
                &literal(&statement),
                &format!("[{}]", values.join(", ")),
            );
            if table.translated.is_empty() {
                let _ = writeln!(
                    out,
                    "    fun save() -> {class} ! {error} {{\n        rows = {call}!\n        if rows.count == 0 {{\n            fail {sql}.SqlError({short}, \"no {what} has id {{self.id}}\")\n        }}\n        {class}.read#(rows, 0)\n    }}\n"
                );
            } else {
                let names: Vec<String> = table
                    .translated
                    .iter()
                    .map(|column| format!("self.{}", column.name))
                    .collect();
                let names = names.join(", ");
                // Without other columns, the row's existence is checked by
                // reading it.
                let update = if changed.is_empty() {
                    format!("        {class}.by_id#(self.id)!\n")
                } else {
                    format!(
                        "        rows = {call}!\n        if rows.count == 0 {{\n            fail {sql}.SqlError({short}, \"no {what} has id {{self.id}}\")\n        }}\n"
                    )
                };
                let _ = writeln!(
                    out,
                    "    fun save() -> {class} ! {error} {{\n        {class}.check_translations#({names})!\n{update}        {class}.write_translations#(self.id, {names})!\n        {class}.by_id#(self.id)\n    }}\n"
                );
            }
        }
        let statement = format!("DELETE FROM {table_sql} WHERE \"id\" = $1");
        let call = self.run(
            schema_index,
            &deletes,
            &literal(&statement),
            &format!("[{sql}.encode_int(self.id)]"),
        );
        let _ = writeln!(
            out,
            "    fun delete() -> Int ! {error} {{\n        rows# = {call}!\n        rows#.changed\n    }}\n"
        );

        // One language of the row's translated columns.
        if !table.translated.is_empty() {
            let mut parameters = vec!["language: String".to_string()];
            let mut values = vec![
                format!("{sql}.encode_int(self.id)"),
                format!("{sql}.encode_string(language)"),
            ];
            for column in &table.translated {
                let ty = self.type_text(column.kind, true);
                parameters.push(format!("{}: {ty} = none", column.name));
                values.push(format!(
                    "{sql}.{}({})",
                    encoder(column.kind, true),
                    column.name
                ));
            }
            let call = self.run(
                schema_index,
                &self.translation_writes(schema_index, table_index),
                &literal(&self.upsert(schema_index, table_index)),
                &format!("[{}]", values.join(", ")),
            );
            let _ = writeln!(
                out,
                "    fun translate({}) -> {class} ! {error} {{\n        {class}.known_language#(language)!\n        {call}!\n        {class}.by_id#(self.id)\n    }}\n",
                parameters.join(", ")
            );
        }

        // Fetching what a reference refers to.
        for column in &table.columns {
            let Some(reference) = &column.reference else {
                continue;
            };
            let target = self.name(&schema.tables[reference.table].class);
            let target_fetched =
                self.name(&format!("{}.Fetched", schema.tables[reference.table].class));
            if column.optional {
                let _ = writeln!(
                    out,
                    "    fun fetch#{}() -> {target}? ! {error} {{\n        id = self.{} ?? return none\n        {target}.by_id#(id)!\n    }}\n",
                    reference.name, column.name
                );
                let _ = writeln!(
                    out,
                    "    fun fetched#{}(fetched: {target_fetched}) -> {target}? ! {error} {{\n        id = self.{} ?? return none\n        fetched.find(id)!\n    }}\n",
                    reference.name, column.name
                );
                let _ = writeln!(
                    out,
                    "    fun ids#{}(rows: List<{class}>, index: Int, done: List<Int>) -> List<Int> {{\n        row = rows.get(index) ?? return done\n        id = row.{} ?? return {class}.ids#{}(rows, index + 1, done)\n        {class}.ids#{}(rows, index + 1, done.append(id))\n    }}\n",
                    reference.name, column.name, reference.name, reference.name
                );
            } else {
                let _ = writeln!(
                    out,
                    "    fun fetch#{}() -> {target} ! {error} {{\n        {target}.by_id#(self.{})\n    }}\n",
                    reference.name, column.name
                );
                let _ = writeln!(
                    out,
                    "    fun fetched#{}(fetched: {target_fetched}) -> {target} ! {error} {{\n        fetched.find(self.{})\n    }}\n",
                    reference.name, column.name
                );
                let _ = writeln!(
                    out,
                    "    fun ids#{}(rows: List<{class}>, index: Int, done: List<Int>) -> List<Int> {{\n        row = rows.get(index) ?? return done\n        {class}.ids#{}(rows, index + 1, done.append(row.{}))\n    }}\n",
                    reference.name, reference.name, column.name
                );
            }
            let _ = writeln!(
                out,
                "    fun prefetch#{}(rows: List<{class}>) -> {target_fetched} {{\n        {target}.fetch_many#({class}.ids#{}(rows, 0, []).to_set().to_list())\n    }}\n",
                reference.name, reference.name
            );
        }
        // Reading many-to-many relations, from either side.
        let mut relation_classes = String::new();
        for (name, side) in schema.sides(table_index) {
            let (methods, classes) = self.relation(schema_index, &name, &side);
            out.push_str(&methods);
            relation_classes.push_str(&classes);
        }
        out.push_str("}\n\n");
        out.push_str(&relation_classes);

        // The rows of several ids, fetched at once: used while the table
        // is not written, else each row is fetched again.
        let _ = writeln!(
            out,
            "class {fetched} {{\n    rows: Map<Int, {class}>\n    version: Int\n\n    fun find(id: Int) -> {class} ! {error} {{\n        current = {class}.version#()!\n        if current != self.version {{\n            return {class}.by_id#(id)\n        }}\n        self.rows.get(id) ?? {class}.by_id#(id)\n    }}\n}}\n"
        );

        // The query class.
        let select = |columns: &str| {
            format!(
                "{sql}.select({}, self.where_sql, self.order, self.limit#, self.skip#)",
                literal(&format!("SELECT {columns} FROM {table_sql}"))
            )
        };
        let all_call = self.run(schema_index, &reads, &select(&columns), "self.parameters");
        let count_statement = format!(
            "\"SELECT COUNT(*) FROM (\" + {} + \") AS counted\"",
            select("1")
        );
        let count_call = self.run(schema_index, &reads, &count_statement, "self.parameters");
        let ids = select("\"id\"");
        let delete_statement = format!(
            "{} + {sql}.number_parameters({ids}, 1) + \")\"",
            literal(&format!("DELETE FROM {table_sql} WHERE \"id\" IN ("))
        );
        let delete_call = self.run(schema_index, &deletes, &delete_statement, "self.parameters");
        let update_statement = format!(
            "{} + {sql}.number_parameters(assignments, 1) + {} + {sql}.number_parameters({ids}, values.length() + 1) + \")\"",
            literal(&format!("UPDATE {table_sql} SET ")),
            literal(" WHERE \"id\" IN (")
        );
        let update_call = self.run(
            schema_index,
            &updates,
            &update_statement,
            "values.append_all(self.parameters)",
        );
        let all_call = all_call.replace(
            &select(&columns),
            &format!("{sql}.number_parameters({}, 1)", select(&columns)),
        );
        let count_call = count_call.replace(
            &count_statement,
            &format!("{sql}.number_parameters({count_statement}, 1)"),
        );
        let language_method = if table.translated.is_empty() {
            String::new()
        } else {
            format!(
                "    fun language(code: String) -> {query} {{\n        self.with(language# = code)\n    }}\n\n"
            )
        };
        let all_translated = translate_all("found", "self.language#")
            .trim_end_matches('?')
            .to_string();
        let _ = writeln!(
            out,
            "class {query} {{\n    where_sql: String\n    parameters: List<String>\n    order: String\n    limit#: Int?\n    skip#: Int\n    language#: String?\n\n{language_method}    fun filter#(condition: String, values: List<String>) -> {query} {{\n        expanded = {sql}.expand_lists(condition, values)\n        self.with(where_sql = {sql}.both(self.where_sql, expanded.text), parameters = self.parameters.append_all(expanded.values))\n    }}\n\n    fun exclude#(condition: String, values: List<String>) -> {query} {{\n        self.filter#(\"NOT (\" + condition + \")\", values)\n    }}\n\n    fun order_by#(order: String) -> {query} {{\n        self.with(order = order)\n    }}\n\n    fun limit(count: Int) -> {query} {{\n        self.with(limit# = count)\n    }}\n\n    fun skip(count: Int) -> {query} {{\n        self.with(skip# = count)\n    }}\n\n    fun all() -> List<{class}> ! {error} {{\n        rows = {all_call}!\n        empty: List<{class}> = []\n        found = {class}.read_all#(rows, 0, empty)!\n        {all_translated}\n    }}\n\n    fun first() -> {class}? ! {error} {{\n        found = self.with(limit# = 1).all()!\n        found.first()\n    }}\n\n    fun get#() -> {class} ! {error} {{\n        found = self.with(limit# = 2).all()!\n        if found.length() > 1 {{\n            fail {sql}.SqlError({short}, \"more than one {what} matches\")\n        }}\n        found.first() ?? fail {sql}.SqlError({short}, \"no {what} matches\")\n    }}\n\n    fun only#() -> {class} ! {error} {{\n        self.get#()\n    }}\n\n    fun count() -> Int ! {error} {{\n        rows = {count_call}!\n        rows.int(0, 0)\n    }}\n\n    fun exists() -> Bool ! {error} {{\n        found = self.with(limit# = 1).count()!\n        found > 0\n    }}\n\n    fun delete() -> Int ! {error} {{\n        rows = {delete_call}!\n        rows.changed\n    }}\n\n    fun update#(assignments: String, values: List<String>) -> Int ! {error} {{\n        rows = {update_call}!\n        rows.changed\n    }}\n}}\n"
        );
        self.source.push_str(&out);
    }
}

impl Generator<'_> {
    /// A relation read from `side.near`'s rows as `name`: the methods of the
    /// row class (`fetch#name` and those fetching ahead for loops), and the
    /// classes of the relation and of the rows fetched ahead.
    fn relation(
        &mut self,
        schema_index: usize,
        name: &str,
        side: &schema::Side,
    ) -> (String, String) {
        let schema = &self.schemas[schema_index];
        let near = schema.tables[side.near].clone();
        let far = schema.tables[side.far].clone();
        let link = schema.tables[side.link].clone();
        let relation = schema.relations[side.relation].clone();
        let class = self.name(&near.class);
        let far_class = self.name(&far.class);
        let far_query = self.name(&format!("{}.Query", far.class));
        let link_class = self.name(&link.class);
        let relation_class = self.name(&format!("{}.{name}#Relation", near.class));
        let ahead_class = self.name(&format!("{}.{name}#Ahead", near.class));
        let sql = self.sql();
        let error = format!("{sql}.SqlError");
        let link_sql = quote(&link.sql);
        let near_column = quote(&side.near_column);
        let far_column = quote(&side.far_column);
        let far_sql = quote(&far.sql);

        // The related rows as a query of their table, in the order they
        // were linked.
        let condition = literal(&format!(
            "\"id\" IN (SELECT {far_column} FROM {link_sql} WHERE {near_column} = ?)"
        ));
        let order = literal(&format!(
            "(SELECT MIN(\"k\".\"id\") FROM {link_sql} AS \"k\" WHERE \"k\".{far_column} = {far_sql}.\"id\" AND \"k\".{near_column} = "
        ));
        let query = format!(
            "{far_class}.query#().filter#({condition}, [{sql}.encode_int(self.id)]).order_by#({order} + \"{{self.id}})\")"
        );
        let mut methods = String::new();
        let _ = writeln!(
            methods,
            "    fun fetch#{name}() -> {relation_class} {{\n        {relation_class}(self.id, {query}, none, 0, 0)\n    }}\n"
        );
        let _ = writeln!(
            methods,
            "    fun fetched#{name}(ahead: {ahead_class}) -> {relation_class} {{\n        {relation_class}(self.id, {query}, ahead.rows, ahead.far_version, ahead.link_version)\n    }}\n"
        );
        let _ = writeln!(
            methods,
            "    fun ids#{name}(rows: List<{class}>, index: Int, done: List<Int>) -> List<Int> {{\n        row = rows.get(index) ?? return done\n        {class}.ids#{name}(rows, index + 1, done.append(row.id))\n    }}\n"
        );
        let _ = writeln!(
            methods,
            "    fun prefetch#{name}(rows: List<{class}>) -> {ahead_class} {{\n        {ahead_class}.fetch#({class}.ids#{name}(rows, 0, []).to_set().to_list())\n    }}\n"
        );

        let mut classes = String::new();
        // Every linked row of several rows at once, for a loop.
        let far_columns: Vec<String> = far
            .columns
            .iter()
            .map(|column| format!("\"f\".{}", quote(&column.name)))
            .collect();
        let statement = format!(
            "{} + {sql}.parameter_list(ids.length()) + \") ORDER BY \\\"k\\\".\\\"id\\\"\"",
            literal(&format!(
                "SELECT {}, \"k\".{near_column} FROM {link_sql} AS \"k\" JOIN {far_sql} AS \"f\" ON \"f\".\"id\" = \"k\".{far_column} WHERE \"k\".{near_column} IN (",
                far_columns.join(", ")
            ))
        );
        let reads = schema.reach(&[
            (link.sql.clone(), Operation::Read),
            (far.sql.clone(), Operation::Read),
        ]);
        let call = self.run(
            schema_index,
            &reads,
            &statement,
            &format!("ids.map({sql}.encode_int)"),
        );
        let width = far.columns.len();
        // Rows with translated columns read their languages in one query.
        let translate = if far.translated.is_empty() {
            "read".to_string()
        } else {
            format!("{far_class}.translate_all#(read, none)!")
        };
        let _ = writeln!(
            classes,
            "class {ahead_class} {{\n    rows: Map<Int, List<{far_class}>>\n    far_version: Int\n    link_version: Int\n\n    fun fetch#(ids: List<Int>) -> {ahead_class} {{\n        empty: Map<Int, List<{far_class}>> = Map()\n        far_version = match {far_class}.version#() {{\n            Failure(_) => return {ahead_class}(empty, -1, -1)\n            version => version\n        }}\n        link_version = match {link_class}.version#() {{\n            Failure(_) => return {ahead_class}(empty, -1, -1)\n            version => version\n        }}\n        if ids.length() > 30000 {{\n            return {ahead_class}(empty, -1, -1)\n        }}\n        if ids.is_empty() {{\n            return {ahead_class}(empty, far_version, link_version)\n        }}\n        found = match {call} {{\n            Failure(_) => return {ahead_class}(empty, -1, -1)\n            rows => {ahead_class}.read#(rows, empty)\n        }}\n        match found {{\n            Failure(_) => {ahead_class}(empty, -1, -1)\n            grouped => {ahead_class}(grouped, far_version, link_version)\n        }}\n    }}\n\n    fun read#(rows: {sql}.Rows, empty: Map<Int, List<{far_class}>>) -> Map<Int, List<{far_class}>> ! {error} {{\n        none_read: List<{far_class}> = []\n        read = {far_class}.read_all#(rows, 0, none_read)!\n        found = {translate}\n        {ahead_class}.group#(rows, found, 0, empty)\n    }}\n\n    fun group#(rows: {sql}.Rows, found: List<{far_class}>, index: Int, done: Map<Int, List<{far_class}>>) -> Map<Int, List<{far_class}>> ! {error} {{\n        row = found.get(index) ?? return done\n        owner = rows.int(index, {width})!\n        empty: List<{far_class}> = []\n        list = done.get(owner) ?? empty\n        {ahead_class}.group#(rows, found, index + 1, done.with(owner, list.append(row)))\n    }}\n}}\n"
        );

        // Changing the links.
        let insert = schema.reach(&[(link.sql.clone(), Operation::Insert)]);
        let delete = schema.reach(&[(link.sql.clone(), Operation::Delete)]);
        // With a declared link table, its other columns are given to `add`.
        let extras: Vec<schema::TableColumn> = link
            .columns
            .iter()
            .skip(1)
            .filter(|column| column.name != side.near_column && column.name != side.far_column)
            .cloned()
            .collect();
        let mut required = Vec::new();
        let mut defaulted = Vec::new();
        for column in &extras {
            let ty = self.column_type(column);
            match &column.default {
                Some(default) => {
                    let marker = self.patch(default);
                    defaulted.push(format!("{}: {ty} = {marker}", column.name));
                }
                None if column.optional => defaulted.push(format!("{}: {ty} = none", column.name)),
                None => required.push(format!("{}: {ty}", column.name)),
            }
        }
        let can_set = required.is_empty();
        let mut parameters = vec![format!("row: {far_class}")];
        parameters.extend(required);
        parameters.extend(defaulted);
        let mut names = vec![near_column.clone(), far_column.clone()];
        let mut values = vec![
            format!("{sql}.encode_int(self.owner#)"),
            format!("{sql}.encode_int(row.id)"),
        ];
        for column in &extras {
            names.push(quote(&column.name));
            values.push(format!(
                "{sql}.{}({})",
                encoder(column.kind, column.optional),
                column_text(&link_class, column, &column.name)
            ));
        }
        let places: Vec<String> = (1..=names.len()).map(|index| format!("${index}")).collect();
        let add_statement = if relation.through {
            format!(
                "INSERT INTO {link_sql} ({}) SELECT {} WHERE NOT EXISTS (SELECT 1 FROM {link_sql} WHERE {near_column} = $1 AND {far_column} = $2)",
                names.join(", "),
                places.join(", ")
            )
        } else {
            format!(
                "INSERT INTO {link_sql} ({}) VALUES ({}) ON CONFLICT DO NOTHING",
                names.join(", "),
                places.join(", ")
            )
        };
        let add_call = self.run(
            schema_index,
            &insert,
            &literal(&add_statement),
            &format!("[{}]", values.join(", ")),
        );
        let remove_call = self.run(
            schema_index,
            &delete,
            &literal(&format!(
                "DELETE FROM {link_sql} WHERE {near_column} = $1 AND {far_column} = $2"
            )),
            &format!("[{sql}.encode_int(self.owner#), {sql}.encode_int(row.id)]"),
        );
        let clear_call = self.run(
            schema_index,
            &delete,
            &literal(&format!("DELETE FROM {link_sql} WHERE {near_column} = $1")),
            &format!("[{sql}.encode_int(self.owner#)]"),
        );
        let keep_statement = format!(
            "{} + (if ids.is_empty() {{ \"\" }} else {{ {} + {sql}.parameters_from(2, ids.length()) + \")\" }})",
            literal(&format!("DELETE FROM {link_sql} WHERE {near_column} = $1")),
            literal(&format!(" AND {far_column} NOT IN ("))
        );
        let keep_call = self.run(
            schema_index,
            &delete,
            &keep_statement,
            &format!("[{sql}.encode_int(self.owner#)].append_all(ids.map({sql}.encode_int))"),
        );
        let mut body = String::new();
        let _ = writeln!(
            body,
            "class {relation_class} {{\n    owner#: Int\n    query#: {far_query}\n    ahead#: Map<Int, List<{far_class}>>?\n    far_version#: Int\n    link_version#: Int\n"
        );
        for (signature, call) in [
            (
                "filter#(condition: String, values: List<String>)",
                "filter#(condition, values)",
            ),
            (
                "exclude#(condition: String, values: List<String>)",
                "exclude#(condition, values)",
            ),
            ("order_by#(order: String)", "order_by#(order)"),
            ("limit(count: Int)", "limit(count)"),
            ("skip(count: Int)", "skip(count)"),
        ] {
            let _ = writeln!(
                body,
                "    fun {signature} -> {far_query} {{\n        self.query#.{call}\n    }}\n"
            );
        }
        let _ = writeln!(
            body,
            "    fun rows_ahead#() -> List<{far_class}>? ! {error} {{\n        rows = self.ahead# ?? return none\n        far = {far_class}.version#()!\n        linked = {link_class}.version#()!\n        if far != self.far_version# || linked != self.link_version# {{\n            return none\n        }}\n        empty: List<{far_class}> = []\n        rows.get(self.owner#) ?? empty\n    }}\n"
        );
        for (method, result, from_ahead) in [
            ("all", format!("List<{far_class}>"), "rows"),
            ("first", format!("{far_class}?"), "rows.first()"),
            ("count", "Int".to_string(), "rows.length()"),
            ("exists", "Bool".to_string(), "!rows.is_empty()"),
        ] {
            let _ = writeln!(
                body,
                "    fun {method}() -> {result} ! {error} {{\n        found = self.rows_ahead#()!\n        rows = found ?? return self.query#.{method}()\n        {from_ahead}\n    }}\n"
            );
        }
        let _ = writeln!(
            body,
            "    fun only#() -> {far_class} ! {error} {{\n        self.query#.get#()\n    }}\n\n    fun get#(condition: String, values: List<String>) -> {far_class} ! {error} {{\n        self.query#.filter#(condition, values).get#()\n    }}\n"
        );
        let _ = writeln!(
            body,
            "    fun add({}) -> Unit ! {error} {{\n        {add_call}!\n    }}\n",
            parameters.join(", ")
        );
        let _ = writeln!(
            body,
            "    fun remove(row: {far_class}) -> Unit ! {error} {{\n        {remove_call}!\n    }}\n"
        );
        let _ = writeln!(
            body,
            "    fun clear() -> Unit ! {error} {{\n        {clear_call}!\n    }}\n"
        );
        if can_set {
            let _ = writeln!(
                body,
                "    fun set(rows: List<{far_class}>) -> Unit ! {error} {{\n        ids = {class}.ids#{name}#far(rows, 0, [])\n        {keep_call}!\n        self.add_all#(rows, 0)\n    }}\n\n    fun add_all#(rows: List<{far_class}>, index: Int) -> Unit ! {error} {{\n        row = rows.get(index) ?? return\n        self.add(row)!\n        self.add_all#(rows, index + 1)\n    }}\n"
            );
            let _ = writeln!(
                methods,
                "    fun ids#{name}#far(rows: List<{far_class}>, index: Int, done: List<Int>) -> List<Int> {{\n        row = rows.get(index) ?? return done\n        {class}.ids#{name}#far(rows, index + 1, done.append(row.id))\n    }}\n"
            );
        }
        body.push_str("}\n\n");
        classes.push_str(&body);
        (methods, classes)
    }
}

/// `OrderItem` -> `order item`, for messages.
fn snake_case_words(name: &str) -> String {
    schema::snake_case(name).replace('_', " ")
}

// ----- Putting the declarations' expressions in ----------------------------------

fn patch_item(item: &mut Item, patches: &HashMap<String, Expression>) {
    match item {
        Item::Class(class) => {
            for method in &mut class.methods {
                for parameter in &mut method.parameters {
                    if let Parameter::Named {
                        default: Some(default),
                        ..
                    } = parameter
                    {
                        patch_expression(default, patches);
                    }
                }
                for statement in &mut method.body.statements {
                    if let Statement::Expression(expression) = statement {
                        patch_expression(expression, patches);
                    }
                }
            }
        }
        Item::Function(function) => {
            for statement in &mut function.body.statements {
                if let Statement::Expression(expression) = statement {
                    patch_expression(expression, patches);
                }
            }
        }
        _ => {}
    }
}

fn patch_expression(expression: &mut Expression, patches: &HashMap<String, Expression>) {
    if let ExpressionKind::Name(name) = &expression.kind
        && let Some(replacement) = patches.get(name)
    {
        *expression = replacement.clone();
    }
}

// ----- Rewriting the calls -----------------------------------------------------------

/// What a condition does with the last step of a path through references.
type LastStep<'f, 'g, 'a> = dyn FnMut(&mut Rewriter<'g, 'a>, TableId, &Identifier, &mut Vec<Expression>) -> Option<String>
    + 'f;

/// Where a table is: its schema and its index there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct TableId {
    schema: usize,
    table: usize,
}

struct Rewriter<'g, 'a> {
    generator: &'g mut Generator<'a>,
    /// Names bound to a table or one of its queries, innermost scope last.
    scopes: Vec<HashMap<String, TableId>>,
    /// Top-level functions that return a table's rows or one of its
    /// queries (`fun open_loans() -> Loan.Query`).
    functions: HashMap<String, TableId>,
    errors: Vec<Diagnostic>,
    /// The alias a condition's columns are written with, inside a query
    /// joining the rows of relations (`"j1"`).
    qualifier: Option<String>,
    /// The relations a condition reads, joined (see [`Joins`]).
    joins: Option<Joins>,
}

/// A condition reading many-to-many relations (`Project.technologies.name
/// == "Rust"`) is about the rows joined to the row's related rows, so that
/// within one condition the comparisons through a relation are about the
/// same related row: `"id" IN (SELECT "j0"."id" FROM "project" AS "j0" LEFT
/// JOIN "project_technologies" AS "k1" ON ... LEFT JOIN "technology" AS "j1"
/// ON ... WHERE ...)`.
#[derive(Default)]
struct Joins {
    /// The relation names followed from the row, and the alias of the rows
    /// they reach.
    aliases: Vec<(Vec<String>, String)>,
    text: String,
}

fn name_expression(name: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Name(name.to_string()),
        span,
    }
}

fn call(callee: Expression, arguments: Vec<Expression>, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Call {
            callee: Box::new(callee),
            arguments: arguments
                .into_iter()
                .map(|value| Argument { name: None, value })
                .collect(),
        },
        span,
    }
}

fn field(object: Expression, name: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Field {
            object: Box::new(object),
            field: Identifier {
                name: name.to_string(),
                span,
            },
        },
        span,
    }
}

fn string_expression(text: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::String(vec![StringPart::Text(text.to_string())]),
        span,
    }
}

/// `sql.encode_int(value)` and the like.
/// `encode`, for a value given to a table's column: an enum is turned into
/// its text first, by the function its table class has for the column.
fn encode_column(
    value: Expression,
    class: &str,
    column: &schema::TableColumn,
    kind: Kind,
    optional: bool,
) -> Expression {
    if column.enumeration.is_none() || kind != Kind::String {
        return encode(value, kind, optional);
    }
    let span = value.span;
    let function = if optional {
        format!("{}_optional_text#", column.name)
    } else {
        format!("{}_text#", column.name)
    };
    let callee = field(name_expression(class, span), &function, span);
    encode(call(callee, vec![value], span), kind, optional)
}

fn encode(value: Expression, kind: Kind, optional: bool) -> Expression {
    let span = value.span;
    call(
        name_expression(&format!("sql.{}", encoder(kind, optional)), span),
        vec![value],
        span,
    )
}

/// A column named in a condition: `User.age`, or `Order.user.name`
/// through references.
struct ColumnPath {
    root: TableId,
    /// The names after the table: references, then (perhaps) a column.
    steps: Vec<Identifier>,
    /// For a translated column read in a language, `Post.title.in(lang)`:
    /// the language.
    language: Option<Expression>,
}

/// A piece of the text of an `order_by`: SQL, or the language of a
/// translated column as a quoted SQL literal, chosen when the query runs.
enum Piece {
    Text(String),
    Language(Expression),
}

impl<'g, 'a> Rewriter<'g, 'a> {
    fn schemas(&self) -> &'a [Schema] {
        self.generator.schemas
    }

    fn table_named(&self, name: &str) -> Option<TableId> {
        for (schema_index, schema) in self.schemas().iter().enumerate() {
            if let Some(table) = schema.table(name) {
                return Some(TableId {
                    schema: schema_index,
                    table,
                });
            }
        }
        None
    }

    fn table_info(&self, id: TableId) -> &'a schema::Table {
        &self.schemas()[id.schema].tables[id.table]
    }

    fn database_named(&self, name: &str) -> Option<usize> {
        self.schemas().iter().position(|schema| schema.name == name)
    }

    fn lookup(&self, name: &str) -> Option<TableId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn bind(&mut self, name: &str, table: Option<TableId>) {
        if let Some(scope) = self.scopes.last_mut() {
            match table {
                Some(table) => {
                    scope.insert(name.to_string(), table);
                }
                None => {
                    scope.remove(name);
                }
            }
        }
    }

    /// The table of a table name, or of a query built from one.
    fn table_of(&self, expression: &Expression) -> Option<TableId> {
        match &expression.kind {
            ExpressionKind::Name(name) => self.table_named(name).or_else(|| self.lookup(name)),
            ExpressionKind::Call { callee, .. } => match &callee.kind {
                ExpressionKind::Field { object, field }
                    if matches!(
                        field.name.as_str(),
                        "filter"
                            | "exclude"
                            | "order_by"
                            | "limit"
                            | "skip"
                            | "language"
                            | "filter#"
                            | "exclude#"
                            | "order_by#"
                            | "query#"
                    ) =>
                {
                    self.table_of(object)
                }
                ExpressionKind::Name(name) if self.lookup(name).is_none() => {
                    self.functions.get(name).copied()
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The table a type names: `User` or `User.Query`.
    fn table_of_type(&self, type_expression: &TypeExpression) -> Option<TableId> {
        match &type_expression.kind {
            TypeKind::Named { name, arguments } if arguments.is_empty() => {
                self.table_named(&name.name).or_else(|| {
                    name.name
                        .strip_suffix(".Query")
                        .and_then(|table| self.table_named(table))
                })
            }
            _ => None,
        }
    }

    // ----- Walking the program -------------------------------------------

    fn item(&mut self, item: &mut Item) {
        match item {
            Item::Function(function) => self.function(function),
            Item::Class(class) => {
                for field in &mut class.fields {
                    if let Some(default) = &mut field.default {
                        self.expression(default);
                    }
                }
                for method in &mut class.methods {
                    self.function(method);
                }
            }
            Item::Statement(statement) => {
                if self.scopes.is_empty() {
                    self.scopes.push(HashMap::new());
                }
                self.statement(statement);
            }
            _ => {}
        }
    }

    fn function(&mut self, function: &mut Function) {
        let saved = std::mem::take(&mut self.scopes);
        self.function_in_scope(function);
        self.scopes = saved;
    }

    fn function_in_scope(&mut self, function: &mut Function) {
        self.scopes.push(HashMap::new());
        for parameter in &mut function.parameters {
            if let Parameter::Named {
                name,
                type_expression,
                default,
            } = parameter
            {
                if let Some(default) = default {
                    self.expression(default);
                }
                let table = self.table_of_type(type_expression);
                self.bind(&name.name, table);
            }
        }
        self.block(&mut function.body);
        self.scopes.pop();
    }

    fn block(&mut self, block: &mut Block) {
        self.scopes.push(HashMap::new());
        for statement in &mut block.statements {
            self.statement(statement);
        }
        self.scopes.pop();
    }

    fn statement(&mut self, statement: &mut Statement) {
        match statement {
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                self.expression(value);
                let table = type_expression
                    .as_ref()
                    .and_then(|ty| self.table_of_type(ty))
                    .or_else(|| self.table_of(value));
                self.bind(&name.name, table);
            }
            Statement::Expression(expression) => self.expression(expression),
            Statement::Function(function) => self.function_in_scope(function),
        }
    }

    fn expression(&mut self, expression: &mut Expression) {
        match &mut expression.kind {
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner);
                    }
                }
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.expression(item);
                }
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Call { callee, .. } => {
                // The value a method is called on first; the arguments are
                // left for the rewrite, which reads conditions as written.
                if let ExpressionKind::Field { object, .. } = &mut callee.kind {
                    self.expression(object);
                } else {
                    self.expression(callee);
                }
                if !self.rewrite_call(expression)
                    && let ExpressionKind::Call { arguments, .. } = &mut expression.kind
                {
                    for argument in arguments {
                        self.expression(&mut argument.value);
                    }
                }
            }
            ExpressionKind::Field { object, .. } => self.expression(object),
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner) => self.expression(inner),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.expression(subject);
                self.block(then_block);
                if let Some(block) = else_block {
                    self.block(block);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                self.expression(subject);
                self.expression(when_present);
                self.expression(when_absent);
            }
            ExpressionKind::Is { value, .. } => self.expression(value),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition);
                self.block(then_block);
                if let Some(branch) = else_branch {
                    self.expression(branch);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject);
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    if let Some(guard) = &mut arm.guard {
                        self.expression(guard);
                    }
                    self.expression(&mut arm.body);
                    self.scopes.pop();
                }
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                self.expression(iterable);
                self.scopes.push(HashMap::new());
                self.bind(&variable.name, None);
                self.block(body);
                self.scopes.pop();
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => self.block(block),
            ExpressionKind::With { bindings, body } => {
                self.scopes.push(HashMap::new());
                for binding in bindings.iter_mut() {
                    self.expression(&mut binding.value);
                    self.bind(&binding.name.name, None);
                }
                self.block(body);
                self.scopes.pop();
            }
            ExpressionKind::Return(Some(value)) => self.expression(value),
            ExpressionKind::Partial { captured, .. } => {
                for value in captured {
                    self.expression(value);
                }
            }
            _ => {}
        }
    }

    // ----- The calls -----------------------------------------------------

    /// Rewrites a call that needs the compiler's help; whether it did (its
    /// arguments are then done too).
    fn rewrite_call(&mut self, expression: &mut Expression) -> bool {
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return false;
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return false;
        };
        let method = field.name.clone();
        if let ExpressionKind::Name(name) = &object.kind
            && let Some(schema) = self.database_named(name)
            && matches!(method.as_str(), "query" | "execute")
        {
            let arguments = arguments.clone();
            let span = expression.span;
            if let Some(replacement) = self.raw(schema, name, &method, arguments, span) {
                *expression = replacement;
            }
            return true;
        }
        // `query.get()`: the only row of a query.
        if method == "get" && arguments.is_empty() {
            let span = expression.span;
            let object = (**object).clone();
            *expression = call(crate::sql::field(object, "only#", span), Vec::new(), span);
            return true;
        }
        match method.as_str() {
            "filter" | "exclude" | "get" => self.rewrite_condition(expression, &method),
            "order_by" => self.rewrite_order(expression),
            "update" => self.rewrite_update(expression),
            _ => false,
        }
    }

    /// `Shop.query("SELECT ... {value}")`: a function for the statement.
    fn raw(
        &mut self,
        schema: usize,
        database: &str,
        method: &str,
        mut arguments: Vec<Argument>,
        span: Span,
    ) -> Option<Expression> {
        let error = |message: &str, at: Span| Diagnostic::error(message.to_string(), at);
        let Some(first) = arguments
            .first()
            .filter(|argument| argument.name.is_none())
            .cloned()
        else {
            self.errors.push(
                error(&format!("`{method}` takes the SQL as a string"), span)
                    .with_label("the statement is missing"),
            );
            return None;
        };
        let ExpressionKind::String(parts) = &first.value.kind else {
            self.errors.push(
                error("the SQL must be written as a string here", first.value.span)
                    .with_label("not a string literal")
                    .with_help("the compiler reads the statement to know the tables it touches and the rows it gives; put values in with `{value}`"),
            );
            return None;
        };
        let literal_span = first.value.span;
        let parts = parts.clone();
        let mut text = String::new();
        let mut values = Vec::new();
        for part in parts {
            match part {
                StringPart::Text(piece) => text.push_str(&piece),
                StringPart::Interpolation(mut value) => {
                    self.expression(&mut value);
                    values.push(value);
                    let _ = write!(text, "${}", values.len());
                }
            }
        }
        // `tables = [User, Order]`: what a statement the compiler cannot
        // read may touch.
        let mut listed: Option<Vec<String>> = None;
        for argument in arguments.iter_mut().skip(1) {
            let Some(name) = &argument.name else {
                self.errors.push(
                    error("unexpected argument", argument.value.span)
                        .with_label("only `tables = [...]` may follow the SQL"),
                );
                return None;
            };
            if name.name != "tables" || method != "execute" {
                self.errors.push(
                    error(&format!("unknown argument `{}`", name.name), name.span).with_label(
                        if method == "execute" {
                            "only `tables = [...]` may follow the SQL"
                        } else {
                            "`query` takes only the SQL"
                        },
                    ),
                );
                return None;
            }
            let ExpressionKind::List(items) = &argument.value.kind else {
                self.errors.push(
                    error(
                        "expected a list of the database's tables",
                        argument.value.span,
                    )
                    .with_label("like `[User, Order]`"),
                );
                return None;
            };
            let mut found = Vec::new();
            for item in items {
                let table = match &item.kind {
                    ExpressionKind::Name(name) => self
                        .table_named(name)
                        .filter(|table| table.schema == schema),
                    _ => None,
                };
                match table {
                    Some(table) => found.push(self.table_info(table).sql.clone()),
                    None => {
                        self.errors.push(
                            error(
                                &format!("not a table of `{}`", self.schemas()[schema].short),
                                item.span,
                            )
                            .with_label("expected one of its tables"),
                        );
                        return None;
                    }
                }
            }
            listed = Some(found);
        }
        let catalog = self.schemas()[schema].catalog();
        let mut sent = text.clone();
        let (touches, columns, parameter_types) = match analyze::analyze(&text, &catalog) {
            Ok(analysis) => {
                sent = analysis.rewritten(&text);
                if listed.is_some() {
                    self.errors.push(
                        error(
                            "the compiler reads this statement: leave `tables` out",
                            literal_span,
                        )
                        .with_label("its tables are known"),
                    );
                    return None;
                }
                let types: Vec<(Kind, bool)> = (1..=values.len())
                    .map(|number| analysis.parameters[&number])
                    .collect();
                (analysis.touches, analysis.columns, types)
            }
            Err(problem) if problem.unsupported && method == "execute" => match listed {
                Some(tables) if values.is_empty() => (
                    tables
                        .into_iter()
                        .map(|table| (table, Operation::Update))
                        .collect(),
                    None,
                    Vec::new(),
                ),
                Some(_) => {
                    self.errors.push(
                        error(
                            "a statement the compiler cannot read cannot hold `{...}` values",
                            literal_span,
                        )
                        .with_label(problem.message.clone()),
                    );
                    return None;
                }
                None => {
                    self.errors
                        .push(schema::sql_problem(&problem, &first.value).with_help(
                            "list the tables it may change: `execute(\"...\", tables = [User])`",
                        ));
                    return None;
                }
            },
            Err(problem) => {
                self.errors
                    .push(schema::sql_problem(&problem, &first.value));
                return None;
            }
        };
        let tables = self.schemas()[schema].reach(&touches);
        self.generator.count += 1;
        let number = self.generator.count;
        let rows = match (method, columns) {
            ("query", Some(columns)) => {
                // A whole row of a table is that table's class.
                let table = self.schemas()[schema].tables.iter().find(|table| {
                    let relation = table.relation();
                    relation.columns == columns && table.translation_of.is_none()
                });
                Some(match table {
                    Some(table) => table.class.clone(),
                    None => {
                        let full = format!("{database}.Row{number}");
                        self.generator.row_class(&full, &columns);
                        full
                    }
                })
            }
            ("query", None) => {
                self.errors.push(
                    error("this statement gives no rows", literal_span)
                        .with_label("use `execute` for it")
                        .with_help("or add RETURNING to get the changed rows"),
                );
                return None;
            }
            _ => None,
        };
        let function = format!("{method}#{number}");
        self.generator.raw.push(RawStatement {
            schema,
            function: function.clone(),
            text: sent,
            parameters: parameter_types,
            rows,
            tables,
        });
        let callee = field(name_expression(database, span), &function, span);
        Some(call(callee, values, span))
    }

    // ----- Conditions ----------------------------------------------------

    /// `User.age`, `Order.user.name`: a column path, when the expression is one.
    fn column_path(&self, expression: &Expression) -> Option<ColumnPath> {
        let mut steps = Vec::new();
        let mut current = expression;
        let mut language = None;
        // `Post.title.in(lang)`: the column in a language.
        if let ExpressionKind::Call { callee, arguments } = &current.kind
            && let ExpressionKind::Field { object, field } = &callee.kind
            && field.name == "in"
            && let [argument] = arguments.as_slice()
            && argument.name.is_none()
        {
            language = Some(argument.value.clone());
            current = object;
        }
        loop {
            match &current.kind {
                ExpressionKind::Field { object, field } => {
                    steps.push(field.clone());
                    current = object;
                }
                ExpressionKind::Name(name) => {
                    let root = self.table_named(name)?;
                    steps.reverse();
                    return Some(ColumnPath {
                        root,
                        steps,
                        language,
                    });
                }
                _ => return None,
            }
        }
    }

    /// Whether an expression names a column anywhere.
    fn mentions_column(&self, expression: &Expression) -> bool {
        if self
            .column_path(expression)
            .is_some_and(|path| !path.steps.is_empty())
        {
            return true;
        }
        match &expression.kind {
            ExpressionKind::Binary { left, right, .. } => {
                self.mentions_column(left) || self.mentions_column(right)
            }
            ExpressionKind::Unary { operand, .. } => self.mentions_column(operand),
            ExpressionKind::Call { callee, arguments } => {
                self.mentions_column(callee)
                    || arguments
                        .iter()
                        .any(|argument| self.mentions_column(&argument.value))
            }
            ExpressionKind::Field { object, .. } => self.mentions_column(object),
            _ => false,
        }
    }

    /// The tables a condition's columns start from.
    fn roots(&self, expression: &Expression, found: &mut Vec<(TableId, Span)>) {
        if let Some(path) = self.column_path(expression)
            && !path.steps.is_empty()
        {
            found.push((path.root, expression.span));
            return;
        }
        match &expression.kind {
            ExpressionKind::Binary { left, right, .. } => {
                self.roots(left, found);
                self.roots(right, found);
            }
            ExpressionKind::Unary { operand, .. } => self.roots(operand, found),
            ExpressionKind::Call { callee, arguments } => {
                self.roots(callee, found);
                for argument in arguments {
                    self.roots(&argument.value, found);
                }
            }
            ExpressionKind::Field { object, .. } => self.roots(object, found),
            _ => {}
        }
    }

    /// The table a model call's arguments are about, checked against the
    /// one it is called on.
    fn condition_table(
        &mut self,
        expression: &Expression,
        receiver: &Expression,
        arguments: &[Expression],
    ) -> Option<Option<TableId>> {
        let mut roots = Vec::new();
        for argument in arguments {
            self.roots(argument, &mut roots);
        }
        let receiver_table = self.table_of(receiver);
        let Some(&(first, _)) = roots.first() else {
            return Some(None);
        };
        let table = receiver_table.unwrap_or(first);
        for (root, span) in roots {
            if root != table {
                self.errors.push(
                    Diagnostic::error(
                        format!(
                            "this column is of `{}`, but the query is of `{}`",
                            self.table_info(root).short,
                            self.table_info(table).short
                        ),
                        span,
                    )
                    .with_label("from another table")
                    .with_help("follow a reference to reach another table: `Order.user.name`"),
                );
                return None;
            }
        }
        let _ = expression;
        Some(Some(table))
    }

    fn rewrite_condition(&mut self, expression: &mut Expression, method: &str) -> bool {
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return false;
        };
        let ExpressionKind::Field { object, .. } = &callee.kind else {
            return false;
        };
        let values: Vec<Expression> = arguments
            .iter()
            .map(|argument| argument.value.clone())
            .collect();
        let receiver = (**object).clone();
        let receiver_is_table = matches!(&receiver.kind, ExpressionKind::Name(name) if self.table_named(name).is_some());
        let table = match self.condition_table(expression, &receiver, &values) {
            None => return true,
            Some(Some(table)) => table,
            Some(None) => {
                if receiver_is_table {
                    self.errors.push(
                        Diagnostic::error(
                            format!("`{method}` takes a condition on the table's columns"),
                            expression.span,
                        )
                        .with_label("no column here")
                        .with_help("for example `User.filter(User.age > 18)`"),
                    );
                    return true;
                }
                return false;
            }
        };
        if arguments.len() != 1 || arguments[0].name.is_some() {
            self.errors.push(
                Diagnostic::error(format!("`{method}` takes one condition"), expression.span)
                    .with_label("combine conditions with `&&` and `||`"),
            );
            return true;
        }
        let mut parameters = Vec::new();
        let condition = values[0].clone();
        let Some(text) = self.joined_condition(&condition, table, &mut parameters) else {
            return true;
        };
        let span = expression.span;
        let mut receiver = receiver;
        if receiver_is_table {
            receiver = name_expression(&self.table_info(table).class, receiver.span);
        }
        let rewritten = call(
            field(receiver, &format!("{method}#"), span),
            vec![
                string_expression(&text, span),
                Expression {
                    kind: ExpressionKind::List(parameters),
                    span,
                },
            ],
            span,
        );
        *expression = rewritten;
        true
    }

    /// A model call's condition as SQL: joining the rows of the relations
    /// it reads, when it reads any.
    fn joined_condition(
        &mut self,
        expression: &Expression,
        table: TableId,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        if !self.reads_relation(expression) {
            return self.condition(expression, table, parameters);
        }
        self.joins = Some(Joins::default());
        let saved = self.qualifier.replace("\"j0\"".to_string());
        let inner = self.condition(expression, table, parameters);
        self.qualifier = saved;
        let joins = self.joins.take().expect("set above");
        Some(format!(
            "\"id\" IN (SELECT \"j0\".\"id\" FROM {} AS \"j0\"{} WHERE {})",
            quote(&self.table_info(table).sql),
            joins.text,
            inner?
        ))
    }

    /// A Destrier condition as SQL, adding its values to `parameters`.
    fn condition(
        &mut self,
        expression: &Expression,
        table: TableId,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        if !self.mentions_column(expression) {
            // A plain Bool value of the program.
            let mut value = expression.clone();
            self.expression(&mut value);
            parameters.push(encode(value, Kind::Bool, false));
            return Some("?".to_string());
        }
        match &expression.kind {
            ExpressionKind::Binary {
                operator: operator @ (BinaryOperator::And | BinaryOperator::Or),
                left,
                right,
            } => {
                let left = self.condition(left, table, parameters)?;
                let right = self.condition(right, table, parameters)?;
                let word = if *operator == BinaryOperator::And {
                    "AND"
                } else {
                    "OR"
                };
                Some(format!("({left} {word} {right})"))
            }
            ExpressionKind::Unary {
                operator: UnaryOperator::Not,
                operand,
            } => {
                let inner = self.condition(operand, table, parameters)?;
                Some(format!("NOT ({inner})"))
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } if matches!(
                operator,
                BinaryOperator::Equal
                    | BinaryOperator::NotEqual
                    | BinaryOperator::Less
                    | BinaryOperator::LessOrEqual
                    | BinaryOperator::Greater
                    | BinaryOperator::GreaterOrEqual
            ) =>
            {
                let (path, value, operator) =
                    match (self.column_path(left), self.column_path(right)) {
                        (Some(path), _)
                            if !path.steps.is_empty() && !self.mentions_column(right) =>
                        {
                            (path, right, *operator)
                        }
                        (_, Some(path))
                            if !path.steps.is_empty() && !self.mentions_column(left) =>
                        {
                            let flipped = match operator {
                                BinaryOperator::Less => BinaryOperator::Greater,
                                BinaryOperator::LessOrEqual => BinaryOperator::GreaterOrEqual,
                                BinaryOperator::Greater => BinaryOperator::Less,
                                BinaryOperator::GreaterOrEqual => BinaryOperator::LessOrEqual,
                                other => *other,
                            };
                            (path, left, flipped)
                        }
                        (Some(first), Some(second))
                            if first.steps.len() == 1 && second.steps.len() == 1 =>
                        {
                            let first = self.direct_column(&first)?;
                            let second = self.direct_column(&second)?;
                            return Some(format!(
                                "{} {} {}",
                                self.qualified(&first),
                                sql_operator(*operator),
                                self.qualified(&second)
                            ));
                        }
                        _ => {
                            self.errors.push(
                                Diagnostic::error(
                                    "the compiler cannot turn this comparison into SQL",
                                    expression.span,
                                )
                                .with_label("compare a column with a value")
                                .with_help("for example `User.age > limit`"),
                            );
                            return None;
                        }
                    };
                let _ = table;
                let language = path.language.clone();
                self.rooted(
                    &path,
                    Some((operator, value)),
                    &mut |rewriter, table, last, parameters| {
                        rewriter.comparison(
                            table,
                            last,
                            language.as_ref(),
                            operator,
                            value,
                            parameters,
                        )
                    },
                    parameters,
                )
            }
            ExpressionKind::Call { callee, arguments }
                if self.column_path(expression).is_none() =>
            {
                let ExpressionKind::Field { object, field } = &callee.kind else {
                    return self.unsupported(expression);
                };
                // `ids.contains(User.id)`: the column is one of the values.
                if field.name == "contains"
                    && !self.mentions_column(object)
                    && arguments.len() == 1
                    && let Some(path) = self
                        .column_path(&arguments[0].value)
                        .filter(|path| !path.steps.is_empty())
                {
                    let mut list = (**object).clone();
                    self.expression(&mut list);
                    return self.rooted(
                        &path,
                        None,
                        &mut |rewriter, table, last, parameters| {
                            rewriter.membership(table, last, &list, parameters)
                        },
                        parameters,
                    );
                }
                // `User.name.lowercase().contains(text)`: the column in
                // lowercase (or uppercase), by the database's `lower`.
                let (column, case) = match &object.kind {
                    ExpressionKind::Call {
                        callee: inner,
                        arguments: none,
                    } if none.is_empty() => match &inner.kind {
                        ExpressionKind::Field { object, field }
                            if field.name == "lowercase" || field.name == "uppercase" =>
                        {
                            let function = if field.name == "lowercase" {
                                "lower"
                            } else {
                                "upper"
                            };
                            (object.as_ref(), Some(function))
                        }
                        _ => (object.as_ref(), None),
                    },
                    _ => (object.as_ref(), None),
                };
                let Some(path) = self
                    .column_path(column)
                    .filter(|path| !path.steps.is_empty())
                else {
                    return self.unsupported(expression);
                };
                let method = field.name.clone();
                let argument = arguments.first().map(|argument| argument.value.clone());
                let language = path.language.clone();
                self.rooted(
                    &path,
                    None,
                    &mut |rewriter, table, last, parameters| {
                        rewriter.method_predicate(
                            table,
                            last,
                            language.as_ref(),
                            case,
                            &method,
                            argument.as_ref(),
                            parameters,
                        )
                    },
                    parameters,
                )
            }
            ExpressionKind::Field { .. }
            | ExpressionKind::Name(_)
            | ExpressionKind::Call { .. }
                if self.column_path(expression).is_some() =>
            {
                let path = self.column_path(expression)?;
                let language = path.language.clone();
                self.rooted(
                    &path,
                    None,
                    &mut |rewriter, table, last, parameters| {
                        let (column, name) =
                            rewriter.column_text(table, last, language.as_ref(), parameters)?;
                        if column.kind != Kind::Bool {
                            rewriter.errors.push(
                                Diagnostic::error(
                                    format!("column `{}` is not a Bool", column.name),
                                    last.span,
                                )
                                .with_label("a condition needs a comparison here"),
                            );
                            return None;
                        }
                        Some(format!("{name} = TRUE"))
                    },
                    parameters,
                )
            }
            _ => self.unsupported(expression),
        }
    }

    fn unsupported(&mut self, expression: &Expression) -> Option<String> {
        self.errors.push(
            Diagnostic::error("the compiler cannot turn this condition into SQL", expression.span)
                .with_label("not a comparison of a column")
                .with_help("compare columns with values (`User.age > 18`), combine with `&&`, `||` and `!`, or use `starts_with`, `ends_with` and `contains` on a String column"),
        );
        None
    }

    /// A column of one table, without references: for comparisons between
    /// columns and for ordering.
    fn direct_column(&mut self, path: &ColumnPath) -> Option<String> {
        let table = self.table_info(path.root);
        let step = &path.steps[0];
        if let Some((column, _)) = table.reference(&step.name) {
            return Some(column.name.clone());
        }
        match table.column(&step.name) {
            Some(column) => Some(column.name.clone()),
            None => {
                self.errors.push(
                    Diagnostic::error(
                        format!("table `{}` has no column `{}`", table.short, step.name),
                        step.span,
                    )
                    .with_label("not a column"),
                );
                None
            }
        }
    }

    fn column_of(&mut self, table: TableId, step: &Identifier) -> Option<&'a schema::TableColumn> {
        let info = self.table_info(table);
        match info.column(&step.name) {
            Some(column) => Some(column),
            None => {
                self.errors.push(
                    Diagnostic::error(
                        format!("table `{}` has no column `{}`", info.short, step.name),
                        step.span,
                    )
                    .with_label("not a column"),
                );
                None
            }
        }
    }

    /// A column as SQL, with the column: its quoted name, or for a
    /// translated column read in a language (`Post.title.in(lang)`), its
    /// value in that language, else in the default one. The language is a
    /// bound value, added to `parameters`.
    fn column_text(
        &mut self,
        table: TableId,
        step: &Identifier,
        language: Option<&Expression>,
        parameters: &mut Vec<Expression>,
    ) -> Option<(&'a schema::TableColumn, String)> {
        let info = self.table_info(table);
        let translated = info
            .translated
            .iter()
            .find(|column| column.name == step.name);
        match (translated, language) {
            (Some(column), Some(language)) => {
                let mut value = language.clone();
                self.expression(&mut value);
                parameters.push(encode(value, Kind::String, false));
                let outer = self.qualifier.clone().unwrap_or_else(|| quote(&info.sql));
                let text = self.translated_text(table, column, &outer, "?");
                Some((column, text))
            }
            (Some(column), None) => {
                self.errors.push(
                    Diagnostic::error(
                        format!("column `{}` is translated: say in which language", column.name),
                        step.span,
                    )
                    .with_label("a value per language")
                    .with_help(format!(
                        "read it in one language, falling back to the default: `{}.{}.in(language)`",
                        info.short, column.name
                    )),
                );
                None
            }
            (None, Some(language)) => {
                let column = self.column_of(table, step)?;
                self.errors.push(
                    Diagnostic::error(
                        format!("column `{}` is not translated", column.name),
                        language.span,
                    )
                    .with_label("`in` picks a language of a `Translated` column"),
                );
                None
            }
            (None, None) => {
                let column = self.column_of(table, step)?;
                Some((column, self.qualified(&column.name)))
            }
        }
    }

    /// The value of the translated `column` of `table`'s row `outer` (a
    /// quoted table name or alias) in `language` (SQL text: `?`, or a
    /// literal), else in the database's default language.
    fn translated_text(
        &self,
        table: TableId,
        column: &schema::TableColumn,
        outer: &str,
        language: &str,
    ) -> String {
        let info = self.table_info(table);
        let schema = &self.schemas()[table.schema];
        let translation = &schema.tables[info.translation.expect("translated columns")].sql;
        let default = schema.languages.first().cloned().unwrap_or_default();
        let value = |language: &str| {
            format!(
                "(SELECT \"t\".{} FROM {} AS \"t\" WHERE \"t\".\"row_id\" = {outer}.\"id\" AND \"t\".\"language\" = {language})",
                quote(&column.name),
                quote(translation)
            )
        };
        format!(
            "COALESCE({}, {})",
            value(language),
            value(&format!("'{default}'"))
        )
    }

    /// Follows the references of a path with subqueries, then builds the
    /// predicate on its last step: `"user_id" IN (SELECT "id" FROM "user"
    /// WHERE "name" = ?)`.
    fn path_predicate(
        &mut self,
        root: &TableId,
        steps: &[Identifier],
        last: &mut LastStep<'_, 'g, 'a>,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        if steps.len() == 1 {
            return last(self, *root, &steps[0], parameters);
        }
        let info = self.table_info(*root);
        // A relation reached through a reference: some related row matches.
        if let Some(side) = self.schemas()[root.schema].side(root.table, &steps[0].name) {
            let target = TableId {
                schema: root.schema,
                table: side.far,
            };
            let outer = self.qualified("id");
            let saved = self.qualifier.take();
            let inner = self.path_predicate(&target, &steps[1..], last, parameters);
            self.qualifier = saved;
            let schema = &self.schemas()[root.schema];
            return Some(format!(
                "{outer} IN (SELECT {} FROM {} WHERE {} IN (SELECT \"id\" FROM {} WHERE {}))",
                quote(&side.near_column),
                quote(&schema.tables[side.link].sql),
                quote(&side.far_column),
                quote(&schema.tables[side.far].sql),
                inner?
            ));
        }
        let Some((column, reference)) = info.reference(&steps[0].name) else {
            self.errors.push(
                Diagnostic::error(
                    format!(
                        "table `{}` has no reference or relation `{}`",
                        info.short, steps[0].name
                    ),
                    steps[0].span,
                )
                .with_label("not a reference to another table"),
            );
            return None;
        };
        let target = TableId {
            schema: root.schema,
            table: reference.table,
        };
        let outer = self.qualified(&column.name);
        let saved = self.qualifier.take();
        let inner = self.path_predicate(&target, &steps[1..], last, parameters);
        self.qualifier = saved;
        let target_sql = quote(&self.table_info(target).sql);
        Some(format!(
            "{outer} IN (SELECT \"id\" FROM {target_sql} WHERE {})",
            inner?
        ))
    }

    /// A column's name in a condition, with the alias of its rows when the
    /// condition joins relations.
    fn qualified(&self, column: &str) -> String {
        match &self.qualifier {
            Some(alias) => format!("{alias}.{}", quote(column)),
            None => quote(column),
        }
    }

    /// Whether a condition reads a relation of its table's rows.
    fn reads_relation(&self, expression: &Expression) -> bool {
        if let Some(path) = self.column_path(expression)
            && let Some(first) = path.steps.first()
        {
            return self.schemas()[path.root.schema]
                .side(path.root.table, &first.name)
                .is_some();
        }
        match &expression.kind {
            ExpressionKind::Binary { left, right, .. } => {
                self.reads_relation(left) || self.reads_relation(right)
            }
            ExpressionKind::Unary { operand, .. } => self.reads_relation(operand),
            ExpressionKind::Call { callee, arguments } => {
                self.reads_relation(callee)
                    || arguments
                        .iter()
                        .any(|argument| self.reads_relation(&argument.value))
            }
            ExpressionKind::Field { object, .. } => self.reads_relation(object),
            _ => false,
        }
    }

    /// A condition's column path from its table's rows: through the joined
    /// relations its path starts with, when the condition joins them.
    /// `whole` is the comparison of a path that is only relations
    /// (`Project.technologies == rust`).
    fn rooted(
        &mut self,
        path: &ColumnPath,
        whole: Option<(BinaryOperator, &Expression)>,
        last: &mut LastStep<'_, 'g, 'a>,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        if self.joins.is_none() {
            return self.path_predicate(&path.root, &path.steps, last, parameters);
        }
        let mut table = path.root;
        let mut alias = "\"j0\"".to_string();
        let mut index = 0;
        while index < path.steps.len() {
            let Some(side) =
                self.schemas()[table.schema].side(table.table, &path.steps[index].name)
            else {
                break;
            };
            let prefix: Vec<String> = path.steps[..=index]
                .iter()
                .map(|step| step.name.clone())
                .collect();
            let joins = self.joins.as_mut().expect("checked above");
            alias = match joins.aliases.iter().find(|(found, _)| *found == prefix) {
                Some((_, found)) => found.clone(),
                None => {
                    let number = joins.aliases.len() + 1;
                    let link = format!("\"k{number}\"");
                    let next = format!("\"j{number}\"");
                    let schema = &self.generator.schemas[table.schema];
                    let _ = write!(
                        joins.text,
                        " LEFT JOIN {} AS {link} ON {link}.{} = {alias}.\"id\" LEFT JOIN {} AS {next} ON {next}.\"id\" = {link}.{}",
                        quote(&schema.tables[side.link].sql),
                        quote(&side.near_column),
                        quote(&schema.tables[side.far].sql),
                        quote(&side.far_column)
                    );
                    joins.aliases.push((prefix, next.clone()));
                    next
                }
            };
            table = TableId {
                schema: table.schema,
                table: side.far,
            };
            index += 1;
        }
        if index == path.steps.len() {
            // The related row itself: compared by its id, or with none (no
            // related row at all).
            let Some((operator, value)) = whole.filter(|(operator, _)| {
                matches!(operator, BinaryOperator::Equal | BinaryOperator::NotEqual)
            }) else {
                let step = path.steps.last().expect("a path has steps");
                self.errors.push(
                    Diagnostic::error(
                        format!("`{}` is a relation", step.name),
                        step.span,
                    )
                    .with_label("compare it with `==` or `!=` to a row or none, or name a column of its rows")
                    .with_help(format!("for example `.{}.name == \"Rust\"`", step.name)),
                );
                return None;
            };
            let id = format!("{alias}.\"id\"");
            if matches!(value.kind, ExpressionKind::None) {
                return Some(if operator == BinaryOperator::Equal {
                    format!("{id} IS NULL")
                } else {
                    format!("{id} IS NOT NULL")
                });
            }
            let mut value = value.clone();
            self.expression(&mut value);
            let span = value.span;
            parameters.push(encode(field(value, "id", span), Kind::Int, false));
            return Some(format!("{id} {} ?", sql_operator(operator)));
        }
        let saved = self.qualifier.replace(alias);
        let result = self.path_predicate(&table, &path.steps[index..], last, parameters);
        self.qualifier = saved;
        result
    }

    fn comparison(
        &mut self,
        table: TableId,
        step: &Identifier,
        language: Option<&Expression>,
        operator: BinaryOperator,
        value: &Expression,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        let info = self.table_info(table);
        let is_none = matches!(value.kind, ExpressionKind::None);
        // A reference compares the rows' ids.
        let (column, kind, value, name) = if let Some((column, _)) = info.reference(&step.name)
            && language.is_none()
        {
            let mut value = value.clone();
            self.expression(&mut value);
            let id = field(value.clone(), "id", value.span);
            (column, Kind::Int, id, self.qualified(&column.name))
        } else {
            let (column, name) = self.column_text(table, step, language, parameters)?;
            let mut value = value.clone();
            self.expression(&mut value);
            (column, column.kind, value, name)
        };
        if is_none {
            return match operator {
                BinaryOperator::Equal => Some(format!("{name} IS NULL")),
                BinaryOperator::NotEqual => Some(format!("{name} IS NOT NULL")),
                _ => {
                    self.errors.push(
                        Diagnostic::error("only `==` and `!=` compare with none", value.span)
                            .with_label("none has no order"),
                    );
                    None
                }
            };
        }
        parameters.push(encode_column(value, &info.class, column, kind, false));
        Some(format!("{name} {} ?", sql_operator(operator)))
    }

    /// `values.contains(User.age)`: the values as one list, which the query
    /// gives one `?` each.
    fn membership(
        &mut self,
        table: TableId,
        step: &Identifier,
        list: &Expression,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        let column = self.column_of(table, step)?;
        if column.enumeration.is_some() {
            self.errors.push(
                Diagnostic::error(
                    "`contains` in a condition is not for enum columns",
                    step.span,
                )
                .with_label("this column holds an enum")
                .with_help("combine comparisons with `||`: `Task.status == Status.Open || Task.status == Status.Done`"),
            );
            return None;
        }
        let name = self.qualified(&column.name);
        let span = list.span;
        let encoder = name_expression(&format!("sql.{}", encoder(column.kind, false)), span);
        let encoded = call(field(list.clone(), "map", span), vec![encoder], span);
        parameters.push(call(
            name_expression("sql.encode_list", span),
            vec![encoded],
            span,
        ));
        Some(format!("COALESCE({name} IN (?), FALSE)"))
    }

    #[allow(clippy::too_many_arguments)]
    fn method_predicate(
        &mut self,
        table: TableId,
        step: &Identifier,
        language: Option<&Expression>,
        case: Option<&str>,
        method: &str,
        argument: Option<&Expression>,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        let (column, name) = self.column_text(table, step, language, parameters)?;
        let name = match case {
            Some(function) => format!("{function}({name})"),
            None => name,
        };
        if column.kind != Kind::String {
            self.errors.push(
                Diagnostic::error(
                    format!("`{method}` in a condition is for String columns"),
                    step.span,
                )
                .with_label(format!("this column holds {}", column.kind.destrier())),
            );
            return None;
        }
        let (prefix, suffix) = match method {
            "starts_with" => ("", "%"),
            "ends_with" => ("%", ""),
            "contains" => ("%", "%"),
            "is_empty" => return Some(format!("{name} = ''")),
            _ => {
                self.errors.push(
                    Diagnostic::error(format!("the compiler cannot turn `{method}` into SQL"), step.span)
                        .with_label("in this condition")
                        .with_help("conditions may use `starts_with`, `ends_with`, `contains` and `is_empty` on String columns"),
                );
                return None;
            }
        };
        let Some(argument) = argument else {
            self.errors.push(
                Diagnostic::error(format!("`{method}` takes a String"), step.span)
                    .with_label("missing"),
            );
            return None;
        };
        let mut value = argument.clone();
        self.expression(&mut value);
        let span = value.span;
        let escaped = call(name_expression("sql.like_text", span), vec![value], span);
        let mut pattern = escaped;
        if !prefix.is_empty() {
            pattern = Expression {
                kind: ExpressionKind::Binary {
                    operator: BinaryOperator::Add,
                    left: Box::new(string_expression(prefix, span)),
                    right: Box::new(pattern),
                },
                span,
            };
        }
        if !suffix.is_empty() {
            pattern = Expression {
                kind: ExpressionKind::Binary {
                    operator: BinaryOperator::Add,
                    left: Box::new(pattern),
                    right: Box::new(string_expression(suffix, span)),
                },
                span,
            };
        }
        parameters.push(encode(pattern, Kind::String, false));
        Some(format!("{name} LIKE ? ESCAPE '\\'"))
    }

    // ----- Ordering and updates ------------------------------------------

    /// `order_by(User.name, User.age.descending())`.
    fn rewrite_order(&mut self, expression: &mut Expression) -> bool {
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return false;
        };
        let ExpressionKind::Field { object, .. } = &callee.kind else {
            return false;
        };
        let receiver = (**object).clone();
        let mut keys = Vec::new();
        let mut root: Option<TableId> = None;
        for argument in arguments {
            let (column, descending) = match &argument.value.kind {
                ExpressionKind::Call { callee, arguments } if arguments.is_empty() => {
                    match &callee.kind {
                        ExpressionKind::Field { object, field }
                            if field.name == "descending" || field.name == "ascending" =>
                        {
                            (object.as_ref(), field.name == "descending")
                        }
                        _ => (&argument.value, false),
                    }
                }
                _ => (&argument.value, false),
            };
            let Some(path) = self
                .column_path(column)
                .filter(|path| !path.steps.is_empty())
            else {
                if keys.is_empty() && root.is_none() {
                    return false;
                }
                self.errors.push(
                    Diagnostic::error("`order_by` takes columns", argument.value.span)
                        .with_label("not a column")
                        .with_help("like `User.name` or `User.age.descending()`"),
                );
                return true;
            };
            if root.is_some_and(|root| root != path.root) {
                self.errors.push(
                    Diagnostic::error("these columns are of different tables", argument.value.span)
                        .with_label("of another table"),
                );
                return true;
            }
            root = Some(path.root);
            // Keys that may be NULL sort it first, as SQLite does, on
            // Postgres too (which puts it last by default).
            let nullable = path.steps.len() > 1 || {
                let info = self.table_info(path.root);
                let step = &path.steps[0].name;
                info.column(step).is_some_and(|column| column.optional)
                    || info
                        .reference(step)
                        .is_some_and(|(column, _)| column.optional)
                    || info
                        .translated
                        .iter()
                        .any(|column| column.name == *step && column.optional)
            };
            let info = self.table_info(path.root);
            let translated = path.language.is_some()
                || info
                    .translated
                    .iter()
                    .any(|column| column.name == path.steps[0].name);
            let outer = quote(&info.sql);
            let mut count = 0;
            let direct = if path.steps.len() == 1 && !translated {
                match self.direct_column(&path) {
                    Some(name) => Some(vec![Piece::Text(quote(&name))]),
                    None => return true,
                }
            } else {
                None
            };
            let Some(mut key) = direct.or_else(|| {
                self.order_through(
                    path.root,
                    &outer,
                    &path.steps,
                    path.language.as_ref(),
                    &mut count,
                )
            }) else {
                return true;
            };
            if !keys.is_empty() {
                keys.push(Piece::Text(", ".to_string()));
            }
            key.push(Piece::Text(
                match (descending, nullable) {
                    (false, false) => "",
                    (true, false) => " DESC",
                    (false, true) => " NULLS FIRST",
                    (true, true) => " DESC NULLS LAST",
                }
                .to_string(),
            ));
            keys.extend(key);
        }
        let Some(table) = root else {
            return false;
        };
        if let Some(receiver_table) = self.table_of(&receiver)
            && receiver_table != table
        {
            self.errors.push(
                Diagnostic::error(
                    "these columns are not of the query's table",
                    expression.span,
                )
                .with_label(format!(
                    "the query is of `{}`",
                    self.table_info(receiver_table).short
                )),
            );
            return true;
        }
        let span = expression.span;
        let receiver = match &receiver.kind {
            ExpressionKind::Name(name) if self.table_named(name).is_some() => {
                name_expression(&self.table_info(table).class, receiver.span)
            }
            _ => receiver,
        };
        // The text, with the languages of translated columns put in when
        // the query runs.
        let schema = &self.schemas()[table.schema];
        let mut text: Option<Expression> = None;
        let mut pending = String::new();
        let join = |text: &mut Option<Expression>, piece: Expression| {
            *text = Some(match text.take() {
                None => piece,
                Some(left) => Expression {
                    kind: ExpressionKind::Binary {
                        operator: BinaryOperator::Add,
                        left: Box::new(left),
                        right: Box::new(piece),
                    },
                    span,
                },
            });
        };
        for piece in keys {
            match piece {
                Piece::Text(piece) => pending.push_str(&piece),
                Piece::Language(mut language) => {
                    self.expression(&mut language);
                    if !pending.is_empty() {
                        join(&mut text, string_expression(&pending, span));
                        pending.clear();
                    }
                    let known = Expression {
                        kind: ExpressionKind::List(
                            schema
                                .languages
                                .iter()
                                .map(|code| string_expression(code, span))
                                .collect(),
                        ),
                        span,
                    };
                    join(
                        &mut text,
                        call(
                            name_expression("sql.language_literal", span),
                            vec![language, known],
                            span,
                        ),
                    );
                }
            }
        }
        if !pending.is_empty() || text.is_none() {
            join(&mut text, string_expression(&pending, span));
        }
        *expression = call(
            field(receiver, "order_by#", span),
            vec![text.expect("joined")],
            span,
        );
        true
    }

    /// A column reached through references, for ordering: one scalar
    /// subquery per reference, `(SELECT "o1"."name" FROM "user" AS "o1"
    /// WHERE "o1"."id" = "order"."user_id")`. A row without the row referred
    /// to (an optional reference left empty) sorts like `NULL`.
    fn order_through(
        &mut self,
        table: TableId,
        outer: &str,
        steps: &[Identifier],
        language: Option<&Expression>,
        count: &mut usize,
    ) -> Option<Vec<Piece>> {
        let info = self.table_info(table);
        if steps.len() == 1 {
            // A translated column in a language: its SQL around the
            // language, which is known when the query runs.
            if info
                .translated
                .iter()
                .any(|column| column.name == steps[0].name)
                || language.is_some()
            {
                let mut ignored = Vec::new();
                let (column, _) = self.column_text(table, &steps[0], language, &mut ignored)?;
                let text = self.translated_text(table, column, outer, "\u{1}");
                let (before, after) = text.split_once('\u{1}').expect("one language");
                return Some(vec![
                    Piece::Text(before.to_string()),
                    Piece::Language(language.expect("checked").clone()),
                    Piece::Text(after.to_string()),
                ]);
            }
            let path = ColumnPath {
                root: table,
                steps: steps.to_vec(),
                language: None,
            };
            return self
                .direct_column(&path)
                .map(|name| vec![Piece::Text(format!("{outer}.{}", quote(&name)))]);
        }
        let Some((column, reference)) = info.reference(&steps[0].name) else {
            self.errors.push(
                Diagnostic::error(
                    format!(
                        "table `{}` has no reference `{}`",
                        info.short, steps[0].name
                    ),
                    steps[0].span,
                )
                .with_label("not a reference to another table"),
            );
            return None;
        };
        let target = TableId {
            schema: table.schema,
            table: reference.table,
        };
        *count += 1;
        let alias = quote(&format!("o{count}"));
        let link = format!("{outer}.{}", quote(&column.name));
        let target_sql = quote(&self.table_info(target).sql);
        let mut inner = self.order_through(target, &alias, &steps[1..], language, count)?;
        inner.insert(0, Piece::Text("(SELECT ".to_string()));
        inner.push(Piece::Text(format!(
            " FROM {target_sql} AS {alias} WHERE {alias}.\"id\" = {link})"
        )));
        Some(inner)
    }

    /// `query.update(name = "Ann", active = false)`.
    fn rewrite_update(&mut self, expression: &mut Expression) -> bool {
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return false;
        };
        let ExpressionKind::Field { object, .. } = &callee.kind else {
            return false;
        };
        let receiver = (**object).clone();
        if arguments.is_empty() || arguments.iter().any(|argument| argument.name.is_none()) {
            return false;
        }
        let names: Vec<String> = arguments
            .iter()
            .map(|argument| argument.name.as_ref().expect("named").name.clone())
            .collect();
        let fits = |table: &schema::Table| {
            names.iter().all(|name| {
                name != "id"
                    && (table.column(name).is_some()
                        || table.reference(name).is_some()
                        || table.translated.iter().any(|column| column.name == *name))
            })
        };
        let table = match self.table_of(&receiver) {
            Some(table) => table,
            None => {
                let mut matching = Vec::new();
                for (schema_index, schema) in self.schemas().iter().enumerate() {
                    for (table_index, table) in schema.tables.iter().enumerate() {
                        if fits(table) {
                            matching.push(TableId {
                                schema: schema_index,
                                table: table_index,
                            });
                        }
                    }
                }
                match matching.as_slice() {
                    [table] => *table,
                    _ => return false,
                }
            }
        };
        let info = self.table_info(table);
        let mut assignments = Vec::new();
        let mut values = Vec::new();
        for argument in arguments.clone() {
            let name = argument.name.expect("named");
            let mut value = argument.value;
            if !self.mentions_column(&value) {
                self.expression(&mut value);
            }
            let (column, kind, value) = if let Some((column, _)) = info.reference(&name.name) {
                let span = value.span;
                let id = if column.optional {
                    // A row or none: its id or none.
                    Expression {
                        kind: ExpressionKind::Choose {
                            subject: Box::new(value.clone()),
                            test: ValueTest::Absence,
                            test_span: span,
                            when_present: Box::new(field(value, "id", span)),
                            when_absent: Box::new(Expression {
                                kind: ExpressionKind::None,
                                span,
                            }),
                        },
                        span,
                    }
                } else {
                    field(value, "id", span)
                };
                (column, Kind::Int, id)
            } else if let Some(column) = info.column(&name.name).filter(|_| name.name != "id") {
                (column, column.kind, value)
            } else if info
                .translated
                .iter()
                .any(|column| column.name == name.name)
            {
                self.errors.push(
                    Diagnostic::error(
                        format!("column `{}` is translated: `update` cannot set it", name.name),
                        name.span,
                    )
                    .with_label("a value per language")
                    .with_help("set one language of a row with `row.translate(\"fr\", title = ...)`, or every language with `row.with(...).save()`"),
                );
                return true;
            } else {
                self.errors.push(
                    Diagnostic::error(
                        format!("table `{}` has no column `{}`", info.short, name.name),
                        name.span,
                    )
                    .with_label("not a column it can update"),
                );
                return true;
            };
            if self.mentions_column(&value) {
                // `copies = Book.copies - 1`: computed by the database from
                // the row's own columns.
                let mut parameters = Vec::new();
                let Some(sql) = self.update_value(&value, table, kind, &mut parameters) else {
                    return true;
                };
                assignments.push(format!("{} = {sql}", quote(&column.name)));
                values.extend(parameters);
                continue;
            }
            assignments.push(format!("{} = ?", quote(&column.name)));
            values.push(encode_column(
                value,
                &info.class,
                column,
                kind,
                column.optional,
            ));
        }
        let span = expression.span;
        let receiver = match &receiver.kind {
            ExpressionKind::Name(name) if self.table_named(name).is_some() => call(
                field(name_expression(&info.class, receiver.span), "query#", span),
                Vec::new(),
                span,
            ),
            _ => receiver,
        };
        *expression = call(
            field(receiver, "update#", span),
            vec![
                string_expression(&assignments.join(", "), span),
                Expression {
                    kind: ExpressionKind::List(values),
                    span,
                },
            ],
            span,
        );
        true
    }
}

impl Rewriter<'_, '_> {
    /// An `update` value computed from the row's columns, as SQL of the
    /// column's kind: `Book.copies - 1` is `("copies" - ?)`. Columns are the
    /// table's own, required ones; values of the program become parameters.
    fn update_value(
        &mut self,
        expression: &Expression,
        table: TableId,
        kind: Kind,
        parameters: &mut Vec<Expression>,
    ) -> Option<String> {
        if !self.mentions_column(expression) {
            let mut value = expression.clone();
            self.expression(&mut value);
            parameters.push(encode(value, kind, false));
            return Some("?".to_string());
        }
        let error = |message: String, label: &str, span: Span| {
            Diagnostic::error(message, span).with_label(label.to_string())
        };
        if let Some(path) = self.column_path(expression) {
            if path.root != table || path.steps.len() != 1 {
                self.errors.push(error(
                    "an update can use only the row's own columns".to_string(),
                    "not a column of the table updated",
                    expression.span,
                ));
                return None;
            }
            let info = self.table_info(table);
            let step = &path.steps[0];
            let Some(column) = info.column(&step.name) else {
                let message = if info.reference(&step.name).is_some() {
                    format!(
                        "`{}` is a reference; an update can compute only from columns",
                        step.name
                    )
                } else {
                    format!("table `{}` has no column `{}`", info.short, step.name)
                };
                self.errors.push(error(message, "not a column", step.span));
                return None;
            };
            if column.optional {
                self.errors.push(
                    error(
                        format!("column `{}` may be none", column.name),
                        "optional",
                        expression.span,
                    )
                    .with_help("an update can compute only from required columns"),
                );
                return None;
            }
            if column.kind != kind {
                self.errors.push(error(
                    format!(
                        "column `{}` holds {}, but {} is needed here",
                        column.name,
                        column.kind.destrier(),
                        kind.destrier()
                    ),
                    "of another type",
                    expression.span,
                ));
                return None;
            }
            return Some(quote(&column.name));
        }
        match &expression.kind {
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let symbol = match (operator, kind) {
                    (BinaryOperator::Add, Kind::String) => "||",
                    (BinaryOperator::Add, Kind::Int | Kind::Float) => "+",
                    (BinaryOperator::Subtract, Kind::Int | Kind::Float) => "-",
                    (BinaryOperator::Multiply, Kind::Int | Kind::Float) => "*",
                    (BinaryOperator::Divide, Kind::Float) => "/",
                    _ => {
                        self.errors.push(
                            error(
                                format!(
                                    "the compiler cannot turn `{}` on {} into SQL",
                                    operator.symbol(),
                                    kind.destrier()
                                ),
                                "in this update",
                                expression.span,
                            )
                            .with_help("an update may use `+`, `-` and `*` on numbers, `/` on Floats and `+` on Strings; compute anything else in the program"),
                        );
                        return None;
                    }
                };
                let left = self.update_value(left, table, kind, parameters)?;
                let right = self.update_value(right, table, kind, parameters)?;
                Some(format!("({left} {symbol} {right})"))
            }
            ExpressionKind::Unary {
                operator: UnaryOperator::Negate,
                operand,
            } if matches!(kind, Kind::Int | Kind::Float) => {
                let operand = self.update_value(operand, table, kind, parameters)?;
                Some(format!("(-{operand})"))
            }
            _ => {
                self.errors.push(
                    error(
                        "the compiler cannot turn this value into SQL".to_string(),
                        "uses a column",
                        expression.span,
                    )
                    .with_help("an update may compute from columns with `+`, `-`, `*` and `/`, like `copies = Book.copies - 1`"),
                );
                None
            }
        }
    }
}

fn sql_operator(operator: BinaryOperator) -> &'static str {
    match operator {
        BinaryOperator::Equal => "=",
        BinaryOperator::NotEqual => "<>",
        BinaryOperator::Less => "<",
        BinaryOperator::LessOrEqual => "<=",
        BinaryOperator::Greater => ">",
        BinaryOperator::GreaterOrEqual => ">=",
        _ => "=",
    }
}

// ----- One database per atomic block ---------------------------------------------

/// Whether the program declares a database: the checks below are needed.
pub fn uses_databases(checked: &crate::checker::Checked) -> bool {
    checked
        .types
        .classes
        .iter()
        .any(|class| class.name == "sql.SqlError")
}

/// An `atomic` block is one transaction, so it may use only one database:
/// the error for each block that uses more.
pub fn atomic_problems(graph: &crate::graph::ProgramGraph) -> Vec<Diagnostic> {
    let mut problems = Vec::new();
    for function in &graph.functions {
        atomic_in_block(&function.body, &mut problems);
    }
    problems
}

fn atomic_in_block(block: &crate::graph::BlockGraph, problems: &mut Vec<Diagnostic>) {
    for node in &block.nodes {
        for (label, child) in &node.children {
            if matches!(label, crate::graph::Label::Atomic) {
                let mut databases: Vec<&str> = Vec::new();
                for inner in &child.nodes {
                    for target in &inner.effects {
                        if let crate::graph::Target::Table(database, _, _) = target
                            && !databases.contains(&database.as_str())
                        {
                            databases.push(database);
                        }
                    }
                }
                if databases.len() > 1 {
                    let names: Vec<String> = databases
                        .iter()
                        .map(|name| format!("`{}`", name.rsplit('.').next().unwrap_or(name)))
                        .collect();
                    problems.push(
                        Diagnostic::error(
                            "an `atomic` block can use only one database",
                            child.span,
                        )
                        .with_label(format!("uses {}", names.join(" and ")))
                        .with_help(
                            "each database commits on its own, so no block can make two of them change together; use one `atomic` block per database",
                        ),
                    );
                }
            }
            atomic_in_block(child, problems);
        }
    }
}
