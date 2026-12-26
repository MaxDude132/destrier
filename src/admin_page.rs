//! The admin's page: a page program written from the admin's description
//! (see [`crate::web::admin`]) and built for the browser with the server
//! that serves it, at `/admin`.
//!
//! The program is a few lines of generated Destrier starting the page that
//! the `admin` module holds: the tables' description as a `Schema`, a
//! class per table for its rows, and the functions calling the `view_...`
//! methods of the tables' admin classes. Those classes are copied from the
//! server's program with only their settings and view methods, along with
//! what the views use (the program's own functions, classes and enums);
//! the library modules they use are imported. A view that uses a module the
//! browser does not have (`sql`, `files`...) is an error.

use crate::diagnostic::{Diagnostic, render_all};
use crate::driver::{self, BuildError, NOT_IN_BROWSER};
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::web::admin::{AdminSpec, TableSpec};
use crate::web::visit::{self, Visitor};
use crate::{head, json, lift, modules};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

/// The page's stylesheet, served beside it.
const STYLES: &str = include_str!("../library/admin.css");

/// The name of the admin page's program, which names its `.wasm` file.
const NAME: &str = "admin";

/// The library modules (their full names start with one of these).
const LIBRARY: [&str; 34] = [
    "authentication",
    "admin",
    "bignum",
    "browser",
    "csv",
    "decimal",
    "device",
    "files",
    "hashing",
    "html",
    "http",
    "i18n",
    "images",
    "json",
    "log",
    "mail",
    "metrics",
    "network",
    "oauth",
    "path",
    "push",
    "random",
    "regex",
    "security",
    "server",
    "sql",
    "storage",
    "system",
    "time",
    "trace",
    "uuid",
    "updates",
    "validation",
    "zip",
];

/// Whether [`embedded_files`] builds a page for `program`: it has an admin
/// on a server.
pub fn builds_page(program: &Program) -> bool {
    matches!(crate::web::admin::describe(program), Ok(Some(spec)) if spec.server.is_some())
}

/// The files a server keeps to serve its admin, when the program has one:
/// `/admin/index.html`, `/admin/admin.css`, `/admin/destrier.js` and
/// `/admin/admin.wasm`.
pub fn embedded_files(
    program: &Program,
    sources: &SourceMap,
    reload: Option<u16>,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let spec = match crate::web::admin::describe(program) {
        Ok(Some(spec)) => spec,
        Ok(None) => return Ok(Vec::new()),
        // The server's own build reports these.
        Err(_) => return Ok(Vec::new()),
    };
    if spec.server.is_none() {
        return Ok(Vec::new());
    }
    let work = driver::WorkDirectory::new().map_err(|error| match error {
        BuildError::Tool(message) => format!("error: {message}\n"),
        BuildError::Program(_) => "error: cannot build the admin\n".to_string(),
    })?;
    let started = std::time::Instant::now();
    let page_head = build(&spec, program, sources, &work.path, reload, false)?;
    driver::timed("admin page", started);
    let mut files = Vec::new();
    for (served, file) in [
        ("/admin/destrier.js".to_string(), "destrier.js".to_string()),
        (format!("/admin/{NAME}.wasm"), format!("{NAME}.wasm")),
    ] {
        let bytes = std::fs::read(work.path.join(&file))
            .map_err(|error| format!("error: cannot read the built admin's `{file}`: {error}\n"))?;
        files.push((served, bytes));
    }
    files.push(("/admin/admin.css".to_string(), STYLES.as_bytes().to_vec()));
    let html = driver::page_html(NAME, reload, &page_head, "/admin/", None);
    files.push((
        "!admin-scripts".to_string(),
        crate::head::script_hashes(&html).join(" ").into_bytes(),
    ));
    files.push(("/admin/index.html".to_string(), html.into_bytes()));
    Ok(files)
}

