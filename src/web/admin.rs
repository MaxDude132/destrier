//! The admin of a database: `admin = Admin(Blog, title = "Blog admin")`
//! of the `admin` module, served by the server whose `admin` setting names
//! it, with tables changed by classes annotated `@admin.table(Post)`.
//!
//! Before the other annotations are expanded, this pass
//!
//! - adds an `AdminUser` table (the accounts that may sign in) to the
//!   database;
//! - takes the `@admin.table(...)` annotations off their classes and reads
//!   their settings (fields with plain default values) and methods;
//! - writes the admin's API as Destrier: for each table, routes that list
//!   rows (search, filters, sorting, pages), read, create, change and
//!   delete one, run the class's actions, and give choices for references;
//!   plus signing in and out and a search over every table. They are
//!   attached to the server with `@app.get(...)` like any route, and use
//!   the tables' model functions, so the `sql` pass writes their queries.
//!
//! The page the admin shows is built from the same description (see
//! [`crate::admin_page`]): [`describe`] reads it from a loaded program.

use super::visit;
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::sql::analyze::Kind;
use crate::sql::schema;
use crate::stable::HashMap;
use crate::syntax::*;
use std::fmt::Write;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<admin>";

/// The table of admin accounts, added to the administered database.
pub const ACCOUNTS: &str = "AdminUser";

/// The table of changes made through the admin (`Admin(Blog, history =
/// true)`), added to the administered database.
pub const CHANGES: &str = "AdminChange";

/// What the admin of a program is made of.
#[derive(Clone, Debug)]
pub struct AdminSpec {
    /// The admin's full name (`admin`).
    pub name: String,
    /// The database's full name.
    pub database: String,
    /// The server serving it, by full name.
    pub server: Option<String>,
    pub title: String,
    pub per_page: i64,
    /// Changes are recorded in the `AdminChange` table.
    pub history: bool,
    pub tables: Vec<TableSpec>,
    /// The database's languages, the default first (for `Translated<T>`
    /// columns).
    pub languages: Vec<String>,
    pub span: Span,
}

/// A table as the admin shows it.
#[derive(Clone, Debug)]
pub struct TableSpec {
    /// The row class's full name.
    pub class: String,
    /// `Post`.
    pub short: String,
    /// `post`: in URLs.
    pub slug: String,
    /// `Posts`.
    pub label: String,
    pub columns: Vec<ColumnSpec>,
    /// The fields shown in the list, in order.
    pub list: Vec<String>,
    pub search: Vec<String>,
    pub filters: Vec<String>,
    /// `-id`, `title`: the order of the list when no column is picked.
    pub order: String,
    /// The class annotated with the table, by full name.
    pub admin_class: Option<String>,
    /// Its methods the admin calls, by name.
    pub methods: HashMap<String, MethodSpec>,
    /// `publish` for `action_publish`, in the order written.
    pub actions: Vec<String>,
    /// `title` for `view_title`.
    pub views: Vec<String>,
    /// `posts` for `column_posts`: list columns the server computes.
    pub computed: Vec<String>,
    /// Their labels, from `labels`, when not their name's words.
    pub computed_labels: HashMap<String, String>,
    /// The fields changed from the list itself (`editable`).
    pub editable: Vec<String>,
    /// Its many-to-many relations (`technologies: List<Technology>`),
    /// edited as lists of the related rows.
    pub many: Vec<ManySpec>,
    /// The rows referring to a row that its panel shows (`related`).
    pub related: Vec<RelatedSpec>,
    /// The form's groups: a title, and its fields.
    pub groups: Vec<(String, Vec<String>)>,
    /// The fields and relations in the order they are declared.
    pub declared: Vec<String>,
}

/// Rows of another table shown in a row's panel: a post's comments.
#[derive(Clone, Debug)]
pub struct RelatedSpec {
    /// The other table's index in the admin's tables.
    pub table: usize,
    /// Its reference to this one (`post_id`).
    pub field: String,
}

/// A many-to-many relation of a table, from the table declaring it.
#[derive(Clone, Debug)]
pub struct ManySpec {
    /// `technologies`.
    pub field: String,
    pub label: String,
    /// The related table's index in the admin's tables.
    pub target: usize,
}

/// A column of a table, `id` first.
#[derive(Clone, Debug)]
pub struct ColumnSpec {
    /// The field's name in the row class (`author_id` for a reference).
    pub field: String,
    pub label: String,
    /// `int`, `float`, `string`, `bool`, `date`, `instant`, `enum` or
    /// `reference`.
    pub kind: &'static str,
    pub optional: bool,
    pub has_default: bool,
    pub unique: bool,
    /// For an enum column: the enum's full name and its variants.
    pub enumeration: Option<(String, Vec<String>)>,
    /// For a reference: the referenced table's index in the admin's tables.
    pub reference: Option<usize>,
    /// The field's type, as full-name text (`time.Date?`).
    pub type_text: String,
    /// `text`, `textarea`, `password`, `email`, `url`, `color`, `file`,
    /// `image`, `markdown`: how the form shows it.
    pub widget: String,
    pub read_only: bool,
    pub hidden: bool,
    /// The column's default value, as declared.
    pub default: Option<Expression>,
    /// The field a slug column is filled from in the form (`slugs`), or
    /// empty.
    pub slug_from: String,
}

/// A method of an admin class.
#[derive(Clone, Debug)]
pub struct MethodSpec {
    /// Called on a value of the class (it uses `self`).
    pub instance: bool,
    /// It may fail (`-> T ! E`).
    pub fallible: bool,
}

impl TableSpec {
    /// The names of its columns and relations in the order declared, `id`
    /// first.
    pub fn order_of_fields(&self) -> Vec<String> {
        let mut found: Vec<String> = self
            .columns
            .iter()
            .map(|column| column.field.clone())
            .collect();
        let place = |field: &str| {
            self.declared
                .iter()
                .position(|name| name == field || field.strip_suffix("_id") == Some(name))
                .map_or(0, |at| at + 1)
        };
        found.extend(self.many.iter().map(|many| many.field.clone()));
        found.sort_by_key(|field| place(field));
        found
    }
}

impl ColumnSpec {
    pub fn is_key(&self) -> bool {
        self.field == "id"
    }

    /// Text, or text in each language (`Translated<String>`).
    pub fn is_text(&self) -> bool {
        self.kind == "string"
            || self.kind == "translated" && self.type_text.trim_end_matches('?') == "String"
    }
}

/// The function a built program with an admin runs for
/// `./app admin user add <name>` (`destrier_admin_command` in the runtime).
pub const ADD_ACCOUNT: &str = "admin#add_account";

/// Reads the admin of a loaded program (before the `web` and `sql`
/// passes): none when it has no `Admin(...)`. Takes nothing out of the
/// program.
pub fn describe(program: &Program) -> Result<Option<AdminSpec>, Vec<Diagnostic>> {
    let mut copy = program.clone();
    read(&mut copy)
}

/// Expands the admin of the program, if it has one.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let spec = match read(program) {
        Ok(Some(spec)) => spec,
        Ok(None) => return Vec::new(),
        Err(problems) => return problems,
    };
    let Some(server) = spec.server.clone() else {
        return vec![
            Diagnostic::error(
                format!("the admin `{}` is served by no server", spec.name),
                spec.span,
            )
            .with_label("never served")
            .with_help(format!(
                "name it in a server's settings: `Server(admin = {})`",
                short_name(&spec.name)
            )),
        ];
    };
    let mut writer = Writer {
        spec: &spec,
        server,
        source: String::new(),
        names: HashMap::default(),
        defaults: Vec::new(),
    };
    writer.write();
    let base = sources.end() + 1;
    let (mut generated, problems) = parser::parse_generated_at(&writer.source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, writer.source.clone()).at(base));
    if !problems.is_empty() {
        return problems;
    }
    crate::modules::rename_items(
        &mut generated.items,
        writer.names.clone(),
        HashMap::default(),
    );
    program.items.extend(generated.items);
    for function in writer.defaults.drain(..) {
        program.items.push(Item::Function(function));
    }
    Vec::new()
}

/// Turns the program into one that adds an admin account and does nothing
/// else (`dst admin user add app.dst <name>`): its top-level statements are
/// replaced by the creation of the account named by `DESTRIER_ADMIN_NAME`,
/// with the password in `DESTRIER_ADMIN_PASSWORD`, hashed with Argon2id.
pub fn adding_account(program: &mut Program, sources: &mut SourceMap) -> Result<(), String> {
    let spec = match describe(program) {
        Ok(Some(spec)) => spec,
        Ok(None) => return Err("the program has no admin: `admin = Admin(Database)`".to_string()),
        Err(_) => {
            return Err("the program's admin has problems: `dst check` shows them".to_string());
        }
    };
    let accounts = match spec.database.rsplit_once('.') {
        Some((module, _)) => format!("{module}.{ACCOUNTS}"),
        None => ACCOUNTS.to_string(),
    };
    let text = "admin#name = Name0(\"DESTRIER_ADMIN_NAME\") ?? \"\"\n\
                admin#password = Name0(\"DESTRIER_ADMIN_PASSWORD\") ?? \"\"\n\
                admin#made = Name1.create(name = admin#name, password = Name2(admin#password), joined = Name3())\n\
                match admin#made {\n    Failure(error) => Name4(\"cannot add the admin account: {error.message}\")\n    made => print(\"added the admin account `{made.name}`\")\n}\n";
    let base = sources.end() + 1;
    let (mut generated, problems) = parser::parse_generated_at(text, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, text).at(base));
    if !problems.is_empty() {
        return Err("cannot write the program adding an account".to_string());
    }
    let names: HashMap<String, String> = [
        ("Name0", "system.environment"),
        ("Name1", accounts.as_str()),
        ("Name2", "security.hash_password"),
        ("Name3", "time.now"),
        ("Name4", "panic"),
    ]
    .into_iter()
    .map(|(placeholder, full)| (placeholder.to_string(), full.to_string()))
    .collect();
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    program
        .items
        .retain(|item| !matches!(item, Item::Statement(_)));
    program.items.extend(generated.items);
    Ok(())
}

