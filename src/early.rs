//! Reading the last fields of an object before handing it on.
//!
//! ```text
//! first = emit(left, code)
//! second = emit(right, first)
//! second.append(first.value)
//! ```
//!
//! `first` is handed to `emit` for the last time as a whole, but it is still
//! needed for `first.value`. It would keep all of its fields until then, so
//! that `emit` would find its list held twice, and copy it to add to it
//! (see codegen/reuse.rs): a program handing on what it builds this way
//! would copy it at each step. This pass, before code generation, reads such
//! fields first, as if the program had been written
//!
//! ```text
//! first = emit(left, code)
//! first#value = first.value
//! second = emit(right, first)
//! second.append(first#value)
//! ```
//!
//! Values never change, so reading a field early gives the same value, and
//! nothing a program can observe changes. Local functions were taken out
//! before ([`crate::lift`]), so every read of a name is in sight.

use crate::checker::Checked;
use crate::source::Span;
use crate::stable::HashMap;
use crate::syntax::*;
use crate::types::{ClassId, Type};
use crate::web::visit::{self, Visitor};

/// Between the names of an object and of its field, in the name of what is
/// read early.
const READ_EARLY: &str = "#early#";

/// Whether this pass wrote a statement: it is on no line of the program, so
/// `dst coverage` does not count it.
pub fn is_read_early(statement: &Statement) -> bool {
    matches!(statement, Statement::Binding { name, .. } if name.name.contains(READ_EARLY))
}

/// Rewrites the bodies of a checked program.
pub fn read_early(program: &mut Program, checked: &mut Checked) {
    // The debugger shows every binding whole, as the program has it.
    if crate::probes::mode() == Some(crate::probes::Mode::Debug) {
        return;
    }
    let mut reader = Reader {
        checked,
        types: Vec::new(),
    };
    for item in &mut program.items {
        match item {
            Item::Function(function) => reader.function(function),
            Item::Class(class) => {
                for method in &mut class.methods {
                    reader.function(method);
                }
            }
            _ => {}
        }
    }
    let types = reader.types;
    checked.expression_types.extend(types);
}

struct Reader<'a> {
    checked: &'a Checked,
    /// The types of the expressions written here.
    types: Vec<(Span, Type)>,
}

impl Visitor for Reader<'_> {
    fn function(&mut self, function: &mut Function) {
        // Each with the name of its type, `None` for `self`.
        let names: Vec<(String, Option<String>)> = function
            .parameters
            .iter()
            .filter_map(|parameter| match parameter {
                Parameter::SelfParameter(_) => Some(("self".to_string(), None)),
                Parameter::Named {
                    name,
                    type_expression,
                    ..
                } => match &type_expression.kind {
                    TypeKind::Named { name: class, .. } => {
                        Some((name.name.clone(), Some(class.name.clone())))
                    }
                    _ => None,
                },
            })
            .collect();
        self.block_with(&mut function.body, names);
    }

    fn block(&mut self, block: &mut Block) {
        self.block_with(block, Vec::new());
    }
}

/// How a statement reads one name.
#[derive(Default)]
struct Reads {
    /// Read as a whole, at one such place.
    whole: Option<Span>,
    /// Given to a call, or the object one of its methods is called on.
    handed: bool,
    /// The fields read, and one place reading each.
    fields: Vec<(String, Span)>,
}

