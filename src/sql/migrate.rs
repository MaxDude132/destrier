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

use super::schema::{self, Schema, quote};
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
    /// The statements that apply it on SQLite and on Postgres.
    pub sqlite: Vec<String>,
    pub postgres: Vec<String>,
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

/// One file's replay.
pub struct Replayed {
    pub sqlite: Vec<String>,
    pub postgres: Vec<String>,
}

/// A table being followed through a file's steps: its name now, its name
/// when the file started (none for a table the file creates), and its
/// columns the same way, by field name.
#[derive(Clone)]
struct Followed {
    name: String,
    origin: Option<String>,
    columns: Vec<(String, Option<String>)>,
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
            DatabaseMember::View(_) | DatabaseMember::Listed(_) => {}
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
    let mut postgres = Vec::new();
    let mut before = start.clone();
    let changes_schema = !migration.steps.is_empty();
    for step in &migration.steps {
        apply(state, step).map_err(|problem| vec![problem])?;
        let after = read_state(state, step.span)?;
        postgres.extend(postgres_step(&before, &after, step));
        follow(&mut followed, step);
        before = after;
    }
    let end = before;
    let mut sqlite = Vec::new();
    if changes_schema {
        let links = link_tables(&start, &end, &followed);
        sqlite = sqlite_file(&start, &end, &followed, &links);
        let mut wrapped = start.drop_views_and_triggers(true);
        wrapped.extend(
            links
                .dropped
                .iter()
                .map(|sql| format!("DROP TABLE {}", quote(sql))),
        );
        wrapped.extend(postgres);
        wrapped.extend(links.postgres_after);
        wrapped.extend(end.view_statements());
        wrapped.extend(end.trigger_statements(true));
        postgres = wrapped;
    }
    Ok(Replayed { sqlite, postgres })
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
fn sql_column<'a>(table: &'a schema::Table, field: &str) -> Option<&'a schema::TableColumn> {
    table.columns.iter().find(|column| {
        column.name == field && column.reference.is_none()
            || column
                .reference
                .as_ref()
                .is_some_and(|reference| reference.name == field)
    })
}

fn schema_table<'a>(schema: &'a Schema, short: &str) -> Option<(usize, &'a schema::Table)> {
    schema
        .tables
        .iter()
        .enumerate()
        .find(|(_, table)| table.short == short)
}

/// A `DO` block that drops the constraint of `kind` (`u` unique, `f`
/// foreign key) on exactly the column `column` of `table`, whatever it is
/// named.
fn drop_constraint(table: &str, column: &str, kind: char) -> String {
    let text = |value: &str| format!("'{}'", value.replace('\'', "''"));
    let relation = text(&quote(table));
    format!(
        "DO $destrier$ DECLARE found text; BEGIN SELECT conname INTO found FROM pg_constraint \
         WHERE conrelid = {relation}::regclass AND contype = '{kind}' AND conkey = ARRAY[(SELECT \
         attnum FROM pg_attribute WHERE attrelid = {relation}::regclass AND attname = {})]::smallint[]; \
         IF found IS NOT NULL THEN EXECUTE format('ALTER TABLE %I DROP CONSTRAINT %I', {}, found); \
         END IF; END $destrier$",
        text(column),
        text(table)
    )
}

/// What one step does on Postgres, from the schema before it to the schema
/// after it. Views and triggers are recreated for the whole file instead.
fn postgres_step(before: &Schema, after: &Schema, step: &MigrationStep) -> Vec<String> {
    let (first, then) = translation_step(before, after, step);
    let mut statements = first;
    statements.extend(postgres_table_step(before, after, step));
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
        (None, Some(_)) => then.push(after.create_table(new_index.expect("present"), true)),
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
                        after.column_definition(column, true)
                    ));
                }
            }
        }
        (None, None) => {}
    }
    (first, then)
}

