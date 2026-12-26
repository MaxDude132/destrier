//! The code of apps: `app = Server(...)` with the routes, middleware and
//! websockets attached to it, as plain Destrier.
//!
//! For each route this writes a function that reads the handler's
//! parameters from the request, answers 422 with every problem found, calls
//! the handler (in an `atomic` block unless the route says `atomic = false`)
//! and turns what it gives into a response. Each app becomes a function
//! giving a `server.App` with its routes, and every use of the app's name
//! calls it. Generated code names the program's declarations through
//! placeholders (`Name3`), renamed to their full names after parsing.

use super::annotations::{Background, Collected, Middleware, Route, Socket};
use super::openapi;
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::tree::type_text;
use std::fmt::Write;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<server>";

/// What a parameter of a handler or dependency reads.
#[derive(Clone, Debug)]
pub enum Source {
    /// A `{name}` part of the path, a query parameter, a header or a
    /// cookie, of a basic type (`kind`), maybe optional or a list (query).
    Value {
        location: &'static str,
        kind: &'static str,
        optional: bool,
        list: bool,
    },
    /// The JSON body, read into this type.
    Body,
    /// The request itself (`http.Request`).
    Request,
    /// `depends(function)`.
    Dependency(String),
    /// `Form<T>`: the body, as an HTML form, read into this class. Its
    /// fields' kinds, for the reading: `name:number,tags:strings,...`.
    Form(String),
    /// `Form<T> ! FormProblems`: the same, a form that does not fit being
    /// the handler's to answer.
    FormOutcome(String),
    /// `SignedIn<T>`: who the session says is signed in.
    SignedIn { optional: bool },
    /// `Bearer`: the token of an `authorization: Bearer ...` header.
    Bearer { optional: bool },
    /// `server.Basic`: the user name and password of HTTP basic auth.
    Basic { optional: bool },
    /// `server.Language`: the language the `languages(...)` middleware
    /// picked for the request.
    Language,
    /// `server.Translation`: that language's catalog.
    Translation,
    /// `oauth.OAuthUser`: who signed in with a provider, as the `oauth(...)`
    /// middleware found on its callback path.
    OAuthUser,
}

/// A parameter as the generated code sees it.
#[derive(Clone, Debug)]
pub struct Input {
    pub name: String,
    /// Its type, markers removed.
    pub type_expression: TypeExpression,
    pub source: Source,
    pub default: Option<Expression>,
}

/// A route of a server, with its routers' prefixes applied.
#[derive(Clone, Debug)]
pub struct Placed {
    pub route: Route,
    pub path: String,
    pub inputs: Vec<Input>,
    pub status: i64,
    pub atomic: bool,
    pub media_type: Option<String>,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    /// What the route's dependencies read from the request, and what they
    /// may fail with, for the API docs: a dependency's header is the
    /// route's too.
    pub dependency_inputs: Vec<Input>,
    pub dependency_errors: Vec<TypeExpression>,
    /// Shown in the API docs (`docs = false` leaves it out).
    pub docs: bool,
    /// How often it may be asked (`limit = Limit(...)`), a value of any
    /// expression.
    pub limit: Option<Expression>,
}

/// The routes, middleware and sockets of one server.
#[derive(Default)]
pub struct Gathered {
    pub routes: Vec<Placed>,
    pub middleware: Vec<Middleware>,
    pub sockets: Vec<(String, Socket)>,
    pub jobs: Vec<Background>,
    pub schedules: Vec<Background>,
}

pub fn generate(
    program: &mut Program,
    sources: &mut SourceMap,
    collected: Collected,
) -> Vec<Diagnostic> {
    let apps: Vec<App> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) => Some(app.clone()),
            _ => None,
        })
        .collect();
    if apps.is_empty() {
        let mut diagnostics = Vec::new();
        for route in &collected.routes {
            diagnostics.push(Diagnostic::error(
                "no app to attach this route to",
                route.span,
            ));
        }
        return diagnostics;
    }
    let mut generator = Generator {
        program_functions: HashMap::default(),
        classes: HashMap::default(),
        types: HashMap::default(),
        enum_methods: HashSet::default(),
        source: String::new(),
        names: HashMap::default(),
        count: 0,
        dependencies: HashMap::default(),
        validators: HashMap::default(),
        diagnostics: Vec::new(),
        settings: Vec::new(),
        defaults: Vec::new(),
        documents: Vec::new(),
        classes_written: Vec::new(),
        job_databases: HashMap::default(),
    };
    let mut table_problems = Vec::new();
    generator.job_databases = add_job_tables(program, &apps, &mut table_problems);
    if !table_problems.is_empty() {
        return table_problems;
    }
    for item in &program.items {
        match item {
            Item::Function(function) => {
                generator
                    .program_functions
                    .insert(function.name.name.clone(), function.clone());
                if let Some((owner, _)) = function.name.name.rsplit_once('.') {
                    generator.enum_methods.insert((
                        owner.to_string(),
                        short_name(&function.name.name).to_string(),
                    ));
                }
            }
            Item::Class(class) => {
                generator
                    .classes
                    .insert(class.name.name.clone(), class.clone());
            }
            Item::TypeDeclaration(declaration) => {
                generator
                    .types
                    .insert(declaration.name.name.clone(), declaration.value.clone());
            }
            _ => {}
        }
    }

    // Each app's routes, routers included.
    let by_name: HashMap<String, App> = apps
        .iter()
        .map(|app| (app.name.name.clone(), app.clone()))
        .collect();
    let mut app_functions: HashMap<String, String> = HashMap::default();
    let mut included: HashSet<String> = HashSet::default();
    for app in &apps {
        for router in generator.routers_of(app) {
            included.insert(router);
        }
    }
    for app in apps.iter().filter(|app| app.kind == AppKind::Server) {
        let mut gathered = Gathered::default();
        generator.gather(
            app,
            "",
            &by_name,
            &collected,
            &mut gathered,
            &mut Vec::new(),
        );
        let function = generator.app(app, gathered);
        app_functions.insert(app.name.name.clone(), function);
    }
    for app in apps.iter().filter(|app| app.kind == AppKind::Router) {
        if !included.contains(&app.name.name) {
            generator.diagnostics.push(
                Diagnostic::error(
                    format!("the router `{}` is in no server", app.name.name),
                    app.name.span,
                )
                .with_label("its routes are never served")
                .with_help("add it to a server: `Server(routers = [...])`"),
            );
        }
    }
    let mut diagnostics = std::mem::take(&mut generator.diagnostics);
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    program.openapi = std::mem::take(&mut generator.documents);

    // The program: markers and dependencies taken out of parameters, uses
    // of apps replaced, app declarations removed.
    let routers: HashSet<String> = apps
        .iter()
        .filter(|app| app.kind == AppKind::Router)
        .map(|app| app.name.name.clone())
        .collect();
    let mut rewriter = Rewriter {
        apps: app_functions.clone(),
        routers,
        diagnostics: Vec::new(),
    };
    program.items.retain(|item| !matches!(item, Item::App(_)));
    for item in &mut program.items {
        // A library module's own `app` (a parameter of `ui`) is never the
        // program's.
        let library = match item {
            Item::Function(function) => crate::modules::is_library_name(&function.name.name),
            Item::Class(class) => crate::modules::is_library_name(&class.name.name),
            _ => false,
        };
        if !library {
            super::visit::walk_item(&mut rewriter, item);
        }
    }
    diagnostics.append(&mut rewriter.diagnostics);
    let mut job_calls = JobCalls {
        jobs: collected.jobs.iter().map(|job| job.name.clone()).collect(),
        hidden: Vec::new(),
        diagnostics: Vec::new(),
    };
    for item in &mut program.items {
        super::visit::walk_item(&mut job_calls, item);
    }
    diagnostics.append(&mut job_calls.diagnostics);
    strip_markers(program);

    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_generated_at(&generator.source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, generator.source.clone()).at(base));
    if !errors.is_empty() {
        diagnostics.extend(errors);
        return diagnostics;
    }
    crate::modules::rename_items(
        &mut generated.items,
        generator.names.clone(),
        HashMap::default(),
    );
    program.items.extend(generated.items);
    // The functions written as syntax: settings and default values.
    for function in generator
        .settings
        .drain(..)
        .chain(generator.defaults.drain(..))
    {
        program.items.push(Item::Function(function));
    }
    program.items.append(&mut generator.classes_written);
    crate::enums::resolve(program);
    diagnostics
}

fn short_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Whether a type is one of the server module's markers (`Header<T>`...),
/// and which.
/// `Header<String>?` is read as `Header<String?>`.
/// The class a form is read into: the type of a `Form<T>` parameter, or
/// what the type of a `Form<T> ! FormProblems` one succeeds with.
pub fn form_class(type_expression: &TypeExpression) -> &TypeExpression {
    match &type_expression.kind {
        TypeKind::Fallible { success, .. } => success,
        _ => type_expression,
    }
}

/// `Form<T> ! FormProblems`, as `marker` gives `Form<T>`.
fn form_outcome(type_expression: &TypeExpression) -> Option<(&'static str, TypeExpression)> {
    let TypeKind::Fallible { success, error } = &type_expression.kind else {
        return None;
    };
    let ("form", inner) = marker(success)? else {
        return None;
    };
    if type_text(error) != "server.FormProblems" {
        return None;
    }
    Some((
        "form",
        TypeExpression {
            kind: TypeKind::Fallible {
                success: Box::new(inner),
                error: error.clone(),
            },
            span: type_expression.span,
        },
    ))
}

fn marker(type_expression: &TypeExpression) -> Option<(&'static str, TypeExpression)> {
    if let TypeKind::Optional(inner) = &type_expression.kind {
        let (location, value) = marker(inner)?;
        return Some((
            location,
            TypeExpression {
                kind: TypeKind::Optional(Box::new(value)),
                span: type_expression.span,
            },
        ));
    }
    if let TypeKind::Named { name, arguments } = &type_expression.kind
        && arguments.len() == 1
    {
        let location = match name.name.as_str() {
            "server.Header" => "header",
            "server.Cookie" => "cookie",
            "server.Query" => "query",
            "server.Form" => "form",
            "server.SignedIn" => "signed_in",
            _ => return None,
        };
        return Some((location, arguments[0].clone()));
    }
    // `Translation` is an `i18n.Catalog` inside the handler.
    if let TypeKind::Named { name, arguments } = &type_expression.kind
        && arguments.is_empty()
        && name.name == "server.Translation"
    {
        return Some((
            "translation",
            TypeExpression {
                kind: TypeKind::Named {
                    name: Identifier {
                        name: "i18n.Catalog".to_string(),
                        span: name.span,
                    },
                    arguments: Vec::new(),
                },
                span: type_expression.span,
            },
        ));
    }
    // `Bearer` and `Language` are a `String` inside the handler.
    if let TypeKind::Named { name, arguments } = &type_expression.kind
        && arguments.is_empty()
        && (name.name == "server.Bearer" || name.name == "server.Language")
    {
        return Some((
            if name.name == "server.Bearer" {
                "bearer"
            } else {
                "language"
            },
            TypeExpression {
                kind: TypeKind::Named {
                    name: Identifier {
                        name: "String".to_string(),
                        span: name.span,
                    },
                    arguments: Vec::new(),
                },
                span: type_expression.span,
            },
        ));
    }
    None
}

