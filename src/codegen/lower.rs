//! Statements and expressions.

use super::calls::{Consumable, is_constant};
use super::types::CType;
use super::{Closing, CodegenError, Generator, Result, Returns, Value};
use crate::source::Span;
use crate::syntax::*;
use inkwell::AddressSpace;
use inkwell::basic_block::BasicBlock;
use inkwell::module::Linkage;
use inkwell::types::{BasicType, BasicTypeEnum};
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};
use inkwell::{FloatPredicate, IntPredicate};
use std::rc::Rc;

/// The end of one branch of an `if`, `match`, `??` or presence test: the
/// block it ends in (not yet terminated) and its value.
pub(super) struct Branch<'ctx> {
    pub block: BasicBlock<'ctx>,
    pub value: Value<'ctx>,
}

/// Which bindings of each open scope the function owns, at one point of
/// the code. A branch that hands a binding's reference to the runtime (see
/// reuse.rs) owns it no more; the branches beside it still do.
pub(super) type Ownership = Vec<Vec<bool>>;

/// A name narrowed for the rest of its block, after a branch that always
/// exits: `if user is none { return 0 }`.
pub(super) struct ExitNarrowing {
    pub span: Span,
    pub names: Vec<NarrowedName>,
}

/// A name known to be there (`none`) or not to have failed (`failure`).
#[derive(Clone)]
pub(super) struct NarrowedName {
    pub name: String,
    pub none: bool,
    pub failure: bool,
}

