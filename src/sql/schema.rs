//! The schema of a declared database: its tables with their columns and
//! references, views and triggers, read from a `database` item. From it come
//! the statements that create the database on SQLite and on Postgres, and the
//! tables a statement may reach through triggers, cascades and views.

use super::analyze::{self, Catalog, Column, Kind, Operation, Relation};
use super::backend::BACKENDS;
use crate::diagnostic::Diagnostic;
use crate::source::Span;
use crate::stable::HashMap;
use crate::syntax::*;
use std::collections::{BTreeMap, BTreeSet};

/// A declared database.
#[derive(Clone, Debug)]
pub struct Schema {
    /// The database's full name (`Shop`, or `shop.Shop` in an imported file).
    pub name: String,
    /// The name as written, for messages and for run-time errors.
    pub short: String,
    pub location: Expression,
    /// The declared tables, then a link table for each many-to-many
    /// relation declared without `through`.
    pub tables: Vec<Table>,
    pub views: Vec<View>,
    pub triggers: Vec<Trigger>,
    /// `languages ["en", "fr"]`: the languages of `Translated<T>` columns,
    /// the default first. Empty when it lists none.
    pub languages: Vec<String>,
    /// Many-to-many relations: `technologies: List<Technology>`.
    pub relations: Vec<ManyRelation>,
    pub span: Span,
}

/// A many-to-many relation, `technologies: List<Technology> back projects`
/// in table `Project`: rows of the link table each tie a project to a
/// technology.
#[derive(Clone, Debug)]
pub struct ManyRelation {
    /// The table declaring it.
    pub owner: usize,
    /// Its name on the owner's rows: `technologies`.
    pub name: String,
    /// The table of the related rows.
    pub target: usize,
    /// The link table: made for the relation, or given with `through`.
    pub link: usize,
    /// The link table's column holding the owner's id (`project_id`), and
    /// the one holding the related row's (`technology_id`).
    pub from: String,
    pub to: String,
    /// Its name on the related rows, given with `back`.
    pub back: Option<String>,
    /// Whether the link table was declared (`through`).
    pub through: bool,
}

/// One way of reading a relation: from the owner (`project.technologies`)
/// or back from the related rows (`technology.projects`).
#[derive(Clone, Debug)]
pub struct Side {
    pub relation: usize,
    /// The rows this side starts from, and those it gives.
    pub near: usize,
    pub far: usize,
    /// The link table's column holding the near row's id, and the far's.
    pub near_column: String,
    pub far_column: String,
    pub link: usize,
}

#[derive(Clone, Debug)]
pub struct Table {
    /// The row class's full name.
    pub class: String,
    /// The name as written: `OrderItem`.
    pub short: String,
    /// Its SQL name: `order_item`.
    pub sql: String,
    /// `id` first, then the declared columns in order, without the
    /// translated ones.
    pub columns: Vec<TableColumn>,
    /// The `Translated<T>` columns, in order: `kind` and `optional` are
    /// those of `T`. Their values are rows of the table's translation table.
    pub translated: Vec<TableColumn>,
    /// The index of this table's translation table, when it has
    /// translated columns.
    pub translation: Option<usize>,
    /// For a translation table (`post_translation`): the index of the table
    /// whose values it holds. Its columns are `id`, `row_id` (referring to
    /// that table, cascading), `language`, then one nullable column per
    /// translated column, and `row_id` and `language` are unique together.
    pub translation_of: Option<usize>,
    /// Columns whose values are unique together: a made link table's two.
    pub unique_together: Vec<Vec<String>>,
    /// For a link table made for a relation: the relation's index.
    pub made_for: Option<usize>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TableColumn {
    /// The field's name, which is also the column's: `user_id` for a
    /// reference declared as `user: User`.
    pub name: String,
    pub kind: Kind,
    pub optional: bool,
    pub unique: bool,
    /// `(index)`: indexed whatever the program's queries are, for raw SQL.
    pub index: bool,
    pub default: Option<Expression>,
    pub reference: Option<Reference>,
    /// For a column holding an enum: the enum's name. Its kind is `String`:
    /// the variant's name, or the JSON object of a variant with fields
    /// (spec-questions item 86).
    pub enumeration: Option<String>,
    /// For a vector column declared with `(index)`: the distance its
    /// approximate search index is built for.
    pub vector_index: Option<super::query::Distance>,
}

#[derive(Clone, Debug)]
pub struct Reference {
    /// The name as declared (`user`): reading it on a row fetches the row.
    pub name: String,
    /// The index of the referenced table.
    pub table: usize,
    pub on_delete: OnDelete,
}

#[derive(Clone, Debug)]
pub struct View {
    pub short: String,
    pub sql: String,
    pub query: String,
    pub columns: Vec<Column>,
    /// What reading the view reads.
    pub touches: Vec<(String, Operation)>,
}

#[derive(Clone, Debug)]
pub struct Trigger {
    pub name: String,
    pub before: bool,
    /// `insert`, `update` or `delete`.
    pub event: Operation,
    /// The index of its table.
    pub table: usize,
    /// Its statements, each without the final `;`.
    pub statements: Vec<String>,
    pub touches: Vec<(String, Operation)>,
}

/// `OrderItem` -> `order_item`.
pub fn snake_case(name: &str) -> String {
    let mut out = String::new();
    let characters: Vec<char> = name.chars().collect();
    for (index, character) in characters.iter().enumerate() {
        if character.is_uppercase() {
            let previous_lower = index > 0 && !characters[index - 1].is_uppercase();
            let next_lower = characters
                .get(index + 1)
                .is_some_and(|next| next.is_lowercase());
            if index > 0 && (previous_lower || next_lower) && !out.ends_with('_') {
                out.push('_');
            }
            out.extend(character.to_lowercase());
        } else {
            out.push(*character);
        }
    }
    out
}

/// `"name"`, quoted for SQL.
pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn short_name(full: &str) -> String {
    full.rsplit('.').next().unwrap_or(full).to_string()
}

/// The text of a string literal with no interpolation.
pub fn plain_text(expression: &Expression) -> Option<String> {
    let ExpressionKind::String(parts) = &expression.kind else {
        return None;
    };
    let mut text = String::new();
    for part in parts {
        match part {
            StringPart::Text(piece) => text.push_str(piece),
            StringPart::Interpolation(_) => return None,
        }
    }
    Some(text)
}

/// Splits SQL text into statements at `;` outside quotes and comments.
pub fn split_statements(text: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match quote {
            Some(open) => {
                current.push(character);
                if character == open {
                    quote = None;
                }
            }
            None => match character {
                '\'' | '"' => {
                    quote = Some(character);
                    current.push(character);
                }
                '-' if characters.peek() == Some(&'-') => {
                    for next in characters.by_ref() {
                        if next == '\n' {
                            break;
                        }
                    }
                    current.push(' ');
                }
                ';' => {
                    if !current.trim().is_empty() {
                        statements.push(current.trim().to_string());
                    }
                    current.clear();
                }
                _ => current.push(character),
            },
        }
    }
    if !current.trim().is_empty() {
        statements.push(current.trim().to_string());
    }
    statements
}

