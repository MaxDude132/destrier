//! Local functions, lifted to the top level after type checking.
//!
//! `fun times_factor(number: Int) -> Int { number * factor }` inside
//! `scale` becomes the top-level function `scale.times_factor(factor: Int,
//! number: Int)`: what it captures comes first. A call `times_factor(2)`
//! becomes `scale.times_factor(factor, 2)`, and the name used as a value
//! becomes a closure holding the captured values ([`ExpressionKind::Partial`]).
//! Every later phase then sees ordinary functions.

use crate::checker::Checked;
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::Signature;
use std::sync::Arc;

pub fn lift(program: &mut Program, checked: &mut Checked) {
    if !checked.explicit_calls.is_empty() {
        // `first<Int>(...)`: the checker recorded the type arguments; later
        // phases see an ordinary call.
        struct Untyped;
        impl crate::web::visit::Visitor for Untyped {
            fn expression(&mut self, expression: &mut Expression) {
                if let ExpressionKind::TypeApplied { name, .. } = &expression.kind {
                    expression.kind = ExpressionKind::Name(name.name.clone());
                }
                crate::web::visit::walk_expression(self, expression);
            }
        }
        for item in &mut program.items {
            crate::web::visit::walk_item(&mut Untyped, item);
        }
    }
    if checked.local_functions.is_empty() {
        return;
    }
    let mut lifter = Lifter {
        checked,
        scopes: Vec::new(),
        lifted: Vec::new(),
        names: program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Function(function) => Some(function.name.name.clone()),
                _ => None,
            })
            .collect(),
        next_span: 1 << 40,
    };
    for item in &mut program.items {
        match item {
            Item::Function(function) => {
                let outer = function.name.name.clone();
                lifter.block(&mut function.body, &outer);
            }
            Item::Class(class) => {
                for method in &mut class.methods {
                    let outer = format!("{}.{}", class.name.name, method.name.name);
                    lifter.block(&mut method.body, &outer);
                }
            }
            Item::Statement(statement) => {
                if lifter.scopes.is_empty() {
                    lifter.scopes.push(HashMap::default());
                }
                if let Statement::Function(function) = statement {
                    let function = (**function).clone();
                    lifter.declare(function, "script");
                    // The statement itself does nothing once lifted.
                    *statement = Statement::Expression(Expression {
                        kind: ExpressionKind::Unit,
                        span: statement_span(statement),
                    });
                } else {
                    lifter.statement(statement);
                }
            }
            Item::Enum(_)
            | Item::TypeDeclaration(_)
            | Item::Import(_)
            | Item::Database(_)
            | Item::Table(_)
            | Item::Migration(_)
            | Item::Foreign(_)
            | Item::Annotated(_)
            | Item::App(_)
            | Item::Store(_)
            | Item::Redis(_) => {}
        }
    }
    for function in lifter.lifted {
        program.items.push(Item::Function(function));
    }
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
        Statement::Function(function) => function.span,
    }
}

struct Lifted {
    name: String,
    captures: Vec<String>,
}

struct Lifter<'a> {
    checked: &'a mut Checked,
    /// Local functions in scope, innermost last.
    scopes: Vec<HashMap<String, Arc<Lifted>>>,
    /// The lifted functions, in the order their signatures were added to
    /// `checked.functions`.
    lifted: Vec<Function>,
    /// Top-level function names, so that lifted names stay unique.
    names: HashSet<String>,
    /// Spans for expressions this pass makes, past the end of any source.
    next_span: usize,
}

