//! A walk over the syntax tree that may change it, for the passes of the
//! `web` module. Each method walks its node's children; a visitor overrides
//! the ones it cares about and calls the matching `walk_` function to go on.

use crate::source::Span;
use crate::syntax::*;

pub trait Visitor {
    fn function(&mut self, function: &mut Function) {
        walk_function(self, function);
    }

    fn parameters(&mut self, parameters: &mut Vec<Parameter>) {
        walk_parameters(self, parameters);
    }

    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        walk_type_expression(self, type_expression);
    }

    fn block(&mut self, block: &mut Block) {
        walk_block(self, block);
    }

    fn statement(&mut self, statement: &mut Statement) {
        walk_statement(self, statement);
    }

    fn expression(&mut self, expression: &mut Expression) {
        walk_expression(self, expression);
    }

    fn arguments(&mut self, arguments: &mut Vec<Argument>) {
        walk_arguments(self, arguments);
    }

    /// Every span of the tree, identifiers' and patterns' included.
    fn span(&mut self, _span: &mut Span) {}

    fn identifier(&mut self, identifier: &mut Identifier) {
        self.span(&mut identifier.span);
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        walk_pattern(self, pattern);
    }
}

pub fn walk_pattern<V: Visitor + ?Sized>(visitor: &mut V, pattern: &mut Pattern) {
    visitor.span(&mut pattern.span);
    match &mut pattern.kind {
        PatternKind::Failure(inner) => visitor.pattern(inner),
        PatternKind::AnyOf(patterns) => {
            for item in patterns {
                visitor.pattern(item);
            }
        }
        PatternKind::List {
            before,
            rest,
            after,
        } => {
            for item in before {
                visitor.pattern(item);
            }
            if let Some(rest) = rest {
                visitor.span(&mut rest.span);
                if let Some(name) = &mut rest.name {
                    visitor.identifier(name);
                }
            }
            for item in after {
                visitor.pattern(item);
            }
        }
        PatternKind::Destructure { class, fields, .. } => {
            visitor.identifier(class);
            for field in fields {
                visitor.identifier(&mut field.name);
                if let Some(pattern) = &mut field.pattern {
                    visitor.pattern(pattern);
                }
            }
        }
        _ => {}
    }
}

pub fn walk_item<V: Visitor + ?Sized>(visitor: &mut V, item: &mut Item) {
    match item {
        Item::Function(function) => visitor.function(function),
        Item::Class(class) => {
            for field in &mut class.fields {
                visitor.type_expression(&mut field.type_expression);
                if let Some(default) = &mut field.default {
                    visitor.expression(default);
                }
            }
            for method in &mut class.methods {
                visitor.function(method);
            }
        }
        Item::Statement(statement) => visitor.statement(statement),
        Item::TypeDeclaration(declaration) => visitor.type_expression(&mut declaration.value),
        Item::Store(store) => {
            visitor.type_expression(&mut store.value_type);
            if let Some(limit) = &mut store.limit {
                visitor.expression(limit);
            }
            if let Some(location) = &mut store.location {
                visitor.expression(location);
            }
        }
        Item::Redis(block) => {
            visitor.expression(&mut block.location);
            for key in &mut block.keys {
                for parameter in &mut key.parameters {
                    if let Parameter::Named {
                        type_expression,
                        default,
                        ..
                    } = parameter
                    {
                        visitor.type_expression(type_expression);
                        if let Some(default) = default {
                            visitor.expression(default);
                        }
                    }
                }
                if let Some(value_type) = &mut key.value_type {
                    visitor.type_expression(value_type);
                }
            }
        }
        Item::Table(table) => {
            for column in &mut table.columns {
                visitor.type_expression(&mut column.field.type_expression);
                if let Some(default) = &mut column.field.default {
                    visitor.expression(default);
                }
            }
        }
        Item::Database(database) => {
            visitor.expression(&mut database.location);
            for member in &mut database.members {
                if let DatabaseMember::Table(table) = member {
                    for column in &mut table.columns {
                        visitor.type_expression(&mut column.field.type_expression);
                        if let Some(default) = &mut column.field.default {
                            visitor.expression(default);
                        }
                    }
                }
            }
        }
        Item::Annotated(annotated) => {
            for annotation in &mut annotated.annotations {
                visitor.expression(annotation);
            }
            walk_item(visitor, &mut annotated.item);
        }
        Item::App(app) => {
            visitor.arguments(&mut app.arguments);
        }
        Item::Enum(_) | Item::Import(_) | Item::Migration(_) | Item::Foreign(_) => {}
    }
}

pub fn walk_function<V: Visitor + ?Sized>(visitor: &mut V, function: &mut Function) {
    visitor.span(&mut function.span);
    visitor.identifier(&mut function.name);
    for parameter in &mut function.type_parameters {
        visitor.identifier(&mut parameter.name);
        if let Some(bound) = &mut parameter.bound {
            visitor.type_expression(bound);
        }
    }
    visitor.parameters(&mut function.parameters);
    if let Some(return_type) = &mut function.return_type {
        visitor.type_expression(return_type);
    }
    visitor.block(&mut function.body);
}

pub fn walk_parameters<V: Visitor + ?Sized>(visitor: &mut V, parameters: &mut Vec<Parameter>) {
    for parameter in parameters {
        match parameter {
            Parameter::Named {
                name,
                type_expression,
                default,
            } => {
                visitor.identifier(name);
                visitor.type_expression(type_expression);
                if let Some(default) = default {
                    visitor.expression(default);
                }
            }
            Parameter::SelfParameter(span) => visitor.span(span),
        }
    }
}

