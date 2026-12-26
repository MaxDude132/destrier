//! `dst lsp`: the Destrier language server.
//!
//! It speaks the Language Server Protocol over standard input and output,
//! so any editor with LSP support can use it. It offers:
//!
//! - errors as you type, in the file being edited and in the files it
//!   imports;
//! - formatting (`dst format`);
//! - the type of a binding or expression on hover;
//! - go to definition, for declarations (across files), local bindings and
//!   parameters, and the fields and methods of a class;
//! - completion of members, names in scope, keywords, imports and tables
//!   (see `server/completion.rs`);
//! - find references and rename, across the files of the workspace (see
//!   `server/references.rs`);
//! - an outline of each file's declarations, databases included.
//!
//! Every change re-reads and re-checks the edited file with its imports,
//! as `dst check` does, using the text of open files instead of what is on
//! disk. A migration file is checked with the file that declares its
//! database. Module paths are found from the workspace folder when the file
//! is inside it, from the file's own folder otherwise.

use crate::checker::Checked;
use crate::diagnostic::Diagnostic;
use crate::format;
use crate::graph;
use crate::json;
use crate::lift;
use crate::modules;
use crate::parser;
use crate::source::{SourceMap, Span};
use crate::sql;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::Type;
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

mod completion;
mod references;

use references::is_identifier;

/// Runs the server until the editor shuts it down.
pub fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (connection, io_threads) = Connection::stdio();
    let capabilities = json!({
        "positionEncoding": "utf-16",
        "textDocumentSync": {
            "openClose": true,
            "change": 1,
            "save": { "includeText": false },
        },
        "hoverProvider": true,
        "definitionProvider": true,
        "documentSymbolProvider": true,
        "documentFormattingProvider": true,
        "completionProvider": { "triggerCharacters": ["."] },
        "referencesProvider": true,
        "renameProvider": { "prepareProvider": true },
        "codeActionProvider": { "codeActionKinds": ["quickfix"] },
    });
    let parameters = connection.initialize(capabilities)?;
    let mut server = Server::new(&parameters);
    serve(&connection, &mut server)?;
    drop(connection);
    io_threads.join()?;
    Ok(())
}

/// The message loop, separate from the transport so that tests can drive it
/// through an in-memory connection.
pub fn serve(
    connection: &Connection,
    server: &mut Server,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    return Ok(());
                }
                let response = server.request(&request);
                connection.sender.send(Message::Response(response))?;
            }
            Message::Notification(notification) => {
                for outgoing in server.notification(&notification) {
                    connection.sender.send(Message::Notification(outgoing))?;
                }
            }
            Message::Response(_) => {}
        }
    }
    Ok(())
}

/// The state of the server: the open documents.
pub struct Server {
    /// Open documents by URI.
    documents: HashMap<String, String>,
    /// The workspace folder, if the editor gave one.
    root: Option<PathBuf>,
    /// For each checked document, the other files it last published errors
    /// for, so that they can be cleared once fixed.
    published: HashMap<String, HashSet<String>>,
}

impl Server {
    /// A server for the workspace named in the `initialize` parameters.
    pub fn new(parameters: &Value) -> Self {
        let root = parameters["workspaceFolders"][0]["uri"]
            .as_str()
            .or_else(|| parameters["rootUri"].as_str())
            .and_then(uri_to_path)
            .or_else(|| parameters["rootPath"].as_str().map(PathBuf::from));
        Server {
            documents: HashMap::default(),
            root,
            published: HashMap::default(),
        }
    }