/// Finds the admin, adds the accounts table to its database, takes the
/// table annotations off their classes and the `admin` setting out of its
/// server, and describes it.
fn read(program: &mut Program) -> Result<Option<AdminSpec>, Vec<Diagnostic>> {
    let admins: Vec<App> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) if app.kind == AppKind::Admin => Some(app.clone()),
            _ => None,
        })
        .collect();
    let Some(app) = admins.first().cloned() else {
        return Ok(None);
    };
    let mut problems = Vec::new();
    if let Some(second) = admins.get(1) {
        problems.push(
            Diagnostic::error("a program has one admin", second.span)
                .with_label("a second admin")
                .with_help("one admin shows every table of its database"),
        );
    }
    program
        .items
        .retain(|item| !matches!(item, Item::App(found) if found.kind == AppKind::Admin));

    // `Admin(Blog, title = "...")`.
    let mut database_name = None;
    let mut title = "Admin".to_string();
    let mut per_page = 50;
    let mut history = false;
    for (index, argument) in app.arguments.iter().enumerate() {
        match (&argument.name, index) {
            (None, 0) => match &argument.value.kind {
                ExpressionKind::Name(name) => database_name = Some(name.clone()),
                _ => problems.push(
                    Diagnostic::error(
                        "an admin is of a database, named first",
                        argument.value.span,
                    )
                    .with_label("not a database's name")
                    .with_help("`Admin(Blog)`, where `database Blog on ... { ... }` is declared"),
                ),
            },
            (Some(name), _) if name.name == "title" => {
                match super::generate::string_literal(&argument.value) {
                    Some(text) => title = text,
                    None => problems.push(
                        Diagnostic::error(
                            format!("`{}` is a plain string", name.name),
                            argument.value.span,
                        )
                        .with_label("not a plain string")
                        .with_help("the admin's settings are read when the program is built"),
                    ),
                }
            }
            (Some(name), _) if name.name == "per_page" => match &argument.value.kind {
                ExpressionKind::Integer(count) if *count > 0 && *count <= 1000 => per_page = *count,
                _ => problems.push(
                    Diagnostic::error(
                        "`per_page` is a whole number from 1 to 1000",
                        argument.value.span,
                    )
                    .with_label("not a plain number in range"),
                ),
            },
            (Some(name), _) if name.name == "history" => match &argument.value.kind {
                ExpressionKind::Bool(on) => history = *on,
                _ => problems.push(
                    Diagnostic::error("`history` is `true` or `false`", argument.value.span)
                        .with_label("not a plain `true` or `false`")
                        .with_help("the admin's settings are read when the program is built"),
                ),
            },
            (Some(name), _) => problems.push(
                Diagnostic::error(
                    format!("an admin has no setting `{}`", name.name),
                    name.span,
                )
                .with_label("unknown setting")
                .with_help("the settings are `title`, `per_page` and `history`"),
            ),
            (None, _) => problems.push(
                Diagnostic::error(
                    "only the database is given without a name",
                    argument.value.span,
                )
                .with_label("name this setting")
                .with_help("`Admin(Blog, title = \"Blog admin\")`"),
            ),
        }
    }
    let Some(database_name) = database_name else {
        problems.push(
            Diagnostic::error("an admin needs its database", app.span)
                .with_label("no database named")
                .with_help("`Admin(Blog)`, where `database Blog on ... { ... }` is declared"),
        );
        return Err(problems);
    };
    let database_index = program.items.iter().position(
        |item| matches!(item, Item::Database(database) if database.name.name == database_name),
    );
    let Some(database_index) = database_index else {
        problems.push(
            Diagnostic::error(
                format!("no database `{database_name}`"),
                app.arguments[0].value.span,
            )
            .with_label("not a declared database")
            .with_help("an admin shows the tables of a `database Name on ... { ... }` declaration"),
        );
        return Err(problems);
    };

    // The admin's own tables, in the database's module.
    let own: Vec<String> = [ACCOUNTS, CHANGES]
        .iter()
        .map(|name| match database_name.rsplit_once('.') {
            Some((module, _)) => format!("{module}.{name}"),
            None => name.to_string(),
        })
        .take(if history { 2 } else { 1 })
        .collect();
    {
        let Item::Database(database) = &mut program.items[database_index] else {
            unreachable!("found above");
        };
        for (name, short) in own.iter().zip([ACCOUNTS, CHANGES]) {
            let taken = database.members.iter().any(
                |member| matches!(member, DatabaseMember::Table(table) if table.name.name == *name),
            );
            if taken {
                problems.push(
                    Diagnostic::error(
                        format!("the admin adds a table `{short}` itself"),
                        database.name.span,
                    )
                    .with_label("this database already has one")
                    .with_help(format!(
                        "rename your table: the admin keeps its {} in `{short}`",
                        if short == ACCOUNTS {
                            "accounts"
                        } else {
                            "history"
                        }
                    )),
                );
                return Err(problems);
            }
            database
                .members
                .push(DatabaseMember::Table(if short == ACCOUNTS {
                    accounts_table(name, app.span)
                } else {
                    changes_table(name, app.span)
                }));
        }
    }
    program.admin_accounts.extend(own.iter().cloned());

    // The server that names it.
    let mut server = None;
    for item in &mut program.items {
        let Item::App(found) = item else { continue };
        if found.kind != AppKind::Server {
            continue;
        }
        let before = found.arguments.len();
        let mut middleware = None;
        found.arguments.retain(|argument| {
            let named = argument.name.as_ref().map(|name| name.name.as_str());
            if named == Some("middleware") {
                middleware = Some(argument.value.clone());
            }
            !(named == Some("admin")
                && matches!(&argument.value.kind, ExpressionKind::Name(name) if *name == app.name.name))
        });
        if found.arguments.len() != before {
            if server.is_some() {
                problems.push(
                    Diagnostic::error("an admin is served by one server", found.span)
                        .with_label("a second server names it"),
                );
            }
            server = Some(found.name.name.clone());
            let sessions = middleware
                .as_ref()
                .is_some_and(|list| mentions_call(list, "server.sessions"));
            if !sessions {
                problems.push(
                    Diagnostic::error("the admin signs people in with the server's sessions", found.span)
                        .with_label("no `sessions(...)` among this server's middleware")
                        .with_help(
                            "add them: `middleware = [sessions(environment(\"SESSION_SECRET\") ?? panic(\"...\"))]`",
                        ),
                );
            }
        }
    }

    // The classes annotated with tables.
    let mut annotated: HashMap<String, (Class, Span)> = HashMap::default();
    for item in &mut program.items {
        let Item::Annotated(found) = item else {
            continue;
        };
        let Some(position) = found
            .annotations
            .iter()
            .position(|annotation| table_annotation(annotation, &app.name.name).is_some())
        else {
            continue;
        };
        let annotation = found.annotations.remove(position);
        let table = table_annotation(&annotation, &app.name.name).flatten();
        let Item::Class(class) = found.item.as_ref() else {
            problems.push(
                Diagnostic::error("`table` annotates a class", annotation.span)
                    .with_label("not on a class")
                    .with_help("`@admin.table(Post) class PostAdmin { ... }`"),
            );
            continue;
        };
        let Some(table) = table else {
            problems.push(
                Diagnostic::error("`table` names one table", annotation.span)
                    .with_label("expected a table's name")
                    .with_help("`@admin.table(Post)`"),
            );
            continue;
        };
        if let Some((_, earlier)) = annotated.get(&table) {
            problems.push(
                Diagnostic::error(
                    format!("`{}` has two admin classes", short_name(&table)),
                    annotation.span,
                )
                .with_label("a second class")
                .with_related(*earlier, "the first"),
            );
            continue;
        }
        annotated.insert(table, (class.clone(), annotation.span));
        if found.annotations.is_empty() {
            *item = Item::Class(class.clone());
        }
    }

    let Item::Database(database) = &program.items[database_index] else {
        unreachable!("found above");
    };
    // Each table's fields and relations, in the order they are declared.
    let declared: HashMap<String, Vec<String>> = database
        .members
        .iter()
        .filter_map(|member| match member {
            DatabaseMember::Table(table) => Some((
                table.name.name.clone(),
                table
                    .columns
                    .iter()
                    .map(|column| column.field.name.name.clone())
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    let schema = match schema::read(database) {
        Ok(schema) => schema,
        // The sql pass reports these.
        Err(_) => {
            return if problems.is_empty() {
                Ok(None)
            } else {
                Err(problems)
            };
        }
    };
    let enums: HashMap<String, Vec<String>> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Enum(enumeration) => Some((
                enumeration.name.name.clone(),
                enumeration
                    .variants
                    .iter()
                    .map(|variant| variant.name.clone())
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    let simple_variants: HashMap<String, bool> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Class(class) if class.name.name.contains('.') => {
                Some((class.name.name.clone(), class.fields.is_empty()))
            }
            _ => None,
        })
        .collect();

    // Which tables are shown: all but the accounts.
    let shown: Vec<usize> = schema
        .tables
        .iter()
        .enumerate()
        .filter(|(_, table)| {
            !own.contains(&table.class)
                && table.made_for.is_none()
                && table.translation_of.is_none()
        })
        .map(|(index, _)| index)
        .collect();
    let position_of: HashMap<usize, usize> = shown
        .iter()
        .enumerate()
        .map(|(position, index)| (*index, position))
        .collect();
    let mut tables = Vec::new();
    let mut related: HashMap<String, Expression> = HashMap::default();
    for &index in &shown {
        let table = &schema.tables[index];
        let mut columns = vec![ColumnSpec {
            field: "id".to_string(),
            label: "Id".to_string(),
            kind: "int",
            optional: false,
            has_default: true,
            unique: true,
            enumeration: None,
            reference: None,
            type_text: "Int".to_string(),
            widget: "text".to_string(),
            read_only: true,
            hidden: false,
            default: None,
            slug_from: String::new(),
        }];
        for column in table.columns.iter().filter(|column| column.name != "id") {
            let reference = column
                .reference
                .as_ref()
                .and_then(|reference| position_of.get(&reference.table).copied());
            let enumeration = column
                .enumeration
                .as_ref()
                .map(|name| (name.clone(), enums.get(name).cloned().unwrap_or_default()));
            let kind = if column.reference.is_some() {
                "reference"
            } else if enumeration.is_some() {
                "enum"
            } else {
                match column.kind {
                    Kind::Int => "int",
                    Kind::Float => "float",
                    Kind::String => "string",
                    Kind::Bool => "bool",
                    Kind::Date => "date",
                    Kind::Instant => "instant",
                    Kind::Uuid => "uuid",
                    Kind::Decimal(_) => "decimal",
                    // Edited as its JSON list: `[0.1, 0.2]`.
                    Kind::Vector(_) => "vector",
                }
            };
            let base = match (&enumeration, column.kind) {
                (Some((name, _)), _) => name.clone(),
                (None, Kind::Date) => "time.Date".to_string(),
                (None, Kind::Instant) => "time.Instant".to_string(),
                (None, Kind::Uuid) => "uuid.Uuid".to_string(),
                (None, Kind::Decimal(_)) => "decimal.Decimal".to_string(),
                (None, kind) => kind.destrier().to_string(),
            };
            // A reference to the accounts table is shown as its number.
            let read_only = column.reference.is_some() && reference.is_none()
                || enumeration.as_ref().is_some_and(|(name, variants)| {
                    variants.iter().any(|variant| {
                        !simple_variants
                            .get(&format!("{name}.{variant}"))
                            .copied()
                            .unwrap_or(true)
                    })
                });
            columns.push(ColumnSpec {
                field: column.name.clone(),
                label: words(
                    column
                        .reference
                        .as_ref()
                        .map_or(&column.name, |reference| &reference.name),
                ),
                kind,
                optional: column.optional,
                has_default: column.default.is_some() || column.optional,
                unique: column.unique,
                enumeration,
                reference,
                type_text: if column.optional {
                    format!("{base}?")
                } else {
                    base
                },
                widget: "text".to_string(),
                read_only,
                hidden: false,
                default: column.default.clone(),
                slug_from: String::new(),
            });
        }
        // `Translated<T>` columns: a value per language.
        for column in &table.translated {
            columns.push(ColumnSpec {
                field: column.name.clone(),
                label: words(&column.name),
                kind: "translated",
                optional: column.optional,
                has_default: false,
                unique: false,
                enumeration: None,
                reference: None,
                type_text: format!(
                    "{}{}",
                    column.kind.destrier(),
                    if column.optional { "?" } else { "" }
                ),
                widget: "text".to_string(),
                read_only: false,
                hidden: false,
                default: None,
                slug_from: String::new(),
            });
        }
        // In the order they are declared: translated columns come apart.
        let declared = declared.get(&table.class).cloned().unwrap_or_default();
        let place = |field: &str| {
            declared
                .iter()
                .position(|name| name == field || field.strip_suffix("_id") == Some(name))
                .map_or(0, |at| at + 1)
        };
        columns.sort_by_key(|column| place(&column.field));
        let short = table.short.clone();
        let slug = schema::snake_case(&short);
        let mut spec = TableSpec {
            class: table.class.clone(),
            label: plural(&words(&short)),
            short,
            slug,
            list: Vec::new(),
            search: Vec::new(),
            filters: Vec::new(),
            order: "-id".to_string(),
            admin_class: None,
            methods: HashMap::default(),
            actions: Vec::new(),
            views: Vec::new(),
            computed: Vec::new(),
            computed_labels: HashMap::default(),
            editable: Vec::new(),
            many: schema
                .relations
                .iter()
                .filter(|relation| relation.owner == index && !relation.through)
                .filter_map(|relation| {
                    Some(ManySpec {
                        field: relation.name.clone(),
                        label: words(&relation.name),
                        target: *position_of.get(&relation.target)?,
                    })
                })
                .collect(),
            related: Vec::new(),
            groups: Vec::new(),
            declared: declared.clone(),
            columns,
        };
        // Defaults: the first columns, the texts, what can be picked.
        spec.list = spec
            .columns
            .iter()
            .filter(|column| !column.is_key() && column.widget != "password")
            .take(5)
            .map(|column| column.field.clone())
            .collect();
        spec.search = spec
            .columns
            .iter()
            .filter(|column| column.is_text() && !column.optional)
            .map(|column| column.field.clone())
            .collect();
        spec.filters = spec
            .columns
            .iter()
            .filter(|column| {
                matches!(
                    column.kind,
                    "bool" | "enum" | "reference" | "date" | "instant"
                ) && !column.read_only
            })
            .map(|column| column.field.clone())
            .collect();
        if let Some((class, span)) = annotated.remove(&table.class)
            && let Some(setting) = read_class(&mut spec, &class, span, &mut problems)
        {
            related.insert(table.class.clone(), setting);
        }
        tables.push(spec);
    }
    // `related` names tables, so it is read once all are described.
    let found: Vec<(usize, Vec<RelatedSpec>)> = tables
        .iter()
        .enumerate()
        .filter_map(|(index, table)| {
            let setting = related.get(&table.class)?;
            Some((
                index,
                related_tables(&tables, index, setting, &mut problems),
            ))
        })
        .collect();
    for (index, related) in found {
        tables[index].related = related;
    }
    for (table, (_, span)) in annotated {
        problems.push(
            Diagnostic::error(
                format!(
                    "`{}` is not a table of `{database_name}`",
                    short_name(&table)
                ),
                span,
            )
            .with_label("no such table")
            .with_help(
                "annotate the class with one of the database's tables: `@admin.table(Post)`",
            ),
        );
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Some(AdminSpec {
        name: app.name.name.clone(),
        database: database_name,
        server,
        title,
        per_page,
        history,
        tables,
        languages: schema.languages.clone(),
        span: app.span,
    }))
}

/// `@admin.table(Post)`: `Some(Some(table))`, or `Some(None)` when the
/// annotation is `admin.table` with something other than one name.
fn table_annotation(annotation: &Expression, admin: &str) -> Option<Option<String>> {
    let ExpressionKind::Call { callee, arguments } = &annotation.kind else {
        return None;
    };
    let ExpressionKind::Field { object, field } = &callee.kind else {
        return None;
    };
    if field.name != "table" || !matches!(&object.kind, ExpressionKind::Name(name) if name == admin)
    {
        return None;
    }
    match arguments.as_slice() {
        [Argument { name: None, value }] => match &value.kind {
            ExpressionKind::Name(name) => Some(Some(name.clone())),
            _ => Some(None),
        },
        _ => Some(None),
    }
}

/// The tables a `related` setting names: `["Comment"]`, or
/// `["Post.author"]` when the table refers to this one more than once.
fn related_tables(
    tables: &[TableSpec],
    index: usize,
    setting: &Expression,
    problems: &mut Vec<Diagnostic>,
) -> Vec<RelatedSpec> {
    let short = &tables[index].short;
    let ExpressionKind::List(items) = &setting.kind else {
        problems.push(
            Diagnostic::error("`related` is a list of table names", setting.span)
                .with_label("not a plain list")
                .with_help("`related: List<String> = [\"Comment\"]`"),
        );
        return Vec::new();
    };
    let mut found = Vec::new();
    for item in items {
        let Some(name) = super::generate::string_literal(item) else {
            problems.push(
                Diagnostic::error("a table is named by a plain string", item.span)
                    .with_label("not a plain string"),
            );
            continue;
        };
        let (table_name, reference) = match name.split_once('.') {
            Some((table, reference)) => (table, Some(reference)),
            None => (name.as_str(), None),
        };
        let Some(other) = tables.iter().position(|table| table.short == table_name) else {
            problems.push(
                Diagnostic::error(format!("the admin has no table `{table_name}`"), item.span)
                    .with_label("not a table"),
            );
            continue;
        };
        let fields: Vec<&str> = tables[other]
            .columns
            .iter()
            .filter(|column| column.reference == Some(index))
            .map(|column| column.field.as_str())
            .collect();
        let bare = |field: &str| field.strip_suffix("_id").unwrap_or(field).to_string();
        let chosen = match (reference, fields.as_slice()) {
            (None, [only]) => Some(only.to_string()),
            (Some(wanted), _) => fields
                .iter()
                .find(|field| **field == wanted || bare(field) == wanted)
                .map(|field| field.to_string()),
            _ => None,
        };
        match chosen {
            Some(field) => found.push(RelatedSpec {
                table: other,
                field,
            }),
            None if reference.is_none() && fields.len() > 1 => {
                let choices: Vec<String> = fields
                    .iter()
                    .map(|field| format!("`\"{table_name}.{}\"`", bare(field)))
                    .collect();
                problems.push(
                    Diagnostic::error(
                        format!("`{table_name}` refers to `{short}` more than once"),
                        item.span,
                    )
                    .with_label("which reference?")
                    .with_help(format!("write {}", choices.join(" or "))),
                );
            }
            None => problems.push(
                Diagnostic::error(format!("`{name}` does not refer to `{short}`"), item.span)
                    .with_label(format!("no reference to `{short}`"))
                    .with_help("a related table has a column of this table's type"),
            ),
        }
    }
    found
}

/// The settings and methods of a table's admin class. Gives its `related`
/// setting, which names other tables.
fn read_class(
    spec: &mut TableSpec,
    class: &Class,
    span: Span,
    problems: &mut Vec<Diagnostic>,
) -> Option<Expression> {
    let mut related = None;
    // Where the table's name is given.
    let mut named: Option<Span> = None;
    spec.admin_class = Some(class.name.name.clone());
    let fields: Vec<String> = spec
        .columns
        .iter()
        .map(|column| column.field.clone())
        .collect();
    // A name given in settings may be the reference's own name (`author`).
    let field_of = |name: &str| -> Option<String> {
        if fields.iter().any(|field| field == name) {
            Some(name.to_string())
        } else {
            let with_id = format!("{name}_id");
            fields.iter().find(|field| **field == with_id).cloned()
        }
    };
    // `column_posts(row) -> String`: a list column the server computes.
    let computed: Vec<String> = class
        .methods
        .iter()
        .filter_map(|method| method.name.name.strip_prefix("column_"))
        .map(str::to_string)
        .collect();
    let mut editable_span = None;
    let names_in = |value: &Expression,
                    setting: &str,
                    problems: &mut Vec<Diagnostic>|
     -> Vec<String> {
        let ExpressionKind::List(items) = &value.kind else {
            problems.push(
                Diagnostic::error(format!("`{setting}` is a list of column names"), value.span)
                    .with_label("not a plain list")
                    .with_help("the admin's settings are read when the program is built"),
            );
            return Vec::new();
        };
        let mut found = Vec::new();
        for item in items {
            match super::generate::string_literal(item) {
                    Some(name) => match field_of(&name) {
                        Some(field) => found.push(field),
                        None if setting == "columns" && computed.contains(&name) => {
                            found.push(name)
                        }
                        None => problems.push(
                            Diagnostic::error(
                                format!("`{}` has no column `{name}`", spec.short),
                                item.span,
                            )
                            .with_label("not a column")
                            .with_help(if setting == "columns" {
                                format!(
                                    "its columns are {}; a `column_{name}(row) -> String` method adds one computed on the server",
                                    fields.join(", ")
                                )
                            } else {
                                format!("its columns are {}", fields.join(", "))
                            }),
                        ),
                    },
                    None => problems.push(
                        Diagnostic::error("a column is named by a plain string", item.span)
                            .with_label("not a plain string"),
                    ),
                }
        }
        found
    };
    for field in &class.fields {
        let name = field.name.name.as_str();
        let Some(value) = &field.default else {
            problems.push(
                Diagnostic::error(
                    format!("the admin setting `{name}` needs its value"),
                    field.name.span,
                )
                .with_label("no default value")
                .with_help(format!(
                    "`{name}: Type = value`: the admin reads it when the program is built"
                )),
            );
            continue;
        };
        match name {
            "columns" => spec.list = names_in(value, name, problems),
            // `editable: List<String> = ["featured"]`: changed in the list.
            "editable" => {
                spec.editable = names_in(value, name, problems);
                editable_span = Some(value.span);
            }
            "search" => {
                spec.search = names_in(value, name, problems);
                for field in &spec.search {
                    let column = spec.columns.iter().find(|column| column.field == *field);
                    if column.is_some_and(|column| !column.is_text()) {
                        problems.push(
                            Diagnostic::error(format!("`{field}` is not text, so it cannot be searched"), value.span)
                                .with_label("searched columns hold `String`s"),
                        );
                    }
                }
            }
            "filters" => {
                spec.filters = names_in(value, name, problems);
                for field in &spec.filters {
                    let column = spec.columns.iter().find(|column| column.field == *field);
                    if column.is_some_and(|column| {
                        !matches!(column.kind, "bool" | "enum" | "reference" | "date" | "instant")
                    }) {
                        problems.push(
                            Diagnostic::error(format!("`{field}` cannot be a filter"), value.span)
                                .with_label("filters are Bool, enum, reference, Date and Instant columns"),
                        );
                    }
                }
            }
            "related" => related = Some(value.clone()),
            // `groups: Map<String, List<String>> = Map("Dates" -> ["day"])`.
            "groups" => {
                let relations: Vec<String> =
                    spec.many.iter().map(|many| many.field.clone()).collect();
                let mut placed: Vec<String> = Vec::new();
                for (title, names, span) in map_entries(value, name, problems) {
                    let Some(title) = super::generate::string_literal(title) else {
                        problems.push(
                            Diagnostic::error("a group's title is a plain string", span)
                                .with_label("not a plain string"),
                        );
                        continue;
                    };
                    let ExpressionKind::List(items) = &names.kind else {
                        problems.push(
                            Diagnostic::error("a group is a list of column names", names.span)
                                .with_label("not a plain list")
                                .with_help("`Map(\"Dates\" -> [\"day\", \"created\"])`"),
                        );
                        continue;
                    };
                    let mut fields_in = Vec::new();
                    for item in items {
                        let found = super::generate::string_literal(item);
                        let field = found.as_deref().and_then(|name| {
                            field_of(name)
                                .or_else(|| relations.iter().find(|field| *field == name).cloned())
                        });
                        match field {
                            Some(field) if placed.contains(&field) => problems.push(
                                Diagnostic::error(
                                    format!("`{field}` is in two places of `groups`"),
                                    item.span,
                                )
                                .with_label("already in a group"),
                            ),
                            Some(field) => {
                                placed.push(field.clone());
                                fields_in.push(field);
                            }
                            None => problems.push(
                                Diagnostic::error(
                                    format!(
                                        "`{}` has no column `{}`",
                                        spec.short,
                                        found.unwrap_or_default()
                                    ),
                                    item.span,
                                )
                                .with_label("not a column"),
                            ),
                        }
                    }
                    spec.groups.push((title, fields_in));
                }
            }
            "read_only" | "hidden" => {
                for field in names_in(value, name, problems) {
                    if let Some(column) = spec.columns.iter_mut().find(|column| column.field == field) {
                        if name == "read_only" {
                            column.read_only = true;
                        } else {
                            column.hidden = true;
                        }
                    }
                }
            }
            "order" => match super::generate::string_literal(value) {
                Some(text) => {
                    let bare = text.trim_start_matches('-');
                    match field_of(bare) {
                        Some(field) => {
                            spec.order = if text.starts_with('-') { format!("-{field}") } else { field }
                        }
                        None => problems.push(
                            Diagnostic::error(format!("`{}` has no column `{bare}`", spec.short), value.span)
                                .with_label("not a column")
                                .with_help("`order: String = \"-published_on\"`: a column, `-` first for the largest first"),
                        ),
                    }
                }
                None => problems.push(
                    Diagnostic::error("`order` is a plain string", value.span).with_label("not a plain string"),
                ),
            },
            // The table's name: `title`, or `label` as it was first called,
            // which a class with a `label` method cannot use.
            "title" | "label" => {
                if let Some(first) = named.replace(field.name.span) {
                    problems.push(
                        Diagnostic::error("the table's name is given twice", field.name.span)
                            .with_label("`title` and `label` are the same setting")
                            .with_related(first, "first given here"),
                    );
                }
                let method = class.methods.iter().find(|method| method.name.name == *name);
                if name == "label" && let Some(method) = method {
                    problems.push(
                        Diagnostic::error(
                            format!("`{}` has two members named `label`", class.name.name),
                            field.name.span,
                        )
                        .with_label("names the table")
                        .with_related(method.name.span, "names a row")
                        .with_help("call the setting `title`: `title: String = \"...\"`"),
                    );
                }
                match super::generate::string_literal(value) {
                    Some(text) => spec.label = text,
                    None => problems.push(
                        Diagnostic::error(format!("`{name}` is a plain string"), value.span)
                            .with_label("not a plain string"),
                    ),
                }
            }
            "labels" | "widgets" => {
                for (key, text, span) in pairs(value, name, problems) {
                    if name == "labels" && field_of(&key).is_none() && computed.contains(&key) {
                        spec.computed_labels.insert(key, text);
                        continue;
                    }
                    let Some(field) = field_of(&key) else {
                        problems.push(
                            Diagnostic::error(format!("`{}` has no column `{key}`", spec.short), span)
                                .with_label("not a column"),
                        );
                        continue;
                    };
                    if name == "widgets" && !WIDGETS.contains(&text.as_str()) {
                        problems.push(
                            Diagnostic::error(format!("no widget `{text}`"), span)
                                .with_label("unknown widget")
                                .with_help(format!("the widgets are {}", WIDGETS.join(", "))),
                        );
                        continue;
                    }
                    if let Some(column) = spec.columns.iter_mut().find(|column| column.field == field) {
                        if name == "labels" {
                            column.label = text;
                        } else {
                            if matches!(text.as_str(), "file" | "image" | "textarea" | "markdown" | "password" | "email" | "url" | "color")
                                && !column.is_text()
                            {
                                problems.push(
                                    Diagnostic::error(format!("`{text}` is a widget for text columns"), span)
                                        .with_label(format!("`{field}` is not a `String`")),
                                );
                            }
                            column.widget = text;
                        }
                    }
                }
            }
            // `slugs: Map<String, String> = Map("slug" -> "title")`: the form
            // fills `slug` from `title` until the slug is edited by hand.
            "slugs" => {
                for (key, text, span) in pairs(value, name, problems) {
                    let (Some(slug), Some(source)) = (field_of(&key), field_of(&text)) else {
                        problems.push(
                            Diagnostic::error(format!("`{}` has no column `{}`", spec.short, if field_of(&key).is_none() { &key } else { &text }), span)
                                .with_label("not a column"),
                        );
                        continue;
                    };
                    let text_column = |field: &str| {
                        spec.columns.iter().any(|column| column.field == field && column.is_text())
                    };
                    if !text_column(&slug) || !text_column(&source) {
                        problems.push(
                            Diagnostic::error("a slug is filled from text into text", span)
                                .with_label("both columns hold `String`s"),
                        );
                        continue;
                    }
                    if let Some(column) = spec.columns.iter_mut().find(|column| column.field == slug) {
                        column.slug_from = source;
                    }
                }
            }
            _ => problems.push(
                Diagnostic::error(format!("an admin class has no setting `{name}`"), field.name.span)
                    .with_label("unknown setting")
                    .with_help(
                        "the settings are title, columns, search, filters, order, read_only, hidden, labels, widgets, slugs, editable, groups and related",
                    ),
            ),
        }
    }
    if let Some(span) = editable_span {
        for field in &spec.editable {
            let column = spec.columns.iter().find(|column| column.field == *field);
            let problem = if !spec.list.contains(field) {
                Some("an editable column is one of `columns`")
            } else if column.is_some_and(|column| column.read_only || field == "id") {
                Some("a read-only column cannot be edited")
            } else if column.is_some_and(|column| {
                !matches!(
                    column.kind,
                    "bool" | "int" | "float" | "string" | "enum" | "date"
                ) || !matches!(column.widget.as_str(), "text" | "email" | "url" | "color")
            }) {
                Some("the list edits Bool, Int, Float, String, enum and Date columns")
            } else {
                None
            };
            if let Some(problem) = problem {
                problems.push(
                    Diagnostic::error(format!("`{field}` cannot be edited in the list"), span)
                        .with_label(problem),
                );
            }
        }
    }
    for method in &class.methods {
        let name = method.name.name.clone();
        let instance = method
            .parameters
            .iter()
            .any(|parameter| matches!(parameter, Parameter::SelfParameter(_)))
            || method.body.mentions_self();
        let fallible = matches!(
            method.return_type.as_ref().map(|found| &found.kind),
            Some(TypeKind::Fallible { .. })
        );
        let known = matches!(
            name.as_str(),
            "label"
                | "validate"
                | "can_view"
                | "can_add"
                | "can_edit"
                | "can_delete"
                | "view_panel"
        );
        if let Some(action) = name.strip_prefix("action_") {
            spec.actions.push(action.to_string());
        } else if let Some(column) = name.strip_prefix("column_") {
            if field_of(column).is_some() {
                problems.push(
                    Diagnostic::error(
                        format!("`{}` already has a column `{column}`", spec.short),
                        method.name.span,
                    )
                    .with_label("a computed column needs a name of its own")
                    .with_help("`view_<column>` changes how a column of the table is shown"),
                );
                continue;
            }
            spec.computed.push(column.to_string());
        } else if let Some(field) = name.strip_prefix("view_")
            && name != "view_panel"
        {
            match field_of(field) {
                Some(field) => spec.views.push(field),
                None => problems.push(
                    Diagnostic::error(
                        format!("`{}` has no column `{field}` to view", spec.short),
                        method.name.span,
                    )
                    .with_label("not a column")
                    .with_help(
                        "`view_<column>` shows a column; `view_panel` adds to a row's panel",
                    ),
                ),
            }
        } else if !known {
            // The class's own helpers.
            continue;
        }
        spec.methods.insert(name, MethodSpec { instance, fallible });
    }
    let _ = span;
    related
}

/// The widgets a column may use.
pub const WIDGETS: [&str; 9] = [
    "text", "textarea", "markdown", "password", "email", "url", "color", "file", "image",
];

/// The entries of a setting written `Map(key -> value, ...)`.
fn map_entries<'a>(
    value: &'a Expression,
    setting: &str,
    problems: &mut Vec<Diagnostic>,
) -> Vec<(&'a Expression, &'a Expression, Span)> {
    let mut found = Vec::new();
    let arguments = match &value.kind {
        ExpressionKind::Call { callee, arguments } if matches!(&callee.kind, ExpressionKind::Name(name) if name == "Map") => {
            arguments
        }
        _ => {
            problems.push(
                Diagnostic::error(
                    if setting == "groups" {
                        "`groups` is a `Map` of titles and column names".to_string()
                    } else {
                        format!("`{setting}` is a `Map` of plain strings")
                    },
                    value.span,
                )
                .with_label("not a `Map(...)`")
                .with_help(if setting == "groups" {
                    "`groups: Map<String, List<String>> = Map(\"Dates\" -> [\"day\"])`".to_string()
                } else {
                    format!("`{setting}: Map<String, String> = Map(\"title\" -> \"...\")`")
                }),
            );
            return found;
        }
    };
    for argument in arguments {
        match &argument.value.kind {
            ExpressionKind::Binary {
                operator: BinaryOperator::Pair,
                left,
                right,
            } => found.push((&**left, &**right, argument.value.span)),
            _ => problems.push(
                Diagnostic::error("each entry is `\"name\" -> \"value\"`", argument.value.span)
                    .with_label("not a pair"),
            ),
        }
    }
    found
}

/// `Map("title" -> "Headline", ...)`, as plain strings.
fn pairs(
    value: &Expression,
    setting: &str,
    problems: &mut Vec<Diagnostic>,
) -> Vec<(String, String, Span)> {
    let mut found = Vec::new();
    for (left, right, span) in map_entries(value, setting, problems) {
        match (
            super::generate::string_literal(left),
            super::generate::string_literal(right),
        ) {
            (Some(key), Some(text)) => found.push((key, text, span)),
            _ => problems.push(
                Diagnostic::error(
                    "each entry is `\"name\" -> \"value\"`, both plain strings",
                    span,
                )
                .with_label("not plain strings"),
            ),
        }
    }
    found
}

/// The database the program's admin shows (`Blog` in `Admin(Blog)`), as
/// named in the program, before the admin is expanded.
pub fn admin_database(program: &Program) -> Option<String> {
    program.items.iter().find_map(|item| match item {
        Item::App(app) if app.kind == AppKind::Admin => match &app.arguments.first()?.value.kind {
            ExpressionKind::Name(name) => Some(name.clone()),
            _ => None,
        },
        _ => None,
    })
}

/// Whether the program's admin records its changes (`history = true`).
fn records_changes(program: &Program) -> bool {
    program.items.iter().any(|item| {
        matches!(item, Item::App(app) if app.kind == AppKind::Admin
        && app.arguments.iter().any(|argument| {
            argument.name.as_ref().is_some_and(|name| name.name == "history")
                && matches!(argument.value.kind, ExpressionKind::Bool(true))
        }))
    })
}

/// The tables the program's admin adds to its database: `AdminUser`, and
/// `AdminChange` when it records its changes.
pub fn own_tables(program: &Program) -> Vec<&'static str> {
    match records_changes(program) {
        true => vec![ACCOUNTS, CHANGES],
        false => vec![ACCOUNTS],
    }
}

/// Adds the admin's own tables (`own_tables`) to a database declared as
/// written (short names), unless it has them: what `dst migrations make`
/// diffs.
pub fn add_own_tables(database: &mut Database, names: &[&str]) {
    for &name in names {
        let taken = database.members.iter().any(
            |member| matches!(member, DatabaseMember::Table(table) if table.name.name == name),
        );
        if !taken {
            let span = database.name.span;
            database
                .members
                .push(DatabaseMember::Table(if name == ACCOUNTS {
                    accounts_table(name, span)
                } else {
                    changes_table(name, span)
                }));
        }
    }
}

/// The accounts table: `table AdminUser { name: String unique  password:
/// String  joined: Instant }`.
fn accounts_table(name: &str, span: Span) -> Table {
    own_table(
        name,
        &[
            ("name", "String", true),
            ("password", "String", false),
            ("joined", "time.Instant", false),
        ],
        span,
    )
}

/// The table of changes: when, by whom, the row (its table's name in URLs,
/// its id and its label then), what was done (`added`, `changed`, `deleted`
/// or an action's name) and the labels of the fields changed.
fn changes_table(name: &str, span: Span) -> Table {
    own_table(
        name,
        &[
            ("at", "time.Instant", false),
            ("who", "String", false),
            ("table_name", "String", false),
            ("row_id", "Int", false),
            ("label", "String", false),
            ("done", "String", false),
            ("fields", "String", false),
        ],
        span,
    )
}

/// A table of the admin's own, its columns as (name, type, unique).
fn own_table(name: &str, columns: &[(&str, &str, bool)], span: Span) -> Table {
    let identifier = |text: &str| Identifier {
        name: text.to_string(),
        span,
    };
    let column = |(field, type_name, unique): &(&str, &str, bool)| Column {
        field: Field {
            name: identifier(field),
            type_expression: TypeExpression {
                kind: TypeKind::Named {
                    name: identifier(type_name),
                    arguments: Vec::new(),
                },
                span,
            },
            exposed: false,
            default: None,
        },
        unique: *unique,
        on_delete: None,
        through: None,
        back: None,
        dimensions: None,
        index: None,
    };
    Table {
        name: identifier(name),
        columns: columns.iter().map(column).collect(),
        unique: Vec::new(),
        span,
    }
}

/// Whether `expression` calls the function `name` anywhere inside.
fn mentions_call(expression: &Expression, name: &str) -> bool {
    struct Finder<'a> {
        name: &'a str,
        found: bool,
    }
    impl visit::Visitor for Finder<'_> {
        fn expression(&mut self, expression: &mut Expression) {
            if let ExpressionKind::Call { callee, .. } = &expression.kind
                && matches!(&callee.kind, ExpressionKind::Name(found) if found == self.name)
            {
                self.found = true;
            }
            visit::walk_expression(self, expression);
        }
    }
    let mut finder = Finder { name, found: false };
    let mut copy = expression.clone();
    visit::Visitor::expression(&mut finder, &mut copy);
    finder.found
}

