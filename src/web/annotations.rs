//! Annotations: `@logged`, `@retry(3)`, `@app.get("/users/{id}")`.
//!
//! An annotation on a function is a function too: `@retry(3) fun load()`
//! makes `load` the function `retry(original_load, 3)` gives. Several apply
//! from the innermost (written last) out. For each annotation this pass
//! writes a plain function with the annotated function's parameters, which
//! calls the wrapper with the function before it and calls what it gives:
//!
//! ```text
//! fun load#0() -> Text ! Error { ...the original body... }
//! fun load() -> Text ! Error { wrapped# = retry(load#0, 3)  wrapped#() }
//! ```
//!
//! A wrapper written for any function takes an argument pack:
//! `fun logged<Arguments, R>(handler: (...Arguments) -> R) -> (...Arguments) -> R`.
//! Each use gets a copy of the wrapper with the pack replaced by the
//! annotated function's parameter types: `...arguments: Arguments` becomes
//! one parameter per type, and `handler(...arguments)` passes each.
//!
//! Annotations naming an app (`@app.get(...)`, `@app.middleware`,
//! `@app.websocket(...)`) attach the function, as it is at that point, to
//! the app. They leave the function as it is and are collected for the
//! `web` pass.

use super::visit::{self, Visitor};
use crate::diagnostic::Diagnostic;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::tree::type_text;

/// The route methods an app has, as annotations.
pub const ROUTE_METHODS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

/// A function attached to an app by `@app.get(...)` and the others.
#[derive(Clone, Debug)]
pub struct Route {
    /// The app's full name.
    pub app: String,
    /// `GET`, `POST`...
    pub method: String,
    /// The annotation's arguments: the path first, then options.
    pub arguments: Vec<Argument>,
    /// The function the route calls.
    pub handler: String,
    /// The annotated function's own name, for the API docs.
    pub name: String,
    /// The annotated function's parameters, as written.
    pub parameters: Vec<Parameter>,
    /// What the handler gives (none: Unit).
    pub return_type: Option<TypeExpression>,
    pub span: Span,
}

/// `@app.middleware fun timing(request: Request, next: ...) -> Response`.
#[derive(Clone, Debug)]
pub struct Middleware {
    pub app: String,
    pub function: String,
    pub span: Span,
}

/// `@app.websocket("/chat") class Chat { ... }`.
#[derive(Clone, Debug)]
pub struct Socket {
    pub app: String,
    pub arguments: Vec<Argument>,
    pub class: String,
    pub span: Span,
}

/// A view attached to a page by `@app.route("/blog/{slug}")`.
#[derive(Clone, Debug)]
pub struct PageRoute {
    /// The page's full name.
    pub app: String,
    /// The annotation's arguments: the path.
    pub arguments: Vec<Argument>,
    /// The function the route calls.
    pub handler: String,
    /// The annotated function's own name, which `url_for` names.
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeExpression>,
    pub span: Span,
}

/// `@app.job(retries = 3) fun welcome(id: Int) -> () ! MailError` or
/// `@app.schedule(Every(minutes = 5)) fun sweep()`: a function run in the
/// background.
#[derive(Clone, Debug)]
pub struct Background {
    pub app: String,
    /// The annotation's arguments.
    pub arguments: Vec<Argument>,
    /// The function run, as it is at the annotation.
    pub function: String,
    /// The annotated function's own (full) name: the job's name.
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub return_type: Option<TypeExpression>,
    pub span: Span,
}

#[derive(Default, Debug)]
pub struct Collected {
    pub routes: Vec<Route>,
    pub page_routes: Vec<PageRoute>,
    pub middleware: Vec<Middleware>,
    pub sockets: Vec<Socket>,
    pub jobs: Vec<Background>,
    pub schedules: Vec<Background>,
}

