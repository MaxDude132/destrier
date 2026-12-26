//! Migrations: the history of a declared database's schema.
//!
//! The files in `migrations/Shop/` next to the file declaring `database
//! Shop` hold one `migration Shop { ... }` each, applied in the order of
//! their names. Each is a list of steps (`create table`, `add User.nick:
//! String?`, `rename User.name to full_name`, `destructive drop User.age`...)
//! and an optional `data { ... }` block of Destrier that runs with the tables
//! as they are after the steps.
//!
//! The compiler replays the steps from an empty schema: what the schema is
//! after each file, and the SQL that takes a database there, for SQLite and
//! for Postgres. The schema after the last file must be the one declared.
//!
//! - Postgres changes tables in place (`ALTER TABLE ... ADD COLUMN`, ...).
//! - SQLite compares the text of each table as SQLite keeps it, so a table
//!   that changes is built again: a new table with the new text, the rows
//!   copied over, the old table dropped and the new one renamed.
//! - On both, the views and triggers are dropped before the tables change
//!   and created again after.

use super::backend::BACKENDS;
use super::schema::{self, Schema};
use crate::diagnostic::Diagnostic;
use crate::source::Span;
use crate::syntax::*;
use std::path::PathBuf;

/// What the program knows of one database's migrations.
#[derive(Clone, Debug, PartialEq)]
pub struct DatabaseMigrations {
    /// The database's full name in the merged program.
    pub database: String,
    /// Its name as written: `Shop`. Migrations are recorded under it.
    pub short: String,
    pub folder: PathBuf,
    pub files: Vec<MigrationFile>,
    /// `migrate on open` in the declaration.
    pub on_open: bool,
    /// Whether the program applies the migrations: `migrate on open`, or a
    /// program built by `dst migrate`.
    pub run: bool,
    /// Whether applying them prints what it does (`dst migrate`).
    pub report: bool,
    /// The declaration, as written (before names were made full).
    pub declared: Database,
    /// The schema the files lead to, in the same form.
    pub state: Database,
    /// The schema after the first file and after the last, as the runtime
    /// takes them (see [`Schema::creation`]).
    pub first: String,
    pub last: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MigrationFile {
    /// The file's name without `.dst`: `0002_add_nickname`.
    pub name: String,
    /// The statements that apply it, for each backend in the order of
    /// [`BACKENDS`].
    pub statements: Vec<Vec<String>>,
    /// The full name of the function holding its `data` block.
    pub data: Option<String>,
    /// The file's module: `migrations.Shop.0002_add_nickname`.
    pub module: String,
}

/// The name of the function a migration's `data` block becomes.
pub const DATA_FUNCTION: &str = "data#";

/// `fun data#() -> Unit ! sql.SqlError { block }`.
pub fn data_function(mut body: Block) -> Function {
    let span = body.span;
    // The block is run for what it does: a `for` at its end is a statement.
    body.statements.push(Statement::Expression(Expression {
        kind: ExpressionKind::Unit,
        span: Span::new(span.end, span.end),
    }));
    let named = |name: &str| TypeExpression {
        kind: TypeKind::Named {
            name: Identifier {
                name: name.to_string(),
                span,
            },
            arguments: Vec::new(),
        },
        span,
    };
    Function {
        name: Identifier {
            name: DATA_FUNCTION.to_string(),
            span,
        },
        type_parameters: Vec::new(),
        parameters: Vec::new(),
        return_type: Some(TypeExpression {
            kind: TypeKind::Fallible {
                success: Box::new(named("Unit")),
                error: Box::new(named("sql.SqlError")),
            },
            span,
        }),
        body,
        span,
    }
}

/// One file's replay: the statements that apply it, for each backend in
/// the order of [`BACKENDS`].
pub struct Replayed {
    pub statements: Vec<Vec<String>>,
}

/// What one migration file changes, the same for every kind of database,
/// which each [`crate::sql::backend::Backend`] turns into its statements.
pub struct Change<'a> {
    /// The schema the file starts from and the one it ends with.
    pub start: &'a Schema,
    pub end: &'a Schema,
    /// Each step, with the schema before it and the one after it.
    pub steps: Vec<(Schema, Schema, &'a MigrationStep)>,
    /// The tables of the end schema, followed back through the steps.
    pub followed: Vec<Followed>,
    pub links: LinkTables,
}

/// A table being followed through a file's steps: its name now, its name
/// when the file started (none for a table the file creates), and its
/// columns the same way, by field name.
#[derive(Clone)]
pub struct Followed {
    pub name: String,
    pub origin: Option<String>,
    pub columns: Vec<(String, Option<String>)>,
}

/// An empty database named like `database`, to replay migrations from.
pub fn empty_state(database: &Database) -> Database {
    Database {
        name: database.name.clone(),
        location: database.location.clone(),
        members: Vec::new(),
        migrate_on_open: None,
        // The languages are the declaration's: migrations never change them.
        languages: database.languages.clone(),
        span: database.span,
    }
}

fn table_position(state: &Database, name: &str) -> Option<usize> {
    state.members.iter().position(
        |member| matches!(member, DatabaseMember::Table(table) if table.name.name == name),
    )
}

fn table_mut<'a>(state: &'a mut Database, name: &Identifier) -> Result<&'a mut Table, Diagnostic> {
    match table_position(state, &name.name) {
        Some(index) => match &mut state.members[index] {
            DatabaseMember::Table(table) => Ok(table),
            _ => unreachable!("found as a table"),
        },
        None => Err(Diagnostic::error(
            format!("the database has no table `{}` at this point", name.name),
            name.span,
        )
        .with_label("not one of its tables")),
    }
}