fn short_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// `published_on` and `PublishedOn` as `Published on`.
pub fn words(name: &str) -> String {
    let snake = schema::snake_case(name);
    let mut text = snake.replace('_', " ");
    if let Some(first) = text.get(0..1) {
        let upper = first.to_uppercase();
        text.replace_range(0..1, &upper);
    }
    text
}

/// `Post` as `Posts`, `Category` as `Categories`.
fn plural(text: &str) -> String {
    if text.ends_with('s') || text.ends_with('x') || text.ends_with("sh") || text.ends_with("ch") {
        format!("{text}es")
    } else if text.ends_with('y')
        && !text.ends_with("ay")
        && !text.ends_with("ey")
        && !text.ends_with("oy")
        && !text.ends_with("uy")
    {
        format!("{}ies", &text[..text.len() - 1])
    } else {
        format!("{text}s")
    }
}

/// Writes the admin's API.
struct Writer<'a> {
    spec: &'a AdminSpec,
    server: String,
    source: String,
    /// Placeholders (`Name3`) for full names.
    names: HashMap<String, String>,
    /// The functions giving the columns' default values, as syntax.
    defaults: Vec<Function>,
}

impl Writer<'_> {
    /// A placeholder standing for a full name.
    fn n(&mut self, full: &str) -> String {
        if let Some((placeholder, _)) = self.names.iter().find(|(_, name)| *name == full) {
            return placeholder.clone();
        }
        let placeholder = format!("Name{}", self.names.len());
        self.names.insert(placeholder.clone(), full.to_string());
        placeholder
    }

    /// A type written with full names, as placeholders: `time.Date?`.
    fn type_of(&mut self, text: &str) -> String {
        let (base, optional) = match text.strip_suffix('?') {
            Some(base) => (base, "?"),
            None => (text, ""),
        };
        let base = if base.contains('.') {
            self.n(base)
        } else {
            base.to_string()
        };
        format!("{base}{optional}")
    }

    fn accounts(&mut self) -> String {
        let full = match self.spec.database.rsplit_once('.') {
            Some((module, _)) => format!("{module}.{ACCOUNTS}"),
            None => ACCOUNTS.to_string(),
        };
        self.n(&full)
    }

    /// The table of changes (`history = true`).
    fn changes(&mut self) -> String {
        let full = match self.spec.database.rsplit_once('.') {
            Some((module, _)) => format!("{module}.{CHANGES}"),
            None => CHANGES.to_string(),
        };
        self.n(&full)
    }

    /// Calls a method of a table's admin class.
    fn hook(&mut self, table: &TableSpec, method: &str, arguments: &str) -> Option<String> {
        let found = table.methods.get(method)?.clone();
        let class = self.n(table.admin_class.as_ref()?);
        Some(if found.instance {
            format!("{class}().{method}({arguments})")
        } else {
            format!("{class}.{method}({arguments})")
        })
    }

    fn write(&mut self) {
        let server = self.n(&self.server.clone());
        let signed_in = self.n("server.SignedIn");
        let sign_in = self.n("server.SignIn");
        let sign_out = self.n("server.SignOut");
        let sql_error = self.n("sql.SqlError");
        let verify = self.n("security.verify_password");
        let request = self.n("http.Request");
        let limit = self.n("server.Limit");
        let network = self.n("server.client_network");
        let duration = self.n("time.Duration");
        let administrator = self.n("admin.Administrator");
        let accounts = self.accounts();
        let instant = self.n("time.Instant");
        let mut out = String::new();
        // `./app admin user add <name>`: the built program's runtime calls
        // this instead of the script, with the name and password in its
        // environment.
        {
            let environment = self.n("system.environment");
            let hash = self.n("security.hash_password");
            let now = self.n("time.now");
            let panic = self.n("panic");
            let _ = write!(
                out,
                "fun {ADD_ACCOUNT}() -> () {{\n    name = {environment}(\"DESTRIER_ADMIN_NAME\") ?? \"\"\n    password = {environment}(\"DESTRIER_ADMIN_PASSWORD\") ?? \"\"\n    made = {accounts}.create(name = name, password = {hash}(password), joined = {now}())\n    match made {{\n        Failure(error) => {panic}(\"cannot add the admin account: {{error.message}}\")\n        added => print(\"added the admin account `{{added.name}}`\")\n    }}\n}}\n\n"
            );
        }
        let _ = write!(
            out,
            r#"class admin#Session {{
    admin: Int
}}

