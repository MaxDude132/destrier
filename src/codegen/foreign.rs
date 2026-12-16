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
use crate::foreign::{Passed, passed, shim_name};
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
        for (argument, ty) in call.arguments.iter().zip(&call.parameters) {
            let value = self.lower(argument)?;
            arguments.push(self.foreign_argument(&value, ty.ty)?.into());
            owned.push(value);
        }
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
        let (success_type, error_type) = (success_type.as_ref().clone(), error_type.as_ref().clone());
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
        let success = match (&call.result, returned) {
            (Some(ty), Some(returned)) => {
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
            .map(|ty| kind(passed(ty.ty)).into())
            .collect();
        if !call.closes {
            // Where to put a failure's message and `errno`.
            parameters.push(self.pointer_type().into());
            parameters.push(self.pointer_type().into());
        }
        let function_type = match &call.result {
            Some(ty) => kind(passed(ty.ty)).fn_type(&parameters, false),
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