/// What one step does to the table it names, on Postgres.
fn postgres_table_step(before: &Schema, after: &Schema, step: &MigrationStep) -> Vec<String> {
    let mut statements = Vec::new();
    match &step.kind {
        StepKind::CreateTable(table) => {
            if let Some((index, _)) = schema_table(after, &table.name.name) {
                statements.push(after.create_table(index, true));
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
                    after.column_definition(added, true)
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
                if old.default_sql(true) != new.default_sql(true) {
                    statements.push(match new.default_sql(true) {
                        Some(default) => {
                            format!("{alter} ALTER COLUMN {target} SET DEFAULT {default}")
                        }
                        None => format!("{alter} ALTER COLUMN {target} DROP DEFAULT"),
                    });
                }
                if old.unique && !new.unique {
                    statements.push(drop_constraint(&new_table.sql, &new.name, 'u'));
                }
                if !old.unique && new.unique {
                    statements.push(format!("{alter} ADD UNIQUE ({target})"));
                }
                let old_action = old.reference.as_ref().map(|reference| reference.on_delete);
                let new_action = new.reference.as_ref().map(|reference| reference.on_delete);
                if old_action != new_action
                    && let Some(reference) = &new.reference
                {
                    statements.push(drop_constraint(&new_table.sql, &new.name, 'f'));
                    statements.push(format!(
                        "{alter} ADD FOREIGN KEY ({target}) REFERENCES {} (\"id\") ON DELETE {}",
                        quote(&after.tables[reference.table].sql),
                        schema::on_delete_sql(reference.on_delete)
                    ));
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

/// What a file does to the link tables made for relations, which its
/// steps do not name: those of relations dropped are dropped first, those of
/// relations added are made last, and those whose tables or columns were
/// renamed follow them.
struct LinkTables {
    /// The SQL names of the link tables to drop, before the steps.
    dropped: Vec<String>,
    /// On Postgres, after the steps: tables made and renamed.
    postgres_after: Vec<String>,
    /// On SQLite, after the tables: tables made, and those built again.
    sqlite_after: Vec<String>,
}

fn link_tables(start: &Schema, end: &Schema, followed: &[Followed]) -> LinkTables {
    let mut links = LinkTables {
        dropped: Vec::new(),
        postgres_after: Vec::new(),
        sqlite_after: Vec::new(),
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
            start.tables.iter().enumerate().find(|(_, old)| {
                old.made_for.is_some_and(|made| {
                    let old_relation = &start.relations[made];
                    start.tables[old_relation.owner].short == table && old_relation.name == field
                })
            })
        });
        let Some((old_index, old)) = old else {
            links.postgres_after.push(end.create_table(index, true));
            links.sqlite_after.push(end.create_table(index, false));
            continue;
        };
        kept.push(old_index);
        if old.sql != table.sql {
            links.postgres_after.push(format!(
                "ALTER TABLE {} RENAME TO {}",
                quote(&old.sql),
                quote(&table.sql)
            ));
        }
        for (before, after) in old.columns.iter().zip(&table.columns) {
            if before.name != after.name {
                links.postgres_after.push(format!(
                    "ALTER TABLE {} RENAME COLUMN {} TO {}",
                    quote(&table.sql),
                    quote(&before.name),
                    quote(&after.name)
                ));
            }
        }
        let text = end.create_table(index, false);
        if text != start.create_table(old_index, false) {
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
            links.sqlite_after.extend([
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
    }
    for (index, table) in start.tables.iter().enumerate() {
        if table.made_for.is_some() && !kept.contains(&index) {
            links.dropped.push(table.sql.clone());
        }
    }
    links
}

/// What a file does on SQLite, from the schema it starts from to the one
/// it ends with: tables whose text changed are built again.
fn sqlite_file(
    start: &Schema,
    end: &Schema,
    followed: &[Followed],
    links: &LinkTables,
) -> Vec<String> {
    let mut statements = start.drop_views_and_triggers(false);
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
            created.push(end.create_table(index, false));
            continue;
        };
        let Some((old_index, old)) = schema_table(start, origin) else {
            continue;
        };
        let text = end.create_table(index, false);
        if text == start.create_table(old_index, false) {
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
    statements.extend(links.sqlite_after.iter().cloned());
    statements.extend(end.view_statements());
    statements.extend(end.trigger_statements(false));
    statements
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
            folder.display()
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
            // The check query lists the names in their order; the
            // description it is compared with is enough.
            .filter(|(index, _)| *index != 2)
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