class admin#Problem {{
    message: String
    field: String = ""
    code: Int = 400

    fun status() -> Int {{
        self.code
    }}

    fun from(error: {sql_error}) -> admin#Problem {{
        admin#Problem(error.message, "", 500)
    }}
}}

class admin#Credentials {{
    name: String
    password: String
}}

class admin#Choice {{
    id: Int
    label: String
}}

class admin#Hit {{
    table: String
    id: Int
    label: String
}}

class admin#Ids {{
    ids: List<Int>
}}

class admin#Done {{
    message: String
}}

class admin#Deleted {{
    deleted: Int
}}

class admin#Count {{
    table: String
    total: Int
    can_add: Bool
}}

class admin#Change {{
    at: {instant}
    who: String
    table: String
    row: Int
    label: String
    done: String
    fields: String
}}

class admin#Home {{
    tables: List<admin#Count>
    changes: List<admin#Change>
}}

class admin#Stored {{
    path: String
}}

fun admin#who(session: admin#Session) -> {administrator} ! admin#Problem {{
    found = {accounts}.filter({accounts}.id == session.admin).first()!
    account = found ?? fail admin#Problem("signed out", "", 401)
    {administrator}(account.id, account.name)
}}

fun admin#refused(error: {sql_error}) -> admin#Problem {{
    admin#Problem(error.message, "", 400)
}}

