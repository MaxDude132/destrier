//! Plans for passing a value from one copy of a page's program to another
//! (`work` in library/device.dst): a constant the runtime walks (`WorkPlan`
//! in runtime/runtime.c) saying, for each type, how its value is laid out,
//! so that the runtime writes it as bytes in a Web Worker and builds it
//! again in the page.
//!
//! Every type has a plan; a function's says that it cannot cross, and the
//! runtime then works the value out in the page itself. A value of a shape
//! or an enum is known by its table (dynamic.rs): the classes it may be are
//! known once every function is compiled ([`Generator::plan_dynamics`]).

use super::types::CType;
use super::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use inkwell::module::Linkage;
use inkwell::types::{BasicType, StructType};
use inkwell::values::{BasicValueEnum, GlobalValue, IntValue, PointerValue, StructValue};

// The kinds of `WorkPlan.kind` in the runtime.
const WORK_NOT: u64 = 0;
const WORK_PLAIN: u64 = 1;
const WORK_INT: u64 = 2;
const WORK_TEXT: u64 = 3;
const WORK_LIST: u64 = 4;
const WORK_MAP: u64 = 5;
const WORK_OPTIONAL: u64 = 6;
const WORK_FALLIBLE: u64 = 7;
const WORK_CLASS: u64 = 8;
const WORK_ANY: u64 = 9;