/// Checks the admin's page without building it (`dst check`): its view
/// methods must be ones a page can run.
pub fn check(program: &Program, sources: &SourceMap) -> Result<(), String> {
    let spec = match crate::web::admin::describe(program) {
        Ok(Some(spec)) if spec.server.is_some() => spec,
        _ => return Ok(()),
    };
    let work = driver::WorkDirectory::new().map_err(|error| match error {
        BuildError::Tool(message) => format!("error: {message}\n"),
        BuildError::Program(_) => "error: cannot check the admin\n".to_string(),
    })?;
    build(&spec, program, sources, &work.path, None, true).map(|_| ())
}

/// Writes and builds the page program into `folder` (or only checks it);
/// gives its head.
fn build(
    spec: &AdminSpec,
    server: &Program,
    server_sources: &SourceMap,
    folder: &Path,
    reload: Option<u16>,
    only_check: bool,
) -> Result<head::PageHead, String> {
    let mut copier = Copier::new(server);
    copier.tables = spec
        .tables
        .iter()
        .map(|table| table.class.clone())
        .collect();
    let mut problems = Vec::new();
    for table in &spec.tables {
        if let Some(class) = &table.admin_class {
            copier.admin_class(class, &mut problems);
        }
        // The enums of the rows' columns.
        for column in &table.columns {
            if let Some((enumeration, _)) = &column.enumeration {
                copier.use_name(enumeration, spec.span, &mut problems);
            }
        }
    }
    if !problems.is_empty() {
        return Err(render_all(&problems, server_sources));
    }
    let (text, names) = page_source(spec, &copier);
    // What the page is built from, for the cache: its entry and the items
    // copied from the server, without their places in the server's files.
    let copied = without_spans(&format!("{:?}", copier.items));
    let entry = folder.join(format!("{NAME}_page.dst"));
    std::fs::write(&entry, &text)
        .map_err(|error| format!("error: cannot write the admin's page: {error}\n"))?;
    let path = entry.to_string_lossy().into_owned();
    // The admin's page is HTML: the web layer under widgets.
    let loaded = modules::with_web_layer(|| modules::load(&path, text.clone()))
        .map_err(|(diagnostics, sources)| render_all(&diagnostics, &sources))?;
    let mut program = loaded.program;
    let mut sources = loaded.sources;
    modules::rename_items(&mut program.items, names, HashMap::default());
    let present: HashSet<String> = program.items.iter().filter_map(item_name).collect();
    // The copied items keep their place in the server's files, moved past
    // the page's own.
    let offset = sources.end() + 1;
    for mut item in copier.items {
        if item_name(&item).is_none_or(|name| !present.contains(&name)) {
            visit::walk_item(&mut Moved(offset), &mut item);
            program.items.push(item);
        }
    }
    for file in &server_sources.files {
        sources
            .files
            .push(SourceFile::new(file.name.clone(), file.text.clone()).at(file.base + offset));
    }
    let page_head = head::read(&program, &sources);
    let (mut checked, diagnostics) = json::check(&mut program, &mut sources);
    if !diagnostics.is_empty() {
        return Err(render_all(&diagnostics, &sources));
    }
    let page_head = page_head.map_err(|problems| render_all(&problems, &sources))?;
    if only_check {
        return Ok(page_head);
    }
    // Building the page takes most of a server's build; the same page is
    // taken from the cache.
    let cached = format!(
        "admin-{:016x}.wasm",
        driver::cache_key(&[text.as_bytes(), copied.as_bytes()])
    );
    let wasm = folder.join(format!("{NAME}.wasm"));
    if let Some(found) = driver::cached_file(&cached)
        && std::fs::copy(&found, &wasm).is_ok()
        && std::fs::write(folder.join("destrier.js"), driver::page_script()).is_ok()
    {
        return Ok(page_head);
    }
    lift::lift(&mut program, &mut checked);
    crate::early::read_early(&mut program, &mut checked);
    let shown = |error: BuildError| match error {
        BuildError::Program(diagnostic) => render_all(&[diagnostic], &sources),
        BuildError::Tool(message) => format!("error: {message}\n"),
    };
    driver::build_web(&program, &checked, folder, NAME, reload, &page_head).map_err(shown)?;
    driver::keep_in_cache(&wasm, &cached);
    Ok(page_head)
}