/// Reads a `database` item into a schema, or reports what is wrong with it.
pub fn read(database: &Database) -> Result<Schema, Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let tables: Vec<&crate::syntax::Table> = database
        .members
        .iter()
        .filter_map(|member| match member {
            DatabaseMember::Table(table) => Some(table),
            _ => None,
        })
        .collect();
    let table_index: HashMap<&str, usize> = tables
        .iter()
        .enumerate()
        .map(|(index, table)| (table.name.name.as_str(), index))
        .collect();
    let mut schema = Schema {
        name: database.name.name.clone(),
        short: short_name(&database.name.name),
        location: database.location.clone(),
        tables: Vec::new(),
        views: Vec::new(),
        triggers: Vec::new(),
        languages: Vec::new(),
        relations: Vec::new(),
        span: database.span,
    };
    if let Some((list, span)) = &database.languages {
        let items = match &list.kind {
            ExpressionKind::List(items) => items.as_slice(),
            _ => &[],
        };
        for item in items {
            match plain_text(item) {
                Some(code) if code.is_empty() || code.contains(['\'', '"', ' ']) => errors.push(
                    Diagnostic::error(
                        "a language is a code such as \"en\" or \"fr-CA\"",
                        item.span,
                    )
                    .with_label("not a language code"),
                ),
                Some(code) if schema.languages.contains(&code) => errors.push(
                    Diagnostic::error(format!("\"{code}\" is listed twice"), item.span)
                        .with_label("a second time"),
                ),
                Some(code) => schema.languages.push(code),
                None => errors.push(
                    Diagnostic::error("a language is plain text: \"en\"", item.span)
                        .with_label("not a plain string"),
                ),
            }
        }
        if items.is_empty() {
            errors.push(
                Diagnostic::error("`languages` lists the database's languages", *span)
                    .with_label("no languages")
                    .with_help("write them with the default first: `languages [\"en\", \"fr\"]`"),
            );
        }
    }
    // Relations, read once every table is known.
    let mut pending: Vec<(usize, &crate::syntax::Column, String)> = Vec::new();
    let mut sql_names: HashMap<String, Span> = HashMap::default();
    let mut claim = |name: &str, span: Span, errors: &mut Vec<Diagnostic>| {
        if let Some(earlier) = sql_names.get(name) {
            errors.push(
                Diagnostic::error(
                    format!("two tables or views are named `{name}` in SQL"),
                    span,
                )
                .with_label("this one")
                .with_related(*earlier, "and this one"),
            );
        } else {
            sql_names.insert(name.to_string(), span);
        }
    };
    for table in &tables {
        let short = short_name(&table.name.name);
        let sql = snake_case(&short);
        claim(&sql, table.name.span, &mut errors);
        let mut columns = vec![TableColumn {
            name: "id".to_string(),
            kind: Kind::Int,
            optional: false,
            unique: false,
            index: false,
            default: None,
            reference: None,
            enumeration: None,
            vector_index: None,
        }];
        let mut translated = Vec::new();
        for column in &table.columns {
            let field = &column.field;
            let name = &field.name.name;
            if let Some((_, span)) = &column.index
                && (relation_target(&field.type_expression).is_some()
                    || matches!(&field.type_expression.kind, TypeKind::Named { name, .. } if matches!(name.name.as_str(), "Translated" | "sql.Translated")))
            {
                errors.push(
                    Diagnostic::error("only a column of the table itself takes `(index)`", *span)
                        .with_label("not a column of this table")
                        .with_help("a relation's link table and a translated column's table are indexed as their queries need"),
                );
            }
            if name == "id" {
                errors.push(
                    Diagnostic::error("every table already has an `id` column", field.name.span)
                        .with_label("declared again here")
                        .with_help("the database assigns each row its `id: Int`; leave it out"),
                );
                continue;
            }
            // `Translated<T>`: a value per language, in the translation
            // table.
            if let TypeKind::Named {
                name: translated_name,
                arguments,
            } = &field.type_expression.kind
                && matches!(
                    translated_name.name.as_str(),
                    "Translated" | "sql.Translated"
                )
                && !table_index.contains_key(translated_name.name.as_str())
            {
                match translated_column(column, arguments) {
                    Ok(found) => {
                        if database.languages.is_none() {
                            errors.push(
                                Diagnostic::error(
                                    "a translated column needs the database's languages",
                                    field.type_expression.span,
                                )
                                .with_label("translated")
                                .with_help("list them in the database, the default first: `languages [\"en\", \"fr\"]`"),
                            );
                        }
                        translated.push(found);
                    }
                    Err(problem) => errors.push(problem),
                }
                continue;
            }
            if let Some(target) = relation_target(&field.type_expression) {
                pending.push((schema.tables.len(), column, target.to_string()));
                continue;
            }
            for (word, given) in [("through", &column.through), ("back", &column.back)] {
                if let Some(given) = given {
                    errors.push(
                        Diagnostic::error(
                            format!("only a many-to-many relation has `{word}`"),
                            given.span,
                        )
                        .with_label("this column is not a relation")
                        .with_help("a relation is declared as `name: List<Table>`"),
                    );
                }
            }
            let (base, optional) = match &field.type_expression.kind {
                TypeKind::Optional(inner) => (inner.as_ref(), true),
                _ => (&field.type_expression, false),
            };
            let type_name = match &base.kind {
                TypeKind::Named { name, arguments } if arguments.is_empty() => {
                    Some(name.name.clone())
                }
                _ => None,
            };
            let vector = matches!(type_name.as_deref(), Some("Vector" | "sql.Vector"))
                && !table_index.contains_key(type_name.as_deref().unwrap_or_default());
            let decimal = matches!(type_name.as_deref(), Some("Decimal" | "decimal.Decimal"))
                && !table_index.contains_key(type_name.as_deref().unwrap_or_default());
            if decimal {
                let problem = match column.dimensions {
                    Some((0..=MOST_PLACES, _)) => None,
                    Some((places, span)) => Some(
                        Diagnostic::error(
                            format!(
                                "a decimal column has 0 to {MOST_PLACES} digits after the point"
                            ),
                            span,
                        )
                        .with_label(format!("{places} digits")),
                    ),
                    None => Some(
                        Diagnostic::error(
                            "a decimal column gives its number of digits after the point",
                            base.span,
                        )
                        .with_label("how many?")
                        .with_help(format!("like `{}: Decimal(2)`", field.name.name)),
                    ),
                };
                if let Some(problem) = problem {
                    errors.push(problem);
                    continue;
                }
            }
            if let Some((_, span)) = column.dimensions
                && !vector
                && !decimal
            {
                errors.push(
                    Diagnostic::error("only a vector column has a number of dimensions", span)
                        .with_label("not a `Vector`"),
                );
            }
            if let Some((Some(distance), _)) = &column.index
                && !vector
            {
                errors.push(
                    Diagnostic::error("only vector columns take a distance", distance.span)
                        .with_label("a distance")
                        .with_help("write `(index)` for a plain column"),
                );
            }
            if vector {
                match vector_column(name, column, optional) {
                    Ok(found) => columns.push(found),
                    Err(problems) => errors.extend(problems),
                }
                continue;
            }
            let kind = match type_name.as_deref() {
                Some("Int") => Some(Kind::Int),
                Some("Float") => Some(Kind::Float),
                Some("String") => Some(Kind::String),
                Some("Bool") => Some(Kind::Bool),
                // The `time` module's, whether imported by name or not.
                Some("Date" | "time.Date") => Some(Kind::Date),
                Some("Instant" | "time.Instant") => Some(Kind::Instant),
                Some("Uuid" | "uuid.Uuid") => Some(Kind::Uuid),
                Some("Decimal" | "decimal.Decimal") => column
                    .dimensions
                    .map(|(places, _)| Kind::Decimal(places as u32)),
                _ => None,
            };
            let referenced = type_name
                .as_deref()
                .and_then(|name| table_index.get(name).copied());
            // A table of the database named `Date`, `Instant` or `Uuid` wins.
            let kind = kind.filter(|kind| {
                !matches!(
                    kind,
                    Kind::Date | Kind::Instant | Kind::Uuid | Kind::Decimal(_)
                ) || referenced.is_none()
            });
            match (kind, referenced) {
                (Some(kind), _) => {
                    if let Some((_, span)) = column.on_delete {
                        errors.push(
                            Diagnostic::error(
                                "only a reference to a table has a delete action",
                                span,
                            )
                            .with_label("this column holds a plain value"),
                        );
                    }
                    columns.push(TableColumn {
                        name: name.clone(),
                        kind,
                        optional,
                        unique: column.unique,
                        index: column.index.is_some(),
                        default: field.default.clone(),
                        reference: None,
                        enumeration: None,
                vector_index: None,
                    });
                }
                (None, Some(target)) => {
                    let on_delete = column
                        .on_delete
                        .map_or(OnDelete::Restrict, |(action, _)| action);
                    if on_delete == OnDelete::Clear && !optional {
                        errors.push(
                            Diagnostic::error(
                                "`on delete clear` needs an optional reference",
                                column.on_delete.expect("given").1,
                            )
                            .with_label("the reference becomes none when its row is deleted")
                            .with_help(format!(
                                "declare it as `{name}: {}?`",
                                type_name.clone().unwrap_or_default()
                            )),
                        );
                    }
                    if field.default.is_some() {
                        errors.push(
                            Diagnostic::error("a reference cannot have a default", field.name.span)
                                .with_label("give the row when creating it"),
                        );
                    }
                    columns.push(TableColumn {
                        name: format!("{name}_id"),
                        kind: Kind::Int,
                        optional,
                        unique: column.unique,
                        index: column.index.is_some(),
                        default: None,
                        reference: Some(Reference {
                            name: name.clone(),
                            table: target,
                            on_delete,
                        }),
                        enumeration: None,
                vector_index: None,
                    });
                }
                // Any other name is taken to be an enum, which the
                // expansion checks against the program's declarations.
                (None, None) if type_name.is_some() && column.on_delete.is_none() => {
                    columns.push(TableColumn {
                        name: name.clone(),
                        kind: Kind::String,
                        optional,
                        unique: column.unique,
                        index: column.index.is_some(),
                        default: field.default.clone(),
                        reference: None,
                        enumeration: type_name.clone(),
                        vector_index: None,
                    });
                }
                (None, None) => errors.push(
                    Diagnostic::error(
                        "a column holds an Int, Float, String, Bool, Date, Instant, Uuid, Decimal, Vector or enum, or refers to a table",
                        base.span,
                    )
                    .with_label("not a column type")
                    .with_help("write `T?` for a column that may be none"),
                ),
            }
        }
        let unique_together = keys_together(table, &columns, &mut errors);
        let mut seen: HashMap<&str, ()> = HashMap::default();
        for column in columns.iter().chain(&translated) {
            if seen.insert(column.name.as_str(), ()).is_some() {
                errors.push(
                    Diagnostic::error(
                        format!("table `{short}` has two columns named `{}`", column.name),
                        table.name.span,
                    )
                    .with_label("in this table"),
                );
            }
        }
        schema.tables.push(Table {
            class: table.name.name.clone(),
            short,
            sql,
            columns,
            translated,
            translation: None,
            translation_of: None,
            unique_together,
            made_for: None,
            span: table.span,
        });
    }
    // Each table with translated columns gets its translation table.
    for index in 0..schema.tables.len() {
        if schema.tables[index].translated.is_empty() {
            continue;
        }
        let main = &schema.tables[index];
        let sql = format!("{}_translation", main.sql);
        claim(&sql, main.span, &mut errors);
        let mut columns = vec![
            TableColumn::plain("id", Kind::Int, false),
            TableColumn {
                reference: Some(Reference {
                    name: "row".to_string(),
                    table: index,
                    on_delete: OnDelete::Cascade,
                }),
                ..TableColumn::plain("row_id", Kind::Int, false)
            },
            TableColumn::plain("language", Kind::String, false),
        ];
        for column in &main.translated {
            columns.push(TableColumn::plain(&column.name, column.kind, true));
        }
        let derived = Table {
            class: format!("{}#Translation", main.class),
            short: format!("{}Translation", main.short),
            sql,
            columns,
            translated: Vec::new(),
            translation: None,
            translation_of: Some(index),
            unique_together: vec![vec!["row_id".to_string(), "language".to_string()]],
            made_for: None,
            span: main.span,
        };
        schema.tables[index].translation = Some(schema.tables.len());
        schema.tables.push(derived);
    }
    for (owner, column, target_name) in pending {
        read_relation(
            &mut schema,
            owner,
            column,
            &target_name,
            &table_index,
            &mut claim,
            &mut errors,
        );
    }
    check_relation_names(&schema, &mut errors);

    // Views and triggers are read against the tables (and earlier views).
    for member in &database.members {
        match member {
            DatabaseMember::View(view) => {
                let short = view.name.name.clone();
                let sql = snake_case(&short);
                claim(&sql, view.name.span, &mut errors);
                let Some(query) = plain_text(&view.query) else {
                    errors.push(
                        Diagnostic::error(
                            "a view's SQL cannot hold `{...}` values",
                            view.query.span,
                        )
                        .with_label("write the query as plain text"),
                    );
                    continue;
                };
                match analyze::analyze(&query, &schema.catalog()) {
                    Ok(analysis) => match analysis.columns {
                        Some(columns)
                            if analysis
                                .touches
                                .iter()
                                .all(|(_, operation)| *operation == Operation::Read) =>
                        {
                            schema.views.push(View {
                                short,
                                sql,
                                query,
                                columns,
                                touches: analysis.touches,
                            })
                        }
                        _ => errors.push(
                            Diagnostic::error("a view is a SELECT query", view.query.span)
                                .with_label("this does not give rows"),
                        ),
                    },
                    Err(problem) => errors.push(sql_problem(&problem, &view.query)),
                }
            }
            DatabaseMember::Trigger(trigger) => {
                let Some(&table) = table_index.get(trigger.table.name.as_str()) else {
                    errors.push(
                        Diagnostic::error(
                            format!("the database has no table `{}`", trigger.table.name),
                            trigger.table.span,
                        )
                        .with_label("not one of its tables"),
                    );
                    continue;
                };
                let Some(body) = plain_text(&trigger.body) else {
                    errors.push(
                        Diagnostic::error(
                            "a trigger's SQL cannot hold `{...}` values",
                            trigger.body.span,
                        )
                        .with_label("use `new.column` or `old.column` for the row"),
                    );
                    continue;
                };
                let event = match trigger.event.name.as_str() {
                    "insert" => Operation::Insert,
                    "update" => Operation::Update,
                    _ => Operation::Delete,
                };
                let mut catalog = schema.catalog();
                let row_columns = schema.tables[table].relation().columns;
                for name in ["new", "old"] {
                    catalog.relations.push(Relation {
                        name: name.to_string(),
                        columns: row_columns.clone(),
                    });
                }
                let mut statements = split_statements(&body);
                let mut touches = Vec::new();
                let mut failed = false;
                for statement in &mut statements {
                    // `new.id` reads the row the trigger runs for.
                    match analyze::analyze_in_trigger(statement, &catalog) {
                        Ok(analysis) => {
                            *statement = analysis.rewritten(statement);
                            touches.extend(
                                analysis
                                    .touches
                                    .into_iter()
                                    .filter(|(name, _)| name != "new" && name != "old"),
                            )
                        }
                        Err(problem) => {
                            errors.push(
                                Diagnostic::error(
                                    format!(
                                        "in trigger `{}`: {}",
                                        trigger.name.name, problem.message
                                    ),
                                    trigger.body.span,
                                )
                                .with_label("in this SQL"),
                            );
                            failed = true;
                        }
                    }
                }
                if !failed {
                    schema.triggers.push(Trigger {
                        name: trigger.name.name.clone(),
                        before: trigger.timing.name == "before",
                        event,
                        table,
                        statements,
                        touches,
                    });
                }
            }
            DatabaseMember::Table(_) | DatabaseMember::Listed(_) | DatabaseMember::Key(_) => {}
        }
    }
    if errors.is_empty() {
        Ok(schema)
    } else {
        Err(errors)
    }
}