/// What a condition tells of names when it is `outcome`, as the checker
/// reads it: `x is none` false gives `x` there, `x is Failure(_)` false
/// gives `x` without its failure, `!` swaps, `||` false and `&&` true give
/// what both sides give. Paths of fields are narrowed where they are read.
pub(super) fn condition_names(
    condition: &Expression,
    outcome: bool,
    names: &mut Vec<NarrowedName>,
) {
    match &condition.kind {
        ExpressionKind::Is { value, pattern } if !outcome => {
            let ExpressionKind::Name(name) = &value.kind else {
                return;
            };
            let (none, failure) = match &pattern.kind {
                PatternKind::None => (true, false),
                PatternKind::Failure(_) => (false, true),
                _ => return,
            };
            match names.iter_mut().find(|known| known.name == *name) {
                Some(known) => {
                    known.none |= none;
                    known.failure |= failure;
                }
                None => names.push(NarrowedName {
                    name: name.clone(),
                    none,
                    failure,
                }),
            }
        }
        ExpressionKind::Unary {
            operator: UnaryOperator::Not,
            operand,
        } => condition_names(operand, !outcome, names),
        ExpressionKind::Binary {
            operator: BinaryOperator::Or,
            left,
            right,
        } if !outcome => {
            condition_names(left, false, names);
            condition_names(right, false, names);
        }
        ExpressionKind::Binary {
            operator: BinaryOperator::And,
            left,
            right,
        } if outcome => {
            condition_names(left, true, names);
            condition_names(right, true, names);
        }
        _ => {}
    }
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    // ----- Blocks and statements ---------------------------------------------

    pub(super) fn lower_block(&mut self, block: &Block, used: bool) -> Result<Value<'ctx>> {
        self.push_scope();
        let value = self.lower_block_contents(block, used)?;
        self.pop_scope()?;
        Ok(value)
    }

    /// The statements of a block in the current scope. The value is that of
    /// the last statement when it is an expression, Unit otherwise.
    pub(super) fn lower_block_contents(
        &mut self,
        block: &Block,
        used: bool,
    ) -> Result<Value<'ctx>> {
        let statements: Vec<&Statement> = block.statements.iter().collect();
        self.lower_statements(&statements, block.span, used)
    }

    /// The statements of a block (or the script, whose span is the default
    /// one) in the current scope: on the thread pool when the dependency
    /// graph says some of their work can overlap, otherwise in order.
    pub(super) fn lower_statements(
        &mut self,
        statements: &[&Statement],
        span: Span,
        used: bool,
    ) -> Result<Value<'ctx>> {
        if let Some(value) = self.lower_parallel(statements, span, used)? {
            return Ok(value);
        }
        let tail = std::mem::replace(&mut self.state().tail, false);
        let count = statements.len();
        let mut result = Value {
            value: self.unit_value(),
            ty: CType::Unit,
        };
        // The names each statement and those after it read: a binding of
        // this block is released right after the last statement reading it.
        let mut read_from: Vec<crate::stable::HashSet<String>> =
            vec![Default::default(); count + 1];
        for index in (0..count).rev() {
            let mut names = Vec::new();
            super::parallel::collect_statement_names(statements[index], &mut names);
            let mut set = read_from[index + 1].clone();
            set.extend(names);
            read_from[index] = set;
        }
        for (index, statement) in statements.iter().copied().enumerate() {
            let last = index + 1 == count;
            if last {
                self.state().tail = tail && matches!(statement, Statement::Expression(_));
            }
            let value = self.lower_statement(statement, last && used)?;
            self.state().tail = false;
            if last && matches!(statement, Statement::Expression(_)) {
                result = value;
            } else {
                self.discard(value)?;
            }
            self.apply_exit_narrowing(statement)?;
            if !last {
                self.release_unused_locals(&read_from[index + 1])?;
            }
        }
        if count == 0 || !matches!(statements.last(), Some(Statement::Expression(_))) {
            // A block ending in a binding has no value, unless it never ends.
            if result.ty != CType::Never {
                result = Value {
                    value: self.unit_value(),
                    ty: CType::Unit,
                };
            }
        }
        Ok(result)
    }

    /// Releases the values that bindings of the innermost scope own when
    /// no later statement of the block reads them (drop after last use).
    /// Names the compiler makes up start with a space and stay.
    fn release_unused_locals(&mut self, read_later: &crate::stable::HashSet<String>) -> Result<()> {
        // The debugger shows every binding in scope.
        if self.debugging() {
            return Ok(());
        }
        let mut released = Vec::new();
        if let Some(scope) = self.state().scopes.last_mut() {
            for local in scope.iter_mut().rev() {
                if local.owned
                    && !local.name.starts_with(' ')
                    && !read_later.contains(&local.name)
                    && local.ty.is_counted()
                {
                    local.owned = false;
                    released.push((local.value, local.ty.clone()));
                }
            }
        }
        for (value, ty) in released {
            self.release(value, &ty)?;
        }
        Ok(())
    }

    pub(super) fn ownership(&mut self) -> Ownership {
        self.state()
            .scopes
            .iter()
            .map(|scope| scope.iter().map(|local| local.owned).collect())
            .collect()
    }

    pub(super) fn set_ownership(&mut self, ownership: &Ownership) {
        for (scope, owned) in self.state().scopes.iter_mut().zip(ownership) {
            for (local, owned) in scope.iter_mut().zip(owned) {
                local.owned = *owned;
            }
        }
    }

    /// After branches that each ended with `ownership[i]`: a binding that
    /// some branch reaching the end gave up is released at the end of the
    /// others, and owned by no one after them. Branches that never end do
    /// not count.
    pub(super) fn join_ownership(
        &mut self,
        branches: &mut [Branch<'ctx>],
        ownership: &[Ownership],
    ) -> Result<()> {
        let reaching: Vec<usize> = (0..branches.len())
            .filter(|&index| branches[index].value.ty != CType::Never)
            .collect();
        let Some(&first) = reaching.first() else {
            return Ok(());
        };
        let mut joined = ownership[first].clone();
        for &index in &reaching[1..] {
            for (scope, other) in joined.iter_mut().zip(&ownership[index]) {
                for (owned, other) in scope.iter_mut().zip(other) {
                    *owned = *owned && *other;
                }
            }
        }
        let after = self.current_block();
        for &index in &reaching {
            let mut released = Vec::new();
            for (depth, scope) in ownership[index].iter().enumerate() {
                for (position, owned) in scope.iter().enumerate() {
                    let kept = joined
                        .get(depth)
                        .and_then(|scope| scope.get(position))
                        .copied()
                        .unwrap_or(true);
                    if *owned && !kept {
                        let local = &self.state().scopes[depth][position];
                        released.push((local.value, local.ty.clone()));
                    }
                }
            }
            if released.is_empty() {
                continue;
            }
            self.builder.position_at_end(branches[index].block);
            for (value, ty) in released {
                self.release(value, &ty)?;
            }
            branches[index].block = self.current_block();
        }
        self.builder.position_at_end(after);
        self.set_ownership(&joined);
        Ok(())
    }

    pub(super) fn apply_exit_narrowing(&mut self, statement: &Statement) -> Result<()> {
        let Some(narrowing) = self.exit_narrowing.take() else {
            return Ok(());
        };
        let Statement::Expression(expression) = statement else {
            return Ok(());
        };
        if expression.span != narrowing.span {
            return Ok(());
        }
        self.narrow_names(&narrowing.names)
    }

    /// Binds each name again with the narrowed type.
    pub(super) fn narrow_names(&mut self, names: &[NarrowedName]) -> Result<()> {
        for narrowed in names {
            let Some(local) = self.lookup(&narrowed.name).cloned() else {
                continue;
            };
            let value = self.strip(local.value, &local.ty, narrowed.none, narrowed.failure)?;
            self.bind(&narrowed.name, value.value, value.ty, false);
        }
        Ok(())
    }

    pub(super) fn lower_statement(
        &mut self,
        statement: &Statement,
        used: bool,
    ) -> Result<Value<'ctx>> {
        self.probe(super::parallel::statement_span(statement).start)?;
        match statement {
            Statement::Function(_) => {
                unreachable!("local functions are lifted out before this phase")
            }
            Statement::Binding {
                name,
                type_expression: None,
                value,
                ..
            } if let Some(read) = self.borrowable_read(value) => {
                // `token = tokens.get(index) ?? ""`: borrows the item.
                let lowered = self.lower_borrowed_read(value, read)?;
                let never = lowered.ty == CType::Never;
                self.bind(&name.name, lowered.value, lowered.ty, false);
                Ok(Value {
                    value: self.unit_value(),
                    ty: if never { CType::Never } else { CType::Unit },
                })
            }
            Statement::Binding { name, .. } => {
                let lowered = self.lower_binding_value(statement)?;
                let never = lowered.ty == CType::Never;
                self.bind(&name.name, lowered.value, lowered.ty, true);
                Ok(Value {
                    value: self.unit_value(),
                    ty: if never { CType::Never } else { CType::Unit },
                })
            }
            Statement::Expression(expression) => self.lower_expression(expression, used),
        }
    }

    /// The value a binding statement binds, converted to its declared type.
    pub(super) fn lower_binding_value(&mut self, statement: &Statement) -> Result<Value<'ctx>> {
        match statement {
            Statement::Binding {
                type_expression,
                value,
                ..
            } => {
                let hint = match type_expression {
                    Some(annotation) => self
                        .checked
                        .annotations
                        .get(&annotation.span)
                        .cloned()
                        .and_then(|ty| self.concretize(&ty)),
                    None => None,
                };
                let mut lowered = self.lower_with_hint(value, hint.as_ref())?;
                if let Some(annotation) = type_expression
                    && let Some(declared) = self.checked.annotations.get(&annotation.span).cloned()
                {
                    let target = self.adapt(&declared, &lowered.ty, value.span)?;
                    let converted = self.convert(lowered, &target, value.span)?;
                    lowered = Value {
                        value: converted,
                        ty: target,
                    };
                }
                Ok(lowered)
            }
            Statement::Expression(expression) => self.lower(expression),
            Statement::Function(_) => {
                unreachable!("local functions are lifted out before this phase")
            }
        }
    }

    // ----- Expressions -------------------------------------------------------

    /// Lowers an expression whose value is wanted.
    pub(super) fn lower(&mut self, expression: &Expression) -> Result<Value<'ctx>> {
        self.lower_expression(expression, true)
    }

    /// Lowers an expression where a type is expected. The hint picks the
    /// type of `none`, `[]` and functions passed by name.
    pub(super) fn lower_with_hint(
        &mut self,
        expression: &Expression,
        hint: Option<&CType>,
    ) -> Result<Value<'ctx>> {
        match (&expression.kind, hint) {
            (ExpressionKind::List(items), Some(CType::List(element))) if items.is_empty() => {
                let list = self.new_list(element, 0)?;
                Ok(Value {
                    value: list.into(),
                    ty: CType::List(element.clone()),
                })
            }
            (ExpressionKind::List(items), Some(CType::List(element))) => {
                self.lower_list(items, expression.span, Some(element))
            }
            (
                ExpressionKind::Binary {
                    operator: BinaryOperator::Pair,
                    left,
                    right,
                },
                Some(CType::Class(instance)),
            ) if self.is_pair_instance(*instance) => {
                // `"a" -> Shape.Circle(...)` in a list of `Pair<String, Shape>`.
                self.lower_pair(left, right, expression.span, Some(*instance))
            }
            (_, Some(CType::Function(function))) => {
                self.lower_function_value(expression, Some(&function.parameters))
            }
            (_, Some(target @ (CType::Map(..) | CType::Set(_)))) => {
                let value = self.lower(expression)?;
                let empty = match &value.ty {
                    CType::Map(key, _) | CType::Set(key) => **key == CType::Never,
                    _ => false,
                };
                if !empty || value.ty == *target {
                    return Ok(value);
                }
                let target = target.clone();
                let retyped = self.retype_empty_collection(value, &target, expression.span)?;
                Ok(Value {
                    value: retyped,
                    ty: target,
                })
            }
            (ExpressionKind::Call { .. }, Some(hint @ CType::Dynamic(_))) => {
                // A generic call whose type parameter only the place it goes
                // tells: `div([], [])` among `Html<Msg>` items.
                self.result_hint = Some(hint.clone());
                let value = self.lower(expression);
                self.result_hint = None;
                value
            }
            _ => self.lower(expression),
        }
    }

    /// Lowers an expression for a short use, without taking a reference when
    /// it is a binding. Returns whether the caller owns the value (and must
    /// release it).
    pub(super) fn lower_operand(&mut self, expression: &Expression) -> Result<(Value<'ctx>, bool)> {
        if let Some(read) = self.borrowable_read(expression) {
            return Ok((self.lower_borrowed_read(expression, read)?, false));
        }
        let name = match &expression.kind {
            ExpressionKind::Name(name) => Some(name.as_str()),
            ExpressionKind::SelfValue => Some("self"),
            _ => None,
        };
        if let Some(name) = name
            && let Some(local) = self.lookup(name)
        {
            return Ok((
                Value {
                    value: local.value,
                    ty: local.ty.clone(),
                },
                false,
            ));
        }
        if let Some(value) = self.borrowed_field(expression)? {
            return Ok((value, false));
        }
        Ok((self.lower(expression)?, true))
    }

    /// `order.customer.name` read for a short use, without counting: the
    /// binding it starts from holds the object, and objects do not change,
    /// so the field stays as long as the binding does. A list read for the
    /// last time is still taken from its object (reuse.rs), and so counted.
    fn borrowed_field(&mut self, expression: &Expression) -> Result<Option<Value<'ctx>>> {
        let mut fields = Vec::new();
        let mut inner = expression;
        while let ExpressionKind::Field { object, field } = &inner.kind {
            fields.push((inner.span, field));
            inner = object;
        }
        let name = match &inner.kind {
            ExpressionKind::Name(name) => name.as_str(),
            ExpressionKind::SelfValue => "self",
            _ => return Ok(None),
        };
        if fields.is_empty() {
            return Ok(None);
        }
        let Some(local) = self.lookup(name).cloned() else {
            return Ok(None);
        };
        // Every step must be a field of a class before any code is made.
        let mut ty = local.ty.clone();
        let mut steps = Vec::new();
        for (span, field) in fields.into_iter().rev() {
            let CType::Class(instance) = ty else {
                return Ok(None);
            };
            let Some(index) = self.field_index(instance, &field.name) else {
                return Ok(None);
            };
            let narrowed = self.checked.narrowed_fields.get(&span).copied();
            let kept = self.instances[instance].fields[index].clone();
            ty = match narrowed {
                Some((none, failure)) => kept.without(none, failure),
                None => kept.clone(),
            };
            steps.push((instance, index, kept, narrowed));
        }
        if self.last_uses.contains(&expression.span)
            && matches!(ty, CType::List(_) | CType::Map(..) | CType::Set(_))
        {
            return Ok(None);
        }
        let mut value = Value {
            value: local.value,
            ty: local.ty,
        };
        for (instance, index, kept, narrowed) in steps {
            let layout = self.instances[instance].llvm;
            let loaded =
                self.load_field(layout, value.value.into_pointer_value(), index as u32 + 2)?;
            value = match narrowed {
                Some((none, failure)) => self.strip(loaded, &kept, none, failure)?,
                None => Value {
                    value: loaded,
                    ty: kept,
                },
            };
        }
        Ok(Some(value))
    }

    /// `items.get(index) ?? fallback` where `items` is a list the function
    /// borrows from its caller and the fallback is a constant or leaves:
    /// the item can be borrowed from the list, which outlives everything
    /// the function holds (see borrow.rs). Returns the span of the `get`
    /// call.
    pub(super) fn borrowable_read(&mut self, expression: &Expression) -> Option<Span> {
        let ExpressionKind::Binary {
            operator: BinaryOperator::Default,
            left,
            right,
        } = &expression.kind
        else {
            return None;
        };
        let ExpressionKind::Call { callee, arguments } = &left.kind else {
            return None;
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return None;
        };
        let ExpressionKind::Name(name) = &object.kind else {
            return None;
        };
        if field.name != "get" || arguments.len() != 1 {
            return None;
        }
        let local = self.lookup(name)?.clone();
        let CType::List(element) = &local.ty else {
            return None;
        };
        if !self.state().lent.contains(&local.value) {
            return None;
        }
        let fits = match (&right.kind, &**element) {
            (ExpressionKind::Return(_) | ExpressionKind::Fail(_), _) => true,
            (ExpressionKind::String(parts), CType::String) => {
                parts.iter().all(|part| matches!(part, StringPart::Text(_)))
            }
            (ExpressionKind::Integer(_), CType::Int) => true,
            (ExpressionKind::Float(_), CType::Float) => true,
            (ExpressionKind::Bool(_), CType::Bool) => true,
            _ => false,
        };
        fits.then_some(left.span)
    }

    /// Lowers a read that `borrowable_read` accepted, without counting.
    pub(super) fn lower_borrowed_read(
        &mut self,
        expression: &Expression,
        read: Span,
    ) -> Result<Value<'ctx>> {
        self.borrowed_read = Some(read);
        let value = self.lower(expression);
        self.borrowed_read = None;
        let value = value?;
        // Like the list, the item outlives what the function holds: a tail
        // call may lend it too.
        self.state().lent.push(value.value);
        Ok(value)
    }

    /// Makes an operand owned, taking a reference if it was borrowed.
    pub(super) fn own(&mut self, value: Value<'ctx>, owned: bool) -> Result<Value<'ctx>> {
        if !owned {
            self.retain(value.value, &value.ty)?;
        }
        Ok(value)
    }

    /// Follows exposed fields from an object until it reaches the object
    /// that has `name` itself: `account.greeting()` acts on
    /// `account.owner`. Returns the value unchanged when it has `name`
    /// itself or is not a class instance.
    pub(super) fn reach_member(
        &mut self,
        mut value: Value<'ctx>,
        mut owned: bool,
        name: &str,
    ) -> Result<(Value<'ctx>, bool)> {
        while let CType::Class(instance) = value.ty
            && let Some(index) = self
                .checked
                .types
                .exposed_via(self.class_of(instance), name)
        {
            let layout = self.instances[instance].llvm;
            let ty = self.instances[instance].fields[index].clone();
            let loaded =
                self.load_field(layout, value.value.into_pointer_value(), index as u32 + 2)?;
            self.retain(loaded, &ty)?;
            self.done_with(&value, owned)?;
            value = Value { value: loaded, ty };
            owned = true;
        }
        Ok((value, owned))
    }

    /// Whether `name` reaches a value of this type through an exposed field.
    pub(super) fn has_exposed(&self, ty: &CType, name: &str) -> bool {
        matches!(ty, CType::Class(instance)
            if self.checked.types.exposed_via(self.class_of(*instance), name).is_some())
    }

    /// Releases an operand if the caller owned it.
    pub(super) fn done_with(&mut self, value: &Value<'ctx>, owned: bool) -> Result<()> {
        if owned {
            self.release(value.value, &value.ty)?;
        }
        Ok(())
    }

    pub(super) fn lower_expression(
        &mut self,
        expression: &Expression,
        used: bool,
    ) -> Result<Value<'ctx>> {
        let tail = std::mem::replace(&mut self.state().tail, false);
        if tail
            && self.result_hint.is_none()
            && matches!(expression.kind, ExpressionKind::Call { .. })
            && let Some(hint @ CType::Dynamic(_)) = self.exit_value_type()
        {
            // A generic call whose value the function gives back takes its
            // type parameters from the return type, like one bound to a
            // declared type: `unsafe_html("p", [], text)` in a function
            // giving `Html<Msg>` makes an `Html<Msg>`, not an `Html<Never>`.
            self.result_hint = Some(hint);
            self.state().tail = true;
            let value = self.lower_expression(expression, used);
            self.result_hint = None;
            return value;
        }
        if tail && let Some(value) = self.lower_accumulated(expression)? {
            return Ok(value);
        }
        let span = expression.span;
        match &expression.kind {
            ExpressionKind::Integer(value) => Ok(Value {
                value: self.int_literal(*value)?.into(),
                ty: CType::Int,
            }),
            ExpressionKind::BigInteger(digits) => Ok(Value {
                value: self.int_literal_text(digits)?.into(),
                ty: CType::Int,
            }),
            ExpressionKind::Float(value) => Ok(Value {
                value: self.context.f64_type().const_float(value.0).into(),
                ty: CType::Float,
            }),
            ExpressionKind::Bool(value) => Ok(Value {
                value: self.bool_constant(*value),
                ty: CType::Bool,
            }),
            ExpressionKind::None => Ok(Value {
                value: self.unit_value(),
                ty: CType::None,
            }),
            ExpressionKind::Unit => Ok(Value {
                value: self.unit_value(),
                ty: CType::Unit,
            }),
            ExpressionKind::String(parts) => self.lower_string(parts),
            ExpressionKind::Name(name) => self.lower_name(name, span),
            ExpressionKind::TypeApplied { .. } => Err(CodegenError::new(
                "internal error: type arguments left after type checking",
                span,
            )),
            ExpressionKind::SelfValue => self.lower_name("self", span),
            ExpressionKind::List(items) => self.lower_list(items, span, None),
            ExpressionKind::Unary { operator, operand } => {
                let value = self.lower(operand)?;
                let result: BasicValueEnum = match (operator, &value.ty) {
                    (UnaryOperator::Negate, CType::Int) => {
                        let word = value.value.into_int_value();
                        let negated = self.int_negate(word)?;
                        self.count_int(word, true)?;
                        negated.into()
                    }
                    (UnaryOperator::Negate, CType::Float) => self
                        .builder
                        .build_float_neg(value.value.into_float_value(), "")?
                        .into(),
                    (UnaryOperator::Not, CType::Bool) => self
                        .builder
                        .build_not(value.value.into_int_value(), "")?
                        .into(),
                    (_, CType::Never) => return Ok(value),
                    _ => unreachable!("checked unary operand"),
                };
                Ok(Value {
                    value: result,
                    ty: value.ty,
                })
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.lower_binary(*operator, left, right, span),
            ExpressionKind::Call { callee, arguments } => {
                self.lower_call(callee, arguments, span, tail)
            }
            ExpressionKind::Field { object, field } => {
                let value = self.lower_field(object, field, span)?;
                // A read of a narrowed path (`item.supplier` inside
                // `item.supplier ? a : b`) is known to be there.
                match self.checked.narrowed_fields.get(&span).copied() {
                    Some((none, failure)) => self.strip(value.value, &value.ty, none, failure),
                    None => Ok(value),
                }
            }
            ExpressionKind::Index { object, index } => {
                let (list, owned) = self.lower_operand(object)?;
                self.push_scope();
                if owned {
                    self.hold(list.value, &list.ty);
                }
                let index = self.lower(index)?;
                self.end_hold();
                if list.ty == CType::Never {
                    return Ok(list);
                }
                if index.ty == CType::Never {
                    self.done_with(&list, owned)?;
                    return Ok(index);
                }
                if let CType::Map(..) = list.ty {
                    let result = self.map_index(&list, index, expression.span)?;
                    self.done_with(&list, owned)?;
                    return Ok(result);
                }
                let CType::List(element) = list.ty.clone() else {
                    unreachable!("checked index on a list")
                };
                let index_value = index.value.into_int_value();
                // `get_item` takes the index word.
                let result = self.get_item(
                    list.value.into_pointer_value(),
                    &element,
                    index_value,
                    expression.span,
                )?;
                self.done_with(&list, owned)?;
                Ok(result)
            }
            ExpressionKind::PassUp(inner, _) => self.lower_pass_up(inner, span),
            ExpressionKind::Presence {
                subject,
                test,
                then_block,
                else_block,
                ..
            } => self.lower_presence(
                subject,
                *test == ValueTest::Both,
                then_block,
                else_block.as_ref(),
                span,
                used,
                tail,
            ),
            ExpressionKind::Choose {
                subject,
                test,
                when_present,
                when_absent,
                ..
            } => self.lower_choose(
                subject,
                *test == ValueTest::Both,
                when_present,
                when_absent,
                span,
                used,
                tail,
            ),
            ExpressionKind::Is { value, pattern } => {
                let (subject, owned) = self.lower_operand(value)?;
                let matched = self.append_block("is.match");
                let failed = self.append_block("is.fail");
                let merge = self.append_block("is.end");
                let mut bindings = Vec::new();
                self.test_pattern(
                    subject.value,
                    &subject.ty,
                    pattern,
                    (false, false),
                    failed,
                    &mut bindings,
                )?;
                self.builder.build_unconditional_branch(matched)?;
                self.builder.position_at_end(matched);
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(failed);
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(merge);
                let phi = self.builder.build_phi(self.context.bool_type(), "")?;
                phi.add_incoming(&[
                    (&self.bool_constant(true), matched),
                    (&self.bool_constant(false), failed),
                ]);
                self.done_with(&subject, owned)?;
                Ok(Value {
                    value: phi.as_basic_value(),
                    ty: CType::Bool,
                })
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => self.lower_if(
                condition,
                then_block,
                else_branch.as_deref(),
                span,
                used,
                tail,
            ),
            ExpressionKind::Match { subject, arms } => {
                self.lower_match(subject, arms, span, used, tail)
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                if used {
                    self.lower_lazy_for(variable, iterable, body)
                } else {
                    self.lower_for_statement(variable, iterable, body)
                }
            }
            ExpressionKind::Block(block) => {
                self.state().tail = tail;
                self.lower_block(block, used)
            }
            ExpressionKind::Atomic(block) => self.lower_atomic(block, used),
            ExpressionKind::With { bindings, body } => self.lower_with(bindings, body, used, span),
            ExpressionKind::Partial { function, captured } => {
                self.lower_partial(function, captured, None, span)
            }
            ExpressionKind::Foreign(call) => self.lower_foreign(call, span),
            ExpressionKind::Return(value) => self.lower_return(value.as_deref(), span),
            ExpressionKind::Fail(value) => self.lower_fail(value, span),
            ExpressionKind::Spread(_) => unreachable!("the annotation pass expands spreads"),
        }
    }

    fn lower_name(&mut self, name: &str, span: Span) -> Result<Value<'ctx>> {
        if let Some(local) = self.lookup(name).cloned() {
            self.retain(local.value, &local.ty)?;
            return Ok(Value {
                value: local.value,
                ty: local.ty,
            });
        }
        if self.function_names.contains_key(name) {
            let expression = Expression {
                kind: ExpressionKind::Name(name.to_string()),
                span,
            };
            return self.lower_function_value(&expression, None);
        }
        Err(CodegenError::new(
            format!("internal error: unknown name `{name}`"),
            span,
        ))
    }

    // ----- Strings -----------------------------------------------------------

    fn lower_string(&mut self, parts: &[StringPart]) -> Result<Value<'ctx>> {
        if let Some(first) = self.consumable_text(parts) {
            return self.lower_string_onto(first, &parts[1..]);
        }
        if parts.len() > 2 {
            return self.lower_string_at_once(parts);
        }
        let mut result: Option<PointerValue<'ctx>> = None;
        for part in parts {
            let piece = match part {
                StringPart::Text(text) => self.string_literal(text),
                StringPart::Interpolation(inner) => {
                    self.push_scope();
                    if let Some(previous) = result {
                        self.hold(previous.into(), &CType::String);
                    }
                    let value = self.lower(inner)?;
                    self.end_hold();
                    if value.ty == CType::Never {
                        return Ok(value);
                    }
                    self.text_of(value, inner.span)?.value.into_pointer_value()
                }
            };
            result = Some(match result {
                None => piece,
                Some(previous) => {
                    let joined = self
                        .call_runtime_value(
                            "destrier_string_concat",
                            &[previous.into(), piece.into()],
                        )?
                        .into_pointer_value();
                    self.release(previous.into(), &CType::String)?;
                    self.release(piece.into(), &CType::String)?;
                    joined
                }
            });
        }
        let value = result.unwrap_or_else(|| self.string_literal(""));
        Ok(Value {
            value: value.into(),
            ty: CType::String,
        })
    }

    /// The string a string's first part reads for the last time, when the
    /// function owns its reference (`"{out},"`, see reuse.rs): the string
    /// can then take the other parts at its end in place.
    fn consumable_text(&self, parts: &[StringPart]) -> Option<(String, Value<'ctx>)> {
        let Some(StringPart::Interpolation(first)) = parts.first() else {
            return None;
        };
        let ExpressionKind::Name(name) = &first.kind else {
            return None;
        };
        if !self.last_uses.contains(&first.span) {
            return None;
        }
        let local = self.lookup(name)?;
        (local.owned && local.ty == CType::String).then(|| {
            (
                name.clone(),
                Value {
                    value: local.value,
                    ty: CType::String,
                },
            )
        })
    }

    /// `"{text}..."` taking `text`'s reference: the rest is added to it in
    /// place when nothing else holds it (`destrier_string_append_all`).
    fn lower_string_onto(
        &mut self,
        (name, first): (String, Value<'ctx>),
        rest: &[StringPart],
    ) -> Result<Value<'ctx>> {
        self.consume_local(&name);
        if rest.is_empty() {
            return Ok(first);
        }
        let mut pieces = vec![first.value.into_pointer_value()];
        if let Some(value) = self.lower_pieces(rest, &mut pieces)? {
            return Ok(value);
        }
        self.join_pieces(&pieces, "destrier_string_append_all")
    }

    /// A string of three parts or more: the pieces are joined by one call,
    /// which sizes the result once, instead of two by two.
    fn lower_string_at_once(&mut self, parts: &[StringPart]) -> Result<Value<'ctx>> {
        let mut pieces = Vec::with_capacity(parts.len());
        if let Some(value) = self.lower_pieces(parts, &mut pieces)? {
            return Ok(value);
        }
        self.join_pieces(&pieces, "destrier_string_concat_all")
    }

    /// The text of each part, owned, added to `pieces`; a value of type
    /// `Never` when a part leaves.
    fn lower_pieces(
        &mut self,
        parts: &[StringPart],
        pieces: &mut Vec<PointerValue<'ctx>>,
    ) -> Result<Option<Value<'ctx>>> {
        self.push_scope();
        for piece in pieces.iter() {
            self.hold((*piece).into(), &CType::String);
        }
        for part in parts {
            let piece = match part {
                StringPart::Text(text) => self.string_literal(text),
                StringPart::Interpolation(inner) => {
                    let value = self.lower(inner)?;
                    if value.ty == CType::Never {
                        self.end_hold();
                        return Ok(Some(value));
                    }
                    self.text_of(value, inner.span)?.value.into_pointer_value()
                }
            };
            self.hold(piece.into(), &CType::String);
            pieces.push(piece);
        }
        self.end_hold();
        Ok(None)
    }

    /// One call joining `pieces` (owned) with the runtime's `runtime`, which takes an
    /// array of them and its length.
    fn join_pieces(&mut self, pieces: &[PointerValue<'ctx>], runtime: &str) -> Result<Value<'ctx>> {
        let array_type = self.pointer_type().array_type(pieces.len() as u32);
        let function = self.current_function();
        let entry = function.get_first_basic_block().expect("entry block");
        let saved = self.current_block();
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let array = self.builder.build_alloca(array_type, "pieces")?;
        self.builder.position_at_end(saved);
        let i64_type = self.context.i64_type();
        for (index, piece) in pieces.iter().enumerate() {
            let slot = unsafe {
                self.builder.build_in_bounds_gep(
                    array_type,
                    array,
                    &[
                        i64_type.const_zero(),
                        i64_type.const_int(index as u64, false),
                    ],
                    "piece",
                )?
            };
            self.builder.build_store(slot, *piece)?;
        }
        let count = i64_type.const_int(pieces.len() as u64, false);
        let joined = self.call_runtime_value(runtime, &[array.into(), count.into()])?;
        Ok(Value {
            value: joined,
            ty: CType::String,
        })
    }

    // ----- Lists -------------------------------------------------------------

    /// A list of `length` elements, to be filled by the caller. An empty one
    /// is a constant: nothing adds to a list in place unless its count is one.
    pub(super) fn new_list(&mut self, element: &CType, length: u64) -> Result<PointerValue<'ctx>> {
        let info = self.type_info(element)?;
        let length = self.context.i64_type().const_int(length, false);
        if length.is_null() {
            let layout = self.list_struct();
            return Ok(self.constant_object(layout, &[length.into(), info.into()]));
        }
        Ok(self
            .call_runtime_value("destrier_list_new", &[info.into(), length.into()])?
            .into_pointer_value())
    }

    /// A list whose items are all constants (`["a", "b"]`): one constant
    /// that every evaluation gives, as an object of constants is.
    fn constant_list(
        &mut self,
        element: &CType,
        items: &[BasicValueEnum<'ctx>],
    ) -> Result<Option<PointerValue<'ctx>>> {
        let array = match self.llvm_type(element) {
            BasicTypeEnum::IntType(ty) => {
                let items: Vec<_> = items.iter().map(|item| item.into_int_value()).collect();
                ty.const_array(&items)
            }
            BasicTypeEnum::FloatType(ty) => {
                let items: Vec<_> = items.iter().map(|item| item.into_float_value()).collect();
                ty.const_array(&items)
            }
            BasicTypeEnum::PointerType(ty) => {
                let items: Vec<_> = items.iter().map(|item| item.into_pointer_value()).collect();
                ty.const_array(&items)
            }
            BasicTypeEnum::StructType(ty) => {
                let items: Vec<_> = items.iter().map(|item| item.into_struct_value()).collect();
                ty.const_array(&items)
            }
            _ => return Ok(None),
        };
        let i64_type = self.context.i64_type();
        let info = self.type_info(element)?;
        let length = i64_type.const_int(items.len() as u64, false);
        // As `list_struct` lays it out. No numbers of eight bytes keep the
        // items at byte 32 where a pointer takes four, too.
        let align = i64_type.const_array(&[]);
        let fields: [BasicValueEnum<'ctx>; 4] =
            [length.into(), info.into(), align.into(), array.into()];
        let mut types = self.header_types().to_vec();
        types.extend(fields.iter().map(|field| field.get_type()));
        let layout = self.context.struct_type(&types, false);
        Ok(Some(self.constant_object(layout, &fields)))
    }

    /// A copy of a list (owned, released here) with each item converted
    /// to `to`: a list of `Command<Never>` given where `Command<Msg>` goes.
    pub(super) fn convert_list(
        &mut self,
        list: PointerValue<'ctx>,
        from: &CType,
        to: &CType,
        span: Span,
    ) -> Result<PointerValue<'ctx>> {
        let i64_type = self.context.i64_type();
        let length = self.list_length(list)?;
        let info = self.type_info(to)?;
        let copy = self
            .call_runtime_value("destrier_list_new", &[info.into(), length.into()])?
            .into_pointer_value();
        let function = self
            .current_block()
            .get_parent()
            .expect("the block is in a function");
        let entry = self.current_block();
        let head = self.context.append_basic_block(function, "convert.head");
        let body = self.context.append_basic_block(function, "convert.body");
        let done = self.context.append_basic_block(function, "convert.done");
        self.builder.build_unconditional_branch(head)?;
        self.builder.position_at_end(head);
        let index = self.builder.build_phi(i64_type, "index")?;
        index.add_incoming(&[(&i64_type.const_zero(), entry)]);
        let current = index.as_basic_value().into_int_value();
        let more = self
            .builder
            .build_int_compare(IntPredicate::SLT, current, length, "")?;
        self.builder.build_conditional_branch(more, body, done)?;
        self.builder.position_at_end(body);
        let source = self.element_pointer(list, from, current)?;
        let item = self.builder.build_load(self.llvm_type(from), source, "")?;
        self.retain(item, from)?;
        let converted = self.convert(
            Value {
                value: item,
                ty: from.clone(),
            },
            to,
            span,
        )?;
        let target = self.element_pointer(copy, to, current)?;
        self.builder.build_store(target, converted)?;
        let next = self
            .builder
            .build_int_add(current, i64_type.const_int(1, false), "")?;
        index.add_incoming(&[(&next, self.current_block())]);
        self.builder.build_unconditional_branch(head)?;
        self.builder.position_at_end(done);
        self.release(list.into(), &CType::List(Rc::new(from.clone())))?;
        Ok(copy)
    }

    pub(super) fn list_length(&self, list: PointerValue<'ctx>) -> Result<IntValue<'ctx>> {
        Ok(self
            .load_field(self.list_struct(), list, 2)?
            .into_int_value())
    }

    pub(super) fn element_pointer(
        &self,
        list: PointerValue<'ctx>,
        element: &CType,
        index: IntValue<'ctx>,
    ) -> Result<PointerValue<'ctx>> {
        let offset = self.context.i64_type().const_int(32, false);
        let data = unsafe {
            self.builder
                .build_gep(self.context.i8_type(), list, &[offset], "")?
        };
        Ok(unsafe {
            self.builder
                .build_gep(self.llvm_type(element), data, &[index], "")?
        })
    }

    /// The element at `index`, borrowed.
    pub(super) fn load_element(
        &self,
        list: PointerValue<'ctx>,
        element: &CType,
        index: IntValue<'ctx>,
    ) -> Result<BasicValueEnum<'ctx>> {
        let pointer = self.element_pointer(list, element, index)?;
        Ok(self
            .builder
            .build_load(self.llvm_type(element), pointer, "")?)
    }

    /// `list[index]`: the item (retained) or an `IndexError` failure. Takes
    /// the index word.
    fn get_item(
        &mut self,
        list: PointerValue<'ctx>,
        element: &CType,
        index: IntValue<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let instance = self
            .default_instance(self.index_error)
            .expect("IndexError has concrete fields");
        let ty = CType::fallible(element.clone(), CType::Class(instance));
        let length = self.list_length(list)?;
        let (position, small) = self.index_of_int(index)?;
        // Unsigned comparison also catches negative indexes.
        let below = self
            .builder
            .build_int_compare(IntPredicate::ULT, position, length, "")?;
        let inside = self.builder.build_and(small, below, "")?;
        let good = self.append_block("index.inside");
        let bad = self.append_block("index.outside");
        // An index out of range ends in a failure: rare.
        let branch = self.builder.build_conditional_branch(inside, good, bad)?;
        self.usually(branch)?;
        self.builder.position_at_end(good);
        let item = self.load_element(list, element, position)?;
        self.retain(item, element)?;
        let good_value = self.success(item, &ty)?;
        let good_end = self.current_block();
        self.builder.position_at_end(bad);
        let length_word = self.int_from_count(length)?;
        let error = self.build_object(
            instance,
            vec![
                Value {
                    value: index.into(),
                    ty: CType::Int,
                },
                Value {
                    value: length_word.into(),
                    ty: CType::Int,
                },
            ],
            span,
        )?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        let merge = self.append_block("index.end");
        self.builder.position_at_end(good_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(bad_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
        phi.add_incoming(&[(&good_value, good_end), (&bad_value, bad_end)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty,
        })
    }

    fn lower_list(
        &mut self,
        items: &[Expression],
        span: Span,
        hint: Option<&CType>,
    ) -> Result<Value<'ctx>> {
        // The item type the checker found, or the one expected here, picks
        // the type of empty items: `[[1], []]` holds two `List<Int>`.
        let checked = self
            .checked
            .expression_types
            .get(&span)
            .cloned()
            .and_then(|ty| self.concretize(&ty));
        let hint = match (hint, checked) {
            (Some(hint), _) if !hint.holds_never() => Some(hint.clone()),
            (_, Some(CType::List(element))) if !element.holds_never() => Some((*element).clone()),
            _ => None,
        };
        let mut values = Vec::new();
        let mut element = CType::Never;
        self.push_scope();
        for item in items {
            let value = self.lower_with_hint(item, hint.as_ref())?;
            self.hold(value.value, &value.ty);
            element = self.join(&element, &value.ty, item.span)?;
            values.push((value, item.span));
        }
        self.end_hold();
        // Items of an enum (or shape) expected here are stored as one: a
        // list of `Html<Never>` texts passed where `List<Html<Msg>>` goes.
        if let Some(hint @ CType::Dynamic(_)) = &hint
            && element != *hint
            && matches!(element, CType::Dynamic(_) | CType::Class(_))
        {
            element = hint.clone();
        }
        let mut converted = Vec::with_capacity(values.len());
        for (value, item_span) in values {
            converted.push(self.convert(value, &element, item_span)?);
        }
        if converted.iter().all(|item| is_constant(*item))
            && let Some(list) = self.constant_list(&element, &converted)?
        {
            return Ok(Value {
                value: list.into(),
                ty: CType::List(Rc::new(element)),
            });
        }
        let list = self.new_list(&element, converted.len() as u64)?;
        for (index, converted) in converted.into_iter().enumerate() {
            let index = self.context.i64_type().const_int(index as u64, false);
            let pointer = self.element_pointer(list, &element, index)?;
            self.builder.build_store(pointer, converted)?;
        }
        Ok(Value {
            value: list.into(),
            ty: CType::List(Rc::new(element)),
        })
    }

    // ----- Operators ---------------------------------------------------------

    /// `a -> b`: a `Pair` object.
    fn lower_pair(
        &mut self,
        left: &Expression,
        right: &Expression,
        span: Span,
        hint: Option<usize>,
    ) -> Result<Value<'ctx>> {
        let checked = self.checked.expression_types.get(&span).cloned();
        let concrete = match hint {
            Some(instance) => Some(CType::Class(instance)),
            None => checked.as_ref().and_then(|ty| self.concretize(ty)),
        };
        let Some(CType::Class(instance)) = concrete else {
            return Err(CodegenError::new(
                "code generation cannot pick concrete types for this pair",
                span,
            )
            .with_help("give the pair a concrete type where it is created"));
        };
        let first = self.lower(left)?;
        if first.ty == CType::Never {
            return Ok(first);
        }
        self.push_scope();
        self.hold(first.value, &first.ty);
        let second = self.lower(right)?;
        self.end_hold();
        if second.ty == CType::Never {
            self.discard(first)?;
            return Ok(second);
        }
        self.build_object(instance, vec![first, second], span)
    }

    fn lower_binary(
        &mut self,
        operator: BinaryOperator,
        left: &Expression,
        right: &Expression,
        span: Span,
    ) -> Result<Value<'ctx>> {
        match operator {
            BinaryOperator::Default => return self.lower_default(left, right, span),
            BinaryOperator::Pair => return self.lower_pair(left, right, span, None),
            BinaryOperator::And | BinaryOperator::Or => {
                return self.lower_logic(operator, left, right);
            }
            BinaryOperator::Add => {
                // A long text written over several lines.
                if let (Some(mut text), Some(rest)) = (literal_text(left), literal_text(right)) {
                    text.push_str(&rest);
                    return Ok(Value {
                        value: self.string_literal(&text).into(),
                        ty: CType::String,
                    });
                }
            }
            _ => {}
        }
        let (left_value, left_owned) = self.lower_operand(left)?;
        self.push_scope();
        if left_owned {
            self.hold(left_value.value, &left_value.ty);
        }
        let (right_value, right_owned) = self.lower_operand(right)?;
        self.end_hold();
        if left_value.ty == CType::Never || right_value.ty == CType::Never {
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Never,
            });
        }
        // `Int` arithmetic and comparisons release their own operands, on
        // the path that may hold a big number (see `int_arithmetic_owned`).
        let int_owned = [left_owned, right_owned];
        let mut released = false;
        let mut left_taken = false;
        let result = match operator {
            BinaryOperator::Add if matches!(left_value.ty, CType::List(_)) => {
                let checked = self.checked.expression_types.get(&span).cloned();
                let Some(list_type) = checked.as_ref().and_then(|ty| self.concretize(ty)) else {
                    return Err(CodegenError::new(
                        "code generation cannot pick concrete types for this `+`",
                        span,
                    ));
                };
                // Both lists stay borrowed and the joined list is new, unless
                // the left one is given up (a temporary, or a binding read
                // for the last time): the items are then added in place when
                // nothing else holds it, as `append_all` does.
                let (left_list, left_converted) =
                    self.list_operand(&left_value, &list_type, span)?;
                let (right_list, right_converted) =
                    self.list_operand(&right_value, &list_type, span)?;
                let consumed = if left_converted || left_value.ty != list_type {
                    None
                } else {
                    self.consumable(left, &left_value, left_owned)
                };
                let function = if left_converted || consumed.is_some() {
                    "destrier_list_append_all_owned"
                } else {
                    "destrier_list_append_all"
                };
                self.give_up_field(&consumed)?;
                let joined = self.call_runtime_value(function, &[left_list, right_list])?;
                match consumed {
                    Some(Consumable::Temporary | Consumable::Field(..)) => left_taken = true,
                    Some(Consumable::Binding(name)) => self.consume_local(&name),
                    None => {}
                }
                if right_converted {
                    self.release(right_list, &list_type)?;
                }
                Value {
                    value: joined,
                    ty: list_type,
                }
            }
            BinaryOperator::Divide | BinaryOperator::Remainder
                if left_value.ty == CType::Int
                    && !crate::checker::never_zero(right, &self.checked.expression_types) =>
            {
                self.checked_divide(operator, &left_value, &right_value, span)?
            }
            BinaryOperator::Add
            | BinaryOperator::Subtract
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Remainder => {
                released = left_value.ty == CType::Int;
                self.arithmetic(operator, &left_value, &right_value, int_owned)?
            }
            BinaryOperator::Equal | BinaryOperator::NotEqual => {
                let equal = self.equal(&left_value, &right_value, left_owned, right_owned, span)?;
                let value = if operator == BinaryOperator::NotEqual {
                    self.builder.build_not(equal, "")?
                } else {
                    equal
                };
                // `equals` methods consume their operands.
                return Ok(Value {
                    value: value.into(),
                    ty: CType::Bool,
                });
            }
            BinaryOperator::Less
            | BinaryOperator::LessOrEqual
            | BinaryOperator::Greater
            | BinaryOperator::GreaterOrEqual => {
                released = left_value.ty == CType::Int;
                self.compare(operator, &left_value, &right_value, int_owned)?
            }
            BinaryOperator::RangeExclusive | BinaryOperator::RangeInclusive => {
                let inclusive = self
                    .context
                    .i64_type()
                    .const_int((operator == BinaryOperator::RangeInclusive) as u64, false);
                let generator = self.call_runtime_value(
                    "destrier_range",
                    &[left_value.value, right_value.value, inclusive.into()],
                )?;
                Value {
                    value: generator,
                    ty: CType::Generator(Rc::new(CType::Int)),
                }
            }
            _ => unreachable!("handled above"),
        };
        if !released {
            self.done_with(&left_value, left_owned && !left_taken)?;
            self.done_with(&right_value, right_owned)?;
        }
        Ok(result)
    }

    fn arithmetic(
        &mut self,
        operator: BinaryOperator,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        int_owned: [bool; 2],
    ) -> Result<Value<'ctx>> {
        let value: BasicValueEnum = match &left.ty {
            CType::Int => {
                let (a, b) = (left.value.into_int_value(), right.value.into_int_value());
                match operator {
                    BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                        self.int_arithmetic_owned(operator, a, b, int_owned)?.into()
                    }
                    // A divisor that is never zero.
                    _ => self.int_divide_owned(operator, a, b, int_owned)?.into(),
                }
            }
            CType::Float => {
                let (a, b) = (
                    left.value.into_float_value(),
                    right.value.into_float_value(),
                );
                match operator {
                    BinaryOperator::Add => self.builder.build_float_add(a, b, "")?.into(),
                    BinaryOperator::Subtract => self.builder.build_float_sub(a, b, "")?.into(),
                    BinaryOperator::Multiply => self.builder.build_float_mul(a, b, "")?.into(),
                    BinaryOperator::Divide => self.builder.build_float_div(a, b, "")?.into(),
                    _ => self.builder.build_float_rem(a, b, "")?.into(),
                }
            }
            CType::String | CType::Bytes => {
                self.call_runtime_value("destrier_string_concat", &[left.value, right.value])?
            }
            _ => unreachable!("checked arithmetic operands"),
        };
        Ok(Value {
            value,
            ty: left.ty.clone(),
        })
    }

    /// `Int` `/` or `%` by a divisor that may be zero: the result, or a
    /// `DivisionByZero` failure.
    fn checked_divide(
        &mut self,
        operator: BinaryOperator,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let instance = self
            .default_instance(self.division_by_zero)
            .expect("DivisionByZero has concrete fields");
        let ty = CType::fallible(CType::Int, CType::Class(instance));
        let (a, b) = (left.value.into_int_value(), right.value.into_int_value());
        let zero = self.int_is_zero(b)?;
        let good = self.append_block("divide.nonzero");
        let bad = self.append_block("divide.zero");
        self.builder.build_conditional_branch(zero, bad, good)?;
        self.builder.position_at_end(good);
        let quotient = self.int_divide(operator, a, b)?;
        let good_value = self.success(quotient.into(), &ty)?;
        let good_end = self.current_block();
        self.builder.position_at_end(bad);
        // The error keeps the dividend, which is borrowed here.
        self.count_int(a, false)?;
        let error = self.build_object(
            instance,
            vec![Value {
                value: a.into(),
                ty: CType::Int,
            }],
            span,
        )?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        let merge = self.append_block("divide.end");
        self.builder.position_at_end(good_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(bad_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
        phi.add_incoming(&[(&good_value, good_end), (&bad_value, bad_end)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty,
        })
    }

    /// `base.power(exponent)` (both borrowed): the power, or, unless the
    /// exponent is a literal, a `NegativeExponent` failure keeping the
    /// exponent when it is below zero.
    pub(super) fn int_power(
        &mut self,
        base: BasicValueEnum<'ctx>,
        exponent: BasicValueEnum<'ctx>,
        literal: bool,
        span: Span,
    ) -> Result<Value<'ctx>> {
        if literal {
            let value = self.call_runtime_value("destrier_int_power", &[base, exponent])?;
            return Ok(Value {
                value,
                ty: CType::Int,
            });
        }
        let instance = self
            .default_instance(self.negative_exponent)
            .expect("NegativeExponent has concrete fields");
        let ty = CType::fallible(CType::Int, CType::Class(instance));
        let order = self
            .call_runtime_value(
                "destrier_int_compare",
                &[exponent, self.small_int(0).into()],
            )?
            .into_int_value();
        let negative = self.builder.build_int_compare(
            IntPredicate::SLT,
            order,
            self.context.i64_type().const_zero(),
            "",
        )?;
        let good = self.append_block("power.exponent");
        let bad = self.append_block("power.negative");
        self.builder.build_conditional_branch(negative, bad, good)?;
        self.builder.position_at_end(good);
        let power = self.call_runtime_value("destrier_int_power", &[base, exponent])?;
        let good_value = self.success(power, &ty)?;
        let good_end = self.current_block();
        self.builder.position_at_end(bad);
        // The error keeps the exponent, which is borrowed here.
        self.count_int(exponent.into_int_value(), false)?;
        let error = self.build_object(
            instance,
            vec![Value {
                value: exponent,
                ty: CType::Int,
            }],
            span,
        )?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        let merge = self.append_block("power.end");
        self.builder.position_at_end(good_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(bad_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
        phi.add_incoming(&[(&good_value, good_end), (&bad_value, bad_end)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty,
        })
    }

    /// `Float.to_int()`: the value rounded toward zero, or a `FloatError`
    /// failure for infinity and NaN.
    pub(super) fn float_to_int(
        &mut self,
        number: BasicValueEnum<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let instance = self
            .default_instance(self.float_error)
            .expect("FloatError has concrete fields");
        let ty = CType::fallible(CType::Int, CType::Class(instance));
        let number = number.into_float_value();
        // `x - x` is 0 exactly when `x` is finite (NaN for infinity and NaN).
        let difference = self.builder.build_float_sub(number, number, "")?;
        let finite = self.builder.build_float_compare(
            inkwell::FloatPredicate::OEQ,
            difference,
            self.context.f64_type().const_zero(),
            "",
        )?;
        let good = self.append_block("to_int.finite");
        let bad = self.append_block("to_int.not_finite");
        self.builder.build_conditional_branch(finite, good, bad)?;
        self.builder.position_at_end(good);
        let integer = self.call_runtime_value("destrier_float_to_int", &[number.into()])?;
        let good_value = self.success(integer, &ty)?;
        let good_end = self.current_block();
        self.builder.position_at_end(bad);
        let error = self.build_object(
            instance,
            vec![Value {
                value: number.into(),
                ty: CType::Float,
            }],
            span,
        )?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        let merge = self.append_block("to_int.end");
        self.builder.position_at_end(good_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(bad_end);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
        phi.add_incoming(&[(&good_value, good_end), (&bad_value, bad_end)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty,
        })
    }

    /// `==`: built in for basic types, the `equals` method otherwise. Takes
    /// the operands as given by `lower_operand` and releases them.
    pub(super) fn equal(
        &mut self,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        left_owned: bool,
        right_owned: bool,
        span: Span,
    ) -> Result<IntValue<'ctx>> {
        if matches!(left.ty, CType::Optional(_)) || matches!(right.ty, CType::Optional(_)) {
            return self.equal_optional(left, right, left_owned, right_owned, span);
        }
        if self.checked.shape_equalities.contains(&span)
            && let Some(result) = self.equal_shapes(left, right, left_owned, right_owned, span)?
        {
            return Ok(result);
        }
        let result = match &left.ty {
            CType::Int => {
                self.int_equal(left.value.into_int_value(), right.value.into_int_value())?
            }
            CType::Bool => self.builder.build_int_compare(
                IntPredicate::EQ,
                left.value.into_int_value(),
                right.value.into_int_value(),
                "",
            )?,
            CType::Float => self.builder.build_float_compare(
                FloatPredicate::OEQ,
                left.value.into_float_value(),
                right.value.into_float_value(),
                "",
            )?,
            CType::String | CType::Bytes => self
                .call_runtime_value("destrier_string_equal", &[left.value, right.value])?
                .into_int_value(),
            CType::Unit => self.context.bool_type().const_int(1, false),
            CType::List(_) | CType::Map(..) | CType::Set(_) => {
                return self.equal_collections(left, right, left_owned, right_owned, span);
            }
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                return self.equal_pairs(left, right, left_owned, right_owned, span);
            }
            CType::Class(_) | CType::Dynamic(_)
                if self.enum_method(&left.ty, "equals").is_some() =>
            {
                let function = self.enum_method(&left.ty, "equals").expect("checked above");
                let receiver = self.own(left.clone(), left_owned)?;
                let argument = self.own(right.clone(), right_owned)?;
                let result =
                    self.call_enum_method_values(function, receiver, vec![argument], span)?;
                return Ok(result.value.into_int_value());
            }
            CType::Class(_) if self.has_exposed(&left.ty, "equals") => {
                let (inner, inner_owned) = self.reach_member(left.clone(), left_owned, "equals")?;
                return self.equal(&inner, right, inner_owned, right_owned, span);
            }
            CType::Class(instance) => {
                let class = self.class_of(*instance);
                let Some(callable) = self.method(class, "equals") else {
                    return Err(CodegenError::new(
                        "internal error: no `equals` method",
                        span,
                    ));
                };
                let receiver = self.own(left.clone(), left_owned)?;
                let argument = self.own(right.clone(), right_owned)?;
                let result = self.call_method_values(callable, receiver, vec![argument], span)?;
                return Ok(result.value.into_int_value());
            }
            _ => {
                return Err(CodegenError::new(
                    format!(
                        "code generation cannot compare `{}` values",
                        self.describe(&left.ty)
                    ),
                    span,
                ));
            }
        };
        self.done_with(left, left_owned)?;
        self.done_with(right, right_owned)?;
        Ok(result)
    }

    /// A borrowed list operand of `+` as a list of `list_type`, and whether
    /// it is a converted copy to release afterwards.
    fn list_operand(
        &mut self,
        value: &Value<'ctx>,
        list_type: &CType,
        span: Span,
    ) -> Result<(BasicValueEnum<'ctx>, bool)> {
        let holds_nothing =
            matches!(&value.ty, CType::List(inner) if matches!(**inner, CType::Never));
        if value.ty == *list_type || holds_nothing {
            return Ok((value.value, false));
        }
        let copy = self.own(value.clone(), false)?;
        Ok((self.convert(copy, list_type, span)?, true))
    }

    /// `==` on two pairs: their first parts are equal, then their second.
    fn equal_pairs(
        &mut self,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        left_owned: bool,
        right_owned: bool,
        span: Span,
    ) -> Result<IntValue<'ctx>> {
        if left.ty != right.ty {
            // Both are converted to the one the checker compares them as.
            let target = match self.checked.comparison_types.get(&span) {
                Some(false) => right.ty.clone(),
                _ => left.ty.clone(),
            };
            let mut converted = Vec::new();
            for (side, owned) in [(left, left_owned), (right, right_owned)] {
                let value = self.own(side.clone(), owned)?;
                let value = if side.ty == target {
                    value
                } else {
                    Value {
                        value: self.convert(value, &target, span)?,
                        ty: target.clone(),
                    }
                };
                converted.push(value);
            }
            return self.equal_pairs(&converted[0], &converted[1], true, true, span);
        }
        let CType::Class(instance) = left.ty else {
            unreachable!("a pair is a class");
        };
        let layout = self.instances[instance].llvm;
        let fields = self.instances[instance].fields.clone();
        let mut sides = Vec::new();
        for (index, field) in fields.iter().enumerate().take(2) {
            let mut parts = Vec::new();
            for pair in [left, right] {
                parts.push(Value {
                    value: self.load_field(
                        layout,
                        pair.value.into_pointer_value(),
                        index as u32 + 2,
                    )?,
                    ty: field.clone(),
                });
            }
            sides.push(parts);
        }
        let first = self.equal(&sides[0][0], &sides[0][1], false, false, span)?;
        let first_end = self.current_block();
        let next = self.append_block("equal.second");
        let merge = self.append_block("equal.pair");
        self.builder.build_conditional_branch(first, next, merge)?;
        self.builder.position_at_end(next);
        let second = self.equal(&sides[1][0], &sides[1][1], false, false, span)?;
        let second_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.context.bool_type(), "")?;
        phi.add_incoming(&[(&first, first_end), (&second, second_end)]);
        self.done_with(left, left_owned)?;
        self.done_with(right, right_owned)?;
        Ok(phi.as_basic_value().into_int_value())
    }

    /// `==` on two lists, maps or sets: the same length and equal items (or
    /// keys and values) in order. An empty literal (`[]`, `Map()`) compares
    /// with any list or map.
    fn equal_collections(
        &mut self,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        left_owned: bool,
        right_owned: bool,
        span: Span,
    ) -> Result<IntValue<'ctx>> {
        let holds_nothing = |ty: &CType| match ty {
            CType::List(inner) | CType::Set(inner) => matches!(**inner, CType::Never),
            CType::Map(key, _) => matches!(**key, CType::Never),
            _ => false,
        };
        // Two different types (`[Color.Red] == colors`) are both converted
        // to the one the checker compares them as.
        if !holds_nothing(&left.ty)
            && !holds_nothing(&right.ty)
            && left.ty != right.ty
            && let Some(left_side) = self.checked.comparison_types.get(&span).copied()
        {
            let target = if left_side {
                left.ty.clone()
            } else {
                right.ty.clone()
            };
            let mut converted = Vec::new();
            for (side, owned) in [(left, left_owned), (right, right_owned)] {
                let value = if side.ty == target {
                    self.own(side.clone(), owned)?
                } else {
                    let copy = self.own(side.clone(), owned)?;
                    let value = self.convert(copy, &target, span)?;
                    Value {
                        value,
                        ty: target.clone(),
                    }
                };
                converted.push(value);
            }
            return self.equal_collections(&converted[0], &converted[1], true, true, span);
        }
        // The type the comparison is made at: the side that holds something.
        let ty = if holds_nothing(&left.ty) {
            right.ty.clone()
        } else {
            left.ty.clone()
        };
        let result = if holds_nothing(&ty) {
            self.context.bool_type().const_int(1, false)
        } else if holds_nothing(&left.ty) || holds_nothing(&right.ty) {
            // One side is an empty literal: equal when the other is empty.
            let other = if holds_nothing(&left.ty) { right } else { left };
            let length = match &other.ty {
                CType::List(_) => self.list_length(other.value.into_pointer_value())?,
                _ => self
                    .call_runtime_value("destrier_map_length", &[other.value])?
                    .into_int_value(),
            };
            self.builder.build_int_compare(
                IntPredicate::EQ,
                length,
                self.context.i64_type().const_zero(),
                "",
            )?
        } else {
            let (function, equal) = match &ty {
                CType::List(element) => (
                    "destrier_list_equal",
                    self.equality_function(element, span)?
                        .as_global_value()
                        .as_pointer_value(),
                ),
                CType::Map(_, value) => (
                    "destrier_map_equal",
                    self.equality_function(value, span)?
                        .as_global_value()
                        .as_pointer_value(),
                ),
                _ => ("destrier_map_equal", self.null()),
            };
            self.call_runtime_value(function, &[left.value, right.value, equal.into()])?
                .into_int_value()
        };
        self.done_with(left, left_owned)?;
        self.done_with(right, right_owned)?;
        Ok(result)
    }

    /// `==` with an optional on either side: two present values compare as
    /// their type does, absence equals only absence.
    fn equal_optional(
        &mut self,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        left_owned: bool,
        right_owned: bool,
        span: Span,
    ) -> Result<IntValue<'ctx>> {
        let left_present = self.is_present(left.value, &left.ty)?;
        let right_present = self.is_present(right.value, &right.ty)?;
        let both = self.builder.build_and(left_present, right_present, "")?;
        let compare = self.append_block("equal.present");
        let other = self.append_block("equal.absent");
        let merge = self.append_block("equal.done");
        self.builder
            .build_conditional_branch(both, compare, other)?;

        self.builder.position_at_end(compare);
        let left_part = self.present_part(left.value, &left.ty)?;
        let right_part = self.present_part(right.value, &right.ty)?;
        let equal = self.equal(&left_part, &right_part, left_owned, right_owned, span)?;
        let compare_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;

        // One or both are absent: equal only when both are.
        self.builder.position_at_end(other);
        self.done_with(left, left_owned)?;
        self.done_with(right, right_owned)?;
        let neither = self.builder.build_or(left_present, right_present, "")?;
        let neither = self.builder.build_not(neither, "")?;
        let other_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;

        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.context.bool_type(), "")?;
        phi.add_incoming(&[(&equal, compare_end), (&neither, other_end)]);
        Ok(phi.as_basic_value().into_int_value())
    }

    fn compare(
        &mut self,
        operator: BinaryOperator,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        int_owned: [bool; 2],
    ) -> Result<Value<'ctx>> {
        let (signed, float) = match operator {
            BinaryOperator::Less => (IntPredicate::SLT, FloatPredicate::OLT),
            BinaryOperator::LessOrEqual => (IntPredicate::SLE, FloatPredicate::OLE),
            BinaryOperator::Greater => (IntPredicate::SGT, FloatPredicate::OGT),
            _ => (IntPredicate::SGE, FloatPredicate::OGE),
        };
        let value = match &left.ty {
            CType::Int => self.int_compare_owned(
                signed,
                left.value.into_int_value(),
                right.value.into_int_value(),
                int_owned,
            )?,
            CType::Float => self.builder.build_float_compare(
                float,
                left.value.into_float_value(),
                right.value.into_float_value(),
                "",
            )?,
            CType::String => {
                let order = self
                    .call_runtime_value("destrier_string_compare", &[left.value, right.value])?
                    .into_int_value();
                self.builder.build_int_compare(
                    signed,
                    order,
                    self.context.i64_type().const_zero(),
                    "",
                )?
            }
            _ => unreachable!("checked ordering operands"),
        };
        Ok(Value {
            value: value.into(),
            ty: CType::Bool,
        })
    }

    /// `&&` and `||`, which only evaluate their right side when needed.
    fn lower_logic(
        &mut self,
        operator: BinaryOperator,
        left: &Expression,
        right: &Expression,
    ) -> Result<Value<'ctx>> {
        let left_value = self.lower(left)?;
        if left_value.ty == CType::Never {
            return Ok(left_value);
        }
        let left_end = self.current_block();
        let evaluate_right = self.append_block("logic.right");
        let merge = self.append_block("logic.end");
        let condition = left_value.value.into_int_value();
        if operator == BinaryOperator::And {
            self.builder
                .build_conditional_branch(condition, evaluate_right, merge)?;
        } else {
            self.builder
                .build_conditional_branch(condition, merge, evaluate_right)?;
        }
        self.builder.position_at_end(evaluate_right);
        // What the left side's outcome tells of names, as the checker reads
        // it: `x is none || x.length() == 0`.
        let mut narrowed = Vec::new();
        condition_names(left, operator == BinaryOperator::And, &mut narrowed);
        let right_value = if narrowed.is_empty() {
            self.lower(right)?
        } else {
            self.push_scope();
            self.narrow_names(&narrowed)?;
            let value = self.lower(right)?;
            self.pop_scope()?;
            value
        };
        let right_end = self.current_block();
        let right_never = right_value.ty == CType::Never;
        if !right_never {
            self.builder.build_unconditional_branch(merge)?;
        }
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.context.bool_type(), "")?;
        let short = self.bool_constant(operator == BinaryOperator::Or);
        phi.add_incoming(&[(&short, left_end)]);
        if !right_never {
            phi.add_incoming(&[(&right_value.value, right_end)]);
        }
        Ok(Value {
            value: phi.as_basic_value(),
            ty: CType::Bool,
        })
    }

    // ----- Absence and failure -----------------------------------------------

    /// True when the value is present (and not a failure).
    pub(super) fn is_present(
        &self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
    ) -> Result<IntValue<'ctx>> {
        Ok(match ty {
            CType::Optional(_) => self.extract(value, 0)?.into_int_value(),
            CType::Fallible(..) => {
                let failed = self.extract(value, 0)?.into_int_value();
                self.builder.build_not(failed, "")?
            }
            CType::None => self.context.bool_type().const_zero(),
            _ => self.context.bool_type().const_int(1, false),
        })
    }

    /// Whether a presence block or choice takes its first branch: like
    /// [`Self::is_present`], and with `both` (`!?`), a `T? ! E` must also
    /// hold a value.
    fn has_value(
        &self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        both: bool,
    ) -> Result<IntValue<'ctx>> {
        let succeeded = self.is_present(value, ty)?;
        let CType::Fallible(success, _) = ty else {
            return Ok(succeeded);
        };
        if !both || !matches!(success.as_ref(), CType::Optional(_)) {
            return Ok(succeeded);
        }
        // The payload is only meaningful on success: `select` never reads
        // it otherwise.
        let payload = self.extract(value, 1)?;
        let present = self.is_present(payload, success)?;
        Ok(self
            .builder
            .build_select(
                succeeded,
                present,
                self.context.bool_type().const_zero(),
                "",
            )?
            .into_int_value())
    }

    /// The value with absence or failure removed, assuming they cannot
    /// happen. The result shares ownership with the input.
    pub(super) fn strip(
        &self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        none: bool,
        failure: bool,
    ) -> Result<Value<'ctx>> {
        Ok(match ty {
            CType::Fallible(success, error) => {
                let payload = self.extract(value, 1)?;
                let inner = if none {
                    self.strip(payload, success, true, false)?
                } else {
                    Value {
                        value: payload,
                        ty: (**success).clone(),
                    }
                };
                if failure {
                    inner
                } else {
                    let result_type = CType::Fallible(Rc::new(inner.ty.clone()), error.clone());
                    let failed = self.extract(value, 0)?;
                    let carried = self.extract(value, 2)?;
                    Value {
                        value: self.build_struct(&result_type, &[failed, inner.value, carried])?,
                        ty: result_type,
                    }
                }
            }
            CType::Optional(inner) if none => Value {
                value: self.extract(value, 1)?,
                ty: (**inner).clone(),
            },
            _ => Value {
                value,
                ty: ty.clone(),
            },
        })
    }

    /// The present part of a value tested by `value? { }`, `value ? a : b`
    /// and `??`: the inside of an optional, or the success of a failure.
    fn present_part(&self, value: BasicValueEnum<'ctx>, ty: &CType) -> Result<Value<'ctx>> {
        match ty {
            CType::Optional(_) => self.strip(value, ty, true, false),
            CType::Fallible(..) => self.strip(value, ty, false, true),
            _ => Ok(Value {
                value,
                ty: ty.clone(),
            }),
        }
    }

    /// Joins the branches of a value and continues after them.
    pub(super) fn finish_branches(
        &mut self,
        branches: Vec<Branch<'ctx>>,
        used: bool,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let live: Vec<Branch<'ctx>> = branches
            .into_iter()
            .filter(|branch| branch.value.ty != CType::Never)
            .collect();
        if live.is_empty() {
            self.start_dead_block();
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Never,
            });
        }
        let merge = self.append_block("merge");
        if !used {
            for branch in live {
                self.builder.position_at_end(branch.block);
                self.discard(branch.value)?;
                self.builder.build_unconditional_branch(merge)?;
            }
            self.builder.position_at_end(merge);
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Unit,
            });
        }
        let mut joined = CType::Never;
        for branch in &live {
            joined = self.join(&joined, &branch.value.ty, span)?;
        }
        let mut incoming = Vec::new();
        for branch in live {
            self.builder.position_at_end(branch.block);
            let converted = self.convert(branch.value, &joined, span)?;
            let end = self.current_block();
            self.builder.build_unconditional_branch(merge)?;
            incoming.push((converted, end));
        }
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&joined), "")?;
        for (value, block) in &incoming {
            phi.add_incoming(&[(value, *block)]);
        }
        Ok(Value {
            value: phi.as_basic_value(),
            ty: joined,
        })
    }

    /// Evaluates a subject that branches test: a binding is borrowed, any
    /// other value is held by a hidden binding until the scope ends.
    pub(super) fn subject(
        &mut self,
        expression: &Expression,
    ) -> Result<(Value<'ctx>, Option<String>)> {
        let (value, owned) = self.lower_operand(expression)?;
        let name = match &expression.kind {
            ExpressionKind::Name(name) => Some(name.clone()),
            _ => None,
        };
        if owned {
            self.bind(" subject", value.value, value.ty.clone(), true);
        }
        Ok((value, name))
    }

    /// `value?`
    fn lower_pass_up(&mut self, inner: &Expression, span: Span) -> Result<Value<'ctx>> {
        let value = self.lower(inner)?;
        let ty = value.ty.clone();
        if !matches!(ty, CType::Optional(_) | CType::Fallible(..) | CType::None) {
            return Ok(value);
        }
        let present = self.is_present(value.value, &ty)?;
        let good = self.append_block("pass_up.good");
        let bad = self.append_block("pass_up.bad");
        self.builder.build_conditional_branch(present, good, bad)?;

        self.builder.position_at_end(bad);
        match &ty {
            CType::Fallible(_, error) => {
                let carried = Value {
                    value: self.extract(value.value, 2)?,
                    ty: (**error).clone(),
                };
                self.leave_with_failure(carried, span)?;
            }
            _ => self.leave_with_none(span)?,
        }

        self.builder.position_at_end(good);
        match &ty {
            CType::None => {
                self.start_dead_block();
                Ok(Value {
                    value: self.unit_value(),
                    ty: CType::Never,
                })
            }
            _ => self.present_part(value.value, &ty),
        }
    }

    /// Leaves the function with a failure carrying `error` (owned).
    fn leave_with_failure(&mut self, error: Value<'ctx>, span: Span) -> Result<()> {
        match self.state().returns.base().clone() {
            Returns::Script => {
                let message = self.text_of(error, span)?;
                self.leave_with_exit_value(message.value)?;
            }
            Returns::Known(return_type) => {
                let CType::Fallible(_, expected) = &return_type else {
                    return Err(CodegenError::new(
                        "internal error: failure in a function that cannot fail",
                        span,
                    ));
                };
                let converted = self.convert(error, expected, span)?;
                let result = self.failure(converted, &return_type)?;
                self.leave_with_exit_value(result)?;
            }
            Returns::Inferring(mut found) => {
                found.push(CType::fallible(CType::Never, error.ty));
                self.state().returns = Returns::Inferring(found);
                self.builder.build_unreachable()?;
            }
            Returns::LazyBody | Returns::Node(_) => return Err(lazy_exit(span)),
        }
        self.start_dead_block();
        Ok(())
    }

    /// Leaves the function with what it returns, already converted: for the
    /// script, the message of the failure it passes up. In the function of a
    /// node, the value goes to the block's frame and the node returns 1.
    pub(super) fn leave_with_exit_value(&mut self, value: BasicValueEnum<'ctx>) -> Result<()> {
        // The resources of the `with` blocks being left are closed first, the
        // innermost first. Those opened inside the outermost atomic block
        // are closed before it may run again; the others just before leaving.
        let in_atomic = if self.state().atomic_retry.is_some() {
            self.close_resources(|depth| depth > 0)?
        } else {
            0
        };
        // A failure that comes from a transaction conflicting with another
        // runs the outermost atomic block again (the runtime decides, and
        // then cancels the open blocks itself).
        if let Some((start, tries, scopes)) = self.state().atomic_retry {
            let i64_type = self.context.i64_type();
            let depth = i64_type.const_int(self.state().atomic_depth as u64, false);
            let tried = self.builder.build_load(i64_type, tries, "tries")?;
            let again = self
                .call_runtime("destrier_atomic_retry", &[depth.into(), tried])?
                .expect("a value")
                .into_int_value();
            let again = self.builder.build_int_compare(
                IntPredicate::NE,
                again,
                i64_type.const_zero(),
                "",
            )?;
            let retry = self.append_block("atomic.retry");
            let leave = self.append_block("atomic.leave");
            self.builder.build_conditional_branch(again, retry, leave)?;
            self.builder.position_at_end(retry);
            let value_type = self.exit_value_type();
            if let Some(ty) = value_type {
                self.release(value, &ty)?;
            }
            self.release_locals_from(scopes)?;
            let next = self.builder.build_int_add(
                tried.into_int_value(),
                i64_type.const_int(1, false),
                "",
            )?;
            self.builder.build_store(tries, next)?;
            self.builder.build_unconditional_branch(start)?;
            self.builder.position_at_end(leave);
        }
        self.close_resources(move |depth| depth == 0 || in_atomic == 0)?;
        // Leaving cancels the atomic blocks still open. The script's exit
        // ends the program, which throws their staged effects away anyway.
        if !matches!(self.state().returns, Returns::Script) {
            for _ in 0..self.state().atomic_depth {
                self.call_runtime("destrier_atomic_abort", &[])?;
            }
        }
        match self.state().returns.clone() {
            Returns::Script => {
                self.call_runtime("destrier_script_failed", &[value])?;
                self.builder.build_unreachable()?;
            }
            Returns::Node(_) => {
                self.store_exit_value(value)?;
                self.release_all_locals()?;
                let one = self.context.i32_type().const_int(1, false);
                self.builder.build_return(Some(&one))?;
            }
            _ => {
                self.release_all_locals()?;
                let value = self.with_sum(value)?;
                self.builder.build_return(Some(&value))?;
            }
        }
        Ok(())
    }

    /// Runs the `close()` of the open `with` resources whose atomic depth
    /// `which` picks, innermost first, on an early exit: a failure of
    /// `close()` is dropped there, the exit's own value wins. Gives how many
    /// were closed.
    fn close_resources(&mut self, which: impl Fn(usize) -> bool) -> Result<usize> {
        let closing = std::mem::take(&mut self.state().closing);
        let mut closed = 0;
        let result = (|| {
            for resource in closing.iter().rev() {
                if !which(resource.depth) {
                    continue;
                }
                let value = self.close_resource(resource)?;
                self.discard(value)?;
                closed += 1;
            }
            Ok(())
        })();
        self.state().closing = closing;
        result.map(|_| closed)
    }

    /// Runs the `close()` of one resource, which the runtime no longer has to
    /// do.
    fn close_resource(&mut self, resource: &Closing<'ctx>) -> Result<Value<'ctx>> {
        let Some(opened) = resource.opened else {
            return self.lower(&resource.close);
        };
        self.call_runtime("destrier_with_closing", &[opened])?;
        let value = self.lower(&resource.close)?;
        self.call_runtime("destrier_with_closed", &[opened])?;
        Ok(value)
    }

    /// Tells the runtime about an open resource, bound to `name`, with a
    /// function that closes it: for a panic, `exit` or a signal, which leave
    /// the block without its code (runtime.c). Gives what the runtime calls
    /// it by, or `None` in a page, which nothing stops that way.
    fn watch_resource(
        &mut self,
        name: &str,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        close: &Expression,
    ) -> Result<Option<BasicValueEnum<'ctx>>> {
        if !self.threads {
            return Ok(None);
        }
        let pointer = self.context.ptr_type(AddressSpace::default());
        let function_name = self.fresh("with.close");
        let function = self.module.add_function(
            &function_name,
            self.context.void_type().fn_type(&[pointer.into()], false),
            Some(Linkage::Internal),
        );
        let llvm_type = self.llvm_type(ty);
        let returns = Returns::Known(CType::Unit);
        self.with_function(function, returns, |this| {
            let slot = function.get_nth_param(0).expect("the value");
            let held = this
                .builder
                .build_load(llvm_type, slot.into_pointer_value(), name)?;
            this.push_scope();
            this.bind(name, held, ty.clone(), false);
            let closed = this.lower(close)?;
            this.discard(closed)?;
            this.pop_scope()?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let slot = self.entry_alloca(ty)?;
        self.builder.build_store(slot, value)?;
        let size = llvm_type.size_of().expect("sized type");
        self.call_runtime(
            "destrier_with_open",
            &[
                function.as_global_value().as_pointer_value().into(),
                slot.into(),
                size.into(),
            ],
        )
    }

    /// `with name = value, ... { body }`: binds each resource, runs the block
    /// (on the pool like any block: it returns once all its statements are
    /// done), then calls `close()` on each, the last first. An early exit
    /// from inside closes them on the way out (`leave_with_exit_value`).
    /// When a `close()` can fail, the value is `T ! E`: the block's own
    /// failure first, else the first failure of the closes.
    fn lower_with(
        &mut self,
        bindings: &[WithBinding],
        body: &Block,
        used: bool,
        span: Span,
    ) -> Result<Value<'ctx>> {
        self.push_scope();
        let open = self.state().closing.len();
        let mut opened = 0;
        for binding in bindings {
            let value = self.lower(&binding.value)?;
            if value.ty == CType::Never {
                break;
            }
            self.bind(&binding.name.name, value.value, value.ty.clone(), true);
            let opened_as =
                self.watch_resource(&binding.name.name, value.value, &value.ty, &binding.close)?;
            let depth = self.state().atomic_depth;
            self.state().closing.push(Closing {
                close: binding.close.clone(),
                depth,
                opened: opened_as,
            });
            opened += 1;
        }
        if opened < bindings.len() {
            // A resource never came: what was opened was closed on the way out.
            self.state().closing.truncate(open);
            self.pop_scope()?;
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Never,
            });
        }
        // The resources are closed after the block's last call.
        self.state().tail = false;
        let value = self.lower_block(body, used);
        let resources = self.state().closing.split_off(open);
        let value = value?;
        if value.ty == CType::Never {
            self.pop_scope()?;
            return Ok(value);
        }
        let mut closes = Vec::new();
        for resource in resources.iter().rev() {
            closes.push(self.close_resource(resource)?);
        }
        self.pop_scope()?;
        let failing: Vec<CType> = closes
            .iter()
            .filter_map(|close| match &close.ty {
                CType::Fallible(_, error) => Some((**error).clone()),
                _ => None,
            })
            .collect();
        let Some(first_error) = failing.first().cloned() else {
            for close in closes {
                self.discard(close)?;
            }
            return Ok(value);
        };
        // The type of the whole: the block's value, failing with the block's
        // failure type when it has one, else with the first close's.
        let result_type = match &value.ty {
            CType::Fallible(..) => value.ty.clone(),
            other => CType::fallible(other.clone(), first_error),
        };
        let CType::Fallible(_, error_type) = result_type.clone() else {
            unreachable!("made fallible above")
        };
        let slot = self.entry_alloca(&result_type)?;
        let converted = self.convert(value, &result_type, span)?;
        self.builder.build_store(slot, converted)?;
        let llvm_type = self.llvm_type(&result_type);
        for close in closes {
            let CType::Fallible(_, close_error) = close.ty.clone() else {
                self.discard(close)?;
                continue;
            };
            let closed = self.is_present(close.value, &close.ty)?;
            let failed = self.append_block("with.close_failed");
            let replace = self.append_block("with.first_failure");
            let keep = self.append_block("with.later_failure");
            let next = self.append_block("with.closed");
            self.builder
                .build_conditional_branch(closed, next, failed)?;
            self.builder.position_at_end(failed);
            let error = Value {
                value: self.extract(close.value, 2)?,
                ty: (*close_error).clone(),
            };
            let so_far = self.builder.build_load(llvm_type, slot, "with.result")?;
            let still_good = self.is_present(so_far, &result_type)?;
            self.builder
                .build_conditional_branch(still_good, replace, keep)?;
            self.builder.position_at_end(replace);
            self.release(so_far, &result_type)?;
            let carried = self.convert(error.clone(), &error_type, span)?;
            let failure = self.failure(carried, &result_type)?;
            self.builder.build_store(slot, failure)?;
            self.builder.build_unconditional_branch(next)?;
            self.builder.position_at_end(keep);
            self.release(error.value, &error.ty)?;
            self.builder.build_unconditional_branch(next)?;
            self.builder.position_at_end(next);
        }
        let result = self.builder.build_load(llvm_type, slot, "with.result")?;
        Ok(Value {
            value: result,
            ty: result_type,
        })
    }

    /// `atomic { ... }`: the runtime stages file writes and holds printed
    /// text from the start of the block, and puts them in place only when
    /// the block finishes with a value that is not a failure. An early exit
    /// cancels the block (see `leave_with_exit_value`).
    ///
    /// The outermost atomic block of a function runs again when its
    /// database transaction conflicts with another one (Postgres runs it
    /// `SERIALIZABLE`): nothing it did is visible yet, so a new try cannot be
    /// told from a first one. The runtime decides, up to five tries.
    /// The databases an atomic block may write, for the runtime: their
    /// names, one per line, or `*` when the analysis cannot tell (a call it
    /// cannot follow). A SQLite transaction of a block that only reads a
    /// database need not hold the database's write lock (sql.c).
    fn atomic_writes(&self, block: &Block) -> String {
        use crate::graph::{FileUse, Target};
        let Some(plan) = self.plans.get(&block.span) else {
            return "*".to_string();
        };
        let mut databases = std::collections::BTreeSet::new();
        for node in &plan.nodes {
            for target in &node.effects {
                match target {
                    Target::Any | Target::Argument(_) => return "*".to_string(),
                    Target::Table(database, _, FileUse::Write) => {
                        databases.insert(database.clone());
                    }
                    _ => {}
                }
            }
        }
        databases
            .into_iter()
            .map(|name| format!("{name}\n"))
            .collect()
    }

    fn lower_atomic(&mut self, block: &Block, used: bool) -> Result<Value<'ctx>> {
        let i64_type = self.context.i64_type();
        let outermost = self.state().atomic_retry.is_none();
        let tries = self.entry_alloca(&CType::Int)?;
        self.builder.build_store(tries, i64_type.const_zero())?;
        let start = self.append_block("atomic.start");
        self.builder.build_unconditional_branch(start)?;
        self.builder.position_at_end(start);
        let writes = self.atomic_writes(block);
        let writes = self.string_literal(&writes);
        self.call_runtime("destrier_atomic_begin", &[writes.into()])?;
        self.state().atomic_depth += 1;
        if outermost {
            let scopes = self.state().scopes.len();
            self.state().atomic_retry = Some((start, tries, scopes));
        }
        // The block must finish before its effects are put in place, so its
        // last call cannot be a tail call.
        self.state().tail = false;
        let value = self.lower_block(block, used);
        self.state().atomic_depth -= 1;
        if outermost {
            self.state().atomic_retry = None;
        }
        let value = value?;
        let present = if let CType::Fallible(..) = &value.ty {
            let present = self.is_present(value.value, &value.ty)?;
            self.builder.build_int_z_extend(present, i64_type, "")?
        } else {
            i64_type.const_int(1, false)
        };
        let tried = self.builder.build_load(i64_type, tries, "tries")?;
        let again = self
            .call_runtime("destrier_atomic_end", &[present.into(), tried])?
            .expect("a value")
            .into_int_value();
        let again =
            self.builder
                .build_int_compare(IntPredicate::NE, again, i64_type.const_zero(), "")?;
        let retry = self.append_block("atomic.again");
        let done = self.append_block("atomic.done");
        self.builder.build_conditional_branch(again, retry, done)?;
        self.builder.position_at_end(retry);
        self.release(value.value, &value.ty)?;
        let next =
            self.builder
                .build_int_add(tried.into_int_value(), i64_type.const_int(1, false), "")?;
        self.builder.build_store(tries, next)?;
        self.builder.build_unconditional_branch(start)?;
        self.builder.position_at_end(done);
        Ok(value)
    }

    /// Leaves the function returning `none`.
    fn leave_with_none(&mut self, span: Span) -> Result<()> {
        match self.state().returns.base().clone() {
            Returns::Known(return_type) => {
                let result = self.none_of(&return_type);
                self.leave_with_exit_value(result)?;
            }
            Returns::Inferring(mut found) => {
                found.push(CType::None);
                self.state().returns = Returns::Inferring(found);
                self.builder.build_unreachable()?;
            }
            Returns::Script => {
                return Err(CodegenError::new(
                    "internal error: `none` passed up by the script",
                    span,
                ));
            }
            Returns::LazyBody | Returns::Node(_) => return Err(lazy_exit(span)),
        }
        self.start_dead_block();
        Ok(())
    }

    fn lower_return(&mut self, value: Option<&Expression>, span: Span) -> Result<Value<'ctx>> {
        let in_node = matches!(self.state().returns, Returns::Node(_));
        let returns = self.state().returns.base().clone();
        if matches!(returns, Returns::LazyBody) {
            return Err(lazy_exit(span));
        }
        // A node's function returns a status, so the call cannot be a tail
        // call there; nor where resources of `with` are closed on the way
        // out.
        self.state().tail = !in_node && self.state().closing.is_empty();
        let result = match value {
            Some(value) => self.lower(value)?,
            None => Value {
                value: self.unit_value(),
                ty: CType::Unit,
            },
        };
        self.state().tail = false;
        if result.ty != CType::Never {
            match returns {
                Returns::Known(return_type) => {
                    let converted = self.convert(result, &return_type, span)?;
                    self.leave_with_exit_value(converted)?;
                }
                Returns::Inferring(mut found) => {
                    found.push(result.ty);
                    self.state().returns = Returns::Inferring(found);
                    self.builder.build_unreachable()?;
                }
                _ => {
                    return Err(CodegenError::new(
                        "internal error: `return` in the script",
                        span,
                    ));
                }
            }
        }
        self.start_dead_block();
        Ok(Value {
            value: self.unit_value(),
            ty: CType::Never,
        })
    }

    fn lower_fail(&mut self, value: &Expression, span: Span) -> Result<Value<'ctx>> {
        let hint = match self.state().returns.base() {
            Returns::Known(CType::Fallible(_, error)) => Some((**error).clone()),
            _ => None,
        };
        let error = self.lower_with_hint(value, hint.as_ref())?;
        if error.ty != CType::Never {
            self.leave_with_failure(error, span)?;
        }
        Ok(Value {
            value: self.unit_value(),
            ty: CType::Never,
        })
    }

    /// `value ?? fallback`
    fn lower_default(
        &mut self,
        left: &Expression,
        right: &Expression,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let value = self.lower(left)?;
        let ty = value.ty.clone();
        if !matches!(ty, CType::Optional(_) | CType::Fallible(..) | CType::None) {
            return Ok(value);
        }
        let present = self.is_present(value.value, &ty)?;
        let good = self.append_block("default.present");
        let bad = self.append_block("default.absent");
        self.builder.build_conditional_branch(present, good, bad)?;
        let mut branches = Vec::new();

        self.builder.position_at_end(good);
        if ty != CType::None {
            let payload = self.present_part(value.value, &ty)?;
            branches.push(Branch {
                block: self.current_block(),
                value: payload,
            });
        }

        self.builder.position_at_end(bad);
        if let CType::Fallible(_, error) = &ty {
            let carried = self.extract(value.value, 2)?;
            self.release(carried, error)?;
        }
        let hint = match &ty {
            CType::Optional(inner) => Some((**inner).clone()),
            CType::Fallible(success, _) => Some((**success).clone()),
            _ => None,
        };
        let fallback = self.lower_with_hint(right, hint.as_ref())?;
        branches.push(Branch {
            block: self.current_block(),
            value: fallback,
        });
        self.finish_branches(branches, true, span)
    }

    /// `value? { ... } else { ... }`
    #[allow(clippy::too_many_arguments)]
    fn lower_presence(
        &mut self,
        subject: &Expression,
        both: bool,
        then_block: &Block,
        else_block: Option<&Block>,
        span: Span,
        used: bool,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        self.push_scope();
        let (value, name) = self.subject(subject)?;
        let present = self.has_value(value.value, &value.ty, both)?;
        let then_start = self.append_block("presence.then");
        let else_start = self.append_block("presence.else");
        self.builder
            .build_conditional_branch(present, then_start, else_start)?;

        self.builder.position_at_end(then_start);
        self.push_scope();
        if let Some(name) = &name {
            let narrowed = if both {
                self.strip(value.value, &value.ty, true, true)?
            } else {
                self.present_part(value.value, &value.ty)?
            };
            self.bind(name, narrowed.value, narrowed.ty, false);
        }
        self.state().tail = tail;
        self.enter_branch(then_block.span)?;
        let then_value = self.lower_block(then_block, used)?;
        self.pop_scope()?;
        let mut branches = vec![Branch {
            block: self.current_block(),
            value: then_value,
        }];

        self.builder.position_at_end(else_start);
        let else_value = match else_block {
            Some(block) => {
                self.enter_branch(block.span)?;
                self.state().tail = tail;
                self.lower_block(block, used)?
            }
            None => Value {
                value: self.unit_value(),
                ty: if used { CType::None } else { CType::Unit },
            },
        };
        if let (Some(_), Some(name)) = (else_block, &name)
            && else_value.ty == CType::Never
        {
            let (none, failure) = match &value.ty {
                CType::Optional(_) => (true, false),
                _ => (both, true),
            };
            self.exit_narrowing = Some(super::lower::ExitNarrowing {
                span,
                names: vec![NarrowedName {
                    name: name.clone(),
                    none,
                    failure,
                }],
            });
        }
        branches.push(Branch {
            block: self.current_block(),
            value: else_value,
        });
        let result = self.finish_branches(branches, used, span)?;
        let narrowing = self.exit_narrowing.take();
        self.pop_scope()?;
        self.exit_narrowing = narrowing;
        Ok(result)
    }

    /// `value ? a : b`
    #[allow(clippy::too_many_arguments)]
    fn lower_choose(
        &mut self,
        subject: &Expression,
        both: bool,
        when_present: &Expression,
        when_absent: &Expression,
        span: Span,
        used: bool,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        self.push_scope();
        let (value, name) = self.subject(subject)?;
        let present = self.has_value(value.value, &value.ty, both)?;
        let then_start = self.append_block("choose.present");
        let else_start = self.append_block("choose.absent");
        self.builder
            .build_conditional_branch(present, then_start, else_start)?;

        self.builder.position_at_end(then_start);
        self.push_scope();
        if let Some(name) = &name {
            let narrowed = if both {
                self.strip(value.value, &value.ty, true, true)?
            } else {
                self.present_part(value.value, &value.ty)?
            };
            self.bind(name, narrowed.value, narrowed.ty, false);
        }
        self.state().tail = tail;
        let then_value = self.lower_expression(when_present, used)?;
        self.pop_scope()?;
        let mut branches = vec![Branch {
            block: self.current_block(),
            value: then_value,
        }];

        self.builder.position_at_end(else_start);
        self.state().tail = tail;
        let else_value = self.lower_expression(when_absent, used)?;
        branches.push(Branch {
            block: self.current_block(),
            value: else_value,
        });
        let result = self.finish_branches(branches, used, span)?;
        self.pop_scope()?;
        Ok(result)
    }

    // ----- if ----------------------------------------------------------------

    /// The test of an `if`: a `Bool`, or a value with `to_bool()`.
    fn condition(&mut self, expression: &Expression) -> Result<Option<IntValue<'ctx>>> {
        let value = self.lower(expression)?;
        let (value, _) = self.reach_member(value, true, "to_bool")?;
        if let Some(function) = self.enum_method(&value.ty, "to_bool") {
            let result =
                self.call_enum_method_values(function, value, Vec::new(), expression.span)?;
            return Ok(Some(result.value.into_int_value()));
        }
        match &value.ty {
            CType::Bool => Ok(Some(value.value.into_int_value())),
            CType::Never => Ok(None),
            CType::Class(instance) => {
                let class = self.class_of(*instance);
                let Some(callable) = self.method(class, "to_bool") else {
                    return Err(CodegenError::new(
                        "internal error: no `to_bool` method",
                        expression.span,
                    ));
                };
                let result =
                    self.call_method_values(callable, value, Vec::new(), expression.span)?;
                Ok(Some(result.value.into_int_value()))
            }
            other => Err(CodegenError::new(
                format!(
                    "internal error: `{}` used as a condition",
                    self.describe(other)
                ),
                expression.span,
            )),
        }
    }

    fn lower_if(
        &mut self,
        condition: &Expression,
        then_block: &Block,
        else_branch: Option<&Expression>,
        span: Span,
        used: bool,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        // `if ui_target() <= 0 { desktop } else { page }` in `ui`: the
        // browser build and a page's renderer never run the desktop part,
        // so it is not compiled (nor the graphics engine it would bring in).
        if self.windowless
            && is_desktop_test(condition)
            && let Some(branch) = else_branch
        {
            self.state().tail = tail;
            return self.lower_expression(branch, used);
        }
        self.push_scope();
        let then_start = self.append_block("if.then");
        let else_start = self.append_block("if.else");
        let mut when_true = Vec::new();
        condition_names(condition, true, &mut when_true);
        let mut when_false = Vec::new();
        condition_names(condition, false, &mut when_false);
        let start_ownership;
        if let ExpressionKind::Is { value, pattern } = &condition.kind {
            // `if value is Pattern { }`: the pattern's bindings are visible in
            // the body.
            let (subject, _) = self.subject(value)?;
            let mut bindings = Vec::new();
            self.test_pattern(
                subject.value,
                &subject.ty,
                pattern,
                (false, false),
                else_start,
                &mut bindings,
            )?;
            self.builder.build_unconditional_branch(then_start)?;
            self.builder.position_at_end(then_start);
            start_ownership = self.ownership();
            self.push_scope();
            self.bind_matched(bindings)?;
        } else {
            match self.condition(condition)? {
                Some(test) => {
                    self.builder
                        .build_conditional_branch(test, then_start, else_start)?;
                }
                None => {
                    self.builder.build_unreachable()?;
                }
            }
            self.builder.position_at_end(then_start);
            start_ownership = self.ownership();
            self.push_scope();
        }

        self.narrow_names(&when_true)?;
        self.state().tail = tail && else_branch.is_some();
        self.enter_branch(then_block.span)?;
        let then_value = self.lower_block(then_block, used)?;
        self.pop_scope()?;
        let then_never = then_value.ty == CType::Never;
        let mut branches = vec![Branch {
            block: self.current_block(),
            value: then_value,
        }];
        let mut ownership = vec![self.ownership()];
        self.set_ownership(&start_ownership);

        self.builder.position_at_end(else_start);
        let else_value = match else_branch {
            Some(branch) => {
                if let ExpressionKind::Block(block) = &branch.kind {
                    self.enter_branch(block.span)?;
                }
                if !matches!(branch.kind, ExpressionKind::If { .. }) {
                    self.enter_branch(branch.span)?;
                }
                self.state().tail = tail;
                self.push_scope();
                self.narrow_names(&when_false)?;
                let value = self.lower_expression(branch, used)?;
                self.pop_scope()?;
                value
            }
            None => Value {
                value: self.unit_value(),
                ty: if used { CType::None } else { CType::Unit },
            },
        };
        branches.push(Branch {
            block: self.current_block(),
            value: else_value,
        });
        ownership.push(self.ownership());
        self.join_ownership(&mut branches, &ownership)?;
        let mut result = self.finish_branches(branches, used, span)?;
        if else_branch.is_none() && then_never {
            // `if c { return x }` is a statement, not something that never ends.
            if result.ty == CType::None || result.ty == CType::Never {
                result = Value {
                    value: self.unit_value(),
                    ty: CType::Unit,
                };
            }
            if !when_false.is_empty() {
                self.pop_scope()?;
                self.exit_narrowing = Some(ExitNarrowing {
                    span,
                    names: when_false,
                });
                return Ok(result);
            }
        }
        self.pop_scope()?;
        Ok(result)
    }

    // ----- for ---------------------------------------------------------------

    /// A `for` statement: runs at once.
    fn lower_for_statement(
        &mut self,
        variable: &Identifier,
        iterable: &Expression,
        body: &Block,
    ) -> Result<Value<'ctx>> {
        if let Some(value) = self.lower_map_walk(variable, iterable, body)? {
            return Ok(value);
        }
        let (source, owned) = self.lower_operand(iterable)?;
        if !self.debugging()
            && (self.lower_keyed_for(variable, &source, owned, body)?
                || self.lower_pipelined_for(variable, &source, owned, body)?)
        {
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Unit,
            });
        }
        self.run_for(variable, source, owned, iterable.span, body, None)
    }

    /// `for entry in map { ... }` (`map.entries()` after type checking) run
    /// in order: a walk of the map's tree, one pair at a time, instead of a
    /// list of every entry made first. `None` when the loop is not one.
    fn lower_map_walk(
        &mut self,
        variable: &Identifier,
        iterable: &Expression,
        body: &Block,
    ) -> Result<Option<Value<'ctx>>> {
        let ExpressionKind::Call { callee, arguments } = &iterable.kind else {
            return Ok(None);
        };
        let ExpressionKind::Field { object, field } = &callee.kind else {
            return Ok(None);
        };
        if field.name != "entries" || !arguments.is_empty() {
            return Ok(None);
        }
        let map_type = self.checked.expression_types.get(&object.span).cloned();
        if !matches!(
            map_type.as_ref().and_then(|ty| self.concretize(ty)),
            Some(CType::Map(..))
        ) {
            return Ok(None);
        }
        let entries = self.checked.expression_types.get(&iterable.span).cloned();
        let Some(CType::List(pair)) = entries.as_ref().and_then(|ty| self.concretize(ty)) else {
            return Ok(None);
        };
        let CType::Class(instance) = *pair else {
            return Ok(None);
        };
        if !self.debugging() && !self.for_runs_in_order(variable, &pair, body) {
            return Ok(None);
        }
        let (source, owned) = self.lower_operand(object)?;
        if source.ty == CType::Never {
            return Ok(Some(Value {
                value: self.unit_value(),
                ty: CType::Unit,
            }));
        }
        self.push_scope();
        if owned {
            self.bind(" source", source.value, source.ty.clone(), true);
        }
        let cursor = self.call_runtime_value("destrier_map_cursor", &[source.value])?;
        // An object released at the end of the scope, or when the body
        // leaves the function early, like a generator's iterator.
        self.bind(" cursor", cursor, CType::Generator(pair.clone()), true);
        let CType::Map(key, value) = source.ty.clone() else {
            return Err(CodegenError::new(
                "internal error: entries of a map",
                iterable.span,
            ));
        };
        let builder = self.pair_builder(instance, [&key, &value], iterable.span)?;
        let slot = self.entry_alloca(&pair)?;
        let header = self.append_block("for.header");
        let body_start = self.append_block("for.body");
        let exit = self.append_block("for.exit");
        self.builder.build_unconditional_branch(header)?;
        self.builder.position_at_end(header);
        let more = self
            .call_runtime_value(
                "destrier_map_cursor_next",
                &[
                    cursor,
                    builder.as_global_value().as_pointer_value().into(),
                    slot.into(),
                ],
            )?
            .into_int_value();
        self.builder
            .build_conditional_branch(more, body_start, exit)?;
        self.builder.position_at_end(body_start);
        let item = self.builder.build_load(self.llvm_type(&pair), slot, "")?;
        self.push_scope();
        self.bind(&variable.name, item, (*pair).clone(), true);
        self.loop_body(body, None)?;
        self.pop_scope()?;
        self.builder.build_unconditional_branch(header)?;
        self.builder.position_at_end(exit);
        self.pop_scope()?;
        Ok(Some(Value {
            value: self.unit_value(),
            ty: CType::Unit,
        }))
    }

    /// `(for item in items { ... }).to_list()` whose body may leave the
    /// function: a loop run in place, adding each body value to a list.
    pub(super) fn lower_eager_for(
        &mut self,
        variable: &Identifier,
        iterable: &Expression,
        body: &Block,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let checked = self.checked.expression_types.get(&span).cloned();
        let Some(CType::List(element)) = checked.as_ref().and_then(|ty| self.concretize(ty)) else {
            return Err(CodegenError::new(
                "code generation cannot pick a concrete type for this list",
                span,
            ));
        };
        let (source, owned) = self.lower_operand(iterable)?;
        let info = self.type_info(&element)?;
        let builder = self
            .call_runtime_value("destrier_list_builder_new", &[info.into()])?
            .into_pointer_value();
        self.push_scope();
        // Bound like a generator: an object released at the end of the
        // scope, or when the body leaves the function early.
        self.bind(
            " collected",
            builder.into(),
            CType::Generator(element.clone()),
            true,
        );
        self.run_for(
            variable,
            source,
            owned,
            iterable.span,
            body,
            Some((builder, (*element).clone())),
        )?;
        let list = self.call_runtime_value("destrier_list_builder_finish", &[builder.into()])?;
        self.pop_scope()?;
        Ok(Value {
            value: list,
            ty: CType::List(element),
        })
    }

    /// The body of a loop: discarded, or added to the list being built.
    fn loop_body(
        &mut self,
        body: &Block,
        collect: Option<&(PointerValue<'ctx>, CType)>,
    ) -> Result<()> {
        match collect {
            None => {
                let value = self.lower_block(body, false)?;
                self.discard(value)
            }
            Some((builder, element)) => {
                let value = self.lower_block(body, true)?;
                if value.ty == CType::Never {
                    return Ok(());
                }
                let converted = self.convert(value, element, body.span)?;
                let slot = self.entry_alloca(element)?;
                self.builder.build_store(slot, converted)?;
                self.call_runtime(
                    "destrier_list_builder_add",
                    &[(*builder).into(), slot.into()],
                )?;
                Ok(())
            }
        }
    }

    /// Runs a loop over an evaluated source (owned or borrowed).
    fn run_for(
        &mut self,
        variable: &Identifier,
        source: Value<'ctx>,
        owned: bool,
        source_span: Span,
        body: &Block,
        collect: Option<(PointerValue<'ctx>, CType)>,
    ) -> Result<Value<'ctx>> {
        self.push_scope();
        if owned {
            self.bind(" source", source.value, source.ty.clone(), true);
        }
        let i64_type = self.context.i64_type();
        match source.ty.clone() {
            CType::List(element) => {
                let list = source.value.into_pointer_value();
                let length = self.list_length(list)?;
                let before = self.current_block();
                let header = self.append_block("for.header");
                let body_start = self.append_block("for.body");
                let exit = self.append_block("for.exit");
                self.builder.build_unconditional_branch(header)?;
                self.builder.position_at_end(header);
                let index = self.builder.build_phi(i64_type, "index")?;
                index.add_incoming(&[(&i64_type.const_zero(), before)]);
                let index_value = index.as_basic_value().into_int_value();
                let more =
                    self.builder
                        .build_int_compare(IntPredicate::SLT, index_value, length, "")?;
                self.builder
                    .build_conditional_branch(more, body_start, exit)?;
                self.builder.position_at_end(body_start);
                let item = self.load_element(list, &element, index_value)?;
                self.retain(item, &element)?;
                self.push_scope();
                self.bind(&variable.name, item, (*element).clone(), true);
                self.loop_body(body, collect.as_ref())?;
                self.pop_scope()?;
                let next =
                    self.builder
                        .build_int_add(index_value, i64_type.const_int(1, false), "")?;
                let end = self.current_block();
                self.builder.build_unconditional_branch(header)?;
                index.add_incoming(&[(&next, end)]);
                self.builder.position_at_end(exit);
            }
            CType::Generator(element) => {
                // A loop that may stop early takes items one at a time, so
                // nothing is computed for items after the one it stops at.
                let start = if super::pipeline::body_may_leave(body) {
                    "destrier_generator_start_in_order"
                } else {
                    "destrier_generator_start"
                };
                let iterator = self.call_runtime_value(start, &[source.value])?;
                self.bind(" iterator", iterator, source.ty.clone(), true);
                let slot = self.entry_alloca(&element)?;
                let header = self.append_block("for.header");
                let body_start = self.append_block("for.body");
                let exit = self.append_block("for.exit");
                self.builder.build_unconditional_branch(header)?;
                self.builder.position_at_end(header);
                let more = self
                    .call_runtime_value("destrier_iterator_next", &[iterator, slot.into()])?
                    .into_int_value();
                self.builder
                    .build_conditional_branch(more, body_start, exit)?;
                self.builder.position_at_end(body_start);
                let item = self
                    .builder
                    .build_load(self.llvm_type(&element), slot, "")?;
                self.push_scope();
                self.bind(&variable.name, item, (*element).clone(), true);
                self.loop_body(body, collect.as_ref())?;
                self.pop_scope()?;
                self.builder.build_unconditional_branch(header)?;
                self.builder.position_at_end(exit);
            }
            CType::Never => {}
            other => {
                return Err(CodegenError::new(
                    format!("internal error: `for` over `{}`", self.describe(&other)),
                    source_span,
                ));
            }
        }
        self.pop_scope()?;
        Ok(Value {
            value: self.unit_value(),
            ty: CType::Unit,
        })
    }

    /// Stack memory for one value, allocated once in the function's entry.
    pub(super) fn entry_alloca(&self, ty: &CType) -> Result<PointerValue<'ctx>> {
        let function = self.current_function();
        let entry = function.get_first_basic_block().expect("entry block");
        let saved = self.current_block();
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let slot = self.builder.build_alloca(self.llvm_type(ty), "slot")?;
        self.builder.position_at_end(saved);
        Ok(slot)
    }

    /// A `for` expression used as a value: a lazy generator that maps its
    /// body over the source when consumed. The body becomes a function that
    /// reads the values it uses from a closure.
    fn lower_lazy_for(
        &mut self,
        variable: &Identifier,
        iterable: &Expression,
        body: &Block,
    ) -> Result<Value<'ctx>> {
        let (source, owned) = self.lower_operand(iterable)?;
        let element = match &source.ty {
            CType::List(element) | CType::Generator(element) => (**element).clone(),
            CType::Never => return Ok(source),
            other => {
                return Err(CodegenError::new(
                    format!("internal error: `for` over `{}`", self.describe(other)),
                    iterable.span,
                ));
            }
        };

        // The bindings the body uses from around it.
        let mut names = Vec::new();
        collect_names_in_block(body, &mut names);
        let mut captured: Vec<(String, BasicValueEnum<'ctx>, CType)> = Vec::new();
        for name in names {
            if captured.iter().any(|(other, _, _)| *other == name) {
                continue;
            }
            if let Some(local) = self.lookup(&name) {
                captured.push((name, local.value, local.ty.clone()));
            }
        }
        let captured_types: Vec<CType> = captured.iter().map(|(_, _, ty)| ty.clone()).collect();
        let layout = self.closure_struct(&captured_types);

        // void body(closure, item slot, result slot), the shape of an adapter.
        let pointer = self.pointer_type();
        let body_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh_inside("for.body");
        let function =
            self.module
                .add_function(&name, body_type, Some(inkwell::module::Linkage::Private));
        let names_and_types: Vec<(String, CType)> = captured
            .iter()
            .map(|(name, _, ty)| (name.clone(), ty.clone()))
            .collect();
        let element_for_body = element.clone();
        let variable_name = variable.name.clone();
        let (result_type, _) = self.with_function(function, Returns::LazyBody, |this| {
            this.push_scope();
            let closure = function
                .get_nth_param(0)
                .expect("closure")
                .into_pointer_value();
            for (index, (name, ty)) in names_and_types.iter().enumerate() {
                let value = this.load_field(layout, closure, index as u32 + 3)?;
                this.bind(name, value, ty.clone(), false);
            }
            let item_slot = function
                .get_nth_param(1)
                .expect("item")
                .into_pointer_value();
            let item = this
                .builder
                .build_load(this.llvm_type(&element_for_body), item_slot, "")?;
            this.bind(&variable_name, item, element_for_body.clone(), true);
            let value = this.lower_block(body, true)?;
            let result_type = value.ty.clone();
            if result_type != CType::Never {
                let out = function
                    .get_nth_param(2)
                    .expect("result")
                    .into_pointer_value();
                this.builder.build_store(out, value.value)?;
            }
            this.pop_scope()?;
            this.builder.build_return(None)?;
            Ok(result_type)
        })?;

        if matches!(result_type, CType::Unit | CType::Never | CType::None) {
            // A body without a value: the loop runs at once, as a statement.
            unsafe { function.delete() };
            if !self.debugging()
                && (self.lower_keyed_for(variable, &source, owned, body)?
                    || self.lower_pipelined_for(variable, &source, owned, body)?)
            {
                return Ok(Value {
                    value: self.unit_value(),
                    ty: CType::Unit,
                });
            }
            return self.run_for(variable, source, owned, iterable.span, body, None);
        }

        let generator = match &source.ty {
            CType::List(_) => {
                self.call_runtime_value("destrier_list_generator", &[source.value])?
            }
            _ => {
                self.retain(source.value, &source.ty)?;
                source.value
            }
        };
        self.done_with(&source, owned)?;
        let drop = self.closure_drop(&captured_types, layout)?;
        let closure = self.allocate(layout, drop)?;
        self.store_field(layout, closure, 2, self.null().into())?;
        for (index, (_, value, ty)) in captured.iter().enumerate() {
            self.retain(*value, ty)?;
            self.store_field(layout, closure, index as u32 + 3, *value)?;
        }
        let info = self.type_info(&result_type)?;
        // A body acting on no target may run for many values at once.
        let profile: BasicValueEnum<'ctx> = if self.block_is_pure(body) {
            self.new_profile().into()
        } else {
            self.null().into()
        };
        let mapped = self.call_runtime_value(
            "destrier_generator_map",
            &[
                generator,
                closure.into(),
                function.as_global_value().as_pointer_value().into(),
                info.into(),
                profile,
            ],
        )?;
        self.release(generator, &CType::Generator(Rc::new(element)))?;
        self.call_runtime("destrier_release", &[closure.into()])?;
        Ok(Value {
            value: mapped,
            ty: CType::Generator(Rc::new(result_type)),
        })
    }
}