/// Debug text with every `Span { start: .., end: .. }` taken out.
fn without_spans(text: &str) -> String {
    const SPAN: &str = "Span { start: ";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(SPAN) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match rest.find('}') {
            Some(end) => rest = &rest[end + 1..],
            None => break,
        }
    }
    out.push_str(rest);
    out
}

fn item_name(item: &Item) -> Option<String> {
    match item {
        Item::Function(function) => Some(function.name.name.clone()),
        Item::Class(class) => Some(class.name.name.clone()),
        Item::Enum(enumeration) => Some(enumeration.name.name.clone()),
        Item::TypeDeclaration(declaration) => Some(declaration.name.name.clone()),
        _ => None,
    }
}

/// Destrier text for a string literal.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn string_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| quoted(item)).collect();
    format!("[{}]", quoted.join(", "))
}

/// The page program's entry file, and the placeholders it uses for full
/// names.
fn page_source(spec: &AdminSpec, copier: &Copier) -> (String, HashMap<String, String>) {
    let mut names: HashMap<String, String> = HashMap::default();
    let mut name = |full: &str| -> String {
        if let Some((placeholder, _)) = names.iter().find(|(_, found)| *found == full) {
            return placeholder.clone();
        }
        let placeholder = format!("Name{}", names.len());
        names.insert(placeholder.clone(), full.to_string());
        placeholder
    };
    let mut out = String::new();
    out.push_str(
        "from admin import Schema, Table, Column, Group, Related, Views, Message, admin_state, admin_view, admin_update\n\
         from browser import Page, Head, Html, stylesheet\n\
         from ui import markdown, web_piece, web_base_css\n\
         from json import Json, parse\n\
         from time import Date, Instant, Zone\n",
    );
    // The library modules the copied views use.
    for (module, short) in &copier.library {
        let _ = writeln!(out, "from {module} import {short}");
    }
    out.push('\n');
    // A class per table, for the rows the views get.
    for table in &spec.tables {
        let class = name(&table.class);
        let _ = writeln!(out, "class {class} {{");
        for column in &table.columns {
            let type_text = match column.type_text.strip_suffix('?') {
                Some(base) => format!("{}?", typed(base, &mut name)),
                None => typed(&column.type_text, &mut name),
            };
            let _ = writeln!(out, "    {}: {type_text}", column.field);
        }
        out.push_str("}\n\n");
    }
    // The views.
    out.push_str("fun admin_cell(table: String, field: String, row: Json) -> Html<Message>? {\n    match table {\n");
    for table in spec.tables.iter().filter(|table| !table.views.is_empty()) {
        let class = name(&table.class);
        let admin = name(table.admin_class.as_ref().expect("views come from a class"));
        let _ = write!(
            out,
            "        {slug} => match parse<{class}>(row.to_string()) {{\n            Failure(error) => none\n            found => match field {{\n",
            slug = quoted(&table.slug),
        );
        for field in &table.views {
            let call = method_call(
                table,
                &admin,
                &format!("view_{}", view_method(table, field)),
                "found",
            );
            let _ = writeln!(
                out,
                "                {} => web_piece({call})",
                quoted(field)
            );
        }
        out.push_str("                _ => none\n            }\n        }\n");
    }
    out.push_str("        _ => none\n    }\n}\n\n");
    out.push_str(
        "fun admin_panel(table: String, row: Json) -> Html<Message>? {\n    match table {\n",
    );
    for table in spec
        .tables
        .iter()
        .filter(|table| table.methods.contains_key("view_panel"))
    {
        let class = name(&table.class);
        let admin = name(table.admin_class.as_ref().expect("views come from a class"));
        let call = method_call(table, &admin, "view_panel", "found");
        let _ = write!(
            out,
            "        {slug} => match parse<{class}>(row.to_string()) {{\n            Failure(error) => none\n            found => web_piece({call})\n        }}\n",
            slug = quoted(&table.slug),
        );
    }
    out.push_str("        _ => none\n    }\n}\n\n");
    // What a Markdown column looks like, as the form shows it beside the
    // text.
    let previews = spec.tables.iter().any(|table| {
        table
            .columns
            .iter()
            .any(|column| column.widget == "markdown" && !column.hidden)
    });
    if previews {
        out.push_str(
            "fun admin_preview(text: String) -> Html<Message> {\n    web_piece(markdown(text))\n}\n\n",
        );
    }
    // The description of the tables.
    let tables: Vec<String> = spec
        .tables
        .iter()
        .map(|table| table_value(spec, table))
        .collect();
    let _ = write!(
        out,
        "schema = Schema({title}, [\n{tables}\n], history = {history})\n\
         head = Head(title = {title}, tags = [stylesheet(\"/admin/admin.css?{version:x}\")])\n\
         zone = match Zone.local() {{\n    Failure(_) => Zone.utc()\n    found => found\n}}\n\
         Page(admin_state(schema, Views(admin_cell, admin_panel, {style}{preview}), zone), admin_view, admin_update, opened = Message.Opened, head = head).start()\n",
        title = quoted(&spec.title),
        tables = tables.join(",\n"),
        history = spec.history,
        // A new version of the styles is not taken from a browser's cache.
        version = driver::cache_key(&[STYLES.as_bytes()]),
        preview = if previews {
            ", preview = admin_preview"
        } else {
            ""
        },
        // The widgets' stylesheet, when a view gives widgets.
        style = if previews
            || spec
                .tables
                .iter()
                .any(|table| !table.views.is_empty() || table.methods.contains_key("view_panel"))
        {
            "web_base_css()"
        } else {
            "\"\""
        },
    );
    (out, names)
}

