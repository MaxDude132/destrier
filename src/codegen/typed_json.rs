//! `parse<T>` reading straight into `T` (spec-questions item 182).
//!
//! The readers json.rs generates take a `Json` value, which the runtime's
//! parser builds first (`destrier_json_build`): every number, text, array
//! and object of the text becomes a `Json` value, each object field a
//! `Pair`, and the reader then looks each field up by name and frees the
//! whole tree. For the types whose JSON form is plain (whole numbers,
//! numbers, `true`/`false`, text, lists, optional values and classes made of
//! those), the generated `parse<T>` first calls `json_read_typed(text,
//! nothing)`, compiled here: the compiler describes the type to the runtime
//! (`JsonType` in runtime.c, constants made below) and gives a function per
//! class that builds an object from its fields' values, and the runtime's
//! parser fills those values as it reads the text, with no `Json` value in
//! between. Anything it cannot read that way (a missing field, `null` where a
//! value is needed, a number that is not whole for an `Int`, text that is not
//! JSON) gives `none`, and the generated code reads the text the old way,
//! which gives the same value or the same failure as before.

use super::types::CType;
use super::{Generator, Result, Returns, Span, Value};
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, PointerValue};

/// Kinds of `JsonType` (runtime.c).
const INT: u64 = 1;
const FLOAT: u64 = 2;
const BOOL: u64 = 3;
const TEXT: u64 = 4;
const LIST: u64 = 5;
const OPTIONAL: u64 = 6;
const CLASS: u64 = 7;

/// The most fields a class read this way may have (a bit each).
const MOST_FIELDS: usize = 64;

