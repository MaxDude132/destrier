//! Plans for reading JSON text straight into a program's own values
//! (`json_decode`, spec item 185): a constant the runtime walks
//! (`JsonPlan` in runtime/runtime.c) saying, for each type, how its value
//! is laid out: the size of a class's object and the place of each field,
//! the type information of a list's items, where an optional's value sits.
//! The runtime then builds the value in one pass over the text, without
//! the `Json` value the generated readers go through.
//!
//! A type the runtime cannot build directly has no plan (a null pointer):
//! `json_decode` then gives nothing and the generated reader runs.

use super::types::CType;
use super::{Generator, Result};
use inkwell::module::Linkage;
use inkwell::types::{BasicType, StructType};
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};

// The kinds of `JsonPlan.kind` in the runtime.
const PLAN_INT: u64 = 1;
const PLAN_FLOAT: u64 = 2;
const PLAN_BOOL: u64 = 3;
const PLAN_STRING: u64 = 4;
const PLAN_LIST: u64 = 5;
const PLAN_OPTIONAL: u64 = 6;
const PLAN_CLASS: u64 = 7;

/// At most this many fields in a class the runtime builds (one bit each).
const PLAN_FIELDS: usize = 64;

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// The plan for reading a `ty`, or a null pointer when there is none.
    pub(super) fn json_plan(&mut self, ty: &CType) -> Result<PointerValue<'ctx>> {
        Ok(match self.json_plan_of(ty)? {
            Some(global) => global,
            None => self.null(),
        })
    }

    /// `{ i64 kind, i64 size, ptr info, ptr inner, i64 offset, ptr drop,
    /// i64 count, ptr fields, i64 spare }`
    fn json_plan_type(&self) -> StructType<'ctx> {
        let i64_type = self.context.i64_type();
        let pointer = self.pointer_type();
        self.context.struct_type(
            &[
                i64_type.into(),
                i64_type.into(),
                pointer.into(),
                pointer.into(),
                i64_type.into(),
                pointer.into(),
                i64_type.into(),
                pointer.into(),
                i64_type.into(),
            ],
            false,
        )
    }

    /// `{ ptr name, i64 length, i64 offset, ptr plan, i64 missing }`
    fn json_plan_field_type(&self) -> StructType<'ctx> {
        let i64_type = self.context.i64_type();
        let pointer = self.pointer_type();
        self.context.struct_type(
            &[
                pointer.into(),
                i64_type.into(),
                i64_type.into(),
                pointer.into(),
                i64_type.into(),
            ],
            false,
        )
    }

    /// The offset of a struct's field, as a constant.
    pub(super) fn json_offset(&self, layout: StructType<'ctx>, index: u32) -> IntValue<'ctx> {
        let i32_type = self.context.i32_type();
        let indices = [
            i32_type.const_zero(),
            i32_type.const_int(index as u64, false),
        ];
        // SAFETY: a constant expression on the null pointer, never loaded:
        // `offsetof`.
        let at = unsafe { self.null().const_gep(layout, &indices) };
        at.const_to_int(self.context.i64_type())
    }

    fn json_plan_of(&mut self, ty: &CType) -> Result<Option<PointerValue<'ctx>>> {
        if let Some(known) = self.json_plans.get(ty) {
            return Ok(known.map(|global| global.as_pointer_value()));
        }
        let i64_type = self.context.i64_type();
        let plan_type = self.json_plan_type();
        let kind = match ty {
            CType::Int => PLAN_INT,
            CType::Float => PLAN_FLOAT,
            CType::Bool => PLAN_BOOL,
            CType::String => PLAN_STRING,
            CType::List(_) => PLAN_LIST,
            CType::Optional(_) => PLAN_OPTIONAL,
            CType::Class(instance) if self.json_plan_class(*instance) => PLAN_CLASS,
            _ => {
                self.json_plans.insert(ty.clone(), None);
                return Ok(None);
            }
        };
        // Made first and filled after, so that a class holding itself
        // (`children: List<Node>`) points back to its own plan.
        let name = self.fresh("json_plan");
        let global = self.module.add_global(plan_type, None, &name);
        global.set_linkage(Linkage::Private);
        global.set_constant(true);
        self.json_plans.insert(ty.clone(), Some(global));
        let llvm = self.llvm_type(ty);
        let size = llvm.size_of().expect("sized type");
        let info = self.type_info(ty)?;
        let zero = i64_type.const_zero();
        let mut inner = self.null();
        let mut offset = zero;
        let mut drop = self.null();
        let mut count = zero;
        let mut fields = self.null();
        let mut size = size;
        let mut usable = true;
        match ty {
            CType::List(item) => match self.json_plan_of(item)? {
                Some(plan) if self.json_slot_fits(item) => inner = plan,
                _ => usable = false,
            },
            CType::Optional(item) => match self.json_plan_of(item)? {
                Some(plan) if self.json_slot_fits(ty) => {
                    inner = plan;
                    offset = self.json_offset(llvm.into_struct_type(), 1);
                }
                _ => usable = false,
            },
            CType::Class(instance) => {
                let instance = *instance;
                let layout = self.instances[instance].llvm;
                size = layout.size_of().expect("sized struct");
                if let Some(function) = self.instances[instance].drop {
                    drop = function.as_global_value().as_pointer_value();
                }
                let field_types = self.instances[instance].fields.clone();
                let class = self.class_of(instance);
                let declared = self.checked.types.classes[class].fields.clone();
                let required = self.checked.types.classes[class]
                    .defaults
                    .as_ref()
                    .map_or(declared.len(), |defaults| defaults.required);
                let field_type = self.json_plan_field_type();
                let mut entries = Vec::new();
                for (index, ((field, _), field_ty)) in declared.iter().zip(&field_types).enumerate()
                {
                    let Some(plan) = self.json_plan_of(field_ty)? else {
                        usable = false;
                        break;
                    };
                    if !self.json_slot_fits(field_ty) {
                        usable = false;
                        break;
                    }
                    let text = self.json_name(field);
                    // A field left out of the text: `none` when the field
                    // is optional and has no default (the generated reader
                    // reads `null` for it), otherwise the runtime gives up.
                    let missing = index < required && matches!(field_ty, CType::Optional(_));
                    let entry = field_type.const_named_struct(&[
                        text.into(),
                        i64_type.const_int(field.len() as u64, false).into(),
                        self.json_offset(layout, index as u32 + 2).into(),
                        plan.into(),
                        i64_type.const_int(missing as u64, false).into(),
                    ]);
                    entries.push(entry);
                }
                if usable {
                    count = i64_type.const_int(entries.len() as u64, false);
                    let array = field_type.const_array(&entries);
                    let name = self.fresh("json_fields");
                    let table = self.module.add_global(array.get_type(), None, &name);
                    table.set_initializer(&array);
                    table.set_constant(true);
                    table.set_linkage(Linkage::Private);
                    fields = table.as_pointer_value();
                }
            }
            _ => {}
        }
        if !usable {
            // Kept, never used: a constant nothing points to.
            global.set_initializer(&plan_type.const_zero());
            self.json_plans.insert(ty.clone(), None);
            return Ok(None);
        }
        let value: [BasicValueEnum<'ctx>; 9] = [
            i64_type.const_int(kind, false).into(),
            size.into(),
            info.into(),
            inner.into(),
            offset.into(),
            drop.into(),
            count.into(),
            fields.into(),
            zero.into(),
        ];
        global.set_initializer(&plan_type.const_named_struct(&value));
        Ok(Some(global.as_pointer_value()))
    }

    /// Whether the runtime can build a class directly: a plain class of
    /// the program, with no hidden field, few enough fields, and not one
    /// the generated reader reads in its own way.
    fn json_plan_class(&self, instance: usize) -> bool {
        let class = self.class_of(instance);
        let info = &self.checked.types.classes[class];
        let template = info
            .instance_of
            .as_ref()
            .map(|(template, _)| self.checked.types.classes[*template].name.as_str());
        let name = template.unwrap_or(info.name.as_str());
        !matches!(
            name,
            crate::checker::TRANSLATED_CLASS
                | "time.Date"
                | "time.Time"
                | "time.DateTime"
                | "time.Instant"
                | "uuid.Uuid"
                | "decimal.Decimal"
        ) && info.fields.len() <= PLAN_FIELDS
            && info.fields.len() == self.instances[instance].fields.len()
            && info.fields.iter().all(|(field, _)| !field.contains('#'))
    }

    /// Whether a value fits the runtime's slot for one value: a word or
    /// a pointer, or an optional of one (`{ i1, word }`).
    fn json_slot_fits(&self, ty: &CType) -> bool {
        match ty {
            CType::Int
            | CType::Float
            | CType::Bool
            | CType::String
            | CType::List(_)
            | CType::Class(_) => true,
            CType::Optional(inner) => {
                !matches!(**inner, CType::Optional(_)) && self.json_slot_fits(inner)
            }
            _ => false,
        }
    }

    /// A field's name as a constant string (not ended by a zero byte).
    fn json_name(&mut self, text: &str) -> PointerValue<'ctx> {
        let bytes = self.context.const_string(text.as_bytes(), false);
        let name = self.fresh("json_name");
        let global = self.module.add_global(bytes.get_type(), None, &name);
        global.set_initializer(&bytes);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global.as_pointer_value()
    }
}