fun admin#kept(error: {sql_error}) -> admin#Problem {{
    if error.message.lowercase().contains("foreign key") {{
        admin#Problem("other rows still refer to this one: change or delete them first", "", 400)
    }} else {{
        admin#refused(error)
    }}
}}

@{server}.post("/admin/api/sign-in", docs = false)
fun admin#sign_in(request: {request}, credentials: admin#Credentials) -> {sign_in}<admin#Session> ! admin#Problem {{
    fun named(asked: {request}) -> String {{
        credentials.name.lowercase()
    }}
    // Passwords cannot be guessed at length, from one place nor from many.
    limits = [
        {limit}(30, {duration}.of_minutes(15), name = "admin sign-in from", key = {network}),
        {limit}(300, {duration}.of_hours(1), name = "admin sign-in as", key = named),
    ]
    fun refused(limit: {limit}) -> Bool {{
        match limit.take(request) {{
            Failure(_) => true
            _ => false
        }}
    }}
    if limits.any(refused) {{
        fail admin#Problem("too many attempts: try again in a few minutes", "", 429)
    }}
    found = {accounts}.filter({accounts}.name == credentials.name).first()!
    // (Without an account it takes as long, and says the same.)
    right = {verify}(credentials.password, found? {{ found.password }})
    account = found ?? fail admin#Problem("wrong name or password", "", 401)
    if !right {{
        fail admin#Problem("wrong name or password", "", 401)
    }}
    {sign_in}(admin#Session(account.id))
}}

@{server}.post("/admin/api/sign-out", docs = false)
fun admin#sign_out() -> {sign_out} {{
    {sign_out}()
}}

@{server}.get("/admin/api/me", docs = false)
fun admin#me(session: {signed_in}<admin#Session>) -> {administrator} ! admin#Problem {{
    admin#who(session)!
}}