/// `depends(function)`: the function's name.
fn dependency(default: &Expression) -> Option<String> {
    if let ExpressionKind::Call { callee, arguments } = &default.kind
        && matches!(&callee.kind, ExpressionKind::Name(name) if name == "server.depends")
        && arguments.len() == 1
        && let ExpressionKind::Name(function) = &arguments[0].value.kind
    {
        return Some(function.clone());
    }
    None
}

/// Takes markers and `depends(...)` defaults out of every function's
/// parameters: inside, a `token: Header<String>` is a `String`, and a
/// dependency's value is always passed.
fn strip_markers(program: &mut Program) {
    struct Strip;
    impl super::visit::Visitor for Strip {
        fn parameters(&mut self, parameters: &mut Vec<Parameter>) {
            for parameter in parameters.iter_mut() {
                if let Parameter::Named {
                    type_expression,
                    default,
                    ..
                } = parameter
                {
                    if let Some((_, inner)) =
                        form_outcome(type_expression).or(marker(type_expression))
                    {
                        *type_expression = inner;
                    }
                    if default
                        .as_ref()
                        .is_some_and(|default| dependency(default).is_some())
                    {
                        *default = None;
                    }
                }
            }
            super::visit::walk_parameters(self, parameters);
        }
    }
    for item in &mut program.items {
        super::visit::walk_item(&mut Strip, item);
    }
}

/// Replaces each use of an app's name with a call of its function, and
/// `app.publish(topic, text)` with the module's `publish`.
struct Rewriter {
    apps: HashMap<String, String>,
    routers: HashSet<String>,
    diagnostics: Vec<Diagnostic>,
}

impl super::visit::Visitor for Rewriter {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Call { callee, arguments } = &mut expression.kind
            && let ExpressionKind::Field { object, field } = &callee.kind
            && field.name == "publish"
            && matches!(&object.kind, ExpressionKind::Name(name) if self.apps.contains_key(name))
        {
            callee.kind = ExpressionKind::Name("server.publish".to_string());
            super::visit::walk_arguments(self, arguments);
            return;
        }
        if let ExpressionKind::Name(name) = &expression.kind {
            if let Some(function) = self.apps.get(name) {
                expression.kind = ExpressionKind::Call {
                    callee: Box::new(Expression {
                        kind: ExpressionKind::Name(function.clone()),
                        span: expression.span,
                    }),
                    arguments: Vec::new(),
                };
                return;
            }
            if self.routers.contains(name) {
                self.diagnostics.push(
                    Diagnostic::error(format!("the router `{name}` is not a value"), expression.span)
                        .with_label("used here")
                        .with_help("a router only gathers routes: add it to a server with `Server(routers = [...])` and use the server"),
                );
            }
        }
        super::visit::walk_expression(self, expression);
    }
}

struct Generator {
    program_functions: HashMap<String, Function>,
    classes: HashMap<String, Class>,
    /// Named types (`type ApiError = { ... }`), by name.
    types: HashMap<String, TypeExpression>,
    /// (enum, method) for the methods of enums, which are items of their own.
    enum_methods: HashSet<(String, String)>,
    source: String,
    /// Placeholder -> full name.
    names: HashMap<String, String>,
    count: usize,
    /// Dependency function -> its generated reader.
    dependencies: HashMap<String, String>,
    /// Class -> the function calling its `validate`.
    validators: HashMap<String, String>,
    diagnostics: Vec<Diagnostic>,
    /// `app#settings` functions, written as syntax.
    settings: Vec<Function>,
    /// Default values of parameters, as functions written as syntax.
    defaults: Vec<Function>,
    /// Each server's OpenAPI document, by the server's name.
    documents: Vec<(String, String)>,
    /// Classes written as syntax: the arguments of jobs.
    classes_written: Vec<Item>,
    /// The database each server keeps its jobs in, when not its memory.
    job_databases: HashMap<String, String>,
}