/// A `Translated<T>` column: `T` is a plain column type, maybe optional.
/// The most dimensions a vector column may have: pgvector's limit.
pub const MOST_DIMENSIONS: i64 = 16000;

/// The most dimensions of an indexed vector column: pgvector's HNSW limit.
pub const MOST_INDEXED_DIMENSIONS: i64 = 2000;

/// The most digits a `Decimal` column has after the point: SQLite and Redis
/// keep 15 digits in all exactly.
pub const MOST_PLACES: i64 = 12;

/// `embedding: Vector(1536) (index)`.
fn vector_column(
    name: &str,
    column: &crate::syntax::Column,
    optional: bool,
) -> Result<TableColumn, Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let span = column.field.type_expression.span;
    let size = match column.dimensions {
        Some((size, span)) if !(1..=MOST_DIMENSIONS).contains(&size) => {
            errors.push(
                Diagnostic::error(
                    format!("a vector has 1 to {MOST_DIMENSIONS} dimensions"),
                    span,
                )
                .with_label(format!("{size} dimensions")),
            );
            1
        }
        Some((size, _)) => size,
        None => {
            errors.push(
                Diagnostic::error("a vector column gives its number of dimensions", span)
                    .with_label("how many?")
                    .with_help("like `embedding: Vector(1536)`"),
            );
            1
        }
    };
    if column.unique {
        errors.push(
            Diagnostic::error("a vector column cannot be unique", column.field.name.span)
                .with_label("a vector")
                .with_help("search it by distance instead: `order_by(Doc.embedding.distance(v))`"),
        );
    }
    if let Some((_, span)) = column.on_delete {
        errors.push(
            Diagnostic::error("only a reference to a table has a delete action", span)
                .with_label("this column holds a vector"),
        );
    }
    let index = match &column.index {
        None => None,
        Some((_, span)) if optional => {
            errors.push(
                Diagnostic::error("an indexed vector column cannot be optional", *span)
                    .with_label("an index")
                    .with_help(
                        "an index holds only the rows that have a vector: drop the `?` or the index",
                    ),
            );
            None
        }
        Some((_, span)) if size > MOST_INDEXED_DIMENSIONS => {
            errors.push(
                Diagnostic::error(
                    format!(
                        "an indexed vector has at most {MOST_INDEXED_DIMENSIONS} dimensions"
                    ),
                    *span,
                )
                .with_label("an index")
                .with_help("pgvector's HNSW index takes no more: search this one exactly, without the index"),
            );
            None
        }
        Some((None, _)) => Some(super::query::Distance::Cosine),
        Some((Some(word), _)) => match super::query::Distance::from_word(&word.name) {
            Some(distance) => Some(distance),
            None => {
                errors.push(
                    Diagnostic::error(format!("unknown distance `{}`", word.name), word.span)
                        .with_label("expected `cosine`, `l2` or `inner_product`"),
                );
                None
            }
        },
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(TableColumn {
        name: name.to_string(),
        kind: Kind::Vector(size as u32),
        optional,
        unique: false,
        default: column.field.default.clone(),
        reference: None,
        enumeration: None,
        index: false,
        vector_index: index,
    })
}