    pub fn notification(&mut self, notification: &Notification) -> Vec<Notification> {
        let parameters = &notification.params;
        let uri = parameters["textDocument"]["uri"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        match notification.method.as_str() {
            "textDocument/didOpen" => {
                let text = parameters["textDocument"]["text"]
                    .as_str()
                    .unwrap_or_default();
                self.documents.insert(uri.clone(), text.to_string());
                self.publish(&uri)
            }
            "textDocument/didChange" => {
                // Full synchronisation: the last change holds the whole text.
                if let Some(text) = parameters["contentChanges"]
                    .as_array()
                    .and_then(|changes| changes.last())
                    .and_then(|change| change["text"].as_str())
                {
                    self.documents.insert(uri.clone(), text.to_string());
                }
                self.publish(&uri)
            }
            "textDocument/didSave" => self.publish(&uri),
            "textDocument/didClose" => {
                self.documents.remove(&uri);
                let mut cleared = vec![diagnostics_notification(&uri, Vec::new())];
                for other in self.published.remove(&uri).unwrap_or_default() {
                    cleared.push(diagnostics_notification(&other, Vec::new()));
                }
                cleared
            }
            _ => Vec::new(),
        }
    }

    pub fn request(&mut self, request: &Request) -> Response {
        let parameters = &request.params;
        let uri = parameters["textDocument"]["uri"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let position = (
            parameters["position"]["line"].as_u64().unwrap_or(0) as usize,
            parameters["position"]["character"].as_u64().unwrap_or(0) as usize,
        );
        let result = match request.method.as_str() {
            "textDocument/formatting" => self.formatting(&uri),
            "textDocument/hover" => self.hover(&uri, position),
            "textDocument/definition" => self.definition(&uri, position),
            "textDocument/documentSymbol" => self.symbols(&uri),
            "textDocument/codeAction" => self.code_actions(&uri, parameters),
            "textDocument/completion" => self.completion(&uri, position),
            "textDocument/references" => self.references(&uri, position, parameters),
            "textDocument/prepareRename" => self.prepare_rename(&uri, position),
            "textDocument/rename" => {
                let new_name = parameters["newName"].as_str().unwrap_or_default();
                match self.rename(&uri, position, new_name) {
                    Ok(edit) => edit,
                    Err(message) => {
                        return Response::new_err(
                            request.id.clone(),
                            lsp_server::ErrorCode::RequestFailed as i32,
                            message,
                        );
                    }
                }
            }
            _ => {
                return Response::new_err(
                    request.id.clone(),
                    lsp_server::ErrorCode::MethodNotFound as i32,
                    format!("unsupported request `{}`", request.method),
                );
            }
        };
        Response::new_ok(request.id.clone(), result)
    }

    fn text(&self, uri: &str) -> Option<String> {
        self.documents
            .get(uri)
            .cloned()
            .or_else(|| uri_to_path(uri).and_then(|path| std::fs::read_to_string(path).ok()))
    }

    /// Reads, loads and checks the document with its imports.
    /// With `effects`, also the errors that need the effect graph (one
    /// database per `atomic` group), which take longer to find: published
    /// errors need them, hover and go to definition do not.
    fn analyze(&self, uri: &str, effects: bool) -> Option<Analysis> {
        self.analyze_with(uri, effects, None)
    }

    /// Like [`Server::analyze`], with `text` as the document's text: what
    /// completion checks while a name is half typed.
    fn analyze_text(&self, uri: &str, text: String) -> Option<Analysis> {
        self.analyze_with(uri, false, Some(text))
    }

    fn analyze_with(&self, uri: &str, effects: bool, typed: Option<String>) -> Option<Analysis> {
        let document = uri_to_path(uri)?;
        // A migration file is checked as part of the program that declares
        // its database.
        let (entry_uri, path) = match migration_owner(&document) {
            Some(owner) => (path_to_uri(&owner), owner),
            None => (uri.to_string(), document.clone()),
        };
        let text = match &typed {
            Some(typed) if entry_uri == uri => typed.clone(),
            _ => self.text(&entry_uri)?,
        };
        let root = match &self.root {
            Some(root) if path.starts_with(root) => root.clone(),
            _ => path.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        // Open documents win over the files on disk.
        let mut open: HashMap<PathBuf, String> = self
            .documents
            .iter()
            .filter_map(|(uri, text)| Some((canonical(&uri_to_path(uri)?), text.clone())))
            .collect();
        if let Some(typed) = typed {
            open.insert(canonical(&document), typed);
        }
        let read = |file: &Path| match open.get(&canonical(file)) {
            Some(text) => Ok(text.clone()),
            None => std::fs::read_to_string(file),
        };
        let shown = crate::source::shown_path(&path);
        // A bug in the compiler must not take the editor's server down.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match modules::load_with(&shown, text, &root, &read) {
                Err((diagnostics, sources)) => Analysis {
                    entry_uri: entry_uri.clone(),
                    document: document.clone(),
                    sources,
                    diagnostics,
                    checked: None,
                },
                Ok(loaded) => {
                    // Checked as `dst check` does it: databases, default
                    // values, references and JSON first write code of their
                    // own, so the checker works on a copy. Names are looked
                    // up in the program as written.
                    let mut sources = loaded.sources;
                    let mut program = loaded.program.clone();
                    // The code of every migration is checked, as `dst
                    // migrate` would, so that errors in `data` blocks show.
                    for migrations in &mut program.migrations {
                        migrations.run = true;
                    }
                    let (mut checked, mut diagnostics) = json::check(&mut program, &mut sources);
                    if effects && diagnostics.is_empty() && sql::uses_databases(&checked) {
                        // As `dst check` does: one database per `atomic`.
                        lift::lift(&mut program, &mut checked);
                        diagnostics = sql::atomic_problems(&graph::build(&program, &checked));
                    }
                    Analysis {
                        entry_uri: entry_uri.clone(),
                        document: document.clone(),
                        sources,
                        diagnostics,
                        checked: Some((loaded.program, checked)),
                    }
                }
            }
        }))
        .ok()
    }

    /// The errors of the document and of the files it imports.
    fn publish(&mut self, uri: &str) -> Vec<Notification> {
        let Some(analysis) = self.analyze(uri, true) else {
            return Vec::new();
        };
        let mut by_file: HashMap<String, Vec<Value>> = HashMap::default();
        by_file.insert(uri.to_string(), Vec::new());
        by_file.insert(analysis.entry_uri.clone(), Vec::new());
        for diagnostic in &analysis.diagnostics {
            let file = analysis.sources.file(diagnostic.span.start);
            let file_uri = if is_made_up(&file.name) {
                analysis.entry_uri.clone()
            } else {
                analysis.uri_of(file)
            };
            by_file
                .entry(file_uri)
                .or_default()
                .push(diagnostic_json(diagnostic, &analysis.sources));
        }
        let mut notifications = Vec::new();
        let previous = self.published.remove(uri).unwrap_or_default();
        let mut now = HashSet::default();
        for (file_uri, diagnostics) in by_file {
            if file_uri != uri {
                now.insert(file_uri.clone());
            }
            notifications.push(diagnostics_notification(&file_uri, diagnostics));
        }
        for stale in previous.difference(&now) {
            // A file open in the editor publishes its own errors.
            if !self.documents.contains_key(stale) {
                notifications.push(diagnostics_notification(stale, Vec::new()));
            }
        }
        self.published.insert(uri.to_string(), now);
        notifications
    }

    fn formatting(&self, uri: &str) -> Value {
        let Some(text) = self.text(uri) else {
            return Value::Null;
        };
        match format::format(&text) {
            Ok(formatted) if formatted != text => json!([{
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": position_json(&text, text.len()),
                },
                "newText": formatted,
            }]),
            _ => json!([]),
        }
    }

    /// Quick fixes for the errors in the requested range that come with a
    /// fix, such as `?` to `!` on a value that can fail.
    fn code_actions(&self, uri: &str, parameters: &Value) -> Value {
        let Some(analysis) = self.analyze(uri, false) else {
            return json!([]);
        };
        let Some(file) = analysis.document_file() else {
            return json!([]);
        };
        let point = |key: &str| {
            let position = &parameters["range"][key];
            offset_of(
                &file.text,
                (
                    position["line"].as_u64().unwrap_or(0) as usize,
                    position["character"].as_u64().unwrap_or(0) as usize,
                ),
            )
        };
        let (start, end) = (file.base + point("start"), file.base + point("end"));
        let inside =
            |span: &Span| span.start >= file.base && span.end <= file.base + file.text.len();
        let actions: Vec<Value> = analysis
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                !diagnostic.fixes().is_empty()
                    && diagnostic.fixes().iter().all(|(span, _)| inside(span))
                    && diagnostic.span.start <= end
                    && diagnostic.span.end >= start
            })
            .map(|diagnostic| {
                let edits: Vec<Value> = diagnostic
                    .fixes()
                    .iter()
                    .map(|(span, text)| {
                        let local = Span::new(span.start - file.base, span.end - file.base);
                        json!({ "range": range_json(&file.text, local), "newText": text })
                    })
                    .collect();
                let title = if diagnostic.label.is_empty() {
                    diagnostic.message.clone()
                } else {
                    let mut title = diagnostic.label.clone();
                    title[..1].make_ascii_uppercase();
                    title
                };
                json!({
                    "title": title,
                    "kind": "quickfix",
                    "isPreferred": true,
                    "diagnostics": [diagnostic_json(diagnostic, &analysis.sources)],
                    "edit": { "changes": { uri: edits } },
                })
            })
            .collect();
        json!(actions)
    }

    fn hover(&self, uri: &str, position: (usize, usize)) -> Value {
        let Some(analysis) = self.analyze(uri, false) else {
            return Value::Null;
        };
        let Some((program, checked)) = &analysis.checked else {
            return Value::Null;
        };
        let Some(file) = analysis.document_file() else {
            return Value::Null;
        };
        let base = file.base;
        let offset = base + offset_of(&file.text, position);
        let inside = |span: &Span| span.start >= base && span.end <= base + file.text.len();
        let index = Index::build(program);
        let shown = |label: String, span: Span| {
            json!({
                "contents": { "kind": "markdown", "value": format!("```destrier\n{label}\n```") },
                "range": range_json(&file.text, Span::new(span.start - base, span.end - base)),
            })
        };
        // A declaration's name: its signature as written.
        for (name, span, declaration) in &index.declarations {
            if span.start <= offset && offset <= span.end && inside(span) {
                return shown(
                    index.signature(name, *declaration, &analysis.sources),
                    *span,
                );
            }
        }
        // A column of a table: the column as written.
        for (name, column) in &index.columns {
            if name.start <= offset && offset <= name.end && inside(column) {
                return shown(
                    file.text[column.start - base..column.end - base].to_string(),
                    *name,
                );
            }
        }
        // A binding's name: the type of its value.
        for (name, value) in &index.bindings {
            if name.span.start <= offset
                && offset <= name.span.end
                && let Some(ty) = checked.expression_types.get(value)
            {
                return shown(
                    format!("{}: {}", name.name, checked.types.display(ty)),
                    name.span,
                );
            }
        }
        // The innermost expression with a type.
        let found = checked
            .expression_types
            .iter()
            .filter(|(span, _)| span.start <= offset && offset <= span.end && inside(span))
            .min_by_key(|(span, _)| span.end - span.start);
        // `User.age` or `order.user`: the column as written.
        if index
            .fields
            .iter()
            .any(|(span, _, _)| span.start <= offset && offset <= span.end)
            && let Some(target) = index.definition(offset, checked)
            && let Some((_, column)) = index.columns.iter().find(|(name, _)| *name == target)
            && let Some((field, _, _)) = index
                .fields
                .iter()
                .find(|(span, _, _)| span.start <= offset && offset <= span.end)
        {
            let column_file = analysis.sources.file(column.start);
            let local = Span::new(
                column.start - column_file.base,
                column.end - column_file.base,
            );
            return shown(column_file.text[local.range()].to_string(), *field);
        }
        // A name with no type of its own, like a table in
        // `User.filter(...)`: its declaration.
        if let Some((span, name)) = index
            .names
            .iter()
            .find(|(span, _)| span.start <= offset && offset <= span.end)
            && !checked.expression_types.contains_key(span)
            && found.is_none_or(|(found, _)| found.end - found.start > span.end - span.start)
            && let Some((_, _, declaration)) = index
                .declarations
                .iter()
                .find(|(declared, _, _)| declared == name)
            && !is_made_up(&analysis.sources.file(declaration.start).name)
        {
            return shown(
                index.signature(name, *declaration, &analysis.sources),
                *span,
            );
        }
        match found {
            Some((span, ty)) => {
                let shown_type = checked.types.display(ty);
                let label = match index.name_at(*span) {
                    Some(name) => format!("{}: {shown_type}", short_name(name)),
                    None => shown_type,
                };
                shown(label, *span)
            }
            None => Value::Null,
        }
    }

    fn definition(&self, uri: &str, position: (usize, usize)) -> Value {
        let Some(analysis) = self.analyze(uri, false) else {
            return Value::Null;
        };
        let Some((program, checked)) = &analysis.checked else {
            return Value::Null;
        };
        let Some(document) = analysis.document_file() else {
            return Value::Null;
        };
        let offset = document.base + offset_of(&document.text, position);
        let index = Index::build(program);
        let Some(target) = index.definition(offset, checked) else {
            return Value::Null;
        };
        let file = analysis.sources.file(target.start);
        if is_made_up(&file.name) {
            return Value::Null;
        }
        let file_uri = analysis.uri_of(file);
        let local = Span::new(target.start - file.base, target.end - file.base);
        json!({ "uri": file_uri, "range": range_json(&file.text, local) })
    }

    fn symbols(&self, uri: &str) -> Value {
        let Some(text) = self.text(uri) else {
            return Value::Null;
        };
        let (program, _) = parser::parse_as_written(&text);
        let mut symbols = Vec::new();
        let mut index = 0;
        while index < program.items.len() {
            let item = match &program.items[index] {
                Item::Annotated(annotated) => annotated.item.as_ref(),
                item => item,
            };
            index += 1;
            match item {
                Item::Function(function) => {
                    symbols.push(symbol(
                        &text,
                        &function.name.name,
                        12,
                        function.span,
                        function.name.span,
                        Vec::new(),
                    ));
                }
                Item::Foreign(foreign) => {
                    for function in &foreign.functions {
                        symbols.push(symbol(
                            &text,
                            &function.name.name,
                            12,
                            function.span,
                            function.name.span,
                            Vec::new(),
                        ));
                    }
                }
                Item::Class(class) => {
                    let children = class_children(&text, class);
                    symbols.push(symbol(
                        &text,
                        &class.name.name,
                        5,
                        class.span,
                        class.name.span,
                        children,
                    ));
                }
                Item::TypeDeclaration(declaration) => {
                    symbols.push(symbol(
                        &text,
                        &declaration.name.name,
                        11,
                        declaration.span,
                        declaration.name.span,
                        Vec::new(),
                    ));
                }
                Item::Enum(enumeration) => {
                    // The enum's variants and methods follow it.
                    let prefix = format!("{}.", enumeration.name.name);
                    let mut children = Vec::new();
                    while let Some(next) = program.items.get(index) {
                        match next {
                            Item::Class(class) if class.name.name.starts_with(&prefix) => {
                                let name = &class.name.name[prefix.len()..];
                                let members = class_children(&text, class);
                                children.push(symbol(
                                    &text,
                                    name,
                                    22,
                                    class.span,
                                    class.name.span,
                                    members,
                                ));
                            }
                            Item::Function(function) if function.name.name.starts_with(&prefix) => {
                                let name = &function.name.name[prefix.len()..];
                                children.push(symbol(
                                    &text,
                                    name,
                                    6,
                                    function.span,
                                    function.name.span,
                                    Vec::new(),
                                ));
                            }
                            _ => break,
                        }
                        index += 1;
                    }
                    symbols.push(symbol(
                        &text,
                        &enumeration.name.name,
                        10,
                        enumeration.span,
                        enumeration.name.span,
                        children,
                    ));
                }
                Item::Statement(Statement::Function(function)) => {
                    symbols.push(symbol(
                        &text,
                        &function.name.name,
                        12,
                        function.span,
                        function.name.span,
                        Vec::new(),
                    ));
                }
                Item::Store(store) => {
                    symbols.push(symbol(
                        &text,
                        &store.name.name,
                        13,
                        store.span,
                        store.name.span,
                        Vec::new(),
                    ));
                }
                Item::Redis(block) => {
                    let children = block
                        .keys
                        .iter()
                        .map(|key| {
                            symbol(
                                &text,
                                &key.name.name,
                                8,
                                key.span,
                                key.name.span,
                                Vec::new(),
                            )
                        })
                        .collect();
                    symbols.push(symbol(
                        &text,
                        &block.name.name,
                        2,
                        block.span,
                        block.name.span,
                        children,
                    ));
                }
                Item::Database(database) => {
                    let children = database
                        .members
                        .iter()
                        .map(|member| database_member_symbol(&text, member))
                        .collect();
                    symbols.push(symbol(
                        &text,
                        &database.name.name,
                        2,
                        database.span,
                        database.name.span,
                        children,
                    ));
                }
                Item::Table(table) => symbols.push(table_symbol(&text, table)),
                Item::Migration(migration) => {
                    // The tables, views and triggers it creates.
                    let children = migration
                        .steps
                        .iter()
                        .filter_map(|step| match &step.kind {
                            StepKind::CreateTable(table) => Some(table_symbol(&text, table)),
                            StepKind::CreateView(view) => Some(symbol(
                                &text,
                                &view.name.name,
                                5,
                                view.span,
                                view.name.span,
                                Vec::new(),
                            )),
                            StepKind::CreateTrigger(trigger) => Some(symbol(
                                &text,
                                &trigger.name.name,
                                24,
                                trigger.span,
                                trigger.name.span,
                                Vec::new(),
                            )),
                            _ => None,
                        })
                        .collect();
                    symbols.push(symbol(
                        &text,
                        &format!("migration {}", migration.database.name),
                        2,
                        migration.span,
                        migration.database.span,
                        children,
                    ));
                }
                Item::App(app) => {
                    symbols.push(symbol(
                        &text,
                        &app.name.name,
                        13,
                        app.span,
                        app.name.span,
                        Vec::new(),
                    ));
                }
                Item::Statement(_) | Item::Import(_) | Item::Annotated(_) => {}
            }
        }
        Value::Array(symbols)
    }
}

