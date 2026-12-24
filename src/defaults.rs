//! Calls that leave out arguments with default values.
//!
//! `fun connect(host: String, port: Int = 80, secure: Bool = port == 443)`
//! may be called as `connect("example.com")`. The type checker records each
//! call that leaves arguments out, with the declaration it calls and which
//! arguments it gives. For each such pair this module writes a helper next
//! to the declaration that takes only the given arguments, works out the
//! others from their default values, in order, and calls the declaration
//! with all of them:
//!
//! ```text
//! fun connect#100(host: String) -> Connection {
//!     port: Int = 80
//!     secure: Bool = port == 443
//!     connect(host = host, port = port, secure = secure)
//! }
//! ```
//!
//! The call is pointed at the helper and the program is checked again. A
//! default value is therefore worked out at each call, after the arguments
//! before it, and the effect analysis and code generation see ordinary
//! functions. Field defaults work the same way, with a helper per set of
//! fields a constructor gives. Helper names contain `#`, which no name in
//! the source can, and are left out of `dst check` and `dst graph`.

use crate::checker::{self, Checked, DefaultRequest};
use crate::diagnostic::Diagnostic;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::types::DefaultsOwner;

/// Where the helpers are shown to come from.
pub const GENERATED_FILE: &str = "<defaults>";

/// Whether a function or method name is one of the helpers.
pub fn is_helper(name: &str) -> bool {
    name.contains('#')
}

/// The mask of a helper among a class's methods, and the class it was
/// written for: `10` and `text.Box` for `show#10#text.Box`, called on a
/// value, and `10` alone for `show#10`, called on the class.
fn method_helper(name: &str) -> Option<(&str, Option<&str>)> {
    let (_, rest) = name.split_once('#')?;
    let (mask, owner) = match rest.split_once('#') {
        Some((mask, owner)) => (mask, Some(owner)),
        None => (rest, None),
    };
    let is_mask = !mask.is_empty() && mask.bytes().all(|given| matches!(given, b'0' | b'1'));
    is_mask.then_some((mask, owner))
}

/// Whether a method is a helper giving default values. It is not part of
/// what its class asks of the values that fit it.
pub fn is_method_helper(name: &str) -> bool {
    method_helper(name).is_some()
}

/// The class whose default values a helper called on a value gives. The
/// helper is a method of that class alone, but runs on a value of any class
/// that fits it (`b.show()` where `b: Box`), calling the value's own `show`.
pub fn method_helper_owner(name: &str) -> Option<&str> {
    method_helper(name)?.1
}

/// Checks the program, first writing the helpers its calls need.
pub fn check(program: &mut Program, sources: &mut SourceMap) -> (Checked, Vec<Diagnostic>) {
    let mut problems = crate::stores::expand(program, sources);
    if problems.is_empty() {
        problems = crate::redis::expand(program, sources);
    }
    if problems.is_empty() {
        problems = crate::web::expand(program, sources);
    }
    if problems.is_empty() {
        problems = crate::sql::expand(program, sources);
    }
    if problems.is_empty() {
        problems = crate::arguments::expand(program, sources);
    }
    if problems.is_empty() {
        problems = crate::variants::expand(program, sources);
    }
    if !problems.is_empty() {
        let empty = Program {
            items: Vec::new(),
            private: Vec::new(),
            private_members: Vec::new(),
            sources_end: 0,
            bulk_loops: Vec::new(),
            migrations: Vec::new(),
            openapi: Vec::new(),
            page_paths: Vec::new(),
            admin_accounts: Vec::new(),
            listed_tables: Vec::new(),
            imported_names: Vec::new(),
            set_aside: Vec::new(),
            entry_end: usize::MAX,
        };
        return (checker::check_program(&empty).0, problems);
    }
    let (checked, diagnostics) = check_defaults(program, sources, None);
    if !diagnostics.is_empty() || !crate::sql::uses_databases(&checked) {
        return (checked, diagnostics);
    }
    let problems = crate::sql::fetch::rewrite(program, sources, &checked);
    if !problems.is_empty() {
        return (checked, problems);
    }
    check_defaults(program, sources, Some(checked))
}

