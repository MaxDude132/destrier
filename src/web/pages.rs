//! Pages with routes: `app = Page(...)` of the `browser` module, and the
//! views attached to it with `@app.route("/blog/{slug}")`.
//!
//! For each route this writes two functions. The first reads the route's
//! values from a `browser.Location` (its `{name}` parts, then the query for
//! the other parameters) and calls the view, or gives none when a value
//! does not fit its type (`abc` for an `Int`):
//!
//! ```text
//! fun page#route1(state: Blog, location: browser.Location) -> Html<Msg>? {
//!     slug = location.params.get("slug") ?? ""
//!     post(state, slug = slug)
//! }
//! ```
//!
//! The second gives the route's URL from its values, and each
//! `url_for(post, slug = "x")` calls it: `page#url1(slug = "x")`, so the
//! checker checks the values' types; a missing `{name}` or a name the route
//! does not have is reported here. The app's declaration becomes the plain
//! binding it was, with `routes = [browser.PageRoute(path, page#route1)]`
//! added, and the paths are kept in [`Program::page_paths`] for a server
//! that builds the page in.

use super::annotations::{Collected, PageRoute};
use super::generate::{basic_kind, escape, path_literal};
use super::visit::{self, Visitor};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::tree::type_text;
use std::fmt::Write;

/// Where the generated code is shown to come from.
pub const GENERATED_FILE: &str = "<pages>";

/// A route's reading function, with the types of its page.
struct Written {
    path: String,
    /// The reading function's full name.
    function: String,
    /// The page's state and message types, as text.
    state: String,
    message: String,
}

/// What `url_for` needs of a route.
struct RouteUrl {
    /// The function giving the route's URL.
    function: String,
    /// The `{name}` parts of its path.
    path_names: Vec<String>,
    /// Every parameter after the state.
    parameters: Vec<String>,
    path: String,
}