fn translated_column(
    column: &crate::syntax::Column,
    arguments: &[TypeExpression],
) -> Result<TableColumn, Diagnostic> {
    let field = &column.field;
    let span = field.type_expression.span;
    let not_here = |what: &str, at: Span| {
        Err(
            Diagnostic::error(format!("a translated column cannot {what}"), at)
                .with_label("translated"),
        )
    };
    if column.unique {
        return not_here("be unique", field.name.span);
    }
    if let Some((_, at)) = column.on_delete {
        return not_here("have a delete action", at);
    }
    if field.default.is_some() {
        return not_here("have a default", field.name.span);
    }
    let [inner] = arguments else {
        return Err(
            Diagnostic::error("`Translated` takes one type: `Translated<String>`", span)
                .with_label("here"),
        );
    };
    let (base, optional) = match &inner.kind {
        TypeKind::Optional(inner) => (inner.as_ref(), true),
        _ => (inner, false),
    };
    let kind = match &base.kind {
        TypeKind::Named { name, arguments } if arguments.is_empty() => match name.name.as_str() {
            "Int" => Some(Kind::Int),
            "Float" => Some(Kind::Float),
            "String" => Some(Kind::String),
            "Bool" => Some(Kind::Bool),
            "Date" | "time.Date" => Some(Kind::Date),
            "Instant" | "time.Instant" => Some(Kind::Instant),
            _ => None,
        },
        _ => None,
    };
    let Some(kind) = kind else {
        return Err(Diagnostic::error(
            "a translated column holds an Int, Float, String, Bool, Date or Instant",
            base.span,
        )
        .with_label("not a translatable type"));
    };
    Ok(TableColumn::plain(&field.name.name, kind, optional))
}

