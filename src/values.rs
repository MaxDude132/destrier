//! Built-in functions and methods of built-in types used as values:
//! `items.map(print)`, `names.filter(text.contains)` (spec-questions item 80).
//!
//! The type checker records each such use with its signature. For each one
//! this module writes a small Destrier function that calls the built-in, then
//! points the use at it: a built-in function becomes the wrapper's name, and
//! `value.method` becomes the wrapper with `value` filled in first (the
//! closure form local functions are lifted to). The program is then checked
//! again with the wrappers. Generated code names the program's classes and
//! the built-ins through placeholders (`Name3`), renamed after parsing.

use crate::checker::{self, Checked, ValueRequest};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::{Argument, Expression, ExpressionKind, Identifier, Program};
use crate::types::{Shape, Type, Types};
use std::fmt::Write;

/// Where the wrappers are shown to come from.
pub const GENERATED_FILE: &str = "<built-in values>";

/// The start of every wrapper's full name, which no program can write.
pub const PREFIX: &str = "built_in.value.";

/// What a use of a built-in as a value becomes.
#[derive(Clone, Debug)]
pub enum Replacement {
    /// A built-in function: the wrapper's name.
    Name(String),
    /// `value.method`: the wrapper with `value` filled in.
    Bound(String),
    /// `value.method(arguments)`: a call of a function given `value` first,
    /// and the span for the function's name (see [`crate::failures`]).
    Lifted(String, Span),
    /// `value?`: `helper(value, class.from)?`, with spans for the call, the
    /// helper's name, `class.from` and the class's name.
    Converted {
        helper: String,
        class: String,
        spans: [Span; 4],
    },
    /// `value`: `function(value)`, with spans for the function's name and
    /// for the value inside.
    Wrapped(String, [Span; 2]),
    /// `value`: `value.method()`, with spans for the method's name and for
    /// the value inside.
    Method(String, [Span; 2]),
}

/// Checks the program, generating wrappers for the built-ins it uses as
/// values first.
pub fn check(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::failures::check_with(program, sources, known);
    if !diagnostics.is_empty() || checked.value_requests.is_empty() {
        return (checked, diagnostics);
    }
    let mut writer = Writer {
        types: &checked.types,
        source: String::new(),
        names: HashMap::default(),
        written: HashMap::default(),
    };
    let mut replacements = HashMap::default();
    let mut problems = Vec::new();
    for request in &checked.value_requests {
        match writer.wrapper(request) {
            Some(name) => {
                let replacement = if request.receiver.is_some() && !request.unbound {
                    Replacement::Bound(name)
                } else {
                    Replacement::Name(name)
                };
                replacements.insert(request.span, replacement);
            }
            None => problems.push(
                Diagnostic::error(
                    format!("`{}` cannot be used as a value here", request.name),
                    request.span,
                )
                .with_label("its types are not known here")
                .with_help("call it inside a named function and pass that function instead"),
            ),
        }
    }
    if !problems.is_empty() {
        return (checked, problems);
    }
    let base = sources.end() + 1;
    let (mut generated, errors) = parser::parse_generated_at(&writer.source, base);
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, writer.source.clone()).at(base));
    if !errors.is_empty() {
        return (checked, errors);
    }
    let names = writer.names.clone();
    crate::modules::rename_items(&mut generated.items, names, HashMap::default());
    crate::modules::replace_expressions(&mut program.items, &replacements);
    program.items.extend(generated.items);
    checker::check_again(program, checked)
}

struct Writer<'a> {
    types: &'a Types,
    source: String,
    /// Placeholder -> full name.
    names: HashMap<String, String>,
    /// Wrappers already written, by what they wrap, as full names.
    written: HashMap<String, String>,
}

