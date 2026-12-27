//! Values that can be of several classes: runtime dispatch.
//!
//! Most code is compiled once per concrete class (monomorphization). When one
//! value can hold different classes, as in `if flag { user } else { dog }` or
//! `[user, dog]`, its type is the shape the classes share, and the value is
//! a pair `{ object, table }`. The table is a constant made for each pair of
//! class instance and shape: the instance's number, then one function per
//! field of the shape (returning the field's value) and one per method
//! (calling the class's method). Reading a field or calling a method goes
//! through the table.
//!
//! A value of one shape used where another shape is wanted gets the table
//! for the other shape from a function that looks at the instance number.
//! That function is filled in at the end, once every class that can reach
//! it is known.
//!
//! A class whose fields are typed by shapes can have several instances (one
//! per combination of field types). Before it goes into a shape value, an
//! object is copied into its class's *default* instance, the one whose
//! shape-typed fields are shape values, so that a `match` on the class can
//! tell which layout the object has.

use super::types::CType;
use super::{Callable, CodegenError, FAST_CALL, Generator, Result, Returns, Value};
use crate::source::Span;
use crate::types::{Shape, Type};
use inkwell::IntPredicate;
use inkwell::module::Linkage;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, StructType};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue};
use std::sync::Arc;

pub struct DynamicShape<'ctx> {
    /// The shape as the type checker sees it.
    pub shape: Arc<Shape>,
    pub fields: Vec<(String, CType)>,
    /// Name, parameter types (without `self`), return type.
    pub methods: Vec<(String, Vec<CType>, CType)>,
    /// `{ i64 instance, ptr field..., ptr method... }`
    pub table: StructType<'ctx>,
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// The concrete type of values of this shape that can be of any class
    /// fitting it, or `None` when one of its members has no concrete type.
    pub(super) fn dynamic_for(&mut self, shape: &Arc<Shape>) -> Option<usize> {
        let key = self.shape_key(shape);
        self.dynamic_for_key(shape, key)
    }

    /// A value of a generic enum filled in with concrete types: its own
    /// concrete type, which remembers the type arguments, so that the
    /// enum's methods and patterns know what `T` is.
    pub(super) fn dynamic_for_enum(
        &mut self,
        shape: &Arc<Shape>,
        template: usize,
        bindings: Vec<(String, CType)>,
    ) -> Option<usize> {
        let arguments: Vec<String> = bindings.iter().map(|(_, ty)| format!("{ty:?}")).collect();
        let key = format!("enum {template} <{}>", arguments.join(", "));
        let id = self.dynamic_for_key(shape, key)?;
        self.dynamic_arguments.entry(id).or_insert(bindings);
        self.dynamic_enums.entry(id).or_insert(template);
        Some(id)
    }

    fn dynamic_for_key(&mut self, shape: &Arc<Shape>, key: String) -> Option<usize> {
        if let Some(id) = self.dynamic_keys.get(&key) {
            return Some(*id);
        }
        // Registered first: a shape can mention itself.
        let id = self.dynamics.len();
        self.dynamic_keys.insert(key.clone(), id);
        self.dynamics.push(DynamicShape {
            shape: shape.clone(),
            fields: Vec::new(),
            methods: Vec::new(),
            table: self.context.opaque_struct_type(&format!("shape.{id}")),
        });
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let mut complete = true;
        // `Self` is the shape value itself: `equals(other: Self)` takes a
        // value of this shape, whose class is compared before the call.
        let members = crate::types::shape_members(shape, &Type::Shape(shape.clone()));
        let shape = &Shape {
            name: shape.name.clone(),
            fields: members.fields,
            methods: members.methods,
        };
        for (name, ty) in &shape.fields {
            match self.concretize(ty) {
                Some(ty) => fields.push((name.clone(), ty)),
                None => complete = false,
            }
        }
        for signature in &shape.methods {
            // Not every value has it: called on any (see `Self::method`).
            if crate::defaults::is_method_helper(&signature.name) {
                continue;
            }
            let mut parameters = Vec::new();
            for (_, ty) in &signature.parameters {
                match self.concretize(ty) {
                    Some(ty) => parameters.push(ty),
                    None => complete = false,
                }
            }
            match self.concretize(&signature.return_type) {
                Some(ty) => methods.push((signature.name.clone(), parameters, ty)),
                None => complete = false,
            }
        }
        if !complete {
            self.dynamic_keys.remove(&key);
            return None;
        }
        let pointer = self.pointer_type();
        let mut entries = vec![self.context.i64_type().as_basic_type_enum()];
        entries.extend((0..fields.len() + methods.len()).map(|_| pointer.as_basic_type_enum()));
        self.dynamics[id].table.set_body(&entries, false);
        self.dynamics[id].fields = fields;
        self.dynamics[id].methods = methods;
        Some(id)
    }

    /// Shapes with the same members are one concrete type.
    fn shape_key(&self, shape: &Shape) -> String {
        let types = &self.checked.types;
        let mut members: Vec<String> = shape
            .fields
            .iter()
            .map(|(name, ty)| format!("{name}: {}", types.display(ty)))
            .collect();
        members.extend(shape.methods.iter().map(|signature| {
            let parameters: Vec<String> = signature
                .parameters
                .iter()
                .map(|(_, ty)| types.display(ty))
                .collect();
            format!(
                "fun {}({}) -> {}",
                signature.name,
                parameters.join(", "),
                types.display(&signature.return_type)
            )
        }));
        members.sort();
        members.join(", ")
    }

    /// The type the checker gives values of this concrete type, for classes
    /// and shape values.
    fn object_type(&self, ty: &CType) -> Option<Type> {
        match ty {
            CType::Class(instance) => Some(self.instance_type(*instance)),
            CType::Dynamic(id) => Some(Type::Shape(self.dynamics[*id].shape.clone())),
            _ => None,
        }
    }

    /// The common concrete type of two values of different classes (or
    /// shapes): a shape value. `None` when they are not both objects.
    pub(super) fn join_objects(&mut self, first: &CType, second: &CType) -> Option<CType> {
        let first_type = self.object_type(first)?;
        let second_type = self.object_type(second)?;
        // A shape value that the other fits keeps its shape.
        if let CType::Dynamic(_) = first
            && self.checked.types.fits(&second_type, &first_type)
        {
            return Some(first.clone());
        }
        if let CType::Dynamic(_) = second
            && self.checked.types.fits(&first_type, &second_type)
        {
            return Some(second.clone());
        }
        // Two variants of an enum make the enum, which for a generic enum
        // remembers its type arguments.
        if let Some(joined @ Type::Enum(_)) = self.checked.types.join(&first_type, &second_type)
            && let Some(ty) = self.concretize(&joined)
        {
            return Some(ty);
        }
        // Two copies of one plain class whose fields hold different
        // things (`J(Id.X, 1)` and `J(Id.Y, 2)`) make the class as declared.
        if let (CType::Class(a), CType::Class(b)) = (first, second) {
            let class = self.class_of(*a);
            if class == self.class_of(*b)
                && self.checked.types.classes[class].type_parameters.is_empty()
                && let Some(default) = self.default_instance(class)
            {
                return Some(CType::Class(default));
            }
        }
        if let Some(joined) = self.join_type_arguments(first, second) {
            return Some(joined);
        }
        let Type::Shape(shape) = self.checked.types.common_shape(&first_type, &second_type) else {
            return None;
        };
        self.dynamic_for(&shape).map(CType::Dynamic)
    }

    /// Two values of one generic class filled in with different types
    /// (`1 -> moves` and `1 -> [2]`, a `Pair<Int, List<Int?>>` and a
    /// `Pair<Int, List<Int>>`) make the class filled in with what each two
    /// types make, as in the checker (`Types::join_mut`). `None` when that
    /// would take a shape made up for the two, or a field that cannot be
    /// converted (a function).
    fn join_type_arguments(&mut self, first: &CType, second: &CType) -> Option<CType> {
        let (CType::Class(a), CType::Class(b)) = (first, second) else {
            return None;
        };
        let class = self.class_of(*a);
        let count = self.checked.types.classes[class].type_parameters.len();
        if class != self.class_of(*b)
            || count == 0
            || self.checked.types.classes[class].enumeration.is_some()
        {
            return None;
        }
        let ours = self.instance_type_arguments(*a);
        let theirs = self.instance_type_arguments(*b);
        if ours.len() != count || theirs.len() != count {
            return None;
        }
        let mut arguments = Vec::with_capacity(count);
        for parameter in 0..count {
            let name = &self.checked.types.classes[class].type_parameters[parameter].name;
            let (_, one) = ours.iter().find(|(given, _)| given == name)?;
            let (_, other) = theirs.iter().find(|(given, _)| given == name)?;
            let joined = self.join(one, other, Span::default()).ok()?;
            if matches!(joined, CType::Dynamic(_)) && joined != *one && joined != *other {
                return None;
            }
            arguments.push(joined);
        }
        let joined = self.generic_instance(class, arguments)?;
        let fields = self.instances[joined].fields.clone();
        let converts = [*a, *b].into_iter().all(|instance| {
            let from = &self.instances[instance].fields;
            from.len() == fields.len()
                && from
                    .iter()
                    .zip(&fields)
                    .all(|(from, to)| self.field_converts(from, to))
        });
        converts.then_some(CType::Class(joined))
    }

    /// Whether `convert` can make a field of type `to` from one of type
    /// `from`.
    fn field_converts(&self, from: &CType, to: &CType) -> bool {
        match (from, to) {
            (CType::Never, _) => true,
            (CType::List(from), CType::List(_)) if **from == CType::Never => true,
            (CType::Set(from), CType::Set(_)) if **from == CType::Never => true,
            (CType::Map(from, _), CType::Map(..)) if **from == CType::Never => true,
            (CType::Map(from_key, from), CType::Map(to_key, to)) => {
                self.list_items_convert(from_key, to_key) && self.list_items_convert(from, to)
            }
            (CType::Optional(from), CType::Optional(to)) => self.field_converts(from, to),
            (from, CType::Optional(to)) if *from != CType::None => self.field_converts(from, to),
            _ => self.list_items_convert(from, to),
        }
    }

    /// Converts an owned class value or shape value to a shape value.
    pub(super) fn make_dynamic(
        &mut self,
        value: Value<'ctx>,
        target: usize,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        let ty = CType::Dynamic(target);
        match value.ty {
            CType::Class(instance) => {
                let (object, instance) =
                    self.canonical(value.value.into_pointer_value(), instance, span)?;
                // A variant built before its type was known (`D<Never>.G`
                // returned as a `D<Int>`) counts as the shape's own variant.
                let instance = self.converted_instance(instance, target);
                let table = self.vtable(instance, target, span)?;
                self.build_struct(&ty, &[object.into(), table.into()])
            }
            CType::Dynamic(source) if source == target => Ok(value.value),
            CType::Dynamic(source) => {
                let convert = self.dynamic_conversion(source, target);
                let object = self.extract(value.value, 0)?;
                let table = self.extract(value.value, 1)?;
                let table = self
                    .builder
                    .build_call(convert, &[table.into()], "")?
                    .try_as_basic_value()
                    .basic()
                    .expect("a table");
                self.build_struct(&ty, &[object, table])
            }
            other => Err(self.unsupported_conversion(&other, &ty, span)),
        }
    }

    /// `ptr convert(ptr object)`: a copy of an owned object of the instance
    /// `from` as one of `to`, another instance of its class, with each field
    /// converted. A function rather than code in place, as a class can hold
    /// others of its own (`Node<Int>` in a `Node<Int?>`).
    pub(super) fn class_conversion(
        &mut self,
        from: usize,
        to: usize,
        span: Span,
    ) -> Result<FunctionValue<'ctx>> {
        if let Some(function) = self.class_conversions.get(&(from, to)) {
            return Ok(*function);
        }
        let pointer = self.pointer_type();
        let function_type = pointer.fn_type(&[pointer.into()], false);
        let name = self.fresh("convert.class");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.class_conversions.insert((from, to), function);
        let saved = self.builder.get_insert_block();
        self.begin_function(function, Returns::Known(CType::Class(to)));
        let written = self.write_class_conversion(function, from, to, span);
        self.end_function();
        if let Some(block) = saved {
            self.builder.position_at_end(block);
        }
        written?;
        Ok(function)
    }

    fn write_class_conversion(
        &mut self,
        function: FunctionValue<'ctx>,
        from: usize,
        to: usize,
        span: Span,
    ) -> Result<()> {
        let object = function
            .get_nth_param(0)
            .expect("the object")
            .into_pointer_value();
        let layout = self.instances[from].llvm;
        let mut fields = Vec::new();
        for (index, ty) in self.instances[from].fields.clone().into_iter().enumerate() {
            let value = self.load_field(layout, object, index as u32 + 2)?;
            self.retain(value, &ty)?;
            fields.push(Value { value, ty });
        }
        self.release(object.into(), &CType::Class(from))?;
        let copy = self.build_object(to, fields, span)?;
        self.builder.build_return(Some(&copy.value))?;
        Ok(())
    }

    /// Copies an object into its class's default instance when it is
    /// another instance of the class.
    fn canonical(
        &mut self,
        object: PointerValue<'ctx>,
        instance: usize,
        span: Span,
    ) -> Result<(PointerValue<'ctx>, usize)> {
        let class = self.class_of(instance);
        // A generic class's default instance holds the type arguments of
        // wherever it was first made (`Handler.Message<Msg>`): an instance
        // for other arguments (`Handler.Message<Never>`) keeps its own.
        if !self.checked.types.classes[class].type_parameters.is_empty() {
            return Ok((object, instance));
        }
        let Some(default) = self.default_instance(class) else {
            return Ok((object, instance));
        };
        if default == instance {
            return Ok((object, instance));
        }
        let layout = self.instances[instance].llvm;
        let field_types = self.instances[instance].fields.clone();
        let mut values = Vec::new();
        for (index, ty) in field_types.iter().enumerate() {
            let value = self.load_field(layout, object, index as u32 + 2)?;
            self.retain(value, ty)?;
            values.push(Value {
                value,
                ty: ty.clone(),
            });
        }
        let copy = self.build_object(default, values, span)?;
        self.release(object.into(), &CType::Class(instance))?;
        Ok((copy.value.into_pointer_value(), default))
    }

    /// The constant table of a class instance seen as a shape.
    fn vtable(&mut self, instance: usize, shape: usize, span: Span) -> Result<PointerValue<'ctx>> {
        if let Some(global) = self.vtables.get(&(instance, shape)) {
            return Ok(global.as_pointer_value());
        }
        let table = self.dynamics[shape].table;
        let name = self.fresh("table");
        let global = self.module.add_global(table, None, &name);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        self.vtables.insert((instance, shape), global);

        let key = self.instance_key(instance);
        let mut entries: Vec<BasicValueEnum<'ctx>> =
            vec![self.context.i64_type().const_int(key as u64, false).into()];
        let fields = self.dynamics[shape].fields.clone();
        for (field, ty) in &fields {
            let getter = self.field_getter(instance, field, ty, span)?;
            entries.push(getter.as_global_value().as_pointer_value().into());
        }
        let methods = self.dynamics[shape].methods.clone();
        for (method, parameters, return_type) in &methods {
            let thunk = self.method_thunk(instance, method, parameters, return_type, span)?;
            entries.push(thunk.as_global_value().as_pointer_value().into());
        }
        global.set_initializer(&table.const_named_struct(&entries));
        Ok(global.as_pointer_value())
    }

    /// `T get(ptr object)`: the field's value, owned, as the shape's type.
    /// A field reached through exposed fields is loaded through them.
    fn field_getter(
        &mut self,
        instance: usize,
        field: &str,
        ty: &CType,
        span: Span,
    ) -> Result<FunctionValue<'ctx>> {
        let owner = self.exposed_owner(instance, field);
        if owner.is_none_or(|owner| self.field_index(owner, field).is_none()) {
            return Err(CodegenError::new(
                format!("internal error: no field `{field}` for a shape value"),
                span,
            ));
        }
        let function_type = self
            .llvm_type(ty)
            .fn_type(&[self.pointer_type().into()], false);
        let name = self.fresh("get");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let target = ty.clone();
        self.with_function(function, Returns::Known(target.clone()), |this| {
            let object = function.get_nth_param(0).expect("object");
            let (inner, owned) = this.reach_member(
                Value {
                    value: object,
                    ty: CType::Class(instance),
                },
                false,
                field,
            )?;
            let CType::Class(inner_instance) = inner.ty else {
                return Err(CodegenError::new(
                    format!("internal error: no field `{field}` for a shape value"),
                    span,
                ));
            };
            let index = this
                .field_index(inner_instance, field)
                .expect("checked above");
            let layout = this.instances[inner_instance].llvm;
            let field_type = this.instances[inner_instance].fields[index].clone();
            let value =
                this.load_field(layout, inner.value.into_pointer_value(), index as u32 + 2)?;
            this.retain(value, &field_type)?;
            this.done_with(&inner, owned)?;
            let converted = this.convert(
                Value {
                    value,
                    ty: field_type.clone(),
                },
                &target,
                span,
            )?;
            this.builder.build_return(Some(&converted))?;
            Ok(())
        })?;
        Ok(function)
    }

    /// The instance that has `name` itself, following exposed fields from
    /// `instance`. `None` when an exposed field on the way is not a single
    /// class.
    fn exposed_owner(&self, mut instance: usize, name: &str) -> Option<usize> {
        while let Some(index) = self
            .checked
            .types
            .exposed_via(self.class_of(instance), name)
        {
            match self.instances[instance].fields[index] {
                CType::Class(next) => instance = next,
                _ => return None,
            }
        }
        Some(instance)
    }

    /// `R call(ptr object, parameters...)`: calls the class's method. Takes
    /// the object and the arguments owned, as methods do.
    fn method_thunk(
        &mut self,
        instance: usize,
        method: &str,
        parameters: &[CType],
        return_type: &CType,
        span: Span,
    ) -> Result<FunctionValue<'ctx>> {
        let unsupported = |this: &Self| {
            CodegenError::new(
                format!(
                    "code generation does not support the built-in method `{method}` of `{}` through a shape yet",
                    this.checked.types.classes[this.class_of(instance)].name
                ),
                span,
            )
        };
        let Some(owner) = self.exposed_owner(instance, method) else {
            return Err(unsupported(self));
        };
        let callable = match self.method(self.class_of(owner), method) {
            Some(callable) => callable,
            // A method of the variant's enum: the function `Enum.method`.
            None => match self.enum_method(&CType::Class(owner), method) {
                Some(function) => Callable::Function(function),
                None => return Err(unsupported(self)),
            },
        };
        let mut llvm_parameters: Vec<BasicMetadataTypeEnum<'ctx>> =
            vec![self.pointer_type().into()];
        llvm_parameters.extend(parameters.iter().map(|ty| {
            let ty: BasicMetadataTypeEnum<'ctx> = self.llvm_type(ty).into();
            ty
        }));
        let function_type = self.llvm_type(return_type).fn_type(&llvm_parameters, false);
        let name = self.fresh("call");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        // A class function that does not use `self` is not given the object.
        let without_self = matches!(
            callable,
            Callable::Method {
                has_self: false,
                ..
            }
        );
        let mut key = if without_self {
            Vec::new()
        } else {
            vec![CType::Class(owner)]
        };
        key.extend(parameters.iter().cloned());
        let target = return_type.clone();
        self.with_function(function, Returns::Known(target.clone()), |this| {
            let copy = this.function_instance(callable, key.clone(), span)?;
            let object = function.get_nth_param(0).expect("object");
            let (inner, _) = this.reach_member(
                Value {
                    value: object,
                    ty: CType::Class(instance),
                },
                true,
                method,
            )?;
            let mut arguments: Vec<BasicMetadataValueEnum<'ctx>> = if without_self {
                this.discard(inner)?;
                Vec::new()
            } else {
                vec![inner.value.into()]
            };
            arguments.extend(
                function
                    .get_param_iter()
                    .skip(1)
                    .map(|parameter| -> BasicMetadataValueEnum<'ctx> { parameter.into() }),
            );
            let call = this.builder.build_call(copy.function, &arguments, "")?;
            call.set_call_convention(FAST_CALL);
            let result = call.try_as_basic_value().basic().expect("a value");
            // The adapter got its arguments owned: those the method borrows
            // are its own to release.
            let borrowed = this.borrowed_parameters(callable);
            for ((argument, ty), lent) in arguments.iter().zip(&key).zip(&borrowed) {
                if *lent && ty.is_lendable() {
                    let value: BasicValueEnum<'ctx> =
                        (*argument).try_into().expect("arguments are values");
                    this.release(value, ty)?;
                }
            }
            let converted = this.convert(
                Value {
                    value: result,
                    ty: copy.return_type.clone(),
                },
                &target,
                span,
            )?;
            this.builder.build_return(Some(&converted))?;
            Ok(())
        })?;
        Ok(function)
    }

    /// The function in a shape value's table at `entry` (fields first).
    fn table_entry(
        &mut self,
        value: BasicValueEnum<'ctx>,
        shape: usize,
        entry: usize,
    ) -> Result<PointerValue<'ctx>> {
        let table_type = self.dynamics[shape].table;
        let table = self.extract(value, 1)?.into_pointer_value();
        let slot = self
            .builder
            .build_struct_gep(table_type, table, entry as u32 + 1, "")?;
        Ok(self
            .builder
            .build_load(self.pointer_type(), slot, "")?
            .into_pointer_value())
    }

    /// `value.field` on a shape value, when the shape has that field.
    pub(super) fn dynamic_field(
        &mut self,
        value: &Value<'ctx>,
        shape: usize,
        field: &str,
    ) -> Result<Option<Value<'ctx>>> {
        let Some(index) = self.dynamics[shape]
            .fields
            .iter()
            .position(|(name, _)| name == field)
        else {
            return Ok(None);
        };
        let ty = self.dynamics[shape].fields[index].1.clone();
        let getter = self.table_entry(value.value, shape, index)?;
        let function_type = self
            .llvm_type(&ty)
            .fn_type(&[self.pointer_type().into()], false);
        let object = self.extract(value.value, 0)?;
        let result = self
            .builder
            .build_indirect_call(function_type, getter, &[object.into()], "")?
            .try_as_basic_value()
            .basic()
            .expect("a value");
        Ok(Some(Value { value: result, ty }))
    }

    /// The parameter types of a method of a shape value.
    pub(super) fn dynamic_method(&self, shape: usize, method: &str) -> Option<Vec<CType>> {
        self.dynamics[shape]
            .methods
            .iter()
            .find(|(name, _, _)| name == method)
            .map(|(_, parameters, _)| parameters.clone())
    }

    /// Calls a method of a shape value; the receiver and arguments are
    /// owned and passed on.
    pub(super) fn call_dynamic_method(
        &mut self,
        receiver: Value<'ctx>,
        shape: usize,
        method: &str,
        arguments: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let fields = self.dynamics[shape].fields.len();
        let index = self.dynamics[shape]
            .methods
            .iter()
            .position(|(name, _, _)| name == method)
            .expect("the method exists");
        let (_, parameters, return_type) = self.dynamics[shape].methods[index].clone();
        let thunk = self.table_entry(receiver.value, shape, fields + index)?;
        let object = self.extract(receiver.value, 0)?;
        let mut values: Vec<BasicMetadataValueEnum<'ctx>> = vec![object.into()];
        for (argument, ty) in arguments.into_iter().zip(&parameters) {
            values.push(self.convert(argument, ty, span)?.into());
        }
        let mut llvm_parameters: Vec<BasicMetadataTypeEnum<'ctx>> =
            vec![self.pointer_type().into()];
        llvm_parameters.extend(parameters.iter().map(|ty| {
            let ty: BasicMetadataTypeEnum<'ctx> = self.llvm_type(ty).into();
            ty
        }));
        let function_type = self
            .llvm_type(&return_type)
            .fn_type(&llvm_parameters, false);
        let result = self
            .builder
            .build_indirect_call(function_type, thunk, &values, "")?
            .try_as_basic_value()
            .basic()
            .expect("a value");
        Ok(Value {
            value: result,
            ty: return_type,
        })
    }

    /// The number a shape value's table holds for its object's class.
    fn dynamic_key(
        &mut self,
        value: BasicValueEnum<'ctx>,
        shape: usize,
    ) -> Result<inkwell::values::IntValue<'ctx>> {
        let table_type = self.dynamics[shape].table;
        let table = self.extract(value, 1)?.into_pointer_value();
        let slot = self.builder.build_struct_gep(table_type, table, 0, "")?;
        Ok(self
            .builder
            .build_load(self.context.i64_type(), slot, "")?
            .into_int_value())
    }

    /// `==` on values typed by a shape (or a type parameter), as `Self`
    /// reads it: values of different classes are never equal, and values
    /// of one class compare with its `equals`. `None` when both are of one
    /// known class: the usual `equals` call does. Takes the operands as
    /// `equal` does.
    pub(super) fn equal_shapes(
        &mut self,
        left: &Value<'ctx>,
        right: &Value<'ctx>,
        left_owned: bool,
        right_owned: bool,
        span: Span,
    ) -> Result<Option<inkwell::values::IntValue<'ctx>>> {
        let shape = match (&left.ty, &right.ty) {
            (CType::Class(a), CType::Class(b)) => {
                if self.class_of(*a) == self.class_of(*b) {
                    return Ok(None);
                }
                self.done_with(left, left_owned)?;
                self.done_with(right, right_owned)?;
                return Ok(Some(self.context.bool_type().const_zero()));
            }
            (CType::Dynamic(shape), CType::Class(_) | CType::Dynamic(_))
            | (CType::Class(_), CType::Dynamic(shape)) => *shape,
            _ => return Ok(None),
        };
        if self.dynamic_method(shape, "equals").is_none() {
            return Ok(None);
        }
        let left_value = self.own(left.clone(), left_owned)?;
        let right_value = self.own(right.clone(), right_owned)?;
        let left_value = Value {
            value: self.convert(left_value, &CType::Dynamic(shape), span)?,
            ty: CType::Dynamic(shape),
        };
        let right_value = Value {
            value: self.convert(right_value, &CType::Dynamic(shape), span)?,
            ty: CType::Dynamic(shape),
        };
        let left_key = self.dynamic_key(left_value.value, shape)?;
        let right_key = self.dynamic_key(right_value.value, shape)?;
        let same = self
            .builder
            .build_int_compare(IntPredicate::EQ, left_key, right_key, "")?;
        let call_block = self.append_block("equal.same_class");
        let other_block = self.append_block("equal.other_class");
        let merge = self.append_block("equal.end");
        self.builder
            .build_conditional_branch(same, call_block, other_block)?;
        self.builder.position_at_end(call_block);
        let result = self.call_dynamic_method(
            left_value.clone(),
            shape,
            "equals",
            vec![right_value.clone()],
            span,
        )?;
        let call_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(other_block);
        self.release(left_value.value, &left_value.ty)?;
        self.release(right_value.value, &right_value.ty)?;
        let other_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.context.bool_type(), "")?;
        let no = self.context.bool_type().const_zero();
        phi.add_incoming(&[(&result.value, call_end), (&no, other_end)]);
        Ok(Some(phi.as_basic_value().into_int_value()))
    }

    /// Tests whether a shape value holds an object of this instance; the
    /// object itself, borrowed, typed by the instance.
    pub(super) fn dynamic_is_instance(
        &mut self,
        value: BasicValueEnum<'ctx>,
        shape: usize,
        instance: usize,
    ) -> Result<(inkwell::values::IntValue<'ctx>, Value<'ctx>)> {
        let table_type = self.dynamics[shape].table;
        let table = self.extract(value, 1)?.into_pointer_value();
        let slot = self.builder.build_struct_gep(table_type, table, 0, "")?;
        let held = self
            .builder
            .build_load(self.context.i64_type(), slot, "")?
            .into_int_value();
        let key = self.instance_key(instance);
        let test = self.builder.build_int_compare(
            IntPredicate::EQ,
            held,
            self.context.i64_type().const_int(key as u64, false),
            "",
        )?;
        let object = self.extract(value, 0)?;
        Ok((
            test,
            Value {
                value: object,
                ty: CType::Class(instance),
            },
        ))
    }

    /// The instance an object of `instance` counts as once converted to the
    /// shape `target`: the variant's instance for the shape's type
    /// arguments when its fields are laid out the same. A piece built
    /// before its type was known (`Html<Never>`, holding no message) then
    /// matches the patterns of the `Html<Msg>` it joins.
    fn converted_instance(&mut self, instance: usize, target: usize) -> usize {
        let class = self.instances[instance].class;
        let Some(wanted) = self.shape_value_instance(class, target) else {
            return instance;
        };
        if wanted == instance {
            return instance;
        }
        let have = self.instances[instance].fields.clone();
        let want = self.instances[wanted].fields.clone();
        let same = have.len() == want.len()
            && have
                .iter()
                .zip(&want)
                .all(|(a, b)| self.llvm_type(a) == self.llvm_type(b));
        if same { wanted } else { instance }
    }

    /// The id a shape's table holds for an object of `instance`, which
    /// patterns compare: the first instance of its class laid out the same.
    /// Instances of one variant that differ only in type arguments that
    /// change no field's layout (`Html<Never>` built before its message
    /// type was known, inside an `Html<Msg>`) then match the same patterns,
    /// however deep in the value they are.
    pub(super) fn instance_key(&mut self, instance: usize) -> usize {
        if let Some(key) = self.layout_keys.get(&instance) {
            return *key;
        }
        let class = self.instances[instance].class;
        let fields = self.instances[instance].fields.clone();
        let layout: Vec<String> = fields
            .iter()
            .map(|field| self.llvm_type(field).print_to_string().to_string())
            .collect();
        let key = *self
            .first_of_layout
            .entry((class, layout))
            .or_insert(instance);
        self.layout_keys.insert(instance, key);
        key
    }

    /// `ptr convert(ptr table)`: the table of the same object for another
    /// shape. Its body is written by [`Self::finish_dynamic_conversions`].
    fn dynamic_conversion(&mut self, source: usize, target: usize) -> FunctionValue<'ctx> {
        if let Some(function) = self.dynamic_conversions.get(&(source, target)) {
            return *function;
        }
        let pointer = self.pointer_type();
        let function_type = pointer.fn_type(&[pointer.into()], false);
        let name = self.fresh("convert.shape");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.dynamic_conversions.insert((source, target), function);
        function
    }

    /// Compiles every pending function, making the tables conversions
    /// between shapes need, until nothing new appears; then writes the
    /// conversion functions.
    pub(super) fn finish_functions(&mut self) -> Result<()> {
        loop {
            while let Some(key) = self.pending.pop() {
                self.lower_function_body(&key)?;
            }
            let mut missing = Vec::new();
            let pairs: Vec<(usize, usize)> = self
                .dynamic_conversions
                .keys()
                .flat_map(|(source, target)| {
                    self.vtables
                        .keys()
                        .filter(move |(_, shape)| shape == source)
                        .map(move |(instance, _)| (*instance, *target))
                })
                .collect();
            for (instance, target) in pairs {
                let instance = self.converted_instance(instance, target);
                if !self.vtables.contains_key(&(instance, target)) {
                    missing.push((instance, target));
                }
            }
            if missing.is_empty()
                && self.pending.is_empty()
                && !self.plan_dynamics()?
                && !self.plan_debug_shapes()?
            {
                break;
            }
            for (instance, target) in missing {
                self.vtable(instance, target, Span::default())?;
            }
        }
        self.finish_work_plans();
        self.finish_debug_shapes()?;
        let conversions: Vec<((usize, usize), FunctionValue<'ctx>)> = self
            .dynamic_conversions
            .iter()
            .map(|(key, function)| (*key, *function))
            .collect();
        for ((source, target), function) in conversions {
            let entry = self.context.append_basic_block(function, "entry");
            let unknown = self.context.append_basic_block(function, "unknown");
            self.builder.position_at_end(entry);
            let table = function
                .get_nth_param(0)
                .expect("table")
                .into_pointer_value();
            let source_table = self.dynamics[source].table;
            let slot = self.builder.build_struct_gep(source_table, table, 0, "")?;
            let instance = self
                .builder
                .build_load(self.context.i64_type(), slot, "")?
                .into_int_value();
            let mut cases = Vec::new();
            let instances: Vec<usize> = self
                .vtables
                .keys()
                .filter(|(_, shape)| *shape == source)
                .map(|(instance, _)| *instance)
                .collect();
            let mut seen = crate::stable::HashSet::default();
            for held in instances {
                let key = self.instance_key(held);
                if !seen.insert(key) {
                    continue;
                }
                let block = self.context.append_basic_block(function, "case");
                self.builder.position_at_end(block);
                let as_instance = self.converted_instance(held, target);
                let converted = self.vtables[&(as_instance, target)].as_pointer_value();
                self.builder.build_return(Some(&converted))?;
                cases.push((self.context.i64_type().const_int(key as u64, false), block));
            }
            self.builder.position_at_end(unknown);
            self.builder.build_unreachable()?;
            self.builder.position_at_end(entry);
            self.builder.build_switch(instance, unknown, &cases)?;
        }
        Ok(())
    }
}