/// Checks the program, writing the helpers for calls that leave arguments
/// out. Code written later (the JSON readers) runs it again for its own
/// calls; helpers written before are reused.
pub fn check_defaults(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::values::check(program, sources, known);
    if !diagnostics.is_empty() || checked.default_requests.is_empty() {
        return (checked, diagnostics);
    }
    let base = sources.end() + 1;
    let mut writer = Writer {
        next: base,
        helpers: HashMap::default(),
        items: Vec::new(),
        local_helpers: HashMap::default(),
    };
    let mut calls = HashMap::default();
    for request in &checked.default_requests {
        let callee = match &request.defaults.owner {
            DefaultsOwner::Local { at, .. } => checked
                .local_defaults
                .get(at)
                .map(|function| writer.local_helper(function, request)),
            _ => writer.helper(program, request),
        };
        if let Some(callee) = callee {
            calls.insert(request.span, callee);
        }
    }
    // The helpers' made-up positions belong to a file of their own, so
    // that anything reported there can still be shown.
    sources
        .files
        .push(SourceFile::new(GENERATED_FILE, " ".repeat(writer.next - base + 1)).at(base));
    program.items.append(&mut writer.items);
    crate::modules::rename_items_with_locals(
        &mut program.items,
        calls,
        std::mem::take(&mut writer.local_helpers),
    );
    checker::check_again(program, checked)
}

struct Writer {
    /// The next unused position, for the spans of written code.
    next: usize,
    /// The callee written for each declaration and set of given arguments.
    helpers: HashMap<(DefaultsOwner, Vec<bool>), String>,
    /// New top-level items.
    items: Vec<Item>,
    /// Helpers of local functions, by where the function's name starts:
    /// they are declared right after it.
    local_helpers: HashMap<usize, Vec<Function>>,
}

impl Writer {
    fn span(&mut self) -> Span {
        self.next += 1;
        Span::new(self.next - 1, self.next)
    }

    fn identifier(&mut self, name: &str) -> Identifier {
        Identifier {
            name: name.to_string(),
            span: self.span(),
        }
    }

    fn expression(&mut self, kind: ExpressionKind) -> Expression {
        Expression {
            kind,
            span: self.span(),
        }
    }