fn column_position(table: &Table, name: &str) -> Option<usize> {
    table
        .columns
        .iter()
        .position(|column| column.field.name.name == name)
}

/// The name a column's type refers to, without `?`: `Int`, `User`.
pub fn base_type_name(type_expression: &TypeExpression) -> Option<&str> {
    let base = match &type_expression.kind {
        TypeKind::Optional(inner) => inner.as_ref(),
        _ => type_expression,
    };
    match &base.kind {
        TypeKind::Named { name, arguments } if arguments.is_empty() => Some(&name.name),
        // A many-to-many relation: the table of its rows.
        _ => schema::relation_target(base),
    }
}

/// The `T` of a `Translated<T>` column's type.
pub fn translated_inner(type_expression: &TypeExpression) -> Option<&TypeExpression> {
    match &type_expression.kind {
        TypeKind::Named { name, arguments }
            if matches!(name.name.as_str(), "Translated" | "sql.Translated") =>
        {
            match arguments.as_slice() {
                [inner] => Some(inner),
                _ => None,
            }
        }
        _ => None,
    }
}

fn member_name(member: &DatabaseMember) -> &Identifier {
    match member {
        DatabaseMember::Table(table) => &table.name,
        DatabaseMember::Listed(name) => name,
        DatabaseMember::View(view) => &view.name,
        DatabaseMember::Trigger(trigger) => &trigger.name,
        DatabaseMember::Key(key) => &key.name,
    }
}

/// Renames the type `from` to `to` where columns refer to it.
fn rename_references(state: &mut Database, from: &str, to: &str) {
    for member in &mut state.members {
        match member {
            DatabaseMember::Table(table) => {
                for column in &mut table.columns {
                    rename_type(&mut column.field.type_expression, from, to);
                    if let Some(through) = &mut column.through
                        && through.name == from
                    {
                        through.name = to.to_string();
                    }
                }
            }
            DatabaseMember::Trigger(trigger) => {
                if trigger.table.name == from {
                    trigger.table.name = to.to_string();
                }
            }
            DatabaseMember::View(_) | DatabaseMember::Listed(_) | DatabaseMember::Key(_) => {}
        }
    }
}

fn rename_type(type_expression: &mut TypeExpression, from: &str, to: &str) {
    match &mut type_expression.kind {
        TypeKind::Optional(inner) => rename_type(inner, from, to),
        TypeKind::Named { name, .. } if name.name == from => name.name = to.to_string(),
        TypeKind::Named { name, arguments } if name.name == "List" => {
            for argument in arguments {
                rename_type(argument, from, to);
            }
        }
        _ => {}
    }
}