/// `time.Date` as the page's `Date` (imported), `uuid.Uuid` as `String`,
/// any other full name as a placeholder.
fn typed(full: &str, name: &mut impl FnMut(&str) -> String) -> String {
    match full {
        "time.Date" => "Date".to_string(),
        "time.Instant" => "Instant".to_string(),
        // The page shows and edits a UUID as its text, which the server's
        // API reads with `Uuid.parse` (the `uuid` module is not in pages).
        "uuid.Uuid" => "String".to_string(),
        // So is a decimal, exact in JSON as text.
        "decimal.Decimal" => "String".to_string(),
        other if other.contains('.') || !matches!(other, "Int" | "Float" | "String" | "Bool") => {
            name(other)
        }
        other => other.to_string(),
    }
}

/// The `view_` method's own name for a field: `view_author` for the
/// reference `author_id` when that is how it was written.
fn view_method(table: &TableSpec, field: &str) -> String {
    let direct = format!("view_{field}");
    if table.methods.contains_key(&direct) {
        return field.to_string();
    }
    field.strip_suffix("_id").unwrap_or(field).to_string()
}

fn method_call(table: &TableSpec, admin: &str, method: &str, argument: &str) -> String {
    let instance = table
        .methods
        .get(method)
        .is_some_and(|found| found.instance);
    if instance {
        format!("{admin}().{method}({argument})")
    } else {
        format!("{admin}.{method}({argument})")
    }
}