/// What checking a document found.
struct Analysis {
    /// The file checked: the document, or for a migration file the file
    /// that declares its database.
    entry_uri: String,
    /// The document asked about.
    document: PathBuf,
    sources: SourceMap,
    diagnostics: Vec<Diagnostic>,
    /// The merged program and what the checker learned, when the files
    /// loaded.
    checked: Option<(Program, Checked)>,
}

// ----- Finding names ---------------------------------------------------------

/// The names of a merged program and where they are declared.
#[derive(Default)]
struct Index<'p> {
    /// Top-level declarations by full name: their name span, and the span of
    /// the whole declaration.
    declarations: Vec<(String, Span, Span)>,
    /// Classes by full name.
    classes: HashMap<String, &'p Class>,
    /// The tables of databases by full name: each is also a class of rows.
    tables: HashMap<String, &'p Table>,
    /// Local definitions: bindings, parameters, `for` variables, pattern
    /// bindings and local functions, with the span of the top-level
    /// declaration or statement they are in.
    locals: Vec<(String, Span, Span)>,
    /// Bindings: the name and the span of the value.
    bindings: Vec<(Identifier, Span)>,
    /// Uses of names: the expression span and the name.
    names: Vec<(Span, String)>,
    /// Type names used in annotations and patterns.
    type_names: Vec<(Span, String)>,
    /// `object.field`: the span of the field name and of the object.
    fields: Vec<(Span, String, Span)>,
    /// The columns of tables: the span of the name and of the whole column.
    columns: Vec<(Span, Span)>,
    /// The full names of enums.
    enums: HashSet<String>,
    /// The names of class fields and methods where they are declared.
    members: Vec<Span>,
    /// The named parameters of functions and methods: the span of the
    /// function's name, the parameter's name and the span of that name.
    parameters: Vec<(Span, String, Span)>,
    /// Named arguments, `area(circle = c)`: the argument's name, and the
    /// span of the name the call is made through (`area`, or `method` in
    /// `object.method(...)`).
    arguments: Vec<(Identifier, Span)>,
    /// The fields named in `Class { field }` patterns: the field's name,
    /// the class's full name, and whether it is the shorthand that also
    /// binds a local of that name.
    pattern_fields: Vec<(Identifier, String, bool)>,
    /// Each name written in an import, with the declaration it names.
    imported: Vec<(Span, Span)>,
}