impl Reader<'_> {
    fn block_with(&mut self, block: &mut Block, parameters: Vec<(String, Option<String>)>) {
        visit::walk_block(self, block);
        if block.statements.len() < 2 {
            return;
        }
        let mut names: Vec<(String, Option<String>, usize)> = parameters
            .into_iter()
            .map(|(name, class)| (name, class, 0))
            .collect();
        for (index, statement) in block.statements.iter().enumerate() {
            if let Statement::Binding {
                name,
                type_expression: None,
                value,
                ..
            } = statement
                && matches!(self.type_of(value.span), Some(Type::Class(_)))
                && index + 2 < block.statements.len()
            {
                names.push((name.name.clone(), None, index + 1));
            }
        }
        if names.is_empty() {
            return;
        }
        let reads: Vec<HashMap<String, Reads>> = block
            .statements
            .iter_mut()
            .map(|statement| {
                let mut gather = Gather::default();
                gather.statement(statement);
                gather.found
            })
            .collect();
        // The statements to put before each one.
        let mut before: Vec<Vec<Statement>> = Vec::new();
        before.resize_with(block.statements.len(), Vec::new);
        for (name, declared, from) in names {
            let Some(last) = (from..reads.len())
                .rev()
                .find(|&index| reads[index].get(&name).is_some_and(|of| of.whole.is_some()))
            else {
                continue;
            };
            let here = &reads[last][&name];
            let Some(whole) = here.whole.filter(|_| here.handed) else {
                continue;
            };
            let mut fields: Vec<(String, Span)> = Vec::new();
            for later in &reads[last + 1..] {
                for (field, span) in later.get(&name).map_or(&[][..], |of| &of.fields) {
                    if !fields.iter().any(|(known, _)| known == field) {
                        fields.push((field.clone(), *span));
                    }
                }
            }
            let Some(Type::Class(class)) = self.type_of(whole).cloned() else {
                continue;
            };
            if fields.is_empty() || !self.is_worth_it(class, &fields) {
                continue;
            }
            // A parameter that is a `T` everywhere, and not a `T?` known to be
            // there in a branch of this statement.
            if declared.is_some_and(|declared| {
                let shown = &self.checked.types.classes[class].name;
                shown.split('<').next() != Some(&declared)
            }) {
                continue;
            }
            for (field, span) in &fields {
                let Some(ty) = self.type_of(*span).cloned() else {
                    continue;
                };
                let object = crate::items::written_span(whole);
                let value = crate::items::written_span(*span);
                self.types.push((object, Type::Class(class)));
                self.types.push((value, ty));
                before[last].push(Statement::Binding {
                    name: Identifier {
                        name: early_name(&name, field),
                        span: crate::items::written_span(*span),
                    },
                    type_expression: None,
                    value: Expression {
                        kind: ExpressionKind::Field {
                            object: Box::new(Expression {
                                kind: if name == "self" {
                                    ExpressionKind::SelfValue
                                } else {
                                    ExpressionKind::Name(name.clone())
                                },
                                span: object,
                            }),
                            field: Identifier {
                                name: field.clone(),
                                span: crate::items::written_span(*span),
                            },
                        },
                        span: value,
                    },
                    span: value,
                });
            }
            let fields: Vec<String> = fields
                .into_iter()
                .filter(|(_, span)| self.type_of(*span).is_some())
                .map(|(field, _)| field)
                .collect();
            let mut replace = Replace {
                name: &name,
                fields: &fields,
            };
            for statement in &mut block.statements[last..] {
                replace.statement(statement);
            }
        }
        if before.iter().all(Vec::is_empty) {
            return;
        }
        let statements = std::mem::take(&mut block.statements);
        for (statement, early) in statements.into_iter().zip(before) {
            block.statements.extend(early);
            block.statements.push(statement);
        }
    }

    fn type_of(&self, span: Span) -> Option<&Type> {
        self.checked.expression_types.get(&span)
    }

    /// Whether every field read later is one of the class's own, and another
    /// of its fields may hold much.
    fn is_worth_it(&self, class: ClassId, read: &[(String, Span)]) -> bool {
        let fields = &self.checked.types.classes[class].fields;
        read.iter()
            .all(|(name, _)| fields.iter().any(|(field, _)| field == name))
            && fields.iter().any(|(field, ty)| {
                matches!(
                    ty,
                    Type::List(_) | Type::Map(..) | Type::Set(_) | Type::Class(_)
                ) && !read.iter().any(|(name, _)| name == field)
            })
    }
}

/// The name of a field read early. No program can write it.
fn early_name(name: &str, field: &str) -> String {
    format!("{name}{READ_EARLY}{field}")
}

/// Finds how a statement reads each name.
#[derive(Default)]
struct Gather {
    found: HashMap<String, Reads>,
}

impl Gather {
    fn whole(&mut self, expression: &Expression, handed: bool) {
        if let Some(name) = name_of(expression) {
            let reads = self.found.entry(name.to_string()).or_default();
            reads.whole = Some(expression.span);
            reads.handed |= handed;
        }
    }
}

impl Visitor for Gather {
    fn expression(&mut self, expression: &mut Expression) {
        match &mut expression.kind {
            ExpressionKind::Name(_) | ExpressionKind::SelfValue => self.whole(expression, false),
            ExpressionKind::Field { object, field } => match name_of(object) {
                Some(name) => {
                    let reads = self.found.entry(name.to_string()).or_default();
                    if !reads.fields.iter().any(|(known, _)| *known == field.name) {
                        reads.fields.push((field.name.clone(), expression.span));
                    }
                }
                None => self.expression(object),
            },
            ExpressionKind::Call { callee, arguments } => {
                match &mut callee.kind {
                    ExpressionKind::Field { object, .. } if name_of(object).is_some() => {
                        self.whole(object, true);
                    }
                    _ => self.expression(callee),
                }
                for argument in arguments {
                    self.whole(&argument.value, true);
                    self.expression(&mut argument.value);
                }
            }
            _ => visit::walk_expression(self, expression),
        }
    }
}

/// Reads the fields read early where the object was read for them.
struct Replace<'a> {
    name: &'a str,
    fields: &'a [String],
}

impl Visitor for Replace<'_> {
    fn expression(&mut self, expression: &mut Expression) {
        if let ExpressionKind::Call { callee, arguments } = &mut expression.kind
            && let ExpressionKind::Field { object, .. } = &callee.kind
            && name_of(object).is_some()
        {
            // A method of the object, not a field of it.
            self.arguments(arguments);
            return;
        }
        if let ExpressionKind::Field { object, field } = &expression.kind
            && name_of(object) == Some(self.name)
            && self.fields.contains(&field.name)
        {
            expression.kind = ExpressionKind::Name(early_name(self.name, &field.name));
            return;
        }
        visit::walk_expression(self, expression);
    }
}

fn name_of(expression: &Expression) -> Option<&str> {
    match &expression.kind {
        ExpressionKind::Name(name) => Some(name),
        ExpressionKind::SelfValue => Some("self"),
        _ => None,
    }
}