fn table_value(spec: &AdminSpec, table: &TableSpec) -> String {
    let mut columns: Vec<(&str, String)> = table
        .columns
        .iter()
        .map(|column| {
            let reference = column
                .reference
                .map(|index| spec.tables[index].slug.clone())
                .unwrap_or_default();
            // A translated column's languages, the default first.
            let variants = if column.kind == "translated" {
                spec.languages.clone()
            } else {
                column
                    .enumeration
                    .as_ref()
                    .map(|(_, variants)| variants.clone())
                    .unwrap_or_default()
            };
            let text = format!(
                "        Column({field}, {label}, {kind}, {optional}, {has_default}, {widget}, {read_only}, {hidden}, reference = {reference}, variants = {variants}, custom = {custom}, slug_from = {slug_from})",
                field = quoted(&column.field),
                label = quoted(&column.label),
                kind = quoted(column.kind),
                optional = column.optional,
                has_default = column.has_default,
                widget = quoted(&column.widget),
                read_only = column.read_only,
                hidden = column.hidden,
                reference = quoted(&reference),
                variants = string_list(&variants),
                custom = table.views.contains(&column.field),
                slug_from = quoted(&column.slug_from),
            );
            (column.field.as_str(), text)
        })
        .chain(table.many.iter().map(|many| {
            let text = format!(
                "        Column({field}, {label}, \"many\", true, true, \"text\", false, false, reference = {reference})",
                field = quoted(&many.field),
                label = quoted(&many.label),
                reference = quoted(&spec.tables[many.target].slug),
            );
            (many.field.as_str(), text)
        }))
        .collect();
    // In the order they are declared.
    let order = table.order_of_fields();
    columns.sort_by_key(|(field, _)| order.iter().position(|name| name == field));
    let columns: Vec<String> = columns
        .into_iter()
        .map(|(_, text)| text)
        .chain(table.computed.iter().map(|name| {
            let label = table
                .computed_labels
                .get(name)
                .cloned()
                .unwrap_or_else(|| crate::web::admin::words(name));
            format!(
                "        Column({field}, {label}, \"computed\", true, true, \"text\", true, true)",
                field = quoted(name),
                label = quoted(&label),
            )
        }))
        .collect();
    let groups: Vec<String> = table
        .groups
        .iter()
        .map(|(title, fields)| format!("Group({}, {})", quoted(title), string_list(fields)))
        .collect();
    let related: Vec<String> = table
        .related
        .iter()
        .map(|related| {
            format!(
                "Related({}, {})",
                quoted(&spec.tables[related.table].slug),
                quoted(&related.field)
            )
        })
        .collect();
    format!(
        "    Table({slug}, {label}, [\n{columns}\n    ], {list}, {filters}, {searchable}, {actions}, panel = {panel}, editable = {editable}, groups = [{groups}], related = [{related}])",
        slug = quoted(&table.slug),
        label = quoted(&table.label),
        columns = columns.join(",\n"),
        list = string_list(&table.list),
        filters = string_list(&table.filters),
        searchable = !table.search.is_empty(),
        actions = string_list(&table.actions),
        panel = table.methods.contains_key("view_panel"),
        editable = string_list(&table.editable),
        groups = groups.join(", "),
        related = related.join(", "),
    )
}

/// Copies what the page needs from the server's program.
struct Copier<'a> {
    /// The server's items by full name.
    by_name: HashMap<String, &'a Item>,
    /// The enums' variant classes and methods, by the enum's name.
    members: HashMap<String, Vec<&'a Item>>,
    items: Vec<Item>,
    copied: HashSet<String>,
    /// `(module, short name)` of each library name used.
    library: BTreeSet<(String, String)>,
    /// The tables' row classes' full names: the page has plain copies.
    tables: HashSet<String>,
}