/// The table a relation column relates to: `Technology` for
/// `technologies: List<Technology>`.
pub fn relation_target(type_expression: &TypeExpression) -> Option<&str> {
    match &type_expression.kind {
        TypeKind::Named { name, arguments } if name.name == "List" && arguments.len() == 1 => {
            match &arguments[0].kind {
                TypeKind::Named { name, arguments } if arguments.is_empty() => {
                    Some(name.name.as_str())
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Reads `name: List<Target> [through Link] [back name]` in table `owner`:
/// the relation, and the link table made for it when none is given.
fn read_relation(
    schema: &mut Schema,
    owner: usize,
    column: &crate::syntax::Column,
    target_name: &str,
    table_index: &HashMap<&str, usize>,
    claim: &mut dyn FnMut(&str, Span, &mut Vec<Diagnostic>),
    errors: &mut Vec<Diagnostic>,
) {
    let field = &column.field;
    let name = field.name.name.clone();
    let Some(&target) = table_index.get(target_name) else {
        errors.push(
            Diagnostic::error(
                format!("the database has no table `{target_name}`"),
                field.type_expression.span,
            )
            .with_label("a relation's rows are a table's")
            .with_help(
                "a many-to-many relation is `name: List<Table>`, with a table of the same database",
            ),
        );
        return;
    };
    let mut fail = |message: String, span: Span, label: &str| {
        errors.push(Diagnostic::error(message, span).with_label(label.to_string()));
    };
    if column.unique {
        fail(
            "a relation cannot be `unique`".to_string(),
            field.name.span,
            "each pair of rows is linked once already",
        );
    }
    if let Some((_, span)) = column.on_delete {
        fail(
            "a relation has no delete action".to_string(),
            span,
            "deleting a row removes its links",
        );
    }
    if field.default.is_some() {
        fail(
            "a relation cannot have a default".to_string(),
            field.name.span,
            "add the links after creating the row",
        );
    }
    let owner_short = schema.tables[owner].short.clone();
    let target_short = schema.tables[target].short.clone();
    let relation_index = schema.relations.len();
    let (link, from, to) = match &column.through {
        Some(through) => {
            let Some(&link) = table_index.get(through.name.as_str()) else {
                fail(
                    format!("the database has no table `{}`", through.name),
                    through.span,
                    "not one of its tables",
                );
                return;
            };
            // Its references to the two tables: the first to the owner,
            // the other to the related rows (the same table, for a
            // relation of a table with itself).
            let references: Vec<(usize, String)> = schema.tables[link]
                .columns
                .iter()
                .filter_map(|column| {
                    column
                        .reference
                        .as_ref()
                        .map(|reference| (reference.table, column.name.clone()))
                })
                .collect();
            let to_owner: Vec<&String> = references
                .iter()
                .filter(|(table, _)| *table == owner)
                .map(|(_, column)| column)
                .collect();
            let to_target: Vec<&String> = references
                .iter()
                .filter(|(table, _)| *table == target)
                .map(|(_, column)| column)
                .collect();
            let pair = if owner == target {
                (to_owner.len() == 2).then(|| (to_owner[0].clone(), to_owner[1].clone()))
            } else {
                (to_owner.len() == 1 && to_target.len() == 1)
                    .then(|| (to_owner[0].clone(), to_target[0].clone()))
            };
            let Some((from, to)) = pair else {
                errors.push(
                    Diagnostic::error(
                        format!(
                            "table `{}` must refer once to `{owner_short}` and once to `{target_short}` to link them",
                            schema.tables[link].short
                        ),
                        through.span,
                    )
                    .with_label("the table linking the rows")
                    .with_help(if owner == target {
                        format!("give it two references to `{owner_short}`: the first is the row the relation starts from")
                    } else {
                        format!("give it `{}: {owner_short}` and `{}: {target_short}`", snake_case(&owner_short), snake_case(&target_short))
                    }),
                );
                return;
            };
            if schema.tables[link].made_for.is_some() || link == owner || link == target {
                fail(
                    "a relation's link table must be a table of its own".to_string(),
                    through.span,
                    "not a link table",
                );
                return;
            }
            (link, from, to)
        }
        None => {
            let (from_name, to_name) = if owner == target {
                let base = snake_case(&owner_short);
                (format!("from_{base}"), format!("to_{base}"))
            } else {
                (snake_case(&owner_short), snake_case(&target_short))
            };
            let sql = format!("{}_{}", schema.tables[owner].sql, name);
            claim(&sql, field.name.span, errors);
            let reference = |name: &str, table: usize| TableColumn {
                name: format!("{name}_id"),
                kind: Kind::Int,
                optional: false,
                unique: false,
                index: false,
                default: None,
                reference: Some(Reference {
                    name: name.to_string(),
                    table,
                    on_delete: OnDelete::Cascade,
                }),
                enumeration: None,
                vector_index: None,
            };
            let from = format!("{from_name}_id");
            let to = format!("{to_name}_id");
            schema.tables.push(Table {
                class: format!("{}#{}", schema.tables[owner].class, name),
                short: format!("{owner_short}.{name}"),
                sql,
                columns: vec![
                    TableColumn {
                        name: "id".to_string(),
                        kind: Kind::Int,
                        optional: false,
                        unique: false,
                        index: false,
                        default: None,
                        reference: None,
                        enumeration: None,
                        vector_index: None,
                    },
                    reference(&from_name, owner),
                    reference(&to_name, target),
                ],
                unique_together: vec![vec![from.clone(), to.clone()]],
                translated: Vec::new(),
                translation: None,
                translation_of: None,
                made_for: Some(relation_index),
                span: field.name.span,
            });
            (schema.tables.len() - 1, from, to)
        }
    };
    schema.relations.push(ManyRelation {
        owner,
        name,
        target,
        link,
        from,
        to,
        back: column.back.as_ref().map(|back| back.name.clone()),
        through: column.through.is_some(),
    });
}

/// The columns of a table's `unique (a, b)` lines.
fn keys_together(
    table: &crate::syntax::Table,
    columns: &[TableColumn],
    errors: &mut Vec<Diagnostic>,
) -> Vec<Vec<String>> {
    let mut keys = Vec::new();
    for (index, key) in table.unique.iter().enumerate() {
        if let Some(earlier) = table.unique[..index]
            .iter()
            .find(|earlier| earlier.same(key))
        {
            errors.push(
                Diagnostic::error("these columns are already unique together", key.span)
                    .with_label("said again here")
                    .with_related(earlier.span, "first said here"),
            );
            continue;
        }
        let mut names: Vec<String> = Vec::new();
        let mut wrong = false;
        for name in &key.columns {
            let found = columns
                .iter()
                .find(|column| match &column.reference {
                    Some(reference) => reference.name == name.name,
                    None => column.name == name.name && name.name != "id",
                })
                .filter(|column| !matches!(column.kind, Kind::Vector(_)));
            let problem = match found {
                Some(column) if names.contains(&column.name) => {
                    Diagnostic::error(format!("`{}` is given twice", name.name), name.span)
                        .with_label("already one of these columns")
                }
                Some(column) => {
                    names.push(column.name.clone());
                    continue;
                }
                None if table
                    .columns
                    .iter()
                    .any(|column| column.field.name.name == name.name) =>
                {
                    Diagnostic::error(
                        format!("`{}` cannot be unique with other columns", name.name),
                        name.span,
                    )
                    .with_label("not a plain value of the row")
                    .with_help("a relation, a translated column and a vector are kept apart")
                }
                None => Diagnostic::error(
                    format!("the table has no column `{}` to be unique", name.name),
                    name.span,
                )
                .with_label("not one of its columns")
                .with_help("name the columns as they are declared: `person`, not `person_id`"),
            };
            errors.push(problem);
            wrong = true;
        }
        if wrong {
            continue;
        }
        if names.len() < 2 {
            errors.push(
                Diagnostic::error("one column is not unique together with others", key.span)
                    .with_label("a single column")
                    .with_help(format!(
                        "write `unique` after the column: `{}: ... unique`",
                        key.columns[0].name
                    )),
            );
            continue;
        }
        keys.push(names);
    }
    keys
}

/// A relation's names must not be taken by a column or another relation
/// of the same table.
fn check_relation_names(schema: &Schema, errors: &mut Vec<Diagnostic>) {
    let mut names: HashMap<(usize, String), ()> = HashMap::default();
    for (table, found) in schema.tables.iter().enumerate() {
        for column in &found.columns {
            names.insert((table, column.name.clone()), ());
            if let Some(reference) = &column.reference {
                names.insert((table, reference.name.clone()), ());
            }
        }
    }
    for relation in &schema.relations {
        let mut taken = vec![(relation.owner, relation.name.clone())];
        if let Some(back) = &relation.back {
            taken.push((relation.target, back.clone()));
        }
        for (table, name) in taken {
            if names.insert((table, name.clone()), ()).is_some() {
                errors.push(
                    Diagnostic::error(
                        format!(
                            "table `{}` already has a column or relation named `{name}`",
                            schema.tables[table].short
                        ),
                        schema.span,
                    )
                    .with_label("in this database")
                    .with_help("give the relation (or its `back` name) another name"),
                );
            }
        }
    }
}

/// A problem in SQL text inside a string literal, pointing into it when
/// the literal is plain text.
pub fn sql_problem(problem: &analyze::Problem, literal: &Expression) -> Diagnostic {
    let span = match &literal.kind {
        ExpressionKind::String(parts)
            if parts.len() <= 1 && !matches!(parts.first(), Some(StringPart::Interpolation(_))) =>
        {
            // The text starts one byte after the opening quote. Escapes
            // shift it a little; close enough to point at the place.
            let start = (literal.span.start + 1 + problem.offset).min(literal.span.end);
            Span::new(start, (start + 1).min(literal.span.end).max(start))
        }
        _ => literal.span,
    };
    Diagnostic::error(problem.message.clone(), span).with_label("in this SQL")
}

impl Table {
    pub fn relation(&self) -> Relation {
        Relation {
            name: self.sql.clone(),
            columns: self
                .columns
                .iter()
                .map(|column| Column {
                    name: column.name.clone(),
                    kind: column.kind,
                    optional: column.optional,
                })
                .collect(),
        }
    }

    pub fn column(&self, name: &str) -> Option<&TableColumn> {
        self.columns.iter().find(|column| column.name == name)
    }

    /// The columns that tell which row `create_or_update` means: the
    /// table's only unique column, or the only columns unique together,
    /// which always hold a value.
    pub fn only_key(&self) -> Option<Vec<String>> {
        let mut keys = self
            .columns
            .iter()
            .filter(|column| column.unique)
            .map(|column| vec![column.name.clone()])
            .chain(self.unique_together.iter().cloned());
        let only = keys.next()?;
        let filled = only
            .iter()
            .all(|name| self.column(name).is_some_and(|column| !column.optional));
        (keys.next().is_none() && filled).then_some(only)
    }

    /// The reference declared as `name` (`user`, for the column `user_id`).
    pub fn reference(&self, name: &str) -> Option<(&TableColumn, &Reference)> {
        self.columns.iter().find_map(|column| {
            column
                .reference
                .as_ref()
                .filter(|reference| reference.name == name)
                .map(|reference| (column, reference))
        })
    }

    /// `"id", "name", ...`
    pub fn column_list(&self) -> String {
        self.columns
            .iter()
            .map(|column| quote(&column.name))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Schema {
    /// The relations a table's rows read by name: those it declares, and
    /// those named back to it.
    pub fn sides(&self, table: usize) -> Vec<(String, Side)> {
        let mut found = Vec::new();
        for (index, relation) in self.relations.iter().enumerate() {
            if relation.owner == table {
                found.push((
                    relation.name.clone(),
                    Side {
                        relation: index,
                        near: relation.owner,
                        far: relation.target,
                        near_column: relation.from.clone(),
                        far_column: relation.to.clone(),
                        link: relation.link,
                    },
                ));
            }
            if relation.target == table
                && let Some(back) = &relation.back
            {
                found.push((
                    back.clone(),
                    Side {
                        relation: index,
                        near: relation.target,
                        far: relation.owner,
                        near_column: relation.to.clone(),
                        far_column: relation.from.clone(),
                        link: relation.link,
                    },
                ));
            }
        }
        found
    }

    /// The relation a table's rows read as `name`.
    pub fn side(&self, table: usize, name: &str) -> Option<Side> {
        self.sides(table)
            .into_iter()
            .find(|(found, _)| found == name)
            .map(|(_, side)| side)
    }

    /// The tables and views, for reading statements.
    pub fn catalog(&self) -> Catalog {
        let mut catalog = Catalog::default();
        for table in &self.tables {
            catalog.relations.push(table.relation());
        }
        for view in &self.views {
            catalog.relations.push(Relation {
                name: view.sql.clone(),
                columns: view.columns.clone(),
            });
        }
        catalog
    }

    pub fn table(&self, class: &str) -> Option<usize> {
        self.tables.iter().position(|table| table.class == class)
    }

    fn table_by_sql(&self, sql: &str) -> Option<usize> {
        self.tables.iter().position(|table| table.sql == sql)
    }

    /// Every table a statement that acts as `touches` does reaches, with
    /// whether it writes it: `user:r order:w`. A write to a table also
    /// reads the tables it refers to (to check the references), and runs
    /// its triggers and the delete actions of the tables that refer to it.
    pub fn reach(&self, touches: &[(String, Operation)]) -> String {
        let mut uses: BTreeMap<String, bool> = BTreeMap::new();
        let mut seen: BTreeSet<(String, Operation)> = BTreeSet::new();
        let mut work: Vec<(String, Operation)> = touches.to_vec();
        while let Some((name, operation)) = work.pop() {
            if !seen.insert((name.clone(), operation)) {
                continue;
            }
            let write = operation != Operation::Read;
            let entry = uses.entry(name.clone()).or_insert(false);
            *entry |= write;
            if let Some(view) = self.views.iter().find(|view| view.sql == name) {
                work.extend(view.touches.iter().cloned());
                continue;
            }
            let Some(index) = self.table_by_sql(&name) else {
                continue;
            };
            if operation == Operation::Read {
                continue;
            }
            // Checking references reads the rows referred to (SQLite does
            // so for deletes too).
            for column in &self.tables[index].columns {
                if let Some(reference) = &column.reference {
                    work.push((self.tables[reference.table].sql.clone(), Operation::Read));
                }
            }
            for trigger in &self.triggers {
                if trigger.table == index && trigger.event == operation {
                    work.extend(trigger.touches.iter().cloned());
                }
            }
            // The rows that refer to this table's rows (SQLite looks at
            // them even when a row is added).
            for child in &self.tables {
                for column in &child.columns {
                    let Some(reference) = &column.reference else {
                        continue;
                    };
                    if reference.table != index {
                        continue;
                    }
                    let follow = match (operation, reference.on_delete) {
                        (Operation::Delete, OnDelete::Cascade) => Operation::Delete,
                        (Operation::Delete, OnDelete::Clear) => Operation::Update,
                        _ => Operation::Read,
                    };
                    work.push((child.sql.clone(), follow));
                }
            }
        }
        uses.into_iter()
            .map(|(name, write)| format!("{name}:{}", if write { "w" } else { "r" }))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The tables reachable from `table` by following references, itself
    /// included: those a model query's conditions may read.
    pub fn referenced_from(&self, table: usize) -> Vec<(String, Operation)> {
        let mut found = vec![table];
        let mut index = 0;
        while index < found.len() {
            for column in &self.tables[found[index]].columns {
                if let Some(reference) = &column.reference
                    && !found.contains(&reference.table)
                {
                    found.push(reference.table);
                }
            }
            // The rows related to them: a relation is read from either side,
            // named back or not.
            for relation in &self.relations {
                let current = found[index];
                if relation.owner != current && relation.target != current {
                    continue;
                }
                for table in [relation.link, relation.owner, relation.target] {
                    if !found.contains(&table) {
                        found.push(table);
                    }
                }
            }
            index += 1;
        }
        // Conditions and orders read translated columns from their
        // translation tables.
        let translations: Vec<usize> = found
            .iter()
            .filter_map(|index| self.tables[*index].translation)
            .collect();
        found.extend(translations);
        found
            .into_iter()
            .map(|index| (self.tables[index].sql.clone(), Operation::Read))
            .collect()
    }

    /// The tables in an order where each comes after those it refers to
    /// (Postgres needs them to exist first); references in a cycle are an
    /// error.
    fn creation_order(&self) -> Result<Vec<usize>, String> {
        let mut order = Vec::new();
        let mut state = vec![0u8; self.tables.len()];
        fn visit(
            schema: &Schema,
            index: usize,
            state: &mut [u8],
            order: &mut Vec<usize>,
        ) -> Result<(), String> {
            match state[index] {
                2 => return Ok(()),
                1 => {
                    return Err(format!(
                        "tables refer to each other in a cycle through `{}`",
                        schema.tables[index].short
                    ));
                }
                _ => {}
            }
            state[index] = 1;
            for column in &schema.tables[index].columns {
                if let Some(reference) = &column.reference
                    && reference.table != index
                {
                    visit(schema, reference.table, state, order)?;
                }
            }
            state[index] = 2;
            order.push(index);
            Ok(())
        }
        for index in 0..self.tables.len() {
            visit(self, index, &mut state, &mut order)?;
        }
        Ok(order)
    }

    /// The statements that create the database, in the form the runtime
    /// takes: sections separated by \x1e, statements by \x1f. First each
    /// backend's statements, in the order of [`BACKENDS`], then for each
    /// backend the query that describes an existing database and the
    /// description this schema gives (empty for SQLite, which compares the
    /// text of its tables). See [`sections`] for the sections after these.
    pub fn creation(&self) -> Result<String, String> {
        let order = self.creation_order()?;
        let mut sections: Vec<String> = BACKENDS
            .iter()
            .map(|backend| backend.creation(self, &order).join("\x1f"))
            .collect();
        for backend in BACKENDS {
            let (check, expected) = backend.catalog_check(self).unwrap_or_default();
            sections.push(check);
            sections.push(expected);
        }
        Ok(sections.join("\x1e"))
    }
}

/// The places of the sections of a schema's text (as the runtime reads
/// them, `schema_section` in runtime/sql.c, which has the same numbers).
pub mod sections {
    use super::BACKENDS;

    /// The query describing a database of the backend at `index`.
    pub fn check(index: usize) -> usize {
        BACKENDS.len() + 2 * index
    }

    /// The database's name and migrations, when it has migrations.
    pub fn history() -> usize {
        3 * BACKENDS.len()
    }

    /// The statements that add the admin's accounts table, for the backend
    /// at `index`.
    pub fn added(index: usize) -> usize {
        3 * BACKENDS.len() + 1 + index
    }

    /// The statements that create the derived indexes, for the backend at
    /// `index` (spec item 158).
    pub fn indexes(index: usize) -> usize {
        4 * BACKENDS.len() + 1 + index
    }

    /// The names of the derived indexes, in the order of their statements.
    pub fn index_names() -> usize {
        5 * BACKENDS.len() + 1
    }

    /// The query listing the derived indexes a database has, for the
    /// backend at `index`.
    pub fn index_list(index: usize) -> usize {
        5 * BACKENDS.len() + 2 + index
    }

    /// The vector columns with an index, for the backends whose index the
    /// running program keeps (SQLite, Redis).
    pub fn vectors() -> usize {
        6 * BACKENDS.len() + 2
    }
}

impl TableColumn {
    /// A column of `kind` with nothing more to it.
    pub fn plain(name: &str, kind: Kind, optional: bool) -> TableColumn {
        TableColumn {
            name: name.to_string(),
            kind,
            optional,
            unique: false,
            index: false,
            default: None,
            reference: None,
            enumeration: None,
            vector_index: None,
        }
    }
}