/// Replaces every annotated item with plain items, and collects what is
/// attached to apps.
pub fn expand(
    program: &mut Program,
    sources: &mut SourceMap,
    apps: &HashSet<String>,
) -> (Collected, Vec<Diagnostic>) {
    let functions: HashMap<String, Function> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Function(function) => Some((function.name.name.clone(), function.clone())),
            _ => None,
        })
        .collect();
    let mut expander = Expander {
        sources,
        apps,
        functions,
        specialized: HashMap::default(),
        new_items: Vec::new(),
        collected: Collected::default(),
        diagnostics: Vec::new(),
    };
    let items = std::mem::take(&mut program.items);
    for item in items {
        match item {
            Item::Annotated(annotated) => expander.annotated(annotated),
            other => expander.new_items.push(other),
        }
    }
    program.items = expander.new_items;
    // A wrapper's pack is replaced in its copies; the wrapper itself is left
    // out (its pack has no types).
    program.items.retain(|item| match item {
        Item::Function(function) => !has_pack(function),
        _ => true,
    });
    (expander.collected, expander.diagnostics)
}

/// Whether a function declares an argument pack.
pub fn has_pack(function: &Function) -> bool {
    !pack_names(function).is_empty()
}

/// The type parameters of a function used as packs (`...Arguments`).
fn pack_names(function: &Function) -> Vec<String> {
    if function.type_parameters.is_empty() {
        return Vec::new();
    }
    struct Finder(HashSet<String>);
    impl Visitor for Finder {
        fn type_expression(&mut self, type_expression: &mut TypeExpression) {
            if let TypeKind::Pack(name) = &type_expression.kind {
                self.0.insert(name.name.clone());
            }
            visit::walk_type_expression(self, type_expression);
        }
    }
    let mut finder = Finder(HashSet::default());
    let mut copy = function.clone();
    finder.function(&mut copy);
    function
        .type_parameters
        .iter()
        .map(|parameter| parameter.name.name.clone())
        .filter(|name| finder.0.contains(name))
        .collect()
}

struct Expander<'a> {
    sources: &'a mut SourceMap,
    apps: &'a HashSet<String>,
    functions: HashMap<String, Function>,
    /// Copies of wrappers made for a list of types: (wrapper, types) -> name.
    specialized: HashMap<(String, String), String>,
    new_items: Vec<Item>,
    collected: Collected,
    diagnostics: Vec<Diagnostic>,
}

/// What an annotation is.
enum Kind {
    /// `@app.get(...)` and the other app members.
    App {
        app: String,
        member: String,
        arguments: Option<Vec<Argument>>,
    },
    /// `@name` or `@name(arguments)`.
    Wrapper {
        name: String,
        arguments: Vec<Argument>,
    },
}