impl<'a> Copier<'a> {
    fn new(program: &'a Program) -> Self {
        let mut by_name = HashMap::default();
        let mut members: HashMap<String, Vec<&Item>> = HashMap::default();
        let enums: HashSet<String> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Enum(enumeration) => Some(enumeration.name.name.clone()),
                _ => None,
            })
            .collect();
        for item in &program.items {
            // An annotated class (`@admin.table(Post)`) is the class.
            let item = match item {
                Item::Annotated(annotated) => annotated.item.as_ref(),
                other => other,
            };
            let Some(name) = item_name(item) else {
                continue;
            };
            if let Some((owner, _)) = name.rsplit_once('.')
                && enums.contains(owner)
            {
                members.entry(owner.to_string()).or_default().push(item);
            }
            by_name.insert(name, item);
        }
        Copier {
            by_name,
            members,
            items: Vec::new(),
            copied: HashSet::default(),
            library: BTreeSet::new(),
            tables: HashSet::default(),
        }
    }

    /// An admin class, with its settings and view methods only.
    fn admin_class(&mut self, name: &str, problems: &mut Vec<Diagnostic>) {
        let Some(Item::Class(class)) = self.by_name.get(name).copied() else {
            return;
        };
        let mut class = class.clone();
        class
            .methods
            .retain(|method| method.name.name.starts_with("view_"));
        self.copied.insert(name.to_string());
        let mut item = Item::Class(class);
        self.follow(&mut item, problems);
        self.items.push(item);
    }

    /// Copies what `item` uses.
    fn follow(&mut self, item: &mut Item, problems: &mut Vec<Diagnostic>) {
        let mut finder = Names::default();
        visit::walk_item(&mut finder, item);
        for (name, span) in finder.found {
            self.use_name(&name, span, problems);
        }
    }

    fn use_name(&mut self, name: &str, span: Span, problems: &mut Vec<Diagnostic>) {
        let first = name.split('.').next().unwrap_or(name);
        if LIBRARY.contains(&first) && name.contains('.') {
            if NOT_IN_BROWSER.contains(&first) {
                problems.push(
                    Diagnostic::error(
                        format!("`{first}` is not available in the admin's page"),
                        span,
                    )
                    .with_label("used by a view")
                    .with_help(
                        "`view_...` methods run in the browser: they may use only what a page can",
                    ),
                );
                return;
            }
            let short = name[first.len() + 1..].split('.').next().unwrap_or("");
            if first != "admin" && !short.is_empty() {
                self.library.insert((first.to_string(), short.to_string()));
            }
            return;
        }
        // `Post.filter(...)`: the database stays on the server.
        if let Some((owner, _)) = name.rsplit_once('.')
            && self.tables.contains(owner)
        {
            problems.push(
                Diagnostic::error("the database is not available in the admin's page", span)
                    .with_label("used by a view")
                    .with_help(
                        "`view_...` methods run in the browser: they get the row and may use its fields only",
                    ),
            );
            return;
        }
        if self.tables.contains(name) {
            return;
        }
        // The item itself, or the enum a variant (`Status.Draft`) belongs to.
        let owner = if self.by_name.contains_key(name) {
            name.to_string()
        } else {
            match name.rsplit_once('.') {
                Some((owner, _)) if self.by_name.contains_key(owner) => owner.to_string(),
                _ => return,
            }
        };
        if self.copied.contains(&owner) {
            return;
        }
        let Some(found) = self.by_name.get(&owner).copied() else {
            return;
        };
        self.copied.insert(owner.clone());
        let mut item = found.clone();
        self.follow(&mut item, problems);
        self.items.push(item);
        let members: Vec<Item> = self
            .members
            .get(&owner)
            .map(|items| items.iter().map(|item| (*item).clone()).collect())
            .unwrap_or_default();
        for mut member in members {
            if let Some(name) = item_name(&member) {
                self.copied.insert(name);
            }
            self.follow(&mut member, problems);
            self.items.push(member);
        }
    }
}

/// The names an item uses.
#[derive(Default)]
struct Names {
    found: Vec<(String, Span)>,
}

impl Visitor for Names {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Name(name) = &expression.kind {
            self.found.push((name.clone(), expression.span));
        }
        if let ExpressionKind::Field { object, field } = &expression.kind
            && let ExpressionKind::Name(name) = &object.kind
        {
            self.found
                .push((format!("{name}.{}", field.name), expression.span));
        }
        if let ExpressionKind::TypeApplied { name, .. } = &expression.kind {
            self.found.push((name.name.clone(), name.span));
        }
        visit::walk_expression(self, expression);
    }

    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        if let TypeKind::Named { name, .. } = &type_expression.kind {
            self.found.push((name.name.clone(), name.span));
        }
        visit::walk_type_expression(self, type_expression);
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        match &pattern.kind {
            PatternKind::Destructure { class, .. } => {
                self.found.push((class.name.clone(), class.span))
            }
            PatternKind::Binding(name) if name.contains('.') => {
                self.found.push((name.clone(), pattern.span))
            }
            _ => {}
        }
        visit::walk_pattern(self, pattern);
    }
}

/// Moves every span by a number of positions.
struct Moved(usize);

impl Visitor for Moved {
    fn span(&mut self, span: &mut Span) {
        *span = Span::new(span.start + self.0, span.end + self.0);
    }
}