/// A name written somewhere, and the name of the declaration it stands
/// for: what find references and rename work from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Occurrence {
    span: Span,
    target: Span,
    /// How a rename rewrites it.
    form: Form,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Plain,
    /// The field of the shorthand pattern `Circle { radius }`, renamed as
    /// `Circle { new: radius }`.
    PatternField,
    /// The local the shorthand binds, renamed as `Circle { radius: new }`.
    PatternLocal,
}

impl Analysis {
    /// The source file of the document asked about.
    /// None for a migration file that is not saved yet: the program only
    /// reads the migrations on disk.
    fn document_file(&self) -> Option<&crate::source::SourceFile> {
        let entry = self.sources.entry();
        if self.uri_of(entry) == path_to_uri(&self.document) {
            return Some(entry);
        }
        let wanted = canonical(&self.document);
        self.sources
            .files
            .iter()
            .find(|file| !is_made_up(&file.name) && canonical(Path::new(&file.name)) == wanted)
    }

    /// The editor's name for a source file.
    fn uri_of(&self, file: &crate::source::SourceFile) -> String {
        if file.base == 0 {
            self.entry_uri.clone()
        } else {
            path_to_uri(Path::new(&file.name))
        }
    }
}

impl<'p> Index<'p> {
    /// A table's name, columns, column types and defaults.
    fn table(&mut self, table: &'p Table) {
        self.declarations
            .push((table.name.name.clone(), table.name.span, table.span));
        self.tables.insert(table.name.name.clone(), table);
        for column in &table.columns {
            self.columns
                .push((column.field.name.span, column_span(column)));
            self.type_expression(&column.field.type_expression);
            if let Some(default) = &column.field.default {
                self.expression(default, table.span);
            }
        }
    }