"#
        );
        // Search over every table, for the page's jump box.
        let _ = write!(
            out,
            "@{server}.get(\"/admin/api/search\", docs = false)\nfun admin#search(session: {signed_in}<admin#Session>, q: String = \"\") -> List<admin#Hit> ! admin#Problem {{\n    who = admin#who(session)!\n    none#: List<admin#Hit> = []\n"
        );
        let mut joined = "none#".to_string();
        for (index, table) in self.spec.tables.iter().enumerate() {
            if table.search.is_empty() {
                continue;
            }
            let _ = writeln!(out, "    hits#{index} = admin#{}#hits(who, q)!", table.slug);
            joined = format!("{joined}.append_all(hits#{index})");
        }
        let _ = write!(out, "    {joined}\n}}\n\n");
        if self.spec.history {
            let changes = self.changes();
            let now = self.n("time.now");
            let _ = write!(
                out,
                "fun admin#note(who: {administrator}, table: String, row: Int, label: String, done: String, fields: String = \"\") -> () ! {sql_error} {{\n    {changes}.create(at = {now}(), who = who.name, table_name = table, row_id = row, label = label, done = done, fields = fields)!\n    ()\n}}\n\n\
                 fun admin#change(change: {changes}) -> admin#Change {{\n    admin#Change(change.at, change.who, change.table_name, change.row_id, change.label, change.done, change.fields)\n}}\n\n"
            );
        }
        // The home page: how many rows each table has, and what changed.
        let mut counts = Vec::new();
        for table in &self.spec.tables {
            counts.push(format!("admin#{}#counted(who)!", table.slug));
        }
        let recent = if self.spec.history {
            let changes = self.changes();
            // Tables showing only some rows keep their changes to
            // themselves: each row's panel shows its own.
            let kept: String = self
                .spec
                .tables
                .iter()
                .filter(|table| table.methods.contains_key("can_view"))
                .map(|table| format!(".filter({changes}.table_name != \"{}\")", table.slug))
                .collect();
            format!(
                "{changes}.query#(){kept}.order_by({changes}.id.descending()).limit(20).all()!.map(admin#change)"
            )
        } else {
            "[]".to_string()
        };
        let _ = write!(
            out,
            "@{server}.get(\"/admin/api/-/home\", docs = false)\nfun admin#home(session: {signed_in}<admin#Session>) -> admin#Home ! admin#Problem {{\n    who = admin#who(session)!\n    tables: List<admin#Count> = [{}]\n    changes: List<admin#Change> = {recent}\n    admin#Home(tables, changes)\n}}\n\n",
            counts.join(", ")
        );
        self.source.push_str(&out);
        let tables = self.spec.tables.clone();
        for table in &tables {
            self.table(table);
        }
    }

    /// The label of a row of `table` (`row` names it).
    fn label(&mut self, table: &TableSpec) -> String {
        if let Some(call) = self.hook(table, "label", "row") {
            return call;
        }
        // A row left without a name still has one to be picked by.
        let mut label = format!("\"{} {{row.id}}\"", table.short);
        for column in label_columns(table).into_iter().rev() {
            let text = if column.kind == "translated" {
                format!("row.{}.in(\"{}\")", column.field, self.default_language())
            } else {
                format!("row.{}", column.field)
            };
            label = format!("if !{text}.trim().is_empty() {{ {text} }} else {{ {label} }}");
        }
        label
    }

    /// The database's first language: translated columns are searched,
    /// sorted and named in it.
    fn default_language(&self) -> String {
        self.spec.languages.first().cloned().unwrap_or_default()
    }

    fn table(&mut self, table: &TableSpec) {
        let server = self.n(&self.server.clone());
        let signed_in = self.n("server.SignedIn");
        let invalid = self.n("validation.Invalid");
        let sql_error = self.n("sql.SqlError");
        let administrator = self.n("admin.Administrator");
        let class = self.n(&table.class);
        let slug = table.slug.clone();
        let p = format!("admin#{slug}");
        let mut out = String::new();

        // What the API gives and takes.
        let _ = write!(
            out,
            "class {p}#Row {{\n    row: {class}\n    label: String\n    labels: Map<String, String>\n    can_edit: Bool\n    can_delete: Bool\n    many: Map<String, List<admin#Choice>> = Map()\n    computed: Map<String, String> = Map()\n}}\n\n\
             class {p}#Page {{\n    rows: List<{p}#Row>\n    total: Int\n    page: Int\n    pages: Int\n    can_add: Bool\n}}\n\n"
        );
        let _ = writeln!(out, "class {p}#Input {{");
        // Fields without defaults first, as a class needs.
        let mut inputs: Vec<&ColumnSpec> = table
            .columns
            .iter()
            .filter(|column| !column.is_key())
            .collect();
        // A translated column is given as an object of languages, maybe
        // empty: `{"en": "Hello"}`.
        inputs.sort_by_key(|column| {
            column.kind != "translated" && (column.default.is_some() || column.optional)
        });
        for column in inputs {
            let type_text = if column.kind == "translated" {
                format!("{}<{}>", self.n("sql.Translated"), column.type_text)
            } else {
                self.type_of(&column.type_text)
            };
            match (
                &column.default,
                column.optional && column.kind != "translated",
            ) {
                (Some(default), _) => {
                    let function = format!("{p}#default#{}", column.field);
                    self.defaults
                        .push(default_function(&function, &column.type_text, default));
                    let _ = writeln!(out, "    {}: {type_text} = {function}()", column.field);
                }
                (None, true) => {
                    let _ = writeln!(out, "    {}: {type_text} = none", column.field);
                }
                (None, false) => {
                    let _ = writeln!(out, "    {}: {type_text}", column.field);
                }
            }
        }
        for many in &table.many {
            let _ = writeln!(out, "    {}: List<Int>? = none", many.field);
        }
        let _ = writeln!(out, "}}\n");

        // Labels, permissions.
        let label = self.label(table);
        let _ = write!(
            out,
            "fun {p}#label(row: {class}) -> String {{\n    {label}\n}}\n\n"
        );
        for permission in ["can_view", "can_edit", "can_delete"] {
            let call = self
                .hook(table, permission, "who, row")
                .unwrap_or_else(|| "true".to_string());
            let _ = write!(
                out,
                "fun {p}#{permission}(who: {administrator}, row: {class}) -> Bool {{\n    {call}\n}}\n\n"
            );
        }
        // New rows: `can_add(by)`, for the table rather than a row.
        let call = self
            .hook(table, "can_add", "who")
            .unwrap_or_else(|| "true".to_string());
        let _ = write!(
            out,
            "fun {p}#can_add(who: {administrator}) -> Bool {{\n    {call}\n}}\n\n"
        );

        // A row as the page gets it: with the labels of what it refers to.
        let _ = write!(
            out,
            "fun {p}#shown(who: {administrator}, row: {class}) -> {p}#Row ! {sql_error} {{\n    labels#0: Map<String, String> = Map()\n"
        );
        let mut count = 0;
        let tables = self.spec.tables.clone();
        for column in &table.columns {
            let Some(target) = column.reference else {
                continue;
            };
            let reference = column
                .field
                .strip_suffix("_id")
                .unwrap_or(&column.field)
                .to_string();
            let target_slug = &tables[target].slug;
            if column.optional {
                let _ = write!(
                    out,
                    "    found#{count} = row.{reference}!\n    labels#{next} = found#{count} ? labels#{count}.with(\"{field}\", admin#{target_slug}#label(found#{count})) : labels#{count}\n",
                    next = count + 1,
                    field = column.field,
                );
            } else {
                let _ = write!(
                    out,
                    "    found#{count} = row.{reference}!\n    labels#{next} = labels#{count}.with(\"{field}\", admin#{target_slug}#label(found#{count}))\n",
                    next = count + 1,
                    field = column.field,
                );
            }
            count += 1;
        }
        // The columns its `column_...` methods compute.
        let _ = writeln!(out, "    computed#0: Map<String, String> = Map()");
        for (index, name) in table.computed.iter().enumerate() {
            let method = format!("column_{name}");
            let fallible = table
                .methods
                .get(&method)
                .is_some_and(|found| found.fallible);
            let call = self.hook(table, &method, "row").unwrap_or_default();
            let _ = writeln!(
                out,
                "    computed#{next} = computed#{index}.with(\"{name}\", {call}{bang})",
                next = index + 1,
                bang = if fallible { "!" } else { "" },
            );
        }
        let _ = write!(
            out,
            "    {p}#Row(row, {p}#label(row), labels#{count}, {p}#can_edit(who, row), {p}#can_delete(who, row), computed = computed#{})\n}}\n\n",
            table.computed.len()
        );

        // One row, for its panel: with its many-to-many relations' rows.
        let _ = write!(
            out,
            "fun {p}#detailed(who: {administrator}, row: {class}) -> {p}#Row ! admin#Problem {{\n    shown = {p}#shown(who, row)!\n    many#0: Map<String, List<admin#Choice>> = Map()\n"
        );
        for (index, many) in table.many.iter().enumerate() {
            let target = &tables[many.target];
            let target_class = self.n(&target.class);
            let _ = write!(
                out,
                "    fun choice#{index}(linked: {target_class}) -> admin#Choice {{\n        admin#Choice(linked.id, admin#{t}#label(linked))\n    }}\n    many#{next} = many#{index}.with(\"{field}\", row.{field}.all()!.map(choice#{index}))\n",
                t = target.slug,
                next = index + 1,
                field = many.field,
            );
        }
        let _ = write!(
            out,
            "    shown.with(many = many#{})\n}}\n\n",
            table.many.len()
        );
        // The links an edit gives.
        let _ = writeln!(
            out,
            "fun {p}#link(who: {administrator}, row: {class}, input: {p}#Input) -> () ! admin#Problem {{"
        );
        for (index, many) in table.many.iter().enumerate() {
            let target = &tables[many.target];
            let target_class = self.n(&target.class);
            let _ = write!(
                out,
                "    ids#{index} = input.{field}\n    ids#{index}? {{\n        fun one#{index}(id: Int) -> {target_class} ! admin#Problem {{\n            admin#{t}#find(who, id)\n        }}\n        rows#{index} = ids#{index}.map(one#{index}).all_or_failure()!\n        row.{field}.set(rows#{index})!\n    }}\n",
                t = target.slug,
                field = many.field,
            );
        }
        let _ = writeln!(out, "}}\n");

        // The query of a list: search, filters. A table shown in the panels
        // of another is also filtered by its reference to it.
        let mut filters = table.filters.clone();
        for other in &tables {
            for related in &other.related {
                if tables[related.table].class == table.class && !filters.contains(&related.field) {
                    filters.push(related.field.clone());
                }
            }
        }
        let mut names: Vec<String> = Vec::new();
        for field in &filters {
            let column = table.columns.iter().find(|column| column.field == *field);
            if column.is_some_and(|column| column.kind == "date") {
                names.push(format!("where_{field}_from"));
                names.push(format!("where_{field}_to"));
            } else {
                names.push(format!("where_{field}"));
            }
        }
        let parameters: String = names
            .iter()
            .map(|name| format!(", {name}: String = \"\""))
            .collect();
        let given: String = names
            .iter()
            .map(|name| format!(", {name} = {name}"))
            .collect();
        let mut step = 0;
        let mut body = format!("    q#0 = {class}.query#()\n");
        if !table.search.is_empty() {
            let conditions: Vec<String> = table
                .search
                .iter()
                .map(|field| format!("{class}.{field}.icontains(search)"))
                .collect();
            let _ = writeln!(
                body,
                "    q#{next} = if search.is_empty() {{ q#{step} }} else {{ q#{step}.filter({}) }}",
                conditions.join(" || "),
                next = step + 1,
            );
            step += 1;
        }
        let date = self.n("time.Date");
        let now = self.n("time.now");
        let duration = self.n("time.Duration");
        for field in &filters {
            let Some(column) = table
                .columns
                .iter()
                .find(|column| column.field == *field)
                .cloned()
            else {
                continue;
            };
            let next = step + 1;
            match column.kind {
                "bool" => {
                    let _ = write!(
                        body,
                        "    q#{next} = match where_{field} {{\n        \"true\" => q#{step}.filter({class}.{field} == true)\n        \"false\" => q#{step}.filter({class}.{field} == false)\n{none}        _ => q#{step}\n    }}\n",
                        none = if column.optional {
                            format!(
                                "        \"none\" => q#{step}.filter({class}.{field} == none)\n"
                            )
                        } else {
                            String::new()
                        },
                    );
                }
                "enum" => {
                    let (enumeration, variants) = column.enumeration.clone().unwrap_or_default();
                    let enumeration = self.n(&enumeration);
                    let _ = writeln!(body, "    q#{next} = match where_{field} {{");
                    for variant in &variants {
                        let _ = writeln!(
                            body,
                            "        \"{variant}\" => q#{step}.filter({class}.{field} == {enumeration}.{variant})"
                        );
                    }
                    if column.optional {
                        let _ = writeln!(
                            body,
                            "        \"none\" => q#{step}.filter({class}.{field} == none)"
                        );
                    }
                    let _ = writeln!(body, "        _ => q#{step}\n    }}");
                }
                "reference" => {
                    let _ = write!(
                        body,
                        "    picked#{next} = where_{field}.to_int()\n    q#{next} = {none}picked#{next} ? q#{step}.filter({class}.{field} == picked#{next}) : q#{step}{close}\n",
                        none = if column.optional {
                            format!(
                                "if where_{field} == \"none\" {{ q#{step}.filter({class}.{field} == none) }} else {{ "
                            )
                        } else {
                            String::new()
                        },
                        close = if column.optional { " }" } else { "" },
                    );
                }
                "date" => {
                    let _ = write!(
                        body,
                        "    from#{next} = match {date}.parse(where_{field}_from) {{\n        Failure(error) => q#{step}\n        day => q#{step}.filter({class}.{field} >= day)\n    }}\n    q#{next} = match {date}.parse(where_{field}_to) {{\n        Failure(error) => from#{next}\n        day => from#{next}.filter({class}.{field} <= day)\n    }}\n"
                    );
                }
                "instant" => {
                    let _ = write!(
                        body,
                        "    days#{next} = where_{field}.to_int()\n    q#{next} = days#{next} ? q#{step}.filter({class}.{field} >= {now}().minus({duration}.of_days(days#{next}))) : q#{step}\n"
                    );
                }
                _ => continue,
            }
            step += 1;
        }

        // Sorting.
        let mut sortable: Vec<String> = vec!["id".to_string()];
        for field in &table.list {
            if !sortable.contains(field) && !table.computed.contains(field) {
                sortable.push(field.clone());
            }
        }
        let order_of = |order: &str| -> String {
            match order.strip_prefix('-') {
                Some(field) => format!("{class}.{field}.descending()"),
                None => format!("{class}.{order}"),
            }
        };
        let _ = writeln!(body, "    sorted# = match sort {{");
        for field in &sortable {
            let _ = writeln!(
                body,
                "        \"{field}\" => q#{step}.order_by({})",
                order_of(field)
            );
            let _ = writeln!(
                body,
                "        \"-{field}\" => q#{step}.order_by({})",
                order_of(&format!("-{field}"))
            );
        }
        let _ = writeln!(
            body,
            "        _ => q#{step}.order_by({})\n    }}",
            order_of(&table.order)
        );

        let per_page = self.spec.per_page;
        // `can_view` runs on the rows, not in the database: a table with it
        // is read whole, so that its pages are full and its totals true.
        let narrowed = table.methods.contains_key("can_view");
        let visible = format!(
            "    fun visible(row: {class}) -> Bool {{\n        {p}#can_view(who, row)\n    }}\n"
        );
        let read = if narrowed {
            format!(
                "{visible}    seen = sorted#.all()!.filter(visible)\n    {p}#Found(seen.skip(skip).take(count), seen.length())\n"
            )
        } else {
            format!(
                "    total = sorted#.count()!\n    {p}#Found(sorted#.skip(skip).limit(count).all()!, total)\n"
            )
        };
        let all = "1000000000";
        let _ = write!(
            out,
            "class {p}#Found {{\n    rows: List<{class}>\n    total: Int\n}}\n\n\
             fun {p}#found(who: {administrator}, search: String, sort: String, skip: Int, count: Int{parameters}) -> {p}#Found ! {sql_error} {{\n{body}{read}}}\n\n\
             @{server}.get(\"/admin/api/{slug}\", docs = false)\nfun {p}#list(session: {signed_in}<admin#Session>, search: String = \"\", sort: String = \"\", page: Int = 1{parameters}) -> {p}#Page ! admin#Problem {{\n    who = admin#who(session)!\n    at = if page < 1 {{ 1 }} else {{ page }}\n    found = {p}#found(who, search, sort, (at - 1) * {per_page}, {per_page}{given})!\n    fun shown(row: {class}) -> {p}#Row ! {sql_error} {{\n        {p}#shown(who, row)\n    }}\n    rows = found.rows.map(shown).all_or_failure()!\n    {p}#Page(rows, found.total, at, (found.total + {per_page} - 1) / {per_page}, {p}#can_add(who))\n}}\n\n\
             @{server}.get(\"/admin/api/{slug}/ids\", docs = false)\nfun {p}#ids(session: {signed_in}<admin#Session>, search: String = \"\"{parameters}) -> admin#Ids ! admin#Problem {{\n    who = admin#who(session)!\n    fun id_of(row: {class}) -> Int {{\n        row.id\n    }}\n    admin#Ids({p}#found(who, search, \"\", 0, 1000{given})!.rows.map(id_of))\n}}\n\n"
        );

        // For the home page.
        let total = if narrowed {
            format!("{visible}    total = {class}.all()!.filter(visible).length()\n")
        } else {
            format!("    total = {class}.count()!\n")
        };
        let _ = write!(
            out,
            "fun {p}#counted(who: {administrator}) -> admin#Count ! {sql_error} {{\n{total}    admin#Count(\"{slug}\", total, {p}#can_add(who))\n}}\n\n"
        );

        // A spreadsheet of the rows found, or picked.
        let response = self.n("http.Response");
        let spreadsheet = self.n("admin.spreadsheet");
        let cell = self.n("admin.spreadsheet_cell");
        let mut titles: Vec<String> = Vec::new();
        let mut cells: Vec<String> = Vec::new();
        for field in &table.order_of_fields() {
            if let Some(many) = table.many.iter().find(|many| many.field == *field) {
                titles.push(many.label.clone());
                cells.push(format!(
                    "{cell}((shown.many.get(\"{field}\") ?? []).map(named).join(\", \"))"
                ));
                continue;
            }
            let Some(column) = table
                .columns
                .iter()
                .find(|column| column.field == *field && column.widget != "password")
            else {
                continue;
            };
            let value = format!("row.{field}");
            if let Some((enumeration, variants)) = &column.enumeration {
                let enumeration = self.n(enumeration);
                let _ = writeln!(
                    out,
                    "fun {p}#name#{field}(value: {enumeration}) -> String {{\n    match value {{"
                );
                for variant in variants {
                    let _ = writeln!(out, "        {enumeration}.{variant} => \"{variant}\"");
                }
                let _ = writeln!(out, "    }}\n}}\n");
            }
            let text = |value: &str| match column.kind {
                "string" => format!("{cell}({value})"),
                "date" | "instant" => format!("{value}.to_string()"),
                "enum" => format!("{p}#name#{field}({value})"),
                _ => format!("\"{{{value}}}\""),
            };
            if column.kind == "translated" {
                for language in &self.spec.languages {
                    titles.push(format!("{} ({language})", column.label));
                    cells.push(format!("{cell}({value}.exactly(\"{language}\") ?? \"\")"));
                }
                continue;
            }
            titles.push(if column.is_key() {
                "id".to_string()
            } else if column.kind == "reference" {
                format!("{} id", column.label)
            } else {
                column.label.clone()
            });
            cells.push(if column.optional {
                format!("{value} ? {} : \"\"", text(&value))
            } else {
                text(&value)
            });
            if column.kind == "reference" {
                titles.push(column.label.clone());
                cells.push(format!("{cell}(shown.labels.get(\"{field}\") ?? \"\")"));
            }
        }
        for name in &table.computed {
            titles.push(words(name));
            cells.push(format!("{cell}(shown.computed.get(\"{name}\") ?? \"\")"));
        }
        let titles: Vec<String> = titles
            .iter()
            .map(|title| format!("\"{}\"", escaped(title)))
            .collect();
        let _ = write!(
            out,
            "fun {p}#cells(shown: {p}#Row) -> List<String> {{\n    row = shown.row\n    fun named(choice: admin#Choice) -> String {{\n        choice.label\n    }}\n    [{cells}]\n}}\n\n\
             @{server}.get(\"/admin/api/{slug}/export\", docs = false)\nfun {p}#export(session: {signed_in}<admin#Session>, search: String = \"\", sort: String = \"\", ids: String = \"\"{parameters}) -> {response} ! admin#Problem {{\n    who = admin#who(session)!\n    fun picked(id: String) -> {class} ! admin#Problem {{\n        {p}#find(who, id.to_int() ?? 0)\n    }}\n    fun detailed(row: {class}) -> {p}#Row ! admin#Problem {{\n        {p}#detailed(who, row)\n    }}\n    rows = if ids.is_empty() {{ {p}#found(who, search, sort, 0, {all}{given})!.rows }} else {{ ids.split(\",\").map(picked).all_or_failure()! }}\n    titles: List<String> = [{titles}]\n    lines = [titles] + rows.map(detailed).all_or_failure()!.map({p}#cells)\n    {response}.of(200, \"OK\", Map(\"content-type\" -> \"text/csv; charset=utf-8\", \"content-disposition\" -> \"attachment; filename=\\\"{slug}.csv\\\"\", \"cache-control\" -> \"no-store\"), {spreadsheet}(lines))\n}}\n\n",
            cells = cells.join(", "),
            titles = titles.join(", "),
        );

        // The first rows of a query that the administrator may see.
        let seen = if narrowed { visible.as_str() } else { "" };
        let first = |count: usize| -> String {
            if narrowed {
                format!(".all()!.filter(visible).take({count})")
            } else {
                format!(".limit({count}).all()!")
            }
        };
        // The jump box's hits.
        if !table.search.is_empty() {
            let conditions: Vec<String> = table
                .search
                .iter()
                .map(|field| format!("{class}.{field}.icontains(q)"))
                .collect();
            let _ = write!(
                out,
                "fun {p}#hits(who: {administrator}, q: String) -> List<admin#Hit> ! {sql_error} {{\n{seen}    found = {class}.filter({}).order_by({}){}\n    fun hit(row: {class}) -> admin#Hit {{\n        admin#Hit(\"{slug}\", row.id, {p}#label(row))\n    }}\n    found.map(hit)\n}}\n\n",
                conditions.join(" || "),
                order_of(&table.order),
                first(5),
            );
        }

        // Choices, for the forms of tables referring to this one.
        let search_choice = if table.search.is_empty() {
            format!("{class}.query#()")
        } else {
            let conditions: Vec<String> = table
                .search
                .iter()
                .map(|field| format!("{class}.{field}.icontains(search)"))
                .collect();
            format!(
                "if search.is_empty() {{ {class}.query#() }} else {{ {class}.filter({}) }}",
                conditions.join(" || ")
            )
        };
        let _ = write!(
            out,
            "@{server}.get(\"/admin/api/{slug}/choices\", docs = false)\nfun {p}#choices(session: {signed_in}<admin#Session>, search: String = \"\") -> List<admin#Choice> ! admin#Problem {{\n    who = admin#who(session)!\n{seen}    picked = {search_choice}\n    found = picked.order_by({}){}\n    fun choice(row: {class}) -> admin#Choice {{\n        admin#Choice(row.id, {p}#label(row))\n    }}\n    found.map(choice)\n}}\n\n",
            order_of(&table.order),
            first(20),
        );

        // One row.
        let _ = write!(
            out,
            "fun {p}#find(who: {administrator}, id: Int) -> {class} ! admin#Problem {{\n    found = {class}.filter({class}.id == id).first()!\n    row = found ?? fail admin#Problem(\"no {short} {{id}}\", \"\", 404)\n    if !{p}#can_view(who, row) {{\n        fail admin#Problem(\"no {short} {{id}}\", \"\", 404)\n    }}\n    row\n}}\n\n\
             @{server}.get(\"/admin/api/{slug}/{{id}}\", docs = false)\nfun {p}#get(session: {signed_in}<admin#Session>, id: Int) -> {p}#Row ! admin#Problem {{\n    who = admin#who(session)!\n    row = {p}#find(who, id)!\n    {p}#detailed(who, row)!\n}}\n\n",
            short = table.short,
        );

        // Checking a row before it is saved.
        let validate = match self.hook(table, "validate", "row") {
            Some(call)
                if table
                    .methods
                    .get("validate")
                    .is_some_and(|method| method.fallible) =>
            {
                format!(
                    "    match {call} {{\n        Failure(problem) => fail admin#Problem(problem.message, problem.field, 422)\n        checked => checked\n    }}\n"
                )
            }
            Some(call) => format!("    {call}\n"),
            None => "    row\n".to_string(),
        };
        let _ = write!(
            out,
            "fun {p}#checked(row: {class}) -> {class} ! admin#Problem {{\n{validate}}}\n\n"
        );
        let _ = invalid;
        // Text the form marks as required is not blank. A row already saved
        // without it can still be changed.
        let required: Vec<(&ColumnSpec, String)> = table
            .columns
            .iter()
            .filter(|column| {
                column.is_text()
                    && !column.optional
                    && !column.has_default
                    && !column.read_only
                    && !column.hidden
            })
            .map(|column| {
                let value = if column.kind == "translated" {
                    format!("{}.in(\"{}\")", column.field, self.default_language())
                } else {
                    column.field.clone()
                };
                (column, value)
            })
            .collect();
        let missing = |before: bool| -> String {
            required
                .iter()
                .map(|(column, value)| {
                    let new = if before {
                        format!(" && !before.{value}.trim().is_empty()")
                    } else {
                        String::new()
                    };
                    format!(
                        "    if row.{value}.trim().is_empty(){new} {{\n        fail admin#Problem(\"{} is required\", \"{}\", 422)\n    }}\n",
                        escaped(&column.label),
                        column.field
                    )
                })
                .collect()
        };
        let _ = write!(
            out,
            "fun {p}#complete(row: {class}) -> () ! admin#Problem {{\n{}    ()\n}}\n\n\
             fun {p}#still_complete(row: {class}, before: {class}) -> () ! admin#Problem {{\n{}    ()\n}}\n\n",
            missing(false),
            missing(true),
        );

        // Creating and changing rows.
        let editable: Vec<&ColumnSpec> = table
            .columns
            .iter()
            .filter(|column| !column.is_key())
            .collect();
        let all_fields: Vec<String> = editable
            .iter()
            .map(|column| format!("{field} = input.{field}", field = column.field))
            .collect();
        let created_fields: Vec<String> = editable
            .iter()
            .map(|column| format!("{field} = checked.{field}", field = column.field))
            .collect();
        let changed_fields: Vec<String> = editable
            .iter()
            .filter(|column| !column.read_only)
            .map(|column| format!("{field} = input.{field}", field = column.field))
            .collect();
        // What the history keeps (`history = true`).
        let history = self.spec.history;
        let note = |row: &str, done: &str, fields: &str| -> String {
            if !history {
                return String::new();
            }
            let fields = if fields.is_empty() { "\"\"" } else { fields };
            format!(
                "        admin#note(who, \"{slug}\", {row}.id, {p}#label({row}), \"{done}\", {fields})!\n"
            )
        };
        let mut compared = String::new();
        if history {
            let mut index = 0;
            let _ = writeln!(compared, "        names#0: List<String> = []");
            for column in &editable {
                if column.read_only {
                    continue;
                }
                let field = &column.field;
                let same = if column.kind == "translated" {
                    self.spec
                        .languages
                        .iter()
                        .map(|language| {
                            format!(
                                "found.{field}.exactly(\"{language}\") == saved.{field}.exactly(\"{language}\")"
                            )
                        })
                        .collect::<Vec<String>>()
                        .join(" && ")
                } else {
                    format!("found.{field} == saved.{field}")
                };
                let _ = writeln!(
                    compared,
                    "        names#{} = if {same} {{ names#{index} }} else {{ names#{index}.append(\"{}\") }}",
                    index + 1,
                    escaped(&column.label),
                );
                index += 1;
            }
            for (at, many) in table.many.iter().enumerate() {
                let _ = writeln!(
                    compared,
                    "        names#{} = if linked#{at} == {p}#linked#{at}(saved)! {{ names#{index} }} else {{ names#{index}.append(\"{}\") }}",
                    index + 1,
                    escaped(&many.label),
                );
                index += 1;
            }
            let _ = writeln!(compared, "        changed# = names#{index}.join(\", \")");
            let _ = write!(
                compared,
                "        if !changed#.is_empty() {{\n    {}        }}\n",
                note("saved", "changed", "changed#")
            );
            for (at, many) in table.many.iter().enumerate() {
                let target = self.n(&tables[many.target].class);
                let _ = write!(
                    out,
                    "fun {p}#linked#{at}(row: {class}) -> List<Int> ! {sql_error} {{\n    fun id_of(linked: {target}) -> Int {{\n        linked.id\n    }}\n    row.{}.all()!.map(id_of).sorted()\n}}\n\n",
                    many.field
                );
            }
        }
        let linked: String = if history {
            (0..table.many.len())
                .map(|at| format!("        linked#{at} = {p}#linked#{at}(found)!\n"))
                .collect()
        } else {
            String::new()
        };
        let _ = write!(
            out,
            "@{server}.post(\"/admin/api/{slug}\", status = 201, docs = false)\nfun {p}#create(session: {signed_in}<admin#Session>, input: {p}#Input) -> {p}#Row ! admin#Problem {{\n    who = admin#who(session)!\n    row = {class}(id = 0, {all})\n    if !{p}#can_add(who) {{\n        fail admin#Problem(\"you may not add rows here\", \"\", 403)\n    }}\n    checked = {p}#checked(row)!\n    if !{p}#can_edit(who, checked) {{\n        fail admin#Problem(\"you may not add this\", \"\", 403)\n    }}\n    {p}#complete(checked)!\n    atomic {{\n        made = {class}.create({created}).map_failure(admin#refused)!\n        {p}#link(who, made, input)!\n{added}        {p}#detailed(who, made)!\n    }}\n}}\n\n",
            all = all_fields.join(", "),
            created = created_fields.join(", "),
            added = note("made", "added", ""),
        );
        let changed = if changed_fields.is_empty() {
            "found".to_string()
        } else {
            format!("found.with({})", changed_fields.join(", "))
        };
        let _ = write!(
            out,
            "@{server}.put(\"/admin/api/{slug}/{{id}}\", docs = false)\nfun {p}#update(session: {signed_in}<admin#Session>, id: Int, input: {p}#Input) -> {p}#Row ! admin#Problem {{\n    who = admin#who(session)!\n    found = {p}#find(who, id)!\n    if !{p}#can_edit(who, found) {{\n        fail admin#Problem(\"you may not change this\", \"\", 403)\n    }}\n    checked = {p}#checked({changed})!\n    {p}#still_complete(checked, found)!\n    atomic {{\n{linked}        saved = checked.save().map_failure(admin#refused)!\n        {p}#link(who, saved, input)!\n{compared}        {p}#detailed(who, saved)!\n    }}\n}}\n\n\
             @{server}.delete(\"/admin/api/{slug}/{{id}}\", docs = false)\nfun {p}#delete(session: {signed_in}<admin#Session>, id: Int) -> admin#Deleted ! admin#Problem {{\n    who = admin#who(session)!\n    found = {p}#find(who, id)!\n    if !{p}#can_delete(who, found) {{\n        fail admin#Problem(\"you may not delete this\", \"\", 403)\n    }}\n    atomic {{\n        gone = found.delete().map_failure(admin#kept)!\n{deleted}        admin#Deleted(gone)\n    }}\n}}\n\n\
             @{server}.post(\"/admin/api/{slug}/delete\", status = 200, docs = false)\nfun {p}#delete_picked(session: {signed_in}<admin#Session>, picked: admin#Ids) -> admin#Deleted ! admin#Problem {{\n    who = admin#who(session)!\n    fun one(id: Int) -> {class} ! admin#Problem {{\n        {p}#find(who, id)\n    }}\n    rows = picked.ids.map(one).all_or_failure()!\n    for row in rows {{\n        if !{p}#can_delete(who, row) {{\n            fail admin#Problem(\"you may not delete {{{p}#label(row)}}\", \"\", 403)\n        }}\n    }}\n    atomic {{\n        for row in rows {{\n            row.delete().map_failure(admin#kept)!\n    {gone}        }}\n    }}\n    admin#Deleted(rows.length())\n}}\n\n",
            deleted = note("found", "deleted", ""),
            gone = note("row", "deleted", ""),
        );
        if history {
            let changes = self.changes();
            let _ = write!(
                out,
                "@{server}.get(\"/admin/api/{slug}/{{id}}/changes\", docs = false)\nfun {p}#changes(session: {signed_in}<admin#Session>, id: Int) -> List<admin#Change> ! admin#Problem {{\n    who = admin#who(session)!\n    {p}#find(who, id)!\n    {changes}.filter({changes}.table_name == \"{slug}\" && {changes}.row_id == id).order_by({changes}.id.descending()).limit(50).all()!.map(admin#change)\n}}\n\n"
            );
        }

        // Files and pictures, stored in the server's media folder under the
        // table's name; the form then saves the path.
        for column in table
            .columns
            .iter()
            .filter(|column| matches!(column.widget.as_str(), "file" | "image"))
        {
            let field = &column.field;
            let kind = self.n(if column.widget == "image" {
                "server.Image"
            } else {
                "server.Upload"
            });
            let form = self.n("server.Form");
            let _ = write!(
                out,
                "class {p}#File#{field} {{\n    file: {kind}\n}}\n\n\
                 @{server}.post(\"/admin/api/{slug}/files/{field}\", status = 200, docs = false)\nfun {p}#file#{field}(session: {signed_in}<admin#Session>, form: {form}<{p}#File#{field}>) -> admin#Stored ! admin#Problem {{\n    admin#who(session)!\n    stored = match form.file.store(\"{slug}\") {{\n        Failure(error) => fail admin#Problem(error.message, \"{field}\", 500)\n        done => done\n    }}\n    admin#Stored(stored)\n}}\n\n"
            );
        }

        // Actions on the rows picked in the list.
        for action in &table.actions {
            let method = format!("action_{action}");
            let fallible = table
                .methods
                .get(&method)
                .is_some_and(|method| method.fallible);
            let call = self.hook(table, &method, "rows").unwrap_or_default();
            let run = if fallible {
                format!(
                    "    message = match {call} {{\n        Failure(problem) => fail admin#Problem(problem.message, problem.field, 422)\n        done => done\n    }}\n"
                )
            } else {
                format!("    message = {call}\n")
            };
            let _ = write!(
                out,
                "@{server}.post(\"/admin/api/{slug}/actions/{action}\", status = 200, docs = false)\nfun {p}#action#{action}(session: {signed_in}<admin#Session>, picked: admin#Ids) -> admin#Done ! admin#Problem {{\n    who = admin#who(session)!\n    fun one(id: Int) -> {class} ! admin#Problem {{\n        {p}#find(who, id)\n    }}\n    rows = picked.ids.map(one).all_or_failure()!\n{run}{noted}    admin#Done(message)\n}}\n\n",
                noted = if history {
                    format!(
                        "    atomic {{\n        for row in rows {{\n    {}        }}\n    }}\n",
                        note("row", &words(action), "")
                    )
                } else {
                    String::new()
                },
            );
        }
        // Conditions and order name a translated column's language.
        let class = self.n(&table.class);
        let language = self.default_language();
        for column in table
            .columns
            .iter()
            .filter(|column| column.kind == "translated")
        {
            let plain = format!("{class}.{}", column.field);
            let named = format!("{plain}.in(\"{language}\")");
            for (from, to) in [
                (format!("{plain}.icontains("), format!("{named}.icontains(")),
                (
                    format!("{plain}.descending()"),
                    format!("{named}.descending()"),
                ),
                (format!("order_by({plain})"), format!("order_by({named})")),
            ] {
                out = out.replace(&from, &to);
            }
        }
        self.source.push_str(&out);
    }
}

