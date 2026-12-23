//! Calls of C functions declared in `foreign` blocks: the body of each such
//! function. The call goes to the C function written for it by
//! `src/foreign.rs`, which takes and gives values as Destrier keeps them;
//! this side only picks the parts of objects it needs (a `Pointer`'s
//! address, a handle's object) and makes the result's value.

use inkwell::IntPredicate;
use inkwell::module::Linkage;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, PointerValue};

use super::types::CType;
use super::{CodegenError, Generator, Result, Value};
use crate::foreign::{Passed, argument_passing, result_passing, shim_name};
use crate::source::Span;
use crate::syntax::{ForeignCall, ForeignType, ForeignTypeExpression};

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn lower_foreign(&mut self, call: &ForeignCall, span: Span) -> Result<Value<'ctx>> {
        let result_type = match self.checked.expression_types.get(&span).cloned() {
            Some(ty) => self.concretize(&ty),
            None => None,
        };
        let Some(result_type) = result_type else {
            return Err(CodegenError::new(
                "code generation cannot tell the type of this foreign function's result",
                span,
            ));
        };
        let mut owned = Vec::new();
        let mut arguments: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
        for (index, (argument, ty)) in call.arguments.iter().zip(&call.parameters).enumerate() {
            let value = self.lower(argument)?;
            if let Some(structure) = &ty.structure {
                // Each field, as its C type takes it.
                let CType::Class(instance) = value.ty.clone() else {
                    return Err(foreign_type_error(span));
                };
                let layout = self.instances[instance].llvm;
                let field_types = self.instances[instance].fields.clone();
                for (field, ((_, field_ty), field_type)) in
                    structure.fields.iter().zip(field_types).enumerate()
                {
                    let loaded = self.load_field(
                        layout,
                        value.value.into_pointer_value(),
                        2 + field as u32,
                    )?;
                    let field_value = Value {
                        value: loaded,
                        ty: field_type,
                    };
                    arguments.push(self.foreign_argument(&field_value, field_ty.ty)?.into());
                }
            } else if let Some(callback) = &ty.callback {
                // The function value, and the function C's calls go through.
                let CType::Function(function_type) = value.ty.clone() else {
                    return Err(foreign_type_error(span));
                };
                let invoker = self.invoker(call, index, callback, &function_type, span)?;
                arguments.push(value.value.into());
                arguments.push(invoker.as_global_value().as_pointer_value().into());
            } else if ty.element.is_some() {
                // The list's object: the C side copies it.
                arguments.push(value.value.into());
            } else {
                arguments.push(self.foreign_argument(&value, ty.ty)?.into());
            }
            owned.push(value);
        }
        // Where a struct result's fields go, one 8-byte slot each.
        let fields_slot = match call.result.as_ref().and_then(|ty| ty.structure.clone()) {
            Some(structure) if !call.closes => {
                let slots = self
                    .context
                    .i64_type()
                    .array_type(structure.fields.len() as u32);
                let slot = self.builder.build_alloca(slots, "fields")?;
                arguments.push(slot.into());
                Some((slot, structure))
            }
            _ => None,
        };
        // Where the C side puts a failure's message and `errno`.
        let slots = if call.closes {
            None
        } else {
            let message = self.entry_alloca(&CType::String)?;
            self.builder.build_store(message, self.null())?;
            let code = self.entry_alloca(&CType::Int)?;
            self.builder
                .build_store(code, self.context.i64_type().const_zero())?;
            arguments.push(message.into());
            arguments.push(code.into());
            Some((message, code))
        };
        if !call.closes {
            self.call_runtime(super::LIMIT_CHECK, &[])?;
        }
        let function = self.shim(call);
        let returned = self
            .builder
            .build_call(function, &arguments, "")?
            .try_as_basic_value()
            .basic();
        for value in owned {
            self.release(value.value, &value.ty)?;
        }
        let Some((message_slot, code_slot)) = slots else {
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Unit,
            });
        };
        let CType::Fallible(success_type, error_type) = &result_type else {
            return Err(foreign_type_error(span));
        };
        let (success_type, error_type) =
            (success_type.as_ref().clone(), error_type.as_ref().clone());
        let CType::Class(error_instance) = error_type else {
            return Err(foreign_type_error(span));
        };
        let message = self
            .builder
            .build_load(self.pointer_type(), message_slot, "")?
            .into_pointer_value();
        let failed = self.builder.build_is_not_null(message, "")?;
        let good = self.append_block("foreign.success");
        let bad = self.append_block("foreign.failure");
        let merge = self.append_block("foreign.end");
        self.builder.build_conditional_branch(failed, bad, good)?;

        self.builder.position_at_end(good);
        let success = match (&call.result, returned, &fields_slot) {
            (Some(_), _, Some((slot, structure))) => {
                self.foreign_struct(*slot, structure, &success_type, span)?
            }
            (Some(ty), Some(returned), _) => {
                self.foreign_result(returned, ty, &success_type, span)?
            }
            _ => self.unit_value(),
        };
        let good_value = self.success(success, &result_type)?;
        let good_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;

        self.builder.position_at_end(bad);
        let code = self
            .builder
            .build_load(self.context.i64_type(), code_slot, "")?
            .into_int_value();
        let code = self.int_from_count(code)?;
        let function_name = self.string_literal(&call.symbol);
        let error = self.build_object(
            error_instance,
            vec![
                Value {
                    value: function_name.into(),
                    ty: CType::String,
                },
                Value {
                    value: message.into(),
                    ty: CType::String,
                },
                Value {
                    value: code.into(),
                    ty: CType::Int,
                },
            ],
            span,
        )?;
        let bad_value = self.failure(error.value, &result_type)?;
        let bad_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;

        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&result_type), "")?;
        phi.add_incoming(&[(&good_value, good_end), (&bad_value, bad_end)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty: result_type,
        })
    }

    /// The success value for what the C side gave: `success_type` is the
    /// Destrier type of the C type `ty`.
    fn foreign_result(
        &mut self,
        returned: BasicValueEnum<'ctx>,
        ty: &ForeignTypeExpression,
        success_type: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        Ok(match ty.ty {
            ForeignType::Bool => self
                .builder
                .build_int_compare(
                    IntPredicate::NE,
                    returned.into_int_value(),
                    self.context.i64_type().const_zero(),
                    "",
                )?
                .into(),
            ForeignType::String if ty.optional => {
                self.optional_pointer(returned.into_pointer_value(), success_type)?
            }
            ForeignType::Pointer | ForeignType::Handle => {
                self.foreign_object(returned, ty.ty, ty.optional, success_type, span)?
                    .value
            }
            _ => returned,
        })
    }

    /// The struct whose fields the C side wrote into `slot`.
    fn foreign_struct(
        &mut self,
        slot: PointerValue<'ctx>,
        structure: &crate::syntax::ForeignStruct,
        success_type: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        let CType::Class(instance) = success_type.clone() else {
            return Err(foreign_type_error(span));
        };
        let field_types = self.instances[instance].fields.clone();
        let i64_type = self.context.i64_type();
        let mut fields = Vec::new();
        for (index, ((_, field_ty), field_type)) in
            structure.fields.iter().zip(field_types).enumerate()
        {
            let pointer = unsafe {
                self.builder.build_in_bounds_gep(
                    i64_type,
                    slot,
                    &[i64_type.const_int(index as u64, false)],
                    "",
                )?
            };
            let stored: BasicTypeEnum<'ctx> = match crate::foreign::passed(field_ty.ty) {
                Passed::Double => self.context.f64_type().into(),
                _ => i64_type.into(),
            };
            let loaded = self.builder.build_load(stored, pointer, "")?;
            let value = self.foreign_result(loaded, field_ty, &field_type, span)?;
            fields.push(Value {
                value,
                ty: field_type,
            });
        }
        Ok(self.build_object(instance, fields, span)?.value)
    }

    /// The function a callback's C function calls (`src/foreign.rs`,
    /// `write_trampoline`): it takes the closure and the arguments as
    /// passed, calls the closure with them as Destrier values, and gives
    /// its result as passed.
    fn invoker(
        &mut self,
        call: &ForeignCall,
        index: usize,
        callback: &crate::syntax::ForeignCallback,
        function_type: &std::rc::Rc<super::types::FunctionType>,
        span: Span,
    ) -> Result<inkwell::values::FunctionValue<'ctx>> {
        let name = format!("{}_invoker{index}", shim_name(call));
        if let Some(function) = self.module.get_function(&name) {
            return Ok(function);
        }
        let kind = |this: &Self, passed: Passed| -> BasicTypeEnum<'ctx> {
            match passed {
                Passed::Word => this.context.i64_type().into(),
                Passed::Double => this.context.f64_type().into(),
                Passed::Object => this.pointer_type().into(),
            }
        };
        let mut parameters: Vec<BasicMetadataTypeEnum<'ctx>> = vec![self.pointer_type().into()];
        for (_, ty) in &callback.parameters {
            parameters.push(kind(self, crate::foreign::passed(ty.ty)).into());
        }
        let invoker_type = match &callback.result {
            Some(ty) => kind(self, crate::foreign::passed(ty.ty)).fn_type(&parameters, false),
            None => self.context.void_type().fn_type(&parameters, false),
        };
        let invoker = self
            .module
            .add_function(&name, invoker_type, Some(Linkage::Private));
        let function_type = function_type.clone();
        let callback = callback.clone();
        self.with_function(
            invoker,
            super::Returns::Known(CType::Unit),
            |this| -> Result<()> {
                let closure = invoker
                    .get_nth_param(0)
                    .expect("closure")
                    .into_pointer_value();
                let mut arguments = Vec::new();
                for (number, ((_, ty), parameter_type)) in callback
                    .parameters
                    .iter()
                    .zip(&function_type.parameters)
                    .enumerate()
                {
                    let passed = invoker.get_nth_param(number as u32 + 1).expect("argument");
                    arguments.push(this.foreign_result(passed, ty, parameter_type, span)?);
                }
                let result = this.call_closure(closure, &function_type, &arguments)?;
                match &callback.result {
                    Some(ty) => {
                        let value = Value {
                            value: result,
                            ty: function_type.return_type.clone(),
                        };
                        let given = this.foreign_argument(&value, ty.ty)?;
                        // An integer or an address is given as an `Int`'s
                        // word, which the C side reads after this returns
                        // and then releases: a big number must outlive the
                        // value it came from.
                        let word = !matches!(
                            ty.ty,
                            ForeignType::Bool | ForeignType::Float | ForeignType::Float32
                        );
                        if word && value.ty == CType::Int {
                            // The result itself: it moves to the C side.
                        } else {
                            if word {
                                this.count_int(given.into_int_value(), false)?;
                            }
                            this.release(value.value, &value.ty)?;
                        }
                        this.builder.build_return(Some(&given))?;
                    }
                    None => {
                        this.release(result, &function_type.return_type)?;
                        this.builder.build_return(None)?;
                    }
                }
                Ok(())
            },
        )?;
        Ok(invoker)
    }

    /// The C function written for `call`, declared in the module.
    fn shim(&mut self, call: &ForeignCall) -> inkwell::values::FunctionValue<'ctx> {
        let name = shim_name(call);
        if let Some(function) = self.module.get_function(&name) {
            return function;
        }
        let kind = |passed: Passed| -> BasicTypeEnum<'ctx> {
            match passed {
                Passed::Word => self.context.i64_type().into(),
                Passed::Double => self.context.f64_type().into(),
                Passed::Object => self.pointer_type().into(),
            }
        };
        let mut parameters: Vec<BasicMetadataTypeEnum<'ctx>> = call
            .parameters
            .iter()
            .flat_map(argument_passing)
            .map(|passed| kind(passed).into())
            .collect();
        if call
            .result
            .as_ref()
            .is_some_and(|ty| ty.structure.is_some())
            && !call.closes
        {
            // Where the struct's fields go.
            parameters.push(self.pointer_type().into());
        }
        if !call.closes {
            // Where to put a failure's message and `errno`.
            parameters.push(self.pointer_type().into());
            parameters.push(self.pointer_type().into());
        }
        let function_type = match call.result.as_ref().and_then(result_passing) {
            Some(passed) => kind(passed).fn_type(&parameters, false),
            None => self.context.void_type().fn_type(&parameters, false),
        };
        self.module
            .add_function(&name, function_type, Some(Linkage::External))
    }

    /// What the C function written for a call takes for `value`, of the
    /// Destrier type of a C `ty` (borrowed).
    fn foreign_argument(
        &mut self,
        value: &Value<'ctx>,
        ty: ForeignType,
    ) -> Result<BasicValueEnum<'ctx>> {
        let (present, inner, inner_type) = match &value.ty {
            CType::Optional(inner) => (
                Some(self.extract(value.value, 0)?.into_int_value()),
                self.extract(value.value, 1)?,
                inner.as_ref().clone(),
            ),
            other => (None, value.value, other.clone()),
        };
        Ok(match ty {
            ForeignType::Bool => self
                .builder
                .build_int_z_extend(inner.into_int_value(), self.context.i64_type(), "")?
                .into(),
            // A String's object as it is; none is a null pointer (an absent
            // optional holds zero).
            ForeignType::String => inner,
            ForeignType::Pointer | ForeignType::Handle => {
                let CType::Class(instance) = inner_type else {
                    return Ok(inner);
                };
                let layout = self.instances[instance].llvm;
                let object = inner.into_pointer_value();
                let Some(present) = present else {
                    return self.load_field(layout, object, 2);
                };
                // Read the field only when the value is there.
                let read = self.append_block("foreign.present");
                let absent = self.append_block("foreign.absent");
                let merge = self.append_block("foreign.argument");
                self.builder
                    .build_conditional_branch(present, read, absent)?;
                self.builder.position_at_end(read);
                let field = self.load_field(layout, object, 2)?;
                let read_end = self.current_block();
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(absent);
                // No address is 0 (the word of a small 0); no handle is null.
                let nothing: BasicValueEnum<'ctx> = if ty == ForeignType::Pointer {
                    self.small_int(0).into()
                } else {
                    self.null().into()
                };
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(merge);
                let phi = self.builder.build_phi(field.get_type(), "")?;
                phi.add_incoming(&[(&field, read_end), (&nothing, absent)]);
                phi.as_basic_value()
            }
            _ => inner,
        })
    }

    /// `T?` for an object pointer that is null for none.
    fn optional_pointer(
        &mut self,
        pointer: PointerValue<'ctx>,
        ty: &CType,
    ) -> Result<BasicValueEnum<'ctx>> {
        let present = self.builder.build_is_not_null(pointer, "")?;
        self.build_struct(ty, &[present.into(), pointer.into()])
    }

    /// A `Pointer` or a handle's object made around what the C function gave:
    /// the address (an `Int`, 0 for null) or the handle's runtime object
    /// (null for null).
    fn foreign_object(
        &mut self,
        returned: BasicValueEnum<'ctx>,
        ty: ForeignType,
        optional: bool,
        result_type: &CType,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let instance = match result_type {
            CType::Class(instance) => *instance,
            CType::Optional(inner) => match inner.as_ref() {
                CType::Class(instance) => *instance,
                _ => return Err(foreign_type_error(span)),
            },
            _ => return Err(foreign_type_error(span)),
        };
        let field = Value {
            value: returned,
            ty: if ty == ForeignType::Pointer {
                CType::Int
            } else {
                CType::String
            },
        };
        if !optional {
            return self.build_object(instance, vec![field], span);
        }
        let present = if ty == ForeignType::Pointer {
            self.builder.build_int_compare(
                IntPredicate::NE,
                returned.into_int_value(),
                self.small_int(0),
                "",
            )?
        } else {
            self.builder
                .build_is_not_null(returned.into_pointer_value(), "")?
        };
        let make = self.append_block("foreign.object");
        let absent = self.append_block("foreign.none");
        let merge = self.append_block("foreign.result");
        self.builder
            .build_conditional_branch(present, make, absent)?;
        self.builder.position_at_end(make);
        let object = self.build_object(instance, vec![field], span)?;
        let made = self.some(object.value, result_type)?;
        let make_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(absent);
        let none = self.none_of(result_type);
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(result_type), "")?;
        phi.add_incoming(&[(&made, make_end), (&none, absent)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty: result_type.clone(),
        })
    }
}

fn foreign_type_error(span: Span) -> CodegenError {
    CodegenError::new(
        "code generation expected a class for this foreign function's result",
        span,
    )
}