impl Expander<'_> {
    /// A copy of `function` whose spans are all new: they point into a copy
    /// of its file's text, so that errors still show the code, and nothing
    /// keyed by span mixes the copy up with the original.
    fn respanned(&mut self, function: &Function) -> Function {
        let file = self.sources.file(function.span.start);
        let (name, text, old_base) = (file.name.clone(), file.text.clone(), file.base);
        let base = self.sources.end() + 1;
        self.sources
            .files
            .push(SourceFile::new(name, text).at(base));
        let mut copy = function.clone();
        Shift(base as isize - old_base as isize).function(&mut copy);
        copy
    }

    /// A run of new spans for generated code, each showing `shown`.
    fn fresh_spans(&mut self, shown: Span, count: usize) -> Vec<Span> {
        let file = self.sources.file(shown.start);
        let name = file.name.clone();
        let mut text = file.slice(shown).to_string();
        let length = text.len();
        text.push_str(&" ".repeat(count + 1));
        let base = self.sources.end() + 1;
        self.sources
            .files
            .push(SourceFile::new(name, text).at(base));
        (0..count)
            .map(|index| Span::new(base, base + length + index))
            .collect()
    }

    fn error(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    fn kind(&self, annotation: &Expression) -> Option<Kind> {
        let app_member = |callee: &Expression| match &callee.kind {
            ExpressionKind::Field { object, field } => match &object.kind {
                ExpressionKind::Name(app) if self.apps.contains(app) => {
                    Some((app.clone(), field.name.clone()))
                }
                _ => None,
            },
            _ => None,
        };
        match &annotation.kind {
            ExpressionKind::Name(name) => Some(Kind::Wrapper {
                name: name.clone(),
                arguments: Vec::new(),
            }),
            ExpressionKind::Field { .. } => {
                let (app, member) = app_member(annotation)?;
                Some(Kind::App {
                    app,
                    member,
                    arguments: None,
                })
            }
            ExpressionKind::Call { callee, arguments } => {
                if let Some((app, member)) = app_member(callee) {
                    return Some(Kind::App {
                        app,
                        member,
                        arguments: Some(arguments.clone()),
                    });
                }
                match &callee.kind {
                    ExpressionKind::Name(name) => Some(Kind::Wrapper {
                        name: name.clone(),
                        arguments: arguments.clone(),
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn annotated(&mut self, annotated: Annotated) {
        match *annotated.item {
            Item::Function(function) => self.function(annotated.annotations, function),
            Item::Class(class) => {
                for annotation in &annotated.annotations {
                    match self.kind(annotation) {
                        Some(Kind::App {
                            app,
                            member,
                            arguments: Some(arguments),
                        }) if member == "websocket" => {
                            self.collected.sockets.push(Socket {
                                app,
                                arguments,
                                class: class.name.name.clone(),
                                span: annotation.span,
                            });
                        }
                        _ => self.error(
                            Diagnostic::error(
                                "a class takes only `@app.websocket(path)`",
                                annotation.span,
                            )
                            .with_label("not a websocket route")
                            .with_help("annotations that wrap go on functions"),
                        ),
                    }
                }
                self.new_items.push(Item::Class(class));
            }
            other => self.new_items.push(other),
        }
    }

    fn function(&mut self, annotations: Vec<Expression>, mut function: Function) {
        // `@test` marks a test for `dst test` (spec item 148), `@benchmark` a
        // benchmark for `dst bench`: they leave the function as it is.
        let mut annotations = annotations;
        for (mark, command) in MARKS {
            let (marks, others): (Vec<Expression>, Vec<Expression>) = annotations
                .into_iter()
                .partition(|annotation| is_marked(annotation, mark));
            annotations = others;
            if marks.is_empty() {
                continue;
            }
            if !function.parameters.is_empty() || !function.type_parameters.is_empty() {
                self.error(
                    Diagnostic::error(format!("a {mark} takes no parameters"), function.name.span)
                        .with_label("has parameters")
                        .with_help(format!(
                            "`{command}` calls each `@{mark}` function with no arguments"
                        )),
                );
            }
            if marks.len() > 1 {
                self.error(
                    Diagnostic::error(format!("`@{mark}` is written twice"), marks[1].span)
                        .with_label("once is enough"),
                );
            }
            if annotations.is_empty() {
                self.new_items.push(Item::Function(function));
                return;
            }
        }
        if !function.type_parameters.is_empty() {
            self.error(
                Diagnostic::error(
                    "a generic function cannot have annotations",
                    function.name.span,
                )
                .with_label("generic")
                .with_help("annotate a function with concrete types that calls this one"),
            );
            self.new_items.push(Item::Function(function));
            return;
        }
        let kinds: Vec<(Expression, Option<Kind>)> = annotations
            .into_iter()
            .map(|annotation| {
                let kind = self.kind(&annotation);
                (annotation, kind)
            })
            .collect();
        let wrappers = kinds
            .iter()
            .filter(|(_, kind)| matches!(kind, Some(Kind::Wrapper { .. })))
            .count();
        let name = function.name.name.clone();
        let link_name = |index: usize| {
            if index == wrappers {
                name.clone()
            } else {
                format!("{name}#{index}")
            }
        };
        let parameters = function.parameters.clone();
        let mut current = link_name(0);
        let mut return_type = function.return_type.clone();
        function.name.name = current.clone();
        self.new_items.push(Item::Function(function.clone()));
        let mut links = 0;
        for (annotation, kind) in kinds.into_iter().rev() {
            match kind {
                None => self.error(
                    Diagnostic::error("this annotation is not a function", annotation.span)
                        .with_label("not a function or an app's member")
                        .with_help("write `@name`, `@name(arguments)` or `@app.get(path)`"),
                ),
                Some(Kind::App {
                    app,
                    member,
                    arguments,
                }) => {
                    if let ("route", Some(arguments)) = (member.as_str(), &arguments) {
                        self.collected.page_routes.push(PageRoute {
                            app,
                            arguments: arguments.clone(),
                            handler: current.clone(),
                            name: name.clone(),
                            parameters: parameters.clone(),
                            return_type: return_type.clone(),
                            span: annotation.span,
                        });
                    } else if member == "job" || member == "schedule" && arguments.is_some() {
                        let background = Background {
                            app,
                            arguments: arguments.clone().unwrap_or_default(),
                            function: current.clone(),
                            name: name.clone(),
                            parameters: parameters.clone(),
                            return_type: return_type.clone(),
                            span: annotation.span,
                        };
                        if member == "job" {
                            self.collected.jobs.push(background);
                        } else {
                            self.collected.schedules.push(background);
                        }
                    } else if member == "middleware" && arguments.is_none() {
                        self.collected.middleware.push(Middleware {
                            app,
                            function: current.clone(),
                            span: annotation.span,
                        });
                    } else if let (true, Some(arguments)) =
                        (ROUTE_METHODS.contains(&member.as_str()), arguments)
                    {
                        self.collected.routes.push(Route {
                            app,
                            method: member.to_uppercase(),
                            arguments,
                            handler: current.clone(),
                            name: name.clone(),
                            parameters: parameters.clone(),
                            return_type: return_type.clone(),
                            span: annotation.span,
                        });
                    } else {
                        let help = format!(
                            "an app's annotations are {}, `middleware`, `job(...)`, `schedule(when)`, and `websocket(path)` on a class; a page's is `route(path)`",
                            ROUTE_METHODS
                                .iter()
                                .map(|method| format!("`{method}(path)`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                        self.error(
                            Diagnostic::error(
                                format!("an app has no annotation `{member}` like this"),
                                annotation.span,
                            )
                            .with_label("not a route")
                            .with_help(help),
                        );
                    }
                }
                Some(Kind::Wrapper {
                    name: wrapper,
                    arguments,
                }) => {
                    links += 1;
                    let next = link_name(links);
                    match self.link(
                        &wrapper,
                        &arguments,
                        &annotation,
                        &current,
                        &next,
                        &function,
                        &return_type,
                    ) {
                        Some(link) => {
                            return_type = link.return_type.clone();
                            self.new_items.push(Item::Function(link));
                        }
                        None => {
                            // Keep the name defined, to avoid more errors.
                            let mut stand_in = function.clone();
                            stand_in.name.name = next.clone();
                            self.new_items.push(Item::Function(stand_in));
                        }
                    }
                    current = next;
                }
            }
        }
    }

    /// The function `next`, which applies `wrapper` to `previous`.
    #[allow(clippy::too_many_arguments)]
    fn link(
        &mut self,
        wrapper: &str,
        extra: &[Argument],
        annotation: &Expression,
        previous: &str,
        next: &str,
        original: &Function,
        return_type: &Option<TypeExpression>,
    ) -> Option<Function> {
        let span = annotation.span;
        let parameters = &original.parameters;
        let Some(declaration) = self.functions.get(wrapper).cloned() else {
            self.error(
                Diagnostic::error(
                    format!("there is no function `{wrapper}` to annotate with"),
                    span,
                )
                .with_label("not a function")
                .with_help(
                    "an annotation names a function that takes the annotated function first",
                ),
            );
            return None;
        };
        let parameter_types: Vec<TypeExpression> = parameters
            .iter()
            .filter_map(|parameter| match parameter {
                Parameter::Named {
                    type_expression, ..
                } => Some(type_expression.clone()),
                Parameter::SelfParameter(_) => None,
            })
            .collect();
        let packs = pack_names(&declaration);
        let declaration = match packs.as_slice() {
            [] => declaration,
            [pack] => self.specialize(&declaration, pack, &parameter_types),
            _ => {
                self.error(
                    Diagnostic::error(
                        "a function can have only one argument pack",
                        declaration.name.span,
                    )
                    .with_label("several packs"),
                );
                return None;
            }
        };
        let wrapped_type = match declaration.parameters.first() {
            Some(Parameter::Named {
                type_expression, ..
            }) if matches!(type_expression.kind, TypeKind::Function { .. }) => {
                type_expression.clone()
            }
            _ => {
                self.error(
                    Diagnostic::error(format!("`{wrapper}` cannot be an annotation"), span)
                        .with_label("its first parameter is not a function")
                        .with_related(declaration.name.span, "declared here")
                        .with_help("an annotation's first parameter takes the annotated function: `fun logged<Arguments, R>(handler: (...Arguments) -> R) -> (...Arguments) -> R`"),
                );
                return None;
            }
        };
        let given_return = return_type.clone().unwrap_or(TypeExpression {
            kind: TypeKind::Unit,
            span,
        });
        let actual = TypeExpression {
            kind: TypeKind::Function {
                parameters: parameter_types
                    .iter()
                    .map(|ty| FunctionTypeParameter {
                        name: None,
                        type_expression: ty.clone(),
                    })
                    .collect(),
                return_type: Box::new(given_return),
            },
            span,
        };
        let variables: Vec<String> = declaration
            .type_parameters
            .iter()
            .map(|parameter| parameter.name.name.clone())
            .collect();
        let mut bindings = HashMap::default();
        if !unify(&wrapped_type, &actual, &variables, &mut bindings) {
            self.error(
                Diagnostic::error(
                    format!(
                        "`{wrapper}` takes a `{}`, not this function's `{}`",
                        type_text(&wrapped_type),
                        type_text(&actual)
                    ),
                    span,
                )
                .with_label("does not fit")
                .with_related(declaration.name.span, "declared here"),
            );
            return None;
        }
        let gives = match &declaration.return_type {
            Some(ty) => substitute(ty, &bindings),
            None => TypeExpression {
                kind: TypeKind::Unit,
                span,
            },
        };
        let link_return = match &gives.kind {
            TypeKind::Function {
                parameters: given,
                return_type,
            } if given.len() == parameter_types.len()
                && given.iter().zip(&parameter_types).all(|(given, wanted)| {
                    type_text(&given.type_expression) == type_text(wanted)
                }) =>
            {
                (**return_type).clone()
            }
            _ => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "`{wrapper}` gives a `{}`: an annotation must give a function with the same parameters",
                            type_text(&gives)
                        ),
                        span,
                    )
                    .with_label("does not give a matching function")
                    .with_related(declaration.name.span, "declared here"),
                );
                return None;
            }
        };
        if let Some(unbound) = variables
            .iter()
            .find(|variable| mentions(&link_return, variable) && !bindings.contains_key(*variable))
        {
            self.error(
                Diagnostic::error(
                    format!("cannot tell what `{unbound}` is in `{wrapper}`"),
                    span,
                )
                .with_label("type unknown")
                .with_related(declaration.name.span, "declared here"),
            );
            return None;
        }
        let copied = self.respanned(original);
        let parameters = copied.parameters;
        let mut spans = self.fresh_spans(span, 6 + 2 * parameters.len()).into_iter();
        let mut next_span = move || spans.next().expect("enough spans");
        let mut name = |text: &str| Expression {
            kind: ExpressionKind::Name(text.to_string()),
            span: next_span(),
        };
        let mut arguments = vec![Argument {
            name: None,
            value: name(previous),
        }];
        arguments.extend(extra.iter().cloned());
        let callee = name(&declaration.name.name);
        let call_wrapper = Expression {
            span: callee.span.to(callee.span),
            kind: ExpressionKind::Call {
                callee: Box::new(callee),
                arguments,
            },
        };
        let passed: Vec<Argument> = parameters
            .iter()
            .filter_map(|parameter| match parameter {
                Parameter::Named {
                    name: parameter, ..
                } => Some(parameter.name.clone()),
                Parameter::SelfParameter(_) => None,
            })
            .map(|parameter| Argument {
                name: None,
                value: name(&parameter),
            })
            .collect();
        let binding_name = name("wrapped#");
        let wrapped = name("wrapped#");
        let call = name("");
        let body_span = name("");
        let call_wrapper = Expression {
            span: binding_name.span,
            ..call_wrapper
        };
        let body = Block {
            statements: vec![
                Statement::Binding {
                    name: Identifier {
                        name: "wrapped#".to_string(),
                        span: wrapped.span,
                    },
                    type_expression: None,
                    value: call_wrapper,
                    span: body_span.span,
                },
                Statement::Expression(Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(wrapped),
                        arguments: passed,
                    },
                    span: call.span,
                }),
            ],
            span: copied.body.span,
        };
        Some(Function {
            name: Identifier {
                name: next.to_string(),
                span: copied.name.span,
            },
            type_parameters: Vec::new(),
            parameters,
            return_type: match link_return.kind {
                TypeKind::Unit => None,
                _ => Some(link_return),
            },
            body,
            span: copied.span,
        })
    }

    /// A copy of `function` with its argument pack replaced by `types`.
    fn specialize(
        &mut self,
        function: &Function,
        pack: &str,
        types: &[TypeExpression],
    ) -> Function {
        let key = (
            function.name.name.clone(),
            types.iter().map(type_text).collect::<Vec<_>>().join(", "),
        );
        if let Some(name) = self.specialized.get(&key)
            && let Some(Item::Function(existing)) = self
                .new_items
                .iter()
                .find(|item| matches!(item, Item::Function(found) if &found.name.name == name))
        {
            return existing.clone();
        }
        let mut copy = self.respanned(function);
        copy.name.name = format!("{}#pack{}", function.name.name, self.specialized.len());
        copy.type_parameters
            .retain(|parameter| parameter.name.name != pack);
        let mut packer = Packer {
            pack: pack.to_string(),
            types: types.to_vec(),
            rest: HashSet::default(),
        };
        packer.function(&mut copy);
        self.specialized.insert(key, copy.name.name.clone());
        self.new_items.push(Item::Function(copy.clone()));
        copy
    }
}

/// Moves every span by an offset.
struct Shift(isize);

impl Visitor for Shift {
    fn span(&mut self, span: &mut Span) {
        span.start = (span.start as isize + self.0) as usize;
        span.end = (span.end as isize + self.0) as usize;
    }
}

/// Replaces an argument pack with its types.
struct Packer {
    pack: String,
    types: Vec<TypeExpression>,
    /// The names of rest parameters (`...arguments`).
    rest: HashSet<String>,
}

impl Packer {
    fn is_pack(&self, type_expression: &TypeExpression) -> bool {
        matches!(&type_expression.kind, TypeKind::Pack(name) if name.name == self.pack)
    }
}

impl Visitor for Packer {
    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        if let TypeKind::Function { parameters, .. } = &mut type_expression.kind
            && parameters
                .iter()
                .any(|parameter| self.is_pack(&parameter.type_expression))
        {
            let mut expanded = Vec::new();
            for parameter in parameters.drain(..) {
                if self.is_pack(&parameter.type_expression) {
                    expanded.extend(self.types.iter().map(|ty| FunctionTypeParameter {
                        name: None,
                        type_expression: ty.clone(),
                    }));
                } else {
                    expanded.push(parameter);
                }
            }
            *parameters = expanded;
        }
        visit::walk_type_expression(self, type_expression);
    }

    fn parameters(&mut self, parameters: &mut Vec<Parameter>) {
        let mut expanded = Vec::new();
        for parameter in parameters.drain(..) {
            match parameter {
                Parameter::Named {
                    name,
                    type_expression,
                    ..
                } if self.is_pack(&type_expression) => {
                    self.rest.insert(name.name.clone());
                    for (index, ty) in self.types.iter().enumerate() {
                        expanded.push(Parameter::Named {
                            name: Identifier {
                                name: format!("{}#{}", name.name, index + 1),
                                span: name.span,
                            },
                            type_expression: ty.clone(),
                            default: None,
                        });
                    }
                }
                other => expanded.push(other),
            }
        }
        *parameters = expanded;
        visit::walk_parameters(self, parameters);
    }

    fn arguments(&mut self, arguments: &mut Vec<Argument>) {
        let mut expanded = Vec::new();
        for argument in arguments.drain(..) {
            match &argument.value.kind {
                ExpressionKind::Spread(inner) if matches!(&inner.kind, ExpressionKind::Name(name) if self.rest.contains(name)) =>
                {
                    let ExpressionKind::Name(rest) = &inner.kind else {
                        unreachable!()
                    };
                    for index in 0..self.types.len() {
                        expanded.push(Argument {
                            name: None,
                            value: Expression {
                                kind: ExpressionKind::Name(format!("{rest}#{}", index + 1)),
                                span: argument.value.span,
                            },
                        });
                    }
                }
                _ => expanded.push(argument),
            }
        }
        *arguments = expanded;
        visit::walk_arguments(self, arguments);
    }
}

/// Matches a type written with type parameters (`variables`) against a
/// type, binding the parameters. Gives whether they match.
fn unify(
    pattern: &TypeExpression,
    actual: &TypeExpression,
    variables: &[String],
    bindings: &mut HashMap<String, TypeExpression>,
) -> bool {
    match (&pattern.kind, &actual.kind) {
        (TypeKind::Named { name, arguments }, _)
            if arguments.is_empty() && variables.contains(&name.name) =>
        {
            match bindings.get(&name.name) {
                Some(bound) => type_text(bound) == type_text(actual),
                None => {
                    bindings.insert(name.name.clone(), actual.clone());
                    true
                }
            }
        }
        (
            TypeKind::Named {
                name: pattern_name,
                arguments: pattern_arguments,
            },
            TypeKind::Named { name, arguments },
        ) => {
            pattern_name.name == name.name
                && pattern_arguments.len() == arguments.len()
                && pattern_arguments
                    .iter()
                    .zip(arguments)
                    .all(|(pattern, actual)| unify(pattern, actual, variables, bindings))
        }
        (TypeKind::Optional(pattern), TypeKind::Optional(actual)) => {
            unify(pattern, actual, variables, bindings)
        }
        (
            TypeKind::Fallible {
                success: pattern_success,
                error: pattern_error,
            },
            TypeKind::Fallible { success, error },
        ) => {
            unify(pattern_success, success, variables, bindings)
                && unify(pattern_error, error, variables, bindings)
        }
        (
            TypeKind::Intersection(pattern_left, pattern_right),
            TypeKind::Intersection(left, right),
        ) => {
            unify(pattern_left, left, variables, bindings)
                && unify(pattern_right, right, variables, bindings)
        }
        (
            TypeKind::Function {
                parameters: pattern_parameters,
                return_type: pattern_return,
            },
            TypeKind::Function {
                parameters,
                return_type,
            },
        ) => {
            pattern_parameters.len() == parameters.len()
                && pattern_parameters
                    .iter()
                    .zip(parameters)
                    .all(|(pattern, actual)| {
                        unify(
                            &pattern.type_expression,
                            &actual.type_expression,
                            variables,
                            bindings,
                        )
                    })
                && unify(pattern_return, return_type, variables, bindings)
        }
        _ => type_text(pattern) == type_text(actual),
    }
}

/// `type_expression` with bound type parameters replaced.
fn substitute(
    type_expression: &TypeExpression,
    bindings: &HashMap<String, TypeExpression>,
) -> TypeExpression {
    struct Substitute<'a>(&'a HashMap<String, TypeExpression>);
    impl Visitor for Substitute<'_> {
        fn type_expression(&mut self, type_expression: &mut TypeExpression) {
            if let TypeKind::Named { name, arguments } = &type_expression.kind
                && arguments.is_empty()
                && let Some(bound) = self.0.get(&name.name)
            {
                *type_expression = bound.clone();
                return;
            }
            visit::walk_type_expression(self, type_expression);
        }
    }
    let mut copy = type_expression.clone();
    Substitute(bindings).type_expression(&mut copy);
    copy
}

/// Whether a type mentions a name.
fn mentions(type_expression: &TypeExpression, name: &str) -> bool {
    struct Finder<'a>(&'a str, bool);
    impl Visitor for Finder<'_> {
        fn type_expression(&mut self, type_expression: &mut TypeExpression) {
            if let TypeKind::Named { name, .. } = &type_expression.kind
                && name.name == self.0
            {
                self.1 = true;
            }
            visit::walk_type_expression(self, type_expression);
        }
    }
    let mut finder = Finder(name, false);
    finder.type_expression(&mut type_expression.clone());
    finder.1
}

/// The annotations that mark a function for a command of `dst`: `@test` for
/// `dst test`, `@benchmark` for `dst bench`.
pub const MARKS: [(&str, &str); 2] = [("test", "dst test"), ("benchmark", "dst bench")];

/// Whether an annotation is `@test` or another mark, `mark`.
pub fn is_marked(annotation: &Expression, mark: &str) -> bool {
    matches!(&annotation.kind, ExpressionKind::Name(name) if name == mark)
}