pub fn walk_type_expression<V: Visitor + ?Sized>(
    visitor: &mut V,
    type_expression: &mut TypeExpression,
) {
    visitor.span(&mut type_expression.span);
    match &mut type_expression.kind {
        TypeKind::Named { name, arguments } => {
            visitor.identifier(name);
            for argument in arguments {
                visitor.type_expression(argument);
            }
        }
        TypeKind::Pack(name) => visitor.identifier(name),
        TypeKind::Unit => {}
        TypeKind::Shape(members) => {
            for member in members {
                match member {
                    ShapeMember::Field(field) => {
                        visitor.identifier(&mut field.name);
                        visitor.type_expression(&mut field.type_expression)
                    }
                    ShapeMember::Method(method) => {
                        visitor.span(&mut method.span);
                        visitor.identifier(&mut method.name);
                        visitor.parameters(&mut method.parameters);
                        if let Some(return_type) = &mut method.return_type {
                            visitor.type_expression(return_type);
                        }
                    }
                }
            }
        }
        TypeKind::Intersection(left, right) => {
            visitor.type_expression(left);
            visitor.type_expression(right);
        }
        TypeKind::Optional(inner) => visitor.type_expression(inner),
        TypeKind::Fallible { success, error } => {
            visitor.type_expression(success);
            visitor.type_expression(error);
        }
        TypeKind::Function {
            parameters,
            return_type,
        } => {
            for parameter in parameters {
                if let Some(name) = &mut parameter.name {
                    visitor.identifier(name);
                }
                visitor.type_expression(&mut parameter.type_expression);
            }
            visitor.type_expression(return_type);
        }
    }
}

pub fn walk_block<V: Visitor + ?Sized>(visitor: &mut V, block: &mut Block) {
    visitor.span(&mut block.span);
    for statement in &mut block.statements {
        visitor.statement(statement);
    }
}

pub fn walk_statement<V: Visitor + ?Sized>(visitor: &mut V, statement: &mut Statement) {
    match statement {
        Statement::Binding {
            name,
            type_expression,
            value,
            span,
        } => {
            visitor.span(span);
            visitor.identifier(name);
            if let Some(type_expression) = type_expression {
                visitor.type_expression(type_expression);
            }
            visitor.expression(value);
        }
        Statement::Expression(expression) => visitor.expression(expression),
        Statement::Function(function) => visitor.function(function),
    }
}

pub fn walk_arguments<V: Visitor + ?Sized>(visitor: &mut V, arguments: &mut Vec<Argument>) {
    for argument in arguments {
        if let Some(name) = &mut argument.name {
            visitor.identifier(name);
        }
        visitor.expression(&mut argument.value);
    }
}

pub fn walk_expression<V: Visitor + ?Sized>(visitor: &mut V, expression: &mut Expression) {
    visitor.span(&mut expression.span);
    match &mut expression.kind {
        ExpressionKind::Integer(_)
        | ExpressionKind::BigInteger(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit
        | ExpressionKind::Name(_)
        | ExpressionKind::SelfValue => {}
        ExpressionKind::TypeApplied { name, types } => {
            visitor.identifier(name);
            for type_expression in types {
                visitor.type_expression(type_expression);
            }
        }
        ExpressionKind::Partial { captured, .. } => {
            for value in captured {
                visitor.expression(value);
            }
        }
        ExpressionKind::Foreign(call) => {
            for value in &mut call.arguments {
                visitor.expression(value);
            }
        }
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    visitor.expression(inner);
                }
            }
        }
        ExpressionKind::List(items) => {
            for item in items {
                visitor.expression(item);
            }
        }
        ExpressionKind::Unary { operand, .. } => visitor.expression(operand),
        ExpressionKind::Binary { left, right, .. } => {
            visitor.expression(left);
            visitor.expression(right);
        }
        ExpressionKind::Call { callee, arguments } => {
            visitor.expression(callee);
            visitor.arguments(arguments);
        }
        ExpressionKind::Field { object, field } => {
            visitor.expression(object);
            visitor.identifier(field);
        }
        ExpressionKind::Index { object, index } => {
            visitor.expression(object);
            visitor.expression(index);
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => visitor.expression(inner),
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
            ..
        } => {
            visitor.expression(subject);
            visitor.block(then_block);
            if let Some(else_block) = else_block {
                visitor.block(else_block);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            visitor.expression(subject);
            visitor.expression(when_present);
            visitor.expression(when_absent);
        }
        ExpressionKind::Is { value, pattern } => {
            visitor.expression(value);
            visitor.pattern(pattern);
        }
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            visitor.expression(condition);
            visitor.block(then_block);
            if let Some(else_branch) = else_branch {
                visitor.expression(else_branch);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            visitor.expression(subject);
            for arm in arms {
                visitor.span(&mut arm.span);
                visitor.pattern(&mut arm.pattern);
                if let Some(guard) = &mut arm.guard {
                    visitor.expression(guard);
                }
                visitor.expression(&mut arm.body);
            }
        }
        ExpressionKind::For {
            variable,
            iterable,
            body,
        } => {
            visitor.identifier(variable);
            visitor.expression(iterable);
            visitor.block(body);
        }
        ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => visitor.block(block),
        ExpressionKind::With { bindings, body } => {
            for binding in bindings {
                visitor.identifier(&mut binding.name);
                visitor.expression(&mut binding.value);
                visitor.expression(&mut binding.close);
            }
            visitor.block(body);
        }
        ExpressionKind::Return(value) => {
            if let Some(value) = value {
                visitor.expression(value);
            }
        }
    }
}