    /// What the call's callee becomes: a full name, or `.name` for a member
    /// called on a value. Writes the helper the first time.
    fn helper(&mut self, program: &mut Program, request: &DefaultRequest) -> Option<String> {
        let key = (request.defaults.owner.clone(), request.given.clone());
        if let Some(callee) = self.helpers.get(&key) {
            return Some(callee.clone());
        }
        let mask: String = request
            .given
            .iter()
            .map(|given| if *given { '1' } else { '0' })
            .collect();
        let callee = match &request.defaults.owner {
            // Never recorded: the compiler fills these in itself.
            DefaultsOwner::BuiltIn => return None,
            // Written by `local_helper`.
            DefaultsOwner::Local { .. } => return None,
            DefaultsOwner::Function(name) => {
                let function = find_function(program, name)?.clone();
                let helper_name = format!("{name}#{mask}");
                if find_function(program, &helper_name).is_some() {
                    self.helpers.insert(key, helper_name.clone());
                    return Some(helper_name);
                }
                let callee = self.expression(ExpressionKind::Name(name.clone()));
                let helper =
                    self.function_helper(&function, &helper_name, &request.given, 0, callee);
                self.items.push(Item::Function(helper));
                helper_name
            }
            DefaultsOwner::EnumFunction {
                enumeration,
                method,
            } => {
                let full = format!("{enumeration}.{method}");
                let function = find_function(program, &full)?.clone();
                let helper_method = format!("{method}#{mask}");
                // Called on `self`, which the item takes as its first
                // parameter.
                let object = self.expression(ExpressionKind::SelfValue);
                let field = self.identifier(method);
                let callee = self.expression(ExpressionKind::Field {
                    object: Box::new(object),
                    field,
                });
                let helper = self.function_helper(
                    &function,
                    &format!("{full}#{mask}"),
                    &request.given,
                    1,
                    callee,
                );
                self.items.push(Item::Function(helper));
                let span = self.span();
                for item in &mut program.items {
                    if let Item::Enum(declared) = item
                        && declared.name.name == *enumeration
                    {
                        declared.methods.push(Identifier {
                            name: helper_method.clone(),
                            span,
                        });
                    }
                }
                format!(".{helper_method}")
            }
            DefaultsOwner::Method { class, method }
            | DefaultsOwner::ClassFunction { class, method } => {
                let declared = find_class(program, class)?;
                let function = declared
                    .methods
                    .iter()
                    .find(|function| function.name.name == *method)?
                    .clone();
                let on_value = matches!(request.defaults.owner, DefaultsOwner::Method { .. });
                let helper_method = if on_value {
                    format!("{method}#{mask}#{class}")
                } else {
                    format!("{method}#{mask}")
                };
                if declared
                    .methods
                    .iter()
                    .any(|function| function.name.name == helper_method)
                {
                    let callee = format!(".{helper_method}");
                    self.helpers.insert(key, callee.clone());
                    return Some(callee);
                }
                let object = if on_value {
                    self.expression(ExpressionKind::SelfValue)
                } else {
                    self.expression(ExpressionKind::Name(class.clone()))
                };
                let field = self.identifier(method);
                let callee = self.expression(ExpressionKind::Field {
                    object: Box::new(object),
                    field,
                });
                let mut helper =
                    self.function_helper(&function, &helper_method, &request.given, 0, callee);
                // A method that does not use `self` may be called on a value
                // whose own method does.
                if on_value
                    && !helper
                        .parameters
                        .iter()
                        .any(|parameter| matches!(parameter, Parameter::SelfParameter(_)))
                {
                    let span = self.span();
                    helper.parameters.insert(0, Parameter::SelfParameter(span));
                }
                find_class_mut(program, class)?.methods.push(helper);
                format!(".{helper_method}")
            }
            DefaultsOwner::Constructor(class) => {
                let declared = find_class(program, class)?.clone();
                let helper_name = format!("{class}#{mask}");
                if find_function(program, &helper_name).is_some() {
                    self.helpers.insert(key, helper_name.clone());
                    return Some(helper_name);
                }
                let helper = self.constructor_helper(&declared, &helper_name, &request.given);
                self.items.push(Item::Function(helper));
                helper_name
            }
        };
        self.helpers.insert(key, callee.clone());
        Some(callee)
    }

    /// The helper of a function declared inside a body: a local function
    /// declared right after it, so that it sees the same bindings. (The
    /// function's own body passes every argument: the checker says so.)
    fn local_helper(&mut self, function: &Function, request: &DefaultRequest) -> String {
        let mask: String = request
            .given
            .iter()
            .map(|given| if *given { '1' } else { '0' })
            .collect();
        let name = format!("{}#{mask}", function.name.name);
        let at = function.name.span.start;
        if let Some(helpers) = self.local_helpers.get(&at)
            && helpers.iter().any(|helper| helper.name.name == name)
        {
            return name;
        }
        let callee = self.expression(ExpressionKind::Name(function.name.name.clone()));
        let helper = self.function_helper(function, &name, &request.given, 0, callee);
        self.local_helpers.entry(at).or_default().push(helper);
        name
    }