/// Expands the page apps and their routes. The apps are taken out of the
/// program's items (as bindings again); `collected` keeps only what belongs
/// to servers.
pub fn expand(
    program: &mut Program,
    sources: &mut SourceMap,
    collected: &mut Collected,
) -> Vec<Diagnostic> {
    let pages: HashSet<String> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) if app.kind == AppKind::Page => Some(app.name.name.clone()),
            _ => None,
        })
        .collect();
    // An app of the `ui` module has routes showing widgets; a `browser`
    // page, routes showing HTML.
    let route_classes: HashMap<String, &'static str> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) if app.kind == AppKind::Page => {
                let widgets =
                    matches!(&app.callee.kind, ExpressionKind::Name(name) if name == "ui.App");
                Some((
                    app.name.name.clone(),
                    if widgets {
                        "ui.Route"
                    } else {
                        "browser.PageRoute"
                    },
                ))
            }
            _ => None,
        })
        .collect();
    let mut generator = Generator {
        source: String::new(),
        names: HashMap::default(),
        count: 0,
        defaults: Vec::new(),
        diagnostics: Vec::new(),
    };
    // What is attached to the wrong kind of app.
    let page_routes = std::mem::take(&mut collected.page_routes);
    for route in &page_routes {
        if !pages.contains(&route.app) {
            generator.error(
                Diagnostic::error("`route` attaches a view to a page", route.span)
                    .with_label("not a page")
                    .with_help(
                        "a server's routes are `@app.get(path)`, `@app.post(path)`...; \
                         `@app.route(path)` is for `app = App(...)` of the `ui` module",
                    ),
            );
        }
    }
    let page_help = "a page's annotation is `@app.route(path)`, on a function giving its view";
    for (app, span) in collected
        .routes
        .iter()
        .map(|route| (&route.app, route.span))
        .chain(
            collected
                .middleware
                .iter()
                .map(|each| (&each.app, each.span)),
        )
        .chain(collected.sockets.iter().map(|each| (&each.app, each.span)))
    {
        if pages.contains(app) {
            generator.diagnostics.push(
                Diagnostic::error("a page takes only `@app.route(path)`", span)
                    .with_label("a server's annotation")
                    .with_help(page_help),
            );
        }
    }
    if pages.is_empty() {
        return generator.diagnostics;
    }

    // Each page's routes.
    let mut routes_of: HashMap<String, Vec<Written>> = HashMap::default();
    let mut urls: HashMap<String, RouteUrl> = HashMap::default();
    let mut seen: HashMap<(String, String), Span> = HashMap::default();
    for route in page_routes
        .iter()
        .filter(|route| pages.contains(&route.app))
    {
        let Some((written, url)) = generator.route(route) else {
            continue;
        };
        let path = written.path.clone();
        if seen
            .insert((route.app.clone(), path.clone()), route.span)
            .is_some()
        {
            generator.error(
                Diagnostic::error(format!("two views for the path `{path}`"), route.span)
                    .with_label("a second route with this path")
                    .with_help("each path of a page shows one view"),
            );
            continue;
        }
        routes_of
            .entry(route.app.clone())
            .or_default()
            .push(written);
        urls.entry(route.name.clone()).or_insert(url);
        if !program.page_paths.contains(&path) {
            program.page_paths.push(path);
        }
    }

    // `url_for(post, slug = ...)` calls the route's URL function.
    let mut rewriter = UrlFor {
        routes: urls,
        diagnostics: Vec::new(),
    };
    for item in &mut program.items {
        visit::walk_item(&mut rewriter, item);
    }
    generator.diagnostics.append(&mut rewriter.diagnostics);

    // The apps become bindings again, with their routes.
    for item in &mut program.items {
        let Item::App(app) = item else { continue };
        if app.kind != AppKind::Page {
            continue;
        }
        let mut arguments = app.arguments.clone();
        let routes = routes_of.remove(&app.name.name).unwrap_or_default();
        if !routes.is_empty() {
            if let Some(given) = arguments.iter().find(|argument| {
                argument
                    .name
                    .as_ref()
                    .is_some_and(|name| name.name == "routes")
            }) {
                generator.diagnostics.push(
                    Diagnostic::error(
                        "a page's routes come from its `@app.route` views",
                        given.value.span,
                    )
                    .with_label("given by hand")
                    .with_help("leave `routes` out: the compiler fills it in"),
                );
            }
            // Not the span of the app's call: calls are told apart by span.
            let span = app.name.span;
            let class = route_classes
                .get(&app.name.name)
                .copied()
                .unwrap_or("browser.PageRoute");
            match generator.routes_function(&routes, class) {
                Some(function) => arguments.push(Argument {
                    name: Some(Identifier {
                        name: "routes".to_string(),
                        span,
                    }),
                    value: Expression {
                        kind: ExpressionKind::Call {
                            callee: Box::new(name_expression(&function, span)),
                            arguments: Vec::new(),
                        },
                        span,
                    },
                }),
                None => continue,
            }
        }
        *item = Item::Statement(Statement::Binding {
            name: app.name.clone(),
            type_expression: None,
            value: Expression {
                kind: ExpressionKind::Call {
                    callee: Box::new(app.callee.clone()),
                    arguments,
                },
                span: app.span,
            },
            span: app.span,
        });
    }

    let mut diagnostics = std::mem::take(&mut generator.diagnostics);
    if !diagnostics.is_empty() || generator.source.is_empty() {
        return diagnostics;
    }
    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_program_at(&generator.source, base);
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
    for function in generator.defaults.drain(..) {
        program.items.push(Item::Function(function));
    }
    diagnostics
}

fn name_expression(name: &str, span: Span) -> Expression {
    Expression {
        kind: ExpressionKind::Name(name.to_string()),
        span,
    }
}

/// The `{name}` parts of a path, in order.
fn path_names(path: &str) -> Vec<String> {
    path.split('/')
        .filter_map(|part| {
            part.strip_prefix('{')
                .and_then(|rest| rest.strip_suffix('}'))
                .map(str::to_string)
        })
        .collect()
}