impl Writer<'_> {
    /// A placeholder standing for a full name in generated code.
    fn name(&mut self, full: &str) -> String {
        if let Some((placeholder, _)) = self.names.iter().find(|(_, name)| *name == full) {
            return placeholder.clone();
        }
        let placeholder = format!("Name{}", self.names.len());
        self.names.insert(placeholder.clone(), full.to_string());
        placeholder
    }

    /// Writes the wrapper for one use (once per built-in and types), and
    /// gives its full name. `None` when a type cannot be written.
    fn wrapper(&mut self, request: &ValueRequest) -> Option<String> {
        let mut parameters = Vec::new();
        let mut arguments = Vec::new();
        if let Some(receiver) = &request.receiver {
            parameters.push(format!("receiver: {}", self.type_text(receiver)?));
        }
        for (name, ty) in &request.parameters {
            parameters.push(format!("{name}: {}", self.type_text(ty)?));
            arguments.push(name.clone());
        }
        let result = match &request.return_type {
            Type::Unit | Type::Never => String::new(),
            other => format!(" -> {}", self.type_text(other)?),
        };
        let callee = match &request.receiver {
            Some(_) => format!("receiver.{}", request.name),
            None => self.name(&request.name),
        };
        let body = format!("{callee}({})", arguments.join(", "));
        let key = format!("{}|{}|{body}", parameters.join(", "), result);
        if let Some(full) = self.written.get(&key) {
            return Some(full.clone());
        }
        let full = format!("{PREFIX}{}", self.written.len());
        let placeholder = self.name(&full);
        writeln!(
            self.source,
            "fun {placeholder}({}){result} {{\n    {body}\n}}\n",
            parameters.join(", ")
        )
        .expect("writing to a string");
        self.written.insert(key, full.clone());
        Some(full)
    }

    /// The type as written in Destrier, or `None` for types that have no
    /// written form (type parameters, `none`, `Never`).
    fn type_text(&mut self, ty: &Type) -> Option<String> {
        Some(match ty {
            Type::Int => "Int".to_string(),
            Type::Float => "Float".to_string(),
            Type::Bool => "Bool".to_string(),
            Type::String => "String".to_string(),
            Type::Bytes => "Bytes".to_string(),
            Type::Unit => "Unit".to_string(),
            Type::List(item) => format!("List<{}>", self.type_text(item)?),
            Type::Generator(item) => format!("Generator<{}>", self.type_text(item)?),
            Type::Set(item) => format!("Set<{}>", self.type_text(item)?),
            Type::Map(key, value) => {
                format!("Map<{}, {}>", self.type_text(key)?, self.type_text(value)?)
            }
            Type::Optional(inner) => match **inner {
                Type::Fallible(..) | Type::Function(_) => format!("({})?", self.type_text(inner)?),
                _ => format!("{}?", self.type_text(inner)?),
            },
            Type::Fallible(success, error) => {
                let success_text = self.type_text(success)?;
                let success_text = match **success {
                    Type::Function(_) => format!("({success_text})"),
                    _ => success_text,
                };
                format!("{success_text} ! {}", self.type_text(error)?)
            }
            Type::Class(id) => {
                let info = &self.types.classes[*id];
                match info.instance_of.clone() {
                    Some((template, arguments)) => {
                        let name = self.types.classes[template].name.clone();
                        let mut texts = Vec::new();
                        for argument in &arguments {
                            texts.push(self.type_text(argument)?);
                        }
                        format!("{}<{}>", self.name(&name), texts.join(", "))
                    }
                    None if info.type_parameters.is_empty() => {
                        let name = info.name.clone();
                        self.name(&name)
                    }
                    None => return None,
                }
            }
            Type::Enum(id) => {
                let info = &self.types.enums[*id];
                match info.instance_of.clone() {
                    Some((template, arguments)) => {
                        let name = self.types.enums[template].name.clone();
                        let mut texts = Vec::new();
                        for argument in &arguments {
                            texts.push(self.type_text(argument)?);
                        }
                        format!("{}<{}>", self.name(&name), texts.join(", "))
                    }
                    None if info.type_parameters.is_empty() => {
                        let name = info.name.clone();
                        self.name(&name)
                    }
                    None => return None,
                }
            }
            Type::Shape(shape) => self.shape_text(shape)?,
            Type::Function(signature) => {
                let mut texts = Vec::new();
                for (_, parameter) in &signature.parameters {
                    texts.push(self.type_text(parameter)?);
                }
                format!(
                    "({}) -> {}",
                    texts.join(", "),
                    self.type_text(&signature.return_type)?
                )
            }
            Type::Parameter(_) | Type::None | Type::Never | Type::Error => return None,
        })
    }

    /// A shape written out in full: `{ name: String, fun to_string() -> String }`.
    fn shape_text(&mut self, shape: &Shape) -> Option<String> {
        let mut members = Vec::new();
        for (name, ty) in &shape.fields {
            members.push(format!("{name}: {}", self.type_text(ty)?));
        }
        for method in &shape.methods {
            let mut parameters = Vec::new();
            for (name, ty) in &method.parameters {
                parameters.push(format!("{name}: {}", self.type_text(ty)?));
            }
            let result = match &method.return_type {
                Type::Unit => String::new(),
                other => format!(" -> {}", self.type_text(other)?),
            };
            members.push(format!(
                "fun {}({}){result}",
                method.name,
                parameters.join(", ")
            ));
        }
        Some(format!("{{ {} }}", members.join(", ")))
    }
}