impl Generator {
    fn error(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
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

    fn fresh(&mut self, kind: &str) -> String {
        self.count += 1;
        let full = format!("{kind}#{}", self.count);
        self.name(&full)
    }

    fn server(&mut self, name: &str) -> String {
        self.name(&format!("server.{name}"))
    }

    /// A type as Destrier text, for generated code.
    fn type_text(&self, type_expression: &TypeExpression) -> String {
        type_text(type_expression)
    }

    fn has_method(&self, class: &str, method: &str) -> bool {
        self.classes.get(class).is_some_and(|class| {
            class
                .methods
                .iter()
                .any(|function| function.name.name == method)
        }) || self
            .enum_methods
            .contains(&(class.to_string(), method.to_string()))
    }

    /// Whether every value of a type has `method`: a class that declares
    /// it, or a shape (written in place or named by `type`) that requires it.
    fn type_has_method(&self, ty: &TypeExpression, method: &str, depth: usize) -> bool {
        match &ty.kind {
            TypeKind::Shape(members) => members.iter().any(|member| {
                matches!(member, ShapeMember::Method(signature) if signature.name.name == method)
            }),
            TypeKind::Intersection(left, right) => {
                self.type_has_method(left, method, depth)
                    || self.type_has_method(right, method, depth)
            }
            TypeKind::Named { name, .. } => match self.types.get(&name.name) {
                Some(value) if depth < 16 => self.type_has_method(value, method, depth + 1),
                _ => self.has_method(&name.name, method),
            },
            _ => self.has_method(&type_text(ty), method),
        }
    }

    fn routers_of(&mut self, app: &App) -> Vec<String> {
        let mut names = Vec::new();
        for argument in &app.arguments {
            if argument
                .name
                .as_ref()
                .is_some_and(|name| name.name == "routers")
                && let ExpressionKind::List(items) = &argument.value.kind
            {
                for item in items {
                    if let ExpressionKind::Name(name) = &item.kind {
                        names.push(name.clone());
                    }
                }
            }
        }
        names
    }

    /// A literal string argument of an app or annotation, by name.
    fn literal_argument(&mut self, arguments: &[Argument], name: &str) -> Option<(String, Span)> {
        let argument = arguments.iter().find(|argument| {
            argument
                .name
                .as_ref()
                .is_some_and(|given| given.name == name)
        })?;
        match string_literal(&argument.value) {
            Some(text) => Some((text, argument.value.span)),
            None => {
                self.error(
                    Diagnostic::error(
                        format!("`{name}` must be written as a string"),
                        argument.value.span,
                    )
                    .with_label("not a literal")
                    .with_help("the compiler reads it to place the routes"),
                );
                None
            }
        }
    }

    /// Every route under `app` (a server or a router), with `prefix`.
    fn gather(
        &mut self,
        app: &App,
        prefix: &str,
        apps: &HashMap<String, App>,
        collected: &Collected,
        gathered: &mut Gathered,
        trail: &mut Vec<String>,
    ) {
        if trail.contains(&app.name.name) {
            self.error(
                Diagnostic::error(
                    format!("`{}` includes itself", app.name.name),
                    app.name.span,
                )
                .with_label("a router cycle"),
            );
            return;
        }
        trail.push(app.name.name.clone());
        let own_prefix = match app.kind {
            AppKind::Router => self
                .literal_argument(&app.arguments, "prefix")
                .map(|(text, _)| text)
                .unwrap_or_default(),
            AppKind::Server | AppKind::Page | AppKind::Admin => String::new(),
        };
        let prefix = join_paths(prefix, &own_prefix);
        let router_tags: Vec<String> = app
            .arguments
            .iter()
            .find(|argument| {
                argument
                    .name
                    .as_ref()
                    .is_some_and(|name| name.name == "tags")
            })
            .map(|argument| string_list(&argument.value))
            .unwrap_or_default();
        for route in collected
            .routes
            .iter()
            .filter(|route| route.app == app.name.name)
        {
            if let Some(mut placed) = self.place(route, &prefix) {
                for tag in &router_tags {
                    if !placed.tags.contains(tag) {
                        placed.tags.push(tag.clone());
                    }
                }
                gathered.routes.push(placed);
            }
        }
        for middleware in collected
            .middleware
            .iter()
            .filter(|layer| layer.app == app.name.name)
        {
            if app.kind == AppKind::Router {
                self.error(
                    Diagnostic::error(
                        "middleware goes on the server, not on a router",
                        middleware.span,
                    )
                    .with_label("on a router")
                    .with_help("it runs around every request: attach it with `@app.middleware`"),
                );
            } else {
                gathered.middleware.push(middleware.clone());
            }
        }
        for socket in collected
            .sockets
            .iter()
            .filter(|socket| socket.app == app.name.name)
        {
            let path = match socket
                .arguments
                .first()
                .and_then(|argument| path_literal(&argument.value))
            {
                Some(path) => path,
                None => {
                    self.error(
                        Diagnostic::error(
                            "a websocket's path must be written as a string",
                            socket.span,
                        )
                        .with_label("no literal path"),
                    );
                    continue;
                }
            };
            gathered
                .sockets
                .push((join_paths(&prefix, &path), socket.clone()));
        }
        for job in collected.jobs.iter().filter(|job| job.app == app.name.name) {
            gathered.jobs.push(job.clone());
        }
        for scheduled in collected
            .schedules
            .iter()
            .filter(|scheduled| scheduled.app == app.name.name)
        {
            gathered.schedules.push(scheduled.clone());
        }
        for router in self.routers_of(app) {
            match apps.get(&router) {
                Some(found) if found.kind == AppKind::Router => {
                    let found = found.clone();
                    self.gather(&found, &prefix, apps, collected, gathered, trail);
                }
                _ => self.error(
                    Diagnostic::error(format!("`{router}` is not a router"), app.span)
                        .with_label("in `routers`")
                        .with_help("declare it with `name = Router(prefix = \"/...\")`"),
                ),
            }
        }
        trail.pop();
    }

    /// A route with its full path, options and parameters worked out.
    fn place(&mut self, route: &Route, prefix: &str) -> Option<Placed> {
        let Some(first) = route
            .arguments
            .first()
            .filter(|argument| argument.name.is_none())
        else {
            self.error(
                Diagnostic::error("a route needs its path first", route.span)
                    .with_label("no path")
                    .with_help("write `@app.get(\"/users/{id}\")`"),
            );
            return None;
        };
        let Some(own_path) = path_literal(&first.value) else {
            self.error(
                Diagnostic::error(
                    "a route's path must be written as a string",
                    first.value.span,
                )
                .with_label("not a literal")
                .with_help("parts in braces name parameters: `\"/users/{id}\"`"),
            );
            return None;
        };
        let path = join_paths(prefix, &own_path);
        let mut status = if route.method == "POST" { 201 } else { 200 };
        let mut atomic = true;
        let mut media_type = None;
        let mut summary = None;
        let mut tags = Vec::new();
        let mut docs = true;
        let mut limit = None;
        for argument in route.arguments.iter().skip(1) {
            let Some(name) = &argument.name else {
                self.error(
                    Diagnostic::error("a route's options are named", argument.value.span)
                        .with_label("not named")
                        .with_help("write `status = 201`, `atomic = false`, `media_type = \"...\"`, `summary = \"...\"` or `tags = [...]`"),
                );
                continue;
            };
            match (name.name.as_str(), &argument.value.kind) {
                ("status", ExpressionKind::Integer(value)) => status = *value,
                ("atomic", ExpressionKind::Bool(value)) => atomic = *value,
                ("media_type", _) if string_literal(&argument.value).is_some() => {
                    media_type = string_literal(&argument.value)
                }
                ("summary", _) if string_literal(&argument.value).is_some() => {
                    summary = string_literal(&argument.value)
                }
                ("tags", ExpressionKind::List(_)) => tags = string_list(&argument.value),
                ("docs", ExpressionKind::Bool(value)) => docs = *value,
                ("limit", _) => limit = Some(argument.value.clone()),
                (other, _) => self.error(
                    Diagnostic::error(format!("`{other}` is not an option of a route, written as a literal"), argument.value.span)
                        .with_label("not understood")
                        .with_help("a route takes `status = 201`, `atomic = false`, `media_type = \"text/csv\"`, `summary = \"...\"`, `tags = [\"...\"]`, `docs = false` and `limit = Limit(...)`"),
                ),
            }
        }
        let path_names: Vec<String> = path
            .split('/')
            .filter_map(|part| {
                part.strip_prefix('{')
                    .and_then(|part| part.strip_suffix('}'))
            })
            .map(str::to_string)
            .collect();
        let inputs = self.inputs(&route.parameters, &path_names, route.span)?;
        for name in &path_names {
            if !inputs.iter().any(|input| &input.name == name) {
                self.error(
                    Diagnostic::error(
                        format!("the path names `{name}`, which is not a parameter"),
                        first.value.span,
                    )
                    .with_label("unused")
                    .with_help(format!("add a parameter `{name}` to the handler")),
                );
            }
        }
        let (dependency_inputs, dependency_errors) = self.dependency_reads(&inputs, &path_names);
        Some(Placed {
            route: route.clone(),
            path,
            inputs,
            status,
            atomic,
            media_type,
            summary,
            tags,
            dependency_inputs,
            dependency_errors,
            docs,
            limit,
        })
    }

    /// What the dependencies among `inputs` read and fail with, theirs
    /// included, each once. Problems with them are reported where their
    /// readers are written, not here.
    fn dependency_reads(
        &mut self,
        inputs: &[Input],
        path_names: &[String],
    ) -> (Vec<Input>, Vec<TypeExpression>) {
        let reported = self.diagnostics.len();
        let mut reads: Vec<Input> = Vec::new();
        let mut errors: Vec<TypeExpression> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut waiting: Vec<String> = inputs
            .iter()
            .filter_map(|input| match &input.source {
                Source::Dependency(function) => Some(function.clone()),
                _ => None,
            })
            .collect();
        while let Some(function) = waiting.pop() {
            if seen.contains(&function) {
                continue;
            }
            seen.push(function.clone());
            let Some(declaration) = self.program_functions.get(&function).cloned() else {
                continue;
            };
            if let (_, Some(error)) = split_fallible(declaration.return_type.as_ref())
                && !errors
                    .iter()
                    .any(|known| type_text(known) == type_text(&error))
            {
                errors.push(error);
            }
            let own = self
                .inputs(&declaration.parameters, path_names, declaration.span)
                .unwrap_or_default();
            for input in own {
                match &input.source {
                    Source::Dependency(inner) => waiting.push(inner.clone()),
                    Source::Value { .. }
                    | Source::Body
                    | Source::Form(_)
                    | Source::FormOutcome(_)
                    | Source::SignedIn { .. }
                    | Source::Bearer { .. }
                    | Source::Basic { .. }
                    | Source::Language
                    | Source::Translation
                    | Source::OAuthUser => {
                        let same = |known: &Input| {
                            known.name == input.name
                                && std::mem::discriminant(&known.source)
                                    == std::mem::discriminant(&input.source)
                        };
                        if !inputs.iter().any(same) && !reads.iter().any(same) {
                            reads.push(input);
                        }
                    }
                    Source::Request => {}
                }
            }
        }
        self.diagnostics.truncate(reported);
        (reads, errors)
    }

    /// What each parameter reads.
    fn inputs(
        &mut self,
        parameters: &[Parameter],
        path_names: &[String],
        span: Span,
    ) -> Option<Vec<Input>> {
        let mut inputs = Vec::new();
        let mut bodies = 0;
        for parameter in parameters {
            let Parameter::Named {
                name,
                type_expression,
                default,
            } = parameter
            else {
                continue;
            };
            let outcome = form_outcome(type_expression);
            let (location, inner) = match outcome.as_ref().or(marker(type_expression).as_ref()) {
                Some((location, inner)) => (Some(*location), inner.clone()),
                None => (None, type_expression.clone()),
            };
            if let Some(function) = default.as_ref().and_then(dependency) {
                inputs.push(Input {
                    name: name.name.clone(),
                    type_expression: inner,
                    source: Source::Dependency(function),
                    default: None,
                });
                continue;
            }
            let basic = basic_kind(&inner);
            let optional = matches!(inner.kind, TypeKind::Optional(_));
            let plain = match &inner.kind {
                TypeKind::Optional(value) => type_text(value),
                _ => type_text(&inner),
            };
            let source = if type_text(&inner) == "http.Request" {
                Source::Request
            } else if location == Some("signed_in") {
                Source::SignedIn { optional }
            } else if location == Some("bearer") {
                Source::Bearer { optional }
            } else if location == Some("language") {
                Source::Language
            } else if location == Some("translation") {
                Source::Translation
            } else if location.is_none() && plain == "server.Basic" {
                Source::Basic { optional }
            } else if location.is_none() && type_text(&inner) == "oauth.OAuthUser" {
                Source::OAuthUser
            } else if location == Some("form") {
                bodies += 1;
                if bodies > 1 {
                    self.error(
                        Diagnostic::error("a handler can read only one body", name.span)
                            .with_label("a second body")
                            .with_help("put both in one class"),
                    );
                    continue;
                }
                match self.form_kinds(form_class(&inner), type_expression.span) {
                    Some(kinds) if outcome.is_some() => Source::FormOutcome(kinds),
                    Some(kinds) => Source::Form(kinds),
                    None => continue,
                }
            } else if path_names.contains(&name.name) {
                match basic {
                    Some((kind, false, false)) => Source::Value {
                        location: "path",
                        kind,
                        optional: false,
                        list: false,
                    },
                    _ => {
                        self.error(
                            Diagnostic::error(format!("the path part `{}` must be an Int, a Float, a String, a Bool or a Uuid", name.name), name.span)
                                .with_label("not a basic type"),
                        );
                        continue;
                    }
                }
            } else if let Some(location) = location {
                match basic {
                    Some((kind, optional, list)) if !list || location == "query" => Source::Value {
                        location,
                        kind,
                        optional,
                        list,
                    },
                    _ => {
                        self.error(
                            Diagnostic::error(format!("a {location} holds an Int, a Float, a String or a Bool, maybe optional"), type_expression.span)
                                .with_label("not a basic type")
                                .with_help("only the query may give a list"),
                        );
                        continue;
                    }
                }
            } else if let Some((kind, optional, list)) = basic {
                Source::Value {
                    location: "query",
                    kind,
                    optional,
                    list,
                }
            } else {
                bodies += 1;
                if bodies > 1 {
                    self.error(
                        Diagnostic::error("a handler can read only one body", name.span)
                            .with_label("a second body")
                            .with_help("put both in one class"),
                    );
                    continue;
                }
                if matches!(inner.kind, TypeKind::Optional(_)) {
                    self.error(
                        Diagnostic::error(
                            "a request body cannot be optional yet",
                            type_expression.span,
                        )
                        .with_label("optional"),
                    );
                    continue;
                }
                Source::Body
            };
            inputs.push(Input {
                name: name.name.clone(),
                type_expression: inner,
                source,
                default: default.clone(),
            });
        }
        let _ = span;
        Some(inputs)
    }

    /// Writes the reading of `inputs` from `context`; gives the arguments to
    /// pass, in order, and the bindings that may hold problems.
    fn read_inputs(&mut self, owner: &str, inputs: &[Input], out: &mut String) -> Vec<String> {
        let mut checked = Vec::new();
        let mut passed = Vec::new();
        // Who is asking comes first: a request that is not signed in gets a
        // 401, whatever else is wrong with it.
        for (index, input) in inputs.iter().enumerate() {
            let binding = format!("parameter{}", index + 1);
            match &input.source {
                Source::SignedIn { optional } => {
                    let parse = self.name("json.parse");
                    let (value_type, reader, check) = match &input.type_expression.kind {
                        TypeKind::Optional(value) if *optional => (
                            self.type_text(value),
                            "signed_in_optional",
                            "signed_in_maybe",
                        ),
                        _ => (
                            self.type_text(&input.type_expression),
                            "signed_in_text",
                            "signed_in_value",
                        ),
                    };
                    let reader = self.server(reader);
                    let check = self.server(check);
                    if *optional {
                        writeln!(out, "    signed{} = {reader}(context)", index + 1).unwrap();
                        writeln!(
                            out,
                            "    {binding} = signed{0}? {{ {check}({parse}<{value_type}>(signed{0})) }} else {{ none }}",
                            index + 1
                        )
                        .unwrap();
                    } else {
                        writeln!(out, "    signed{} = {reader}(context)!", index + 1).unwrap();
                        writeln!(
                            out,
                            "    {binding} = {check}({parse}<{value_type}>(signed{}))!",
                            index + 1
                        )
                        .unwrap();
                    }
                }
                Source::Bearer { optional } | Source::Basic { optional } => {
                    let kind = if matches!(input.source, Source::Bearer { .. }) {
                        "bearer"
                    } else {
                        "basic"
                    };
                    if *optional {
                        let reader = self.server(&format!("read_optional_{kind}"));
                        writeln!(out, "    {binding} = {reader}(context)").unwrap();
                    } else {
                        let reader = self.server(&format!("read_{kind}"));
                        writeln!(out, "    {binding} = {reader}(context)!").unwrap();
                    }
                }
                Source::Language | Source::Translation => {
                    let reader = if matches!(input.source, Source::Language) {
                        self.server("read_language")
                    } else {
                        self.server("read_translation")
                    };
                    writeln!(out, "    {binding} = {reader}(context)!").unwrap();
                }
                Source::OAuthUser => {
                    let reader = self.name("oauth.read_oauth_user");
                    writeln!(out, "    {binding} = {reader}(context)!").unwrap();
                }
                _ => {}
            }
        }
        for (index, input) in inputs.iter().enumerate() {
            let binding = format!("parameter{}", index + 1);
            let read = match &input.source {
                Source::Request => {
                    passed.push("context.request".to_string());
                    continue;
                }
                Source::SignedIn { .. }
                | Source::Bearer { .. }
                | Source::Basic { .. }
                | Source::Language
                | Source::Translation
                | Source::OAuthUser => {
                    passed.push(binding);
                    continue;
                }
                Source::Form(kinds) | Source::FormOutcome(kinds) => {
                    let parse = self.name("json.parse");
                    let problem = self.server("body_problem");
                    let form = self.server("form_json");
                    let checked = self.server("form_checked");
                    let problems = self.server("form_problems");
                    let form_type = form_class(&input.type_expression);
                    let ty = self.type_text(form_type);
                    let kinds = escape(kinds);
                    // The files' problems (size, kind) come first.
                    let read = format!(
                        "{checked}({problem}({parse}<{ty}>({form}(context, \"{kinds}\"))), {problems}(context, \"{kinds}\"))"
                    );
                    let class = type_text(form_type);
                    let read = if self.has_method(&class, "validate") {
                        let validator = self.validator(&class);
                        format!("{}({read}, {validator})", self.server("validated"))
                    } else {
                        read
                    };
                    if matches!(input.source, Source::FormOutcome(_)) {
                        // What does not fit is given to the handler.
                        let outcome = self.server("form_outcome");
                        writeln!(out, "    {binding} = {outcome}(context, {read})").unwrap();
                        passed.push(binding);
                        continue;
                    }
                    read
                }
                Source::Dependency(function) => {
                    let reader = self.dependency_reader(function);
                    passed.push(binding.clone());
                    // Read after the checks, below.
                    let _ = reader;
                    continue;
                }
                Source::Value {
                    location,
                    kind,
                    optional,
                    list,
                } => {
                    if *list {
                        format!(
                            "{}(context, \"{}\")",
                            self.server(&format!("read_{kind}s")),
                            input.name
                        )
                    } else if *optional {
                        format!(
                            "{}(context, \"{location}\", \"{}\")",
                            self.server(&format!("read_optional_{kind}")),
                            input.name
                        )
                    } else {
                        format!(
                            "{}(context, \"{location}\", \"{}\")",
                            self.server(&format!("read_{kind}")),
                            input.name
                        )
                    }
                }
                Source::Body => {
                    let parse = self.name("json.parse");
                    let problem = self.server("body_problem");
                    let ty = self.type_text(&input.type_expression);
                    let text = self.server("body_text");
                    let checked = self.server("text_problem");
                    let read =
                        format!("{checked}(context, {problem}({parse}<{ty}>({text}(context))))");
                    let class = type_text(&input.type_expression);
                    if self.has_method(&class, "validate") {
                        let validator = self.validator(&class);
                        format!("{}({read}, {validator})", self.server("validated"))
                    } else {
                        read
                    }
                }
            };
            let read = match &input.default {
                Some(default) => {
                    let helper = self.default_function(owner, index, inputs, default);
                    let present = match &input.source {
                        Source::Value { location, .. } => {
                            format!(
                                "{}(context, \"{location}\", \"{}\")",
                                self.server("has"),
                                input.name
                            )
                        }
                        _ => format!("!{}(context).trim().is_empty()", self.server("body_text")),
                    };
                    format!("if {present} {{ {read} }} else {{ {helper}() }}")
                }
                None => read,
            };
            let ty = self.type_text(&input.type_expression);
            let problem = self.server("Problem");
            writeln!(out, "    {binding}: ({ty} ! {problem}) = {read}").unwrap();
            checked.push(binding.clone());
            passed.push(format!("{}(ready, {binding})", self.server("sure")));
        }
        if !checked.is_empty() {
            let lists: Vec<String> = checked
                .iter()
                .map(|binding| format!("{}({binding})", self.server("problems_of")))
                .collect();
            // Every value is taken only once all were checked: `ready`
            // comes from the check.
            writeln!(
                out,
                "    ready = {}({}([{}]))!",
                self.server("ready"),
                self.server("all_problems"),
                lists.join(", ")
            )
            .unwrap();
        }
        for (index, input) in inputs.iter().enumerate() {
            if let Source::Dependency(function) = &input.source {
                let reader = self.dependency_reader(function);
                writeln!(out, "    parameter{} = {reader}(context)!", index + 1).unwrap();
            }
        }
        passed
    }

    /// A function giving a parameter's default value, written as syntax:
    /// it takes the parameters before it.
    fn default_function(
        &mut self,
        owner: &str,
        index: usize,
        inputs: &[Input],
        default: &Expression,
    ) -> String {
        let full = format!("{owner}#default{}", index + 1);
        self.value_function(full, inputs[index].type_expression.clone(), default)
    }

    /// A function of no parameters named `full`, giving a value written as
    /// syntax.
    fn value_function(&mut self, full: String, ty: TypeExpression, value: &Expression) -> String {
        let placeholder = self.name(&full);
        // A handler with several routes, or a dependency of several
        // handlers, has one for all.
        if self.defaults.iter().any(|made| made.name.name == full) {
            return placeholder;
        }
        let span = value.span;
        let parameters = Vec::new();
        self.defaults.push(Function {
            name: Identifier { name: full, span },
            type_parameters: Vec::new(),
            parameters,
            return_type: Some(ty),
            body: Block {
                statements: vec![Statement::Expression(value.clone())],
                span,
            },
            span,
        });
        placeholder
    }

    /// The kinds of a form class's fields, as the form reader takes them:
    /// `name:string,age:number,tags:strings,photo:upload`.
    fn form_kinds(&mut self, class_type: &TypeExpression, span: Span) -> Option<String> {
        let name = type_text(class_type);
        let Some(class) = self.classes.get(&name).cloned() else {
            self.error(
                Diagnostic::error("a form is read into a class", span)
                    .with_label("not a class")
                    .with_help("declare a class with a field for each input of the form"),
            );
            return None;
        };
        let mut kinds = Vec::new();
        for field in &class.fields {
            let ty = match &field.type_expression.kind {
                TypeKind::Optional(inner) => type_text(inner),
                _ => type_text(&field.type_expression),
            };
            let kind = match ty.as_str() {
                "String" => "string",
                "Int" | "Float" => "number",
                "Bool" => "bool",
                "List<String>" => "strings",
                "List<Int>" | "List<Float>" => "numbers",
                "List<Bool>" => "bools",
                "server.Upload" => "upload",
                "List<server.Upload>" => "uploads",
                "server.Image" => "image",
                "List<server.Image>" => "images",
                _ => {
                    self.error(
                        Diagnostic::error(
                            format!("a form cannot fill the field `{}`", field.name.name),
                            field.type_expression.span,
                        )
                        .with_label("not a form value")
                        .with_related(span, "read as a form here")
                        .with_help("a form gives texts, numbers, true or false, lists of them, and `Upload` or `Image` files"),
                    );
                    return None;
                }
            };
            kinds.push(format!("{}:{kind}", field.name.name));
        }
        Some(kinds.join(","))
    }

    /// The function calling a class's `validate`.
    fn validator(&mut self, class: &str) -> String {
        if let Some(name) = self.validators.get(class) {
            return name.clone();
        }
        let name = self.fresh("validate");
        let invalid = self.name("validation.Invalid");
        writeln!(
            self.source,
            "fun {name}(value: {class}) -> ({class} ! {invalid}) {{\n    value.validate()\n}}\n"
        )
        .unwrap();
        self.validators.insert(class.to_string(), name.clone());
        name
    }

    /// The function reading a dependency's parameters and calling it.
    fn dependency_reader(&mut self, function: &str) -> String {
        if let Some(name) = self.dependencies.get(function) {
            return name.clone();
        }
        let name = self.fresh("depends");
        self.dependencies.insert(function.to_string(), name.clone());
        let Some(declaration) = self.program_functions.get(function).cloned() else {
            let span = Span::at(0);
            self.error(Diagnostic::error(
                format!("`depends` needs a function, and `{function}` is not one"),
                span,
            ));
            return name;
        };
        let inputs = self
            .inputs(&declaration.parameters, &[], declaration.span)
            .unwrap_or_default();
        let (success, error) = split_fallible(declaration.return_type.as_ref());
        let context = self.server("Context");
        let failed = self.server("Failed");
        let mut out = String::new();
        writeln!(
            out,
            "fun {name}(context: {context}) -> ({} ! {failed}) {{",
            success
                .as_ref()
                .map_or("()".to_string(), |ty| self.type_text(ty))
        )
        .unwrap();
        let passed = self.read_inputs(function, &inputs, &mut out);
        let callee = self.name(function);
        let call = format!("{callee}({})", passed.join(", "));
        match error {
            Some(error) => {
                self.require_status(&error, declaration.name.span);
                let arm = self.failure_arm(&error, &inputs);
                writeln!(out, "    match {call} {{").unwrap();
                writeln!(out, "        {arm}").unwrap();
                writeln!(out, "        value => value").unwrap();
                writeln!(out, "    }}").unwrap();
            }
            None => writeln!(out, "    {call}").unwrap(),
        }
        writeln!(out, "}}\n").unwrap();
        self.source.push_str(&out);
        name
    }

    /// The match arm answering a handler's or dependency's failure: its
    /// status and its JSON, or for `validation.Invalid` the 422 list, placed
    /// where the parameter it names is read from.
    fn failure_arm(&mut self, error: &TypeExpression, inputs: &[Input]) -> String {
        let places: Vec<String> = inputs
            .iter()
            .filter_map(|input| match &input.source {
                Source::Value { location, .. } => {
                    Some(format!("\"{}\" -> \"{location}\"", input.name))
                }
                _ => None,
            })
            .collect();
        let answer = self.server("invalid_failure");
        if type_text(error) == "validation.Invalid" {
            return format!(
                "Failure(error) => fail {answer}(error, [{}])",
                places.join(", ")
            );
        }
        // A form's problems passed on: the list a `Form<T>` answers with.
        if type_text(error) == "server.FormProblems" {
            return format!(
                "Failure(error) => fail {}(error.problems)",
                self.server("invalid")
            );
        }
        let to_json = self.name("json.to_json");
        let failure = self.server("failure");
        let other = format!("{failure}(error.status(), {to_json}(error))");
        // A shape `Invalid` fits may hold one: it is answered the same way.
        if self.invalid_fits(error) {
            let invalid = self.name("validation.Invalid");
            return format!(
                "Failure(error) => fail match error {{\n            {invalid} {{ message, field, location }} => {answer}({invalid}(message, field = field, location = location), [{}])\n            _ => {other}\n        }}",
                places.join(", ")
            );
        }
        format!("Failure(error) => fail {other}")
    }

    /// Whether `validation.Invalid` fits a failure type that is a shape: the
    /// shape asks only for its fields and `status`.
    fn invalid_fits(&self, error: &TypeExpression) -> bool {
        let members = match &error.kind {
            TypeKind::Shape(members) => members.clone(),
            TypeKind::Named { name, arguments } if arguments.is_empty() => {
                match self.types.get(&name.name).map(|value| &value.kind) {
                    Some(TypeKind::Shape(members)) => members.clone(),
                    _ => return false,
                }
            }
            _ => return false,
        };
        members.iter().all(|member| match member {
            ShapeMember::Field(field) => {
                matches!(field.name.name.as_str(), "message" | "field" | "location")
                    && type_text(&field.type_expression) == "String"
            }
            ShapeMember::Method(signature) => {
                signature.name.name == "status"
                    && signature
                        .parameters
                        .iter()
                        .all(|parameter| matches!(parameter, Parameter::SelfParameter(_)))
            }
        })
    }

    /// Reports a failure type without `fun status(self) -> Int`.
    fn require_status(&mut self, error: &TypeExpression, span: Span) {
        let name = type_text(error);
        if !self.type_has_method(error, "status", 0) {
            self.error(
                Diagnostic::error(format!("`{name}` needs `fun status() -> Int` to be sent as an answer"), error.span)
                    .with_label("no status")
                    .with_related(span, "a handler or dependency failing with it")
                    .with_help("give the class a method saying which HTTP status it is, like `fun status() -> Int { 404 }`"),
            );
        }
    }

    /// The function answering one route.
    fn route(&mut self, placed: &Placed) -> String {
        let name = self.fresh("route");
        let context = self.server("Context");
        let failed = self.server("Failed");
        let response = self.name("http.Response");
        let mut out = String::new();
        writeln!(
            out,
            "fun {name}(context: {context}) -> ({response} ! {failed}) {{"
        )
        .unwrap();
        if let Some(limit) = &placed.limit {
            // Before anything of the request is read: tries that do not fit
            // count too.
            let span = limit.span;
            let of_type = TypeExpression {
                kind: TypeKind::Named {
                    name: Identifier {
                        name: "server.Limit".to_string(),
                        span,
                    },
                    arguments: Vec::new(),
                },
                span,
            };
            let helper = self.value_function(format!("{name}#limit"), of_type, limit);
            let limited = self.server("limited");
            let route = escape(&format!("{} {}", placed.route.method, placed.path));
            writeln!(out, "    {limited}(context, {helper}(), \"{route}\")!").unwrap();
        }
        let passed = self.read_inputs(&placed.route.handler, &placed.inputs, &mut out);
        let (success, error) = split_fallible(placed.route.return_type.as_ref());
        let handler = self.name(&placed.route.handler);
        // The handler in an atomic block.
        let callee = if placed.atomic {
            let call = self.fresh("call");
            let parameters: Vec<String> = placed
                .inputs
                .iter()
                .enumerate()
                .map(|(index, input)| {
                    format!(
                        "argument{}: {}",
                        index + 1,
                        self.type_text(&input.type_expression)
                    )
                })
                .collect();
            let arguments: Vec<String> = (1..=placed.inputs.len())
                .map(|index| format!("argument{index}"))
                .collect();
            let result = placed
                .route
                .return_type
                .as_ref()
                .map_or(String::new(), |ty| format!(" -> {}", self.type_text(ty)));
            let pass = if error.is_some() { "!" } else { "" };
            writeln!(
                self.source,
                "fun {call}({}){result} {{\n    atomic {{\n        {handler}({}){pass}\n    }}\n}}\n",
                parameters.join(", "),
                arguments.join(", ")
            )
            .unwrap();
            call
        } else {
            handler
        };
        let call = format!("{callee}({})", passed.join(", "));
        let answer = |generator: &mut Generator, value: &str| {
            generator.answer(placed, success.as_ref(), value)
        };
        match &error {
            Some(error_type) => {
                self.require_status(error_type, placed.route.span);
                let arm = self.failure_arm(error_type, &placed.inputs);
                let success_answer = answer(self, "value");
                writeln!(out, "    match {call} {{").unwrap();
                writeln!(out, "        {arm}").unwrap();
                writeln!(out, "        value => {success_answer}").unwrap();
                writeln!(out, "    }}").unwrap();
            }
            None => {
                if success.is_none() {
                    writeln!(out, "    {call}").unwrap();
                    let empty = answer(self, "()");
                    writeln!(out, "    {empty}").unwrap();
                } else {
                    let value_answer = answer(self, "value");
                    writeln!(out, "    value = {call}").unwrap();
                    writeln!(out, "    {value_answer}").unwrap();
                }
            }
        }
        writeln!(out, "}}\n").unwrap();
        self.source.push_str(&out);
        name
    }

    /// The response for a handler's value.
    fn answer(&mut self, placed: &Placed, success: Option<&TypeExpression>, value: &str) -> String {
        let status = placed.status;
        let text = success.map(type_text).unwrap_or_else(|| "()".to_string());
        match text.as_str() {
            "()" => {
                let status = if status == 200 { 204 } else { status };
                format!("{}({status})", self.server("empty_response"))
            }
            "http.Response" => value.to_string(),
            "ui.PlainPage" => {
                format!("{}({value}, {status})", self.server("page_response"))
            }
            // Widgets alone: a page with nothing set.
            view if view.starts_with("ui.Ui<") => {
                let page = self.name("ui.plain_page");
                format!(
                    "{}({status}, \"text/html; charset=utf-8\", {page}({value}))",
                    self.server("typed_response")
                )
            }
            "server.SignOut" => format!("{}({value})", self.server("sign_out_response")),
            sign_in if sign_in.starts_with("server.SignIn<") => {
                let to_json = self.name("json.to_json");
                format!(
                    "{}({value}.redirect, {value}.token, {value}.end_others, \
                     {to_json}({value}.value))",
                    self.server("sign_in_response")
                )
            }
            "String" => match &placed.media_type {
                Some(media_type) => format!(
                    "{}({status}, \"{}\", {value})",
                    self.server("typed_response"),
                    media_type.replace('"', "\\\"")
                ),
                None => format!("{}({status}, {value})", self.server("text_response")),
            },
            "Generator<String>" => format!(
                "{}(context, {status}, \"{}\", {value})",
                self.server("stream"),
                placed
                    .media_type
                    .clone()
                    .unwrap_or_else(|| "text/plain; charset=utf-8".to_string())
            ),
            _ => {
                let to_json = self.name("json.to_json");
                format!(
                    "{}({status}, {to_json}({value}))",
                    self.server("json_response")
                )
            }
        }
    }

    /// The function handling one websocket class's events.
    fn socket(&mut self, socket: &Socket, path: &str) -> String {
        let name = self.fresh("socket");
        let class = socket.class.clone();
        if !self.has_method(&class, "on_message") {
            self.error(
                Diagnostic::error(format!("`{class}` needs `fun on_message(text: String) -> Reply<{}>`", short_name(&class)), socket.span)
                    .with_label("a websocket without on_message")
                    .with_help("it gets each message the client sends and gives the next state and what to send"),
            );
        }
        let event = self.server("SocketEvent");
        let step = self.server("SocketStep");
        let reply = self.server("Reply");
        let parse = self.name("json.parse");
        let to_json = self.name("json.to_json");
        let class_name = self.name(&class);
        let refusal = self.server("refusal_of");
        let on = |generator: &Generator, method: &str, call: &str, otherwise: &str| {
            if generator.has_method(&class, method) {
                call.to_string()
            } else {
                otherwise.to_string()
            }
        };
        let opener = self.socket_opener(socket, path);
        let topic = on(
            self,
            "on_topic",
            "state.on_topic(event.topic, event.text)",
            &format!("{reply}(state = state, send = [event.text])"),
        );
        let close = on(
            self,
            "on_close",
            "state.on_close()",
            &format!("{reply}(state = state)"),
        );
        writeln!(
            self.source,
            "fun {name}(event: {event}) -> {step} {{
    if event.kind == \"open\" {{
        return match {opener}(event.context) {{
            Failure(failed) => {step}(\"\", [], [], [], [], true, refusal = {refusal}(failed))
            opened => {step}({to_json}(opened.state), opened.send, opened.join, opened.leave, opened.publish, opened.close)
        }}
    }}
    state = match {parse}<{class_name}>(event.state) {{
        Failure(_) => {class_name}()
        found => found
    }}
    reply = if event.kind == \"message\" {{
        state.on_message(event.text)
    }} else if event.kind == \"topic\" {{
        {topic}
    }} else {{
        {close}
    }}
    {step}({to_json}(reply.state), reply.send, reply.join, reply.leave, reply.publish, reply.close)
}}
"
        )
        .unwrap();
        name
    }

    /// The function opening one of a websocket class's connections: reads
    /// what `on_open` takes from the upgrade request, like a route's
    /// parameters, and calls it. Its failure refuses the connection.
    fn socket_opener(&mut self, socket: &Socket, path: &str) -> String {
        let name = self.fresh("open");
        let class = socket.class.clone();
        let class_name = self.name(&class);
        let context = self.server("Context");
        let failed = self.server("Failed");
        let reply = self.server("Reply");
        let declaration = self.classes.get(&class).and_then(|found| {
            found
                .methods
                .iter()
                .find(|method| method.name.name == "on_open")
                .cloned()
        });
        let mut out = String::new();
        writeln!(
            out,
            "fun {name}(context: {context}) -> ({reply}<{class_name}> ! {failed}) {{"
        )
        .unwrap();
        let path_names: Vec<String> = path
            .split('/')
            .filter_map(|part| {
                part.strip_prefix('{')
                    .and_then(|part| part.strip_suffix('}'))
            })
            .map(str::to_string)
            .collect();
        match declaration {
            None => {
                if let Some(first) = path_names.first() {
                    self.error(
                        Diagnostic::error(
                            format!("the path names `{first}`, which `on_open` does not take"),
                            socket.span,
                        )
                        .with_label("unused")
                        .with_help(format!(
                            "give `{}` a `fun on_open({first}: String) -> Reply<{}>`",
                            short_name(&class),
                            short_name(&class)
                        )),
                    );
                }
                writeln!(out, "    {reply}(state = {class_name}())").unwrap();
            }
            Some(declaration) => {
                let owner = format!("{class}#on_open");
                let inputs = self
                    .inputs(&declaration.parameters, &path_names, declaration.span)
                    .unwrap_or_default();
                for input in &inputs {
                    if matches!(
                        input.source,
                        Source::Body | Source::Request | Source::Form(_) | Source::FormOutcome(_)
                    ) {
                        self.error(
                            Diagnostic::error(
                                "`on_open` reads the path, the query, headers, cookies and dependencies",
                                declaration.name.span,
                            )
                            .with_label(format!("`{}` is not one of those", input.name))
                            .with_help("a websocket's request has no body"),
                        );
                    }
                }
                for name in &path_names {
                    if !inputs.iter().any(|input| &input.name == name) {
                        self.error(
                            Diagnostic::error(
                                format!("the path names `{name}`, which `on_open` does not take"),
                                socket.span,
                            )
                            .with_label("unused")
                            .with_help(format!("add a parameter `{name}` to `on_open`")),
                        );
                    }
                }
                let passed = self.read_inputs(&owner, &inputs, &mut out);
                writeln!(out, "    state = {class_name}()").unwrap();
                let call = format!("state.on_open({})", passed.join(", "));
                let (_, error) = split_fallible(declaration.return_type.as_ref());
                match error {
                    Some(error) => {
                        self.require_status(&error, declaration.name.span);
                        let arm = self.failure_arm(&error, &inputs);
                        writeln!(
                            out,
                            "    match {call} {{\n        {arm}\n        opened => opened\n    }}"
                        )
                        .unwrap();
                    }
                    None => writeln!(out, "    {call}").unwrap(),
                }
            }
        }
        writeln!(out, "}}\n").unwrap();
        self.source.push_str(&out);
        name
    }

    /// The function giving the app, and its settings function.
    fn app(&mut self, app: &App, gathered: Gathered) -> String {
        let function = format!("{}#app", app.name.name);
        let placeholder = self.name(&function);
        let settings_name = format!("{}#settings", app.name.name);
        let settings = self.name(&settings_name);
        // The settings: the call as written, without `routers`.
        let arguments: Vec<Argument> = app
            .arguments
            .iter()
            .filter(|argument| {
                !argument
                    .name
                    .as_ref()
                    .is_some_and(|name| name.name == "routers" || name.name == "jobs")
            })
            .cloned()
            .collect();
        let span = app.span;
        let server_type = TypeExpression {
            kind: TypeKind::Named {
                name: Identifier {
                    name: "server.Server".to_string(),
                    span,
                },
                arguments: Vec::new(),
            },
            span,
        };
        self.settings.push(Function {
            name: Identifier {
                name: settings_name,
                span: app.name.span,
            },
            type_parameters: Vec::new(),
            parameters: Vec::new(),
            return_type: Some(server_type),
            body: Block {
                statements: vec![Statement::Expression(Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(app.callee.clone()),
                        arguments,
                    },
                    span,
                })],
                span,
            },
            span,
        });
        let route_class = self.server("Route");
        let mut routes = Vec::new();
        for placed in &gathered.routes {
            let handler = self.route(placed);
            // A path with `{name}` parts is split here, once, rather than
            // with every request.
            let parts = if placed.path.contains('{') {
                let parts: Vec<String> = placed
                    .path
                    .split('/')
                    .map(|part| format!("\"{}\"", escape(part)))
                    .collect();
                format!(", parts = [{}]", parts.join(", "))
            } else {
                String::new()
            };
            routes.push(format!(
                "{route_class}(\"{}\", \"{}\", {handler}{parts})",
                placed.route.method,
                escape(&placed.path)
            ));
        }
        let mut layers = Vec::new();
        for layer in &gathered.middleware {
            layers.push(self.name(&layer.function));
        }
        let socket_class = self.server("Socket");
        let mut sockets = Vec::new();
        for (path, socket) in &gathered.sockets {
            let handler = self.socket(socket, path);
            sockets.push(format!("{socket_class}(\"{}\", {handler})", escape(path)));
        }
        let document = openapi::document(app, &gathered, &self.classes, &self.types);
        self.documents
            .push((app.name.name.clone(), document.clone()));
        let app_class = self.server("App");
        let route_list = self.typed_list(&routes, "empty_routes");
        let request = self.name("http.Request");
        let response = self.name("http.Response");
        let layer_type = format!("({request}, ({request}) -> {response}) -> {response}");
        let layer_list = if layers.is_empty() {
            "empty_layers".to_string()
        } else {
            format!("[{}]", layers.join(", "))
        };
        let socket_list = self.typed_list(&sockets, "empty_sockets");
        let database = self.job_databases.get(&app.name.name).cloned();
        // Jobs, schedules and where jobs wait, when the app has any.
        let (declarations, background) = if gathered.jobs.is_empty()
            && gathered.schedules.is_empty()
            && database.is_none()
        {
            (String::new(), String::new())
        } else {
            let jobs: Vec<String> = gathered
                .jobs
                .iter()
                .map(|job| self.job(job, database.as_deref()))
                .collect();
            let schedules: Vec<String> = gathered
                .schedules
                .iter()
                .map(|scheduled| self.schedule(scheduled))
                .collect();
            let job_class = self.server("Job");
            let scheduled_class = self.server("Scheduled");
            let store = self.job_store(app, database.as_deref());
            let job_list = self.typed_list(&jobs, "empty_jobs");
            let schedule_list = self.typed_list(&schedules, "empty_schedules");
            (
                format!(
                    "\n    empty_jobs: List<{job_class}> = []\n    empty_schedules: List<{scheduled_class}> = []"
                ),
                format!(", jobs = {job_list}, schedules = {schedule_list}, store = {store}"),
            )
        };
        writeln!(
            self.source,
            "fun {placeholder}() -> {app_class} {{
    empty_routes: List<{route_class}> = []
    empty_layers: List<{layer_type}> = []
    empty_sockets: List<{socket_class}> = []{declarations}
    {app_class}({settings}(), {route_list}, {layer_list}, {socket_list}, \"{}\"{background})
}}
",
            escape(&document)
        )
        .unwrap();
        function
    }

    /// A literal option of a job or schedule annotation: `retries = 5`.
    fn integer_option(&mut self, background: &Background, name: &str, default: i64) -> i64 {
        let Some(argument) = background.arguments.iter().find(|argument| {
            argument
                .name
                .as_ref()
                .is_some_and(|given| given.name == name)
        }) else {
            return default;
        };
        match &argument.value.kind {
            ExpressionKind::Integer(count) if *count >= 0 => *count,
            _ => {
                self.error(
                    Diagnostic::error(
                        format!("`{name}` is a whole number, 0 or more, written as is"),
                        argument.value.span,
                    )
                    .with_label("not a plain number")
                    .with_help("the compiler reads it when it builds the program"),
                );
                default
            }
        }
    }

    fn bool_option(&mut self, background: &Background, name: &str, default: bool) -> bool {
        let Some(argument) = background.arguments.iter().find(|argument| {
            argument
                .name
                .as_ref()
                .is_some_and(|given| given.name == name)
        }) else {
            return default;
        };
        match &argument.value.kind {
            ExpressionKind::Bool(value) => *value,
            _ => {
                self.error(
                    Diagnostic::error(
                        format!("`{name}` is `true` or `false`, written as is"),
                        argument.value.span,
                    )
                    .with_label("not a plain Bool"),
                );
                default
            }
        }
    }

    /// The functions that call a job or scheduled function in an atomic
    /// block (unless `atomic = false`) and describe how it ended: gives the
    /// one taking the call's arguments (`arguments`, or none) and giving ""
    /// or why it failed.
    fn background_call(&mut self, background: &Background, arguments: Option<&str>) -> String {
        let atomic = self.bool_option(background, "atomic", true);
        let (_, error) = split_fallible(background.return_type.as_ref());
        let function = self.name(&background.function);
        let names: Vec<String> = background
            .parameters
            .iter()
            .filter_map(|parameter| match parameter {
                Parameter::Named { name, .. } => Some(format!("arguments.{}", name.name)),
                Parameter::SelfParameter(_) => None,
            })
            .collect();
        let pass = if error.is_some() { "!" } else { "" };
        let call = format!("{function}({}){pass}", names.join(", "));
        let body = if atomic {
            format!("atomic {{\n        {call}\n    }}")
        } else {
            call
        };
        let result = background
            .return_type
            .as_ref()
            .map_or(String::new(), |ty| format!(" -> {}", self.type_text(ty)));
        let parameter = arguments.map_or(String::new(), |class| format!("arguments: {class}"));
        let passed = if arguments.is_some() { "arguments" } else { "" };
        let inner = self.fresh("background_call");
        writeln!(
            self.source,
            "fun {inner}({parameter}){result} {{\n    {body}\n}}\n"
        )
        .unwrap();
        let outer = self.fresh("background_run");
        let failure = match &error {
            Some(error_type) => {
                let text = if self.type_has_method(error_type, "to_string", 0) {
                    "error.to_string()".to_string()
                } else {
                    format!("\"{}\"", escape(&type_text(error_type)))
                };
                format!("Failure(error) => {text}\n        ")
            }
            None => String::new(),
        };
        writeln!(
            self.source,
            "fun {outer}({parameter}) -> String {{\n    match {inner}({passed}) {{\n        {failure}_ => \"\"\n    }}\n}}\n"
        )
        .unwrap();
        outer
    }

    /// The `server.Job` of a function annotated `@app.job(...)`, and the
    /// functions queuing it (`job.later(...)`, `job.after(delay, ...)`).
    fn job(&mut self, job: &Background, database: Option<&str>) -> String {
        let retries = self.integer_option(job, "retries", DEFAULT_RETRIES);
        for argument in &job.arguments {
            match argument.name.as_ref().map(|name| name.name.as_str()) {
                Some("retries" | "atomic") => {}
                _ => self.error(
                    Diagnostic::error(
                        "a job's settings are `retries` and `atomic`",
                        argument.value.span,
                    )
                    .with_label("not a setting of jobs")
                    .with_help("`@app.job(retries = 5)`"),
                ),
            }
        }
        // The arguments, as a class: JSON when queued.
        let class_name = format!("{}#arguments", job.name);
        let span = job.span;
        let mut fields = Vec::new();
        for parameter in &job.parameters {
            if let Parameter::Named {
                name,
                type_expression,
                default,
            } = parameter
            {
                fields.push(Field {
                    name: name.clone(),
                    type_expression: type_expression.clone(),
                    exposed: false,
                    default: default.clone(),
                });
            }
        }
        self.classes_written.push(Item::Class(Class {
            name: Identifier {
                name: class_name.clone(),
                span,
            },
            type_parameters: Vec::new(),
            fields,
            methods: Vec::new(),
            span,
        }));
        let class = self.name(&class_name);
        let later = self.name(&format!("{}#later", job.name));
        let after = self.name(&format!("{}#after", job.name));
        let duration = self.name("time.Duration");
        let to_json = self.name("json.to_json");
        let parse = self.name("json.parse");
        let label = escape(&job.name);
        let (result, queue_now, queue_after) = match database {
            None => {
                let queue = self.server("queue_in_memory");
                let now = self.server("due_now");
                let due_after = self.server("due_after");
                (
                    String::new(),
                    format!("{queue}(\"{label}\", {to_json}(arguments), {now}())"),
                    format!("{queue}(\"{label}\", {to_json}(arguments), {due_after}(delay))"),
                )
            }
            Some(database) => {
                let table = self.name(&module_name(database, JOB_TABLE));
                let error = self.name("sql.SqlError");
                let now = self.server("due_now");
                let due_after = self.server("due_after");
                let wake = self.server("wake_jobs");
                let create = |due: String| {
                    format!(
                        "{table}.create(name = \"{label}\", arguments = {to_json}(arguments), due = {due}, attempts = 0, failed = false, error = \"\")!\n    {wake}()"
                    )
                };
                (
                    format!(" -> () ! {error}"),
                    create(format!("{now}()")),
                    create(format!("{due_after}(delay)")),
                )
            }
        };
        writeln!(
            self.source,
            "fun {later}(arguments: {class}){result} {{\n    {queue_now}\n}}\n\nfun {after}(delay: {duration}, arguments: {class}){result} {{\n    {queue_after}\n}}\n"
        )
        .unwrap();
        let call = self.background_call(job, Some(&class));
        let run = self.fresh("job_run");
        writeln!(
            self.source,
            "fun {run}(text: String) -> String {{\n    match {parse}<{class}>(text) {{\n        Failure(error) => \"its arguments cannot be read: {{error.to_string()}}\"\n        arguments => {call}(arguments)\n    }}\n}}\n"
        )
        .unwrap();
        let job_class = self.server("Job");
        format!("{job_class}(\"{label}\", {retries}, {run})")
    }

    /// The `server.Scheduled` of a function annotated
    /// `@app.schedule(when)`.
    fn schedule(&mut self, scheduled: &Background) -> String {
        let span = scheduled.span;
        let when = scheduled
            .arguments
            .first()
            .filter(|argument| argument.name.is_none());
        let Some(when) = when.cloned() else {
            self.error(
                Diagnostic::error("a schedule says when it runs, first", span)
                    .with_label("no schedule")
                    .with_help("`@app.schedule(Every(minutes = 5))`, `Daily(hour = 3)`, `Weekly(Weekday.Monday)` or `Monthly(day = 1)`"),
            );
            return String::new();
        };
        for argument in &scheduled.arguments[1..] {
            match argument.name.as_ref().map(|name| name.name.as_str()) {
                Some("atomic") => {}
                _ => self.error(
                    Diagnostic::error("a schedule's only setting is `atomic`", argument.value.span)
                        .with_label("not a setting of schedules"),
                ),
            }
        }
        if !scheduled.parameters.is_empty() {
            self.error(
                Diagnostic::error("a scheduled function takes no parameters", span)
                    .with_label("it has parameters")
                    .with_help("nothing calls it with values: read what it needs from a database, a file or the environment"),
            );
            return String::new();
        }
        // `fun sweep#when(after: Instant) -> Instant ! TimeError { when.next(after) }`.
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
        let next_name = format!("{}#when", scheduled.name);
        let after = Expression {
            kind: ExpressionKind::Name("after".to_string()),
            span,
        };
        self.settings.push(Function {
            name: Identifier {
                name: next_name.clone(),
                span,
            },
            type_parameters: Vec::new(),
            parameters: vec![Parameter::Named {
                name: Identifier {
                    name: "after".to_string(),
                    span,
                },
                type_expression: named("time.Instant"),
                default: None,
            }],
            return_type: Some(TypeExpression {
                kind: TypeKind::Fallible {
                    success: Box::new(named("time.Instant")),
                    error: Box::new(named("time.TimeError")),
                },
                span,
            }),
            body: Block {
                statements: vec![Statement::Expression(Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(Expression {
                            kind: ExpressionKind::Field {
                                object: Box::new(when.value.clone()),
                                field: Identifier {
                                    name: "next".to_string(),
                                    span,
                                },
                            },
                            span,
                        }),
                        arguments: vec![Argument {
                            name: None,
                            value: after,
                        }],
                    },
                    span,
                })],
                span,
            },
            span,
        });
        let next = self.name(&next_name);
        let run = self.background_call(scheduled, None);
        let class = self.server("Scheduled");
        format!("{class}(\"{}\", {next}, {run})", escape(&scheduled.name))
    }

    /// Where an app's jobs wait: its memory, or the jobs database's tables.
    fn job_store(&mut self, app: &App, database: Option<&str>) -> String {
        let Some(database) = database else {
            return format!("{}()", self.server("memory_jobs"));
        };
        let job = self.name(&module_name(database, JOB_TABLE));
        let schedule = self.name(&module_name(database, SCHEDULE_TABLE));
        let error = self.name("sql.SqlError");
        let taken = self.server("Taken");
        let failed_job = self.server("FailedJob");
        let store = self.server("JobStore");
        let log = self.server("job_log");
        let function = self.name(&format!("{}#jobs", app.name.name));
        writeln!(
            self.source,
            "fun {function}() -> {store} {{
    fun take_or_fail(at: Int) -> {taken} ! {error} {{
        atomic {{
            found = {job}.filter({job}.due <= at && {job}.failed == false).order_by({job}.due).first()!
            found? {{
                {job}.filter({job}.id == found.id).update(due = at + 600000, attempts = found.attempts + 1)!
                {taken}(\"{{found.id}}\", found.name, found.arguments, found.attempts, 0)
            }} else {{
                next = {job}.filter({job}.failed == false).order_by({job}.due).first()!
                {taken}(\"\", \"\", \"\", 0, next? {{ (next.due - at).maximum(1) }} else {{ 60000 }})
            }}
        }}
    }}
    fun take(at: Int) -> {taken} {{
        match take_or_fail(at) {{
            Failure(error) => {{
                {log}(\"jobs cannot be read from the database: {{error.to_string()}}\")
                {taken}(\"\", \"\", \"\", 0, 1000)
            }}
            taken => taken
        }}
    }}
    fun finish_or_fail(taken: {taken}, failure: String, again: Int) -> Int ! {error} {{
        id = taken.id.to_int() ?? 0
        if failure.is_empty() {{
            {job}.filter({job}.id == id).delete()!
        }} else if again >= 0 {{
            {job}.filter({job}.id == id).update(due = again, error = failure)!
        }} else {{
            {job}.filter({job}.id == id).update(failed = true, error = failure)!
        }}
    }}
    fun finish(taken: {taken}, failure: String, again: Int) {{
        match finish_or_fail(taken, failure, again) {{
            Failure(error) => {log}(\"job {{taken.name}} cannot be updated in the database: {{error.to_string()}}\")
            _ => ()
        }}
    }}
    fun claim_or_fail(name: String, due: Int, next: Int) -> Bool ! {error} {{
        atomic {{
            moved = {schedule}.filter({schedule}.name == name && {schedule}.due <= due).update(due = next)!
            if moved > 0 {{
                true
            }} else if {schedule}.filter({schedule}.name == name).exists()! {{
                false
            }} else {{
                {schedule}.create(name = name, due = next)!
                true
            }}
        }}
    }}
    fun claim(name: String, due: Int, next: Int) -> Bool {{
        match claim_or_fail(name, due, next) {{
            Failure(error) => {{
                {log}(\"the schedule of {{name}} cannot be read from the database: {{error.to_string()}}\")
                false
            }}
            claimed => claimed
        }}
    }}
    fun failed_or_fail() -> List<{failed_job}> ! {error} {{
        fun kept(row: {job}) -> {failed_job} {{
            {failed_job}(row.name, row.arguments, row.error)
        }}
        {job}.filter({job}.failed == true).order_by({job}.id).all()!.map(kept)
    }}
    fun failed() -> List<{failed_job}> {{
        empty: List<{failed_job}> = []
        match failed_or_fail() {{
            Failure(_) => empty
            found => found
        }}
    }}
    {store}(take, finish, claim, failed)
}}
"
        )
        .unwrap();
        format!("{function}()")
    }

    fn typed_list(&mut self, items: &[String], empty: &str) -> String {
        if items.is_empty() {
            empty.to_string()
        } else {
            format!("[{}]", items.join(",\n        "))
        }
    }
}

/// `Int`, `Float`, `String`, `Bool` or `uuid.Uuid` (as `int`...), optional,
/// or a list of one: (kind, optional, list).
pub(crate) fn basic_kind(type_expression: &TypeExpression) -> Option<(&'static str, bool, bool)> {
    let simple = |type_expression: &TypeExpression| match &type_expression.kind {
        TypeKind::Named { name, arguments } if arguments.is_empty() => match name.name.as_str() {
            "Int" => Some("int"),
            "Float" => Some("float"),
            "String" => Some("string"),
            "Bool" => Some("bool"),
            // Read with `Uuid.parse` (spec item 147).
            "uuid.Uuid" => Some("uuid"),
            _ => None,
        },
        _ => None,
    };
    if let Some(kind) = simple(type_expression) {
        return Some((kind, false, false));
    }
    match &type_expression.kind {
        TypeKind::Optional(inner) => simple(inner).map(|kind| (kind, true, false)),
        TypeKind::Named { name, arguments } if name.name == "List" && arguments.len() == 1 => {
            simple(&arguments[0]).map(|kind| (kind, false, true))
        }
        _ => None,
    }
}

/// `T ! E` as (T, E); `T` as (T, none); nothing as (none, none).
fn split_fallible(
    type_expression: Option<&TypeExpression>,
) -> (Option<TypeExpression>, Option<TypeExpression>) {
    match type_expression {
        None => (None, None),
        Some(TypeExpression {
            kind: TypeKind::Fallible { success, error },
            ..
        }) => {
            let success = match success.kind {
                TypeKind::Unit => None,
                _ => Some((**success).clone()),
            };
            (success, Some((**error).clone()))
        }
        Some(TypeExpression {
            kind: TypeKind::Unit,
            ..
        }) => (None, None),
        Some(other) => (Some(other.clone()), None),
    }
}

/// A string literal's text, without interpolation.
pub fn string_literal(expression: &Expression) -> Option<String> {
    match &expression.kind {
        ExpressionKind::String(parts) => {
            let mut text = String::new();
            for part in parts {
                match part {
                    StringPart::Text(piece) => text.push_str(piece),
                    StringPart::Interpolation(_) => return None,
                }
            }
            Some(text)
        }
        _ => None,
    }
}

/// A route's path: a string whose `{name}` parts name parameters.
pub(crate) fn path_literal(expression: &Expression) -> Option<String> {
    match &expression.kind {
        ExpressionKind::String(parts) => {
            let mut text = String::new();
            for part in parts {
                match part {
                    StringPart::Text(piece) => text.push_str(piece),
                    StringPart::Interpolation(inner) => match &inner.kind {
                        ExpressionKind::Name(name) => {
                            write!(text, "{{{}}}", short_name(name)).unwrap();
                        }
                        _ => return None,
                    },
                }
            }
            Some(text)
        }
        _ => None,
    }
}

fn string_list(expression: &Expression) -> Vec<String> {
    match &expression.kind {
        ExpressionKind::List(items) => items.iter().filter_map(string_literal).collect(),
        _ => Vec::new(),
    }
}

/// A prefix and a path: `/users` and `/{id}` give `/users/{id}`.
fn join_paths(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    let joined = if path.is_empty() || path == "/" {
        if prefix.is_empty() {
            "/".to_string()
        } else {
            prefix.to_string()
        }
    } else if path.starts_with('/') {
        format!("{prefix}{path}")
    } else {
        format!("{prefix}/{path}")
    };
    if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

/// Text inside a Destrier string literal.
pub fn escape(text: &str) -> String {
    let mut escaped = String::new();
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '{' => escaped.push_str("\\{"),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// The tables a jobs database gets: queued jobs and schedules' next runs.
pub const JOB_TABLE: &str = "ServerJob";
pub const SCHEDULE_TABLE: &str = "ServerSchedule";

/// How many times a failed job runs again unless it says otherwise.
pub const DEFAULT_RETRIES: i64 = 3;

/// `Server(jobs = Shop)`: the database named, if any.
fn jobs_database(app: &App) -> Option<(String, Span)> {
    app.arguments.iter().find_map(|argument| {
        let named = argument.name.as_ref()?;
        if named.name != "jobs" {
            return None;
        }
        match &argument.value.kind {
            ExpressionKind::Name(name) => Some((name.clone(), argument.value.span)),
            _ => Some((String::new(), argument.value.span)),
        }
    })
}

/// Adds the jobs tables to each database a server keeps jobs in; gives
/// each such server's database, by the server's name.
fn add_job_tables(
    program: &mut Program,
    apps: &[App],
    diagnostics: &mut Vec<Diagnostic>,
) -> HashMap<String, String> {
    let mut found = HashMap::default();
    let mut added: HashSet<String> = HashSet::default();
    for app in apps.iter().filter(|app| app.kind == AppKind::Server) {
        let Some((database, span)) = jobs_database(app) else {
            continue;
        };
        let index = program.items.iter().position(
            |item| matches!(item, Item::Database(found) if !database.is_empty() && found.name.name == database),
        );
        let Some(index) = index else {
            diagnostics.push(
                Diagnostic::error("`jobs` names the database jobs wait in", span)
                    .with_label("not a declared database")
                    .with_help("`Server(jobs = Shop)`, where `database Shop on ... { ... }` is declared; leave it out to keep jobs in memory"),
            );
            continue;
        };
        found.insert(app.name.name.clone(), database.clone());
        if !added.insert(database.clone()) {
            continue;
        }
        let module = database
            .rsplit_once('.')
            .map(|(module, _)| module.to_string());
        let full = |name: &str| match &module {
            Some(module) => format!("{module}.{name}"),
            None => name.to_string(),
        };
        let Item::Database(declared) = &mut program.items[index] else {
            unreachable!("found above");
        };
        for table in [JOB_TABLE, SCHEDULE_TABLE] {
            let name = full(table);
            let taken = declared.members.iter().any(
                |member| matches!(member, DatabaseMember::Table(found) if found.name.name == name),
            );
            if taken {
                diagnostics.push(
                    Diagnostic::error(
                        format!("jobs add a table `{table}` to this database"),
                        declared.name.span,
                    )
                    .with_label("it already has one")
                    .with_help(format!("rename your table: a server keeps its jobs in `{JOB_TABLE}` and `{SCHEDULE_TABLE}`")),
                );
                continue;
            }
            let columns: &[(&str, &str, bool)] = if table == JOB_TABLE {
                &JOB_COLUMNS
            } else {
                &SCHEDULE_COLUMNS
            };
            declared
                .members
                .push(DatabaseMember::Table(job_table(&name, columns, app.span)));
        }
    }
    found
}

fn job_table(name: &str, columns: &[(&str, &str, bool)], span: Span) -> Table {
    let identifier = |text: &str| Identifier {
        name: text.to_string(),
        span,
    };
    Table {
        name: identifier(name),
        columns: columns
            .iter()
            .map(|(field, type_name, unique)| Column {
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
            })
            .collect(),
        unique: Vec::new(),
        span,
    }
}

/// Replaces `welcome.later(...)` and `welcome.after(delay, ...)` with the
/// calls queuing the job `welcome`, its arguments read into a class (so
/// that named arguments and defaults work as in a call of the function).
struct JobCalls {
    jobs: HashSet<String>,
    /// The parameters and bindings in scope: a name of theirs is no job.
    hidden: Vec<String>,
    diagnostics: Vec<Diagnostic>,
}

impl super::visit::Visitor for JobCalls {
    fn function(&mut self, function: &mut Function) {
        let outside = self.hidden.len();
        for parameter in &function.parameters {
            if let Parameter::Named { name, .. } = parameter {
                self.hidden.push(name.name.clone());
            }
        }
        super::visit::walk_function(self, function);
        self.hidden.truncate(outside);
    }

    fn block(&mut self, block: &mut Block) {
        let outside = self.hidden.len();
        super::visit::walk_block(self, block);
        self.hidden.truncate(outside);
    }

    fn statement(&mut self, statement: &mut Statement) {
        super::visit::walk_statement(self, statement);
        if let Statement::Binding { name, .. } = statement {
            self.hidden.push(name.name.clone());
        }
    }

    fn expression(&mut self, expression: &mut Expression) {
        let outside = self.hidden.len();
        if let ExpressionKind::For { variable, .. } = &expression.kind {
            self.hidden.push(variable.name.clone());
        }
        super::visit::walk_expression(self, expression);
        self.hidden.truncate(outside);
        let ExpressionKind::Call { callee, arguments } = &mut expression.kind else {
            return;
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return;
        };
        let ExpressionKind::Name(job) = &object.kind else {
            return;
        };
        if !self.jobs.contains(job) || self.hidden.contains(job) {
            return;
        }
        let span = callee.span;
        let job = job.clone();
        let name_of = |text: String| Expression {
            kind: ExpressionKind::Name(text),
            span,
        };
        let (function, skip) = match field.name.as_str() {
            "later" => (format!("{job}#later"), 0),
            "after" => (format!("{job}#after"), 1),
            other => {
                self.diagnostics.push(
                    Diagnostic::error(format!("a job has no `{other}`"), field.span)
                        .with_label("not a way to queue it")
                        .with_help("`job.later(arguments)` queues it to run now, `job.after(delay, arguments)` after a `Duration`"),
                );
                return;
            }
        };
        if skip == 1 && arguments.first().is_none_or(|first| first.name.is_some()) {
            self.diagnostics.push(
                Diagnostic::error("`after` takes the delay first", span)
                    .with_label("no delay")
                    .with_help("`job.after(Duration.of_minutes(5), arguments)`"),
            );
            return;
        }
        let rest: Vec<Argument> = arguments.drain(skip..).collect();
        // Calls are told apart by their spans: this one starts at `later`.
        let packed = Expression {
            kind: ExpressionKind::Call {
                callee: Box::new(name_of(format!("{job}#arguments"))),
                arguments: rest,
            },
            span: Span::new(field.span.start, expression.span.end),
        };
        arguments.push(Argument {
            name: None,
            value: packed,
        });
        **callee = name_of(function);
    }
}

/// A table's full name in the module of a database.
fn module_name(database: &str, table: &str) -> String {
    match database.rsplit_once('.') {
        Some((module, _)) => format!("{module}.{table}"),
        None => table.to_string(),
    }
}

/// The databases servers keep their jobs in (`Server(jobs = Shop)`).
pub fn job_databases(program: &Program) -> Vec<String> {
    program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) if app.kind == AppKind::Server => jobs_database(app)
                .map(|(name, _)| name)
                .filter(|name| !name.is_empty()),
            _ => None,
        })
        .collect()
}

/// Adds the jobs tables to a database declared as written (short names),
/// unless it has them: what `dst migrations make` diffs.
pub fn add_job_tables_to(database: &mut Database) {
    for table in [JOB_TABLE, SCHEDULE_TABLE] {
        let taken = database.members.iter().any(
            |member| matches!(member, DatabaseMember::Table(found) if found.name.name == table),
        );
        if taken {
            continue;
        }
        let columns: &[(&str, &str, bool)] = if table == JOB_TABLE {
            &JOB_COLUMNS
        } else {
            &SCHEDULE_COLUMNS
        };
        database.members.push(DatabaseMember::Table(job_table(
            table,
            columns,
            database.name.span,
        )));
    }
}

const JOB_COLUMNS: [(&str, &str, bool); 6] = [
    ("name", "String", false),
    ("arguments", "String", false),
    ("due", "Int", false),
    ("attempts", "Int", false),
    ("failed", "Bool", false),
    ("error", "String", false),
];

const SCHEDULE_COLUMNS: [(&str, &str, bool); 2] = [("name", "String", true), ("due", "Int", false)];