struct Generator {
    source: String,
    /// Placeholder -> full name.
    names: HashMap<String, String>,
    count: usize,
    /// Functions giving the default values of query parameters.
    defaults: Vec<Function>,
    diagnostics: Vec<Diagnostic>,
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

    /// Writes a route's two functions: gives its path, the reading
    /// function's full name and what `url_for` needs.
    /// Writes the function giving a page's routes; gives its full name.
    fn routes_function(&mut self, routes: &[Written], class: &str) -> Option<String> {
        let first = routes.first()?;
        self.count += 1;
        let full = format!("page#routes{}", self.count);
        let placeholder = self.name(&full);
        let route_class = self.name(class);
        let mut items = String::new();
        for route in routes {
            let function = self.name(&route.function);
            let _ = writeln!(
                items,
                "        {route_class}(\"{}\", {function}),",
                escape(&route.path)
            );
        }
        let _ = write!(
            self.source,
            "fun {placeholder}() -> List<{route_class}<{}, {}>> {{\n    [\n{items}    ]\n}}\n\n",
            first.state, first.message
        );
        Some(full)
    }

    fn route(&mut self, route: &PageRoute) -> Option<(Written, RouteUrl)> {
        let path_argument = match route.arguments.as_slice() {
            [argument] if argument.name.is_none() => argument,
            _ => {
                self.error(
                    Diagnostic::error("a page route takes its path only", route.span)
                        .with_label("not just a path")
                        .with_help("write `@app.route(\"/blog/{slug}\")`"),
                );
                return None;
            }
        };
        let Some(path) = path_literal(&path_argument.value) else {
            self.error(
                Diagnostic::error("a route's path is a plain string", path_argument.value.span)
                    .with_label("not a plain string")
                    .with_help("`{name}` parts name the view's parameters: `\"/blog/{slug}\"`"),
            );
            return None;
        };
        if !path.starts_with('/') {
            self.error(
                Diagnostic::error("a route's path starts with `/`", path_argument.value.span)
                    .with_label("a relative path")
                    .with_help(format!("write `\"/{path}\"`")),
            );
            return None;
        }
        let names = path_names(&path);
        let parameters: Vec<(&Identifier, &TypeExpression, Option<&Expression>)> = route
            .parameters
            .iter()
            .filter_map(|parameter| match parameter {
                Parameter::Named {
                    name,
                    type_expression,
                    default,
                } => Some((name, type_expression, default.as_ref())),
                Parameter::SelfParameter(_) => None,
            })
            .collect();
        let Some(((_, state_type, _), rest)) = parameters.split_first() else {
            self.error(
                Diagnostic::error("a route's view takes the page's state first", route.span)
                    .with_label("no parameters")
                    .with_help("write `fun post(blog: Blog, slug: String) -> Html<Msg>`"),
            );
            return None;
        };
        let Some(return_type) = &route.return_type else {
            self.error(
                Diagnostic::error("a route's view gives the page's HTML", route.span)
                    .with_label("gives nothing")
                    .with_help("write `-> Html<Msg>` after its parameters"),
            );
            return None;
        };
        for name in &names {
            if !rest
                .iter()
                .any(|(parameter, _, _)| short(&parameter.name) == name)
            {
                self.error(
                    Diagnostic::error(
                        format!("the path's `{{{name}}}` is no parameter of the view"),
                        path_argument.value.span,
                    )
                    .with_label("not a parameter")
                    .with_help(format!(
                        "add `{name}: String` (or `Int`, `Float`, `Bool`, `Uuid`) to the view's parameters"
                    )),
                );
                return None;
            }
        }

        self.count += 1;
        let index = self.count;
        let wrapper_full = format!("page#route{index}");
        let url_full = format!("page#url{index}");
        let wrapper = self.name(&wrapper_full);
        let url = self.name(&url_full);
        let location = self.name("browser.Location");
        let part = self.name("browser.url_part");
        let query = self.name("browser.url_query");
        let handler = self.name(&route.handler);

        let mut reads = String::new();
        let mut call_arguments = Vec::new();
        let mut url_parameters = Vec::new();
        let mut url_query = Vec::new();
        let mut parameter_names = Vec::new();
        let mut good = true;
        // A last part `{name}` taken as `List<String>`: the rest of the path,
        // one part or more. Kept as `{name...}` in the path the browser and
        // the server match.
        let last_name = path
            .split('/')
            .rfind(|segment| !segment.is_empty())
            .and_then(|last| last.strip_prefix('{'))
            .and_then(|rest| rest.strip_suffix('}'));
        let mut rest_part = None;
        for (parameter, type_expression, _) in rest {
            let name = short(&parameter.name);
            if let Some((kind, optional, true)) = basic_kind(type_expression)
                && names.iter().any(|part| part == name)
            {
                if Some(name) == last_name && kind == "string" && !optional {
                    rest_part = Some(name.to_string());
                } else {
                    self.error(
                            Diagnostic::error(
                                format!("the path's `{{{name}}}` is one part"),
                                type_expression.span,
                            )
                            .with_label("a list")
                            .with_help("only the path's last part takes the rest of the path, as `List<String>`"),
                        );
                    return None;
                }
            }
        }
        let matched_path = match &rest_part {
            Some(name) => format!(
                "{}{{{name}...}}",
                &path[..path.rfind(&format!("{{{name}}}")).unwrap_or(path.len())]
            ),
            None => path.clone(),
        };
        for (parameter, type_expression, default) in rest {
            let name = short(&parameter.name).to_string();
            parameter_names.push(name.clone());
            let Some((kind, optional, list)) = basic_kind(type_expression) else {
                self.error(
                    Diagnostic::error(format!("a route's `{name}` is read from the URL"), type_expression.span)
                        .with_label("not a text, number or Bool")
                        .with_help("a view's values are `String`, `Int`, `Float`, `Bool` or `Uuid` (optional in the query); keep anything else in the page's state"),
                );
                good = false;
                continue;
            };
            let type_shown = type_text(type_expression);
            let in_path = names.contains(&name);
            if rest_part.as_deref() == Some(name.as_str()) {
                let decode = self.name("browser.url_decode");
                let _ = writeln!(
                    reads,
                    "    {name} = (location.params.get(\"{}\") ?? \"\").split(\"/\").map({decode})",
                    escape(&name)
                );
                url_parameters.push(format!("{name}: {type_shown}"));
                call_arguments.push(format!("{name} = {name}"));
                continue;
            }
            if list || (in_path && (optional || default.is_some())) {
                self.error(
                    Diagnostic::error(
                        if list {
                            format!("a route's `{name}` cannot be a list")
                        } else {
                            format!("the path's `{{{name}}}` is always there")
                        },
                        type_expression.span,
                    )
                    .with_label(if list { "a list" } else { "optional" })
                    .with_help(if list {
                        "a route's values are one `String`, `Int`, `Float`, `Bool` or `Uuid` each; only the path's last part takes the rest of the path, as `List<String>`"
                    } else {
                        "a path part is one plain value; values that may be left out go in the query"
                    }),
                );
                good = false;
                continue;
            }
            let uuid = if kind == "uuid" {
                self.name("uuid.Uuid")
            } else {
                String::new()
            };
            if in_path {
                let given = format!("(location.params.get(\"{}\") ?? \"\")", escape(&name));
                let _ = writeln!(reads, "    {name} = {}", convert(kind, &given, &uuid));
                url_parameters.push(format!("{name}: {type_shown}"));
            } else {
                let absent = if optional {
                    "none".to_string()
                } else if let Some(default) = default {
                    let full = format!("page#route{index}#default{}", url_parameters.len() + 1);
                    let placeholder = self.name(&full);
                    let mut value_type = (*type_expression).clone();
                    value_type.span = default.span;
                    self.defaults.push(Function {
                        name: Identifier {
                            name: full,
                            span: default.span,
                        },
                        type_parameters: Vec::new(),
                        parameters: Vec::new(),
                        return_type: Some(value_type),
                        body: Block {
                            statements: vec![Statement::Expression((*default).clone())],
                            span: default.span,
                        },
                        span: default.span,
                    });
                    format!("{placeholder}()")
                } else {
                    "return none".to_string()
                };
                let _ = writeln!(
                    reads,
                    "    {name}: {type_shown} = match location.query.get(\"{}\") {{\n        none => {absent}\n        given => {}\n    }}",
                    escape(&name),
                    convert(kind, "given", &uuid),
                );
                // In the URL: left out when none.
                if optional || default.is_some() {
                    let inner = match &type_expression.kind {
                        TypeKind::Optional(inner) => type_text(inner),
                        _ => type_shown.clone(),
                    };
                    url_parameters.push(format!("{name}: {inner}? = none"));
                    url_query.push(format!(
                        "\"{}\" -> (match {name} {{\n            none => none\n            found => \"{{found}}\"\n        }})",
                        escape(&name)
                    ));
                } else {
                    url_parameters.push(format!("{name}: {type_shown}"));
                    url_query.push(format!("\"{}\" -> shown(\"{{{name}}}\")", escape(&name)));
                }
            }
            call_arguments.push(format!("{name} = {name}"));
        }
        if !good {
            return None;
        }
        let state_shown = type_text(state_type);
        let return_shown = type_text(return_type);
        let _ = write!(
            self.source,
            "fun {wrapper}(state: {state_shown}, location: {location}) -> {return_shown}? {{\n{reads}    {handler}(state{})\n}}\n\n",
            call_arguments
                .iter()
                .map(|argument| format!(", {argument}"))
                .collect::<String>()
        );
        // The URL: each part of the path, then the query.
        let mut url_text = String::new();
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            url_text.push('/');
            match segment
                .strip_prefix('{')
                .and_then(|rest| rest.strip_suffix('}'))
            {
                Some(name) if rest_part.as_deref() == Some(name) => {
                    // Each part encoded, joined by `/`.
                    let _ = write!(url_text, "{{{name}.map({part}).join(\"/\")}}");
                }
                Some(name) => {
                    let _ = write!(url_text, "{{{part}(\"{{{name}}}\")}}");
                }
                None => url_text.push_str(&escape(segment)),
            }
        }
        if url_text.is_empty() {
            url_text.push('/');
        }
        let query_text = if url_query.is_empty() {
            String::new()
        } else {
            format!(
                "    fun shown(value: String) -> String? {{\n        value\n    }}\n    pairs: List<Pair<String, String?>> = [\n        {},\n    ]\n",
                url_query.join(",\n        ")
            )
        };
        let query_call = if url_query.is_empty() {
            String::new()
        } else {
            format!(" + {query}(pairs)")
        };
        let _ = write!(
            self.source,
            "fun {url}({}) -> String {{\n{query_text}    \"{url_text}\"{query_call}\n}}\n\n",
            url_parameters.join(", ")
        );
        // `Html<Msg>`: its message type.
        let message = match &return_type.kind {
            TypeKind::Named { arguments, .. } if arguments.len() == 1 => type_text(&arguments[0]),
            _ => {
                self.error(
                    Diagnostic::error("a route's view gives the page's HTML", return_type.span)
                        .with_label("not `Html<...>`")
                        .with_help("write `-> Html<Msg>`"),
                );
                return None;
            }
        };
        Some((
            Written {
                path: matched_path,
                function: wrapper_full,
                state: state_shown,
                message,
            },
            RouteUrl {
                function: url_full,
                path_names: names,
                parameters: parameter_names,
                path,
            },
        ))
    }
}