    fn build(program: &'p Program) -> Self {
        let mut index = Index {
            imported: program.imported_names.clone(),
            ..Index::default()
        };
        // `table User` in a database: a use of the table declared elsewhere.
        for name in &program.listed_tables {
            index.names.push((name.span, name.name.clone()));
        }
        for item in &program.items {
            let item = match item {
                Item::Annotated(annotated) => {
                    for annotation in &annotated.annotations {
                        index.expression(annotation, annotated.span);
                    }
                    annotated.item.as_ref()
                }
                item => item,
            };
            match item {
                Item::Function(function) => {
                    // A migration's `data` block is a function the
                    // compiler names: only what is inside it is indexed.
                    if !function.name.name.contains('#') {
                        index.declarations.push((
                            function.name.name.clone(),
                            function.name.span,
                            function.span,
                        ));
                    }
                    index.function(function, function.span);
                }
                Item::Class(class) => {
                    index
                        .declarations
                        .push((class.name.name.clone(), class.name.span, class.span));
                    index.classes.insert(class.name.name.clone(), class);
                    for field in &class.fields {
                        index.members.push(field.name.span);
                        index.type_expression(&field.type_expression);
                        if let Some(default) = &field.default {
                            index.expression(default, class.span);
                        }
                    }
                    for method in &class.methods {
                        index.members.push(method.name.span);
                        index.function(method, method.span);
                    }
                }
                Item::Enum(enumeration) => {
                    index.enums.insert(enumeration.name.name.clone());
                    index.declarations.push((
                        enumeration.name.name.clone(),
                        enumeration.name.span,
                        enumeration.span,
                    ));
                }
                Item::TypeDeclaration(declaration) => {
                    index.declarations.push((
                        declaration.name.name.clone(),
                        declaration.name.span,
                        declaration.span,
                    ));
                    index.type_expression(&declaration.value);
                }
                // The entry script's statements share one scope, which
                // functions do not see.
                Item::Statement(statement) => index.statement(statement, TOP_LEVEL),
                Item::Database(database) => {
                    index.declarations.push((
                        database.name.name.clone(),
                        database.name.span,
                        database.span,
                    ));
                    index.expression(&database.location, database.span);
                    for member in &database.members {
                        match member {
                            DatabaseMember::Table(table) => index.table(table),
                            DatabaseMember::Key(key) => {
                                index.declarations.push((
                                    key.name.name.clone(),
                                    key.name.span,
                                    key.span,
                                ));
                                for parameter in &key.parameters {
                                    if let Parameter::Named {
                                        type_expression, ..
                                    } = parameter
                                    {
                                        index.type_expression(type_expression);
                                    }
                                }
                                if let Some(value_type) = &key.value_type {
                                    index.type_expression(value_type);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Item::Table(table) => index.table(table),
                Item::Store(store) => {
                    index
                        .declarations
                        .push((store.name.name.clone(), store.name.span, store.span));
                    index.type_expression(&store.value_type);
                    if let Some(location) = &store.location {
                        index.expression(location, store.span);
                    }
                }
                Item::Redis(block) => {
                    index
                        .declarations
                        .push((block.name.name.clone(), block.name.span, block.span));
                    index.expression(&block.location, block.span);
                    for key in &block.keys {
                        index
                            .declarations
                            .push((key.name.name.clone(), key.name.span, key.span));
                        for parameter in &key.parameters {
                            if let Parameter::Named {
                                type_expression, ..
                            } = parameter
                            {
                                index.type_expression(type_expression);
                            }
                        }
                        if let Some(value_type) = &key.value_type {
                            index.type_expression(value_type);
                        }
                    }
                }
                Item::App(app) => {
                    index
                        .declarations
                        .push((app.name.name.clone(), app.name.span, app.span));
                    for argument in &app.arguments {
                        index.expression(&argument.value, app.span);
                    }
                }
                Item::Import(_) | Item::Migration(_) | Item::Foreign(_) | Item::Annotated(_) => {}
            }
        }
        index
    }

    fn local(&mut self, name: &str, span: Span, scope: Span) {
        self.locals.push((name.to_string(), span, scope));
    }

    fn function(&mut self, function: &Function, scope: Span) {
        for parameter in &function.parameters {
            if let Parameter::Named {
                name,
                type_expression,
                default,
            } = parameter
            {
                if let Some(default) = default {
                    self.expression(default, scope);
                }
                if name.name != "self" {
                    self.local(&name.name, name.span, scope);
                    self.parameters
                        .push((function.name.span, name.name.clone(), name.span));
                }
                self.type_expression(type_expression);
            }
        }
        if let Some(return_type) = &function.return_type {
            self.type_expression(return_type);
        }
        self.block(&function.body, scope);
    }

    fn type_expression(&mut self, type_expression: &TypeExpression) {
        match &type_expression.kind {
            TypeKind::Named { name, arguments } => {
                self.type_names.push((name.span, name.name.clone()));
                for argument in arguments {
                    self.type_expression(argument);
                }
            }
            TypeKind::Unit | TypeKind::Pack(_) => {}
            TypeKind::Shape(members) => {
                for member in members {
                    match member {
                        ShapeMember::Field(field) => self.type_expression(&field.type_expression),
                        ShapeMember::Method(method) => {
                            for parameter in &method.parameters {
                                if let Parameter::Named {
                                    type_expression, ..
                                } = parameter
                                {
                                    self.type_expression(type_expression);
                                }
                            }
                            if let Some(return_type) = &method.return_type {
                                self.type_expression(return_type);
                            }
                        }
                    }
                }
            }
            TypeKind::Intersection(left, right) => {
                self.type_expression(left);
                self.type_expression(right);
            }
            TypeKind::Optional(inner) => self.type_expression(inner),
            TypeKind::Fallible { success, error } => {
                self.type_expression(success);
                self.type_expression(error);
            }
            TypeKind::Function {
                parameters,
                return_type,
            } => {
                for parameter in parameters {
                    self.type_expression(&parameter.type_expression);
                }
                self.type_expression(return_type);
            }
        }
    }

    fn block(&mut self, block: &Block, scope: Span) {
        for statement in &block.statements {
            self.statement(statement, scope);
        }
    }

    fn statement(&mut self, statement: &Statement, scope: Span) {
        match statement {
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                if let Some(type_expression) = type_expression {
                    self.type_expression(type_expression);
                }
                self.expression(value, scope);
                self.local(&name.name, name.span, scope);
                self.bindings.push((name.clone(), value.span));
            }
            Statement::Expression(expression) => self.expression(expression, scope),
            Statement::Function(function) => {
                self.local(&function.name.name, function.name.span, scope);
                self.function(function, scope);
            }
        }
    }

    fn pattern(&mut self, pattern: &Pattern, scope: Span) {
        match &pattern.kind {
            PatternKind::Binding(name) => self.local(name, pattern.span, scope),
            PatternKind::Failure(inner) => self.pattern(inner, scope),
            PatternKind::AnyOf(patterns) => {
                for item in patterns {
                    self.pattern(item, scope);
                }
            }
            PatternKind::List {
                before,
                rest,
                after,
            } => {
                for item in before {
                    self.pattern(item, scope);
                }
                if let Some(name) = rest.as_ref().and_then(|rest| rest.name.as_ref()) {
                    self.local(&name.name, name.span, scope);
                }
                for item in after {
                    self.pattern(item, scope);
                }
            }
            PatternKind::Destructure { class, fields, .. } => {
                self.type_names.push((class.span, class.name.clone()));
                for field in fields {
                    self.pattern_fields.push((
                        field.name.clone(),
                        class.name.clone(),
                        // A shorthand of a value taken apart is written
                        // out, with the span of the field's name.
                        field
                            .pattern
                            .as_ref()
                            .is_none_or(|pattern| pattern.span == field.name.span),
                    ));
                    match &field.pattern {
                        Some(inner) => self.pattern(inner, scope),
                        None => self.local(&field.name.name, field.name.span, scope),
                    }
                }
            }
            _ => {}
        }
    }

    fn expression(&mut self, expression: &Expression, scope: Span) {
        match &expression.kind {
            ExpressionKind::Name(name) => self.names.push((expression.span, name.clone())),
            ExpressionKind::TypeApplied { name, types } => {
                self.names.push((name.span, name.name.clone()));
                for type_expression in types {
                    self.type_expression(type_expression);
                }
            }
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::SelfValue => {}
            ExpressionKind::Foreign(call) => {
                for value in &call.arguments {
                    self.expression(value, scope);
                }
            }
            ExpressionKind::Partial { captured, .. } => {
                for value in captured {
                    self.expression(value, scope);
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner, scope);
                    }
                }
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.expression(item, scope);
                }
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand, scope),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left, scope);
                self.expression(right, scope);
            }
            ExpressionKind::Call { callee, arguments } => {
                self.expression(callee, scope);
                let through = match &callee.kind {
                    ExpressionKind::Name(_) => Some(callee.span),
                    ExpressionKind::TypeApplied { name, .. } => Some(name.span),
                    ExpressionKind::Field { field, .. } => Some(field.span),
                    _ => None,
                };
                for argument in arguments {
                    if let (Some(name), Some(through)) = (&argument.name, through) {
                        self.arguments.push((name.clone(), through));
                    }
                    self.expression(&argument.value, scope);
                }
            }
            ExpressionKind::Field { object, field } => {
                self.fields
                    .push((field.span, field.name.clone(), object.span));
                self.expression(object, scope);
            }
            ExpressionKind::Index { object, index } => {
                self.expression(object, scope);
                self.expression(index, scope);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner) => self.expression(inner, scope),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.expression(subject, scope);
                self.block(then_block, scope);
                if let Some(block) = else_block {
                    self.block(block, scope);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                self.expression(subject, scope);
                self.expression(when_present, scope);
                self.expression(when_absent, scope);
            }
            ExpressionKind::Is { value, pattern } => {
                self.expression(value, scope);
                self.pattern(pattern, scope);
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition, scope);
                self.block(then_block, scope);
                if let Some(branch) = else_branch {
                    self.expression(branch, scope);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject, scope);
                for arm in arms {
                    self.pattern(&arm.pattern, scope);
                    if let Some(guard) = &arm.guard {
                        self.expression(guard, scope);
                    }
                    self.expression(&arm.body, scope);
                }
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                self.expression(iterable, scope);
                self.local(&variable.name, variable.span, scope);
                self.block(body, scope);
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => {
                self.block(block, scope)
            }
            ExpressionKind::With { bindings, body } => {
                for binding in bindings {
                    self.expression(&binding.value, scope);
                    self.local(&binding.name.name, binding.name.span, scope);
                }
                self.block(body, scope);
            }
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value, scope);
                }
            }
        }
    }

    /// How hover shows the declaration of `name`: its signature as
    /// written, `table User` for a table.
    fn signature(&self, name: &str, declaration: Span, sources: &SourceMap) -> String {
        if self.tables.contains_key(name) {
            return format!("table {}", short_name(name));
        }
        let file = sources.file(declaration.start);
        let local = Span::new(declaration.start - file.base, declaration.end - file.base);
        signature_text(&file.text, local)
    }

    /// The name used at exactly `span`, if the expression there is a name.
    fn name_at(&self, span: Span) -> Option<&str> {
        self.names
            .iter()
            .find(|(name_span, _)| *name_span == span)
            .map(|(_, name)| name.as_str())
    }

    fn declaration(&self, name: &str) -> Option<Span> {
        self.declarations
            .iter()
            .find(|(declared, _, _)| declared == name)
            .map(|(_, span, _)| *span)
    }

    /// Where the name at `offset` is declared.
    fn definition(&self, offset: usize, checked: &Checked) -> Option<Span> {
        let within = |span: &Span| span.start <= offset && offset <= span.end;
        if let Some((span, name)) = self.names.iter().find(|(span, _)| within(span)) {
            return self.resolve_name(*span, name);
        }
        if let Some((_, field, object)) = self.fields.iter().find(|(span, _, _)| within(span)) {
            return self.resolve_field(field, *object, checked);
        }
        if let Some((name, through)) = self.arguments.iter().find(|(name, _)| within(&name.span)) {
            return self.resolve_argument(&name.name, *through, checked);
        }
        if let Some((field, class, _)) = self
            .pattern_fields
            .iter()
            .find(|(field, _, shorthand)| !shorthand && within(&field.span))
        {
            return self.member_of(class, &field.name);
        }
        // A type name in an annotation or a pattern.
        if let Some((_, name)) = self.type_names.iter().find(|(span, _)| within(span)) {
            return self.declaration(name);
        }
        // A name in an import.
        self.imported
            .iter()
            .find(|(span, _)| within(span))
            .map(|(_, target)| *target)
    }

    /// The declaration a name used at `span` stands for: the nearest
    /// earlier local of that name in the same declaration, else a
    /// top-level declaration.
    fn resolve_name(&self, span: Span, name: &str) -> Option<Span> {
        let within = |outer: &Span| outer.start <= span.start && span.start <= outer.end;
        let in_declaration = self
            .declarations
            .iter()
            .any(|(_, _, declaration)| within(declaration));
        let local = self
            .locals
            .iter()
            .filter(|(local, definition, scope)| {
                let visible = if *scope == TOP_LEVEL {
                    !in_declaration
                } else {
                    within(scope)
                };
                local == name && visible && definition.start <= span.start
            })
            .max_by_key(|(_, definition, _)| definition.start);
        if let Some((_, definition, _)) = local {
            return Some(*definition);
        }
        self.declaration(name)
    }

    /// The field or method `object.field` names: in the class of the
    /// object, or a column of the table, a variant or function of the enum
    /// named.
    fn resolve_field(&self, field: &str, object: Span, checked: &Checked) -> Option<Span> {
        if let Some(name) = self.name_at(object) {
            // `User.age` in a filter: a column of the table named.
            if let Some(table) = self.tables.get(name) {
                return table_column(table, field);
            }
            // `Shape.Circle`, `Shape.make()`.
            if self.enums.contains(name) {
                return self.declaration(&format!("{name}.{field}"));
            }
        }
        let class = match checked.expression_types.get(&object)? {
            Type::Class(id) => {
                let info = &checked.types.classes[*id];
                match &info.instance_of {
                    Some((template, _)) => checked.types.classes[*template].name.clone(),
                    None => info.name.clone(),
                }
            }
            Type::Enum(id) => {
                let template = checked.types.enum_template(*id);
                let name = &checked.types.enums[template].name;
                return self.declaration(&format!("{name}.{field}"));
            }
            _ => return None,
        };
        self.member_of(&class, field)
    }

    /// A field or method of the class (or column of the table) with that
    /// full name.
    fn member_of(&self, class: &str, field: &str) -> Option<Span> {
        if let Some(table) = self.tables.get(class) {
            return table_column(table, field);
        }
        let class = self.classes.get(class)?;
        if let Some(found) = class
            .fields
            .iter()
            .find(|candidate| candidate.name.name == field)
        {
            return Some(found.name.span);
        }
        class
            .methods
            .iter()
            .find(|method| method.name.name == field)
            .map(|method| method.name.span)
    }

    /// The parameter (or field, for a constructor; column, for the methods
    /// a table writes) a named argument of a call through `through` names.
    fn resolve_argument(&self, name: &str, through: Span, checked: &Checked) -> Option<Span> {
        let callee =
            if let Some((span, called)) = self.names.iter().find(|(span, _)| *span == through) {
                self.resolve_name(*span, called)
            } else if let Some((_, method, object)) =
                self.fields.iter().find(|(span, _, _)| *span == through)
            {
                match self.resolve_field(method, *object, checked) {
                    Some(found) => Some(found),
                    // `User.create(name = ...)`, `user.with(age = ...)`: the
                    // methods a table has take its columns.
                    None => {
                        let table = match self.name_at(*object) {
                            Some(name) if self.tables.contains_key(name) => name.to_string(),
                            _ => match checked.expression_types.get(object)? {
                                Type::Class(id) => checked.types.classes[*id].name.clone(),
                                _ => return None,
                            },
                        };
                        return self
                            .tables
                            .get(&table)
                            .and_then(|table| table_column(table, name));
                    }
                }
            } else {
                None
            }?;
        if let Some((_, _, parameter)) = self
            .parameters
            .iter()
            .find(|(function, parameter, _)| *function == callee && parameter == name)
        {
            return Some(*parameter);
        }
        // A constructor: the class's field, or the table's column.
        let (class, _, _) = self
            .declarations
            .iter()
            .find(|(_, span, _)| *span == callee)?;
        self.member_of(class, name)
    }

    /// Every name of the program and the declaration it stands for,
    /// declarations included (each stands for itself).
    fn occurrences(&self, checked: &Checked) -> Vec<Occurrence> {
        let mut found = Vec::new();
        let mut add = |span: Span, target: Option<Span>, form: Form| {
            if let Some(target) = target {
                found.push(Occurrence { span, target, form });
            }
        };
        for (_, span, _) in &self.declarations {
            add(*span, Some(*span), Form::Plain);
        }
        for span in &self.members {
            add(*span, Some(*span), Form::Plain);
        }
        for (name, _) in &self.columns {
            add(*name, Some(*name), Form::Plain);
        }
        let shorthands: HashSet<Span> = self
            .pattern_fields
            .iter()
            .filter(|(_, _, shorthand)| *shorthand)
            .map(|(field, _, _)| field.span)
            .collect();
        for (_, span, _) in &self.locals {
            let form = if shorthands.contains(span) {
                Form::PatternLocal
            } else {
                Form::Plain
            };
            add(*span, Some(*span), form);
        }
        for (span, name) in &self.names {
            add(*span, self.resolve_name(*span, name), Form::Plain);
            // `Shape.Circle`: `Shape` is the enum.
            if let Some((owner, _)) = name.rsplit_once('.')
                && self.enums.contains(owner)
            {
                add(*span, self.declaration(owner), Form::Plain);
            }
        }
        for (span, field, object) in &self.fields {
            add(
                *span,
                self.resolve_field(field, *object, checked),
                Form::Plain,
            );
        }
        for (name, through) in &self.arguments {
            add(
                name.span,
                self.resolve_argument(&name.name, *through, checked),
                Form::Plain,
            );
        }
        for (field, class, shorthand) in &self.pattern_fields {
            let form = if *shorthand {
                Form::PatternField
            } else {
                Form::Plain
            };
            add(field.span, self.member_of(class, &field.name), form);
        }
        for (span, name) in &self.type_names {
            add(*span, self.declaration(name), Form::Plain);
            if let Some((owner, _)) = name.rsplit_once('.')
                && self.enums.contains(owner)
            {
                add(*span, self.declaration(owner), Form::Plain);
            }
        }
        for (span, target) in &self.imported {
            add(*span, Some(*target), Form::Plain);
        }
        found
    }
}

