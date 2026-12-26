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
//!   name columns become calls taking the condition as SQL text (each
//!   backend's) with bound values.
//!
//! Statements are built as database-neutral values ([`query`]) that each
//! backend writes as its own text when the program is compiled: only the
//! database's backend for `sqlite(...)` or `postgres(...)`, each of them for
//! `connect(URL)`, picked by the driver when the program runs.
//!
//! Every statement goes to the runtime through the private `sql.sql_run`,
//! with the tables it may reach written out as a literal, which the effect
//! analysis reads (see [`crate::graph::Target::Table`]). Generated names
//! contain `#`, which no name in a source file can.

pub mod analyze;
pub mod backend;
mod bulk;
pub mod fetch;
pub mod indexes;
pub mod make;
pub mod migrate;
pub mod query;
pub mod schema;

use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use analyze::{Column, Kind, Operation};
use backend::{BACKENDS, Backend};
use query::{
    Arithmetic, Assignments, Comparison, Condition, Conflict, Join, OrderKey, Rows, Select, Source,
    Total, Value,
};
use schema::Schema;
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

/// The tables of the statement opening a database when the program starts
/// (`open#`): the runtime opens it in the background and gives no rows at
/// once, so nothing waits for it.
pub const OPEN: &str = "#open";

/// The private `sql` functions keeping what the rows one query read share
/// (`runtime/sql.c`, "Rows read together"): each row's batch.
pub const BATCH_FUNCTIONS: [&str; 7] = [
    "sql_batch_of",
    "sql_column_of",
    "sql_batch_new",
    "sql_batch_get",
    "sql_batch_claim",
    "sql_batch_put",
    "sql_batch_drop",
];

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<sql>";

/// Where the calls written for queries read for several rows at once are
/// shown to come from.
pub const SITES_FILE: &str = "<sql batches>";

/// Model calls whose names a column may not take.
const MODEL_NAMES: [&str; 15] = [
    "filter", "exclude", "order_by", "limit", "skip", "all", "first", "count", "exists", "get",
    "create", "save", "delete", "update", "query",
];