/// A text (`given`) read as a value of `kind`; `return none` when it is
/// not one.
fn convert(kind: &str, given: &str, uuid: &str) -> String {
    match kind {
        "uuid" => format!(
            "match {uuid}.parse({given}) {{\n        Failure(_) => return none\n        found => found\n    }}"
        ),
        "int" => format!(
            "match {given}.to_int() {{\n        none => return none\n        found => found\n    }}"
        ),
        "float" => format!(
            "match {given}.to_float() {{\n        none => return none\n        found => found\n    }}"
        ),
        "bool" => format!(
            "match {given} {{\n        \"true\" => true\n        \"false\" => false\n        _ => return none\n    }}"
        ),
        _ => given.to_string(),
    }
}

fn short(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Points each `url_for(route, ...)` at the route's URL function.
struct UrlFor {
    /// By the route function's full name.
    routes: HashMap<String, RouteUrl>,
    diagnostics: Vec<Diagnostic>,
}

impl Visitor for UrlFor {
    fn expression(&mut self, expression: &mut Expression) {
        visit::walk_expression(self, expression);
        let span = expression.span;
        let ExpressionKind::Call { callee, arguments } = &mut expression.kind else {
            return;
        };
        let ExpressionKind::Name(called) = &callee.kind else {
            return;
        };
        if called != "browser.url_for" {
            return;
        }
        let Some((first, rest)) = arguments.split_first() else {
            return;
        };
        let target = match (&first.name, &first.value.kind) {
            (None, ExpressionKind::Name(target)) => target.clone(),
            _ => {
                self.diagnostics.push(
                    Diagnostic::error("`url_for` takes a route's view first", first.value.span)
                        .with_label("not the name of a view")
                        .with_help("write `url_for(post, slug = \"hello\")` for `@app.route(\"/blog/{slug}\") fun post(...)`"),
                );
                return;
            }
        };
        let Some(route) = self.routes.get(&target) else {
            self.diagnostics.push(
                Diagnostic::error(
                    format!("`{}` is not a page route", short(&target)),
                    first.value.span,
                )
                .with_label("no `@app.route` on it")
                .with_help("`url_for` gives the URL of a function annotated `@app.route(path)`"),
            );
            return;
        };
        let mut given = Vec::new();
        for argument in rest {
            match &argument.name {
                None => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            "`url_for` takes the route's values by name",
                            argument.value.span,
                        )
                        .with_label("no name")
                        .with_help(format!(
                            "write them as `name = value`; `{}` takes {}",
                            route.path,
                            if route.parameters.is_empty() {
                                "none".to_string()
                            } else {
                                route
                                    .parameters
                                    .iter()
                                    .map(|name| format!("`{name}`"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            }
                        )),
                    );
                    return;
                }
                Some(name) => {
                    if !route.parameters.contains(&name.name) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!("the route `{}` has no value `{}`", route.path, name.name),
                                name.span,
                            )
                            .with_label("not one of the view's parameters")
                            .with_help(format!(
                                "its values are {}",
                                if route.parameters.is_empty() {
                                    "none".to_string()
                                } else {
                                    route
                                        .parameters
                                        .iter()
                                        .map(|name| format!("`{name}`"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                }
                            )),
                        );
                        return;
                    }
                    given.push(name.name.clone());
                }
            }
        }
        let missing: Vec<&String> = route
            .path_names
            .iter()
            .filter(|name| !given.contains(name))
            .collect();
        if !missing.is_empty() {
            self.diagnostics.push(
                Diagnostic::error(
                    format!(
                        "the URL of `{}` needs {}",
                        route.path,
                        missing
                            .iter()
                            .map(|name| format!("`{name}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    span,
                )
                .with_label("a part of the path left out")
                .with_help(format!(
                    "give it by name: `url_for({}, {} = ...)`",
                    short(&target),
                    missing[0]
                )),
            );
            return;
        }
        callee.kind = ExpressionKind::Name(route.function.clone());
        arguments.remove(0);
    }
}