/// The column of `table` that `row.field` reads: the column itself, or for
/// `user_id` the reference column `user`.
fn table_column(table: &Table, field: &str) -> Option<Span> {
    table
        .columns
        .iter()
        .find(|column| {
            let name = &column.field.name.name;
            name == field || field.strip_suffix("_id") == Some(name.as_str())
        })
        .map(|column| column.field.name.span)
}

/// A column as written, from its name to its last word.
fn column_span(column: &Column) -> Span {
    let mut span = column.field.name.span.to(column.field.type_expression.span);
    if let Some(default) = &column.field.default {
        span = span.to(default.span);
    }
    if let Some((_, words)) = column.on_delete {
        span = span.to(words);
    }
    span
}

/// The scope of the entry script's own statements.
const TOP_LEVEL: Span = Span {
    start: 0,
    end: usize::MAX,
};

/// `geometry.shapes.area` -> `area`
fn short_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// A declaration as written, up to its body.
fn signature_text(text: &str, declaration: Span) -> String {
    let written = &text[declaration.start..declaration.end.min(text.len())];
    let head = match written.find('{') {
        // `type Named = { ... }` is all signature.
        Some(_) if written.starts_with("type ") => written,
        Some(brace) => written[..brace].trim_end(),
        None => written,
    };
    head.to_string()
}