fn lazy_exit(span: Span) -> CodegenError {
    CodegenError::new(
        "code generation cannot leave a function from inside a lazy `for` expression",
        span,
    )
    .with_help("the body runs later, when the generator is consumed; use a `for` statement, or handle absence and failure inside the body")
}

/// Every name used in a block, for working out what a closure captures.
pub(super) fn collect_names_in_block(block: &Block, names: &mut Vec<String>) {
    for statement in &block.statements {
        match statement {
            Statement::Binding { value, .. } => collect_names(value, names),
            Statement::Expression(expression) => collect_names(expression, names),
            Statement::Function(_) => {}
        }
    }
}

pub(super) fn collect_names(expression: &Expression, names: &mut Vec<String>) {
    match &expression.kind {
        ExpressionKind::Name(name) => names.push(name.clone()),
        ExpressionKind::TypeApplied { .. } => {}
        ExpressionKind::SelfValue => names.push("self".to_string()),
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    collect_names(inner, names);
                }
            }
        }
        ExpressionKind::List(items) => items.iter().for_each(|item| collect_names(item, names)),
        ExpressionKind::Partial { captured, .. } => {
            captured.iter().for_each(|item| collect_names(item, names))
        }
        ExpressionKind::Foreign(call) => call
            .arguments
            .iter()
            .for_each(|item| collect_names(item, names)),
        ExpressionKind::Unary { operand, .. } => collect_names(operand, names),
        ExpressionKind::Binary { left, right, .. } => {
            collect_names(left, names);
            collect_names(right, names);
        }
        ExpressionKind::Call { callee, arguments } => {
            collect_names(callee, names);
            for argument in arguments {
                collect_names(&argument.value, names);
            }
        }
        ExpressionKind::Field { object, .. } => collect_names(object, names),
        ExpressionKind::Index { object, index } => {
            collect_names(object, names);
            collect_names(index, names);
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => collect_names(inner, names),
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
            ..
        } => {
            collect_names(subject, names);
            collect_names_in_block(then_block, names);
            if let Some(block) = else_block {
                collect_names_in_block(block, names);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            collect_names(subject, names);
            collect_names(when_present, names);
            collect_names(when_absent, names);
        }
        ExpressionKind::Is { value, .. } => collect_names(value, names),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            collect_names(condition, names);
            collect_names_in_block(then_block, names);
            if let Some(branch) = else_branch {
                collect_names(branch, names);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            collect_names(subject, names);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    collect_names(guard, names);
                }
                collect_names(&arm.body, names);
            }
        }
        ExpressionKind::For { iterable, body, .. } => {
            collect_names(iterable, names);
            collect_names_in_block(body, names);
        }
        ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => {
            collect_names_in_block(block, names)
        }
        ExpressionKind::With { bindings, body } => {
            for binding in bindings {
                collect_names(&binding.value, names);
            }
            collect_names_in_block(body, names);
        }
        ExpressionKind::Return(value) => {
            if let Some(value) = value {
                collect_names(value, names);
            }
        }
        ExpressionKind::Integer(_)
        | ExpressionKind::BigInteger(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit => {}
    }
}

/// `ui_target() <= 0`: whether the program runs natively in a window.
pub(super) fn is_desktop_test(condition: &Expression) -> bool {
    let ExpressionKind::Binary {
        operator: crate::syntax::BinaryOperator::LessOrEqual,
        left,
        right,
    } = &condition.kind
    else {
        return false;
    };
    let ExpressionKind::Call { callee, arguments } = &left.kind else {
        return false;
    };
    arguments.is_empty()
        && matches!(&callee.kind, ExpressionKind::Name(name) if name == "ui_target" || name.ends_with(".ui_target"))
        && matches!(right.kind, ExpressionKind::Integer(0))
}

/// The text of a literal, or of literals added up; `None` for anything else.
fn literal_text(expression: &Expression) -> Option<String> {
    match &expression.kind {
        ExpressionKind::String(parts) => parts
            .iter()
            .map(|part| match part {
                StringPart::Text(text) => Some(text.as_str()),
                StringPart::Interpolation(_) => None,
            })
            .collect(),
        ExpressionKind::Binary {
            operator: BinaryOperator::Add,
            left,
            right,
        } => {
            let mut text = literal_text(left)?;
            text.push_str(&literal_text(right)?);
            Some(text)
        }
        _ => None,
    }
}
