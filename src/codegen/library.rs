//! Library methods of built-in types: `String`, `List`, `Int` and `Float`
//! (spec-questions item 64). Most of the work is done by the runtime; this
//! file passes the values over and builds the results.

use super::types::CType;
use super::{CodegenError, Generator, Result, Returns, Value};
use crate::source::Span;
use crate::syntax::*;
use inkwell::IntPredicate;
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, FunctionValue, IntValue, PointerValue};
use std::rc::Rc;

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// A library method on a built-in value (borrowed), or `None` when
    /// `name` is not one. Arguments are evaluated here.
    pub(super) fn library_method(
        &mut self,
        receiver: &Value<'ctx>,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let value = match (&receiver.ty, name) {
            (CType::String, _) => self.string_method(receiver, name, arguments, span)?,
            (CType::List(element), _) => {
                let element = (**element).clone();
                self.list_method(receiver, &element, name, arguments, span)?
            }
            (CType::Int, "absolute") => Some(Value {
                value: self.call_runtime_value("murmur_int_absolute", &[receiver.value])?,
                ty: CType::Int,
            }),
            (CType::Int, "minimum" | "maximum") => {
                let Some(values) = self.arguments_of(&["other"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let larger = self.flag(name == "maximum");
                let picked = self.call_runtime_value(
                    "murmur_int_pick",
                    &[receiver.value, values[0].value, larger],
                )?;
                self.discard(values[0].clone())?;
                Some(Value {
                    value: picked,
                    ty: CType::Int,
                })
            }
            (CType::Float, "absolute" | "square_root" | "floor" | "ceiling" | "round") => {
                let operation = match name {
                    "absolute" => 0,
                    "square_root" => 1,
                    "floor" => 2,
                    "ceiling" => 3,
                    _ => 4,
                };
                let operation = self.context.i64_type().const_int(operation, false);
                Some(Value {
                    value: self.call_runtime_value(
                        "murmur_float_math",
                        &[receiver.value, operation.into()],
                    )?,
                    ty: CType::Float,
                })
            }
            (CType::Float, "power" | "minimum" | "maximum") => {
                let parameter = if name == "power" { "exponent" } else { "other" };
                let Some(values) =
                    self.arguments_of(&[parameter], &[CType::Float], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let value = if name == "power" {
                    self.call_runtime_value(
                        "murmur_float_power",
                        &[receiver.value, values[0].value],
                    )?
                } else {
                    let larger = self.flag(name == "maximum");
                    self.call_runtime_value(
                        "murmur_float_pick",
                        &[receiver.value, values[0].value, larger],
                    )?
                };
                Some(Value {
                    value,
                    ty: CType::Float,
                })
            }
            _ => None,
        };
        Ok(value)
    }

    fn string_method(
        &mut self,
        receiver: &Value<'ctx>,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let string = receiver.value;
        let strings = CType::List(Rc::new(CType::String));
        let value = match name {
            "contains" | "starts_with" | "ends_with" | "index_of" => {
                let parameter = match name {
                    "starts_with" => "prefix",
                    "ends_with" => "suffix",
                    _ => "part",
                };
                let Some(values) =
                    self.arguments_of(&[parameter], &[CType::String], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let function = format!("murmur_string_{name}");
                let result = self.call_runtime_value(&function, &[string, values[0].value])?;
                self.discard(values[0].clone())?;
                if name == "index_of" {
                    self.optional_position(result.into_int_value())?
                } else {
                    Value {
                        value: result,
                        ty: CType::Bool,
                    }
                }
            }
            "split" => {
                let Some(values) =
                    self.arguments_of(&["separator"], &[CType::String], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let info = self.type_info(&CType::String)?;
                let list = self.call_runtime_value(
                    "murmur_string_split",
                    &[string, values[0].value, info.into()],
                )?;
                self.discard(values[0].clone())?;
                Value {
                    value: list,
                    ty: strings,
                }
            }
            "lines" | "characters" => {
                let info = self.type_info(&CType::String)?;
                let function = format!("murmur_string_{name}");
                Value {
                    value: self.call_runtime_value(&function, &[string, info.into()])?,
                    ty: strings,
                }
            }
            "trim" | "trim_start" | "trim_end" => {
                let mode = match name {
                    "trim" => 0,
                    "trim_start" => 1,
                    _ => 2,
                };
                let mode = self.context.i64_type().const_int(mode, false);
                Value {
                    value: self.call_runtime_value("murmur_string_trim", &[string, mode.into()])?,
                    ty: CType::String,
                }
            }
            "uppercase" | "lowercase" => {
                let upper = self.flag(name == "uppercase");
                Value {
                    value: self.call_runtime_value("murmur_string_case", &[string, upper])?,
                    ty: CType::String,
                }
            }
            "replace" => {
                let Some(values) = self.arguments_of(
                    &["old", "new"],
                    &[CType::String, CType::String],
                    arguments,
                    span,
                )?
                else {
                    return Ok(Some(self.never_value()));
                };
                let result = self.call_runtime_value(
                    "murmur_string_replace",
                    &[string, values[0].value, values[1].value],
                )?;
                for value in values {
                    self.discard(value)?;
                }
                Value {
                    value: result,
                    ty: CType::String,
                }
            }
            "repeat" => {
                let Some(values) = self.arguments_of(&["times"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let times = self.plain_number(&values[0])?;
                Value {
                    value: self
                        .call_runtime_value("murmur_string_repeat", &[string, times.into()])?,
                    ty: CType::String,
                }
            }
            "slice" => {
                let Some(values) = self.arguments_of(
                    &["start", "end"],
                    &[CType::Int, CType::Int],
                    arguments,
                    span,
                )?
                else {
                    return Ok(Some(self.never_value()));
                };
                let start = self.plain_number(&values[0])?;
                let end = self.plain_number(&values[1])?;
                Value {
                    value: self.call_runtime_value(
                        "murmur_string_slice",
                        &[string, start.into(), end.into()],
                    )?,
                    ty: CType::String,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    fn list_method(
        &mut self,
        receiver: &Value<'ctx>,
        element: &CType,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let list = receiver.value;
        let list_type = receiver.ty.clone();
        let i64_type = self.context.i64_type();
        let value = match name {
            "first" | "last" => {
                let pointer = list.into_pointer_value();
                let index = if name == "first" {
                    // -1 for an empty list, else 0.
                    let length = self.list_length(pointer)?;
                    let empty = self.builder.build_int_compare(
                        IntPredicate::EQ,
                        length,
                        i64_type.const_zero(),
                        "",
                    )?;
                    self.builder
                        .build_select(empty, i64_type.const_all_ones(), i64_type.const_zero(), "")?
                        .into_int_value()
                } else {
                    let length = self.list_length(pointer)?;
                    self.builder
                        .build_int_sub(length, i64_type.const_int(1, false), "")?
                };
                self.optional_element(pointer, element, index, span)?
            }
            "minimum" | "maximum" => {
                let compare = self.compare_function(element, span)?;
                let larger = self.flag(name == "maximum");
                let index = self
                    .call_runtime_value("murmur_list_extreme", &[list, compare, larger])?
                    .into_int_value();
                self.optional_element(list.into_pointer_value(), element, index, span)?
            }
            "append" => {
                let Some(values) =
                    self.arguments_of(&["item"], std::slice::from_ref(element), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let item = values[0].clone();
                let item = self.convert(item, element, span)?;
                let slot = self.entry_alloca(element)?;
                self.builder.build_store(slot, item)?;
                // The item moves into the new list.
                Value {
                    value: self.call_runtime_value("murmur_list_append", &[list, slot.into()])?,
                    ty: list_type,
                }
            }
            "append_all" => {
                let Some(values) = self.arguments_of(
                    &["items"],
                    std::slice::from_ref(&list_type),
                    arguments,
                    span,
                )?
                else {
                    return Ok(Some(self.never_value()));
                };
                let other = self.list_like(values[0].clone(), &list_type, span)?;
                let joined = self.call_runtime_value("murmur_list_append_all", &[list, other])?;
                self.release(other, &list_type)?;
                Value {
                    value: joined,
                    ty: list_type,
                }
            }
            "reversed" => Value {
                value: self.call_runtime_value("murmur_list_reversed", &[list])?,
                ty: list_type,
            },
            "slice" | "take" | "skip" => {
                let (names, count): (&[&str], usize) = match name {
                    "slice" => (&["start", "end"], 2),
                    _ => (&["count"], 1),
                };
                let hints = vec![CType::Int; count];
                let Some(values) = self.arguments_of(names, &hints, arguments, span)? else {
                    return Ok(Some(self.never_value()));
                };
                let (start, end) = match name {
                    "slice" => (
                        self.plain_number(&values[0])?,
                        self.plain_number(&values[1])?,
                    ),
                    "take" => (i64_type.const_zero(), self.plain_number(&values[0])?),
                    _ => (
                        self.plain_number(&values[0])?,
                        i64_type.const_int(i64::MAX as u64, false),
                    ),
                };
                Value {
                    value: self.call_runtime_value(
                        "murmur_list_slice",
                        &[list, start.into(), end.into()],
                    )?,
                    ty: list_type,
                }
            }
            "contains" | "index_of" => {
                let Some(values) =
                    self.arguments_of(&["item"], std::slice::from_ref(element), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                if matches!(element, CType::Never) {
                    // An empty list literal holds nothing.
                    self.discard(values[0].clone())?;
                    let absent = i64_type.const_all_ones();
                    let value = if name == "contains" {
                        self.is_position(absent, IntPredicate::SGE)?
                    } else {
                        self.optional_position(absent)?
                    };
                    return Ok(Some(value));
                }
                let item = self.convert(values[0].clone(), element, span)?;
                let slot = self.entry_alloca(element)?;
                self.builder.build_store(slot, item)?;
                let equal = self.equality_function(element, span)?;
                let index = self
                    .call_runtime_value(
                        "murmur_list_index_of",
                        &[
                            list,
                            slot.into(),
                            equal.as_global_value().as_pointer_value().into(),
                        ],
                    )?
                    .into_int_value();
                self.release(item, element)?;
                if name == "contains" {
                    Value {
                        value: self
                            .builder
                            .build_int_compare(IntPredicate::SGE, index, i64_type.const_zero(), "")?
                            .into(),
                        ty: CType::Bool,
                    }
                } else {
                    self.optional_position(index)?
                }
            }
            "find" | "any" | "all" | "count" => {
                let Some(function) = self.test_function(element, arguments, span)? else {
                    return Ok(Some(self.never_value()));
                };
                let CType::Function(function_type) = function.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: a test is a function",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                let mode = match name {
                    "find" | "any" => 0,
                    "all" => 1,
                    _ => 2,
                };
                let mode = i64_type.const_int(mode, false);
                let found = self
                    .call_runtime_value(
                        "murmur_list_search",
                        &[
                            list,
                            function.value,
                            adapter.as_global_value().as_pointer_value().into(),
                            mode.into(),
                        ],
                    )?
                    .into_int_value();
                self.release(function.value, &function.ty)?;
                match name {
                    "find" => {
                        self.optional_element(list.into_pointer_value(), element, found, span)?
                    }
                    "any" => self.is_position(found, IntPredicate::SGE)?,
                    "all" => self.is_position(found, IntPredicate::SLT)?,
                    _ => Value {
                        value: self.int_from_count(found)?.into(),
                        ty: CType::Int,
                    },
                }
            }
            "sorted" => {
                let compare = self.compare_function(element, span)?;
                Value {
                    value: self.call_runtime_value("murmur_list_sorted", &[list, compare])?,
                    ty: list_type,
                }
            }
            "sorted_by" => {
                let Some(function) = self.test_function(element, arguments, span)? else {
                    return Ok(Some(self.never_value()));
                };
                let CType::Function(function_type) = function.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: a key is a function",
                        span,
                    ));
                };
                let key = function_type.return_type.clone();
                let adapter = self.adapter(&function_type)?;
                let info = self.type_info(&key)?;
                let compare = self.compare_function(&key, span)?;
                let sorted = self.call_runtime_value(
                    "murmur_list_sorted_by",
                    &[
                        list,
                        function.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        info.into(),
                        compare,
                    ],
                )?;
                self.release(function.value, &function.ty)?;
                Value {
                    value: sorted,
                    ty: list_type,
                }
            }
            "join" => {
                let Some(values) =
                    self.arguments_of(&["separator"], &[CType::String], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                // An empty list literal has no item type: nothing to join.
                let joined = if matches!(element, CType::String) {
                    self.call_runtime_value("murmur_list_join", &[list, values[0].value])?
                } else {
                    self.string_literal("").into()
                };
                self.discard(values[0].clone())?;
                Value {
                    value: joined,
                    ty: CType::String,
                }
            }
            "sum" => match element {
                CType::Float => Value {
                    value: self.call_runtime_value("murmur_list_sum_float", &[list])?,
                    ty: CType::Float,
                },
                CType::Int => Value {
                    value: self.call_runtime_value("murmur_list_sum_int", &[list])?,
                    ty: CType::Int,
                },
                _ => Value {
                    value: self.int_from_count(i64_type.const_zero())?.into(),
                    ty: CType::Int,
                },
            },
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    // ----- Helpers -----------------------------------------------------------

    /// Evaluates a library method's arguments, in parameter order. `None`
    /// when one of them never finishes.
    fn arguments_of(
        &mut self,
        names: &[&str],
        hints: &[CType],
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Vec<Value<'ctx>>>> {
        let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        let hints: Vec<Option<CType>> = hints.iter().cloned().map(Some).collect();
        self.evaluate_arguments(&names, &hints, arguments, span)
    }

    fn never_value(&mut self) -> Value<'ctx> {
        Value {
            value: self.unit_value(),
            ty: CType::Never,
        }
    }

    fn flag(&self, value: bool) -> BasicValueEnum<'ctx> {
        self.context
            .i64_type()
            .const_int(value as u64, false)
            .into()
    }

    /// An owned `Int` used as a position or a count: a plain number,
    /// saturated. Releases the `Int`.
    fn plain_number(&mut self, value: &Value<'ctx>) -> Result<IntValue<'ctx>> {
        let number = self
            .call_runtime_value("murmur_int_clamp", &[value.value])?
            .into_int_value();
        self.discard(value.clone())?;
        Ok(number)
    }

    /// `Int?` from a position the runtime gives, -1 meaning none.
    fn optional_position(&mut self, index: IntValue<'ctx>) -> Result<Value<'ctx>> {
        let i64_type = self.context.i64_type();
        let present =
            self.builder
                .build_int_compare(IntPredicate::SGE, index, i64_type.const_zero(), "")?;
        let word = self.int_from_count(index)?;
        let word = self
            .builder
            .build_select(present, word, i64_type.const_zero(), "")?;
        let ty = CType::optional(CType::Int);
        Ok(Value {
            value: self.build_struct(&ty, &[present.into(), word])?,
            ty,
        })
    }

    fn is_position(
        &mut self,
        index: IntValue<'ctx>,
        predicate: IntPredicate,
    ) -> Result<Value<'ctx>> {
        Ok(Value {
            value: self
                .builder
                .build_int_compare(predicate, index, self.context.i64_type().const_zero(), "")?
                .into(),
            ty: CType::Bool,
        })
    }

    /// The element at `index` (retained) as an optional, none when the index
    /// is outside the list.
    fn optional_element(
        &mut self,
        list: PointerValue<'ctx>,
        element: &CType,
        index: IntValue<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let ty = CType::optional(element.clone());
        if matches!(element, CType::Never) {
            return Ok(Value {
                value: self.none_of(&ty),
                ty,
            });
        }
        let length = self.list_length(list)?;
        let inside = self
            .builder
            .build_int_compare(IntPredicate::ULT, index, length, "")?;
        let present_block = self.append_block("element.present");
        let absent_block = self.append_block("element.absent");
        let merge = self.append_block("element.end");
        self.builder
            .build_conditional_branch(inside, present_block, absent_block)?;
        self.builder.position_at_end(present_block);
        let item = self.load_element(list, element, index)?;
        self.retain(item, element)?;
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
        Ok(Value {
            value: phi.as_basic_value(),
            ty,
        })
    }

    /// An owned list converted to the receiver's list type (an empty list
    /// literal has its own).
    fn list_like(
        &mut self,
        value: Value<'ctx>,
        list_type: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        if value.ty == *list_type {
            return Ok(value.value);
        }
        if let CType::List(inner) = &value.ty
            && matches!(**inner, CType::Never)
        {
            // Holds nothing, so its items need no converting.
            return Ok(value.value);
        }
        self.convert(value, list_type, span)
    }

    /// The function value given to `find`, `any`, `all`, `count` or
    /// `sorted_by`, compiled for the list's items.
    fn test_function(
        &mut self,
        element: &CType,
        arguments: &[Argument],
        _span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let expression = &arguments[0].value;
        let function =
            self.lower_function_value(expression, Some(std::slice::from_ref(element)))?;
        if function.ty == CType::Never {
            return Ok(None);
        }
        Ok(Some(function))
    }

    /// The runtime's comparison for `Int`, `Float` or `String` values in
    /// memory.
    fn compare_function(&mut self, ty: &CType, span: Span) -> Result<BasicValueEnum<'ctx>> {
        let name = match ty {
            CType::Int => "murmur_compare_int",
            CType::Float => "murmur_compare_float",
            CType::String => "murmur_compare_string",
            // An empty list literal: never called.
            CType::Never => "murmur_compare_int",
            _ => {
                return Err(CodegenError::new(
                    format!(
                        "code generation cannot order `{}` values",
                        self.describe(ty)
                    ),
                    span,
                ));
            }
        };
        Ok(self
            .runtime(name)
            .as_global_value()
            .as_pointer_value()
            .into())
    }

    /// `bool equal(ptr left, ptr right)` for values of a type, comparing two
    /// borrowed values in memory as `==` does.
    fn equality_function(&mut self, ty: &CType, span: Span) -> Result<FunctionValue<'ctx>> {
        if let Some(function) = self.equality_helpers.get(ty) {
            return Ok(*function);
        }
        let pointer = self.pointer_type();
        let function_type = self
            .context
            .bool_type()
            .fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh("equal");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.equality_helpers.insert(ty.clone(), function);
        let ty = ty.clone();
        let (result, _) = self.with_function(function, Returns::Known(CType::Bool), |this| {
            let left_pointer = function
                .get_nth_param(0)
                .expect("left")
                .into_pointer_value();
            let right_pointer = function
                .get_nth_param(1)
                .expect("right")
                .into_pointer_value();
            let llvm = this.llvm_type(&ty);
            let left = Value {
                value: this.builder.build_load(llvm, left_pointer, "")?,
                ty: ty.clone(),
            };
            let right = Value {
                value: this.builder.build_load(llvm, right_pointer, "")?,
                ty: ty.clone(),
            };
            let equal = this.equal(&left, &right, false, false, span)?;
            this.builder.build_return(Some(&equal))?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }
}