// ----- Protocol helpers -------------------------------------------------------

fn diagnostics_notification(uri: &str, diagnostics: Vec<Value>) -> Notification {
    Notification::new(
        "textDocument/publishDiagnostics".to_string(),
        json!({ "uri": uri, "diagnostics": diagnostics }),
    )
}

/// For a file `folder/migrations/Shop/0001_initial.dst`, the file of
/// `folder` that declares `database Shop`.
fn migration_owner(path: &Path) -> Option<PathBuf> {
    let database_folder = path.parent()?;
    let migrations = database_folder.parent()?;
    if migrations.file_name()? != "migrations" {
        return None;
    }
    let database = database_folder.file_name()?.to_str()?;
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(migrations.parent()?)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|file| file.extension().is_some_and(|extension| extension == "dst"))
        .collect();
    candidates.sort();
    candidates.into_iter().find(|file| {
        std::fs::read_to_string(file).is_ok_and(|text| {
            parser::parse_as_written(&text).0.items.iter().any(
                |item| matches!(item, Item::Database(declared) if declared.name.name == database),
            )
        })
    })
}

/// Whether a source file is code the compiler wrote or keeps built in
/// (`<json>`, `<built-in>`), which no editor can open.
fn is_made_up(name: &str) -> bool {
    name.starts_with('<')
}

