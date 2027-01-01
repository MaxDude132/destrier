//! Calls, fields, constructors, function values and built-in functions.

use super::fold::SplitSource;
use super::types::CType;
use super::{Callable, CodegenError, FAST_CALL, Generator, Result, Returns, Value};
use crate::source::Span;
use crate::syntax::*;
use crate::types::Type;
use inkwell::IntPredicate;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, IntValue, PointerValue};
use std::rc::Rc;

/// The arguments of a call in the order they are written, each with the
/// parameter it goes to: positional ones first, then named ones.
fn order_arguments<'a>(
    names: &[String],
    arguments: &'a [Argument],
    span: Span,
) -> Result<Vec<(usize, &'a Expression)>> {
    let mut ordered = Vec::new();
    for (position, argument) in arguments.iter().enumerate() {
        let slot = match &argument.name {
            None => position,
            Some(name) => names
                .iter()
                .position(|parameter| *parameter == name.name)
                .ok_or_else(|| {
                    CodegenError::new(
                        format!("internal error: no parameter `{}`", name.name),
                        span,
                    )
                })?,
        };
        ordered.push((slot, &argument.value));
    }
    Ok(ordered)
}

/// How a method call may take its receiver's reference.
#[derive(Clone)]
pub(super) enum Consumable<'ctx> {
    /// A binding read for the last time.
    Binding(String),
    /// A value the call would release afterwards.
    Temporary,
    /// The same, read from a field that is not read again, of a binding the
    /// function owns: the object, and where the field is in it.
    Field(PointerValue<'ctx>, IntValue<'ctx>),
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// Evaluates arguments in the order written and returns them in
    /// parameter order.
    pub(super) fn evaluate_arguments(
        &mut self,
        names: &[String],
        hints: &[Option<CType>],
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Vec<Value<'ctx>>>> {
        Ok(self
            .evaluate_lent_arguments(names, hints, arguments, span, &[])?
            .map(|values| values.into_iter().map(|(value, _)| value).collect()))
    }

    /// Like `evaluate_arguments`, but an argument for a slot marked in
    /// `lent` that is a binding is not counted: it comes back with `false`
    /// (borrowed) instead of `true` (owned).
    pub(super) fn evaluate_lent_arguments(
        &mut self,
        names: &[String],
        hints: &[Option<CType>],
        arguments: &[Argument],
        span: Span,
        lent: &[bool],
    ) -> Result<Option<Vec<(Value<'ctx>, bool)>>> {
        let ordered = order_arguments(names, arguments, span)?;
        let mut values: Vec<Option<(Value<'ctx>, bool)>> = vec![None; names.len()];
        let mut never = false;
        // The arguments already evaluated are held in a scope of their own
        // while the next ones are: an early exit inside a later argument
        // (`f(items, read()?)`) then releases them with the other locals.
        // The call takes them over, so the scope ends without releasing.
        self.hold_receiver();
        for (slot, expression) in ordered {
            let (value, owned) = if lent.get(slot).copied().unwrap_or(false) {
                self.lower_operand(expression)?
            } else if let Some(value) = self.lower_handed_on(expression, !lent.is_empty())? {
                (value, true)
            } else {
                (
                    self.lower_with_hint(
                        expression,
                        hints.get(slot).and_then(|hint| hint.as_ref()),
                    )?,
                    true,
                )
            };
            never |= value.ty == CType::Never;
            if owned {
                self.hold(value.value, &value.ty);
            }
            values[slot] = Some((value, owned));
        }
        self.end_hold();
        if never {
            return Ok(None);
        }
        Ok(Some(
            values
                .into_iter()
                .map(|value| value.expect("the checker made sure every parameter has an argument"))
                .collect(),
        ))
    }

    /// An argument for a parameter the callee owns, when it is a binding
    /// read for the last time whose reference the function owns: that
    /// reference, handed on (see reuse.rs). With `fields`, a field of such a
    /// binding too, which its object gives up when nothing else holds it.
    fn lower_handed_on(
        &mut self,
        expression: &Expression,
        fields: bool,
    ) -> Result<Option<Value<'ctx>>> {
        if !self.last_uses.contains(expression) {
            return Ok(None);
        }
        if let Some(name) = super::reuse::binding(expression) {
            let Some(local) = self.lookup(name).cloned() else {
                return Ok(None);
            };
            if !local.owned {
                return Ok(None);
            }
            self.consume_local(name);
            return Ok(Some(Value {
                value: local.value,
                ty: local.ty,
            }));
        }
        if !fields || self.checked.narrowed_fields.contains_key(&expression.span) {
            return Ok(None);
        }
        let Some((ty, holder, offset)) = self.last_read_field(expression) else {
            return Ok(None);
        };
        let value = self.lower(expression)?;
        debug_assert!(value.ty == ty);
        self.give_up_field(&Some(Consumable::Field(holder, offset)))?;
        Ok(Some(value))
    }

    /// Before a call of a program's method whose `self` is owned, once the
    /// arguments are evaluated: hands the receiver on like an argument.
    fn hand_receiver_on(
        &mut self,
        callable: Callable,
        receiver: (Value<'ctx>, bool),
        taken: Option<Consumable<'ctx>>,
    ) -> Result<(Value<'ctx>, bool)> {
        let lent = self.borrowed_parameters(callable).first().copied();
        if receiver.1 || lent.unwrap_or(true) {
            return Ok(receiver);
        }
        match taken {
            Some(Consumable::Binding(name)) => self.consume_local(&name),
            Some(Consumable::Field(..)) => {
                self.retain(receiver.0.value, &receiver.0.ty)?;
                self.give_up_field(&taken)?;
            }
            _ => return Ok(receiver),
        }
        Ok((receiver.0, true))
    }

    pub(super) fn never(&mut self) -> Value<'ctx> {
        Value {
            value: self.unit_value(),
            ty: CType::Never,
        }
    }

    pub(super) fn lower_call(
        &mut self,
        callee: &Expression,
        arguments: &[Argument],
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        if let ExpressionKind::Field { object, field } = &callee.kind
            && field.name == "to_list"
            && let ExpressionKind::For {
                variable,
                iterable,
                body,
            } = &object.kind
            && self.checked.eager_fors.contains(&object.span)
        {
            return self.lower_eager_for(variable, iterable, body, span);
        }
        if let ExpressionKind::Name(name) = &callee.kind
            && self.lookup(name).is_none()
        {
            if name == super::split::GATE {
                return self.lower_split_gate(span);
            }
            if let Some(value) = self.built_in_call(name, arguments, span)? {
                return Ok(value);
            }
            if let Some(index) = self.function_names.get(name).copied() {
                return self.call_function(Callable::Function(index), None, arguments, span, tail);
            }
            if let Some(class) = self.class_names.get(name).copied() {
                return self.construct(class, arguments, span);
            }
            if matches!(name.as_str(), "Map" | "Set") {
                return self.lower_collection_of(name, arguments, span);
            }
        }

        if let ExpressionKind::Field { object, field } = &callee.kind {
            // `Bytes.from_hex(...)`
            if let ExpressionKind::Name(name) = &object.kind
                && name == "Bytes"
                && self.lookup(name).is_none()
                && !self.class_names.contains_key(name)
            {
                return self.bytes_static(&field.name, arguments, span);
            }
            // `Float.pi()`, `Float.arc_tangent2(y, x)`
            if let ExpressionKind::Name(name) = &object.kind
                && name == "Float"
                && self.lookup(name).is_none()
                && !self.class_names.contains_key(name)
            {
                return self.float_static(&field.name, arguments, span);
            }
            // `Class.static_method(...)`
            if let ExpressionKind::Name(name) = &object.kind
                && self.lookup(name).is_none()
                && let Some(class) = self.class_names.get(name).copied()
            {
                let Some(callable) = self.method(class, &field.name) else {
                    return Err(CodegenError::new(
                        "internal error: unknown static method",
                        field.span,
                    ));
                };
                return self.call_function(callable, None, arguments, span, tail);
            }

            // `(a..b).fold(...)`: a loop over the numbers, with no range.
            if field.name == "fold"
                && let ExpressionKind::Binary {
                    operator:
                        operator @ (BinaryOperator::RangeExclusive | BinaryOperator::RangeInclusive),
                    left,
                    right,
                } = &object.kind
            {
                return self.fold_range(
                    *operator == BinaryOperator::RangeInclusive,
                    left,
                    right,
                    arguments,
                    span,
                );
            }

            // `items.filter(test).length()` counts: no list of what passed.
            if field.name == "length"
                && let ExpressionKind::Call {
                    callee: filtering,
                    arguments: test,
                } = &object.kind
                && let ExpressionKind::Field {
                    object: items,
                    field: filter,
                } = &filtering.kind
                && filter.name == "filter"
                && matches!(test.as_slice(), [Argument { name: None, .. }])
                && matches!(
                    self.checked.expression_types.get(&items.span),
                    Some(Type::List(_))
                )
            {
                let (receiver, owned) = self.lower_operand(items)?;
                if receiver.ty == CType::Never {
                    return Ok(receiver);
                }
                let count = Identifier {
                    name: "count".to_string(),
                    span: filter.span,
                };
                self.held_receiver = owned.then(|| receiver.clone());
                let result = self.call_method_of(receiver, owned, items, &count, test, span, false);
                self.held_receiver = None;
                return result;
            }

            // `items.reversed().take(3)` reads the last three: no list of all
            // of them the other way round.
            if field.name == "take"
                && matches!(arguments, [Argument { name: None, .. }])
                && let ExpressionKind::Call {
                    callee: reversing,
                    arguments: none,
                } = &object.kind
                && none.is_empty()
                && let ExpressionKind::Field {
                    object: items,
                    field: reversed,
                } = &reversing.kind
                && reversed.name == "reversed"
                && matches!(
                    self.checked.expression_types.get(&items.span),
                    Some(Type::List(_))
                )
            {
                let (receiver, owned) = self.lower_operand(items)?;
                if receiver.ty == CType::Never {
                    return Ok(receiver);
                }
                let last = Identifier {
                    name: "last#reversed".to_string(),
                    span: field.span,
                };
                self.held_receiver = owned.then(|| receiver.clone());
                let result =
                    self.call_method_of(receiver, owned, items, &last, arguments, span, false);
                self.held_receiver = None;
                return result;
            }

            // `text.words().length()` counts: no list of the words.
            if field.name == "length"
                && arguments.is_empty()
                && let ExpressionKind::Call {
                    callee: cutting,
                    arguments: none,
                } = &object.kind
                && none.is_empty()
                && let ExpressionKind::Field {
                    object: text,
                    field: pieces,
                } = &cutting.kind
                && matches!(pieces.name.as_str(), "words" | "lines")
                && matches!(
                    self.checked.expression_types.get(&text.span),
                    Some(Type::String)
                )
            {
                let (receiver, owned) = self.lower_operand(text)?;
                if receiver.ty == CType::Never {
                    return Ok(receiver);
                }
                let function = format!("destrier_string_count_{}", pieces.name);
                let count = self
                    .call_runtime_value(&function, &[receiver.value])?
                    .into_int_value();
                self.done_with(&receiver, owned)?;
                return Ok(Value {
                    value: self.int_from_count(count)?.into(),
                    ty: CType::Int,
                });
            }

            let (receiver, owned) = self.lower_operand(object)?;
            if receiver.ty == CType::Never {
                return Ok(receiver);
            }
            let (receiver, owned) = self.reach_member(receiver, owned, &field.name)?;
            self.held_receiver = owned.then(|| receiver.clone());
            let result = self.call_method_of(receiver, owned, object, field, arguments, span, tail);
            self.held_receiver = None;
            result
        } else {
            let (function, owned) = self.lower_operand(callee)?;
            if function.ty == CType::Never {
                return Ok(function);
            }
            let declared = match &callee.kind {
                ExpressionKind::Name(name) => self.declared_parameter(name),
                _ => None,
            };
            self.held_receiver = owned.then(|| function.clone());
            let result = self.call_value(function.clone(), declared, arguments, span);
            self.held_receiver = None;
            let result = result?;
            self.done_with(&function, owned)?;
            Ok(result)
        }
    }

    /// `receiver.method(arguments)`, the receiver evaluated.
    #[allow(clippy::too_many_arguments)]
    fn call_method_of(
        &mut self,
        receiver: Value<'ctx>,
        owned: bool,
        object: &Expression,
        field: &Identifier,
        arguments: &[Argument],
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        self.consumable_receiver = self.consumable(object, &receiver, owned);
        let built_in = self.built_in_method(&receiver, owned, field, arguments, span);
        self.consumable_receiver = None;
        if let Some(value) = built_in? {
            return Ok(value);
        }
        self.handed_receiver = self.consumable(object, &receiver, owned).or_else(|| {
            let (ty, holder, offset) = self.last_read_field(object)?;
            (ty == receiver.ty).then_some(Consumable::Field(holder, offset))
        });
        let result =
            self.call_program_method(receiver, owned, object, field, arguments, span, tail);
        self.handed_receiver = None;
        result
    }

    /// `receiver.method(arguments)` for a method the program declares.
    #[allow(clippy::too_many_arguments)]
    fn call_program_method(
        &mut self,
        receiver: Value<'ctx>,
        owned: bool,
        object: &Expression,
        field: &Identifier,
        arguments: &[Argument],
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        if let Some(function) = self.enum_method(&receiver.ty, &field.name) {
            return self.call_enum_method(function, (receiver, owned), arguments, span, tail);
        }
        match receiver.ty.clone() {
            CType::Class(instance) => {
                let class = self.class_of(instance);
                if let Some(callable) = self.method(class, &field.name) {
                    self.helper_bindings = self.helper_bindings(callable, class, object);
                    return self.call_function_lending(
                        callable,
                        Some((receiver, owned)),
                        arguments,
                        span,
                        tail,
                    );
                }
                if let Some(index) = self.field_index(instance, &field.name) {
                    // A field holding a function value.
                    let layout = self.instances[instance].llvm;
                    let field_type = self.instances[instance].fields[index].clone();
                    let function = self.load_field(
                        layout,
                        receiver.value.into_pointer_value(),
                        index as u32 + 2,
                    )?;
                    let result = self.call_value(
                        Value {
                            value: function,
                            ty: field_type,
                        },
                        None,
                        arguments,
                        span,
                    )?;
                    self.done_with(&receiver, owned)?;
                    return Ok(result);
                }
                Err(CodegenError::new(
                    format!("internal error: no member `{}`", field.name),
                    field.span,
                ))
            }
            CType::Function(_) if field.name == "call" => {
                let result = self.call_value(receiver.clone(), None, arguments, span)?;
                self.done_with(&receiver, owned)?;
                Ok(result)
            }
            CType::Dynamic(shape) => {
                if let Some(owner) = crate::defaults::method_helper_owner(&field.name)
                    && let Some(class) = self.class_names.get(owner).copied()
                    && let Some(callable) = self.method(class, &field.name)
                {
                    self.helper_bindings = self.helper_bindings(callable, usize::MAX, object);
                    return self.call_function_lending(
                        callable,
                        Some((receiver, owned)),
                        arguments,
                        span,
                        tail,
                    );
                }
                if let Some(parameters) = self.dynamic_method(shape, &field.name) {
                    let signature = self.dynamics[shape]
                        .shape
                        .methods
                        .iter()
                        .find(|method| method.name == field.name)
                        .cloned()
                        .expect("the method exists");
                    let names: Vec<String> = signature
                        .parameters
                        .iter()
                        .map(|(name, _)| name.clone())
                        .collect();
                    let hints: Vec<Option<CType>> = parameters.iter().cloned().map(Some).collect();
                    let receiver = self.own(receiver, owned)?;
                    self.held_receiver = Some(receiver.clone());
                    let Some(values) = self.evaluate_arguments(&names, &hints, arguments, span)?
                    else {
                        self.release(receiver.value, &receiver.ty)?;
                        return Ok(self.never());
                    };
                    return self.call_dynamic_method(receiver, shape, &field.name, values, span);
                }
                // A field holding a function value.
                let Some(function) = self.dynamic_field(&receiver, shape, &field.name)? else {
                    return Err(CodegenError::new(
                        format!("internal error: no member `{}`", field.name),
                        field.span,
                    ));
                };
                // The receiver is held here, the function by the call.
                self.hold_receiver();
                self.held_receiver = Some(function.clone());
                let result = self.call_value(function.clone(), None, arguments, span);
                self.end_hold();
                let result = result?;
                self.release(function.value, &function.ty)?;
                self.done_with(&receiver, owned)?;
                Ok(result)
            }
            other => Err(CodegenError::new(
                format!(
                    "code generation does not support `.{}` on `{}` yet",
                    field.name,
                    self.describe(&other)
                ),
                field.span,
            )),
        }
    }

    /// What the type parameters of a generic class stand for when its
    /// helper for default values is called on a value of another class
    /// (`class`): the type `object` is declared with says it, as the value
    /// only knows its own class's.
    fn helper_bindings(
        &mut self,
        callable: Callable,
        class: usize,
        object: &Expression,
    ) -> Vec<(String, CType)> {
        let Callable::Method { class: owner, .. } = callable else {
            return Vec::new();
        };
        let types = &self.checked.types;
        if owner == class || types.classes[owner].type_parameters.is_empty() {
            return Vec::new();
        }
        let Some(Type::Class(declared)) = self.checked.expression_types.get(&object.span) else {
            return Vec::new();
        };
        let Some((template, arguments)) = types.class_arguments(*declared) else {
            return Vec::new();
        };
        if template != owner {
            return Vec::new();
        }
        let names: Vec<String> = types.classes[owner]
            .type_parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .collect();
        names
            .into_iter()
            .zip(&arguments)
            .filter_map(|(name, argument)| Some((name, self.concretize(argument)?)))
            .collect()
    }

    /// The function `Enum.method` that `.method` on a value of this type
    /// calls, when the value is a variant (or any variant) of an enum with
    /// that method and the variant does not have it itself.
    pub(super) fn enum_method(&mut self, ty: &CType, name: &str) -> Option<usize> {
        let enumeration = match ty {
            CType::Class(instance) => {
                let class = self.class_of(*instance);
                if self.method(class, name).is_some() {
                    return None;
                }
                self.checked.types.classes[class].enumeration?
            }
            CType::Dynamic(shape) if self.dynamic_enums.contains_key(shape) => {
                self.dynamic_enums[shape]
            }
            CType::Dynamic(shape) => {
                let shape = *shape;
                let candidates: Vec<usize> = (0..self.checked.types.enums.len())
                    .filter(|&id| {
                        self.checked.types.enums[id]
                            .methods
                            .iter()
                            .any(|method| method.name == name)
                    })
                    .collect();
                candidates.into_iter().find(|&id| {
                    let shape_of_enum = self.checked.types.enum_shape(&Type::Enum(id));
                    self.dynamic_for(&shape_of_enum) == Some(shape)
                })?
            }
            _ => return None,
        };
        let enumeration = self.checked.types.enum_template(enumeration);
        let info = &self.checked.types.enums[enumeration];
        if !info.methods.iter().any(|method| method.name == name) {
            return None;
        }
        self.function_names
            .get(&format!("{}.{name}", info.name))
            .copied()
    }

    /// Calls the function `Enum.method` with the value as `self`.
    /// The receiver is owned (`true`) or borrowed.
    pub(super) fn call_enum_method(
        &mut self,
        function: usize,
        receiver: (Value<'ctx>, bool),
        arguments: &[Argument],
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        let taken = self.handed_receiver.take();
        let callable = Callable::Function(function);
        let signature = self.callable_signature(callable);
        let names: Vec<String> = signature.parameters[1..]
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let hints: Vec<Option<CType>> = signature.parameters[1..]
            .iter()
            .map(|(_, ty)| self.concretize(ty))
            .collect();
        let mut lent = self.borrowed_parameters(callable);
        if !lent.is_empty() {
            lent.remove(0);
        }
        let Some(values) = self.evaluate_lent_arguments(&names, &hints, arguments, span, &lent)?
        else {
            self.done_with(&receiver.0, receiver.1)?;
            return Ok(self.never());
        };
        let mut all = vec![self.hand_receiver_on(callable, receiver, taken)?];
        all.extend(values);
        self.call_with_arguments(callable, None, all, span, tail)
    }

    /// Calls the function `Enum.method` with arguments already evaluated.
    pub(super) fn call_enum_method_values(
        &mut self,
        function: usize,
        receiver: Value<'ctx>,
        arguments: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let mut all = vec![receiver];
        all.extend(arguments);
        self.call_with_values(Callable::Function(function), None, all, span, false)
    }

    /// The declared type of a parameter of the function being compiled.
    fn declared_parameter(&self, name: &str) -> Option<Type> {
        let state = self.states.last()?;
        state
            .declared
            .iter()
            .find(|(parameter, _)| parameter == name)
            .map(|(_, ty)| ty.clone())
    }

    /// Calls a value: a function value (borrowed during the call), or an
    /// object with a `call` method.
    fn call_value(
        &mut self,
        callee: Value<'ctx>,
        declared: Option<Type>,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        if self.has_exposed(&callee.ty, "call") {
            let (inner, _) = self.reach_member(callee, false, "call")?;
            let result = self.call_value(inner.clone(), declared, arguments, span)?;
            self.release(inner.value, &inner.ty)?;
            return Ok(result);
        }
        match callee.ty.clone() {
            CType::Function(function_type) => {
                // Parameter names, for named arguments, come from the
                // declared function type when there is one.
                let names: Vec<String> = match declared.as_ref() {
                    Some(Type::Shape(shape)) if shape.methods.len() == 1 => shape.methods[0]
                        .parameters
                        .iter()
                        .map(|(name, _)| name.clone())
                        .collect(),
                    Some(Type::Function(signature)) => signature
                        .parameters
                        .iter()
                        .map(|(name, _)| name.clone())
                        .collect(),
                    _ => default_parameter_names(function_type.parameters.len()),
                };
                let hints: Vec<Option<CType>> =
                    function_type.parameters.iter().cloned().map(Some).collect();
                let Some(values) = self.evaluate_arguments(&names, &hints, arguments, span)? else {
                    return Ok(self.never());
                };
                let mut converted = Vec::new();
                for (value, ty) in values.into_iter().zip(&function_type.parameters) {
                    converted.push(self.convert(value, ty, span)?);
                }
                let result = self.call_closure(
                    callee.value.into_pointer_value(),
                    &function_type,
                    &converted,
                )?;
                Ok(Value {
                    value: result,
                    ty: function_type.return_type.clone(),
                })
            }
            CType::Class(instance) => {
                let class = self.class_of(instance);
                let Some(callable) = self.method(class, "call") else {
                    return Err(CodegenError::new("internal error: no `call` method", span));
                };
                self.retain(callee.value, &callee.ty)?;
                self.call_function(callable, Some(callee), arguments, span, false)
            }
            other => Err(CodegenError::new(
                format!("internal error: calling a `{}`", self.describe(&other)),
                span,
            )),
        }
    }

    /// A direct call of a function or method. The receiver is owned.
    pub(super) fn call_function(
        &mut self,
        callable: Callable,
        receiver: Option<Value<'ctx>>,
        arguments: &[Argument],
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        let receiver = receiver.map(|receiver| (receiver, true));
        self.call_function_lending(callable, receiver, arguments, span, tail)
    }

    /// A direct call of a function or method, with a receiver that may be
    /// borrowed (`false`).
    pub(super) fn call_function_lending(
        &mut self,
        callable: Callable,
        receiver: Option<(Value<'ctx>, bool)>,
        arguments: &[Argument],
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        let taken = self.handed_receiver.take();
        let signature = self.callable_signature(callable);
        let names: Vec<String> = signature
            .parameters
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        // A type parameter the arguments may not pin down (`div([], [])`
        // where the checker knows the call gives `Html<Msg>`) is bound from
        // the call's type while the arguments' types are chosen. The
        // arguments themselves are evaluated in the caller's bindings.
        let hint = self.result_hint.take();
        let of_helper = std::mem::take(&mut self.helper_bindings);
        let from_result = self.bindings_from_result(&signature, span, hint.as_ref());
        // A generic class's method, or one with type parameters of its own,
        // speaks of its own `T` and `R`, whatever the caller's stand for.
        let of_receiver = match (callable, &receiver) {
            _ if !of_helper.is_empty() => of_helper.clone(),
            (Callable::Method { has_self: true, .. }, Some((receiver, _))) => match &receiver.ty {
                CType::Class(instance) => self.instance_type_arguments(*instance),
                CType::Dynamic(id) => self.dynamic_arguments.get(id).cloned().unwrap_or_default(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let mut own = Vec::new();
        if matches!(callable, Callable::Method { .. }) {
            self.checked
                .types
                .parameters_in_signature(&signature, &mut own);
        }
        let framed = !from_result.is_empty() || !own.is_empty() || !of_helper.is_empty();
        let frame = framed.then(|| {
            let mut frame = of_receiver;
            frame.extend(from_result);
            let around = self.type_arguments.last().cloned().unwrap_or_default();
            frame.extend(
                around
                    .into_iter()
                    .filter(|(name, _)| !own.iter().any(|own| own.name == *name)),
            );
            frame
        });
        if let Some(frame) = &frame {
            self.type_arguments.push(frame.clone());
        }
        let hints: Vec<Option<CType>> = signature
            .parameters
            .iter()
            .map(|(_, ty)| self.concretize(ty))
            .collect();
        if frame.is_some() {
            self.type_arguments.pop();
        }
        // A generic function speaks of its own `S` too: given a function, a
        // parameter `(S) -> T` is what that function is here, not what the
        // caller's `S` would make of it.
        let mut hints = hints;
        for (slot, value) in order_arguments(&names, arguments, span)? {
            let declared = &signature.parameters[slot].1;
            if matches!(hints[slot], Some(CType::Function(_)))
                && self.checked.types.is_generic(declared)
                && let Some(given) = self.checked.expression_types.get(&value.span).cloned()
                && let Some(given @ CType::Function(_)) = self.concretize(&given)
            {
                hints[slot] = Some(given);
            }
        }
        let lent = self.lent_slots(callable);
        let Some(values) = self.evaluate_lent_arguments(&names, &hints, arguments, span, &lent)?
        else {
            if let Some((receiver, owned)) = receiver {
                self.done_with(&receiver, owned)?;
            }
            return Ok(self.never());
        };
        let receiver = match receiver {
            Some(receiver) if matches!(callable, Callable::Method { has_self: true, .. }) => {
                Some(self.hand_receiver_on(callable, receiver, taken)?)
            }
            receiver => receiver,
        };
        let Some(frame) = frame else {
            return self.call_with_arguments(callable, receiver, values, span, tail);
        };
        // What the arguments do not tell becomes part of the copy's key.
        let mut told = Vec::new();
        for ((value, _), (_, declared)) in values.iter().zip(&signature.parameters) {
            self.bind_concrete(declared, &value.ty, &mut told);
        }
        let fixed: Vec<(String, CType)> = self
            .bindings_from_result(&signature, span, hint.as_ref())
            .into_iter()
            .filter(|(name, _)| !told.iter().any(|(other, _)| other == name))
            .filter(|(name, _)| !of_helper.iter().any(|(other, _)| other == name))
            .chain(of_helper.iter().cloned())
            .collect();
        self.type_arguments.push(frame);
        self.fixed_bindings = fixed;
        let result = self.call_with_arguments(callable, receiver, values, span, tail);
        self.fixed_bindings.clear();
        self.type_arguments.pop();
        result
    }

    /// The bindings of a generic callee's type parameters that the call's
    /// result tells: the type expected where it goes (`hint`), then the
    /// type the checker gives the call (at `span`).
    fn bindings_from_result(
        &mut self,
        signature: &crate::types::Signature,
        span: Span,
        hint: Option<&CType>,
    ) -> Vec<(String, CType)> {
        let mut mentioned = Vec::new();
        self.checked
            .types
            .parameters_in(&signature.return_type, &mut mentioned);
        let mut bindings = Vec::new();
        if mentioned.is_empty() {
            return bindings;
        }
        if let Some(hint) = hint {
            self.bind_concrete(&signature.return_type, hint, &mut bindings);
        }
        let result = match self.checked.expression_types.get(&span) {
            Some(result) if !self.checked.types.is_generic(result) => result.clone(),
            _ => return bindings,
        };
        if let Some(concrete) = self.concretize(&result) {
            self.bind_concrete(&signature.return_type, &concrete, &mut bindings);
        }
        bindings
    }

    /// Calls a method with arguments already evaluated, in parameter order.
    pub(super) fn call_method_values(
        &mut self,
        callable: Callable,
        receiver: Value<'ctx>,
        arguments: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        self.call_with_values(callable, Some(receiver), arguments, span, false)
    }

    /// A method called on borrowed values: a borrowed parameter gets the
    /// value as it is, an owned one a counted reference.
    pub(super) fn call_borrowing(
        &mut self,
        callable: Callable,
        receiver: Value<'ctx>,
        arguments: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let arguments = arguments.into_iter().map(|value| (value, false)).collect();
        self.call_with_arguments(callable, Some((receiver, false)), arguments, span, false)
    }

    /// The same for a function: its arguments are lent.
    pub(super) fn call_function_borrowing(
        &mut self,
        callable: Callable,
        arguments: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let arguments = arguments.into_iter().map(|value| (value, false)).collect();
        self.call_with_arguments(callable, None, arguments, span, false)
    }

    fn call_with_values(
        &mut self,
        callable: Callable,
        receiver: Option<Value<'ctx>>,
        values: Vec<Value<'ctx>>,
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        let receiver = receiver.map(|receiver| (receiver, true));
        let values = values.into_iter().map(|value| (value, true)).collect();
        self.call_with_arguments(callable, receiver, values, span, tail)
    }

    /// Which parameters of a callable are borrowed, `self` first for a
    /// method that has it (see borrow.rs).
    pub(super) fn borrowed_parameters(&self, callable: Callable) -> Vec<bool> {
        self.borrowing.get(&callable).cloned().unwrap_or_default()
    }

    /// The argument slots (parameters without `self`) a caller may lend.
    fn lent_slots(&self, callable: Callable) -> Vec<bool> {
        let mut borrowed = self.borrowed_parameters(callable);
        if matches!(callable, Callable::Method { has_self: true, .. }) && !borrowed.is_empty() {
            borrowed.remove(0);
        }
        borrowed
    }

    /// Calls a function with its arguments in parameter order, each owned
    /// (`true`) or borrowed from the caller (`false`). Arguments for owned
    /// parameters are counted first; those for borrowed parameters that the
    /// caller owns are released after the call.
    fn call_with_arguments(
        &mut self,
        callable: Callable,
        receiver: Option<(Value<'ctx>, bool)>,
        values: Vec<(Value<'ctx>, bool)>,
        span: Span,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        let signature = self.callable_signature(callable);
        let borrowed = self.borrowed_parameters(callable);
        let mut parameter_types = Vec::new();
        let mut converted: Vec<BasicValueEnum<'ctx>> = Vec::new();
        // Borrowed arguments: the value, its type, and whether the caller
        // owns it (and so releases it after the call).
        let mut lent: Vec<(BasicValueEnum<'ctx>, CType, bool)> = Vec::new();
        // A class function that does not use `self`, called on a value: the
        // value is not passed.
        let receiver = match (callable, receiver) {
            (
                Callable::Method {
                    has_self: false, ..
                },
                Some((receiver, owned)),
            ) => {
                self.done_with(&receiver, owned)?;
                None
            }
            (_, receiver) => receiver,
        };
        let mut arguments_in_order = Vec::new();
        if let Some(receiver) = receiver {
            arguments_in_order.push((receiver, None));
        }
        for (value, (_, declared)) in values.into_iter().zip(&signature.parameters) {
            arguments_in_order.push((value, Some(declared)));
        }
        for (index, ((value, owned), declared)) in arguments_in_order.into_iter().enumerate() {
            let ty = match declared {
                Some(declared) => self.adapt(declared, &value.ty, span)?,
                None => value.ty.clone(),
            };
            parameter_types.push(ty.clone());
            if borrowed.get(index).copied().unwrap_or(false) && ty.is_lendable() {
                if ty == value.ty {
                    lent.push((value.value, ty.clone(), owned));
                    converted.push(value.value);
                } else {
                    // A converted value is a new one, which the caller owns.
                    let value = self.own(value, owned)?;
                    let value = self.convert(value, &ty, span)?;
                    lent.push((value, ty.clone(), true));
                    converted.push(value);
                }
            } else {
                let value = self.own(value, owned)?;
                converted.push(self.convert(value, &ty, span)?);
            }
        }
        let instance = self.function_instance(callable, parameter_types, span)?;
        let arguments: Vec<BasicMetadataValueEnum<'ctx>> =
            converted.iter().map(|value| (*value).into()).collect();
        // A tail call replaces the caller's frame, so nothing may be left to
        // release after it, and what it lends must outlive the caller's
        // bindings: a constant, or a value the caller borrows itself.
        let lendable = lent.iter().all(|(value, _, owned)| {
            is_constant(*value) || (!owned && self.state().lent.contains(value))
        });
        let tail_call = tail
            && lendable
            && matches!(&self.state().returns, Returns::Known(ty) if *ty == instance.return_type);
        // A function keeping a sum starts again instead of calling itself,
        // and has the sum left to add after any other call.
        let sums = self.state().accumulator.is_some();
        if sums && tail_call && instance.function == self.state().function {
            self.start_again(&converted, span)?;
            self.start_dead_block();
            return Ok(self.never());
        }
        let tail_call = tail_call && !sums;
        if tail_call {
            // Everything the caller holds is released first, so the call can
            // replace the caller's frame.
            self.release_all_locals()?;
        }
        let call = self.builder.build_call(instance.function, &arguments, "")?;
        call.set_call_convention(FAST_CALL);
        let result = call
            .try_as_basic_value()
            .basic()
            .expect("functions return a value");
        if tail_call {
            call.set_tail_call(true);
            self.builder.build_return(Some(&result))?;
            self.start_dead_block();
            return Ok(self.never());
        }
        for (value, ty, owned) in lent {
            if owned && !is_constant(value) {
                self.release(value, &ty)?;
            }
        }
        Ok(Value {
            value: result,
            ty: instance.return_type,
        })
    }

    /// `Class(fields...)`
    fn construct(
        &mut self,
        class: usize,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        if !self.checked.types.classes[class].type_parameters.is_empty() {
            return self.construct_generic(class, arguments, span);
        }
        let declared: Vec<(String, Type)> = self.checked.types.classes[class].fields.clone();
        let names: Vec<String> = declared.iter().map(|(name, _)| name.clone()).collect();
        let hints: Vec<Option<CType>> =
            declared.iter().map(|(_, ty)| self.concretize(ty)).collect();
        let Some(values) = self.evaluate_arguments(&names, &hints, arguments, span)? else {
            return Ok(self.never());
        };
        let mut field_types = Vec::new();
        for (value, (_, ty)) in values.iter().zip(&declared) {
            let actual = self.adapt(ty, &value.ty, span)?;
            field_types.push(self.widen_nested(class, ty, actual));
        }
        let instance = self.instance(class, field_types.clone());
        self.build_object(instance, values, span)
    }

    /// `Box(1)`: a generic class's constructor. The checker worked out its
    /// type arguments; this is the instance for them.
    fn construct_generic(
        &mut self,
        class: usize,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        let names: Vec<String> = self.checked.types.classes[class]
            .fields
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let checked = self.checked.expression_types.get(&span).cloned();
        let instance = match checked.as_ref().and_then(|ty| self.concretize(ty)) {
            Some(CType::Class(instance)) => instance,
            _ => {
                return Err(CodegenError::new(
                    format!(
                        "code generation cannot pick concrete type arguments for `{}`",
                        self.checked.types.classes[class].name
                    ),
                    span,
                )
                .with_help("give the value a concrete type where it is created"));
            }
        };
        let hints: Vec<Option<CType>> = self.instances[instance]
            .fields
            .iter()
            .cloned()
            .map(Some)
            .collect();
        let Some(values) = self.evaluate_arguments(&names, &hints, arguments, span)? else {
            return Ok(self.never());
        };
        self.build_object(instance, values, span)
    }

    pub(super) fn build_object(
        &mut self,
        instance: usize,
        values: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let layout = self.instances[instance].llvm;
        let drop = self.instances[instance].drop;
        let field_types = self.instances[instance].fields.clone();
        let class = &self.checked.types.classes[self.class_of(instance)].name;
        if self.unmade.contains(class) && !self.made_after_all.contains(class) {
            self.made_after_all.push(class.clone());
        }
        let mut fields = Vec::with_capacity(field_types.len());
        for (value, ty) in values.into_iter().zip(&field_types) {
            fields.push(self.convert(value, ty, span)?);
        }
        let object = if fields.iter().all(|field| is_constant(*field)) {
            self.constant_object(layout, &fields)
        } else {
            let object = self.allocate(layout, drop)?;
            for (index, field) in fields.into_iter().enumerate() {
                self.store_field(layout, object, index as u32 + 2, field)?;
            }
            object
        };
        Ok(Value {
            value: object.into(),
            ty: CType::Class(instance),
        })
    }

    /// `object.field` as a value.
    pub(super) fn lower_field(
        &mut self,
        object: &Expression,
        field: &Identifier,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let static_method = matches!(&object.kind, ExpressionKind::Name(name)
            if self.lookup(name).is_none() && self.class_names.contains_key(name));
        if static_method {
            let expression = Expression {
                kind: ExpressionKind::Field {
                    object: Box::new(object.clone()),
                    field: field.clone(),
                },
                span,
            };
            return self.lower_function_value(&expression, None);
        }
        let (value, owned) = self.lower_operand(object)?;
        let (value, owned) = self.reach_member(value, owned, &field.name)?;
        match value.ty.clone() {
            CType::Class(instance) => {
                if let Some(index) = self.field_index(instance, &field.name) {
                    let layout = self.instances[instance].llvm;
                    let ty = self.instances[instance].fields[index].clone();
                    let loaded = self.load_field(
                        layout,
                        value.value.into_pointer_value(),
                        index as u32 + 2,
                    )?;
                    self.retain(loaded, &ty)?;
                    self.done_with(&value, owned)?;
                    return Ok(Value { value: loaded, ty });
                }
                let class = self.class_of(instance);
                let Some(callable) = self.method(class, &field.name) else {
                    return Err(CodegenError::new(
                        format!(
                            "code generation does not support `.{}` as a value here",
                            field.name
                        ),
                        field.span,
                    ));
                };
                let parameters = self.declared_parameters(callable, span)?;
                let receiver = self.own(value, owned)?;
                self.fixed_bindings = self.helper_bindings(callable, class, object);
                self.bound_method(receiver, callable, parameters, span)
            }
            CType::Function(_) if field.name == "call" => self.own(value, owned),
            CType::Dynamic(shape) => match self.dynamic_field(&value, shape, &field.name)? {
                Some(result) => {
                    self.done_with(&value, owned)?;
                    Ok(result)
                }
                None => Err(CodegenError::new(
                    format!(
                        "code generation does not support the method `.{}` of a shape value as a function value yet",
                        field.name
                    ),
                    field.span,
                )),
            },
            CType::Never => Ok(value),
            other => Err(CodegenError::new(
                format!(
                    "code generation does not support `.{}` on `{}` as a value yet",
                    field.name,
                    self.describe(&other)
                ),
                field.span,
            )),
        }
    }

    /// The concrete parameter types of a function used as a value without
    /// a type to go by.
    fn declared_parameters(&mut self, callable: Callable, span: Span) -> Result<Vec<CType>> {
        let signature = self.callable_signature(callable);
        let mut parameters = Vec::new();
        for (name, ty) in &signature.parameters {
            match self.concretize(ty) {
                Some(ty) => parameters.push(ty),
                None => {
                    return Err(CodegenError::new(
                        format!(
                            "code generation cannot pick a concrete type for parameter `{name}` of `{}` used as a value",
                            self.callable_name(callable)
                        ),
                        span,
                    )
                    .with_help("pass it where a function type with concrete parameters is expected"))
                }
            }
        }
        Ok(parameters)
    }

    /// An expression used as a function value. `parameters` are the types
    /// it will be called with, when known: they pick the copy of a named
    /// function that is used.
    pub(super) fn lower_function_value(
        &mut self,
        expression: &Expression,
        parameters: Option<&[CType]>,
    ) -> Result<Value<'ctx>> {
        let span = expression.span;
        if let ExpressionKind::Partial { function, captured } = &expression.kind {
            return self.lower_partial(function, captured, parameters, span);
        }
        let named = match &expression.kind {
            ExpressionKind::Name(name) if self.lookup(name).is_none() => self
                .function_names
                .get(name)
                .map(|index| Callable::Function(*index)),
            ExpressionKind::Field { object, field } => match &object.kind {
                ExpressionKind::Name(name) if self.lookup(name).is_none() => self
                    .class_names
                    .get(name)
                    .copied()
                    .and_then(|class| self.method(class, &field.name)),
                _ => None,
            },
            _ => None,
        };
        if let Some(callable) = named {
            let parameters = match parameters {
                Some(parameters) => parameters.to_vec(),
                None => self.declared_parameters(callable, span)?,
            };
            return self.static_closure(callable, parameters, span);
        }
        // `object.method` with known parameter types.
        if let (ExpressionKind::Field { object, field }, Some(parameters)) =
            (&expression.kind, parameters)
        {
            let (value, owned) = self.lower_operand(object)?;
            let (value, owned) = self.reach_member(value, owned, &field.name)?;
            if let CType::Class(instance) = value.ty
                && self.field_index(instance, &field.name).is_none()
                && let Some(callable) = self.method(self.class_of(instance), &field.name)
            {
                let receiver = self.own(value, owned)?;
                self.fixed_bindings =
                    self.helper_bindings(callable, self.class_of(instance), object);
                return self.bound_method(receiver, callable, parameters.to_vec(), span);
            }
            self.done_with(&value, owned)?;
        }
        let value = self.lower(expression)?;
        self.as_function(value, parameters, span)
    }

    /// A lifted local function used as a value: a closure holding what it
    /// captured.
    pub(super) fn lower_partial(
        &mut self,
        function: &str,
        captured: &[Expression],
        parameters: Option<&[CType]>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let Some(&index) = self.function_names.get(function) else {
            return Err(CodegenError::new(
                format!("internal error: no lifted function `{function}`"),
                span,
            ));
        };
        let callable = Callable::Function(index);
        let mut values = Vec::new();
        for expression in captured {
            values.push(self.lower(expression)?);
        }
        let parameters = match parameters {
            Some(parameters) => parameters.to_vec(),
            None => {
                let signature = self.callable_signature(callable);
                let mut declared = Vec::new();
                for (name, ty) in signature.parameters.iter().skip(captured.len()) {
                    match self.concretize(ty) {
                        Some(ty) => declared.push(ty),
                        None => {
                            return Err(CodegenError::new(
                                format!(
                                    "code generation cannot pick a concrete type for parameter `{name}` of `{function}` used as a value"
                                ),
                                span,
                            )
                            .with_help("pass it where a function type with concrete parameters is expected"));
                        }
                    }
                }
                declared
            }
        };
        self.partial_closure(values, callable, parameters, span)
    }

    /// Turns an object with a `call` method into a function value.
    fn as_function(
        &mut self,
        value: Value<'ctx>,
        parameters: Option<&[CType]>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        match value.ty.clone() {
            CType::Class(instance) => {
                let class = self.class_of(instance);
                let Some(callable) = self.method(class, "call") else {
                    return Ok(value);
                };
                let parameters = match parameters {
                    Some(parameters) => parameters.to_vec(),
                    None => self.declared_parameters(callable, span)?,
                };
                self.bound_method(value, callable, parameters, span)
            }
            _ => Ok(value),
        }
    }

    // ----- Text --------------------------------------------------------------

    pub(super) fn text_of(&mut self, value: Value<'ctx>, span: Span) -> Result<Value<'ctx>> {
        let text = match value.ty.clone() {
            CType::String => return Ok(value),
            CType::Bytes => {
                let text = self.call_runtime_value("destrier_bytes_to_hex", &[value.value])?;
                self.release(value.value, &value.ty)?;
                text
            }
            CType::Int => {
                let text = self.call_runtime_value("destrier_int_to_string", &[value.value])?;
                self.release(value.value, &value.ty)?;
                text
            }
            CType::Float => self.call_runtime_value("destrier_float_to_string", &[value.value])?,
            CType::Bool => {
                let wide = self.builder.build_int_z_extend(
                    value.value.into_int_value(),
                    self.context.i64_type(),
                    "",
                )?;
                self.call_runtime_value("destrier_bool_to_string", &[wide.into()])?
            }
            CType::Class(instance) if self.class_of(instance) == self.file_error => {
                // `FileError.to_string()`: "path: message".
                let layout = self.instances[instance].llvm;
                let object = value.value.into_pointer_value();
                let path = self.load_field(layout, object, 2)?;
                let message = self.load_field(layout, object, 3)?;
                let separator = self.string_literal(": ");
                let start =
                    self.call_runtime_value("destrier_string_concat", &[path, separator.into()])?;
                let text = self.call_runtime_value("destrier_string_concat", &[start, message])?;
                self.release(start, &CType::String)?;
                self.release(value.value, &value.ty)?;
                text
            }
            CType::Class(instance) if self.class_of(instance) == self.division_by_zero => {
                self.release(value.value, &value.ty)?;
                self.string_literal("division by zero").into()
            }
            CType::Class(instance) if self.class_of(instance) == self.negative_exponent => {
                self.release(value.value, &value.ty)?;
                self.string_literal("negative exponent").into()
            }
            CType::Class(instance) if self.class_of(instance) == self.float_error => {
                // `FloatError.to_string()`.
                let layout = self.instances[instance].llvm;
                let object = value.value.into_pointer_value();
                let number = self.load_field(layout, object, 2)?;
                let text = self.call_runtime_value("destrier_float_error_text", &[number])?;
                self.release(value.value, &value.ty)?;
                text
            }
            CType::Class(instance) if self.class_of(instance) == self.key_error => {
                // `KeyError.to_string()`.
                let layout = self.instances[instance].llvm;
                let object = value.value.into_pointer_value();
                let key = self.load_field(layout, object, 2)?;
                let text = self.call_runtime_value("destrier_key_error_text", &[key])?;
                self.release(value.value, &value.ty)?;
                text
            }
            CType::List(_) | CType::Map(..) | CType::Set(_) => self
                .container_text(&value, span)?
                .expect("a list, map or set has a text"),
            CType::Class(instance) if self.is_pair_instance(instance) => self
                .container_text(&value, span)?
                .expect("a pair has a text"),
            CType::Class(instance) if self.class_of(instance) == self.index_error => {
                // `IndexError.to_string()`.
                let layout = self.instances[instance].llvm;
                let object = value.value.into_pointer_value();
                let index = self.load_field(layout, object, 2)?;
                let length = self.load_field(layout, object, 3)?;
                let text =
                    self.call_runtime_value("destrier_index_error_text", &[index, length])?;
                self.release(value.value, &value.ty)?;
                text
            }
            CType::Class(_) | CType::Dynamic(_)
                if self.enum_method(&value.ty, "to_string").is_some() =>
            {
                let function = self
                    .enum_method(&value.ty, "to_string")
                    .expect("checked above");
                return self.call_enum_method_values(function, value, Vec::new(), span);
            }
            CType::Class(_) if self.has_exposed(&value.ty, "to_string") => {
                let (inner, _) = self.reach_member(value, true, "to_string")?;
                return self.text_of(inner, span);
            }
            CType::Class(instance) => {
                let class = self.class_of(instance);
                let Some(callable) = self.method(class, "to_string") else {
                    return Err(CodegenError::new(
                        "internal error: no `to_string` method",
                        span,
                    ));
                };
                return self.call_method_values(callable, value, Vec::new(), span);
            }
            CType::Dynamic(shape) if self.dynamic_method(shape, "to_string").is_some() => {
                return self.call_dynamic_method(value, shape, "to_string", Vec::new(), span);
            }
            other => {
                return Err(CodegenError::new(
                    format!(
                        "internal error: `{}` has no `to_string`",
                        self.describe(&other)
                    ),
                    span,
                ));
            }
        };
        Ok(Value {
            value: text,
            ty: CType::String,
        })
    }

    // ----- Built-in functions ------------------------------------------------

    // ----- Built-in methods --------------------------------------------------

    /// Methods of built-in types, and `with` on classes. The receiver is as
    /// given by `lower_operand`.
    /// Whether a method may take the receiver's reference: a temporary the
    /// call would release anyway, or a binding read for the last time whose
    /// reference the function owns (see reuse.rs).
    pub(super) fn consumable(
        &self,
        object: &Expression,
        receiver: &Value<'ctx>,
        owned: bool,
    ) -> Option<Consumable<'ctx>> {
        if owned {
            return Some(
                self.held_field(object, receiver)
                    .unwrap_or(Consumable::Temporary),
            );
        }
        let name = super::reuse::binding(object)?;
        if !self.last_uses.contains(object) {
            return None;
        }
        let local = self.lookup(name)?;
        (local.owned && local.value == receiver.value)
            .then(|| Consumable::Binding(name.to_string()))
    }

    /// `made.items` read for the last time, as the owned value `receiver`.
    fn held_field(&self, object: &Expression, receiver: &Value<'ctx>) -> Option<Consumable<'ctx>> {
        if !matches!(receiver.ty, CType::List(_) | CType::Map(..) | CType::Set(_)) {
            return None;
        }
        let (ty, holder, offset) = self.last_read_field(object)?;
        (ty == receiver.ty).then_some(Consumable::Field(holder, offset))
    }

    /// `made.items` read for the last time, when the function owns `made`:
    /// the field's type, and the object and offset it is at. Only a field
    /// that is one counted pointer, which can be emptied.
    fn last_read_field(
        &self,
        object: &Expression,
    ) -> Option<(CType, PointerValue<'ctx>, IntValue<'ctx>)> {
        let (holder, field) = super::reuse::binding_field(object)?;
        if !self.last_uses.contains(object) {
            return None;
        }
        let local = self.lookup(holder)?;
        let CType::Class(instance) = local.ty else {
            return None;
        };
        let index = self.field_index(instance, field)?;
        let ty = self.instances[instance].fields[index].clone();
        let pointer = matches!(
            ty,
            CType::List(_) | CType::Map(..) | CType::Set(_) | CType::Class(_)
        );
        if !local.owned || !pointer {
            return None;
        }
        let layout = self.instances[instance].llvm;
        let field = self
            .builder
            .build_struct_gep(layout, self.null(), index as u32 + 2, "")
            .ok()?;
        let offset = field.const_to_int(self.context.i64_type());
        Some((ty, local.value.into_pointer_value(), offset))
    }

    /// Right before a runtime call that takes the receiver's reference to
    /// add to it in place, once the arguments are evaluated (they may read
    /// the same field).
    pub(super) fn give_up_field(&mut self, consumed: &Option<Consumable<'ctx>>) -> Result<()> {
        if let Some(Consumable::Field(holder, offset)) = consumed {
            let give_up = self.runtime("destrier_give_up_field");
            self.builder
                .build_call(give_up, &[(*holder).into(), (*offset).into()], "")?;
        }
        Ok(())
    }

    /// After a runtime call that took the receiver's reference.
    pub(super) fn receiver_taken(&mut self, consumed: Option<Consumable<'ctx>>) {
        match consumed {
            Some(Consumable::Binding(name)) => self.consume_local(&name),
            Some(Consumable::Temporary | Consumable::Field(..)) => self.receiver_moved = true,
            None => {}
        }
    }

    /// Gives up the function's reference to a binding, which a runtime call
    /// has just taken.
    pub(super) fn consume_local(&mut self, name: &str) {
        let state = self.state();
        if let Some(local) = state
            .scopes
            .iter_mut()
            .rev()
            .flat_map(|scope| scope.iter_mut().rev())
            .find(|local| local.name == name)
        {
            local.owned = false;
        }
    }

    fn built_in_method(
        &mut self,
        receiver: &Value<'ctx>,
        owned: bool,
        field: &Identifier,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let name = field.name.as_str();
        let i64_type = self.context.i64_type();
        let result: Value<'ctx> = match (&receiver.ty, name) {
            (CType::Int | CType::Float | CType::Bool | CType::String, "to_string") => {
                let value = self.own(receiver.clone(), owned)?;
                return Ok(Some(self.text_of(value, span)?));
            }
            (CType::Class(instance), "to_string")
                if self.class_of(*instance) == self.file_error
                    || self.class_of(*instance) == self.index_error
                    || self.class_of(*instance) == self.key_error
                    || self.class_of(*instance) == self.division_by_zero
                    || self.class_of(*instance) == self.float_error
                    || self.class_of(*instance) == self.negative_exponent =>
            {
                let value = self.own(receiver.clone(), owned)?;
                return Ok(Some(self.text_of(value, span)?));
            }
            (CType::List(_) | CType::Map(..) | CType::Set(_), "to_string") => {
                let value = self.own(receiver.clone(), owned)?;
                return Ok(Some(self.text_of(value, span)?));
            }
            (CType::Class(instance), "to_string") if self.is_pair_instance(*instance) => {
                let value = self.own(receiver.clone(), owned)?;
                return Ok(Some(self.text_of(value, span)?));
            }
            (CType::Int, "to_float") => Value {
                value: self.call_runtime_value("destrier_int_to_float", &[receiver.value])?,
                ty: CType::Float,
            },
            (CType::Float, "to_int") => self.float_to_int(receiver.value, span)?,
            (CType::String, "length") => {
                let count = self
                    .call_runtime_value("destrier_string_length", &[receiver.value])?
                    .into_int_value();
                Value {
                    value: self.int_from_count(count)?.into(),
                    ty: CType::Int,
                }
            }
            (CType::String, "is_empty") => {
                let length =
                    self.load_field(self.string_struct(), receiver.value.into_pointer_value(), 2)?;
                Value {
                    value: self
                        .builder
                        .build_int_compare(
                            inkwell::IntPredicate::EQ,
                            length.into_int_value(),
                            i64_type.const_zero(),
                            "",
                        )?
                        .into(),
                    ty: CType::Bool,
                }
            }
            (CType::String, "to_int" | "to_float") if arguments.is_empty() => {
                let (inner, function) = if name == "to_int" {
                    (CType::Int, "destrier_string_to_int")
                } else {
                    (CType::Float, "destrier_string_to_float")
                };
                let slot = self.entry_alloca(&inner)?;
                let present = self.call_runtime_value(function, &[receiver.value, slot.into()])?;
                let parsed = self.builder.build_load(self.llvm_type(&inner), slot, "")?;
                // Absent values must be zero.
                let zero = self.zero(&inner);
                let parsed =
                    self.builder
                        .build_select(present.into_int_value(), parsed, zero, "")?;
                let ty = CType::Optional(Rc::new(inner));
                Value {
                    value: self.build_struct(&ty, &[present, parsed])?,
                    ty,
                }
            }
            (CType::List(_), "length") => {
                let count = self.list_length(receiver.value.into_pointer_value())?;
                Value {
                    value: self.int_from_count(count)?.into(),
                    ty: CType::Int,
                }
            }
            (CType::List(_), "is_empty") => {
                let length = self.list_length(receiver.value.into_pointer_value())?;
                Value {
                    value: self
                        .builder
                        .build_int_compare(
                            inkwell::IntPredicate::EQ,
                            length,
                            i64_type.const_zero(),
                            "",
                        )?
                        .into(),
                    ty: CType::Bool,
                }
            }
            (CType::List(element), "get") => {
                let element = (**element).clone();
                let names = vec!["index".to_string()];
                let Some(values) =
                    self.evaluate_arguments(&names, &[Some(CType::Int)], arguments, span)?
                else {
                    return Ok(Some(self.never()));
                };
                let word = values[0].value.into_int_value();
                self.count_int(word, true)?;
                let (index, small) = self.index_of_int(word)?;
                let list = receiver.value.into_pointer_value();
                let length = self.list_length(list)?;
                let below = self.builder.build_int_compare(
                    inkwell::IntPredicate::ULT,
                    index,
                    length,
                    "",
                )?;
                let inside = self.builder.build_and(small, below, "")?;
                let ty = CType::optional(element.clone());
                let present_block = self.append_block("get.present");
                let absent_block = self.append_block("get.absent");
                let merge = self.append_block("get.end");
                self.builder
                    .build_conditional_branch(inside, present_block, absent_block)?;
                self.builder.position_at_end(present_block);
                let item = self.load_element(list, &element, index)?;
                // A read the caller borrows from the list (lower.rs
                // `borrowable_read`) is not counted.
                if self.borrowed_read != Some(span) {
                    self.retain(item, &element)?;
                }
                let present_value = self.convert(
                    Value {
                        value: item,
                        ty: element.clone(),
                    },
                    &ty,
                    span,
                )?;
                let present_end = self.current_block();
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(absent_block);
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(merge);
                let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
                let absent_value = self.none_of(&ty);
                phi.add_incoming(&[(&present_value, present_end), (&absent_value, absent_block)]);
                Value {
                    value: phi.as_basic_value(),
                    ty,
                }
            }
            (CType::List(element) | CType::Generator(element), "map" | "filter" | "fold") => {
                let element = (**element).clone();
                let lazy = matches!(receiver.ty, CType::Generator(_));
                let value =
                    self.sequence_method(receiver.value, &element, lazy, name, arguments, span)?;
                let Some(value) = value else {
                    return Ok(Some(self.never()));
                };
                value
            }
            (CType::Generator(element), "find" | "any" | "all" | "count") => {
                let element = (**element).clone();
                match self.generator_search(receiver.value, &element, name, arguments, span)? {
                    Some(value) => value,
                    None => return Ok(Some(self.never())),
                }
            }
            (CType::Generator(element), "to_list") => Value {
                value: self.call_runtime_value("destrier_generator_to_list", &[receiver.value])?,
                ty: CType::List(element.clone()),
            },
            (CType::Class(instance), "with") => {
                let instance = *instance;
                let value = self.with_copy(receiver, instance, arguments, span)?;
                self.done_with(receiver, owned)?;
                return Ok(Some(value));
            }
            _ => match self.library_method(receiver, name, arguments, span)? {
                Some(value) if value.ty == CType::Never => return Ok(Some(value)),
                Some(value) => value,
                None => return Ok(None),
            },
        };
        let moved = std::mem::take(&mut self.receiver_moved);
        self.done_with(receiver, owned && !moved)?;
        Ok(Some(result))
    }

    /// `map`, `filter` and `fold` on lists (eager) and generators (lazy,
    /// except `fold`).
    pub(super) fn sequence_method(
        &mut self,
        sequence: BasicValueEnum<'ctx>,
        element: &CType,
        lazy: bool,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        if name == "fold" {
            let source = if lazy {
                FoldSource::Generator(sequence)
            } else {
                FoldSource::List(sequence.into_pointer_value())
            };
            return self.fold(source, element, arguments, span);
        }

        // A list given up (a temporary, or a binding read for the last
        // time) can hold the results itself. Taken before the arguments,
        // whose own calls set it again.
        let consumed = if lazy {
            None
        } else {
            self.consumable_receiver.take()
        };
        let names = vec![if name == "map" { "transform" } else { "keep" }.to_string()];
        let ordered = order_arguments(&names, arguments, span)?;
        let function_expression = ordered[0].1;
        self.hold_receiver();
        let function =
            self.lower_function_value(function_expression, Some(std::slice::from_ref(element)));
        self.end_hold();
        let function = function?;
        if function.ty == CType::Never {
            return Ok(None);
        }
        let CType::Function(function_type) = function.ty.clone() else {
            return Err(CodegenError::new(
                "internal error: `map` needs a function",
                span,
            ));
        };
        let adapter = self
            .adapter(&function_type)?
            .as_global_value()
            .as_pointer_value();
        let value = if name == "map" {
            let result = function_type.return_type.clone();
            let info = self.type_info(&result)?;
            let runtime = if lazy {
                "destrier_generator_map"
            } else {
                "destrier_list_map"
            };
            let keys = if lazy {
                None
            } else {
                self.map_keys(function_expression, element)
            };
            let value = if let Some(keys) = keys {
                // Items with effects, together where their targets differ.
                let (table, count) = self.key_table(&keys)?;
                let profile = self.new_profile();
                self.call_runtime_value(
                    "destrier_list_map_keyed",
                    &[
                        sequence,
                        function.value,
                        adapter.into(),
                        info.into(),
                        table,
                        count,
                        profile.into(),
                    ],
                )?
            } else {
                let profile = self.purity_profile(function_expression);
                let mut arguments = vec![
                    sequence,
                    function.value,
                    adapter.into(),
                    info.into(),
                    profile,
                ];
                let runtime = match self.bulk_function(&function, &function_type, element)? {
                    Some(bulk) => {
                        arguments.push(bulk.as_global_value().as_pointer_value().into());
                        if consumed.is_some() {
                            format!("{runtime}_owned_bulk")
                        } else {
                            format!("{runtime}_bulk")
                        }
                    }
                    None => runtime.to_string(),
                };
                let value = self.call_runtime_value(&runtime, &arguments)?;
                if runtime.ends_with("_owned_bulk") {
                    self.receiver_taken(consumed);
                }
                value
            };
            Value {
                value,
                ty: if lazy {
                    CType::Generator(Rc::new(result))
                } else {
                    CType::List(Rc::new(result))
                },
            }
        } else {
            let runtime = if lazy {
                "destrier_generator_filter"
            } else {
                "destrier_list_filter"
            };
            let profile = self.purity_profile(function_expression);
            let mut arguments = vec![sequence, function.value, adapter.into(), profile];
            let bulk = if lazy {
                None
            } else {
                self.bulk_function(&function, &function_type, element)?
            };
            let runtime = match bulk {
                Some(bulk) => {
                    arguments.push(bulk.as_global_value().as_pointer_value().into());
                    if consumed.is_some() {
                        format!("{runtime}_owned_bulk")
                    } else {
                        format!("{runtime}_bulk")
                    }
                }
                None => runtime.to_string(),
            };
            let value = self.call_runtime_value(&runtime, &arguments)?;
            if runtime.ends_with("_owned_bulk") {
                self.receiver_taken(consumed);
            }
            Value {
                value,
                ty: if lazy {
                    CType::Generator(Rc::new(element.clone()))
                } else {
                    CType::List(Rc::new(element.clone()))
                },
            }
        };
        self.release(function.value, &function.ty)?;
        Ok(Some(value))
    }

    /// For a `map` or `filter` over a named function (a constant closure),
    /// the runtime's `Bulk`: a loop making the calls the adapter would make
    /// one by one, in which LLVM sees the function and can inline it.
    pub(super) fn bulk_function(
        &mut self,
        function: &Value<'ctx>,
        function_type: &Rc<super::types::FunctionType>,
        element: &CType,
    ) -> Result<Option<inkwell::values::FunctionValue<'ctx>>> {
        if function_type.parameters.len() != 1 || function_type.parameters[0] != *element {
            return Ok(None);
        }
        let known = self.known_code(function)?;
        let constant = is_constant(function.value);
        if known.is_none() && !constant {
            return Ok(None);
        }
        let code = known.map(|(code, _)| code);
        let lends = known.is_some_and(|(_, lends)| lends);
        let closure = function.value.into_pointer_value();
        let pointer = self.pointer_type();
        let i64_type = self.context.i64_type();
        let signature = self.context.void_type().fn_type(
            &[
                pointer.into(),
                pointer.into(),
                i64_type.into(),
                pointer.into(),
                i64_type.into(),
                i64_type.into(),
                i64_type.into(),
                pointer.into(),
                i64_type.into(),
            ],
            false,
        );
        let name = self.fresh_inside("bulk");
        let bulk =
            self.module
                .add_function(&name, signature, Some(inkwell::module::Linkage::Private));
        let element = element.clone();
        let result_type = function_type.return_type.clone();
        let function_type = function_type.clone();
        let (result, _) = self.with_function(bulk, Returns::Known(CType::Unit), |this| {
            let parameter = |index: u32| bulk.get_nth_param(index).expect("parameter");
            let closure = if constant {
                closure
            } else {
                parameter(0).into_pointer_value()
            };
            let arguments = parameter(1).into_pointer_value();
            let argument_size = parameter(2).into_int_value();
            let results = parameter(3).into_pointer_value();
            let result_size = parameter(4).into_int_value();
            let from = parameter(5).into_int_value();
            let to = parameter(6).into_int_value();
            let next = parameter(7).into_pointer_value();
            let retain = parameter(8).into_int_value();
            let byte = this.context.i8_type();
            let before = this.current_block();
            let header = this.append_block("bulk.header");
            let body = this.append_block("bulk.body");
            let retained = this.append_block("bulk.retain");
            let call = this.append_block("bulk.call");
            let exit = this.append_block("bulk.exit");
            this.builder.build_unconditional_branch(header)?;
            this.builder.position_at_end(header);
            let index = this.builder.build_phi(i64_type, "index")?;
            index.add_incoming(&[(&from, before)]);
            let index_value = index.as_basic_value().into_int_value();
            let more = this
                .builder
                .build_int_compare(IntPredicate::SLT, index_value, to, "")?;
            this.builder.build_conditional_branch(more, body, exit)?;
            this.builder.position_at_end(body);
            this.builder
                .build_store(next, index_value)?
                .set_volatile(true)
                .map_err(|error| CodegenError::new(error.to_string(), Span::default()))?;
            let offset = this.builder.build_int_mul(index_value, argument_size, "")?;
            let slot = unsafe {
                this.builder
                    .build_in_bounds_gep(byte, arguments, &[offset], "")?
            };
            let argument = this
                .builder
                .build_load(this.llvm_type(&element), slot, "")?;
            let wanted = this.builder.build_int_compare(
                IntPredicate::NE,
                retain,
                i64_type.const_zero(),
                "",
            )?;
            let value = if lends {
                // Lent as it is; one that was the call's to free is freed
                // after it.
                this.builder.build_unconditional_branch(call)?;
                this.builder.position_at_end(call);
                let value = this.call_closure_code(closure, code, &function_type, &[argument])?;
                let done = this.append_block("bulk.done");
                this.builder
                    .build_conditional_branch(wanted, done, retained)?;
                this.builder.position_at_end(retained);
                this.release(argument, &element)?;
                this.builder.build_unconditional_branch(done)?;
                this.builder.position_at_end(done);
                value
            } else {
                this.builder
                    .build_conditional_branch(wanted, retained, call)?;
                this.builder.position_at_end(retained);
                this.retain(argument, &element)?;
                this.builder.build_unconditional_branch(call)?;
                this.builder.position_at_end(call);
                this.call_closure_code(closure, code, &function_type, &[argument])?
            };
            let offset = this.builder.build_int_mul(index_value, result_size, "")?;
            let out = unsafe {
                this.builder
                    .build_in_bounds_gep(byte, results, &[offset], "")?
            };
            let _ = &result_type;
            this.builder.build_store(out, value)?;
            let following =
                this.builder
                    .build_int_add(index_value, i64_type.const_int(1, false), "")?;
            let end = this.current_block();
            index.add_incoming(&[(&following, end)]);
            this.builder.build_unconditional_branch(header)?;
            this.builder.position_at_end(exit);
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let _: () = result;
        Ok(Some(bulk))
    }

    /// `(start..end).fold(...)` or `(start..=end).fold(...)`. Folds the
    /// numbers in a loop of its own, as `range_next` in the runtime would
    /// give them, with no range object and no call through a pointer for
    /// each number.
    fn fold_range(
        &mut self,
        inclusive: bool,
        left: &Expression,
        right: &Expression,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        let (start, start_owned) = self.lower_operand(left)?;
        self.push_scope();
        if start_owned {
            self.hold(start.value, &start.ty);
        }
        let end = self.lower_operand(right);
        self.end_hold();
        let (end, end_owned) = end?;
        if start.ty == CType::Never || end.ty == CType::Never {
            return Ok(self.never());
        }
        let start = self.own(start, start_owned)?;
        let source = FoldSource::Range {
            start: start.value.into_int_value(),
            end: end.value.into_int_value(),
            inclusive,
        };
        self.push_scope();
        if end_owned {
            self.hold(end.value, &end.ty);
        }
        let value = self.fold(source, &CType::Int, arguments, span);
        self.end_hold();
        let value = value?;
        self.done_with(&end, end_owned)?;
        Ok(value.unwrap_or_else(|| self.never()))
    }

    /// `fold` on a list, a generator or a range. Lists and ranges fold in
    /// a loop generated here, calling the function directly (its closure is
    /// a constant for a named function, so LLVM sees the function and can
    /// inline it); other generators fold in the runtime. The function is
    /// called on the items in order either way, so nothing observable
    /// changes.
    fn fold(
        &mut self,
        source: FoldSource<'ctx>,
        element: &CType,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let names = vec!["initial".to_string(), "combine".to_string()];
        let ordered = order_arguments(&names, arguments, span)?;
        // The starting value comes first, so that its type can pick the
        // function's copy.
        let initial_expression = ordered
            .iter()
            .find(|(slot, _)| *slot == 0)
            .map(|(_, e)| *e)
            .expect("initial");
        let function_expression = ordered
            .iter()
            .find(|(slot, _)| *slot == 1)
            .map(|(_, e)| *e)
            .expect("combine");
        self.hold_receiver();
        if let FoldSource::Range { start, .. } = &source {
            self.hold((*start).into(), &CType::Int);
        }
        let initial = self.lower(initial_expression)?;
        if initial.ty == CType::Never {
            self.end_hold();
            if let FoldSource::Range { start, .. } = source {
                self.release(start.into(), &CType::Int)?;
            }
            return Ok(None);
        }
        // `fold([], add)`, `fold(none, best)`: an empty list holds, and
        // `none` is, what the function's first parameter says. A value given
        // where that one may be absent (`fold(9, best)`) may be too.
        let total = self
            .checked
            .expression_types
            .get(&function_expression.span)
            .and_then(|ty| self.checked.types.members(ty))
            .and_then(|members| members.method("call").cloned())
            .and_then(|call| call.parameters.into_iter().next())
            .and_then(|(_, total)| self.concretize(&total));
        let declared_total = total.clone();
        let initial = match total {
            Some(ty)
                if initial.ty == CType::None
                    || self.mentions_never(&initial.ty)
                    || (matches!(ty, CType::Optional(_))
                        && !matches!(initial.ty, CType::Optional(_))) =>
            {
                Value {
                    value: self.convert(initial, &ty, span)?,
                    ty,
                }
            }
            _ => initial,
        };
        self.hold(initial.value, &initial.ty);
        let mut function = self.lower_function_value(
            function_expression,
            Some(&[initial.ty.clone(), element.clone()]),
        )?;
        self.end_hold();
        let mut initial = initial;
        // A total that starts as one variant of an enum becomes another: the
        // copy of the function for the enum itself, or for the class or the
        // shape it declares.
        if let CType::Function(function_type) = &function.ty
            && function_type.return_type != function_type.parameters[0]
            && let Some(ty) = declared_total
            && ty != initial.ty
        {
            self.discard(function)?;
            initial = Value {
                value: self.convert(initial, &ty, span)?,
                ty: ty.clone(),
            };
            self.push_scope();
            self.hold(initial.value, &initial.ty);
            function = self
                .lower_function_value(function_expression, Some(&[ty.clone(), element.clone()]))?;
            self.end_hold();
        }
        let CType::Function(function_type) = function.ty.clone() else {
            return Err(CodegenError::new(
                "internal error: `fold` needs a function",
                span,
            ));
        };
        let total_type = function_type.parameters[0].clone();
        if function_type.return_type != total_type {
            return Err(CodegenError::new(
                format!(
                    "code generation needs the function given to `fold` to return the type it takes first, `{}`",
                    self.describe(&total_type)
                ),
                function_expression.span,
            ));
        }
        let known = self.known_code(&function)?;
        let initial = self.convert(initial, &total_type, span)?;
        let slot = self.entry_alloca(&total_type)?;
        self.builder.build_store(slot, initial)?;
        // The loops pass items as they are; a function taking another
        // type for them (a shape the item fits) folds in the runtime.
        let direct = function_type.parameters[1] == *element;
        // The list keeps its items during the fold, so they can be lent.
        let from_list = direct && matches!(source, FoldSource::List(_));
        let known = known.filter(|(_, lends)| from_list || !lends);
        let code = known.map(|(code, _)| code);
        let lends = known.is_some_and(|(_, lends)| lends);
        // A fold that only adds up a value of each item may be cut into
        // parts folded on the pool (see fold.rs); the plain loop below
        // runs otherwise.
        let split_source = match &source {
            FoldSource::List(list) if direct => Some(SplitSource::List {
                list: *list,
                element: element.clone(),
            }),
            FoldSource::Range {
                start,
                end,
                inclusive,
            } => Some(SplitSource::Range {
                start: *start,
                end: *end,
                inclusive: *inclusive,
            }),
            _ => None,
        };
        let after = match self
            .fold_split_operator(function_expression, &function_type, &total_type)
            .zip(split_source)
        {
            Some((operator, split)) => Some(self.begin_split_fold(
                operator,
                &split,
                function.value.into_pointer_value(),
                known,
                &function_type,
                slot,
            )?),
            None => None,
        };
        match source {
            FoldSource::List(list) if direct => {
                let closure = function.value.into_pointer_value();
                let i64_type = self.context.i64_type();
                let length = self.list_length(list)?;
                let before = self.current_block();
                let header = self.append_block("fold.header");
                let body = self.append_block("fold.body");
                let exit = self.append_block("fold.exit");
                self.builder.build_unconditional_branch(header)?;
                self.builder.position_at_end(header);
                let index = self.builder.build_phi(i64_type, "index")?;
                index.add_incoming(&[(&i64_type.const_zero(), before)]);
                let index_value = index.as_basic_value().into_int_value();
                let more =
                    self.builder
                        .build_int_compare(IntPredicate::SLT, index_value, length, "")?;
                self.builder.build_conditional_branch(more, body, exit)?;
                self.builder.position_at_end(body);
                let item = self.load_element(list, element, index_value)?;
                if !lends {
                    self.retain(item, element)?;
                }
                let total = self
                    .builder
                    .build_load(self.llvm_type(&total_type), slot, "")?;
                let next = self.call_closure_code(closure, code, &function_type, &[total, item])?;
                self.builder.build_store(slot, next)?;
                let following =
                    self.builder
                        .build_int_add(index_value, i64_type.const_int(1, false), "")?;
                let end = self.current_block();
                self.builder.build_unconditional_branch(header)?;
                index.add_incoming(&[(&following, end)]);
                self.builder.position_at_end(exit);
            }
            FoldSource::Range {
                start,
                end,
                inclusive,
            } => {
                // A range of small numbers (the common case) counts with a
                // plain number: no tag test or overflow check per item,
                // and its numbers need no counting.
                let current = self.context.i64_type();
                let one_bit = current.const_int(1, false);
                let both = self.builder.build_and(start, end, "")?;
                let both_bit = self.builder.build_and(both, one_bit, "")?;
                let small = self.builder.build_int_compare(
                    IntPredicate::NE,
                    both_bit,
                    current.const_zero(),
                    "",
                )?;
                let small_block = self.append_block("fold.small");
                let big_block = self.append_block("fold.big");
                let joined = self.append_block("fold.joined");
                let branch =
                    self.builder
                        .build_conditional_branch(small, small_block, big_block)?;
                self.usually(branch)?;
                self.builder.position_at_end(small_block);
                let first = self.builder.build_right_shift(start, one_bit, true, "")?;
                let last = self.builder.build_right_shift(end, one_bit, true, "")?;
                let before = self.current_block();
                let small_header = self.append_block("fold.small.header");
                let small_body = self.append_block("fold.small.body");
                self.builder.build_unconditional_branch(small_header)?;
                self.builder.position_at_end(small_header);
                let number = self.builder.build_phi(current, "number")?;
                number.add_incoming(&[(&first, before)]);
                let number_value = number.as_basic_value().into_int_value();
                let more = self.builder.build_int_compare(
                    if inclusive {
                        IntPredicate::SLE
                    } else {
                        IntPredicate::SLT
                    },
                    number_value,
                    last,
                    "",
                )?;
                self.builder
                    .build_conditional_branch(more, small_body, joined)?;
                self.builder.position_at_end(small_body);
                let word = self.int_from_count(number_value)?;
                let item = if direct {
                    word.into()
                } else {
                    self.convert(
                        Value {
                            value: word.into(),
                            ty: CType::Int,
                        },
                        &function_type.parameters[1],
                        span,
                    )?
                };
                let total = self
                    .builder
                    .build_load(self.llvm_type(&total_type), slot, "")?;
                let next = self.call_closure_code(
                    function.value.into_pointer_value(),
                    code,
                    &function_type,
                    &[total, item],
                )?;
                self.builder.build_store(slot, next)?;
                // `last` is at most the largest small number, so this
                // never wraps.
                let following = self.builder.build_int_add(number_value, one_bit, "")?;
                let small_end = self.current_block();
                self.builder.build_unconditional_branch(small_header)?;
                number.add_incoming(&[(&following, small_end)]);
                self.builder.position_at_end(big_block);
                let current_slot = self.entry_alloca(&CType::Int)?;
                self.builder.build_store(current_slot, start)?;
                let header = self.append_block("fold.header");
                let body = self.append_block("fold.body");
                let exit = self.append_block("fold.exit");
                self.builder.build_unconditional_branch(header)?;
                self.builder.position_at_end(header);
                let word = self
                    .builder
                    .build_load(current, current_slot, "")?
                    .into_int_value();
                let predicate = if inclusive {
                    IntPredicate::SLE
                } else {
                    IntPredicate::SLT
                };
                let more = self.int_compare(predicate, word, end)?;
                self.builder.build_conditional_branch(more, body, exit)?;
                self.builder.position_at_end(body);
                // The number goes to the function, which owns it; the
                // next one is new.
                let one = self.small_int(1);
                let following = self.int_arithmetic(BinaryOperator::Add, word, one)?;
                self.builder.build_store(current_slot, following)?;
                let item = if direct {
                    word.into()
                } else {
                    self.convert(
                        Value {
                            value: word.into(),
                            ty: CType::Int,
                        },
                        &function_type.parameters[1],
                        span,
                    )?
                };
                let total = self
                    .builder
                    .build_load(self.llvm_type(&total_type), slot, "")?;
                let next = self.call_closure_code(
                    function.value.into_pointer_value(),
                    code,
                    &function_type,
                    &[total, item],
                )?;
                self.builder.build_store(slot, next)?;
                self.builder.build_unconditional_branch(header)?;
                self.builder.position_at_end(exit);
                let last = self.builder.build_load(current, current_slot, "")?;
                self.release(last, &CType::Int)?;
                self.builder.build_unconditional_branch(joined)?;
                self.builder.position_at_end(joined);
            }
            other => {
                let (sequence, runtime) = match other {
                    FoldSource::List(list) => (list.into(), "destrier_list_fold"),
                    FoldSource::Generator(generator) => (generator, "destrier_generator_fold"),
                    FoldSource::Range { .. } => unreachable!("folded above"),
                };
                let adapter = self.adapter(&function_type)?;
                let info = self.type_info(&total_type)?;
                self.call_runtime(
                    runtime,
                    &[
                        sequence,
                        slot.into(),
                        function.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        info.into(),
                    ],
                )?;
            }
        }
        if let Some(after) = after {
            self.builder.build_unconditional_branch(after)?;
            self.builder.position_at_end(after);
        }
        self.release(function.value, &function.ty)?;
        let total = self
            .builder
            .build_load(self.llvm_type(&total_type), slot, "")?;
        Ok(Some(Value {
            value: total,
            ty: total_type,
        }))
    }

    /// `object.with(field = value, ...)`: a copy with some fields replaced.
    fn with_copy(
        &mut self,
        receiver: &Value<'ctx>,
        instance: usize,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        let layout = self.instances[instance].llvm;
        let field_types = self.instances[instance].fields.clone();
        let class = self.class_of(instance);
        let names: Vec<String> = self.checked.types.classes[class]
            .fields
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let mut replaced: Vec<Option<Value<'ctx>>> = vec![None; names.len()];
        // Fields reached through an exposed field are changed in a copy of
        // that field: `account.with(name = n)` is
        // `account.with(owner = account.owner.with(name = n))`.
        let mut through: Vec<(usize, Vec<Argument>)> = Vec::new();
        self.hold_receiver();
        for argument in arguments {
            let name = argument
                .name
                .as_ref()
                .expect("checked: `with` takes named arguments");
            let index = match names.iter().position(|field| *field == name.name) {
                Some(index) => index,
                None => {
                    let (path, _) = self
                        .checked
                        .types
                        .field_path(class, &name.name)
                        .expect("checked field");
                    match through.iter_mut().find(|(exposed, _)| *exposed == path[0]) {
                        Some((_, group)) => group.push(argument.clone()),
                        None => through.push((path[0], vec![argument.clone()])),
                    }
                    continue;
                }
            };
            let value = match self.lower_handed_on(&argument.value, false)? {
                Some(value) => value,
                None => self.lower_with_hint(&argument.value, Some(&field_types[index]))?,
            };
            self.hold(value.value, &value.ty);
            if value.ty == CType::Never {
                self.end_hold();
                return Ok(self.never());
            }
            replaced[index] = Some(value);
        }
        for (index, group) in through {
            let CType::Class(inner_instance) = field_types[index] else {
                return Err(CodegenError::new(
                    "internal error: `with` through a field that is not a class",
                    span,
                ));
            };
            let inner = Value {
                value: self.load_field(
                    layout,
                    receiver.value.into_pointer_value(),
                    index as u32 + 2,
                )?,
                ty: field_types[index].clone(),
            };
            let value = self.with_copy(&inner, inner_instance, &group, span)?;
            self.hold(value.value, &value.ty);
            if value.ty == CType::Never {
                self.end_hold();
                return Ok(self.never());
            }
            replaced[index] = Some(value);
        }
        self.end_hold();
        let mut values = Vec::new();
        for (index, ty) in field_types.iter().enumerate() {
            match replaced[index].take() {
                Some(value) => values.push(value),
                None => {
                    let value = self.load_field(
                        layout,
                        receiver.value.into_pointer_value(),
                        index as u32 + 2,
                    )?;
                    self.retain(value, ty)?;
                    values.push(Value {
                        value,
                        ty: ty.clone(),
                    });
                }
            }
        }
        self.build_object(instance, values, span)
    }
}

/// Names of the parameters of a function type written without names:
/// `value`, or `value1`, `value2`, ...
fn default_parameter_names(count: usize) -> Vec<String> {
    if count == 1 {
        return vec!["value".to_string()];
    }
    (1..=count).map(|index| format!("value{index}")).collect()
}

/// What `fold` goes over.
enum FoldSource<'ctx> {
    /// A list, borrowed.
    List(PointerValue<'ctx>),
    /// A generator, borrowed.
    Generator(BasicValueEnum<'ctx>),
    /// The numbers of a range: its start owned, its end borrowed.
    Range {
        start: IntValue<'ctx>,
        end: IntValue<'ctx>,
        inclusive: bool,
    },
}

/// Whether a value is a constant, which counting ignores: a literal number
/// or a static string.
pub(super) fn is_constant(value: BasicValueEnum<'_>) -> bool {
    match value {
        BasicValueEnum::IntValue(value) => value.is_const(),
        BasicValueEnum::FloatValue(value) => value.is_const(),
        BasicValueEnum::PointerValue(value) => value.is_const(),
        BasicValueEnum::StructValue(value) => value.is_const(),
        _ => false,
    }
}