/// Applies one step to `state`.
fn apply(state: &mut Database, step: &MigrationStep) -> Result<(), Diagnostic> {
    match &step.kind {
        StepKind::CreateTable(table) => {
            if let Some(member) = state
                .members
                .iter()
                .find(|member| member_name(member).name == table.name.name)
            {
                return Err(Diagnostic::error(
                    format!("the database already has `{}`", table.name.name),
                    table.name.span,
                )
                .with_label("created again here")
                .with_related(member_name(member).span, "created here"));
            }
            state.members.push(DatabaseMember::Table(table.clone()));
        }
        StepKind::DropTable(name) => {
            table_mut(state, name)?;
            for member in &state.members {
                match member {
                    DatabaseMember::Table(other) if other.name.name != name.name => {
                        if let Some(column) = other.columns.iter().find(|column| {
                            base_type_name(&column.field.type_expression) == Some(&name.name)
                                || column
                                    .through
                                    .as_ref()
                                    .is_some_and(|through| through.name == name.name)
                        }) {
                            return Err(Diagnostic::error(
                                format!(
                                    "`{}.{}` still refers to `{}`",
                                    other.name.name, column.field.name.name, name.name
                                ),
                                name.span,
                            )
                            .with_label("dropped here")
                            .with_help("drop or change that column in an earlier step"));
                        }
                    }
                    DatabaseMember::Trigger(trigger) if trigger.table.name == name.name => {
                        return Err(Diagnostic::error(
                            format!("trigger `{}` is on `{}`", trigger.name.name, name.name),
                            name.span,
                        )
                        .with_label("dropped here")
                        .with_help(format!(
                            "drop the trigger first: `drop trigger {}`",
                            trigger.name.name
                        )));
                    }
                    _ => {}
                }
            }
            let index = table_position(state, &name.name).expect("checked above");
            state.members.remove(index);
        }
        StepKind::RenameTable { from, to } => {
            table_mut(state, from)?;
            if state
                .members
                .iter()
                .any(|member| member_name(member).name == to.name)
            {
                return Err(Diagnostic::error(
                    format!("the database already has `{}`", to.name),
                    to.span,
                )
                .with_label("taken"));
            }
            table_mut(state, from)?.name.name = to.name.clone();
            rename_references(state, &from.name, &to.name);
        }
        StepKind::AddColumn {
            table,
            column,
            after,
        } => {
            let found = table_mut(state, table)?;
            if column_position(found, &column.field.name.name).is_some()
                || column.field.name.name == "id"
            {
                return Err(Diagnostic::error(
                    format!(
                        "table `{}` already has a column `{}`",
                        table.name, column.field.name.name
                    ),
                    column.field.name.span,
                )
                .with_label("added again here"));
            }
            let at = match after {
                None => found.columns.len(),
                Some(after) if after.name == "id" => 0,
                Some(after) => match column_position(found, &after.name) {
                    Some(index) => index + 1,
                    None => {
                        return Err(Diagnostic::error(
                            format!("table `{}` has no column `{}`", table.name, after.name),
                            after.span,
                        )
                        .with_label("not one of its columns"));
                    }
                },
            };
            found.columns.insert(at, column.clone());
        }
        StepKind::DropColumn { table, column } => {
            let found = table_mut(state, table)?;
            let Some(index) = column_position(found, &column.name) else {
                return Err(no_column(table, column));
            };
            if let Some(key) = found
                .unique
                .iter()
                .find(|key| key.columns.iter().any(|name| name.name == column.name))
            {
                return Err(Diagnostic::error(
                    format!(
                        "`{}.{}` is unique together with other columns",
                        table.name, column.name
                    ),
                    column.span,
                )
                .with_label("dropped here")
                .with_help(format!(
                    "drop that first: `drop unique {} {}`",
                    table.name,
                    key.text()
                )));
            }
            found.columns.remove(index);
        }
        StepKind::RenameColumn { table, from, to } => {
            let found = table_mut(state, table)?;
            let Some(index) = column_position(found, &from.name) else {
                return Err(no_column(table, from));
            };
            if column_position(found, &to.name).is_some() || to.name == "id" {
                return Err(Diagnostic::error(
                    format!("table `{}` already has a column `{}`", table.name, to.name),
                    to.span,
                )
                .with_label("taken"));
            }
            found.columns[index].field.name.name = to.name.clone();
            for name in found.unique.iter_mut().flat_map(|key| &mut key.columns) {
                if name.name == from.name {
                    name.name = to.name.clone();
                }
            }
        }
        StepKind::MoveColumn {
            table,
            column,
            after,
        } => {
            let found = table_mut(state, table)?;
            let Some(index) = column_position(found, &column.name) else {
                return Err(no_column(table, column));
            };
            let moved = found.columns.remove(index);
            let at = if after.name == "id" {
                0
            } else {
                match column_position(found, &after.name) {
                    Some(index) => index + 1,
                    None => return Err(no_column(table, after)),
                }
            };
            found.columns.insert(at, moved);
        }
        StepKind::ChangeColumn { table, column } => {
            let found = table_mut(state, table)?;
            let Some(index) = column_position(found, &column.field.name.name) else {
                return Err(no_column(table, &column.field.name));
            };
            let old = &found.columns[index];
            let relation =
                |column: &Column| schema::relation_target(&column.field.type_expression).is_some();
            if relation(old) || relation(column) {
                let same = relation(old) == relation(column)
                    && base_type_name(&old.field.type_expression)
                        == base_type_name(&column.field.type_expression)
                    && old.through.as_ref().map(|through| &through.name)
                        == column.through.as_ref().map(|through| &through.name);
                if !same {
                    return Err(Diagnostic::error(
                        format!(
                            "`change` keeps what a relation links: `{}` is changed here",
                            column.field.name.name
                        ),
                        column.field.type_expression.span,
                    )
                    .with_label("a different relation")
                    .with_help("drop the relation and add the new one; `dst migrations make` writes these steps"));
                }
            }
            let before = base_type_name(&found.columns[index].field.type_expression);
            let after = base_type_name(&column.field.type_expression);
            fn translated(type_expression: &TypeExpression) -> Option<Option<&str>> {
                translated_inner(type_expression).map(base_type_name)
            }
            if before != after
                || translated(&found.columns[index].field.type_expression)
                    != translated(&column.field.type_expression)
            {
                return Err(Diagnostic::error(
                    format!(
                        "`change` keeps a column's type: `{}` holds {}",
                        column.field.name.name,
                        before.unwrap_or("something else")
                    ),
                    column.field.type_expression.span,
                )
                .with_label("a different type")
                .with_help(
                    "add a new column, copy the values in a `data` step, then drop the old \
                     column and rename the new one; `dst migrations make` writes these steps",
                ));
            }
            found.columns[index] = column.clone();
        }
        // (Its columns are looked at with the schema it gives.)
        StepKind::AddUnique { table, key } => {
            table_mut(state, table)?.unique.push(key.clone());
        }
        StepKind::DropUnique { table, key } => {
            let found = table_mut(state, table)?;
            let Some(index) = found.unique.iter().position(|kept| kept.same(key)) else {
                return Err(Diagnostic::error(
                    format!(
                        "table `{}` has no `unique {}` at this point",
                        table.name,
                        key.text()
                    ),
                    key.span,
                )
                .with_label("not unique together"));
            };
            found.unique.remove(index);
        }
        StepKind::CreateView(view) => {
            if state
                .members
                .iter()
                .any(|member| member_name(member).name == view.name.name)
            {
                return Err(Diagnostic::error(
                    format!("the database already has `{}`", view.name.name),
                    view.name.span,
                )
                .with_label("created again here"));
            }
            state.members.push(DatabaseMember::View(view.clone()));
        }
        StepKind::DropView(name) => {
            let Some(index) = state.members.iter().position(
                |member| matches!(member, DatabaseMember::View(view) if view.name.name == name.name),
            ) else {
                return Err(Diagnostic::error(
                    format!("the database has no view `{}` at this point", name.name),
                    name.span,
                )
                .with_label("not one of its views"));
            };
            state.members.remove(index);
        }
        StepKind::CreateTrigger(trigger) => {
            if state.members.iter().any(|member| {
                matches!(member, DatabaseMember::Trigger(other) if other.name.name == trigger.name.name)
            }) {
                return Err(Diagnostic::error(
                    format!("the database already has a trigger `{}`", trigger.name.name),
                    trigger.name.span,
                )
                .with_label("created again here"));
            }
            state.members.push(DatabaseMember::Trigger(trigger.clone()));
        }
        StepKind::DropTrigger(name) => {
            let Some(index) = state.members.iter().position(|member| {
                matches!(member, DatabaseMember::Trigger(trigger) if trigger.name.name == name.name)
            }) else {
                return Err(Diagnostic::error(
                    format!("the database has no trigger `{}` at this point", name.name),
                    name.span,
                )
                .with_label("not one of its triggers"));
            };
            state.members.remove(index);
        }
    }
    Ok(())
}