/// The creation of a migrated schema without the admin's own tables (its
/// accounts, its history), when it has them.
fn without_accounts(state: &Database) -> Option<String> {
    let own = [crate::web::admin::ACCOUNTS, crate::web::admin::CHANGES];
    let mut state = state.clone();
    let before = state.members.len();
    state.members.retain(
        |member| !matches!(member, DatabaseMember::Table(table) if own.contains(&table.name.name.as_str())),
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
                | Item::Foreign(_)
                | Item::Annotated(_)
                | Item::App(_)
                | Item::Store(_)
                | Item::Redis(_) => return true,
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
                    "Int" | "Float" | "String" | "Bool" | "Date" | "time.Date" | "Instant" | "time.Instant" | "Uuid" | "uuid.Uuid" | "Decimal" | "decimal.Decimal"
                        | "Translated" | "sql.Translated" | "Vector" | "sql.Vector"
                )
                    || database.members.iter().any(|other| {
                        matches!(other, DatabaseMember::Table(other) if other.name.name == name.name)
                    })
                    || (arguments.is_empty() && enums.contains(&name.name.as_str()));
                if !known {
                    errors.push(
                        Diagnostic::error(
                            "a column holds an Int, Float, String, Bool, Date, Instant, Uuid, Decimal, Vector or enum, or refers to a table",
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
    // admin's own tables when it already has the others (made by a program
    // without the admin): the runtime makes these statements, its
    // sections `sections::added` (each backend's, as in `BACKENDS`), when the database differs.
    for (index, schema) in schemas.iter().enumerate() {
        if histories[index].is_some() {
            continue;
        }
        let own: Vec<usize> = (0..schema.tables.len())
            .filter(|&table| program.admin_accounts.contains(&schema.tables[table].class))
            .collect();
        if own.is_empty() {
            continue;
        }
        while creations[index].split('\x1e').count() < schema::sections::added(0) {
            creations[index].push('\x1e');
        }
        for backend in BACKENDS {
            creations[index].push('\x1e');
            // The database may have the accounts and not the history yet.
            let made: Vec<String> = own
                .iter()
                .map(|&table| {
                    backend.create_table(schema, table).replacen(
                        "CREATE TABLE ",
                        "CREATE TABLE IF NOT EXISTS ",
                        1,
                    )
                })
                .collect();
            creations[index].push_str(made.join(";\n").trim_matches([';', '\n']));
        }
    }

    // A data block's database is written for the real one's backends.
    let backends = keys
        .iter()
        .enumerate()
        .map(|(index, key)| {
            let real = schemas.iter().find(|schema| schema.name == *key);
            backends_of(&real.unwrap_or(&schemas[index]).location)
        })
        .collect();
    let backends: Vec<Vec<&'static dyn Backend>> = backends;
    for schema in &schemas {
        if let Some((title, span)) = removed_address(&schema.location) {
            errors.push(
                Diagnostic::error(format!("Destrier no longer runs on {title}"), span)
                    .with_label(format!("a {title} address"))
                    .with_help(backend::INSTEAD),
            );
        }
    }
    for (index, schema) in schemas.iter().enumerate() {
        if let [only] = backends[index][..]
            && !only.runs_sql()
            && let Some(reason) = backend::unsupported(schema, only.title())
        {
            errors.push(
                Diagnostic::error(reason, schema.span)
                    .with_label(format!("this database is on {}", only.title())),
            );
        }
    }
    if !errors.is_empty() {
        return errors;
    }
    let mut generator = Generator {
        schemas: &schemas,
        keys,
        historical,
        histories,
        source: String::new(),
        names: HashMap::default(),
        patches: Vec::new(),
        count: 0,
        raw: Vec::new(),
        top_level: Vec::new(),
        backends,
        uses: vec![indexes::Uses::default(); schemas.len()],
        sites: 0,
        batched: HashSet::default(),
        totalled: HashSet::default(),
        bulk: bulk::mark(program, &schemas),
        site_positions: sources.end() + 1,
    };

    // The calls first: raw statements add functions to their database.
    let own_get = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Class(class) if class.methods.iter().any(is_plain_get) => {
                Some(class.name.name.clone())
            }
            _ => None,
        })
        .collect();
    let mut rewriter = Rewriter {
        generator: &mut generator,
        scopes: Vec::new(),
        functions: HashMap::default(),
        errors: Vec::new(),
        qualifier: None,
        joins: None,
        chains: HashMap::default(),
        function_chains: HashMap::default(),
        own_get,
        items: Vec::new(),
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
    // Statements `dst migrate` does not run still make indexes.
    for mut item in std::mem::take(&mut program.set_aside) {
        rewriter.item(&mut item);
    }
    add_only(program, rewriter.generator);
    // A function's query counts through its calls, narrowed or sorted by
    // their callers; that of a function the program does not call counts
    // as it is.
    let called: crate::stable::HashSet<String> = rewriter
        .chains
        .values()
        .chain(rewriter.function_chains.values())
        .filter_map(|chain| chain.from.clone())
        .collect();
    let mut chains: Vec<Chain> = rewriter.chains.drain().map(|(_, chain)| chain).collect();
    chains.extend(
        rewriter
            .function_chains
            .iter()
            .filter(|(name, _)| !called.contains(*name))
            .map(|(_, chain)| chain.clone()),
    );
    let mut chains: Vec<Chain> = chains
        .into_iter()
        .map(|chain| chain.resolved(&rewriter.function_chains))
        .collect();
    chains.sort_by_key(|chain| (chain.table.schema, chain.table.table));
    for chain in chains {
        let schema = chain.table.schema;
        if !rewriter.generator.historical[schema] {
            rewriter.generator.uses[schema].query(
                &schemas[schema],
                chain.table.table,
                chain.condition.as_ref(),
                &chain.order,
            );
        }
    }
    let mut errors = rewriter.errors;
    if !errors.is_empty() {
        return errors;
    }
    for (index, schema) in schemas.iter().enumerate() {
        creations[index] = generator.database(index, &creations[index]);
        for table in 0..schema.tables.len() {
            generator.table(index, table);
        }
    }
    // The schema's text, once every statement is written: with the indexes
    // the program's queries need.
    for (index, creation) in creations.iter_mut().enumerate() {
        if !generator.historical[index] {
            let derived = indexes::derive(&schemas[index], &generator.uses[index]);
            add_indexes(creation, &schemas[index], &derived);
        }
        add_vector_indexes(creation, &schemas[index]);
        generator.source = generator
            .source
            .replace(&schema_marker(index), &literal(creation));
    }

    let top_level = std::mem::take(&mut generator.top_level);
    for statement in top_level {
        let _ = writeln!(generator.source, "{statement}\n");
    }
    generator.module_names();
    if generator.sites > 0 {
        sources.files.push(
            SourceFile::new(SITES_FILE, " ".repeat(generator.sites * 2 + 1))
                .at(generator.site_positions),
        );
    }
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
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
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

/// Where the generated code has the text of a database's schema, which
/// is known once every statement is written.
fn schema_marker(index: usize) -> String {
    format!("\u{4}schema{index}\u{4}")
}

/// Adds the sections of the derived indexes to a schema's text: each
/// backend's statements, their names, then each backend's query listing
/// those the database has (see [`schema::sections`]).
fn add_indexes(creation: &mut String, schema: &Schema, derived: &[indexes::Index]) {
    if derived.is_empty() {
        return;
    }
    while creation.split('\x1e').count() < schema::sections::indexes(0) {
        creation.push('\x1e');
    }
    for backend in BACKENDS {
        let statements: Vec<String> = derived
            .iter()
            .map(|index| backend.create_index(schema, index))
            .collect();
        creation.push('\x1e');
        creation.push_str(&statements.join("\x1f"));
    }
    let names: Vec<&str> = derived.iter().map(|index| index.name.as_str()).collect();
    creation.push('\x1e');
    creation.push_str(&names.join("\x1f"));
    let tables: Vec<String> = schema
        .tables
        .iter()
        .map(|table| table.sql.clone())
        .collect();
    for backend in BACKENDS {
        creation.push('\x1e');
        creation.push_str(&backend.indexes_query(&tables));
    }
}

/// Adds the section naming the vector columns with an index (`(index)`),
/// a line `table column distance` each: on SQLite and Redis the
/// running program keeps their index itself (runtime/vectors.c).
fn add_vector_indexes(creation: &mut String, schema: &Schema) {
    let mut lines = Vec::new();
    for table in &schema.tables {
        for column in &table.columns {
            if let Some(distance) = column.vector_index {
                let word = match distance {
                    query::Distance::Cosine => "cosine",
                    query::Distance::L2 => "l2",
                    query::Distance::InnerProduct => "inner_product",
                };
                lines.push(format!("{} {} {word}", table.sql, column.name));
            }
        }
    }
    if lines.is_empty() {
        return;
    }
    while creation.split('\x1e').count() < schema::sections::vectors() {
        creation.push('\x1e');
    }
    creation.push('\x1e');
    creation.push_str(&lines.join("\n"));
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
    /// How the program and the generated code read each database's
    /// tables, which its derived indexes serve.
    uses: Vec<indexes::Uses>,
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
    /// The backends each database's statements are written for: the one
    /// its location names (`sqlite(...)`, `postgres(...)`), else every one,
    /// picked from by the driver when the program runs.
    backends: Vec<Vec<&'static dyn Backend>>,
    /// The queries comparing a column with a row's value found so far: each
    /// has a slot of its own in the rows' batches.
    sites: usize,
    /// The tables (database, table) some query reads for many rows at once
    /// (`filter_batched#`): only those get the methods doing it.
    batched: HashSet<(usize, usize)>,
    /// The tables with a query giving a total (`sum`, `average`...) or the
    /// different values of a column: only those get the methods for it.
    totalled: HashSet<(usize, usize)>,
    /// The tables some loop only adds rows to: they get the functions adding
    /// many at once.
    bulk: HashSet<(usize, usize)>,
    /// Where the made-up positions of the calls written for those queries
    /// start: a file of their own, so that each call has a span of its own.
    site_positions: usize,
}

/// The backends a database at `location` may be.
fn backends_of(location: &Expression) -> Vec<&'static dyn Backend> {
    if crate::redis::on_redis(location) {
        return vec![&backend::Redis];
    }
    if let ExpressionKind::Call { callee, .. } = &location.kind
        && let ExpressionKind::Name(name) = &callee.kind
        && let Some(driver) = name.strip_prefix("sql.")
        && let Some(backend) = backend::backend(driver)
    {
        return vec![backend];
    }
    BACKENDS.to_vec()
}

/// The address written in a `connect(...)` that is of a database Destrier no
/// longer runs on, with that database's name. One the program is given when
/// it runs fails there, saying the same (`unknown_address`, runtime/sql.c).
fn removed_address(location: &Expression) -> Option<(&'static str, Span)> {
    match &location.kind {
        ExpressionKind::Call { callee, arguments } if matches!(&callee.kind, ExpressionKind::Name(name) if name == "sql.connect") => {
            arguments
                .iter()
                .find_map(|argument| removed_address(&argument.value))
        }
        ExpressionKind::Binary {
            operator: BinaryOperator::Default,
            left,
            right,
        } => removed_address(left).or_else(|| removed_address(right)),
        ExpressionKind::String(parts) => match parts.first() {
            Some(StringPart::Text(text)) => {
                let (scheme, _) = text.split_once("://")?;
                Some((backend::removed(scheme)?, location.span))
            }
            _ => None,
        },
        _ => None,
    }
}

/// The function giving a database's location the first time, and the same
/// one after.
pub const KEPT_LOCATION: &str = "kept_location#";

/// Whether a database's location is the same all along the program's run:
/// made of literals, the environment and this module's functions only.
fn stays(location: &Expression) -> bool {
    match &location.kind {
        ExpressionKind::Integer(_) | ExpressionKind::Bool(_) | ExpressionKind::None => true,
        ExpressionKind::String(parts) => parts.iter().all(|part| match part {
            StringPart::Text(_) => true,
            StringPart::Interpolation(value) => stays(value),
        }),
        ExpressionKind::Binary {
            operator: BinaryOperator::Default | BinaryOperator::Add,
            left,
            right,
        } => stays(left) && stays(right),
        ExpressionKind::Call { callee, arguments } => {
            matches!(&callee.kind, ExpressionKind::Name(name) if matches!(
                name.as_str(),
                "sql.sqlite" | "sql.postgres" | "sql.connect" | "redis.redis" | "environment"
                    | "system.environment"
            )) && arguments.iter().all(|argument| stays(&argument.value))
        }
        _ => false,
    }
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

/// `sql.encode_int(value)`, as text: a vector with its size, which it
/// is checked against.
fn encode_text(sql: &str, kind: Kind, optional: bool, value: &str) -> String {
    match kind {
        Kind::Vector(size) | Kind::Decimal(size) => {
            format!("{sql}.{}_sized({value}, {size})", encoder(kind, optional))
        }
        _ => format!("{sql}.{}({value})", encoder(kind, optional)),
    }
}

fn encoder(kind: Kind, optional: bool) -> String {
    let base = match kind {
        Kind::Int => "int",
        Kind::Float => "float",
        Kind::String => "string",
        Kind::Bool => "bool",
        Kind::Date => "date",
        Kind::Instant => "instant",
        Kind::Uuid => "uuid",
        Kind::Vector(_) => "vector",
        Kind::Decimal(_) => "decimal",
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
        Kind::Uuid => "uuid",
        Kind::Vector(_) => "vector",
        Kind::Decimal(_) => "decimal",
    };
    if optional {
        format!("optional_{base}")
    } else {
        base.to_string()
    }
}

/// The call reading a cell of that kind: `decimal(row, 3, 2)`.
fn reading(kind: Kind, optional: bool, row: &str, column: usize) -> String {
    let name = reader(kind, optional);
    match kind {
        Kind::Decimal(places) => format!("{name}({row}, {column}, {places})"),
        _ => format!("{name}({row}, {column})"),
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
            Kind::Uuid => self.name("uuid.Uuid"),
            Kind::Decimal(_) => self.name("decimal.Decimal"),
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

    /// Destrier text giving `statement` as `schema`'s database's text: each
    /// splice is the Destrier text (giving a String) of the same number in
    /// `splices`. When its backends write it differently, the one of the
    /// database's driver is picked when the program runs.
    fn statement(
        &mut self,
        schema: usize,
        statement: &query::Statement,
        splices: &[&str],
    ) -> String {
        if !self.historical[schema] {
            self.uses[schema].statement(&self.schemas[schema], statement);
        }
        let texts: Vec<String> = self.backends[schema]
            .iter()
            .map(|backend| backend.statement(statement))
            .collect();
        self.pick(schema, &texts, splices)
    }

    /// Destrier text giving `condition` as `schema`'s database's text, as
    /// [`Generator::statement`] does.
    fn statement_condition(
        &mut self,
        schema: usize,
        condition: &Condition,
        splices: &[&str],
    ) -> String {
        if !self.historical[schema] {
            self.uses[schema].condition_alone(&self.schemas[schema], None, condition);
        }
        let texts: Vec<String> = self.backends[schema]
            .iter()
            .map(|backend| backend.condition(condition))
            .collect();
        self.pick(schema, &texts, splices)
    }

    /// Destrier text giving the one of `texts` (one per backend) of the
    /// database's driver, with the splices put in.
    fn pick(&mut self, schema: usize, texts: &[String], splices: &[&str]) -> String {
        let spliced = |text: &str| {
            let (pieces, numbers) = query::split_splices(text);
            let mut parts = Vec::new();
            for (index, piece) in pieces.iter().enumerate() {
                if !piece.is_empty() || (index == 0 && numbers.is_empty()) {
                    parts.push(literal(piece));
                }
                if let Some(number) = numbers.get(index) {
                    parts.push(format!("({})", splices[*number]));
                }
            }
            parts.join(" + ")
        };
        if texts.iter().all(|text| *text == texts[0]) {
            return spliced(&texts[0]);
        }
        let database = self.name(&self.schemas[schema].name.clone());
        let backends = self.backends[schema].clone();
        let mut out = spliced(texts.last().expect("a backend"));
        for (backend, text) in backends.iter().zip(texts).rev().skip(1) {
            out = format!(
                "(if {database}.driver#() == {} {{ {} }} else {{ {out} }})",
                literal(backend.driver()),
                spliced(text)
            );
        }
        out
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
            if file
                .statements
                .iter()
                .any(|statements| !statements.is_empty())
            {
                // Each backend's statements, in the order of `BACKENDS`.
                let texts: Vec<String> = file
                    .statements
                    .iter()
                    .map(|statements| statements.join("\x1f"))
                    .collect();
                let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
                let ddl = self.run(index, MIGRATE, &literal("ddl"), &list(&texts));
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

    /// Writes the database's class; gives its schema's text as the
    /// class holds it (where [`schema_marker`] is), once indexes are added.
    fn database(&mut self, index: usize, creation: &str) -> String {
        // Raw SQL leaves Redis out of a database any backend may hold.
        let raw = self.raw.iter().any(|statement| statement.schema == index);
        let owned;
        let mut creation = creation;
        if raw {
            let mut sections: Vec<String> = creation.split('\x1e').map(str::to_string).collect();
            for backend in &self.backends[index] {
                let position = BACKENDS
                    .iter()
                    .position(|each| each.driver() == backend.driver())
                    .unwrap_or_default();
                if !backend.runs_sql() && position < sections.len() {
                    sections[position] = backend::excluded(&format!(
                        "the database {} runs raw SQL, which {} has not got",
                        self.schemas[index].short,
                        backend.title()
                    ));
                }
            }
            owned = sections.join("\x1e");
            creation = &owned;
        }
        let schema = &self.schemas[index];
        let indexed = schema.tables.iter().any(|table| {
            table
                .columns
                .iter()
                .any(|column| column.vector_index.is_some())
        });
        let class = self.name(&schema.name);
        let sql = self.sql();
        // A database on Redis: `run` sends any command (its keys' classes
        // hold the rest).
        let redis_run = if crate::redis::on_redis(&schema.location) {
            let keys = self.name(&format!("{}#keys", schema.name));
            let reply = self.name("redis.Reply");
            let error = self.name("redis.RedisError");
            format!(
                "    fun run(words: List<String>) -> {reply} ! {error} {{\n        {keys}.run(words)!\n    }}\n\n"
            )
        } else {
            String::new()
        };
        let location = if self.historical[index] {
            format!("{sql}.sqlite(\"\")")
        } else {
            self.patch(&schema.location.clone())
        };
        // A location that cannot change while the program runs is worked out
        // once (`kept_location`, codegen/mod.rs): each statement asks for it.
        let mut kept = String::new();
        let location = if stays(&schema.location) && !self.historical[index] {
            kept = format!(
                "    fun {KEPT_LOCATION}() -> {sql}.Location {{\n        {location}\n    }}\n\n"
            );
            format!("{class}.{KEPT_LOCATION}()")
        } else {
            location
        };
        let _ = writeln!(
            self.source,
            "class {class} {{\n{redis_run}{kept}    fun location() -> {sql}.Location {{\n        {location}\n    }}\n\n    fun schema#() -> String {{\n        {}\n    }}\n",
            schema_marker(index)
        );
        // The driver its statements are picked by: the real database's for
        // the one a migration's `data` block sees.
        let real = if self.historical[index] {
            self.name(&self.keys[index].clone())
        } else {
            class.clone()
        };
        let _ = writeln!(
            self.source,
            "    fun driver#() -> String {{\n        {real}.location().driver\n    }}\n"
        );
        if self.histories[index]
            .as_ref()
            .is_some_and(|history| history.run)
        {
            let migrator = self.migrator(index);
            self.source.push_str(&migrator);
            self.top_level.push(format!("{class}.migrate#()!"));
        }
        // A database with an indexed vector column is opened when the
        // program starts (after its migrations), so that the vector indexes
        // the program keeps are built before the first search needs them.
        if indexed && !self.historical[index] {
            let open = self.run(index, OPEN, &literal(""), "[]");
            let _ = writeln!(
                self.source,
                "    fun open#() -> Unit ! {sql}.SqlError {{\n        {open}!\n    }}\n"
            );
            self.top_level.push(format!("{class}.open#()!"));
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
                list.push(encode_text(
                    &sql,
                    *kind,
                    *optional,
                    &format!("value{}", position + 1),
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
        creation.to_string()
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
                "rows.{}!",
                reading(column.kind, column.optional, "row", index)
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

    /// Destrier text giving the statement that writes one language of a
    /// row's translated columns, `$1` the row's id, `$2` the language, then
    /// the columns: those given as `NULL` keep their value.
    fn upsert(&mut self, schema_index: usize, table_index: usize) -> String {
        let schema = &self.schemas[schema_index];
        let table = &schema.tables[table_index];
        let translation = schema.tables[table.translation.expect("translated")]
            .sql
            .clone();
        let names: Vec<String> = table
            .translated
            .iter()
            .map(|column| column.name.clone())
            .collect();
        let keep = names
            .iter()
            .map(|name| {
                let value = Value::Coalesce(vec![
                    Value::Excluded(name.clone()),
                    query::column(Some(&translation), name),
                ]);
                (name.clone(), value)
            })
            .collect();
        let key = vec!["row_id".to_string(), "language".to_string()];
        let statement = query::Statement::Insert {
            table: translation,
            columns: key.iter().chain(&names).cloned().collect(),
            rows: Rows::Values((1..=names.len() + 2).map(Value::Numbered).collect()),
            conflict: Some(Conflict::Update { key, set: keep }),
            returning: Vec::new(),
        };
        self.statement(schema_index, &statement, &[])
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
        let mut selected = vec![
            query::column(None, "row_id"),
            query::column(None, "language"),
        ];
        selected.extend(
            table
                .translated
                .iter()
                .map(|column| query::column(None, &column.name)),
        );
        let of_rows = Condition::In {
            value: query::column(None, "row_id"),
            values: vec![Value::Splice(0)],
            negated: false,
        };
        let rows = Select::new(selected, Source::table(&translation.sql));
        let reads = schema.reach(&[(translation.sql.clone(), Operation::Read)]);
        let splices = [
            &format!("{sql}.parameter_list(ids.length())") as &str,
            &format!("{sql}.number_place(ids.length() + 1)"),
            &format!("{sql}.number_place(ids.length() + 2)"),
        ];
        let in_languages = self.statement(
            schema_index,
            &query::Statement::Select(rows.clone().filter(of_rows.clone().and(Condition::In {
                value: query::column(None, "language"),
                values: vec![Value::Splice(1), Value::Splice(2)],
                negated: false,
            }))),
            &splices,
        );
        let every_language = self.statement(
            schema_index,
            &query::Statement::Select(rows.filter(of_rows)),
            &splices,
        );
        let statement = format!("(language ? {in_languages} : {every_language})");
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
                "        value{position} = rows.{}!\n        row{} = value{position} ? row{position}.with({name} = row{position}.{name}.with_language(language, value{position})) : row{position}",
                reading(column.kind, true, "index", position + 2),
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
            encoded.push(encode_text(
                &sql,
                column.kind,
                true,
                &format!("values_{}.get(language)", column.name),
            ));
        }
        let upsert = self.upsert(schema_index, table_index);
        let call = self.run(
            schema_index,
            &self.translation_writes(schema_index, table_index),
            &upsert,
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
        let columns: Vec<Value> = table
            .columns
            .iter()
            .map(|column| query::column(None, &column.name))
            .collect();
        let by_id = |number: usize| {
            Condition::compare(
                query::column(None, "id"),
                Comparison::Equal,
                Value::Numbered(number),
            )
        };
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
        // The rows the query that read this row gave (`runtime/sql.c`, "Rows
        // read together"); none for a row read alone or made by the program.
        let _ = writeln!(out, "    batch#: String? = none");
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
                    "rows.{}!",
                    reading(column.kind, column.optional, "row", index)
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
        // The rows of a query share a batch, whose slot 0 holds the
        // query's cells, then one slot per reference and per relation.
        let slots = 1
            + table
                .columns
                .iter()
                .filter(|column| column.reference.is_some())
                .count()
            + schema.sides(table_index).len();
        let _ = writeln!(
            out,
            "    fun read#(rows: {sql}.Rows, row: Int) -> {class} ! {sql}.SqlError {{\n        {class}.read_in#(rows, row, none)\n    }}\n\n    fun read_in#(rows: {sql}.Rows, row: Int, batch: String?) -> {class} ! {sql}.SqlError {{\n        {class}({}, batch# = batch)\n    }}\n\n    fun read_all#(rows: {sql}.Rows, index: Int, done: List<{class}>) -> List<{class}> ! {sql}.SqlError {{\n        batch: String? = if index == 0 && rows.count > 1 {{ {sql}.sql_batch_new(\"sql.Rows\", rows, {slots}) }} else {{ none }}\n        {class}.read_each#(rows, index, done, batch)\n    }}\n\n    fun read_each#(rows: {sql}.Rows, index: Int, done: List<{class}>, batch: String?) -> List<{class}> ! {sql}.SqlError {{\n        if index >= rows.count {{\n            return done\n        }}\n        row = {class}.read_in#(rows, index, batch)!\n        {class}.read_each#(rows, index + 1, done.append(row), batch)\n    }}\n",
            reads_of.join(", ")
        );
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
            "\n    fun query#() -> {query} {{\n        {query}(\"\", [], \"\", none, 0, none, [])\n    }}\n"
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
            (
                "order_by#(order: String, values: List<String>)",
                "order_by#(order, values)",
            ),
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
        let values: Vec<String> = inserted
            .iter()
            .map(|column| {
                encode_text(
                    &sql,
                    column.kind,
                    column.optional,
                    &column_text(&class, column, &column.name),
                )
            })
            .collect();
        let statement = query::Statement::Insert {
            table: table.sql.clone(),
            columns: inserted.iter().map(|column| column.name.clone()).collect(),
            rows: if inserted.is_empty() {
                Rows::Defaults
            } else {
                Rows::Values((1..=inserted.len()).map(Value::Numbered).collect())
            },
            conflict: None,
            returning: columns.clone(),
        };
        let statement = self.statement(schema_index, &statement, &[]);
        let call = self.run(
            schema_index,
            &inserts,
            &statement,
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

        if self.bulk.contains(&(schema_index, table_index)) {
            let statement = query::Statement::Insert {
                table: table.sql.clone(),
                columns: inserted.iter().map(|column| column.name.clone()).collect(),
                rows: Rows::Splice(0),
                conflict: None,
                returning: Vec::new(),
            };
            let several = self.statement(
                schema_index,
                &statement,
                &[&format!(
                    "{sql}.row_places(part.length(), {})",
                    inserted.len()
                )],
            );
            let several = self.run(
                schema_index,
                &inserts,
                &several,
                &format!("part.fold([], {sql}.with_cells)"),
            );
            let statement = query::Statement::Insert {
                table: table.sql.clone(),
                columns: inserted.iter().map(|column| column.name.clone()).collect(),
                rows: Rows::Values((1..=inserted.len()).map(Value::Numbered).collect()),
                conflict: None,
                returning: Vec::new(),
            };
            let one = self.statement(schema_index, &statement, &[]);
            let one = self.run(schema_index, &inserts, &one, "row");
            // What the databases take in one statement: 32766 values for
            // SQLite, 65535 for Postgres. Redis adds rows one at a time.
            let size = (30_000 / inserted.len()).clamp(1, 1000);
            let database = self.name(&schema.name.clone());
            let _ = writeln!(
                out,
                "    fun row_text#({}) -> List<String> {{\n        [{}]\n    }}\n\n    fun create_all#(rows: List<List<String>>, start: Int) -> Unit ! {error} {{\n        part = rows.slice(start, start + {size})\n        if part.length() == 0 {{\n            return ()\n        }}\n        if part.length() == 1 || {database}.driver#() == \"redis\" {{\n            {class}.create_each#(part, 0)!\n        }} else {{\n            match {class}.create_part#(part) {{\n                Failure(_) => {class}.create_each#(part, 0)!\n                _ => ()\n            }}\n        }}\n        {class}.create_all#(rows, start + {size})!\n    }}\n\n    fun create_part#(part: List<List<String>>) -> Unit ! {error} {{\n        {several}!\n        ()\n    }}\n\n    fun create_each#(rows: List<List<String>>, index: Int) -> Unit ! {error} {{\n        row = rows.get(index) ?? return ()\n        {one}!\n        {class}.create_each#(rows, index + 1)!\n    }}\n",
                parameters.join(", "),
                values.join(", "),
            );
        }
        // create_or_update: the row with the same unique value gets the
        // others.
        let both = {
            let mut touches = schema.referenced_from(table_index);
            touches.push((table.sql.clone(), Operation::Insert));
            touches.push((table.sql.clone(), Operation::Update));
            schema.reach(&touches)
        };
        if let Some(key) = table.only_key()
            && table.translated.is_empty()
        {
            let statement = query::Statement::Insert {
                table: table.sql.clone(),
                columns: inserted.iter().map(|column| column.name.clone()).collect(),
                rows: Rows::Values((1..=inserted.len()).map(Value::Numbered).collect()),
                conflict: Some(Conflict::Update {
                    key,
                    set: inserted
                        .iter()
                        .map(|column| (column.name.clone(), Value::Excluded(column.name.clone())))
                        .collect(),
                }),
                returning: columns.clone(),
            };
            let statement = self.statement(schema_index, &statement, &[]);
            let call = self.run(
                schema_index,
                &both,
                &statement,
                &format!("[{}]", values.join(", ")),
            );
            let _ = writeln!(
                out,
                "    fun create_or_update({}) -> {class} ! {error} {{\n        rows# = {call}!\n        {class}.read#(rows#, 0)\n    }}\n",
                parameters.join(", ")
            );
        }

        // How often the table was written, for rows fetched ahead.
        let version = format!(
            "{}.sql_version({}, {})",
            self.sql(),
            literal(&self.keys[schema_index]),
            literal(&read_self)
        );
        let _ = writeln!(
            out,
            "    fun version#() -> Int ! {error} {{\n        {version}\n    }}\n"
        );
        // A row by its id, and the rows of several ids.
        let rows = Select::new(columns.clone(), Source::table(&table.sql));
        let statement = self.statement(
            schema_index,
            &query::Statement::Select(rows.clone().filter(by_id(1))),
            &[],
        );
        let call = self.run(
            schema_index,
            &read_self,
            &statement,
            &format!("[{sql}.encode_int(id)]"),
        );
        let _ = writeln!(
            out,
            "    fun by_id#(id: Int) -> {class} ! {error} {{\n        rows = {call}!\n        if rows.count == 0 {{\n            fail {sql}.SqlError({short}, \"no {what} has id {{id}}\")\n        }}\n        found = {class}.read#(rows, 0)!\n        translated = {}\n        translated.first() ?? fail {sql}.SqlError({short}, \"no {what} has id {{id}}\")\n    }}\n",
            translate_all("[found]", "none")
        );
        let statement_text = self.statement(
            schema_index,
            &query::Statement::Select(rows.clone().filter(Condition::In {
                value: query::column(None, "id"),
                values: vec![Value::Splice(0)],
                negated: false,
            })),
            &[&format!("{sql}.parameter_list(ids.length())")],
        );
        let call = self.run(
            schema_index,
            &read_self,
            &statement_text,
            &format!("ids.map({sql}.encode_int)"),
        );
        // In parts of at most 10,000 ids, so that the statement stays
        // within what every database takes.
        let translate_found = if table.translated.is_empty() {
            "list".to_string()
        } else {
            format!("{class}.translate_all#(list, none)!")
        };
        let _ = writeln!(
            out,
            "    fun fetch_many#(ids: List<Int>) -> {fetched} {{\n        empty: Map<Int, {class}> = Map()\n        version = match {class}.version#() {{\n            Failure(_) => return {fetched}(empty, -1)\n        version => version\n        }}\n        match {class}.fetch_parts#(ids, 0, empty) {{\n            Failure(_) => {fetched}(empty, -1)\n            found => {fetched}(found, version)\n        }}\n    }}\n\n    fun fetch_parts#(all: List<Int>, start: Int, done: Map<Int, {class}>) -> Map<Int, {class}> ! {error} {{\n        if start >= all.length() {{\n            return done\n        }}\n        ids = all.slice(start, start + 10000)\n        rows = {call}!\n        list = {class}.read_all#(rows, 0, [])!\n        found = {translate_found}\n        {class}.fetch_parts#(all, start + 10000, {class}.by_ids#(found, 0, done))\n    }}\n"
        );
        let _ = writeln!(
            out,
            "    fun by_ids#(rows: List<{class}>, index: Int, done: Map<Int, {class}>) -> Map<Int, {class}> {{\n        row = rows.get(index) ?? return done\n        {class}.by_ids#(rows, index + 1, done.with(row.id, row))\n    }}\n"
        );

        // save and delete, on a row.
        let changed: Vec<&schema::TableColumn> = table.columns.iter().skip(1).collect();
        let assignments: Vec<(String, Value)> = changed
            .iter()
            .enumerate()
            .map(|(index, column)| (column.name.clone(), Value::Numbered(index + 1)))
            .collect();
        let mut values: Vec<String> = changed
            .iter()
            .map(|column| {
                encode_text(
                    &sql,
                    column.kind,
                    column.optional,
                    &column_text(&class, column, &format!("self.{}", column.name)),
                )
            })
            .collect();
        values.push(format!("{sql}.encode_int(self.id)"));
        if !changed.is_empty() || !table.translated.is_empty() {
            let statement = query::Statement::Update {
                table: table.sql.clone(),
                set: Assignments::Columns(assignments),
                condition: Some(by_id(changed.len() + 1)),
                returning: columns.clone(),
            };
            let statement = self.statement(schema_index, &statement, &[]);
            let call = self.run(
                schema_index,
                &updates,
                &statement,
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
        let statement = query::Statement::Delete {
            table: table.sql.clone(),
            condition: Some(by_id(1)),
        };
        let statement = self.statement(schema_index, &statement, &[]);
        let call = self.run(
            schema_index,
            &deletes,
            &statement,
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
                values.push(encode_text(&sql, column.kind, true, &column.name));
            }
            let upsert = self.upsert(schema_index, table_index);
            let call = self.run(
                schema_index,
                &self.translation_writes(schema_index, table_index),
                &upsert,
                &format!("[{}]", values.join(", ")),
            );
            let _ = writeln!(
                out,
                "    fun translate({}) -> {class} ! {error} {{\n        {class}.known_language#(language)!\n        {call}!\n        {class}.by_id#(self.id)\n    }}\n",
                parameters.join(", ")
            );
        }

        // Fetching what a reference refers to: for every row of the
        // row's batch at once, kept in the batch's slot for the reference.
        let _ = writeln!(
            out,
            "    fun cells#id(rows: {sql}.Rows, index: Int, done: List<Int>) -> List<Int> {{\n        if index >= rows.count {{\n            return done\n        }}\n        next = match rows.int(index, 0) {{\n            Failure(_) => done\n            found => done.append(found)\n        }}\n        {class}.cells#id(rows, index + 1, next)\n    }}\n"
        );
        let mut slot = 0;
        for (column_index, column) in table.columns.iter().enumerate() {
            let Some(reference) = &column.reference else {
                continue;
            };
            slot += 1;
            let target = self.name(&schema.tables[reference.table].class);
            let fetched_full = format!("{}.Fetched", schema.tables[reference.table].class);
            let target_fetched = self.name(&fetched_full);
            let name = &reference.name;
            let cell = reader(column.kind, column.optional);
            let add = if column.optional {
                "found ? done.append(found) : done"
            } else {
                "done.append(found)"
            };
            let _ = writeln!(
                out,
                "    fun cells#{name}(rows: {sql}.Rows, index: Int, done: List<Int>) -> List<Int> {{\n        if index >= rows.count {{\n            return done\n        }}\n        next = match rows.{cell}(index, {column_index}) {{\n            Failure(_) => done\n            found => {add}\n        }}\n        {class}.cells#{name}(rows, index + 1, next)\n    }}\n\n    fun batch#{name}(batch: String) -> {target_fetched}? {{\n        {sql}.sql_batch_get(\"{fetched_full}\", batch, {slot}) ?? {class}.load#{name}(batch)\n    }}\n\n    fun load#{name}(batch: String) -> {target_fetched}? {{\n        if !{sql}.sql_batch_claim(batch, {slot}) {{\n            return {sql}.sql_batch_get(\"{fetched_full}\", batch, {slot})\n        }}\n        rows = match {sql}.sql_batch_get(\"sql.Rows\", batch, 0) {{\n            none => {{\n                {sql}.sql_batch_drop(batch, {slot})\n                return none\n            }}\n            found => found\n        }}\n        fetched = {target}.fetch_many#({class}.cells#{name}(rows, 0, []).to_set().to_list())\n        {sql}.sql_batch_put(\"{fetched_full}\", batch, {slot}, fetched)\n        fetched\n    }}\n"
            );
            if column.optional {
                let _ = writeln!(
                    out,
                    "    fun fetch#{}() -> {target}? ! {error} {{\n        id = self.{} ?? return none\n        batch = self.batch# ?? return {target}.by_id#(id)!\n        fetched = {class}.batch#{name}(batch) ?? return {target}.by_id#(id)!\n        fetched.find(id)!\n    }}\n",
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
                    "    fun fetch#{}() -> {target} ! {error} {{\n        batch = self.batch# ?? return {target}.by_id#(self.{})\n        fetched = {class}.batch#{name}(batch) ?? return {target}.by_id#(self.{})\n        fetched.find(self.{})\n    }}\n",
                    reference.name, column.name, column.name, column.name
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
            slot += 1;
            let (methods, classes) = self.relation(schema_index, &name, &side, slot);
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

        // The query class. Its condition, order, limit and offset are put
        // together when the query runs, by the backend's `select`.
        let database = self.name(&schema.name.clone());
        let selecting = |generator: &mut Self, columns: Vec<Value>| {
            let base = generator.statement(
                schema_index,
                &query::Statement::Select(Select::new(columns, Source::table(&table.sql))),
                &[],
            );
            format!(
                "{sql}.select({database}.driver#(), {base}, self.where_sql, self.order, self.limit#, self.skip#)"
            )
        };
        let rows_text = selecting(self, columns.clone());
        let all_call = self.run(
            schema_index,
            &reads,
            &format!("{sql}.number_parameters({rows_text}, 1)"),
            "self.parameters.append_all(self.order_values#)",
        );
        let ones = selecting(self, vec![Value::Integer(1)]);
        let count_statement = self.statement(
            schema_index,
            &query::Statement::Select(Select {
                columns: vec![Value::CountAll],
                from: Some(Source::Select {
                    select: Value::Splice(0),
                    alias: "counted".to_string(),
                }),
                ..Select::default()
            }),
            &[&format!("{sql}.number_parameters({ones}, 1)")],
        );
        // The values of a query's order (a vector searched with) follow its
        // condition's, as its text does.
        let count_call = self.run(
            schema_index,
            &reads,
            &count_statement,
            "self.parameters.append_all(self.order_values#)",
        );
        let ids = selecting(self, vec![query::column(None, "id")]);
        let of_ids = |splice: usize| Condition::InRows {
            value: query::column(None, "id"),
            rows: Value::Splice(splice),
        };
        let delete_statement = self.statement(
            schema_index,
            &query::Statement::Delete {
                table: table.sql.clone(),
                condition: Some(of_ids(0)),
            },
            &[&format!("{sql}.number_parameters({ids}, 1)")],
        );
        let delete_call = self.run(
            schema_index,
            &deletes,
            &delete_statement,
            "self.parameters.append_all(self.order_values#)",
        );
        let update_statement = self.statement(
            schema_index,
            &query::Statement::Update {
                table: table.sql.clone(),
                set: Assignments::Splice(0),
                condition: Some(of_ids(1)),
                returning: Vec::new(),
            },
            &[
                &format!("{sql}.number_parameters(assignments, 1)"),
                &format!("{sql}.number_parameters({ids}, values.length() + 1)"),
            ],
        );
        let update_call = self.run(
            schema_index,
            &updates,
            &update_statement,
            "values.append_all(self.parameters).append_all(self.order_values#)",
        );
        let excluded = self.statement_condition(
            schema_index,
            &Condition::Not(Box::new(Condition::Holds(Value::Splice(0)))),
            &["condition"],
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
        // The totals of a query and the values of a column: over the query
        // itself, so that its limit and skip hold. The order only matters
        // with those.
        let is_batched = self.batched.contains(&(schema_index, table_index));
        let is_totalled = self.totalled.contains(&(schema_index, table_index));
        let totals = if is_totalled || is_batched {
            let inner = {
                let base = self.statement(
                    schema_index,
                    &query::Statement::Select(Select::new(
                        vec![Value::Splice(0)],
                        Source::table(&table.sql),
                    )),
                    &["columns"],
                );
                format!(
                    "{sql}.select({database}.driver#(), {base}, self.where_sql, self.order, self.limit#, self.skip#)"
                )
            };
            let parameters = "values.append_all(self.parameters).append_all(self.order_values#)";
            let total_call = self.run(
                schema_index,
                &reads,
                &format!("{sql}.number_parameters({sql}.total_text(function, {inner}, keyed), 1)"),
                parameters,
            );
            let mut out = format!(
                "    fun unordered#() -> {query} {{\n        if self.skip# > 0 || (self.limit# ?? -1) >= 0 {{\n            return self\n        }}\n        self.with(order = \"\", order_values# = [])\n    }}\n\n    fun total_rows#(function: String, columns: String, values: List<String>, keyed: Bool) -> {sql}.Rows ! {error} {{\n        {total_call}\n    }}\n\n"
            );
            let grouped = if is_batched {
                "        grouped = self.total_grouped#(function, value, values, slot)!\n        grouped? {\n            return grouped\n        }\n"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "    fun total#(function: String, value: String, values: List<String>, slot: Int) -> {sql}.Rows ! {error} {{\n{grouped}        self.unordered#().total_rows#(function, value + \" AS \\\"v\\\"\", values, false)\n    }}\n"
            );
            if is_totalled {
                let values_call = self.run(
                    schema_index,
                    &reads,
                    &format!("{sql}.number_parameters({sql}.values_text({inner}), 1)"),
                    parameters,
                );
                let _ = writeln!(
                    out,
                    "    fun values_rows#(columns: String, values: List<String>) -> {sql}.Rows ! {error} {{\n        {values_call}\n    }}\n\n    fun values#(value: String, values: List<String>) -> {sql}.Rows ! {error} {{\n        self.unordered#().values_rows#(value + \" AS \\\"v\\\"\", values)\n    }}\n"
                );
            }
            out
        } else {
            String::new()
        };
        // A query comparing a column with a value of a row read with others
        // (`Order.filter(Order.user_id == user.id)`): read for all of them
        // at once, grouped by the column, and kept in their batch's slot for
        // the place in the program (`runtime/sql.c`, "Rows read together").
        // Only a table some query reads that way gets the methods for it:
        // the others' `all` and `count` read their rows directly, which
        // keeps the code compiled for each table small.
        let grouped = format!("{class}#Grouped");
        let grouped_name = self.name(&grouped);
        let group_translated = translate_all("list", "self.language#");
        let names: Vec<String> = table
            .columns
            .iter()
            .map(|column| literal(&schema::quote(&column.name)))
            .collect();
        let names = names.join(", ");
        // The totals of such a query, one statement for every row at once.
        let batched_totals = if !is_batched {
            String::new()
        } else {
            format!(
                "    fun total_grouped#(function: String, value: String, values: List<String>, slot: Int) -> {sql}.Rows? ! {error} {{\n        site = self.site# ?? return none\n        if self.skip# > 0 || (self.limit# ?? -1) >= 0 {{\n            return none\n        }}\n        whole = self.unordered#()\n        key = {sql}.encode_list([function, value, {sql}.encode_list(values), whole.group_key#(site)])\n        cached = {sql}.sql_batch_get(\"sql.Totals\", site.batch, slot) ?? whole.total_load#(site, key, function, value, values, slot)\n        found = cached ?? return none\n        version = {class}.version#()!\n        if found.key != key || found.version != version {{\n            return none\n        }}\n        {sql}.one_cell({short}, found.cells.get(site.key) ?? \"n\")\n    }}\n\n    fun total_load#(site: {sql}.Site, key: String, function: String, value: String, values: List<String>, slot: Int) -> {sql}.Totals? {{\n        if !{sql}.sql_batch_claim(site.batch, slot) {{\n            return {sql}.sql_batch_get(\"sql.Totals\", site.batch, slot)\n        }}\n        loaded = match self.total_read#(site, key, function, value, values) {{\n            Failure(_) => {{\n                {sql}.sql_batch_drop(site.batch, slot)\n                return none\n            }}\n            found => found\n        }}\n        {sql}.sql_batch_put(\"sql.Totals\", site.batch, slot, loaded)\n        loaded\n    }}\n\n    fun total_read#(site: {sql}.Site, key: String, function: String, value: String, values: List<String>) -> {sql}.Totals ! {error} {{\n        version = {class}.version#()!\n        far = [{names}].get(site.far) ?? \"\"\n        columns = far + \" AS \\\"k\\\", \" + value + \" AS \\\"v\\\"\"\n        keys = self.group_keys#(site)!\n        empty: Map<String, String> = Map()\n        {sql}.Totals(key, version, self.total_parts#(site, keys, function, columns, values, 0, empty)!)\n    }}\n\n    fun total_parts#(site: {sql}.Site, keys: List<String>, function: String, columns: String, values: List<String>, start: Int, done: Map<String, String>) -> Map<String, String> ! {error} {{\n        if start >= keys.length() {{\n            return done\n        }}\n        rows = self.group_part#(site, keys.slice(start, start + 10000)).total_rows#(function, columns, values, true)!\n        self.total_parts#(site, keys, function, columns, values, start + 10000, {sql}.totals_into(rows, 0, done))\n    }}\n\n"
            )
        };
        let batched = if !is_batched {
            String::new()
        } else {
            format!(
                "    fun filter_batched#(condition: String, alternative: String, values: List<String>, place: Int, batch: String?, column: Int, slot: Int, far: Int) -> {query} {{\n        narrowed = self.filter#(condition, values)\n        found = batch ?? return narrowed\n        if column < 0 {{\n            return narrowed\n        }}\n        key = values.get(place) ?? return narrowed\n        narrowed.with(site# = {sql}.Site(found, column, slot, key, self.where_sql, self.parameters, alternative, values, place, far))\n    }}\n\n    fun group_key#(site: {sql}.Site) -> String {{\n        {sql}.encode_list([self.order, {sql}.encode_list(self.order_values#), self.language# ?? \"\", site.where_sql, {sql}.encode_list(site.parameters), site.text, {sql}.encode_list(site.values.take(site.place)), {sql}.encode_list(site.values.skip(site.place + 1))])\n    }}\n\n    fun grouped#() -> List<{class}>? ! {error} {{\n        site = self.site# ?? return none\n        cached = {sql}.sql_batch_get(\"{grouped}\", site.batch, site.slot) ?? self.group_load#(site)\n        found = cached ?? return none\n        version = {class}.version#()!\n        if found.key != self.group_key#(site) || found.version != version {{\n            return none\n        }}\n        empty: List<{class}> = []\n        found.rows.get(site.key) ?? empty\n    }}\n\n    fun group_load#(site: {sql}.Site) -> {grouped_name}? {{\n        if !{sql}.sql_batch_claim(site.batch, site.slot) {{\n            return {sql}.sql_batch_get(\"{grouped}\", site.batch, site.slot)\n        }}\n        loaded = match self.group_read#(site) {{\n            Failure(_) => {{\n                {sql}.sql_batch_drop(site.batch, site.slot)\n                return none\n            }}\n            found => found\n        }}\n        {sql}.sql_batch_put(\"{grouped}\", site.batch, site.slot, loaded)\n        loaded\n    }}\n\n    fun group_read#(site: {sql}.Site) -> {grouped_name} ! {error} {{\n        version = {class}.version#()!\n        keys = self.group_keys#(site)!\n        empty: Map<String, List<{class}>> = Map()\n        grouped = self.group_parts#(site, keys, 0, empty)!\n        {grouped_name}(self.group_key#(site), version, grouped)\n    }}\n\n    fun group_keys#(site: {sql}.Site) -> List<String> ! {error} {{\n        rows = {sql}.sql_batch_get(\"sql.Rows\", site.batch, 0) ?? fail {sql}.SqlError({short}, \"the rows read together are gone\")\n        if site.column >= rows.columns {{\n            fail {sql}.SqlError({short}, \"not a column of the rows read together\")\n        }}\n        {sql}.cells_of(rows, site.column, 0, []).to_set().to_list()\n    }}\n\n    fun group_part#(site: {sql}.Site, part: List<String>) -> {query} {{\n        values = site.values.take(site.place).append({sql}.encode_list(part)).append_all(site.values.skip(site.place + 1))\n        expanded = {sql}.expand_lists(site.text, values)\n        self.with(where_sql = {sql}.both(site.where_sql, expanded.text), parameters = site.parameters.append_all(expanded.values), limit# = none, skip# = 0, site# = none)\n    }}\n\n    fun group_parts#(site: {sql}.Site, keys: List<String>, start: Int, done: Map<String, List<{class}>>) -> Map<String, List<{class}>> ! {error} {{\n        if start >= keys.length() {{\n            return done\n        }}\n        rows = self.group_part#(site, keys.slice(start, start + 10000)).rows#()!\n        list = {class}.read_all#(rows, 0, [])!\n        found = {group_translated}\n        self.group_parts#(site, keys, start + 10000, {query}.group_into#(rows, found, site.far, 0, done))\n    }}\n\n    fun group_into#(rows: {sql}.Rows, found: List<{class}>, far: Int, index: Int, done: Map<String, List<{class}>>) -> Map<String, List<{class}>> {{\n        row = found.get(index) ?? return done\n        key = rows.cell(index, far)\n        empty: List<{class}> = []\n        list = done.get(key) ?? empty\n        {query}.group_into#(rows, found, far, index + 1, done.with(key, list.append(row)))\n    }}\n\n"
            )
        };
        let (all_body, count_body) = if is_batched {
            let _ = writeln!(
                out,
                "class {grouped_name} {{\n    key: String\n    version: Int\n    rows: Map<String, List<{class}>>\n}}\n"
            );
            (
                "        grouped = self.grouped#()!\n        found = grouped ?? return self.all_plain#()\n        found.skip(self.skip#).take(self.limit# ?? found.length())\n",
                "        site = self.site# ?? return self.count_plain#()\n        grouped = self.with(limit# = none, skip# = 0).total_grouped#(\"COUNT(*)\", \"1\", [], site.slot + 1)!\n        rows = grouped ?? return self.count_plain#()\n        found = (rows.optional_int(0, 0)! ?? 0) - self.skip#\n        found.minimum(self.limit# ?? found).maximum(0)\n",
            )
        } else {
            (
                "        self.all_plain#()\n",
                "        self.count_plain#()\n",
            )
        };
        let _ = writeln!(
            out,
            "class {query} {{\n    where_sql: String\n    parameters: List<String>\n    order: String\n    limit#: Int?\n    skip#: Int\n    language#: String?\n    order_values#: List<String>\n    site#: {sql}.Site? = none\n\n{language_method}    {totals}{batched_totals}    fun filter#(condition: String, values: List<String>) -> {query} {{\n        expanded = {sql}.expand_lists(condition, values)\n        self.with(where_sql = {sql}.both(self.where_sql, expanded.text), parameters = self.parameters.append_all(expanded.values), site# = none)\n    }}\n\n{batched}    fun exclude#(condition: String, values: List<String>) -> {query} {{\n        self.filter#({excluded}, values)\n    }}\n\n    fun order_by#(order: String, values: List<String>) -> {query} {{\n        self.with(order = order, order_values# = values)\n    }}\n\n    fun limit(count: Int) -> {query} {{\n        self.with(limit# = count)\n    }}\n\n    fun skip(count: Int) -> {query} {{\n        self.with(skip# = count)\n    }}\n\n    fun all() -> List<{class}> ! {error} {{\n{all_body}    }}\n\n    fun rows#() -> {sql}.Rows ! {error} {{\n        {all_call}\n    }}\n\n    fun all_plain#() -> List<{class}> ! {error} {{\n        rows = {all_call}!\n        empty: List<{class}> = []\n        found = {class}.read_all#(rows, 0, empty)!\n        {all_translated}\n    }}\n\n    fun first() -> {class}? ! {error} {{\n        found = self.with(limit# = 1).all()!\n        found.first()\n    }}\n\n    fun get#() -> {class} ! {error} {{\n        found = self.with(limit# = 2).all()!\n        if found.length() > 1 {{\n            fail {sql}.SqlError({short}, \"more than one {what} matches\")\n        }}\n        found.first() ?? fail {sql}.SqlError({short}, \"no {what} matches\")\n    }}\n\n    fun only#() -> {class} ! {error} {{\n        self.get#()\n    }}\n\n    fun count() -> Int ! {error} {{\n{count_body}    }}\n\n    fun count_plain#() -> Int ! {error} {{\n        rows = {count_call}!\n        rows.int(0, 0)\n    }}\n\n    fun exists() -> Bool ! {error} {{\n        found = self.with(limit# = 1).count()!\n        found > 0\n    }}\n\n    fun delete() -> Int ! {error} {{\n        rows = {delete_call}!\n        rows.changed\n    }}\n\n    fun update#(assignments: String, values: List<String>) -> Int ! {error} {{\n        rows = {update_call}!\n        rows.changed\n    }}\n}}\n"
        );
        self.source.push_str(&out);
    }
}

impl Generator<'_> {
    /// The first of `count` slots of the rows' batches for a place of the
    /// program.
    fn take_slots(&mut self, count: usize) -> usize {
        let slot = self.site_base() + self.sites;
        self.sites += count;
        slot
    }

    /// The first slot of the rows' batches past every table's own (its
    /// cells, references and relations): the queries comparing a column
    /// with a row's value take those after it.
    fn site_base(&self) -> usize {
        self.schemas
            .iter()
            .flat_map(|schema| {
                (0..schema.tables.len()).map(move |index| {
                    1 + schema.tables[index]
                        .columns
                        .iter()
                        .filter(|column| column.reference.is_some())
                        .count()
                        + schema.sides(index).len()
                })
            })
            .max()
            .unwrap_or(1)
    }

    /// A relation read from `side.near`'s rows as `name`: the methods of the
    /// row class (`fetch#name` and those fetching ahead for loops), and the
    /// classes of the relation and of the rows fetched ahead.
    fn relation(
        &mut self,
        schema_index: usize,
        name: &str,
        side: &schema::Side,
        slot: usize,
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
        let near_column = side.near_column.clone();
        let far_column = side.far_column.clone();
        let linked = |near: Value| {
            Condition::compare(query::column(None, &near_column), Comparison::Equal, near)
        };

        // The related rows as a query of their table, in the order they
        // were linked.
        let condition = self.statement_condition(
            schema_index,
            &Condition::InSelect {
                value: query::column(None, "id"),
                select: Box::new(
                    Select::new(
                        vec![query::column(None, &far_column)],
                        Source::table(&link.sql),
                    )
                    .filter(linked(Value::Parameter)),
                ),
            },
            &[],
        );
        let first_link = Select::new(
            vec![Value::Minimum(Box::new(query::column(Some("k"), "id")))],
            Source::aliased(&link.sql, "k"),
        )
        .filter(
            Condition::compare(
                query::column(Some("k"), &far_column),
                Comparison::Equal,
                query::column(Some(&far.sql), "id"),
            )
            .and(Condition::compare(
                query::column(Some("k"), &near_column),
                Comparison::Equal,
                Value::Splice(0),
            )),
        );
        let texts: Vec<String> = self.backends[schema_index]
            .iter()
            .map(|backend| {
                backend.order(&[OrderKey {
                    value: Value::Select(Box::new(first_link.clone())),
                    descending: false,
                    nullable: false,
                }])
            })
            .collect();
        let order = self.pick(schema_index, &texts, &["\"{self.id}\""]);
        let query = format!(
            "{far_class}.query#().filter#({condition}, [{sql}.encode_int(self.id)]).order_by#({order}, [])"
        );
        let mut methods = String::new();
        let _ = writeln!(
            methods,
            "    fun fetch#{name}() -> {relation_class} {{\n        batch = self.batch# ?? return {relation_class}(self.id, {query}, none, 0, 0)\n        ahead = {class}.batch#{name}(batch) ?? return {relation_class}(self.id, {query}, none, 0, 0)\n        {relation_class}(self.id, {query}, ahead.rows, ahead.far_version, ahead.link_version)\n    }}\n"
        );
        // Every linked row of every row of the batch, read at once.
        let ahead_full = format!("{}.{name}#Ahead", near.class);
        let _ = writeln!(
            methods,
            "    fun batch#{name}(batch: String) -> {ahead_class}? {{\n        {sql}.sql_batch_get(\"{ahead_full}\", batch, {slot}) ?? {class}.load#{name}(batch)\n    }}\n\n    fun load#{name}(batch: String) -> {ahead_class}? {{\n        if !{sql}.sql_batch_claim(batch, {slot}) {{\n            return {sql}.sql_batch_get(\"{ahead_full}\", batch, {slot})\n        }}\n        rows = match {sql}.sql_batch_get(\"sql.Rows\", batch, 0) {{\n            none => {{\n                {sql}.sql_batch_drop(batch, {slot})\n                return none\n            }}\n            found => found\n        }}\n        ahead = {ahead_class}.fetch#({class}.cells#id(rows, 0, []))\n        {sql}.sql_batch_put(\"{ahead_full}\", batch, {slot}, ahead)\n        ahead\n    }}\n"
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
        let mut selected: Vec<Value> = far
            .columns
            .iter()
            .map(|column| query::column(Some("f"), &column.name))
            .collect();
        selected.push(query::column(Some("k"), &near_column));
        let ahead = Select {
            joins: vec![Join {
                keep: false,
                source: Source::aliased(&far.sql, "f"),
                on: Condition::compare(
                    query::column(Some("f"), "id"),
                    Comparison::Equal,
                    query::column(Some("k"), &far_column),
                ),
            }],
            order: vec![OrderKey {
                value: query::column(Some("k"), "id"),
                descending: false,
                nullable: false,
            }],
            ..Select::new(selected, Source::aliased(&link.sql, "k"))
        }
        .filter(Condition::In {
            value: query::column(Some("k"), &near_column),
            values: vec![Value::Splice(0)],
            negated: false,
        });
        let statement = self.statement(
            schema_index,
            &query::Statement::Select(ahead),
            &[&format!("{sql}.parameter_list(ids.length())")],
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
            "class {ahead_class} {{\n    rows: Map<Int, List<{far_class}>>\n    far_version: Int\n    link_version: Int\n\n    fun fetch#(all: List<Int>) -> {ahead_class} {{\n        empty: Map<Int, List<{far_class}>> = Map()\n        far_version = match {far_class}.version#() {{\n            Failure(_) => return {ahead_class}(empty, -1, -1)\n            version => version\n        }}\n        link_version = match {link_class}.version#() {{\n            Failure(_) => return {ahead_class}(empty, -1, -1)\n            version => version\n        }}\n        match {ahead_class}.fetch_parts#(all, 0, empty) {{\n            Failure(_) => {ahead_class}(empty, -1, -1)\n            grouped => {ahead_class}(grouped, far_version, link_version)\n        }}\n    }}\n\n    fun fetch_parts#(all: List<Int>, start: Int, done: Map<Int, List<{far_class}>>) -> Map<Int, List<{far_class}>> ! {error} {{\n        if start >= all.length() {{\n            return done\n        }}\n        ids = all.slice(start, start + 10000)\n        rows = {call}!\n        grouped = {ahead_class}.read#(rows, done)!\n        {ahead_class}.fetch_parts#(all, start + 10000, grouped)\n    }}\n\n    fun read#(rows: {sql}.Rows, empty: Map<Int, List<{far_class}>>) -> Map<Int, List<{far_class}>> ! {error} {{\n        none_read: List<{far_class}> = []\n        read = {far_class}.read_all#(rows, 0, none_read)!\n        found = {translate}\n        {ahead_class}.group#(rows, found, 0, empty)\n    }}\n\n    fun group#(rows: {sql}.Rows, found: List<{far_class}>, index: Int, done: Map<Int, List<{far_class}>>) -> Map<Int, List<{far_class}>> ! {error} {{\n        row = found.get(index) ?? return done\n        owner = rows.int(index, {width})!\n        empty: List<{far_class}> = []\n        list = done.get(owner) ?? empty\n        {ahead_class}.group#(rows, found, index + 1, done.with(owner, list.append(row)))\n    }}\n}}\n"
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
        let near = near_column.clone();
        let far_name = far_column.clone();
        let mut values = vec![
            format!("{sql}.encode_int(self.owner#)"),
            format!("{sql}.encode_int(row.id)"),
        ];
        for column in &extras {
            names.push(column.name.clone());
            values.push(encode_text(
                &sql,
                column.kind,
                column.optional,
                &column_text(&link_class, column, &column.name),
            ));
        }
        let places: Vec<Value> = (1..=names.len()).map(Value::Numbered).collect();
        let linked_to = |near_value: Value, far_value: Value| {
            Condition::compare(query::column(None, &near), Comparison::Equal, near_value).and(
                Condition::compare(query::column(None, &far_name), Comparison::Equal, far_value),
            )
        };
        let add_statement = if relation.through {
            // Without a unique key on the pair: inserted when missing.
            let existing = Select::new(vec![Value::Integer(1)], Source::table(&link.sql))
                .filter(linked_to(Value::Numbered(1), Value::Numbered(2)));
            query::Statement::Insert {
                table: link.sql.clone(),
                columns: names.clone(),
                rows: Rows::Select(Box::new(Select {
                    columns: places,
                    condition: Some(Condition::Exists {
                        select: Box::new(existing),
                        negated: true,
                    }),
                    ..Select::default()
                })),
                conflict: None,
                returning: Vec::new(),
            }
        } else {
            query::Statement::Insert {
                table: link.sql.clone(),
                columns: names.clone(),
                rows: Rows::Values(places),
                conflict: Some(Conflict::Ignore),
                returning: Vec::new(),
            }
        };
        let add_statement = self.statement(schema_index, &add_statement, &[]);
        let add_call = self.run(
            schema_index,
            &insert,
            &add_statement,
            &format!("[{}]", values.join(", ")),
        );
        let deleting = |condition: Condition| query::Statement::Delete {
            table: link.sql.clone(),
            condition: Some(condition),
        };
        let remove_statement = self.statement(
            schema_index,
            &deleting(linked_to(Value::Numbered(1), Value::Numbered(2))),
            &[],
        );
        let remove_call = self.run(
            schema_index,
            &delete,
            &remove_statement,
            &format!("[{sql}.encode_int(self.owner#), {sql}.encode_int(row.id)]"),
        );
        let of_owner = Condition::compare(
            query::column(None, &near),
            Comparison::Equal,
            Value::Numbered(1),
        );
        let clear_statement = self.statement(schema_index, &deleting(of_owner.clone()), &[]);
        let clear_call = self.run(
            schema_index,
            &delete,
            &clear_statement,
            &format!("[{sql}.encode_int(self.owner#)]"),
        );
        let keeping = of_owner.clone().and(Condition::In {
            value: query::column(None, &far_name),
            values: vec![Value::Splice(0)],
            negated: true,
        });
        let keep_some = self.statement(
            schema_index,
            &deleting(keeping),
            &[&format!("{sql}.parameters_from(2, ids.length())")],
        );
        let keep_none = clear_statement.clone();
        let keep_statement =
            format!("(if ids.is_empty() {{ {keep_none} }} else {{ {keep_some} }})");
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
            (
                "order_by#(order: String, values: List<String>)",
                "order_by#(order, values)",
            ),
            ("limit(count: Int)", "limit(count)"),
            ("skip(count: Int)", "skip(count)"),
            (
                "filter_batched#(condition: String, alternative: String, values: List<String>, place: Int, batch: String?, column: Int, slot: Int, far: Int)",
                "filter_batched#(condition, alternative, values, place, batch, column, slot, far)",
            ),
            (
                "total#(function: String, value: String, values: List<String>, slot: Int)",
                "total#(function, value, values, slot)",
            ),
            (
                "values#(value: String, values: List<String>)",
                "values#(value, values)",
            ),
        ] {
            if call.starts_with("total#") || call.starts_with("values#") {
                if self.totalled.contains(&(schema_index, side.far)) {
                    let _ = writeln!(
                        body,
                        "    fun {signature} -> {sql}.Rows ! {error} {{\n        self.query#.{call}\n    }}\n"
                    );
                }
                continue;
            }
            if call.starts_with("filter_batched#")
                && !self.batched.contains(&(schema_index, side.far))
            {
                continue;
            }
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
type LastStep<'f, 'g, 'a> = dyn FnMut(&mut Rewriter<'g, 'a>, TableId, &Identifier, &mut Vec<Expression>) -> Option<Condition>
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
    /// joining the rows of relations (`j1`).
    qualifier: Option<String>,
    /// The relations a condition reads, joined (see [`Joins`]).
    joins: Option<Joins>,
    /// The classes with a `get()` of their own (those of Redis keys, `value
    /// Greeting: String`, among them).
    own_get: crate::stable::HashSet<String>,
    /// The queries of the program built in one chain of calls
    /// (`Order.filter(...).order_by(...)`), by the span of the chain's last
    /// call so far: what the derived indexes are made for (see
    /// [`indexes`]).
    chains: HashMap<Span, Chain>,
    /// The query a function returning one builds in one chain of calls
    /// (`fun in_order() -> Project.Query { Project.order_by(...) }`), by
    /// the function's name: a call of the function starts its caller's
    /// chain with it.
    function_chains: HashMap<String, Chain>,
    /// The variables of the `for` loops around the expression read.
    items: Vec<String>,
}

/// See [`Rewriter::batch_site`].
struct BatchSite {
    alternative: Expression,
    place: usize,
    object: Expression,
    field: String,
    slot: usize,
    far: usize,
    /// The spans of the two calls written for it.
    spans: (Span, Span),
}

/// Whether `expression` reads the name `name`.
fn mentions(expression: &Expression, name: &str) -> bool {
    match &expression.kind {
        ExpressionKind::Name(found) => found == name,
        ExpressionKind::Field { object, .. } => mentions(object, name),
        ExpressionKind::Call { callee, arguments } => {
            mentions(callee, name)
                || arguments
                    .iter()
                    .any(|argument| mentions(&argument.value, name))
        }
        ExpressionKind::List(items) => items.iter().any(|item| mentions(item, name)),
        ExpressionKind::Binary { left, right, .. } => mentions(left, name) || mentions(right, name),
        ExpressionKind::Unary { operand, .. } => mentions(operand, name),
        _ => false,
    }
}

fn integer_expression(value: usize, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Integer(value as i64),
        span,
    }
}

/// A query built in one chain of calls: its table, its conditions joined
/// and its order.
#[derive(Clone)]
struct Chain {
    table: TableId,
    condition: Option<Condition>,
    order: Vec<OrderKey>,
    /// The function whose result the chain starts with (`in_order()`),
    /// whose own chain comes first: its conditions hold with these, and
    /// its order is the chain's unless the chain has one of its own.
    from: Option<String>,
}

impl Chain {
    /// The chain with the chain of the function it starts with (and of the
    /// function that one starts with, ...) put in.
    fn resolved(mut self, functions: &HashMap<String, Chain>) -> Chain {
        // A function whose chain starts with a call of itself stops here.
        let mut seen = Vec::new();
        while let Some(name) = self.from.take() {
            if seen.contains(&name) {
                break;
            }
            let Some(earlier) = functions.get(&name) else {
                break;
            };
            seen.push(name);
            if earlier.table != self.table {
                break;
            }
            self.condition = match (earlier.condition.clone(), self.condition) {
                (Some(earlier), Some(later)) => Some(earlier.and(later)),
                (earlier, later) => earlier.or(later),
            };
            if self.order.is_empty() {
                self.order = earlier.order.clone();
            }
            self.from = earlier.from.clone();
        }
        self
    }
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
    joins: Vec<Join>,
}

fn name_expression(name: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Name(name.to_string()),
        span,
    }
}

/// A method `get` without parameters.
fn is_plain_get(method: &Function) -> bool {
    method.name.name == "get" && takes_nothing(&method.parameters)
}

/// Whether a method takes nothing beside `self`.
fn takes_nothing(parameters: &[Parameter]) -> bool {
    parameters
        .iter()
        .all(|parameter| matches!(parameter, Parameter::SelfParameter(_)))
}

/// Gives the classes and shapes with a `get()` of their own a method
/// `only#` doing the same: `found.get()` is written `found.only#()` before
/// the type of `found` is known, for a query's only row.
fn add_only(program: &mut Program, generator: &mut Generator) {
    let mut added = Vec::new();
    for item in &mut program.items {
        match item {
            Item::Class(class) => {
                if let Some(get) = class.methods.iter().find(|method| is_plain_get(method)) {
                    let only = only_of(get, "only#", ExpressionKind::SelfValue, generator);
                    class.methods.push(only);
                }
            }
            Item::TypeDeclaration(declaration) => {
                let TypeKind::Shape(members) = &mut declaration.value.kind else {
                    continue;
                };
                let get = members.iter().find_map(|member| match member {
                    ShapeMember::Method(method)
                        if method.name.name == "get" && takes_nothing(&method.parameters) =>
                    {
                        Some(method.clone())
                    }
                    _ => None,
                });
                if let Some(mut only) = get {
                    only.name.name = "only#".to_string();
                    members.push(ShapeMember::Method(only));
                }
            }
            // An enum's methods are functions of their own, with `self`
            // written out: `Shape.get(self: Shape)`.
            Item::Function(function) if function.parameters.len() == 1 => {
                if let Some(owner) = function.name.name.strip_suffix(".get") {
                    let owner = owner.to_string();
                    let receiver = ExpressionKind::Name("self".to_string());
                    let only = only_of(function, &format!("{owner}.only#"), receiver, generator);
                    added.push((owner, only));
                }
            }
            _ => {}
        }
    }
    for (owner, only) in added {
        let declared = program.items.iter_mut().find_map(|item| match item {
            Item::Enum(declared) if declared.name.name == owner => Some(declared),
            _ => None,
        });
        if let Some(declared) = declared {
            let mut name = only.name.clone();
            name.name = "only#".to_string();
            declared.methods.push(name);
            program.items.push(Item::Function(only));
        }
    }
}

/// A copy of the method `get` named `name`, which calls it on `receiver`.
fn only_of(
    get: &Function,
    name: &str,
    receiver: ExpressionKind,
    generator: &mut Generator,
) -> Function {
    let first = generator.site_positions + generator.sites * 2;
    generator.take_slots(1);
    let span = Span::at(first);
    let receiver = Expression {
        kind: receiver,
        span: Span::at(first + 1),
    };
    let mut only = get.clone();
    only.name.name = name.to_string();
    // (A method that does not use `self` is written without it.)
    if only.parameters.is_empty() {
        only.parameters.push(Parameter::SelfParameter(span));
    }
    only.body = Block {
        statements: vec![Statement::Expression(call(
            field(receiver, "get", span),
            Vec::new(),
            span,
        ))],
        span,
    };
    only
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
    if let Kind::Vector(size) | Kind::Decimal(size) = kind {
        let size = Expression {
            kind: ExpressionKind::Integer(i64::from(size)),
            span,
        };
        return call(
            name_expression(&format!("sql.{}_sized", encoder(kind, optional)), span),
            vec![value, size],
            span,
        );
    }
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
                            | "filter_batched#"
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
            Item::Function(function) => {
                self.function(function);
                self.keep_function_chain(function);
            }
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
                    self.scopes.push(HashMap::default());
                }
                self.statement(statement);
            }
            _ => {}
        }
    }

    /// Keeps the query a function returning one builds in one chain, its
    /// whole body (`{ Project.order_by(...) }`), for its calls.
    fn keep_function_chain(&mut self, function: &Function) {
        if !self.functions.contains_key(&function.name.name) {
            return;
        }
        let [Statement::Expression(body)] = &function.body.statements[..] else {
            return;
        };
        let body = match &body.kind {
            ExpressionKind::Return(Some(value)) => value,
            _ => body,
        };
        if let Some(chain) = self.chains.remove(&body.span) {
            self.function_chains
                .insert(function.name.name.clone(), chain);
        }
    }

    fn function(&mut self, function: &mut Function) {
        let saved = std::mem::take(&mut self.scopes);
        self.function_in_scope(function);
        self.scopes = saved;
    }

    fn function_in_scope(&mut self, function: &mut Function) {
        self.scopes.push(HashMap::default());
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
        self.scopes.push(HashMap::default());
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
                // A call of a function returning a query starts a chain
                // with the function's own (see `Chain::resolved`).
                if let ExpressionKind::Call { callee, .. } = &expression.kind
                    && let ExpressionKind::Name(name) = &callee.kind
                    && self.lookup(name).is_none()
                    && let Some(table) = self.functions.get(name).copied()
                {
                    let name = name.clone();
                    self.chains.insert(
                        expression.span,
                        Chain {
                            table,
                            condition: None,
                            order: Vec::new(),
                            from: Some(name),
                        },
                    );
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
                    self.scopes.push(HashMap::default());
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
                self.scopes.push(HashMap::default());
                self.bind(&variable.name, None);
                self.items.push(variable.name.clone());
                self.block(body);
                self.items.pop();
                self.scopes.pop();
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => self.block(block),
            ExpressionKind::With { bindings, body } => {
                self.scopes.push(HashMap::default());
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
        // `query.get()`: the only row of a query, unless a class with a
        // `get()` of its own is named here (a Redis key's value:
        // `Greeting.get()`, `Hits(page).get()`). Where the class is not
        // written, its `only#` calls its `get` (see [`add_only`]).
        let own = match &object.kind {
            ExpressionKind::Name(name) => self.own_get.contains(name),
            ExpressionKind::Call { callee, .. } => {
                matches!(&callee.kind, ExpressionKind::Name(name) if self.own_get.contains(name))
            }
            _ => false,
        };
        if method == "get" && arguments.is_empty() && !own {
            let span = expression.span;
            let object = (**object).clone();
            *expression = call(crate::sql::field(object, "only#", span), Vec::new(), span);
            return true;
        }
        // Calls that leave a query's conditions and order as they are keep
        // its chain going.
        if matches!(method.as_str(), "limit" | "skip" | "language")
            && let Some(chain) = self.chains.remove(&object.span)
        {
            self.chains.insert(expression.span, chain);
        }
        match method.as_str() {
            "filter" | "exclude" | "get" => self.rewrite_condition(expression, &method),
            "order_by" => self.rewrite_order(expression),
            "sum" | "average" | "minimum" | "maximum" | "values" => {
                self.rewrite_total(expression, &method)
            }
            "update" => self.rewrite_update(expression),
            "create_or_update" => self.check_key(expression),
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
        // A migration's `data` block may: Redis runs the SQL that `dst
        // migrations make` writes there.
        if !self.generator.historical[schema]
            && let [only] = self.generator.backends[schema][..]
            && !only.runs_sql()
        {
            let short = self.schemas()[schema].short.clone();
            self.errors.push(
                error(
                    &format!("`{method}` runs SQL, which {} has not got", only.title()),
                    span,
                )
                .with_label(format!("this database is on {}", only.title()))
                .with_help(format!("send a Redis command with `{short}.run([...])`")),
            );
            return None;
        }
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
        let Some(condition) = self.joined_condition(&condition, table, &mut parameters) else {
            return true;
        };
        let span = expression.span;
        let text = self.rendered(table.schema, span, |backend| backend.condition(&condition));
        let narrowed = if method == "exclude" {
            Condition::Not(Box::new(condition.clone()))
        } else {
            condition.clone()
        };
        let chain = match self.chains.remove(&receiver.span) {
            Some(mut chain) if chain.table == table => {
                chain.condition = Some(match chain.condition {
                    Some(earlier) => earlier.and(narrowed),
                    None => narrowed,
                });
                chain
            }
            _ => Chain {
                table,
                condition: Some(narrowed),
                order: Vec::new(),
                from: None,
            },
        };
        self.chains.insert(span, chain);
        let mut receiver = receiver;
        if receiver_is_table {
            receiver = name_expression(&self.table_info(table).class, receiver.span);
        }
        if method != "exclude"
            && let Some(site) = self.batch_site(&values[0], table, span)
        {
            let filtered = if receiver_is_table {
                call(field(receiver, "query#", span), Vec::new(), span)
            } else {
                receiver
            };
            let batched = call(
                field(filtered, "filter_batched#", span),
                vec![
                    text,
                    site.alternative,
                    Expression {
                        kind: ExpressionKind::List(parameters),
                        span,
                    },
                    integer_expression(site.place, span),
                    call(
                        name_expression("sql.sql_batch_of", span),
                        vec![site.object.clone()],
                        site.spans.0,
                    ),
                    call(
                        name_expression("sql.sql_column_of", span),
                        vec![site.object, string_expression(&site.field, span)],
                        site.spans.1,
                    ),
                    integer_expression(site.slot, span),
                    integer_expression(site.far, span),
                ],
                span,
            );
            *expression = if method == "get" {
                call(field(batched, "get#", span), Vec::new(), span)
            } else {
                batched
            };
            return true;
        }
        let rewritten = call(
            field(receiver, &format!("{method}#"), span),
            vec![
                text,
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

    /// A condition comparing a column of `table` with a field of a row
    /// (`Order.user_id == user.id`, among others joined with `&&`), or with
    /// the item of a loop (`Order.country == country`): the query is read
    /// for every row its row was read with, or every item, at once. Gives
    /// the condition with a list in the value's place, the place of the
    /// value among the condition's values, the row and its field, the
    /// query's slot in the rows' batch and the column's place in the table.
    fn batch_site(
        &mut self,
        condition: &Expression,
        table: TableId,
        span: Span,
    ) -> Option<BatchSite> {
        if self.reads_relation(condition) {
            return None;
        }
        // The comparisons joined with `&&`, each with a way to put another
        // in its place.
        fn terms(expression: &Expression, found: &mut Vec<Expression>) {
            if let ExpressionKind::Binary {
                operator: BinaryOperator::And,
                left,
                right,
            } = &expression.kind
            {
                terms(left, found);
                terms(right, found);
            } else {
                found.push(expression.clone());
            }
        }
        let mut found = Vec::new();
        terms(condition, &mut found);
        let info = self.table_info(table);
        let (term, column, column_side, object, field_name) = found.iter().find_map(|term| {
            let ExpressionKind::Binary {
                operator: BinaryOperator::Equal,
                left,
                right,
            } = &term.kind
            else {
                return None;
            };
            let column_of = |side: &Expression| match &side.kind {
                ExpressionKind::Field { object, field } => match &object.kind {
                    ExpressionKind::Name(name) if self.table_named(name) == Some(table) => info
                        .columns
                        .iter()
                        .position(|column| column.name == field.name),
                    _ => None,
                },
                _ => None,
            };
            let row_of = |side: &Expression| match &side.kind {
                ExpressionKind::Name(name) if self.items.contains(name) => {
                    Some((side.clone(), String::new()))
                }
                ExpressionKind::Field { object, field } => match &object.kind {
                    ExpressionKind::Name(name)
                        if self.table_named(name).is_none()
                            && self.database_named(name).is_none() =>
                    {
                        Some(((**object).clone(), field.name.clone()))
                    }
                    _ => None,
                },
                _ => None,
            };
            let (column, side, (object, field)) = match (column_of(left), row_of(right)) {
                (Some(column), Some(row)) => (column, (**left).clone(), row),
                _ => (column_of(right)?, (**right).clone(), row_of(left)?),
            };
            let kind = &info.columns[column];
            if kind.enumeration.is_some() || !matches!(kind.kind, Kind::Int | Kind::String) {
                return None;
            }
            Some((term.clone(), column, side, object, field))
        })?;
        // The condition again, a list of the rows' values in the term's place.
        let marker = "keys#batch";
        let listed = Expression {
            kind: ExpressionKind::Call {
                callee: Box::new(field(name_expression(marker, span), "contains", span)),
                arguments: vec![Argument {
                    name: None,
                    value: column_side,
                }],
            },
            span,
        };
        fn replace(expression: &Expression, term: &Expression, with: &Expression) -> Expression {
            if expression.span == term.span && *expression == *term {
                return with.clone();
            }
            match &expression.kind {
                ExpressionKind::Binary {
                    operator: BinaryOperator::And,
                    left,
                    right,
                } => Expression {
                    kind: ExpressionKind::Binary {
                        operator: BinaryOperator::And,
                        left: Box::new(replace(left, term, with)),
                        right: Box::new(replace(right, term, with)),
                    },
                    span: expression.span,
                },
                _ => expression.clone(),
            }
        }
        let alternative = replace(condition, &term, &listed);
        let mut parameters = Vec::new();
        let saved = self.errors.len();
        let condition = self.condition(&alternative, table, &mut parameters);
        self.errors.truncate(saved);
        let condition = condition?;
        let place = parameters
            .iter()
            .position(|parameter| mentions(parameter, marker))?;
        let text = self.rendered(table.schema, span, |backend| backend.condition(&condition));
        // Two slots: its rows, and how many there are.
        let first = self.generator.site_positions + self.generator.sites * 2;
        let slot = self.generator.take_slots(2);
        self.generator.batched.insert((table.schema, table.table));
        Some(BatchSite {
            alternative: text,
            place,
            object,
            field: field_name,
            slot,
            far: column,
            spans: (Span::at(first), Span::at(first + 1)),
        })
    }

    /// A model call's condition as SQL: joining the rows of the relations
    /// it reads, when it reads any.
    fn joined_condition(
        &mut self,
        expression: &Expression,
        table: TableId,
        parameters: &mut Vec<Expression>,
    ) -> Option<Condition> {
        if !self.reads_relation(expression) {
            return self.condition(expression, table, parameters);
        }
        self.joins = Some(Joins::default());
        let saved = self.qualifier.replace("j0".to_string());
        let inner = self.condition(expression, table, parameters);
        self.qualifier = saved;
        let joins = self.joins.take().expect("set above");
        let select = Select {
            joins: joins.joins,
            ..Select::new(
                vec![query::column(Some("j0"), "id")],
                Source::aliased(&self.table_info(table).sql, "j0"),
            )
        }
        .filter(inner?);
        Some(Condition::InSelect {
            value: query::column(None, "id"),
            select: Box::new(select),
        })
    }

    /// A string expression giving the text `render` gives for the
    /// backends of `schema`'s database: picked by its driver when they
    /// differ.
    fn rendered(
        &self,
        schema: usize,
        span: Span,
        render: impl Fn(&dyn Backend) -> String,
    ) -> Expression {
        let texts: Vec<String> = self.generator.backends[schema]
            .iter()
            .map(|backend| render(*backend))
            .collect();
        if texts.iter().all(|text| *text == texts[0]) {
            return string_expression(&texts[0], span);
        }
        let texts = texts
            .iter()
            .map(|text| string_expression(text, span))
            .collect();
        self.picked(schema, span, texts)
    }

    /// The one of `texts` (string expressions, one per backend of
    /// `schema`'s database) for the database's driver.
    fn picked(&self, schema: usize, span: Span, texts: Vec<Expression>) -> Expression {
        if texts.len() == 1 {
            return texts.into_iter().next().expect("one");
        }
        let backends = &self.generator.backends[schema];
        let list = |items: Vec<Expression>| Expression {
            kind: ExpressionKind::List(items),
            span,
        };
        let database = &self.generator.schemas[schema].name;
        call(
            name_expression("sql.pick", span),
            vec![
                call(
                    field(name_expression(database, span), "driver#", span),
                    Vec::new(),
                    span,
                ),
                list(
                    backends
                        .iter()
                        .map(|backend| string_expression(backend.driver(), span))
                        .collect(),
                ),
                list(texts),
            ],
            span,
        )
    }

    /// A Destrier condition as SQL, adding its values to `parameters`.
    fn condition(
        &mut self,
        expression: &Expression,
        table: TableId,
        parameters: &mut Vec<Expression>,
    ) -> Option<Condition> {
        if !self.mentions_column(expression) {
            // A plain Bool value of the program.
            let mut value = expression.clone();
            self.expression(&mut value);
            parameters.push(encode(value, Kind::Bool, false));
            return Some(Condition::Holds(Value::Parameter));
        }
        match &expression.kind {
            ExpressionKind::Binary {
                operator: operator @ (BinaryOperator::And | BinaryOperator::Or),
                left,
                right,
            } => {
                let left = Box::new(self.condition(left, table, parameters)?);
                let right = Box::new(self.condition(right, table, parameters)?);
                Some(if *operator == BinaryOperator::And {
                    Condition::And(left, right)
                } else {
                    Condition::Or(left, right)
                })
            }
            ExpressionKind::Unary {
                operator: UnaryOperator::Not,
                operand,
            } => {
                let inner = self.condition(operand, table, parameters)?;
                Some(Condition::Not(Box::new(inner)))
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } if matches!(
                operator,
                BinaryOperator::Less
                    | BinaryOperator::LessOrEqual
                    | BinaryOperator::Greater
                    | BinaryOperator::GreaterOrEqual
            ) && (self.is_distance(left) || self.is_distance(right)) =>
            {
                self.distance_comparison(expression, table, parameters)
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
                            return Some(Condition::compare(
                                self.qualified(&first),
                                comparison(*operator),
                                self.qualified(&second),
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
                let Some(path) = self
                    .column_path(object)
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
                        Some(Condition::IsTrue(name))
                    },
                    parameters,
                )
            }
            _ => self.unsupported(expression),
        }
    }

    fn unsupported(&mut self, expression: &Expression) -> Option<Condition> {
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
    ) -> Option<(&'a schema::TableColumn, Value)> {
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
                let outer = self.qualifier.clone().unwrap_or_else(|| info.sql.clone());
                let value = self.translated_value(table, column, &outer, Value::Parameter);
                Some((column, value))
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
    /// table name or alias) in `language`, else in the database's default
    /// language.
    fn translated_value(
        &self,
        table: TableId,
        column: &schema::TableColumn,
        outer: &str,
        language: Value,
    ) -> Value {
        let info = self.table_info(table);
        let schema = &self.schemas()[table.schema];
        let translation = &schema.tables[info.translation.expect("translated columns")].sql;
        let default = schema.languages.first().cloned().unwrap_or_default();
        let value = |language: Value| {
            Value::Select(Box::new(
                Select::new(
                    vec![query::column(Some("t"), &column.name)],
                    Source::aliased(translation, "t"),
                )
                .filter(
                    Condition::compare(
                        query::column(Some("t"), "row_id"),
                        Comparison::Equal,
                        query::column(Some(outer), "id"),
                    )
                    .and(Condition::compare(
                        query::column(Some("t"), "language"),
                        Comparison::Equal,
                        language,
                    )),
                ),
            ))
        };
        Value::Coalesce(vec![value(language), value(Value::Text(default))])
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
    ) -> Option<Condition> {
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
            let far = Select::new(
                vec![query::column(None, "id")],
                Source::table(&schema.tables[side.far].sql),
            )
            .filter(inner?);
            let link = Select::new(
                vec![query::column(None, &side.near_column)],
                Source::table(&schema.tables[side.link].sql),
            )
            .filter(Condition::InSelect {
                value: query::column(None, &side.far_column),
                select: Box::new(far),
            });
            return Some(Condition::InSelect {
                value: outer,
                select: Box::new(link),
            });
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
        let select = Select::new(
            vec![query::column(None, "id")],
            Source::table(&self.table_info(target).sql),
        )
        .filter(inner?);
        Some(Condition::InSelect {
            value: outer,
            select: Box::new(select),
        })
    }

    /// A column's name in a condition, with the alias of its rows when the
    /// condition joins relations.
    fn qualified(&self, column: &str) -> Value {
        query::column(self.qualifier.as_deref(), column)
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
    ) -> Option<Condition> {
        if self.joins.is_none() {
            return self.path_predicate(&path.root, &path.steps, last, parameters);
        }
        let mut table = path.root;
        let mut alias = "j0".to_string();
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
                    let link = format!("k{number}");
                    let next = format!("j{number}");
                    let schema = &self.generator.schemas[table.schema];
                    joins.joins.push(Join {
                        keep: true,
                        source: Source::aliased(&schema.tables[side.link].sql, &link),
                        on: Condition::compare(
                            query::column(Some(&link), &side.near_column),
                            Comparison::Equal,
                            query::column(Some(&alias), "id"),
                        ),
                    });
                    joins.joins.push(Join {
                        keep: true,
                        source: Source::aliased(&schema.tables[side.far].sql, &next),
                        on: Condition::compare(
                            query::column(Some(&next), "id"),
                            Comparison::Equal,
                            query::column(Some(&link), &side.far_column),
                        ),
                    });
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
            let id = query::column(Some(&alias), "id");
            if matches!(value.kind, ExpressionKind::None) {
                return Some(Condition::IsNull {
                    value: id,
                    negated: operator != BinaryOperator::Equal,
                });
            }
            let mut value = value.clone();
            self.expression(&mut value);
            let span = value.span;
            parameters.push(encode(field(value, "id", span), Kind::Int, false));
            return Some(Condition::compare(
                id,
                comparison(operator),
                Value::Parameter,
            ));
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
    ) -> Option<Condition> {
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
                BinaryOperator::Equal | BinaryOperator::NotEqual => Some(Condition::IsNull {
                    value: name,
                    negated: operator == BinaryOperator::NotEqual,
                }),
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
        Some(Condition::compare(
            name,
            comparison(operator),
            Value::Parameter,
        ))
    }

    /// `values.contains(User.age)`: the values as one list, which the query
    /// gives one `?` each.
    fn membership(
        &mut self,
        table: TableId,
        step: &Identifier,
        list: &Expression,
        parameters: &mut Vec<Expression>,
    ) -> Option<Condition> {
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
        let plain = matches!(&list.kind, ExpressionKind::Name(listed) if listed == "keys#batch");
        Some(Condition::InList {
            value: name,
            list: Value::Parameter,
            plain,
        })
    }

    fn method_predicate(
        &mut self,
        table: TableId,
        step: &Identifier,
        language: Option<&Expression>,
        method: &str,
        argument: Option<&Expression>,
        parameters: &mut Vec<Expression>,
    ) -> Option<Condition> {
        let (column, name) = self.column_text(table, step, language, parameters)?;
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
            "icontains" => ("%", "%"),
            "istarts_with" => ("", "%"),
            "iends_with" => ("%", ""),
            "is_empty" => {
                return Some(Condition::compare(
                    name,
                    Comparison::Equal,
                    Value::Text(String::new()),
                ));
            }
            _ => {
                self.errors.push(
                    Diagnostic::error(format!("the compiler cannot turn `{method}` into SQL"), step.span)
                        .with_label("in this condition")
                        .with_help("conditions may use `starts_with`, `ends_with`, `contains`, their `i` forms ignoring case (`istarts_with`, `iends_with`, `icontains`) and `is_empty` on String columns"),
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
        // Ignoring case as each backend does it (on SQLite, the runtime's
        // `lower`, which knows accented letters).
        Some(Condition::Like {
            value: name,
            pattern: Value::Parameter,
            ignore_case: method.starts_with('i'),
        })
    }

    // ----- Vector distances ----------------------------------------------

    /// Whether an expression is a distance of a column:
    /// `Doc.embedding.distance(v)`, `l2_distance` or `inner_product`.
    fn is_distance(&self, expression: &Expression) -> bool {
        matches!(&expression.kind, ExpressionKind::Call { callee, arguments }
            if arguments.len() == 1
                && matches!(&callee.kind, ExpressionKind::Field { object, field }
                    if query::Distance::from_method(&field.name).is_some()
                        && self.column_path(object).is_some_and(|path| !path.steps.is_empty())))
    }

    /// `Doc.embedding.distance(v)` as a value: the distance between the
    /// vector column and `v`, given as a parameter of the column's size.
    /// None when the expression is not a distance; Some(None) when it is
    /// one the compiler reported.
    fn distance_value(
        &mut self,
        expression: &Expression,
        parameters: &mut Vec<Expression>,
    ) -> Option<Option<(TableId, String, bool, Value)>> {
        if !self.is_distance(expression) {
            return None;
        }
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return None;
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return None;
        };
        let distance = query::Distance::from_method(&field.name)?;
        let path = self.column_path(object)?;
        let argument = &arguments[0];
        if path.steps.len() > 1 || path.language.is_some() || argument.name.is_some() {
            self.errors.push(
                Diagnostic::error(
                    "a distance is of a vector column of the table, with a vector",
                    expression.span,
                )
                .with_label("not a column of the table")
                .with_help("like `Doc.embedding.distance(vector)`"),
            );
            return Some(None);
        }
        let Some(column) = self.column_of(path.root, &path.steps[0]) else {
            return Some(None);
        };
        let Kind::Vector(size) = column.kind else {
            self.errors.push(
                Diagnostic::error(
                    format!("`{}` is for vector columns", field.name),
                    field.span,
                )
                .with_label(format!("column `{}` holds no vector", column.name))
                .with_help("declare one as `embedding: Vector(1536)`"),
            );
            return Some(None);
        };
        let name = column.name.clone();
        let optional = column.optional;
        let mut vector = argument.value.clone();
        self.expression(&mut vector);
        let span = vector.span;
        parameters.push(call(
            name_expression("sql.encode_vector_sized", span),
            vec![
                vector,
                Expression {
                    kind: ExpressionKind::Integer(i64::from(size)),
                    span,
                },
            ],
            span,
        ));
        let value = Value::Distance {
            column: Box::new(query::column(None, &name)),
            distance,
            vector: Box::new(Value::Parameter),
        };
        Some(Some((path.root, name, optional, value)))
    }

    /// `Doc.embedding.distance(v) < limit`.
    fn distance_comparison(
        &mut self,
        expression: &Expression,
        table: TableId,
        parameters: &mut Vec<Expression>,
    ) -> Option<Condition> {
        let ExpressionKind::Binary {
            operator,
            left,
            right,
        } = &expression.kind
        else {
            return None;
        };
        let (distance, limit, operator) = if self.is_distance(left) {
            (left, right, *operator)
        } else {
            let flipped = match operator {
                BinaryOperator::Less => BinaryOperator::Greater,
                BinaryOperator::LessOrEqual => BinaryOperator::GreaterOrEqual,
                BinaryOperator::Greater => BinaryOperator::Less,
                BinaryOperator::GreaterOrEqual => BinaryOperator::LessOrEqual,
                other => *other,
            };
            (right, left, flipped)
        };
        if self.mentions_column(limit) {
            self.errors.push(
                Diagnostic::error("a distance is compared with a number", limit.span)
                    .with_label("a column")
                    .with_help("like `Doc.embedding.distance(vector) < 0.3`"),
            );
            return None;
        }
        let (root, name, _, value) = self.distance_value(distance, parameters)??;
        if root != table {
            self.errors.push(
                Diagnostic::error("this column is not of the query's table", distance.span)
                    .with_label("of another table"),
            );
            return None;
        }
        let value = match value {
            Value::Distance {
                distance, vector, ..
            } => Value::Distance {
                column: Box::new(self.qualified(&name)),
                distance,
                vector,
            },
            other => other,
        };
        let mut limit = (**limit).clone();
        self.expression(&mut limit);
        parameters.push(encode(limit, Kind::Float, false));
        Some(Condition::compare(
            value,
            comparison(operator),
            Value::Parameter,
        ))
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
        let mut keys: Vec<OrderKey> = Vec::new();
        // The languages of translated columns, put in when the query runs:
        // splice `n` is `languages[n]`.
        let mut languages: Vec<Expression> = Vec::new();
        // The vectors of distances, bound when the query runs.
        let mut values: Vec<Expression> = Vec::new();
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
            // `Doc.embedding.distance(v)`: nearest first.
            if let Some(found) = self.distance_value(column, &mut values) {
                let Some((table, _, nullable, value)) = found else {
                    return true;
                };
                if root.is_some_and(|root| root != table) {
                    self.errors.push(
                        Diagnostic::error(
                            "these columns are of different tables",
                            argument.value.span,
                        )
                        .with_label("of another table"),
                    );
                    return true;
                }
                root = Some(table);
                keys.push(OrderKey {
                    value,
                    descending,
                    nullable,
                });
                continue;
            }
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
            let outer = info.sql.clone();
            let mut count = 0;
            let direct = if path.steps.len() == 1 && !translated {
                match self.direct_column(&path) {
                    Some(name) => Some(query::column(None, &name)),
                    None => return true,
                }
            } else {
                None
            };
            let Some(value) = direct.or_else(|| {
                self.order_through(
                    path.root,
                    &outer,
                    &path.steps,
                    path.language.as_ref(),
                    &mut count,
                    &mut languages,
                )
            }) else {
                return true;
            };
            keys.push(OrderKey {
                value,
                descending,
                nullable,
            });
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
        let on_table = matches!(&receiver.kind, ExpressionKind::Name(name) if self.table_named(name).is_some());
        let receiver = match &receiver.kind {
            ExpressionKind::Name(name) if self.table_named(name).is_some() => {
                name_expression(&self.table_info(table).class, receiver.span)
            }
            _ => receiver,
        };
        // The text, with the languages of translated columns put in when
        // the query runs.
        let schema = &self.schemas()[table.schema];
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
        let literals: Vec<Expression> = languages
            .into_iter()
            .map(|mut language| {
                self.expression(&mut language);
                call(
                    name_expression("sql.language_literal", span),
                    vec![language, known.clone()],
                    span,
                )
            })
            .collect();
        let text = if literals.is_empty() {
            self.rendered(table.schema, span, |backend| backend.order(&keys))
        } else {
            // Each backend's text, joined with the languages.
            let mut texts = Vec::new();
            for backend in self.generator.backends[table.schema].clone() {
                let (pieces, splices) = query::split_splices(&backend.order(&keys));
                let mut text = string_expression(&pieces[0], span);
                for (splice, piece) in splices.iter().zip(&pieces[1..]) {
                    for part in [literals[*splice].clone(), string_expression(piece, span)] {
                        text = Expression {
                            kind: ExpressionKind::Binary {
                                operator: BinaryOperator::Add,
                                left: Box::new(text),
                                right: Box::new(part),
                            },
                            span,
                        };
                    }
                }
                texts.push(text);
            }
            self.picked(table.schema, span, texts)
        };
        // A later `order_by` replaces an earlier one. The order of a query
        // kept in a variable is left out: its conditions are not known
        // here (a function's result is followed, see `Chain::resolved`).
        match self.chains.remove(&receiver.span) {
            Some(mut chain) if chain.table == table => {
                chain.order = keys.clone();
                self.chains.insert(span, chain);
            }
            _ if on_table => {
                self.chains.insert(
                    span,
                    Chain {
                        table,
                        condition: None,
                        order: keys.clone(),
                        from: None,
                    },
                );
            }
            _ => {}
        }
        let values = Expression {
            kind: ExpressionKind::List(values),
            span,
        };
        *expression = call(field(receiver, "order_by#", span), vec![text, values], span);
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
        languages: &mut Vec<Expression>,
    ) -> Option<Value> {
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
                languages.push(language.expect("checked").clone());
                let splice = Value::Splice(languages.len() - 1);
                return Some(self.translated_value(table, column, outer, splice));
            }
            let path = ColumnPath {
                root: table,
                steps: steps.to_vec(),
                language: None,
            };
            return self
                .direct_column(&path)
                .map(|name| query::column(Some(outer), &name));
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
        let alias = format!("o{count}");
        let link = query::column(Some(outer), &column.name);
        let target_sql = self.table_info(target).sql.clone();
        let inner = self.order_through(target, &alias, &steps[1..], language, count, languages)?;
        Some(Value::Select(Box::new(
            Select::new(vec![inner], Source::aliased(&target_sql, &alias)).filter(
                Condition::compare(query::column(Some(&alias), "id"), Comparison::Equal, link),
            ),
        )))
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
                assignments.push((column.name.clone(), sql));
                values.extend(parameters);
                continue;
            }
            assignments.push((column.name.clone(), Value::Parameter));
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
        let assignments = self.rendered(table.schema, span, |backend| {
            backend.assignments(&assignments)
        });
        *expression = call(
            field(receiver, "update#", span),
            vec![
                assignments,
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
    /// `Sale.sum(Sale.amount)`, `query.average(Sale.price * Sale.count)`,
    /// `Sale.values(Sale.country)`: worked out by the database. False when
    /// no column is named (a list's own `sum()`).
    /// `User.create_or_update(...)` finds the row by its unique column: an
    /// error when the table has not got exactly one.
    fn check_key(&mut self, expression: &Expression) -> bool {
        let ExpressionKind::Call { callee, .. } = &expression.kind else {
            return false;
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return false;
        };
        let ExpressionKind::Name(name) = &object.kind else {
            return false;
        };
        let Some(table) = self.table_named(name) else {
            return false;
        };
        let info = self.table_info(table);
        let (label, help) = if !info.translated.is_empty() {
            (
                format!("`{}` has translated columns", info.short),
                "find the row with `filter`, then `save` or `create` it".to_string(),
            )
        } else if info.only_key().is_some() {
            return false;
        } else if info.columns.iter().filter(|column| column.unique).count()
            + info.unique_together.len()
            == 1
        {
            (
                format!("what is unique in `{}` may be none", info.short),
                "rows without a value never match: find the row with `filter`, then `save` or `create` it".to_string(),
            )
        } else if info.columns.iter().any(|column| column.unique)
            || !info.unique_together.is_empty()
        {
            (
                format!("`{}` has several unique columns", info.short),
                "the row to update is found by its unique column, and here two rows could match: find it with `filter`, then `save` or `create` it".to_string(),
            )
        } else {
            (
                format!("`{}` has no unique column", info.short),
                "the row to update is found by its unique column: mark one, like `email: String unique`, or several together, like `unique (group, email)`".to_string(),
            )
        };
        self.errors.push(
            Diagnostic::error(
                "`create_or_update` cannot tell which row to update".to_string(),
                field.span,
            )
            .with_label(label)
            .with_help(help),
        );
        true
    }

    fn rewrite_total(&mut self, expression: &mut Expression, method: &str) -> bool {
        let ExpressionKind::Call { callee, arguments } = &expression.kind else {
            return false;
        };
        let ExpressionKind::Field { object, .. } = &callee.kind else {
            return false;
        };
        let span = expression.span;
        let receiver = (**object).clone();
        let on_table = matches!(&receiver.kind, ExpressionKind::Name(name) if self.table_named(name).is_some());
        let given: Vec<Expression> = arguments
            .iter()
            .map(|argument| argument.value.clone())
            .collect();
        let example = format!("for example `Sale.{method}(Sale.amount)`");
        let table = match self.condition_table(expression, &receiver, &given) {
            None => return true,
            Some(Some(table)) => table,
            Some(None) if on_table => {
                self.errors.push(
                    Diagnostic::error(format!("`{method}` takes a column of the table"), span)
                        .with_label("no column here")
                        .with_help(example),
                );
                return true;
            }
            Some(None) => return false,
        };
        let [value] = given.as_slice() else {
            self.errors.push(
                Diagnostic::error(format!("`{method}` takes one value"), span)
                    .with_label(format!("given {}", given.len()))
                    .with_help(example),
            );
            return true;
        };
        // The column, or the first one of a value computed from several.
        let mut parameters = Vec::new();
        let errors = self.errors.len();
        let info = self.table_info(table);
        let single = self
            .column_path(value)
            .filter(|path| path.steps.len() == 1 && path.language.is_none())
            .and_then(|path| info.column(&path.steps[0].name));
        let (kind, computed) = match single {
            Some(column) if column.enumeration.is_none() => {
                (column.kind, Some(query::column(None, &column.name)))
            }
            Some(_) => {
                self.errors.push(
                    Diagnostic::error(format!("`{method}` of an enum's values"), value.span)
                        .with_label("this column holds an enum"),
                );
                return true;
            }
            None => {
                let kind = self.first_kind(value, table).unwrap_or(Kind::Int);
                (kind, self.update_value(value, table, kind, &mut parameters))
            }
        };
        for error in &mut self.errors[errors..] {
            for text in std::iter::once(&mut error.message).chain(&mut error.help) {
                *text = text
                    .replace("an update can", &format!("`{method}` can"))
                    .replace("an `update`", &format!("`{method}`"));
            }
        }
        let Some(computed) = computed else {
            return true;
        };
        let total = Total::from_method(method);
        let fits = match (total, kind) {
            (Some(Total::Sum | Total::Average), Kind::Int | Kind::Float | Kind::Decimal(_)) => true,
            (Some(Total::Sum | Total::Average), _) => false,
            (
                _,
                Kind::Int
                | Kind::Float
                | Kind::String
                | Kind::Date
                | Kind::Instant
                | Kind::Decimal(_),
            ) => true,
            _ => false,
        };
        if !fits {
            self.errors.push(
                Diagnostic::error(
                    format!("`{method}` does not take {} values", kind.destrier()),
                    value.span,
                )
                .with_label(match total {
                    Some(Total::Sum | Total::Average) => "not a number",
                    _ => "values without an order",
                }),
            );
            return true;
        }
        self.generator.totalled.insert((table.schema, table.table));
        let text = self.rendered(table.schema, span, |backend| backend.value(&computed));
        let receiver = if on_table {
            call(
                field(
                    name_expression(&self.table_info(table).class, receiver.span),
                    "query#",
                    span,
                ),
                Vec::new(),
                span,
            )
        } else {
            receiver
        };
        let values = Expression {
            kind: ExpressionKind::List(parameters),
            span,
        };
        let name = match kind {
            Kind::Float => "float",
            Kind::String => "string",
            Kind::Date => "date",
            Kind::Instant => "instant",
            Kind::Decimal(_) => "decimal",
            _ => "int",
        };
        let (rows, reader) = match total {
            Some(total) => {
                let function =
                    self.rendered(table.schema, span, |backend| backend.total(total, kind));
                let slot = self.generator.take_slots(1);
                let slot = integer_expression(slot, span);
                let reader = match total {
                    Total::Sum => format!("sql.sum_{name}"),
                    Total::Average => "sql.one_float".to_string(),
                    Total::Minimum | Total::Maximum => format!("sql.one_{name}"),
                };
                let arguments = vec![function, text, values, slot];
                (
                    call(field(receiver, "total#", span), arguments, span),
                    reader,
                )
            }
            None => (
                call(field(receiver, "values#", span), vec![text, values], span),
                format!("sql.values_{name}"),
            ),
        };
        let mut arguments = vec![rows];
        if let Kind::Decimal(places) = kind
            && reader.ends_with("_decimal")
        {
            arguments.push(integer_expression(places as usize, span));
        }
        *expression = call(name_expression(&reader, span), arguments, span);
        true
    }

    /// The kind of the first column of `table` a value is computed from.
    fn first_kind(&self, expression: &Expression, table: TableId) -> Option<Kind> {
        if let Some(path) = self.column_path(expression)
            && let Some(step) = path.steps.first()
        {
            return Some(self.table_info(table).column(&step.name)?.kind);
        }
        match &expression.kind {
            ExpressionKind::Binary { left, right, .. } => self
                .first_kind(left, table)
                .or_else(|| self.first_kind(right, table)),
            ExpressionKind::Unary { operand, .. } => self.first_kind(operand, table),
            _ => None,
        }
    }

    /// An `update` value computed from the row's columns, as SQL of the
    /// column's kind: `Book.copies - 1` is `("copies" - ?)`. Columns are the
    /// table's own, required ones; values of the program become parameters.
    fn update_value(
        &mut self,
        expression: &Expression,
        table: TableId,
        kind: Kind,
        parameters: &mut Vec<Expression>,
    ) -> Option<Value> {
        if !self.mentions_column(expression) {
            let mut value = expression.clone();
            self.expression(&mut value);
            parameters.push(encode(value, kind, false));
            return Some(Value::Parameter);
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
            return Some(query::column(None, &column.name));
        }
        match &expression.kind {
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let symbol = match (operator, kind) {
                    (BinaryOperator::Add, Kind::String) => Arithmetic::Concatenate,
                    (BinaryOperator::Add, Kind::Int | Kind::Float) => Arithmetic::Add,
                    (BinaryOperator::Subtract, Kind::Int | Kind::Float) => Arithmetic::Subtract,
                    (BinaryOperator::Multiply, Kind::Int | Kind::Float) => Arithmetic::Multiply,
                    (BinaryOperator::Add, Kind::Decimal(_)) => Arithmetic::Add,
                    (BinaryOperator::Subtract, Kind::Decimal(_)) => Arithmetic::Subtract,
                    // A price by a count: the other side is an Int.
                    (BinaryOperator::Multiply, Kind::Decimal(_)) => Arithmetic::Multiply,
                    (BinaryOperator::Divide, Kind::Float) => Arithmetic::Divide,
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
                let (mut left_kind, mut right_kind) = (kind, kind);
                if matches!(kind, Kind::Decimal(_)) && symbol == Arithmetic::Multiply {
                    if self.first_kind(left, table) == Some(kind) {
                        right_kind = Kind::Int;
                    } else {
                        left_kind = Kind::Int;
                    }
                }
                let left = self.update_value(left, table, left_kind, parameters)?;
                let right = self.update_value(right, table, right_kind, parameters)?;
                let computed = Value::Operation {
                    left: Box::new(left),
                    operator: symbol,
                    right: Box::new(right),
                };
                // Some databases compute with Floats: 0.1 + 0.2 is put back
                // on its digits.
                Some(match kind {
                    Kind::Decimal(places) => Value::Round(Box::new(computed), places),
                    _ => computed,
                })
            }
            ExpressionKind::Unary {
                operator: UnaryOperator::Negate,
                operand,
            } if matches!(kind, Kind::Int | Kind::Float | Kind::Decimal(_)) => {
                let operand = self.update_value(operand, table, kind, parameters)?;
                Some(Value::Negate(Box::new(operand)))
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

fn comparison(operator: BinaryOperator) -> Comparison {
    match operator {
        BinaryOperator::NotEqual => Comparison::NotEqual,
        BinaryOperator::Less => Comparison::Less,
        BinaryOperator::LessOrEqual => Comparison::LessOrEqual,
        BinaryOperator::Greater => Comparison::Greater,
        BinaryOperator::GreaterOrEqual => Comparison::GreaterOrEqual,
        _ => Comparison::Equal,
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