impl<'ctx> Generator<'ctx, '_> {
    /// `json_read_typed(text, nothing)`: `text` read as the type of
    /// `nothing` (a `T?`) when the runtime can read it straight into `T`,
    /// else `none`. Takes `text` (owned).
    pub(super) fn json_read_typed(
        &mut self,
        text: Value<'ctx>,
        like: Value<'ctx>,
    ) -> Result<Value<'ctx>> {
        let ty = like.ty.clone();
        self.discard(like)?;
        let CType::Optional(inner) = &ty else {
            self.release(text.value, &CType::String)?;
            return Ok(Value {
                value: self.none_of(&ty),
                ty,
            });
        };
        let inner = (**inner).clone();
        let Some(description) = self.json_type(&inner, 0)? else {
            self.release(text.value, &CType::String)?;
            return Ok(Value {
                value: self.none_of(&ty),
                ty,
            });
        };
        let slot = self.entry_alloca(&inner)?;
        let read = self
            .call_runtime_value(
                "destrier_json_read_typed",
                &[text.value, description.into(), slot.into()],
            )?
            .into_int_value();
        self.release(text.value, &CType::String)?;
        let value = self.builder.build_load(self.llvm_type(&inner), slot, "")?;
        let flag = self
            .builder
            .build_int_truncate(read, self.context.bool_type(), "")?;
        let optional_type = self.llvm_type(&ty).into_struct_type();
        let built = self
            .builder
            .build_insert_value(optional_type.get_undef(), flag, 0, "")?;
        let built = self.builder.build_insert_value(built, value, 1, "")?;
        Ok(Value {
            value: built.into_struct_value().into(),
            ty,
        })
    }

    /// The constant `JsonType` describing `ty`, or `None` when the runtime
    /// cannot read it straight (an enum, a map, a set, `Json`, a class read
    /// from text, one with more than 64 fields...).
    fn json_type(&mut self, ty: &CType, depth: usize) -> Result<Option<PointerValue<'ctx>>> {
        if let Some(found) = self.json_types.get(ty) {
            return Ok(*found);
        }
        // Classes that hold themselves are left to the old reader.
        if depth > 32 {
            return Ok(None);
        }
        let i64_type = self.context.i64_type();
        let pointer = self.pointer_type();
        let null = self.null();
        let zero = i64_type.const_zero();
        let info = self.type_info(ty)?;
        let mut inner = null;
        let mut value_offset = zero;
        let mut field_count = zero;
        let mut names = null;
        let mut fields = null;
        let mut offsets = null;
        let mut defaults = zero;
        let mut make = null;
        let kind = match ty {
            CType::Int => INT,
            CType::Float => FLOAT,
            CType::Bool => BOOL,
            CType::String => TEXT,
            CType::List(element) => {
                let Some(element) = self.json_type(element, depth + 1)? else {
                    return self.not_typed(ty);
                };
                inner = element;
                LIST
            }
            CType::Optional(value) => {
                let Some(described) = self.json_type(value, depth + 1)? else {
                    return self.not_typed(ty);
                };
                inner = described;
                let layout = self.llvm_type(ty).into_struct_type();
                value_offset = offset_of(layout, 1, i64_type);
                OPTIONAL
            }
            CType::Class(instance) => {
                let instance = *instance;
                let class = self.class_of(instance);
                let info = &self.checked.types.classes[class];
                let name = info.name.clone();
                if info.enumeration.is_some()
                    || info.instance_of.as_ref().is_some_and(|(template, _)| {
                        self.checked.types.classes[*template].name
                            == crate::checker::TRANSLATED_CLASS
                    })
                    || matches!(
                        name.as_str(),
                        "time.Date" | "time.Time" | "time.DateTime" | "time.Instant" | "uuid.Uuid"
                    )
                    || info.fields.iter().any(|(field, _)| field.contains('#'))
                    || info.fields.len() > MOST_FIELDS
                {
                    return self.not_typed(ty);
                }
                let has_defaults = info.defaults.is_some();
                let names_list: Vec<String> =
                    info.fields.iter().map(|(field, _)| field.clone()).collect();
                let field_types = self.instances[instance].fields.clone();
                if field_types.len() != names_list.len() {
                    return self.not_typed(ty);
                }
                // Mark it first: a class holding itself is then not typed.
                self.json_types.insert(ty.clone(), None);
                let mut described = Vec::new();
                for field in &field_types {
                    match self.json_type(field, depth + 1)? {
                        Some(found) => described.push(found),
                        None => return self.not_typed(ty),
                    }
                }
                let slots: Vec<inkwell::types::BasicTypeEnum<'ctx>> = field_types
                    .iter()
                    .map(|field| self.llvm_type(field))
                    .collect();
                let slots_type = self.context.struct_type(&slots, false);
                let offset_values: Vec<_> = (0..slots.len())
                    .map(|index| offset_of(slots_type, index as u32, i64_type))
                    .collect();
                offsets = self
                    .constant_array(i64_type.const_array(&offset_values).into(), "json.offsets");
                let name_values: Vec<PointerValue<'ctx>> = names_list
                    .iter()
                    .map(|field| self.string_literal(field))
                    .collect();
                names = self.constant_array(pointer.const_array(&name_values).into(), "json.names");
                fields = self.constant_array(pointer.const_array(&described).into(), "json.fields");
                field_count = i64_type.const_int(names_list.len() as u64, false);
                defaults = i64_type.const_int(u64::from(has_defaults), false);
                let size = slots_type.size_of().expect("sized");
                make = self
                    .class_maker(instance, slots_type, &field_types)?
                    .as_global_value()
                    .as_pointer_value();
                // The slots' size goes where an optional keeps its offset.
                value_offset = size;
                CLASS
            }
            _ => return self.not_typed(ty),
        };
        let value = self.context.const_struct(
            &[
                i64_type.const_int(kind, false).into(),
                info.into(),
                inner.into(),
                value_offset.into(),
                field_count.into(),
                names.into(),
                fields.into(),
                offsets.into(),
                defaults.into(),
                make.into(),
            ],
            false,
        );
        let name = self.fresh("json.type");
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        let pointer_value = global.as_pointer_value();
        self.json_types.insert(ty.clone(), Some(pointer_value));
        Ok(Some(pointer_value))
    }

    fn not_typed(&mut self, ty: &CType) -> Result<Option<PointerValue<'ctx>>> {
        self.json_types.insert(ty.clone(), None);
        Ok(None)
    }

    fn constant_array(&mut self, value: BasicValueEnum<'ctx>, prefix: &str) -> PointerValue<'ctx> {
        let name = self.fresh(prefix);
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global.as_pointer_value()
    }

    /// `void make(ptr slots, ptr out)`: the object of `instance` made of the
    /// field values in `slots` (laid out as `slots_type`, moved in), stored
    /// at `out`.
    fn class_maker(
        &mut self,
        instance: usize,
        slots_type: inkwell::types::StructType<'ctx>,
        field_types: &[CType],
    ) -> Result<inkwell::values::FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let signature = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh("json.make");
        let function = self
            .module
            .add_function(&name, signature, Some(Linkage::Private));
        let field_types = field_types.to_vec();
        let (result, _) = self.with_function(function, Returns::Known(CType::Unit), |this| {
            let slots = function
                .get_nth_param(0)
                .expect("slots")
                .into_pointer_value();
            let out = function.get_nth_param(1).expect("out").into_pointer_value();
            let mut values = Vec::new();
            for (index, ty) in field_types.iter().enumerate() {
                let slot = this
                    .builder
                    .build_struct_gep(slots_type, slots, index as u32, "")?;
                values.push(Value {
                    value: this.builder.build_load(this.llvm_type(ty), slot, "")?,
                    ty: ty.clone(),
                });
            }
            let object = this.build_object(instance, values, Span::default())?;
            this.builder.build_store(out, object.value)?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }
}

/// The byte offset of element `index` of `layout`, as a constant.
fn offset_of<'ctx>(
    layout: inkwell::types::StructType<'ctx>,
    index: u32,
    i64_type: inkwell::types::IntType<'ctx>,
) -> inkwell::values::IntValue<'ctx> {
    let null = layout
        .get_context()
        .ptr_type(inkwell::AddressSpace::default())
        .const_null();
    let zero = layout.get_context().i32_type().const_zero();
    let at = layout
        .get_context()
        .i32_type()
        .const_int(u64::from(index), false);
    unsafe { null.const_gep(layout, &[zero, at]) }.const_to_int(i64_type)
}