fn no_column(table: &Identifier, column: &Identifier) -> Diagnostic {
    Diagnostic::error(
        format!(
            "table `{}` has no column `{}` at this point",
            table.name, column.name
        ),
        column.span,
    )
    .with_label("not one of its columns")
}

/// The schema of a state, with the problems reported at `span` when the
/// steps left it inconsistent.
fn read_state(state: &Database, span: Span) -> Result<Schema, Vec<Diagnostic>> {
    schema::read(state).map_err(|problems| {
        problems
            .into_iter()
            .map(|problem| problem.with_related(span, "after this step"))
            .collect()
    })
}

/// Applies the steps of one file to `state`, giving the SQL for each kind
/// of database.
pub fn replay(state: &mut Database, migration: &Migration) -> Result<Replayed, Vec<Diagnostic>> {
    let mut errors = Vec::new();
    for step in &migration.steps {
        match (step.kind.is_destructive(), step.destructive) {
            (true, None) => errors.push(
                Diagnostic::error("this step throws data away", step.span)
                    .with_label("drops what it holds")
                    .with_help(
                        "mark it `destructive` to say that is meant: `destructive drop ...`",
                    ),
            ),
            (false, Some(span)) => errors.push(
                Diagnostic::error("only dropping a table or a column is destructive", span)
                    .with_label("this step keeps the data"),
            ),
            _ => {}
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let start = read_state(state, migration.span)?;
    let mut followed: Vec<Followed> = state
        .members
        .iter()
        .filter_map(|member| match member {
            DatabaseMember::Table(table) => Some(Followed {
                name: table.name.name.clone(),
                origin: Some(table.name.name.clone()),
                columns: table
                    .columns
                    .iter()
                    .map(|column| {
                        (
                            column.field.name.name.clone(),
                            Some(column.field.name.name.clone()),
                        )
                    })
                    .collect(),
            }),
            _ => None,
        })
        .collect();
    let mut steps = Vec::new();
    let mut before = start.clone();
    for step in &migration.steps {
        apply(state, step).map_err(|problem| vec![problem])?;
        let after = read_state(state, step.span)?;
        follow(&mut followed, step);
        steps.push((before, after.clone(), step));
        before = after;
    }
    let end = before;
    if steps.is_empty() {
        return Ok(Replayed {
            statements: vec![Vec::new(); BACKENDS.len()],
        });
    }
    let links = link_tables(&start, &end, &followed);
    let change = Change {
        start: &start,
        end: &end,
        steps,
        followed,
        links,
    };
    Ok(Replayed {
        statements: BACKENDS
            .iter()
            .map(|backend| backend.migration(&change))
            .collect(),
    })
}

fn follow(followed: &mut Vec<Followed>, step: &MigrationStep) {
    let find = |followed: &mut Vec<Followed>, name: &str| {
        followed.iter_mut().position(|table| table.name == name)
    };
    match &step.kind {
        StepKind::CreateTable(table) => followed.push(Followed {
            name: table.name.name.clone(),
            origin: None,
            columns: table
                .columns
                .iter()
                .map(|column| (column.field.name.name.clone(), None))
                .collect(),
        }),
        StepKind::DropTable(name) => {
            if let Some(index) = find(followed, &name.name) {
                followed.remove(index);
            }
        }
        StepKind::RenameTable { from, to } => {
            if let Some(index) = find(followed, &from.name) {
                followed[index].name = to.name.clone();
            }
        }
        StepKind::AddColumn { table, column, .. } => {
            if let Some(index) = find(followed, &table.name) {
                followed[index]
                    .columns
                    .push((column.field.name.name.clone(), None));
            }
        }
        StepKind::DropColumn { table, column } => {
            if let Some(index) = find(followed, &table.name) {
                followed[index]
                    .columns
                    .retain(|(name, _)| *name != column.name);
            }
        }
        StepKind::RenameColumn { table, from, to } => {
            if let Some(index) = find(followed, &table.name) {
                for (name, _) in &mut followed[index].columns {
                    if *name == from.name {
                        *name = to.name.clone();
                    }
                }
            }
        }
        _ => {}
    }
}

/// The SQL name of the column a field gives: `user_id` for `user: User`.
pub fn sql_column<'a>(table: &'a schema::Table, field: &str) -> Option<&'a schema::TableColumn> {
    table.columns.iter().find(|column| {
        column.name == field && column.reference.is_none()
            || column
                .reference
                .as_ref()
                .is_some_and(|reference| reference.name == field)
    })
}