/// What a plan says, before it is written as a constant.
struct Plan<'ctx> {
    kind: u64,
    size: IntValue<'ctx>,
    first: PointerValue<'ctx>,
    second: PointerValue<'ctx>,
    first_info: PointerValue<'ctx>,
    second_info: PointerValue<'ctx>,
    function: PointerValue<'ctx>,
    offsets: [IntValue<'ctx>; 2],
    entries: Vec<StructValue<'ctx>>,
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// `{ i64 kind, i64 size, ptr first, ptr second, ptr first_info,
    /// ptr second_info, ptr function, i64 offset, i64 offset2, i64 count,
    /// ptr entries }`
    fn work_plan_type(&self) -> StructType<'ctx> {
        let word = self.context.i64_type().as_basic_type_enum();
        let pointer = self.pointer_type().as_basic_type_enum();
        self.context.struct_type(
            &[
                word, word, pointer, pointer, pointer, pointer, pointer, word, word, word, pointer,
            ],
            false,
        )
    }

    /// `{ i64 offset, ptr plan, ptr table }`
    fn work_entry(
        &self,
        offset: IntValue<'ctx>,
        plan: PointerValue<'ctx>,
        table: PointerValue<'ctx>,
    ) -> StructValue<'ctx> {
        let word = self.context.i64_type();
        let pointer = self.pointer_type();
        self.context
            .struct_type(&[word.into(), pointer.into(), pointer.into()], false)
            .const_named_struct(&[offset.into(), plan.into(), table.into()])
    }

    fn write_work_plan(&mut self, global: GlobalValue<'ctx>, plan: Plan<'ctx>) {
        let word = self.context.i64_type();
        let mut entries = self.null();
        let count = plan.entries.len() as u64;
        if let Some(first) = plan.entries.first() {
            let array = first.get_type().const_array(&plan.entries);
            let name = self.fresh("work_entries");
            let table = self.module.add_global(array.get_type(), None, &name);
            table.set_initializer(&array);
            table.set_constant(true);
            table.set_linkage(Linkage::Private);
            entries = table.as_pointer_value();
        }
        let values: [BasicValueEnum<'ctx>; 11] = [
            word.const_int(plan.kind, false).into(),
            plan.size.into(),
            plan.first.into(),
            plan.second.into(),
            plan.first_info.into(),
            plan.second_info.into(),
            plan.function.into(),
            plan.offsets[0].into(),
            plan.offsets[1].into(),
            word.const_int(count, false).into(),
            entries.into(),
        ];
        let value = self.work_plan_type().const_named_struct(&values);
        global.set_initializer(&value);
    }

    /// The plan of the values of a `ty`.
    pub(super) fn work_plan(&mut self, ty: &CType, span: Span) -> Result<PointerValue<'ctx>> {
        if let Some(known) = self.work_plans.get(ty) {
            return Ok(known.as_pointer_value());
        }
        // Made first and filled after, so that a class holding itself
        // (`children: List<Node>`) points back to its own plan.
        let name = self.fresh("work_plan");
        let plan_type = self.work_plan_type();
        let global = self.module.add_global(plan_type, None, &name);
        global.set_linkage(Linkage::Private);
        global.set_constant(true);
        self.work_plans.insert(ty.clone(), global);
        let llvm = self.llvm_type(ty);
        let zero = self.context.i64_type().const_zero();
        let null = self.null();
        let mut plan = Plan {
            kind: WORK_PLAIN,
            size: llvm.size_of().expect("sized type"),
            first: null,
            second: null,
            first_info: null,
            second_info: null,
            function: null,
            offsets: [zero; 2],
            entries: Vec::new(),
        };
        match ty {
            CType::Float | CType::Bool | CType::Unit | CType::None | CType::Never => {}
            CType::Int => plan.kind = WORK_INT,
            CType::String | CType::Bytes => plan.kind = WORK_TEXT,
            CType::Function(_) | CType::Generator(_) => plan.kind = WORK_NOT,
            CType::List(item) => {
                plan.kind = WORK_LIST;
                plan.first = self.work_plan(item, span)?;
                plan.first_info = self.type_info(item)?;
            }
            CType::Map(key, value) => {
                plan.kind = WORK_MAP;
                plan.first = self.work_plan(key, span)?;
                plan.second = self.work_plan(value, span)?;
                plan.first_info = self.type_info(key)?;
                plan.second_info = self.type_info(value)?;
                plan.function = self.key_compare_function(key, span)?.into_pointer_value();
            }
            CType::Set(item) => {
                plan.kind = WORK_MAP;
                plan.first = self.work_plan(item, span)?;
                plan.first_info = self.type_info(item)?;
                plan.function = self.key_compare_function(item, span)?.into_pointer_value();
            }
            CType::Optional(inner) => {
                plan.kind = WORK_OPTIONAL;
                plan.first = self.work_plan(inner, span)?;
                plan.offsets[0] = self.json_offset(llvm.into_struct_type(), 1);
            }
            CType::Fallible(success, error) => {
                plan.kind = WORK_FALLIBLE;
                // The flag says it failed: `first` is the error.
                plan.first = self.work_plan(error, span)?;
                plan.second = self.work_plan(success, span)?;
                let layout = llvm.into_struct_type();
                plan.offsets = [self.json_offset(layout, 2), self.json_offset(layout, 1)];
            }
            CType::Class(instance) => {
                plan.kind = WORK_CLASS;
                let layout = self.instances[*instance].llvm;
                // The object's size; `size` is that of what holds it, a pointer.
                plan.offsets[0] = layout.size_of().expect("sized struct");
                if let Some(function) = self.instances[*instance].drop {
                    plan.function = function.as_global_value().as_pointer_value();
                }
                for (index, field) in self.instances[*instance].fields.clone().iter().enumerate() {
                    let field_plan = self.work_plan(field, span)?;
                    let offset = self.json_offset(layout, index as u32 + 2);
                    plan.entries.push(self.work_entry(offset, field_plan, null));
                }
            }
            CType::Dynamic(shape) => {
                // Its size, and what it may be, once all is compiled.
                self.work_dynamics.push((*shape, global));
                return Ok(global.as_pointer_value());
            }
        }
        self.write_work_plan(global, plan);
        Ok(global.as_pointer_value())
    }

    /// A call of one of the functions of `work` that the compiler provides
    /// to library/device.dst.
    pub(super) fn work_call(
        &mut self,
        name: &str,
        values: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let item_of = |ty: &CType| match ty {
            CType::List(item) => Ok((**item).clone()),
            _ => Err(CodegenError::new(
                format!("internal error: `{name}` is told a type by a list"),
                span,
            )),
        };
        let last = values.last().expect("an argument").ty.clone();
        let result = match name {
            "work_apart" => {
                let plan = self.work_plan(&item_of(&last)?, span)?;
                Value {
                    value: self.call_runtime_value("destrier_work_apart", &[plan.into()])?,
                    ty: CType::Bool,
                }
            }
            "work_pack" => {
                let plan = self.work_plan(&last, span)?;
                let slot = self.entry_alloca(&last)?;
                self.builder.build_store(slot, values[0].value)?;
                Value {
                    value: self
                        .call_runtime_value("destrier_work_pack", &[slot.into(), plan.into()])?,
                    ty: CType::Bytes,
                }
            }
            "work_unpack" => {
                let item = item_of(&last)?;
                let plan = self.work_plan(&item, span)?;
                let info = self.type_info(&item)?;
                Value {
                    value: self.call_runtime_value(
                        "destrier_work_unpack",
                        &[values[0].value, plan.into(), info.into()],
                    )?,
                    ty: last,
                }
            }
            "work_take" => {
                let info = self.type_info(&item_of(&last)?)?;
                Value {
                    value: self.call_runtime_value(
                        "destrier_work_take",
                        &[values[0].value, info.into()],
                    )?,
                    ty: last,
                }
            }
            _ => {
                let mut arguments = vec![values[0].value];
                for function in &values[1..] {
                    let CType::Function(function_type) = function.ty.clone() else {
                        return Err(CodegenError::new(
                            "internal error: `work_give` takes functions",
                            span,
                        ));
                    };
                    let adapter = self.adapter(&function_type)?;
                    arguments.push(function.value);
                    arguments.push(adapter.as_global_value().as_pointer_value().into());
                }
                self.call_runtime("destrier_work_give", &arguments)?;
                Value {
                    value: self.unit_value(),
                    ty: CType::Unit,
                }
            }
        };
        for value in values {
            self.release(value.value, &value.ty)?;
        }
        Ok(result)
    }

    /// Makes the plans of the classes that values of a planned shape may be;
    /// whether there were new ones (which may need more functions).
    pub(super) fn plan_dynamics(&mut self) -> Result<bool> {
        let shapes: Vec<usize> = self.work_dynamics.iter().map(|(shape, _)| *shape).collect();
        let mut instances: Vec<usize> = self
            .vtables
            .keys()
            .filter(|(_, shape)| shapes.contains(shape))
            .map(|(instance, _)| *instance)
            .filter(|instance| !self.work_plans.contains_key(&CType::Class(*instance)))
            .collect();
        instances.sort_unstable();
        instances.dedup();
        for instance in &instances {
            self.work_plan(&CType::Class(*instance), Span::default())?;
        }
        Ok(!instances.is_empty())
    }

    /// Writes the plans of the planned shapes, once every table is made.
    pub(super) fn finish_work_plans(&mut self) {
        let zero = self.context.i64_type().const_zero();
        let null = self.null();
        for (shape, global) in std::mem::take(&mut self.work_dynamics) {
            let mut tables: Vec<(usize, PointerValue<'ctx>)> = self
                .vtables
                .iter()
                .filter(|((_, of), _)| *of == shape)
                .map(|((instance, _), table)| (*instance, table.as_pointer_value()))
                .collect();
            tables.sort_by_key(|(instance, _)| *instance);
            let entries = tables
                .into_iter()
                .map(|(instance, table)| {
                    let plan = self.work_plans[&CType::Class(instance)].as_pointer_value();
                    self.work_entry(zero, plan, table)
                })
                .collect();
            let size = self
                .llvm_type(&CType::Dynamic(shape))
                .size_of()
                .expect("sized type");
            let plan = Plan {
                kind: WORK_ANY,
                size,
                first: null,
                second: null,
                first_info: null,
                second_info: null,
                function: null,
                offsets: [zero; 2],
                entries,
            };
            self.write_work_plan(global, plan);
        }
    }
}
