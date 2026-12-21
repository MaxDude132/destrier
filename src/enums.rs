//! Names inside enums, resolved after parsing.
//!
//! The parser turns `enum Shape { Circle { radius: Float }, Empty }` into a
//! class per variant, named `Shape.Circle`, and a function per method, named
//! `Shape.area`. In expressions, `Shape.Circle` is written like a field of
//! `Shape`; this pass rewrites it to the name `Shape.Circle`, so that every
//! later phase sees an ordinary call of a constructor or a function. A
//! variant without parentheses, `Shape.Empty`, becomes the call
//! `Shape.Empty()`. A variant with fields used without parentheses,
//! `on_input(Msg.Typed)`, is its constructor as a function value: the pass
//! adds a function `Msg.Typed.make` taking the fields and giving the enum,
//! and names it there.

use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use std::cell::RefCell;

/// What a name inside an enum refers to.
#[derive(Clone, Copy, PartialEq)]
enum Member {
    Variant,
    /// A variant with a field that has no default: used bare, it is its
    /// constructor as a function value.
    Constructor,
    Function,
}

/// The suffix of the function that builds a variant (`Msg.Typed.make`).
const MAKE: &str = "make";

pub fn resolve(program: &mut Program) {
    let mut members: HashMap<(String, String), Member> = HashMap::default();
    let classes: HashMap<String, Class> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Class(class) => Some((class.name.name.clone(), class.clone())),
            _ => None,
        })
        .collect();
    // Each variant's enum, for the constructor functions.
    let mut owners: HashMap<String, Enum> = HashMap::default();
    for item in &program.items {
        if let Item::Enum(enumeration) = item {
            for variant in &enumeration.variants {
                let full = format!("{}.{}", enumeration.name.name, variant.name);
                let needs_arguments = classes
                    .get(&full)
                    .is_some_and(|class| class.fields.iter().any(|field| field.default.is_none()));
                members.insert(
                    (enumeration.name.name.clone(), variant.name.clone()),
                    if needs_arguments {
                        Member::Constructor
                    } else {
                        Member::Variant
                    },
                );
                owners.insert(full, enumeration.clone());
            }
            for method in &enumeration.methods {
                members.insert(
                    (enumeration.name.name.clone(), method.name.clone()),
                    Member::Function,
                );
            }
        }
    }
    if members.is_empty() {
        return;
    }
    let resolver = Resolver {
        members,
        constructors: RefCell::new(HashSet::default()),
    };
    for item in &mut program.items {
        match item {
            Item::Function(function) => resolver.function(function),
            Item::Class(class) => {
                for field in &mut class.fields {
                    if let Some(default) = &mut field.default {
                        resolver.expression(default);
                    }
                }
                for method in &mut class.methods {
                    resolver.function(method);
                }
            }
            Item::Statement(statement) => resolver.statement(statement),
            Item::Table(table) => {
                for column in &mut table.columns {
                    if let Some(default) = &mut column.field.default {
                        resolver.expression(default);
                    }
                }
            }
            Item::Database(database) => {
                resolver.expression(&mut database.location);
                for member in &mut database.members {
                    if let DatabaseMember::Table(table) = member {
                        for column in &mut table.columns {
                            if let Some(default) = &mut column.field.default {
                                resolver.expression(default);
                            }
                        }
                    }
                }
            }
            Item::Annotated(annotated) => {
                for annotation in &mut annotated.annotations {
                    resolver.expression(annotation);
                }
                match annotated.item.as_mut() {
                    Item::Function(function) => resolver.function(function),
                    Item::Class(class) => {
                        for field in &mut class.fields {
                            if let Some(default) = &mut field.default {
                                resolver.expression(default);
                            }
                        }
                        for method in &mut class.methods {
                            resolver.function(method);
                        }
                    }
                    _ => {}
                }
            }
            Item::App(app) => {
                for argument in &mut app.arguments {
                    resolver.expression(&mut argument.value);
                }
            }
            Item::Enum(_)
            | Item::TypeDeclaration(_)
            | Item::Import(_)
            | Item::Migration(_)
            | Item::Foreign(_)
            | Item::Store(_)
            | Item::Redis(_) => {}
        }
    }
    let mut used: Vec<String> = resolver.constructors.into_inner().into_iter().collect();
    used.sort();
    let made: Vec<Item> = used
        .iter()
        .filter_map(|variant| {
            let class = classes.get(variant)?;
            let enumeration = owners.get(variant)?;
            Some(Item::Function(constructor(variant, class, enumeration)))
        })
        .collect();
    program.items.extend(made);
}