impl Lifter<'_> {
    fn fresh_span(&mut self) -> Span {
        let span = Span {
            start: self.next_span,
            end: self.next_span,
        };
        self.next_span += 1;
        span
    }

    fn find(&self, name: &str) -> Option<Arc<Lifted>> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
    }

    fn block(&mut self, block: &mut Block, outer: &str) {
        self.scopes.push(HashMap::default());
        let statements = std::mem::take(&mut block.statements);
        for mut statement in statements {
            if let Statement::Function(function) = statement {
                self.declare(*function, outer);
                continue;
            }
            self.statement_in(&mut statement, outer);
            block.statements.push(statement);
        }
        self.scopes.pop();
    }

    /// Lifts a local function declared in the innermost scope.
    fn declare(&mut self, mut function: Function, outer: &str) {
        let Some(info) = self
            .checked
            .local_functions
            .get(&function.name.span)
            .cloned()
        else {
            return;
        };
        let mut name = format!("{outer}.{}", function.name.name);
        let mut count = 2;
        while self.names.contains(&name) {
            name = format!("{outer}.{}#{count}", function.name.name);
            count += 1;
        }
        self.names.insert(name.clone());
        let lifted = Arc::new(Lifted {
            name: name.clone(),
            captures: info.captures.iter().map(|(name, _)| name.clone()).collect(),
        });
        self.scopes
            .last_mut()
            .expect("a scope")
            .insert(function.name.name.clone(), lifted);
        // The body may call the function itself, and declare its own.
        self.scopes.push(HashMap::default());
        self.block(&mut function.body, &name);
        self.scopes.pop();

        self.note_outer_parameters(&mut function, &info, &name);
        let span = function.name.span;
        let mut parameters: Vec<Parameter> = info
            .captures
            .iter()
            .map(|(captured, _)| Parameter::Named {
                name: Identifier {
                    name: captured.clone(),
                    span,
                },
                type_expression: TypeExpression {
                    kind: TypeKind::Unit,
                    span,
                },
                default: None,
            })
            .collect();
        parameters.append(&mut function.parameters);
        function.parameters = parameters;
        function.name.name = name.clone();
        let mut signature_parameters = info.captures.clone();
        signature_parameters.extend(info.signature.parameters.iter().cloned());
        self.checked.functions.push(Arc::new(Signature {
            defaults: None,
            name,
            parameters: signature_parameters,
            return_type: info.signature.return_type.clone(),
        }));
        self.lifted.push(function);
    }

    /// Notes the type parameters of the functions around `function` that its
    /// signature, its body or the local functions it uses speak of (see
    /// [`Checked::outer_parameters`]).
    fn note_outer_parameters(
        &mut self,
        function: &mut Function,
        info: &crate::checker::LocalFunction,
        name: &str,
    ) {
        struct Mentions<'a> {
            checked: &'a Checked,
            found: Vec<Arc<crate::types::TypeParameter>>,
            /// Those of the lifted functions used.
            used: Vec<String>,
        }
        impl crate::web::visit::Visitor for Mentions<'_> {
            fn expression(&mut self, expression: &mut Expression) {
                if let Some(ty) = self.checked.expression_types.get(&expression.span) {
                    self.checked.types.parameters_in(ty, &mut self.found);
                }
                if let ExpressionKind::Name(name) | ExpressionKind::Partial { function: name, .. } =
                    &expression.kind
                    && let Some(outer) = self.checked.outer_parameters.get(name)
                {
                    self.used.extend(outer.iter().cloned());
                }
                crate::web::visit::walk_expression(self, expression);
            }
        }
        let mut mentions = Mentions {
            checked: self.checked,
            found: Vec::new(),
            used: Vec::new(),
        };
        let types = &self.checked.types;
        for (_, ty) in info.captures.iter().chain(&info.signature.parameters) {
            types.parameters_in(ty, &mut mentions.found);
        }
        types.parameters_in(&info.signature.return_type, &mut mentions.found);
        crate::web::visit::walk_block(&mut mentions, &mut function.body);
        let mut outer: Vec<String> = Vec::new();
        for mentioned in mentions
            .found
            .iter()
            .map(|parameter| parameter.name.clone())
            .chain(mentions.used)
        {
            let own = function
                .type_parameters
                .iter()
                .any(|parameter| parameter.name.name == mentioned);
            if !own && !outer.contains(&mentioned) {
                outer.push(mentioned);
            }
        }
        if !outer.is_empty() {
            self.checked
                .outer_parameters
                .insert(name.to_string(), outer);
        }
    }

    fn statement(&mut self, statement: &mut Statement) {
        self.statement_in(statement, "script");
    }

    fn statement_in(&mut self, statement: &mut Statement, outer: &str) {
        match statement {
            Statement::Binding { value, .. } => self.expression(value, outer),
            Statement::Expression(expression) => self.expression(expression, outer),
            Statement::Function(_) => {}
        }
    }

    /// The captured values, as names read where the function is used.
    fn captured(&mut self, lifted: &Lifted) -> Vec<Expression> {
        let captures = lifted.captures.clone();
        captures
            .into_iter()
            .map(|name| {
                let span = self.fresh_span();
                let ty = self
                    .checked
                    .functions
                    .iter()
                    .rev()
                    .find(|signature| signature.name == lifted.name)
                    .and_then(|signature| {
                        signature
                            .parameters
                            .iter()
                            .find(|(parameter, _)| *parameter == name)
                            .map(|(_, ty)| ty.clone())
                    });
                if let Some(ty) = ty {
                    self.checked.expression_types.insert(span, ty);
                }
                Expression {
                    kind: if name == "self" {
                        ExpressionKind::SelfValue
                    } else {
                        ExpressionKind::Name(name)
                    },
                    span,
                }
            })
            .collect()
    }

    fn expression(&mut self, expression: &mut Expression, outer: &str) {
        // `local(...)`: call the lifted function, captured values first.
        if let ExpressionKind::Call { callee, arguments } = &mut expression.kind
            && let ExpressionKind::Name(name) = &callee.kind
            && let Some(lifted) = self.find(name)
        {
            for argument in arguments.iter_mut() {
                self.expression(&mut argument.value, outer);
            }
            let mut all: Vec<Argument> = self
                .captured(&lifted)
                .into_iter()
                .map(|value| Argument { name: None, value })
                .collect();
            all.append(arguments);
            *arguments = all;
            callee.kind = ExpressionKind::Name(lifted.name.clone());
            return;
        }
        // `local` as a value: a closure.
        if let ExpressionKind::Name(name) = &expression.kind
            && let Some(lifted) = self.find(name)
        {
            let captured = self.captured(&lifted);
            expression.kind = ExpressionKind::Partial {
                function: lifted.name.clone(),
                captured,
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
            | ExpressionKind::Name(_)
            | ExpressionKind::TypeApplied { .. }
            | ExpressionKind::SelfValue
            | ExpressionKind::Partial { .. } => {}
            ExpressionKind::Foreign(call) => {
                for argument in &mut call.arguments {
                    self.expression(argument, outer);
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner, outer);
                    }
                }
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.expression(item, outer);
                }
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand, outer),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left, outer);
                self.expression(right, outer);
            }
            ExpressionKind::Call { callee, arguments } => {
                self.expression(callee, outer);
                for argument in arguments {
                    self.expression(&mut argument.value, outer);
                }
            }
            ExpressionKind::Field { object, .. } => self.expression(object, outer),
            ExpressionKind::Index { object, index } => {
                self.expression(object, outer);
                self.expression(index, outer);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner) => self.expression(inner, outer),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.expression(subject, outer);
                self.block(then_block, outer);
                if let Some(block) = else_block {
                    self.block(block, outer);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                self.expression(subject, outer);
                self.expression(when_present, outer);
                self.expression(when_absent, outer);
            }
            ExpressionKind::Is { value, .. } => self.expression(value, outer),
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition, outer);
                self.block(then_block, outer);
                if let Some(branch) = else_branch {
                    self.expression(branch, outer);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject, outer);
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.expression(guard, outer);
                    }
                    self.expression(&mut arm.body, outer);
                }
            }
            ExpressionKind::For { iterable, body, .. } => {
                self.expression(iterable, outer);
                self.block(body, outer);
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => {
                self.block(block, outer)
            }
            ExpressionKind::With { bindings, body } => {
                for binding in bindings {
                    self.expression(&mut binding.value, outer);
                    self.expression(&mut binding.close, outer);
                }
                self.block(body, outer);
            }
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value, outer);
                }
            }
        }
    }
}