fn diagnostic_json(diagnostic: &Diagnostic, sources: &SourceMap) -> Value {
    let file = sources.file(diagnostic.span.start);
    let made_up = is_made_up(&file.name);
    let local = |span: Span| {
        Span::new(
            span.start.saturating_sub(file.base),
            span.end.saturating_sub(file.base),
        )
    };
    let mut message = diagnostic.message.clone();
    if made_up {
        // Shown at the top of the file being edited.
        message.push_str(" (in code the compiler wrote)");
    }
    if !diagnostic.label.is_empty() {
        message.push_str(&format!(" ({})", diagnostic.label));
    }
    for help in &diagnostic.help {
        message.push_str(&format!("\nhelp: {help}"));
    }
    let related: Vec<Value> = diagnostic
        .related()
        .iter()
        .filter(|(span, _)| !is_made_up(&sources.file(span.start).name))
        .map(|(span, label)| {
            let related_file = sources.file(span.start);
            let local = Span::new(span.start - related_file.base, span.end - related_file.base);
            json!({
                "location": {
                    "uri": path_to_uri(Path::new(&related_file.name)),
                    "range": range_json(&related_file.text, local),
                },
                "message": label,
            })
        })
        .collect();
    let range = if made_up {
        range_json("", Span::new(0, 0))
    } else {
        range_json(&file.text, local(diagnostic.span))
    };
    json!({
        "range": range,
        "severity": 1,
        "source": "destrier",
        "message": message,
        "relatedInformation": related,
    })
}

fn symbol(
    text: &str,
    name: &str,
    kind: u32,
    span: Span,
    name_span: Span,
    children: Vec<Value>,
) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "range": range_json(text, span),
        "selectionRange": range_json(text, name_span),
        "children": children,
    })
}

fn class_children(text: &str, class: &Class) -> Vec<Value> {
    let mut children: Vec<(usize, Value)> = class
        .fields
        .iter()
        .map(|field| {
            let span = field.name.span.to(field.type_expression.span);
            (
                span.start,
                symbol(text, &field.name.name, 8, span, field.name.span, Vec::new()),
            )
        })
        .chain(class.methods.iter().map(|method| {
            (
                method.span.start,
                symbol(
                    text,
                    &method.name.name,
                    6,
                    method.span,
                    method.name.span,
                    Vec::new(),
                ),
            )
        }))
        .collect();
    children.sort_by_key(|(start, _)| *start);
    children.into_iter().map(|(_, child)| child).collect()
}

/// A table with its columns, a view or a trigger.
fn database_member_symbol(text: &str, member: &DatabaseMember) -> Value {
    match member {
        DatabaseMember::Table(table) => table_symbol(text, table),
        DatabaseMember::Listed(name) => {
            symbol(text, &name.name, 5, name.span, name.span, Vec::new())
        }
        DatabaseMember::View(view) => symbol(
            text,
            &view.name.name,
            5,
            view.span,
            view.name.span,
            Vec::new(),
        ),
        DatabaseMember::Trigger(trigger) => symbol(
            text,
            &trigger.name.name,
            24,
            trigger.span,
            trigger.name.span,
            Vec::new(),
        ),
        DatabaseMember::Key(key) => {
            symbol(text, &key.name.name, 8, key.span, key.name.span, Vec::new())
        }
    }
}

fn table_symbol(text: &str, table: &Table) -> Value {
    let columns = table
        .columns
        .iter()
        .map(|column| {
            symbol(
                text,
                &column.field.name.name,
                8,
                column_span(column),
                column.field.name.span,
                Vec::new(),
            )
        })
        .collect();
    symbol(
        text,
        &table.name.name,
        5,
        table.span,
        table.name.span,
        columns,
    )
}

/// A byte offset as an LSP position: a zero-based line and a column in
/// UTF-16 code units.
fn position_json(text: &str, offset: usize) -> Value {
    let offset = offset.min(text.len());
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let character: usize = text[line_start..offset].chars().map(char::len_utf16).sum();
    json!({ "line": line, "character": character })
}

fn range_json(text: &str, span: Span) -> Value {
    json!({ "start": position_json(text, span.start), "end": position_json(text, span.end) })
}

/// An LSP position as a byte offset.
pub fn offset_of(text: &str, (line, character): (usize, usize)) -> usize {
    let mut offset = 0;
    for _ in 0..line {
        match text[offset..].find('\n') {
            Some(index) => offset += index + 1,
            None => return text.len(),
        }
    }
    let mut units = 0;
    for (index, value) in text[offset..].char_indices() {
        if units >= character || value == '\n' {
            return offset + index;
        }
        units += value.len_utf16();
    }
    text.len()
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `file:///home/max/a%20b.dst` -> `/home/max/a b.dst`
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(value) = u8::from_str_radix(&rest[index + 1..index + 3], 16)
        {
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    let path = String::from_utf8(decoded).ok()?;
    // `file:///C:/...` on Windows.
    let path = match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => path[1..].to_string(),
        _ => path,
    };
    Some(PathBuf::from(path))
}

/// `/home/max/a b.dst` -> `file:///home/max/a%20b.dst`
pub fn path_to_uri(path: &Path) -> String {
    let path = canonical(path);
    let text = path.to_string_lossy().replace('\\', "/");
    let mut uri = String::from("file://");
    if !text.starts_with('/') {
        uri.push('/');
    }
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                uri.push(byte as char)
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

/// Lets tests build requests without the transport.
pub fn request(id: i32, method: &str, params: Value) -> Request {
    Request::new(RequestId::from(id), method.to_string(), params)
}