/// `fun Msg.Typed.make(text: String) -> Msg { Msg.Typed(text) }`, generic
/// over the enum's type parameters.
fn constructor(variant: &str, class: &Class, enumeration: &Enum) -> Function {
    let span = class.name.span;
    let identifier = |name: &str| Identifier {
        name: name.to_string(),
        span,
    };
    let parameters = class
        .fields
        .iter()
        .map(|field| Parameter::Named {
            name: field.name.clone(),
            type_expression: field.type_expression.clone(),
            default: field.default.clone(),
        })
        .collect();
    let arguments = class
        .fields
        .iter()
        .map(|field| Argument {
            name: None,
            value: Expression {
                kind: ExpressionKind::Name(field.name.name.clone()),
                span,
            },
        })
        .collect();
    let return_type = TypeExpression {
        kind: TypeKind::Named {
            name: enumeration.name.clone(),
            arguments: enumeration
                .type_parameters
                .iter()
                .map(|parameter| TypeExpression {
                    kind: TypeKind::Named {
                        name: parameter.name.clone(),
                        arguments: Vec::new(),
                    },
                    span,
                })
                .collect(),
        },
        span,
    };
    Function {
        name: identifier(&format!("{variant}.{MAKE}")),
        type_parameters: enumeration.type_parameters.clone(),
        parameters,
        return_type: Some(return_type),
        body: Block {
            statements: vec![Statement::Expression(Expression {
                kind: ExpressionKind::Call {
                    callee: Box::new(Expression {
                        kind: ExpressionKind::Name(variant.to_string()),
                        span,
                    }),
                    arguments,
                },
                span,
            })],
            span,
        },
        span,
    }
}

struct Resolver {
    members: HashMap<(String, String), Member>,
    /// The variants used as function values, by full name.
    constructors: RefCell<HashSet<String>>,
}

impl Resolver {
    /// `Enum.member` as a qualified name, when it is one.
    fn qualified(&self, expression: &Expression) -> Option<(String, Member)> {
        let ExpressionKind::Field { object, field } = &expression.kind else {
            return None;
        };
        let ExpressionKind::Name(enumeration) = &object.kind else {
            return None;
        };
        let member = self
            .members
            .get(&(enumeration.clone(), field.name.clone()))?;
        Some((format!("{enumeration}.{}", field.name), *member))
    }

    fn block(&self, block: &mut Block) {
        for statement in &mut block.statements {
            self.statement(statement);
        }
    }

    fn statement(&self, statement: &mut Statement) {
        match statement {
            Statement::Binding { value, .. } => self.expression(value),
            Statement::Expression(expression) => self.expression(expression),
            Statement::Function(function) => self.function(function),
        }
    }

    /// The body, and the parameters' default values.
    fn function(&self, function: &mut Function) {
        for parameter in &mut function.parameters {
            if let Parameter::Named {
                default: Some(default),
                ..
            } = parameter
            {
                self.expression(default);
            }
        }
        self.block(&mut function.body);
    }

    fn expression(&self, expression: &mut Expression) {
        // `Shape.Circle(...)` and `Shape.make(...)`: call the qualified name.
        if let ExpressionKind::Call { callee, .. } = &mut expression.kind
            && let Some((name, _)) = self.qualified(callee)
        {
            callee.kind = ExpressionKind::Name(name);
        }
        // `Shape.Empty`: a variant without arguments. `Shape.area`: the
        // function as a value.
        if let Some((name, member)) = self.qualified(expression) {
            let span = expression.span;
            let qualified = Expression {
                kind: ExpressionKind::Name(name.clone()),
                span,
            };
            expression.kind = match member {
                Member::Variant => ExpressionKind::Call {
                    callee: Box::new(qualified),
                    arguments: Vec::new(),
                },
                Member::Constructor => {
                    self.constructors.borrow_mut().insert(name.clone());
                    ExpressionKind::Name(format!("{name}.{MAKE}"))
                }
                Member::Function => qualified.kind,
            };
            return;
        }
        match &mut expression.kind {
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::TypeApplied { .. }
            | ExpressionKind::Name(_)
            | ExpressionKind::SelfValue
            | ExpressionKind::Partial { .. } => {}
            ExpressionKind::Foreign(call) => {
                for argument in &mut call.arguments {
                    self.expression(argument);
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner);
                    }
                }
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.expression(item);
                }
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Call { callee, arguments } => {
                self.expression(callee);
                for argument in arguments {
                    self.expression(&mut argument.value);
                }
            }
            ExpressionKind::Field { object, .. } => self.expression(object),
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner) => self.expression(inner),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.expression(subject);
                self.block(then_block);
                if let Some(block) = else_block {
                    self.block(block);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                self.expression(subject);
                self.expression(when_present);
                self.expression(when_absent);
            }
            ExpressionKind::Is { value, .. } => self.expression(value),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition);
                self.block(then_block);
                if let Some(branch) = else_branch {
                    self.expression(branch);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject);
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.expression(guard);
                    }
                    self.expression(&mut arm.body);
                }
            }
            ExpressionKind::For { iterable, body, .. } => {
                self.expression(iterable);
                self.block(body);
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => self.block(block),
            ExpressionKind::With { bindings, body } => {
                for binding in bindings {
                    self.expression(&mut binding.value);
                    self.expression(&mut binding.close);
                }
                self.block(body);
            }
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value);
                }
            }
        }
    }
}