    /// A helper for `function` taking the given parameters. `skipped`
    /// leading named parameters (an enum function's `self`) are always
    /// taken and are not passed by name: `callee` already holds them.
    fn function_helper(
        &mut self,
        function: &Function,
        name: &str,
        given: &[bool],
        skipped: usize,
        callee: Expression,
    ) -> Function {
        let mut parameters = Vec::new();
        let mut statements = Vec::new();
        let mut arguments = Vec::new();
        let mut index = 0;
        for parameter in &function.parameters {
            let Parameter::Named {
                name: parameter_name,
                type_expression,
                default,
            } = parameter
            else {
                parameters.push(parameter.clone());
                continue;
            };
            let position = index;
            index += 1;
            if position < skipped {
                parameters.push(parameter.clone());
                continue;
            }
            let is_given = given.get(position - skipped).copied().unwrap_or(true);
            self.take_or_work_out(
                &parameter_name.name,
                type_expression,
                default.as_ref(),
                is_given,
                &mut parameters,
                &mut statements,
            );
            arguments.push(self.argument(&parameter_name.name));
        }
        let call = self.expression(ExpressionKind::Call {
            callee: Box::new(callee),
            arguments,
        });
        statements.push(Statement::Expression(call));
        Function {
            name: self.identifier(name),
            type_parameters: function.type_parameters.clone(),
            parameters,
            return_type: function.return_type.clone(),
            body: Block {
                statements,
                span: self.span(),
            },
            span: self.span(),
        }
    }

    /// A top-level function building `class` from the given fields.
    fn constructor_helper(&mut self, class: &Class, name: &str, given: &[bool]) -> Function {
        let mut parameters = Vec::new();
        let mut statements = Vec::new();
        let mut arguments = Vec::new();
        for (position, field) in class.fields.iter().enumerate() {
            let is_given = given.get(position).copied().unwrap_or(true);
            self.take_or_work_out(
                &field.name.name,
                &field.type_expression,
                field.default.as_ref(),
                is_given,
                &mut parameters,
                &mut statements,
            );
            arguments.push(self.argument(&field.name.name));
        }
        let callee = self.expression(ExpressionKind::Name(class.name.name.clone()));
        let call = self.expression(ExpressionKind::Call {
            callee: Box::new(callee),
            arguments,
        });
        statements.push(Statement::Expression(call));
        // `Class<T, U>`, with the class's own type parameters.
        let type_arguments = class
            .type_parameters
            .iter()
            .map(|parameter| TypeExpression {
                kind: TypeKind::Named {
                    name: parameter.name.clone(),
                    arguments: Vec::new(),
                },
                span: parameter.name.span,
            })
            .collect();
        let return_type = TypeExpression {
            kind: TypeKind::Named {
                name: class.name.clone(),
                arguments: type_arguments,
            },
            span: self.span(),
        };
        Function {
            name: self.identifier(name),
            type_parameters: class.type_parameters.clone(),
            parameters,
            return_type: Some(return_type),
            body: Block {
                statements,
                span: self.span(),
            },
            span: self.span(),
        }
    }

    /// A given value becomes a parameter of the helper; one left out is
    /// bound to its default value in the helper's body.
    fn take_or_work_out(
        &mut self,
        name: &str,
        type_expression: &TypeExpression,
        default: Option<&Expression>,
        is_given: bool,
        parameters: &mut Vec<Parameter>,
        statements: &mut Vec<Statement>,
    ) {
        match default {
            Some(default) if !is_given => {
                let span = self.span();
                statements.push(Statement::Binding {
                    name: self.identifier(name),
                    type_expression: Some(type_expression.clone()),
                    value: default.clone(),
                    span,
                });
            }
            _ => parameters.push(Parameter::Named {
                name: self.identifier(name),
                type_expression: type_expression.clone(),
                default: None,
            }),
        }
    }

    /// `name = name`
    fn argument(&mut self, name: &str) -> Argument {
        Argument {
            name: Some(self.identifier(name)),
            value: self.expression(ExpressionKind::Name(name.to_string())),
        }
    }
}

fn find_function<'a>(program: &'a Program, name: &str) -> Option<&'a Function> {
    program.items.iter().find_map(|item| match item {
        Item::Function(function) if function.name.name == name => Some(function),
        _ => None,
    })
}

fn find_class<'a>(program: &'a Program, name: &str) -> Option<&'a Class> {
    program.items.iter().find_map(|item| match item {
        Item::Class(class) if class.name.name == name => Some(class),
        _ => None,
    })
}

fn find_class_mut<'a>(program: &'a mut Program, name: &str) -> Option<&'a mut Class> {
    program.items.iter_mut().find_map(|item| match item {
        Item::Class(class) if class.name.name == name => Some(class),
        _ => None,
    })
}