pub fn schema_table<'a>(schema: &'a Schema, short: &str) -> Option<(usize, &'a schema::Table)> {
    schema
        .tables
        .iter()
        .enumerate()
        .find(|(_, table)| table.short == short)
}

/// What a file does to the link tables made for relations, which its
/// steps do not name: those of relations dropped are dropped first, those of
/// relations added are made last, and those whose tables or columns were
/// renamed follow them.
pub struct LinkTables {
    /// The SQL names of the link tables to drop, before the steps.
    pub dropped: Vec<String>,
    /// The link tables of the schema the file ends with, in order.
    pub links: Vec<Link>,
}

pub enum Link {
    /// A link table to make: its index in the end schema.
    Made(usize),
    /// A link table kept: its index in the start schema, then in the end.
    Kept { old: usize, new: usize },
}

fn link_tables(start: &Schema, end: &Schema, followed: &[Followed]) -> LinkTables {
    let mut links = LinkTables {
        dropped: Vec::new(),
        links: Vec::new(),
    };
    let mut kept = Vec::new();
    for (index, table) in end.tables.iter().enumerate() {
        let Some(relation) = table.made_for.map(|relation| &end.relations[relation]) else {
            continue;
        };
        // The relation as it was named when the file started.
        let owner = &end.tables[relation.owner].short;
        let origin = followed
            .iter()
            .find(|follow| follow.name == *owner)
            .and_then(|follow| {
                let table = follow.origin.as_ref()?;
                let field = follow
                    .columns
                    .iter()
                    .find(|(name, _)| *name == relation.name)?
                    .1
                    .as_ref()?;
                Some((table.clone(), field.clone()))
            });
        let old = origin.and_then(|(table, field)| {
            start.tables.iter().position(|old| {
                old.made_for.is_some_and(|made| {
                    let old_relation = &start.relations[made];
                    start.tables[old_relation.owner].short == table && old_relation.name == field
                })
            })
        });
        match old {
            None => links.links.push(Link::Made(index)),
            Some(old) => {
                kept.push(old);
                links.links.push(Link::Kept { old, new: index });
            }
        }
    }
    for (index, table) in start.tables.iter().enumerate() {
        if table.made_for.is_some() && !kept.contains(&index) {
            links.dropped.push(table.sql.clone());
        }
    }
    links
}