/// The expression a use becomes, given the use itself.
pub fn replaced(kind: &ExpressionKind, replacement: &Replacement) -> Option<ExpressionKind> {
    match (replacement, kind) {
        (Replacement::Name(name), _) => Some(ExpressionKind::Name(name.clone())),
        (Replacement::Wrapped(function, [name, value]), _) => Some(ExpressionKind::Call {
            callee: Box::new(Expression {
                kind: ExpressionKind::Name(function.clone()),
                span: *name,
            }),
            arguments: vec![Argument {
                name: None,
                value: Expression {
                    kind: kind.clone(),
                    span: *value,
                },
            }],
        }),
        (Replacement::Method(method, [name, value]), _) => Some(ExpressionKind::Call {
            callee: Box::new(Expression {
                kind: ExpressionKind::Field {
                    object: Box::new(Expression {
                        kind: kind.clone(),
                        span: *value,
                    }),
                    field: Identifier {
                        name: method.clone(),
                        span: *name,
                    },
                },
                span: *name,
            }),
            arguments: Vec::new(),
        }),
        (Replacement::Bound(function), ExpressionKind::Field { object, .. }) => {
            Some(ExpressionKind::Partial {
                function: function.clone(),
                captured: vec![(**object).clone()],
            })
        }
        (Replacement::Lifted(function, span), ExpressionKind::Call { callee, arguments }) => {
            let ExpressionKind::Field { object, .. } = &callee.kind else {
                return None;
            };
            let mut all = vec![Argument {
                name: None,
                value: (**object).clone(),
            }];
            all.extend(arguments.iter().cloned());
            Some(ExpressionKind::Call {
                callee: Box::new(Expression {
                    kind: ExpressionKind::Name(function.clone()),
                    span: *span,
                }),
                arguments: all,
            })
        }
        (
            Replacement::Converted {
                helper,
                class,
                spans: [call, name, from, class_name],
            },
            ExpressionKind::PassUp(inner, operator),
        ) => {
            let change = Expression {
                kind: ExpressionKind::Field {
                    object: Box::new(Expression {
                        kind: ExpressionKind::Name(class.clone()),
                        span: *class_name,
                    }),
                    field: Identifier {
                        name: "from".to_string(),
                        span: *from,
                    },
                },
                span: *from,
            };
            Some(ExpressionKind::PassUp(
                Box::new(Expression {
                    kind: ExpressionKind::Call {
                        callee: Box::new(Expression {
                            kind: ExpressionKind::Name(helper.clone()),
                            span: *name,
                        }),
                        arguments: vec![
                            Argument {
                                name: None,
                                value: (**inner).clone(),
                            },
                            Argument {
                                name: None,
                                value: change,
                            },
                        ],
                    },
                    span: *call,
                }),
                *operator,
            ))
        }
        _ => None,
    }
}