/// The columns a row is named by where its table has no `label`, each used
/// when those before it are empty: the texts it must have, or those with a
/// default when it must have none. The first is not one made from another (a
/// slug), and a file or a long text is used only when there is nothing else.
fn label_columns(table: &TableSpec) -> Vec<&ColumnSpec> {
    let named = |column: &&ColumnSpec| {
        !matches!(
            column.widget.as_str(),
            "file" | "image" | "color" | "textarea" | "markdown"
        )
    };
    for with_default in [false, true] {
        let texts: Vec<&ColumnSpec> = table
            .columns
            .iter()
            .filter(|column| {
                column.is_text()
                    && !column.optional
                    && column.widget != "password"
                    && column.has_default == with_default
            })
            .collect();
        let (slugs, names): (Vec<_>, Vec<_>) = texts
            .iter()
            .copied()
            .filter(named)
            .partition(|column| !column.slug_from.is_empty() || column.field == "slug");
        let found = [names, slugs].concat();
        if !found.is_empty() {
            return found;
        }
        if let Some(first) = texts.first() {
            return vec![first];
        }
    }
    Vec::new()
}

/// `text` inside a generated string literal.
fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('{', "\\{")
        .replace('}', "\\}")
}

/// `fun name() -> Type { default }`, for a column's default value.
fn default_function(name: &str, type_text: &str, default: &Expression) -> Function {
    let span = default.span;
    let (base, optional) = match type_text.strip_suffix('?') {
        Some(base) => (base, true),
        None => (type_text, false),
    };
    let named = TypeExpression {
        kind: TypeKind::Named {
            name: Identifier {
                name: base.to_string(),
                span,
            },
            arguments: Vec::new(),
        },
        span,
    };
    let return_type = if optional {
        TypeExpression {
            kind: TypeKind::Optional(Box::new(named)),
            span,
        }
    } else {
        named
    };
    Function {
        name: Identifier {
            name: name.to_string(),
            span,
        },
        type_parameters: Vec::new(),
        parameters: Vec::new(),
        return_type: Some(return_type),
        body: Block {
            statements: vec![Statement::Expression(default.clone())],
            span,
        },
        span,
    }
}