/// The error for a declared schema that its migrations do not lead to.
pub fn difference(
    declared: &str,
    migrated: &str,
    span: Span,
    folder: &std::path::Path,
) -> Diagnostic {
    let statements = |creation: &str| -> Vec<String> {
        creation
            .split('\x1e')
            .next()
            .unwrap_or("")
            .split('\x1f')
            .filter(|statement| !statement.is_empty())
            .map(str::to_string)
            .collect()
    };
    let wanted = statements(declared);
    let have = statements(migrated);
    let mut diagnostic = Diagnostic::error(
        format!(
            "the schema declared here is not the one its migrations in `{}` lead to",
            crate::source::shown_path(folder)
        ),
        span,
    )
    .with_label("changed since the last migration");
    if let Some(missing) = wanted.iter().find(|statement| !have.contains(statement)) {
        diagnostic = diagnostic.with_help(format!("the migrations do not make `{missing}`"));
    } else if let Some(extra) = have.iter().find(|statement| !wanted.contains(statement)) {
        diagnostic = diagnostic.with_help(format!(
            "the migrations make `{extra}`, which is not declared"
        ));
    }
    diagnostic.with_help("write a migration for the change with `dst migrations make <file.dst>`")
}

/// Whether two schemas (as [`Schema::creation`] gives them) create the same
/// things, in whatever order.
pub fn same_schema(first: &str, second: &str) -> bool {
    let parts = |creation: &str| -> Vec<Vec<String>> {
        creation
            .split('\x1e')
            .enumerate()
            // The check queries list the names in their order; the
            // descriptions they are compared with are enough.
            .filter(|(index, _)| {
                !(0..BACKENDS.len()).any(|backend| *index == schema::sections::check(backend))
            })
            .map(|(_, section)| {
                let mut statements: Vec<String> =
                    section.split(['\x1f', '\n']).map(str::to_string).collect();
                statements.sort();
                statements
            })
            .collect()
    };
    parts(first) == parts(second)
}
