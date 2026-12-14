//! `mur lsp`: the Murmur language server.
//!
//! It speaks the Language Server Protocol over standard input and output,
//! so any editor with LSP support can use it. It offers:
//!
//! - errors as you type, in the file being edited and in the files it
//!   imports;
//! - formatting (`mur format`);
//! - the type of a binding or expression on hover;
//! - go to definition, for declarations (across files), local bindings and
//!   parameters, and the fields and methods of a class;
//! - an outline of each file's declarations.
//!
//! Every change re-reads and re-checks the edited file with its imports,
//! using the text of open files instead of what is on disk. Module paths
//! are found from the workspace folder when the file is inside it, from
//! the file's own folder otherwise.

use crate::checker::{self, Checked};
use crate::diagnostic::Diagnostic;
use crate::format;
use crate::modules;
use crate::parser;
use crate::source::{SourceMap, Span};
use crate::syntax::*;
use crate::types::Type;
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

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
            documents: HashMap::new(),
            root,
            published: HashMap::new(),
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
    fn analyze(&self, uri: &str) -> Option<Analysis> {
        let path = uri_to_path(uri)?;
        let text = self.text(uri)?;
        let root = match &self.root {
            Some(root) if path.starts_with(root) => root.clone(),
            _ => path.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        // Open documents win over the files on disk.
        let open: HashMap<PathBuf, String> = self
            .documents
            .iter()
            .filter_map(|(uri, text)| Some((canonical(&uri_to_path(uri)?), text.clone())))
            .collect();
        let read = |file: &Path| match open.get(&canonical(file)) {
            Some(text) => Ok(text.clone()),
            None => std::fs::read_to_string(file),
        };
        let shown = path.display().to_string();
        // A bug in the compiler must not take the editor's server down.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match modules::load_with(&shown, text, &root, &read) {
                Err((diagnostics, sources)) => Analysis {
                    sources,
                    diagnostics,
                    checked: None,
                },
                Ok(loaded) => {
                    let (checked, diagnostics) = checker::check_program(&loaded.program);
                    Analysis {
                        sources: loaded.sources,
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
        let Some(analysis) = self.analyze(uri) else {
            return Vec::new();
        };
        let mut by_file: HashMap<String, Vec<Value>> = HashMap::new();
        by_file.insert(uri.to_string(), Vec::new());
        for diagnostic in &analysis.diagnostics {
            let file = analysis.sources.file(diagnostic.span.start);
            let file_uri = if file.base == 0 {
                uri.to_string()
            } else {
                path_to_uri(Path::new(&file.name))
            };
            by_file
                .entry(file_uri)
                .or_default()
                .push(diagnostic_json(diagnostic, &analysis.sources));
        }
        let mut notifications = Vec::new();
        let previous = self.published.remove(uri).unwrap_or_default();
        let mut now = HashSet::new();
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

    fn hover(&self, uri: &str, position: (usize, usize)) -> Value {
        let Some(analysis) = self.analyze(uri) else {
            return Value::Null;
        };
        let Some((program, checked)) = &analysis.checked else {
            return Value::Null;
        };
        let entry = analysis.sources.entry();
        let offset = offset_of(&entry.text, position);
        let index = Index::build(program);
        let shown = |label: String, span: Span| {
            json!({
                "contents": { "kind": "markdown", "value": format!("```murmur\n{label}\n```") },
                "range": range_json(&entry.text, span),
            })
        };
        // A declaration's name: its signature as written.
        for (_, span, declaration) in &index.declarations {
            if span.start <= offset && offset <= span.end && span.end <= entry.text.len() {
                return shown(signature_text(&entry.text, *declaration), *span);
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
            .filter(|(span, _)| {
                span.start <= offset && offset <= span.end && span.end <= entry.text.len()
            })
            .min_by_key(|(span, _)| span.end - span.start);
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
        let Some(analysis) = self.analyze(uri) else {
            return Value::Null;
        };
        let Some((program, checked)) = &analysis.checked else {
            return Value::Null;
        };
        let entry = analysis.sources.entry();
        let offset = offset_of(&entry.text, position);
        let index = Index::build(program);
        let Some(target) = index.definition(offset, checked) else {
            return Value::Null;
        };
        let file = analysis.sources.file(target.start);
        let file_uri = if file.base == 0 {
            uri.to_string()
        } else {
            path_to_uri(Path::new(&file.name))
        };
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
            let item = &program.items[index];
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
                Item::Database(database) => {
                    let children = database
                        .members
                        .iter()
                        .filter_map(|member| match member {
                            DatabaseMember::Table(table) => Some(symbol(
                                &text,
                                &table.name.name,
                                5,
                                table.span,
                                table.name.span,
                                Vec::new(),
                            )),
                            _ => None,
                        })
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
                Item::Statement(_) | Item::Import(_) | Item::Migration(_) => {}
            }
        }
        Value::Array(symbols)
    }
}

/// What checking a document found.
struct Analysis {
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
}

impl<'p> Index<'p> {
    fn build(program: &'p Program) -> Self {
        let mut index = Index::default();
        for item in &program.items {
            match item {
                Item::Function(function) => {
                    index.declarations.push((
                        function.name.name.clone(),
                        function.name.span,
                        function.span,
                    ));
                    index.function(function, function.span);
                }
                Item::Class(class) => {
                    index
                        .declarations
                        .push((class.name.name.clone(), class.name.span, class.span));
                    index.classes.insert(class.name.name.clone(), class);
                    for field in &class.fields {
                        index.type_expression(&field.type_expression);
                        if let Some(default) = &field.default {
                            index.expression(default, class.span);
                        }
                    }
                    for method in &class.methods {
                        index.function(method, method.span);
                    }
                }
                Item::Enum(enumeration) => {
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
                        if let DatabaseMember::Table(table) = member {
                            index.declarations.push((
                                table.name.name.clone(),
                                table.name.span,
                                table.span,
                            ));
                            for column in &table.columns {
                                index.type_expression(&column.field.type_expression);
                                if let Some(default) = &column.field.default {
                                    index.expression(default, table.span);
                                }
                            }
                        }
                    }
                }
                Item::Import(_) | Item::Migration(_) => {}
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
            TypeKind::Unit => {}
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
            PatternKind::Destructure { class, fields, .. } => {
                self.type_names.push((class.span, class.name.clone()));
                for field in fields {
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
                for argument in arguments {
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
            ExpressionKind::PassUp(inner) | ExpressionKind::Fail(inner) => {
                self.expression(inner, scope)
            }
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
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
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value, scope);
                }
            }
        }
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
        // A plain name: the nearest earlier local of that name in the same
        // declaration, else a top-level declaration.
        if let Some((span, name)) = self.names.iter().find(|(span, _)| within(span)) {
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
            return self.declaration(name);
        }
        // A field or method: look in the class of the object.
        if let Some((_, field, object)) = self.fields.iter().find(|(span, _, _)| within(span)) {
            let ty = checked.expression_types.get(object)?;
            let class = match ty {
                Type::Class(id) => {
                    let info = &checked.types.classes[*id];
                    match &info.instance_of {
                        Some((template, _)) => checked.types.classes[*template].name.clone(),
                        None => info.name.clone(),
                    }
                }
                _ => return None,
            };
            let class = self.classes.get(&class)?;
            if let Some(found) = class
                .fields
                .iter()
                .find(|candidate| &candidate.name.name == field)
            {
                return Some(found.name.span);
            }
            return class
                .methods
                .iter()
                .find(|method| &method.name.name == field)
                .map(|method| method.name.span);
        }
        // A type name in an annotation or a pattern.
        if let Some((_, name)) = self.type_names.iter().find(|(span, _)| within(span)) {
            return self.declaration(name);
        }
        None
    }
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

fn diagnostic_json(diagnostic: &Diagnostic, sources: &SourceMap) -> Value {
    let file = sources.file(diagnostic.span.start);
    let local = |span: Span| {
        Span::new(
            span.start.saturating_sub(file.base),
            span.end.saturating_sub(file.base),
        )
    };
    let mut message = diagnostic.message.clone();
    if !diagnostic.label.is_empty() {
        message.push_str(&format!(" ({})", diagnostic.label));
    }
    for help in &diagnostic.help {
        message.push_str(&format!("\nhelp: {help}"));
    }
    let related: Vec<Value> = diagnostic
        .related
        .iter()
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
    json!({
        "range": range_json(&file.text, local(diagnostic.span)),
        "severity": 1,
        "source": "murmur",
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

/// `file:///home/max/a%20b.mur` -> `/home/max/a b.mur`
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

/// `/home/max/a b.mur` -> `file:///home/max/a%20b.mur`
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
