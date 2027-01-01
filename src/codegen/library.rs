//! Library methods of built-in types: `String`, `List`, `Int` and `Float`
//! (spec-questions item 64). Most of the work is done by the runtime; this
//! file passes the values over and builds the results.

use super::types::CType;
use super::{Callable, CodegenError, Generator, Result, Returns, Value};
use crate::source::Span;
use crate::syntax::*;
use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, CallSiteValue, FunctionValue, IntValue, PointerValue};
use inkwell::{AtomicOrdering, IntPredicate};
use std::rc::Rc;

// The fields of the runtime's `Map` and `MapNode` (runtime/runtime.c, runtime/collections.c) that
// the lookups generated for class keys read, by their place in the structs
// `class_find_function` mirrors (so their offsets follow the target's
// pointer size: the browser's are 4 bytes).
const MAP_ROOT: u32 = 5;
const MAP_STAMP: u32 = 7;
const NODE_KEY_LENGTH: u32 = 4;
const NODE_LEFT: u32 = 5;
const NODE_RIGHT: u32 = 6;
const NODE_KEY_WORD: u32 = 7;
const NODE_ENTRY: u32 = 8;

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
            (CType::String, "to_bytes") => {
                self.retain(receiver.value, &CType::String)?;
                Some(Value {
                    value: receiver.value,
                    ty: CType::Bytes,
                })
            }
            (CType::String, _) => self.string_method(receiver, name, arguments, span)?,
            (CType::Bytes, _) => self.bytes_method(receiver, name, arguments, span)?,
            (CType::List(element) | CType::Generator(element), "to_set" | "to_map") => {
                let element = (**element).clone();
                Some(self.collected(receiver, &element, name, span)?)
            }
            (CType::Generator(_), "zip") => Some(self.zip(receiver, arguments, span)?),
            (CType::List(element), _) => {
                let element = (**element).clone();
                self.list_method(receiver, &element, name, arguments, span)?
            }
            (CType::Map(key, value), _) => {
                let (key, value) = ((**key).clone(), (**value).clone());
                self.map_method(receiver, &key, &value, name, arguments, span)?
            }
            (CType::Set(item), _) => {
                let item = (**item).clone();
                self.set_method(receiver, &item, name, arguments, span)?
            }
            (CType::Int, "absolute") => Some(Value {
                value: self.call_runtime_value("destrier_int_absolute", &[receiver.value])?,
                ty: CType::Int,
            }),
            (CType::Int, "power") => {
                let Some(values) =
                    self.arguments_of(&["exponent"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let literal =
                    arguments.len() == 1 && arguments[0].value.is_nonnegative_integer_literal();
                let value = self.int_power(receiver.value, values[0].value, literal, span)?;
                self.discard(values[0].clone())?;
                Some(value)
            }
            (CType::Int, "bit_and" | "bit_or" | "bit_xor" | "shift_left" | "shift_right") => {
                let shift = name.starts_with("shift");
                let parameter = if shift { "count" } else { "other" };
                let Some(values) =
                    self.arguments_of(&[parameter], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let (function, which) = match name {
                    "bit_and" => ("destrier_int_bits", 0),
                    "bit_or" => ("destrier_int_bits", 1),
                    "bit_xor" => ("destrier_int_bits", 2),
                    "shift_left" => ("destrier_int_shift", 1),
                    _ => ("destrier_int_shift", 0),
                };
                let which = self.context.i64_type().const_int(which, false);
                let value = self.call_runtime_value(
                    function,
                    &[receiver.value, values[0].value, which.into()],
                )?;
                self.discard(values[0].clone())?;
                Some(Value {
                    value,
                    ty: CType::Int,
                })
            }
            (CType::Int, "to_string_in") => {
                let Some(values) = self.arguments_of(&["base"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let base = self.plain_number(&values[0])?;
                Some(Value {
                    value: self.call_runtime_value(
                        "destrier_int_to_string_in",
                        &[receiver.value, base.into()],
                    )?,
                    ty: CType::String,
                })
            }
            (CType::Int, "minimum" | "maximum") => {
                let Some(values) = self.arguments_of(&["other"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let larger = self.flag(name == "maximum");
                let picked = self.call_runtime_value(
                    "destrier_int_pick",
                    &[receiver.value, values[0].value, larger],
                )?;
                self.discard(values[0].clone())?;
                Some(Value {
                    value: picked,
                    ty: CType::Int,
                })
            }
            (
                CType::Float,
                "absolute" | "square_root" | "floor" | "ceiling" | "round" | "sine" | "cosine"
                | "tangent" | "arc_sine" | "arc_cosine" | "arc_tangent" | "exponential" | "log"
                | "log10",
            ) => {
                let operation = match name {
                    "absolute" => 0,
                    "square_root" => 1,
                    "floor" => 2,
                    "ceiling" => 3,
                    "round" => 4,
                    "sine" => 5,
                    "cosine" => 6,
                    "tangent" => 7,
                    "arc_sine" => 8,
                    "arc_cosine" => 9,
                    "arc_tangent" => 10,
                    "exponential" => 11,
                    "log" => 12,
                    _ => 13,
                };
                let operation = self.context.i64_type().const_int(operation, false);
                Some(Value {
                    value: self.call_runtime_value(
                        "destrier_float_math",
                        &[receiver.value, operation.into()],
                    )?,
                    ty: CType::Float,
                })
            }
            (CType::Int | CType::Float, "to_short" | "to_short_with") => {
                let digits = if name == "to_short_with" {
                    let Some(values) =
                        self.arguments_of(&["digits"], &[CType::Int], arguments, span)?
                    else {
                        return Ok(Some(self.never_value()));
                    };
                    let digits = self.plain_number(&values[0])?;
                    self.discard(values[0].clone())?;
                    digits
                } else {
                    self.context.i64_type().const_int(3, false)
                };
                let number = if receiver.ty == CType::Int {
                    self.call_runtime_value("destrier_int_to_float", &[receiver.value])?
                } else {
                    receiver.value
                };
                Some(Value {
                    value: self
                        .call_runtime_value("destrier_float_to_short", &[number, digits.into()])?,
                    ty: CType::String,
                })
            }
            (CType::Float, "to_string_with") => {
                let Some(values) =
                    self.arguments_of(&["decimals"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let decimals = self.plain_number(&values[0])?;
                self.discard(values[0].clone())?;
                Some(Value {
                    value: self.call_runtime_value(
                        "destrier_float_to_string_with",
                        &[receiver.value, decimals.into()],
                    )?,
                    ty: CType::String,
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
                        "destrier_float_power",
                        &[receiver.value, values[0].value],
                    )?
                } else {
                    let larger = self.flag(name == "maximum");
                    self.call_runtime_value(
                        "destrier_float_pick",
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
            // `text.to_int(16)`; without a base the caller reads decimal.
            "to_int" => {
                let Some(values) = self.arguments_of(&["base"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let base = self.plain_number(&values[0])?;
                let slot = self.entry_alloca(&CType::Int)?;
                let present = self.call_runtime_value(
                    "destrier_string_to_int_in",
                    &[string, base.into(), slot.into()],
                )?;
                let parsed = self
                    .builder
                    .build_load(self.llvm_type(&CType::Int), slot, "")?;
                // Absent values must be zero.
                let zero = self.zero(&CType::Int);
                let parsed =
                    self.builder
                        .build_select(present.into_int_value(), parsed, zero, "")?;
                let ty = CType::optional(CType::Int);
                Value {
                    value: self.build_struct(&ty, &[present, parsed])?,
                    ty,
                }
            }
            "contains" | "icontains" | "starts_with" | "istarts_with" | "ends_with"
            | "iends_with" | "index_of" => {
                let parameter = match name {
                    "starts_with" | "istarts_with" => "prefix",
                    "ends_with" | "iends_with" => "suffix",
                    _ => "part",
                };
                let Some(values) =
                    self.arguments_of(&[parameter], &[CType::String], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let function = format!("destrier_string_{name}");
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
                    "destrier_string_split",
                    &[string, values[0].value, info.into()],
                )?;
                self.discard(values[0].clone())?;
                Value {
                    value: list,
                    ty: strings,
                }
            }
            "lines" | "characters" | "words" => {
                let info = self.type_info(&CType::String)?;
                let function = format!("destrier_string_{name}");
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
                    value: self
                        .call_runtime_value("destrier_string_trim", &[string, mode.into()])?,
                    ty: CType::String,
                }
            }
            "uppercase" | "lowercase" => {
                let upper = self.flag(name == "uppercase");
                // A string nothing else holds (a temporary, or a binding read
                // for the last time) changes in place when it can.
                let consumed = self.consumable_receiver.take();
                let function = if consumed.is_some() {
                    "destrier_string_case_owned"
                } else {
                    "destrier_string_case"
                };
                let value = self.call_runtime_value(function, &[string, upper])?;
                self.receiver_taken(consumed);
                Value {
                    value,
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
                    "destrier_string_replace",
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
            "pad_start" | "pad_end" => {
                // `fill` defaults to a space.
                let has_fill = arguments.len() > 1
                    || arguments.iter().any(|argument| {
                        argument
                            .name
                            .as_ref()
                            .is_some_and(|name| name.name == "fill")
                    });
                let (names, hints): (&[&str], &[CType]) = if has_fill {
                    (&["width", "fill"], &[CType::Int, CType::String])
                } else {
                    (&["width"], &[CType::Int])
                };
                let Some(mut values) = self.arguments_of(names, hints, arguments, span)? else {
                    return Ok(Some(self.never_value()));
                };
                if !has_fill {
                    values.push(Value {
                        value: self.string_literal(" ").into(),
                        ty: CType::String,
                    });
                }
                let width = self.plain_number(&values[0])?;
                let at_start = self.flag(name == "pad_start");
                let padded = self.call_runtime_value(
                    "destrier_string_pad",
                    &[string, width.into(), values[1].value, at_start],
                )?;
                for value in values {
                    self.discard(value)?;
                }
                Value {
                    value: padded,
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
                        .call_runtime_value("destrier_string_repeat", &[string, times.into()])?,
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
                        "destrier_string_slice",
                        &[string, start.into(), end.into()],
                    )?,
                    ty: CType::String,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    /// `Float.pi()`, `Float.tau()` and `Float.arc_tangent2(y, x)`.
    pub(super) fn float_static(
        &mut self,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        let float = self.context.f64_type();
        let value = match name {
            "pi" => float.const_float(std::f64::consts::PI).into(),
            "tau" => float.const_float(std::f64::consts::TAU).into(),
            _ => {
                let Some(values) =
                    self.arguments_of(&["y", "x"], &[CType::Float, CType::Float], arguments, span)?
                else {
                    return Ok(self.never_value());
                };
                self.call_runtime_value(
                    "destrier_float_arc_tangent2",
                    &[values[0].value, values[1].value],
                )?
            }
        };
        Ok(Value {
            value,
            ty: CType::Float,
        })
    }

    /// `Bytes.from_hex(text)`, `Bytes.from_base64(text)`,
    /// `Bytes.from_base32(text)` and `Bytes.from_list(items)`: the bytes, or none when the argument does
    /// not hold any.
    pub(super) fn bytes_static(
        &mut self,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        // `Bytes.of(77, 84)`: `Bytes.from_list([77, 84])`, and never absent
        // when every byte is written as a number from 0 to 255.
        if name == "of" {
            let known = arguments
                .iter()
                .all(|argument| argument.value.is_byte_literal());
            let items = Expression {
                kind: ExpressionKind::List(
                    arguments
                        .iter()
                        .map(|argument| argument.value.clone())
                        .collect(),
                ),
                span,
            };
            let list = Argument {
                name: None,
                value: items,
            };
            let made = self.bytes_static("from_list", &[list], span)?;
            if !known || made.ty == CType::Never {
                return Ok(made);
            }
            let bytes = self
                .builder
                .build_extract_value(made.value.into_struct_value(), 1, "")?;
            return Ok(Value {
                value: bytes,
                ty: CType::Bytes,
            });
        }
        if name == "join" {
            let hint = CType::List(Rc::new(CType::Bytes));
            let Some(values) = self.arguments_of(&["pieces"], &[hint], arguments, span)? else {
                return Ok(self.never_value());
            };
            let made = self.call_runtime_value("destrier_bytes_join", &[values[0].value])?;
            self.discard(values[0].clone())?;
            return Ok(Value {
                value: made,
                ty: CType::Bytes,
            });
        }
        if name == "from_int" || name == "from_int_little" {
            let Some(values) = self.arguments_of(
                &["value", "size"],
                &[CType::Int, CType::Int],
                arguments,
                span,
            )?
            else {
                return Ok(self.never_value());
            };
            let size = self.plain_number(&values[1])?;
            let little = self.flag(name == "from_int_little");
            let made = self
                .call_runtime_value(
                    "destrier_bytes_from_int",
                    &[values[0].value, size.into(), little],
                )?
                .into_pointer_value();
            self.discard(values[0].clone())?;
            let present = self.builder.build_is_not_null(made, "")?;
            let ty = CType::optional(CType::Bytes);
            return Ok(Value {
                value: self.build_struct(&ty, &[present.into(), made.into()])?,
                ty,
            });
        }
        let (parameter, hint) = match name {
            "from_list" => ("items", CType::List(Rc::new(CType::Int))),
            _ => ("text", CType::String),
        };
        let Some(values) = self.arguments_of(&[parameter], &[hint], arguments, span)? else {
            return Ok(self.never_value());
        };
        let function = format!("destrier_bytes_{name}");
        let made = self
            .call_runtime_value(&function, &[values[0].value])?
            .into_pointer_value();
        self.discard(values[0].clone())?;
        let present = self.builder.build_is_not_null(made, "")?;
        let ty = CType::optional(CType::Bytes);
        Ok(Value {
            value: self.build_struct(&ty, &[present.into(), made.into()])?,
            ty,
        })
    }

    /// `bytes.to_text()`: the same object as a `String`, or a `TextError`
    /// at the first byte that starts no UTF-8 character.
    fn bytes_to_text(&mut self, bytes: BasicValueEnum<'ctx>, span: Span) -> Result<Value<'ctx>> {
        let class = *self
            .class_names
            .get("TextError")
            .expect("TextError is built in");
        let instance = self
            .default_instance(class)
            .expect("TextError has concrete fields");
        let ty = CType::fallible(CType::String, CType::Class(instance));
        let position = self
            .call_runtime_value("destrier_bytes_text_error", &[bytes])?
            .into_int_value();
        let valid = self.builder.build_int_compare(
            IntPredicate::SLT,
            position,
            self.context.i64_type().const_zero(),
            "",
        )?;
        let good = self.append_block("to_text.valid");
        let bad = self.append_block("to_text.invalid");
        self.builder.build_conditional_branch(valid, good, bad)?;
        self.builder.position_at_end(good);
        self.retain(bytes, &CType::String)?;
        let good_value = self.success(bytes, &ty)?;
        let good_end = self.current_block();
        self.builder.position_at_end(bad);
        let word = self.int_from_count(position)?;
        let error = self.build_object(
            instance,
            vec![Value {
                value: word.into(),
                ty: CType::Int,
            }],
            span,
        )?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        let merge = self.append_block("to_text.end");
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

    /// Methods of `Bytes`, whose runtime value is a `String` object.
    fn bytes_method(
        &mut self,
        receiver: &Value<'ctx>,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let bytes = receiver.value;
        let value = match name {
            "to_int" | "to_int_little" => {
                let little = self.flag(name == "to_int_little");
                Value {
                    value: self.call_runtime_value("destrier_bytes_to_int", &[bytes, little])?,
                    ty: CType::Int,
                }
            }
            "to_bytes" => {
                self.retain(bytes, &CType::Bytes)?;
                Value {
                    value: bytes,
                    ty: CType::Bytes,
                }
            }
            "length" => {
                let length =
                    self.load_field(self.string_struct(), bytes.into_pointer_value(), 2)?;
                Value {
                    value: self.int_from_count(length.into_int_value())?.into(),
                    ty: CType::Int,
                }
            }
            "is_empty" => {
                let length =
                    self.load_field(self.string_struct(), bytes.into_pointer_value(), 2)?;
                Value {
                    value: self
                        .builder
                        .build_int_compare(
                            IntPredicate::EQ,
                            length.into_int_value(),
                            self.context.i64_type().const_zero(),
                            "",
                        )?
                        .into(),
                    ty: CType::Bool,
                }
            }
            "get" => {
                let Some(values) = self.arguments_of(&["index"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let index = self.plain_number(&values[0])?;
                self.discard(values[0].clone())?;
                let byte = self
                    .call_runtime_value("destrier_bytes_get", &[bytes, index.into()])?
                    .into_int_value();
                self.optional_position(byte)?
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
                for value in values {
                    self.discard(value)?;
                }
                Value {
                    value: self.call_runtime_value(
                        "destrier_bytes_slice",
                        &[bytes, start.into(), end.into()],
                    )?,
                    ty: CType::Bytes,
                }
            }
            "contains" | "starts_with" | "ends_with" | "index_of" => {
                let parameter = match name {
                    "starts_with" => "prefix",
                    "ends_with" => "suffix",
                    _ => "part",
                };
                let Some(values) =
                    self.arguments_of(&[parameter], &[CType::Bytes], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let function = if name == "index_of" {
                    "destrier_bytes_index_of".to_string()
                } else {
                    format!("destrier_string_{name}")
                };
                let result = self.call_runtime_value(&function, &[bytes, values[0].value])?;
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
            "to_list" => {
                let info = self.type_info(&CType::Int)?;
                Value {
                    value: self
                        .call_runtime_value("destrier_bytes_to_list", &[bytes, info.into()])?,
                    ty: CType::List(Rc::new(CType::Int)),
                }
            }
            "to_text" => self.bytes_to_text(bytes, span)?,
            "to_hex" => Value {
                value: self.call_runtime_value("destrier_bytes_to_hex", &[bytes])?,
                ty: CType::String,
            },
            "to_base32" => Value {
                value: self.call_runtime_value("destrier_bytes_to_base32", &[bytes])?,
                ty: CType::String,
            },
            "to_base64" | "to_base64url" => {
                let url = self
                    .context
                    .i64_type()
                    .const_int(u64::from(name == "to_base64url"), false);
                Value {
                    value: self
                        .call_runtime_value("destrier_bytes_to_base64", &[bytes, url.into()])?,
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
                    .call_runtime_value("destrier_list_extreme", &[list, compare, larger])?
                    .into_int_value();
                self.optional_element(list.into_pointer_value(), element, index, span)?
            }
            "append" => {
                // Taken before the arguments, whose own calls set it again.
                let consumed = self.consumable_receiver.take();
                let Some(values) =
                    self.arguments_of(&["item"], std::slice::from_ref(element), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let item = values[0].clone();
                let item = self.convert(item, element, span)?;
                let slot = self.entry_alloca(element)?;
                self.builder.build_store(slot, item)?;
                // The item moves into the new list. When the receiver is a
                // binding read for the last time, its reference moves too,
                // and the runtime adds the item in place if it can.
                let function = if consumed.is_some() {
                    "destrier_list_append_owned"
                } else {
                    "destrier_list_append"
                };
                self.give_up_field(&consumed)?;
                let value = self.call_runtime_value(function, &[list, slot.into()])?;
                self.receiver_taken(consumed);
                Value {
                    value,
                    ty: list_type,
                }
            }
            "append_all" => {
                // As `append`: the items are added in place when the
                // receiver is given up and nothing else holds it.
                let consumed = self.consumable_receiver.take();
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
                let function = if consumed.is_some() {
                    "destrier_list_append_all_owned"
                } else {
                    "destrier_list_append_all"
                };
                self.give_up_field(&consumed)?;
                let joined = self.call_runtime_value(function, &[list, other])?;
                self.receiver_taken(consumed);
                self.release(other, &list_type)?;
                Value {
                    value: joined,
                    ty: list_type,
                }
            }
            "reversed" => Value {
                value: self.call_runtime_value("destrier_list_reversed", &[list])?,
                ty: list_type,
            },
            // `items.reversed().take(count)` (see `lower_call`).
            "last#reversed" => {
                let Some(values) = self.arguments_of(&["count"], &[CType::Int], arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let count = self.plain_number(&values[0])?;
                Value {
                    value: self
                        .call_runtime_value("destrier_list_last_reversed", &[list, count.into()])?,
                    ty: list_type,
                }
            }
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
                        "destrier_list_slice",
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
                        "destrier_list_index_of",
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
                if name == "count"
                    && let Some(bulk) = self.bulk_function(&function, &function_type, element)?
                {
                    let profile = self.purity_profile(&arguments[0].value);
                    let count = self
                        .call_runtime_value(
                            "destrier_list_count_bulk",
                            &[
                                list,
                                function.value,
                                adapter.as_global_value().as_pointer_value().into(),
                                profile,
                                bulk.as_global_value().as_pointer_value().into(),
                            ],
                        )?
                        .into_int_value();
                    self.release(function.value, &function.ty)?;
                    return Ok(Some(Value {
                        value: self.int_from_count(count)?.into(),
                        ty: CType::Int,
                    }));
                }
                let mode = match name {
                    "find" | "any" => 0,
                    "all" => 1,
                    _ => 2,
                };
                let mode = i64_type.const_int(mode, false);
                let found = self
                    .call_runtime_value(
                        "destrier_list_search",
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
            "flatten" => self.flattened(list, element)?,
            "flat_map" => {
                let Some(mapped) =
                    self.sequence_method(list, element, false, "map", arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let CType::List(inner) = mapped.ty.clone() else {
                    unreachable!("`map` gives a list");
                };
                let joined = self.flattened(mapped.value, &inner)?;
                self.release(mapped.value, &mapped.ty)?;
                joined
            }
            "sorted" => {
                // A receiver given up (a temporary, or a binding read for
                // the last time) is sorted in place when nothing else holds
                // it.
                let consumed = self.consumable_receiver.take();
                let compare = self.compare_function(element, span)?;
                let owned = self.flag(consumed.is_some());
                let value =
                    self.call_runtime_value("destrier_list_sorted", &[list, compare, owned])?;
                self.receiver_taken(consumed);
                Value {
                    value,
                    ty: list_type,
                }
            }
            "minimum_by" | "maximum_by" => {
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
                let larger = self.flag(name == "maximum_by");
                let index = self
                    .call_runtime_value(
                        "destrier_list_extreme_by",
                        &[
                            list,
                            function.value,
                            adapter.as_global_value().as_pointer_value().into(),
                            info.into(),
                            compare,
                            larger,
                        ],
                    )?
                    .into_int_value();
                self.release(function.value, &function.ty)?;
                self.optional_element(list.into_pointer_value(), element, index, span)?
            }
            "sorted_by" | "sorted_by_descending" => {
                // Taken before the arguments, whose own calls set it again.
                let consumed = self.consumable_receiver.take();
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
                let descending = self.flag(name == "sorted_by_descending");
                let owned = self.flag(consumed.is_some());
                let sorted = self.call_runtime_value(
                    "destrier_list_sorted_by",
                    &[
                        list,
                        function.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        info.into(),
                        compare,
                        descending,
                        owned,
                    ],
                )?;
                self.receiver_taken(consumed);
                self.release(function.value, &function.ty)?;
                Value {
                    value: sorted,
                    ty: list_type,
                }
            }
            "group_by" => {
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
                let empty = self.new_map(&key, Some(&list_type), span)?;
                let grouped = self.call_runtime_value(
                    "destrier_list_group_by",
                    &[
                        list,
                        function.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        empty,
                    ],
                )?;
                self.release(function.value, &function.ty)?;
                let wanted = CType::Map(
                    Rc::new(self.key_of(key.clone())),
                    Rc::new(list_type.clone()),
                );
                let grouped = Value {
                    value: grouped,
                    ty: CType::Map(Rc::new(key), Rc::new(list_type)),
                };
                Value {
                    value: self.convert(grouped, &wanted, span)?,
                    ty: wanted,
                }
            }
            "zip" => return self.zip(receiver, arguments, span).map(Some),
            "with_index" => {
                let checked = self.checked.expression_types.get(&span).cloned();
                let ty = checked.as_ref().and_then(|ty| self.concretize(ty));
                let Some(CType::List(pair)) = ty else {
                    return Err(CodegenError::new(
                        "code generation cannot pick concrete types for these pairs",
                        span,
                    ));
                };
                let CType::Class(instance) = *pair else {
                    return Err(CodegenError::new(
                        "internal error: with_index gives pairs",
                        span,
                    ));
                };
                let info = self.type_info(&CType::Class(instance))?;
                let builder = self.pair_builder(instance, [&CType::Int, element], span)?;
                Value {
                    value: self.call_runtime_value(
                        "destrier_list_with_index",
                        &[
                            list,
                            info.into(),
                            builder.as_global_value().as_pointer_value().into(),
                        ],
                    )?,
                    ty: CType::List(pair.clone()),
                }
            }
            "present" => {
                let inner = match element {
                    CType::Optional(inner) => (**inner).clone(),
                    other => other.clone(),
                };
                let info = self.type_info(&inner)?;
                let taker = self.item_taker(element, &inner, true, false)?;
                let unused = self.entry_alloca(&CType::Int)?;
                Value {
                    value: self.call_runtime_value(
                        "destrier_list_present",
                        &[
                            list,
                            info.into(),
                            taker.as_global_value().as_pointer_value().into(),
                            self.flag(false),
                            unused.into(),
                        ],
                    )?,
                    ty: CType::List(Rc::new(inner)),
                }
            }
            "all_or_failure" => {
                let CType::Fallible(success, error) = element.clone() else {
                    return Err(CodegenError::new(
                        "internal error: all_or_failure on items that cannot fail",
                        span,
                    ));
                };
                let success = (*success).clone();
                let ty = CType::Fallible(Rc::new(CType::List(Rc::new(success.clone()))), error);
                let info = self.type_info(&success)?;
                let taker = self.item_taker(element, &success, false, true)?;
                // Where the first failure is, written by the runtime.
                let position = self.entry_alloca(&CType::Int)?;
                let kept = self
                    .call_runtime_value(
                        "destrier_list_present",
                        &[
                            list,
                            info.into(),
                            taker.as_global_value().as_pointer_value().into(),
                            self.flag(true),
                            position.into(),
                        ],
                    )?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(kept, "")?;
                let fail_block = self.append_block("all.failed");
                let ok_block = self.append_block("all.succeeded");
                let merge = self.append_block("all.end");
                self.builder
                    .build_conditional_branch(failed, fail_block, ok_block)?;
                self.builder.position_at_end(fail_block);
                let index = self
                    .builder
                    .build_load(i64_type, position, "")?
                    .into_int_value();
                let item = self.load_element(list.into_pointer_value(), element, index)?;
                let carried = self.extract(item, 2)?;
                let CType::Fallible(_, error_type) = element else {
                    unreachable!("checked above")
                };
                self.retain(carried, error_type)?;
                let failure_value = self.failure(carried, &ty)?;
                let fail_end = self.current_block();
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(ok_block);
                let success_value = self.convert(
                    Value {
                        value: kept.into(),
                        ty: CType::List(Rc::new(success)),
                    },
                    &ty,
                    span,
                )?;
                let ok_end = self.current_block();
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(merge);
                let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
                phi.add_incoming(&[(&failure_value, fail_end), (&success_value, ok_end)]);
                Value {
                    value: phi.as_basic_value(),
                    ty,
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
                    self.call_runtime_value("destrier_list_join", &[list, values[0].value])?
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
                    value: self.call_runtime_value("destrier_list_sum_float", &[list])?,
                    ty: CType::Float,
                },
                CType::Int => Value {
                    value: self.call_runtime_value("destrier_list_sum_int", &[list])?,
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

    /// `first.zip(second)`, each a list or a generator: a list of pairs.
    pub(super) fn zip(
        &mut self,
        receiver: &Value<'ctx>,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        let Some(values) =
            self.evaluate_arguments(&["other".to_string()], &[None], arguments, span)?
        else {
            return Ok(self.never_value());
        };
        let other = values[0].clone();
        let checked = self.checked.expression_types.get(&span).cloned();
        let ty = checked.as_ref().and_then(|ty| self.concretize(ty));
        let Some(CType::List(pair)) = ty else {
            return Err(CodegenError::new(
                "code generation cannot pick concrete types for these pairs",
                span,
            ));
        };
        let CType::Class(instance) = *pair else {
            return Err(CodegenError::new("internal error: zip gives pairs", span));
        };
        let info = self.type_info(&CType::Class(instance))?;
        let items = |ty: &CType| match ty {
            CType::List(item) | CType::Generator(item) => (**item).clone(),
            _ => CType::Never,
        };
        let given = [items(&receiver.ty), items(&other.ty)];
        let builder = self.pair_builder(instance, [&given[0], &given[1]], span)?;
        let lazy =
            |this: &Self, value: &Value<'ctx>| this.flag(matches!(value.ty, CType::Generator(_)));
        let zipped = self.call_runtime_value(
            "destrier_zip",
            &[
                receiver.value,
                lazy(self, receiver),
                other.value,
                lazy(self, &other),
                info.into(),
                builder.as_global_value().as_pointer_value().into(),
            ],
        )?;
        self.discard(other)?;
        Ok(Value {
            value: zipped,
            ty: CType::List(pair),
        })
    }

    /// `any`, `all`, `find` and `count` of a generator, which stop as soon as
    /// the answer is known (`count` never does).
    pub(super) fn generator_search(
        &mut self,
        generator: BasicValueEnum<'ctx>,
        element: &CType,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let Some(function) = self.test_function(element, arguments, span)? else {
            return Ok(None);
        };
        let CType::Function(function_type) = function.ty.clone() else {
            return Err(CodegenError::new(
                "internal error: a test is a function",
                span,
            ));
        };
        let adapter = self.adapter(&function_type)?;
        let mode = match name {
            "find" => 0,
            "any" => 1,
            "all" => 2,
            _ => 3,
        };
        let i64_type = self.context.i64_type();
        // Where the runtime writes the item `find` stops at.
        let slot = self.entry_alloca(element)?;
        let found = self
            .call_runtime_value(
                "destrier_generator_search",
                &[
                    generator,
                    function.value,
                    adapter.as_global_value().as_pointer_value().into(),
                    i64_type.const_int(mode, false).into(),
                    slot.into(),
                ],
            )?
            .into_int_value();
        self.release(function.value, &function.ty)?;
        if name == "count" {
            return Ok(Some(Value {
                value: self.int_from_count(found)?.into(),
                ty: CType::Int,
            }));
        }
        if name != "find" {
            return Ok(Some(self.is_position(found, IntPredicate::SGT)?));
        }
        let ty = CType::optional(element.clone());
        let present =
            self.builder
                .build_int_compare(IntPredicate::SGT, found, i64_type.const_zero(), "")?;
        let present_block = self.append_block("find.present");
        let absent_block = self.append_block("find.absent");
        let merge = self.append_block("find.end");
        self.builder
            .build_conditional_branch(present, present_block, absent_block)?;
        self.builder.position_at_end(present_block);
        let item = self.builder.build_load(self.llvm_type(element), slot, "")?;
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
        Ok(Some(Value {
            value: phi.as_basic_value(),
            ty,
        }))
    }

    /// The items of the lists `lists` (borrowed) holds, as one list.
    fn flattened(&mut self, lists: BasicValueEnum<'ctx>, inner: &CType) -> Result<Value<'ctx>> {
        let ty = match inner {
            CType::List(_) => inner.clone(),
            // An empty literal.
            _ => CType::List(Rc::new(CType::Never)),
        };
        let CType::List(element) = &ty else {
            unreachable!("a list above");
        };
        let info = self.type_info(element)?;
        Ok(Value {
            value: self.call_runtime_value("destrier_list_flatten", &[lists, info.into()])?,
            ty,
        })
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
            .call_runtime_value("destrier_int_clamp", &[value.value])?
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
        self.hold_receiver();
        let function = self.lower_function_value(expression, Some(std::slice::from_ref(element)));
        self.end_hold();
        let function = function?;
        if function.ty == CType::Never {
            return Ok(None);
        }
        Ok(Some(function))
    }

    /// The runtime's comparison for `Int`, `Float` or `String` values in
    /// memory.
    fn compare_function(&mut self, ty: &CType, span: Span) -> Result<BasicValueEnum<'ctx>> {
        let name = match ty {
            CType::Int => "destrier_compare_int",
            CType::Float => "destrier_compare_float",
            CType::String => "destrier_compare_string",
            // An empty list literal: never called.
            CType::Never => "destrier_compare_int",
            // Sort keys of several parts: `time -> pitch`, `[bar, beat]`.
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                let function = self.parts_compare_function(ty, span)?;
                return Ok(function.as_global_value().as_pointer_value().into());
            }
            CType::List(_) => {
                let function = self.parts_compare_function(ty, span)?;
                return Ok(function.as_global_value().as_pointer_value().into());
            }
            // Parts of values ordered by the `compare` the compiler writes.
            CType::Bool => "destrier_compare_bool",
            CType::Bytes => "destrier_compare_string",
            CType::Optional(_) => {
                let function = self.optional_compare_function(ty, span)?;
                return Ok(function.as_global_value().as_pointer_value().into());
            }
            CType::Class(_) | CType::Dynamic(_) => {
                let function = self.class_compare_function(ty, span)?;
                return Ok(function.as_global_value().as_pointer_value().into());
            }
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

    /// `int64 compare(ptr left, ptr right)` for a sort key made of parts: a
    /// pair is ordered by its first part, then its second; a list by its
    /// first items that differ.
    fn parts_compare_function(&mut self, ty: &CType, span: Span) -> Result<FunctionValue<'ctx>> {
        if let Some(function) = self.compare_helpers.get(ty) {
            return Ok(*function);
        }
        let pointer = self.pointer_type();
        let i64_type = self.context.i64_type();
        let function_type = i64_type.fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh("compare");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.compare_helpers.insert(ty.clone(), function);
        // The parts' own comparisons, made before this function's body.
        let parts: Vec<(CType, BasicValueEnum<'ctx>)> = match ty {
            CType::List(element) => {
                vec![(
                    (**element).clone(),
                    self.key_compare_function(element, span)?,
                )]
            }
            CType::Class(instance) => {
                let fields = self.instances[*instance].fields.clone();
                let mut parts = Vec::new();
                for field in fields {
                    let compare = self.key_compare_function(&field, span)?;
                    parts.push((field, compare));
                }
                parts
            }
            _ => unreachable!("only pairs and lists are keys of parts"),
        };
        let ty = ty.clone();
        let (result, _) = self.with_function(function, Returns::Known(CType::Int), |this| {
            let mut sides = Vec::new();
            for index in 0..2 {
                let slot = function
                    .get_nth_param(index)
                    .expect("two values")
                    .into_pointer_value();
                sides.push(
                    this.builder
                        .build_load(pointer, slot, "")?
                        .into_pointer_value(),
                );
            }
            let (left, right) = (sides[0], sides[1]);
            match &ty {
                CType::List(_) => {
                    let order = this.call_runtime_value(
                        "destrier_list_compare",
                        &[left.into(), right.into(), parts[0].1],
                    )?;
                    this.builder.build_return(Some(&order))?;
                }
                CType::Class(instance) => {
                    let layout = this.instances[*instance].llvm;
                    let last = parts.len() - 1;
                    for (index, (_, compare)) in parts.iter().enumerate() {
                        let left_part =
                            this.builder
                                .build_struct_gep(layout, left, index as u32 + 2, "")?;
                        let right_part =
                            this.builder
                                .build_struct_gep(layout, right, index as u32 + 2, "")?;
                        let order = this
                            .builder
                            .build_indirect_call(
                                function_type,
                                compare.into_pointer_value(),
                                &[left_part.into(), right_part.into()],
                                "",
                            )?
                            .try_as_basic_value()
                            .basic()
                            .expect("a comparison gives a number")
                            .into_int_value();
                        if index == last {
                            this.builder.build_return(Some(&order))?;
                        } else {
                            let differs = this.builder.build_int_compare(
                                IntPredicate::NE,
                                order,
                                i64_type.const_zero(),
                                "",
                            )?;
                            let decided = this.append_block("compare.decided");
                            let next = this.append_block("compare.next");
                            this.builder
                                .build_conditional_branch(differs, decided, next)?;
                            this.builder.position_at_end(decided);
                            this.builder.build_return(Some(&order))?;
                            this.builder.position_at_end(next);
                        }
                    }
                }
                _ => unreachable!("only pairs and lists are keys of parts"),
            }
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }

    /// `int64 compare(ptr left, ptr right)` for a `T?`: `none` comes first.
    fn optional_compare_function(&mut self, ty: &CType, span: Span) -> Result<FunctionValue<'ctx>> {
        if let Some(function) = self.compare_helpers.get(ty) {
            return Ok(*function);
        }
        let CType::Optional(inner) = ty else {
            unreachable!("only for optional values");
        };
        let pointer = self.pointer_type();
        let i64_type = self.context.i64_type();
        let function_type = i64_type.fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh("compare");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.compare_helpers.insert(ty.clone(), function);
        let compare = self.key_compare_function(inner, span)?;
        let ty = ty.clone();
        let (result, _) = self.with_function(function, Returns::Known(CType::Int), |this| {
            let layout = this.llvm_type(&ty).into_struct_type();
            let flag = this.context.bool_type();
            let mut present = Vec::new();
            let mut held = Vec::new();
            for index in 0..2 {
                let slot = function
                    .get_nth_param(index)
                    .expect("two values")
                    .into_pointer_value();
                let place = this.builder.build_struct_gep(layout, slot, 0, "")?;
                present.push(this.builder.build_load(flag, place, "")?.into_int_value());
                held.push(this.builder.build_struct_gep(layout, slot, 1, "")?);
            }
            let both = this.builder.build_and(present[0], present[1], "")?;
            let compared = this.append_block("compare.both");
            let otherwise = this.append_block("compare.absent");
            this.builder
                .build_conditional_branch(both, compared, otherwise)?;
            this.builder.position_at_end(compared);
            let order = this
                .builder
                .build_indirect_call(
                    function_type,
                    compare.into_pointer_value(),
                    &[held[0].into(), held[1].into()],
                    "",
                )?
                .try_as_basic_value()
                .basic()
                .expect("a comparison gives a number");
            this.builder.build_return(Some(&order))?;
            this.builder.position_at_end(otherwise);
            let left = this.builder.build_int_z_extend(present[0], i64_type, "")?;
            let right = this.builder.build_int_z_extend(present[1], i64_type, "")?;
            let order = this.builder.build_int_sub(left, right, "")?;
            this.builder.build_return(Some(&order))?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }

    /// The order of two owned values, as an `Int`: negative when `left`
    /// comes first, zero when they are equal.
    pub(super) fn order_of(
        &mut self,
        left: Value<'ctx>,
        right: Value<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let ty = self.join(&left.ty, &right.ty, span)?;
        let compare = self.key_compare_function(&ty, span)?;
        let i64_type = self.context.i64_type();
        let pointer = self.pointer_type();
        let mut sides = Vec::new();
        for side in [left, right] {
            let value = self.convert(side, &ty, span)?;
            let slot = self.entry_alloca(&ty)?;
            self.builder.build_store(slot, value)?;
            sides.push((value, slot));
        }
        let order = self
            .builder
            .build_indirect_call(
                i64_type.fn_type(&[pointer.into(), pointer.into()], false),
                compare.into_pointer_value(),
                &[sides[0].1.into(), sides[1].1.into()],
                "",
            )?
            .try_as_basic_value()
            .basic()
            .expect("a comparison gives a number")
            .into_int_value();
        for (value, _) in sides {
            self.release(value, &ty)?;
        }
        // The word of a small `Int`: -1, 0 or 1 (see integers.rs).
        let one = i64_type.const_int(1, false);
        let doubled = self.builder.build_left_shift(order, one, "")?;
        let word = self.builder.build_or(doubled, one, "")?;
        Ok(Value {
            value: word.into(),
            ty: CType::Int,
        })
    }

    /// The one or two `Int` fields the `compare` of a key class orders by
    /// first, by their place in the class, and whether it looks at nothing
    /// else: `if self.x != other.x { self.x - other.x } else { self.y -
    /// other.y }`, as such methods are mostly written, or the parts of a
    /// pair of `Int`s. Maps keep these fields in their nodes (`packed_key`
    /// in runtime/collections.c). `None` for any other `compare`.
    pub(super) fn leading_fields(&self, ty: &CType) -> Option<(usize, Option<usize>, bool)> {
        let CType::Class(instance) = ty else {
            return None;
        };
        // With probes, `compare` tells the lines it runs.
        if crate::probes::mode().is_some() {
            return None;
        }
        let fields = &self.instances[*instance].fields;
        if self.is_pair_instance(*instance) {
            return match fields.as_slice() {
                [CType::Int, CType::Int] => Some((0, Some(1), true)),
                [CType::Int, _] => Some((0, None, false)),
                _ => None,
            };
        }
        let item = self.class_items[self.class_of(*instance)]?;
        let method = item
            .methods
            .iter()
            .find(|method| method.name.name == "compare")?;
        let [
            Parameter::SelfParameter(_),
            Parameter::Named { name: other, .. },
        ] = method.parameters.as_slice()
        else {
            return None;
        };
        // `self.x` and `other.x`, `x` an `Int`.
        let same_field = |left: &Expression, right: &Expression| -> Option<usize> {
            let (
                ExpressionKind::Field { object, field },
                ExpressionKind::Field {
                    object: other_object,
                    field: other_field,
                },
            ) = (&left.kind, &right.kind)
            else {
                return None;
            };
            let fits = matches!(object.kind, ExpressionKind::SelfValue)
                && matches!(&other_object.kind, ExpressionKind::Name(name) if *name == other.name)
                && field.name == other_field.name;
            let index = self.field_index(*instance, &field.name)?;
            (fits && fields[index] == CType::Int).then_some(index)
        };
        let only = |block: &'program Block| match block.statements.as_slice() {
            [Statement::Expression(expression)] => Some(expression),
            _ => None,
        };
        // `self.x - other.x`
        let difference = |expression: &Expression| match &expression.kind {
            ExpressionKind::Binary {
                operator: BinaryOperator::Subtract,
                left,
                right,
            } => same_field(left, right),
            _ => None,
        };
        let mut found = Vec::new();
        let mut rest = only(&method.body)?;
        let whole = loop {
            if let Some(index) = difference(rest) {
                found.push(index);
                break true;
            }
            let ExpressionKind::If {
                condition,
                then_block,
                else_branch: Some(otherwise),
            } = &rest.kind
            else {
                break false;
            };
            let ExpressionKind::Binary {
                operator: BinaryOperator::NotEqual,
                left,
                right,
            } = &condition.kind
            else {
                break false;
            };
            let Some(index) = same_field(left, right) else {
                break false;
            };
            if only(then_block).and_then(difference) != Some(index) {
                break false;
            }
            found.push(index);
            rest = match &otherwise.kind {
                ExpressionKind::Block(block) => match only(block) {
                    Some(inner) => inner,
                    None => break false,
                },
                _ => otherwise,
            };
        };
        let first = *found.first()?;
        Some((first, found.get(1).copied(), whole && found.len() <= 2))
    }

    /// `int64 compare(ptr left, ptr right)` for a class ordered by its
    /// `compare` method: the method's `Int` turned into -1, 0 or 1.
    fn class_compare_function(&mut self, ty: &CType, span: Span) -> Result<FunctionValue<'ctx>> {
        if let Some(function) = self.compare_helpers.get(ty) {
            return Ok(*function);
        }
        // An enum's `compare` is a function of its values.
        let callable = match (self.enum_method(ty, "compare"), ty) {
            (Some(function), _) => Some(Callable::Function(function)),
            (None, CType::Class(instance)) => self.method(self.class_of(*instance), "compare"),
            (None, _) => None,
        };
        let Some(callable) = callable else {
            return Err(CodegenError::new(
                "internal error: no `compare` method",
                span,
            ));
        };
        let pointer = self.pointer_type();
        let i64_type = self.context.i64_type();
        let function_type = i64_type.fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh("compare");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.compare_helpers.insert(ty.clone(), function);
        let ty = ty.clone();
        let (result, _) = self.with_function(function, Returns::Known(CType::Int), |this| {
            let llvm = this.llvm_type(&ty);
            let mut sides = Vec::new();
            for index in 0..2 {
                let slot = function
                    .get_nth_param(index)
                    .expect("two values")
                    .into_pointer_value();
                let value = Value {
                    value: this.builder.build_load(llvm, slot, "")?,
                    ty: ty.clone(),
                };
                sides.push(value);
            }
            let right = sides.pop().expect("right");
            let left = sides.pop().expect("left");
            // Both values are borrowed here: lent as they are where the
            // method borrows them (see borrow.rs), so a comparison inside a
            // map or a sort counts no references; counted otherwise.
            let order = match callable {
                Callable::Function(_) => {
                    this.call_function_borrowing(callable, vec![left, right], span)?
                }
                _ => this.call_borrowing(callable, left, vec![right], span)?,
            };
            // The sign, inline for a small `Int` (a call for a big one).
            let zero = this.small_int(0);
            let word = order.value.into_int_value();
            let above = this.int_compare(IntPredicate::SGT, word, zero)?;
            let below = this.int_compare(IntPredicate::SLT, word, zero)?;
            let above = this.builder.build_int_z_extend(above, i64_type, "")?;
            let below = this.builder.build_int_z_extend(below, i64_type, "")?;
            let sign = this.builder.build_int_sub(above, below, "")?;
            this.release(order.value, &CType::Int)?;
            this.builder.build_return(Some(&sign))?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }

    /// `bool equal(ptr left, ptr right)` for values of a type, comparing two
    /// borrowed values in memory as `==` does.
    pub(super) fn equality_function(
        &mut self,
        ty: &CType,
        span: Span,
    ) -> Result<FunctionValue<'ctx>> {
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

// ----- Maps, sets and pairs ---------------------------------------------------

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// An empty runtime map for these keys; `value` is `None` for a set.
    pub(super) fn new_map(
        &mut self,
        key: &CType,
        value: Option<&CType>,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        let key_info = self.type_info(key)?;
        let value_info = match value {
            Some(value) => self.type_info(value)?.into(),
            None => self.null().into(),
        };
        let compare = self.key_compare_function(key, span)?;
        self.call_runtime_value("destrier_map_new", &[key_info.into(), value_info, compare])
    }

    /// Comparison for keys.
    pub(super) fn key_compare_function(
        &mut self,
        ty: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        self.compare_function(ty, span)
    }

    /// A copy of `map` with an owned key and value moved in. The map is
    /// borrowed, or, when `take`, its reference moves in too and the runtime
    /// changes it in place if nothing else holds it.
    fn map_with(
        &mut self,
        map: BasicValueEnum<'ctx>,
        take: bool,
        key: Value<'ctx>,
        key_type: &CType,
        value: Option<(Value<'ctx>, &CType)>,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        let key = self.convert(key, key_type, span)?;
        let key_slot = self.entry_alloca(key_type)?;
        self.builder.build_store(key_slot, key)?;
        let value_slot = match value {
            Some((value, value_type)) => {
                let value = self.convert(value, value_type, span)?;
                let slot = self.entry_alloca(value_type)?;
                self.builder.build_store(slot, value)?;
                slot
            }
            None => self.null(),
        };
        let function = if take {
            "destrier_map_with_owned"
        } else {
            "destrier_map_with"
        };
        self.call_runtime_value(function, &[map, key_slot.into(), value_slot.into()])
    }

    /// The value slot for an owned key (released here), or null.
    fn map_find(
        &mut self,
        map: BasicValueEnum<'ctx>,
        key: Value<'ctx>,
        key_type: &CType,
        span: Span,
    ) -> Result<PointerValue<'ctx>> {
        let key = self.convert(key, key_type, span)?;
        let slot = self.entry_alloca(key_type)?;
        self.builder.build_store(slot, key)?;
        // Inside a `with`'s arguments, the lookup keeps where it found the
        // key, so that the `with` replaces the value without a second descent.
        let tracked = self.tracked_map_finds > 0;
        let found = if matches!(key_type, CType::Class(_)) {
            let function = self.class_find_function(key_type, tracked, span)?;
            self.builder
                .build_call(function, &[map.into(), slot.into()], "")?
                .try_as_basic_value()
                .basic()
                .expect("a pointer")
                .into_pointer_value()
        } else {
            let function = if tracked {
                "destrier_map_find_tracked"
            } else {
                "destrier_map_find"
            };
            self.call_runtime_value(function, &[map, slot.into()])?
                .into_pointer_value()
        };
        self.release(key, key_type)?;
        Ok(found)
    }

    /// `ptr find(ptr map, ptr key)` for a map with class keys: the value
    /// slot for the key, or null, like the runtime's `destrier_map_find`
    /// (`destrier_map_find_tracked` when `tracked`), with the class's
    /// `compare` inlined in the loop down the tree. The runtime can only
    /// call it through a pointer, once per node, which was most of the time
    /// of a lookup. The loop reads the runtime's `Map` and `MapNode` (see
    /// `MAP_ROOT` and the others).
    fn class_find_function(
        &mut self,
        ty: &CType,
        tracked: bool,
        span: Span,
    ) -> Result<FunctionValue<'ctx>> {
        if let Some(function) = self.class_find_helpers.get(&(ty.clone(), tracked)) {
            return Ok(*function);
        }
        let compare = match ty {
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                self.parts_compare_function(ty, span)?
            }
            _ => self.class_compare_function(ty, span)?,
        };
        let inline = Attribute::get_named_enum_kind_id("alwaysinline");
        let inline = self.context.create_enum_attribute(inline, 0);
        compare.add_attribute(AttributeLoc::Function, inline);
        // The `compare` method too, at its call in the helper (and not
        // everywhere it is called): the loop then reads the probe's fields
        // once, not at each node.
        for block in compare.get_basic_blocks() {
            let mut instruction = block.get_first_instruction();
            while let Some(current) = instruction {
                // Not the runtime's functions, which have no body here; the
                // method may not have its body yet.
                if let Ok(call) = CallSiteValue::try_from(current)
                    && call.get_called_fn_value().is_some_and(|callee| {
                        let name = callee.get_name().to_bytes();
                        callee != compare
                            && !name.starts_with(b"destrier")
                            && !name.starts_with(b"llvm.")
                    })
                {
                    call.add_attribute(AttributeLoc::Function, inline);
                }
                instruction = current.get_next_instruction();
            }
        }
        let context = self.context;
        let pointer = self.pointer_type();
        let i64_type = context.i64_type();
        let i8_type = context.i8_type();
        let function_type = pointer.fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh(if tracked { "find.tracked" } else { "find" });
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        self.class_find_helpers
            .insert((ty.clone(), tracked), function);
        let found_runtime = if tracked {
            Some(self.runtime("destrier_map_found"))
        } else {
            None
        };
        // The key's packed fields, when the class has them (`packed_key`).
        let leading = match self.leading_fields(ty) {
            Some((_, _, whole)) => Some((
                whole,
                self.type_info(ty)?,
                self.runtime("destrier_packed_key"),
            )),
            None => None,
        };
        let builder = context.create_builder();
        let entry = context.append_basic_block(function, "entry");
        let step = context.append_basic_block(function, "step");
        let compare_block = context.append_basic_block(function, "compare");
        let next = context.append_basic_block(function, "next");
        let done = context.append_basic_block(function, "done");
        let map = function.get_nth_param(0).expect("map").into_pointer_value();
        let key = function.get_nth_param(1).expect("key").into_pointer_value();
        // `Object`, `Map` and `MapNode` as runtime/collections.c declares them.
        let i16_type = context.i16_type();
        let i32_type = context.i32_type();
        let object = context.struct_type(&[i64_type.into(), pointer.into()], false);
        let map_struct = context.struct_type(
            &[
                object.into(),
                pointer.into(),
                pointer.into(),
                pointer.into(),
                pointer.into(),
                pointer.into(),
                i64_type.into(),
                i64_type.into(),
            ],
            false,
        );
        let node_struct = context.struct_type(
            &[
                object.into(),
                pointer.into(),
                i16_type.into(),
                i16_type.into(),
                i32_type.into(),
                pointer.into(),
                pointer.into(),
                i64_type.into(),
                i64_type.array_type(0).into(),
            ],
            false,
        );
        let map_field = |index: u32| -> Result<PointerValue<'ctx>> {
            Ok(builder.build_struct_gep(map_struct, map, index, "")?)
        };
        let node_field = |node: PointerValue<'ctx>, index: u32| -> Result<PointerValue<'ctx>> {
            Ok(builder.build_struct_gep(node_struct, node, index, "")?)
        };

        builder.position_at_end(entry);
        // Read before the counts (see `destrier_map_find_tracked`).
        let stamp = if tracked {
            let load = builder
                .build_load(i64_type, map_field(MAP_STAMP)?, "stamp")?
                .into_int_value();
            let instruction = load.as_instruction().expect("a load");
            instruction
                .set_atomic_ordering(AtomicOrdering::Acquire)
                .expect("an atomic load");
            instruction.set_alignment(8).expect("an aligned load");
            Some(load)
        } else {
            None
        };
        let root = builder
            .build_load(pointer, map_field(MAP_ROOT)?, "root")?
            .into_pointer_value();
        let packed = match leading {
            Some((whole, info, pack)) => {
                let slot = builder.build_alloca(i64_type, "word")?;
                builder.build_store(slot, i64_type.const_zero())?;
                let fits = builder
                    .build_call(pack, &[info.into(), key.into(), slot.into()], "")?
                    .try_as_basic_value()
                    .basic()
                    .expect("a count")
                    .into_int_value();
                let word = builder.build_load(i64_type, slot, "word")?.into_int_value();
                Some((whole, fits, word))
            }
            None => None,
        };
        builder.build_unconditional_branch(step)?;

        builder.position_at_end(step);
        let node = builder.build_phi(pointer, "node")?;
        let owned = builder.build_phi(context.bool_type(), "owned")?;
        node.add_incoming(&[(&root, entry)]);
        owned.add_incoming(&[(&context.bool_type().const_int(1, false), entry)]);
        let node_value = node.as_basic_value().into_pointer_value();
        let owned_value = owned.as_basic_value().into_int_value();
        let missing = builder.build_is_null(node_value, "")?;
        builder.build_conditional_branch(missing, done, compare_block)?;

        builder.position_at_end(compare_block);
        let owned_here = if tracked {
            let count = builder
                .build_load(i64_type, node_value, "count")?
                .into_int_value();
            let instruction = count.as_instruction().expect("a load");
            instruction
                .set_atomic_ordering(AtomicOrdering::Monotonic)
                .expect("an atomic load");
            instruction.set_alignment(8).expect("an aligned load");
            let alone = builder.build_int_compare(
                IntPredicate::EQ,
                count,
                i64_type.const_int(1, false),
                "",
            )?;
            builder.build_and(owned_value, alone, "")?
        } else {
            owned_value
        };
        // The memory is the slow part: each step waits for its node, then
        // for the key object the node points to. Ask for the nodes and keys
        // of the next steps now, so the waits overlap.
        let prefetch = self
            .module
            .get_function("llvm.prefetch.p0")
            .unwrap_or_else(|| {
                self.module.add_function(
                    "llvm.prefetch.p0",
                    context.void_type().fn_type(
                        &[
                            pointer.into(),
                            i32_type.into(),
                            i32_type.into(),
                            i32_type.into(),
                        ],
                        false,
                    ),
                    None,
                )
            });
        let fetch = |address: PointerValue<'ctx>| -> Result<()> {
            builder.build_call(
                prefetch,
                &[
                    address.into(),
                    i32_type.const_zero().into(),
                    i32_type.const_int(3, false).into(),
                    i32_type.const_int(1, false).into(),
                ],
                "",
            )?;
            Ok(())
        };
        let mut children = Vec::new();
        for side in [NODE_LEFT, NODE_RIGHT] {
            children.push(
                builder
                    .build_load(pointer, node_field(node_value, side)?, "")?
                    .into_pointer_value(),
            );
        }
        for &child in &children {
            // A missing child: its parent's fields are read instead.
            let none = builder.build_is_null(child, "")?;
            let child = builder
                .build_select(none, node_value, child, "")?
                .into_pointer_value();
            // Packed keys are not read on the way.
            if packed.is_none() {
                let child_key = builder
                    .build_load(pointer, node_field(child, NODE_ENTRY)?, "")?
                    .into_pointer_value();
                fetch(child_key)?;
            }
            for below in [NODE_LEFT, NODE_RIGHT] {
                let grandchild = builder
                    .build_load(pointer, node_field(child, below)?, "")?
                    .into_pointer_value();
                fetch(grandchild)?;
            }
        }
        let mut below_from = Vec::new();
        let mut done_from = vec![step];
        if let Some((whole, fits, word)) = packed {
            let quick = context.append_basic_block(function, "quick");
            let same = context.append_basic_block(function, "same");
            let full = context.append_basic_block(function, "full");
            let length = builder
                .build_load(i32_type, node_field(node_value, NODE_KEY_LENGTH)?, "")?
                .into_int_value();
            let length = builder.build_int_z_extend(length, i64_type, "")?;
            let both = builder.build_and(length, fits, "")?;
            let both = builder.build_int_compare(
                IntPredicate::EQ,
                both,
                i64_type.const_int(1, false),
                "",
            )?;
            builder.build_conditional_branch(both, quick, full)?;
            builder.position_at_end(quick);
            let other = builder
                .build_load(i64_type, node_field(node_value, NODE_KEY_WORD)?, "")?
                .into_int_value();
            let below = builder.build_int_compare(IntPredicate::ULT, word, other, "")?;
            below_from.push((below, quick));
            let equal = builder.build_int_compare(IntPredicate::EQ, word, other, "")?;
            builder.build_conditional_branch(equal, same, next)?;
            builder.position_at_end(same);
            if whole {
                builder.build_unconditional_branch(done)?;
                done_from.push(same);
            } else {
                builder.build_unconditional_branch(full)?;
            }
            builder.position_at_end(full);
        }
        let compared = builder.get_insert_block().expect("a block");
        let node_entry = node_field(node_value, NODE_ENTRY)?;
        let order = builder
            .build_call(compare, &[key.into(), node_entry.into()], "order")?
            .try_as_basic_value()
            .basic()
            .expect("an Int")
            .into_int_value();
        let equal =
            builder.build_int_compare(IntPredicate::EQ, order, i64_type.const_zero(), "")?;
        let below =
            builder.build_int_compare(IntPredicate::SLT, order, i64_type.const_zero(), "")?;
        below_from.push((below, compared));
        done_from.push(compared);
        builder.build_conditional_branch(equal, done, next)?;

        builder.position_at_end(next);
        let below = builder.build_phi(context.bool_type(), "below")?;
        for (value, block) in &below_from {
            below.add_incoming(&[(value, *block)]);
        }
        let below = below.as_basic_value().into_int_value();
        let child = builder.build_select(below, children[0], children[1], "child")?;
        node.add_incoming(&[(&child, next)]);
        owned.add_incoming(&[(&owned_here, next)]);
        builder.build_unconditional_branch(step)?;

        builder.position_at_end(done);
        let found = builder.build_phi(pointer, "found")?;
        let found_owned = builder.build_phi(context.bool_type(), "found.owned")?;
        for &block in &done_from {
            found.add_incoming(&[(&node_value, block)]);
            let owned = if block == step {
                owned_value
            } else {
                owned_here
            };
            found_owned.add_incoming(&[(&owned, block)]);
        }
        let found = found.as_basic_value().into_pointer_value();
        let result = match stamp {
            Some(stamp) => builder
                .build_call(
                    found_runtime.expect("declared when tracked"),
                    &[
                        map.into(),
                        found.into(),
                        stamp.into(),
                        found_owned.as_basic_value().into_int_value().into(),
                    ],
                    "",
                )?
                .try_as_basic_value()
                .basic()
                .expect("a pointer"),
            None => {
                // The value follows the key, a class pointer, at 8 bytes
                // (`value_offset` in the runtime).
                // SAFETY: the value slot inside the found node's entry.
                let slot = unsafe {
                    builder.build_in_bounds_gep(
                        i8_type,
                        node_field(found, NODE_ENTRY)?,
                        &[i64_type.const_int(8, false)],
                        "",
                    )?
                };
                let missing = builder.build_is_null(found, "")?;
                builder.build_select(missing, pointer.const_null(), slot, "")?
            }
        };
        builder.build_return(Some(&result))?;
        Ok(function)
    }

    /// Whether a runtime pointer is not null.
    fn is_found(&self, pointer: PointerValue<'ctx>) -> Result<IntValue<'ctx>> {
        Ok(self.builder.build_is_not_null(pointer, "")?)
    }

    /// `Map(key -> value, ...)` and `Set(item, ...)`.
    pub(super) fn lower_collection_of(
        &mut self,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Value<'ctx>> {
        let checked = self.checked.expression_types.get(&span).cloned();
        let ty = checked.as_ref().and_then(|ty| self.concretize(ty));
        let (key_type, value_type) = match &ty {
            Some(CType::Map(key, value)) => ((**key).clone(), Some((**value).clone())),
            Some(CType::Set(item)) => ((**item).clone(), None),
            _ => {
                return Err(CodegenError::new(
                    format!("code generation cannot pick concrete types for this `{name}`"),
                    span,
                ));
            }
        };
        let ty = ty.expect("matched above");
        // Keys of an empty literal are never compared.
        let compare_key = if matches!(key_type, CType::Never) {
            CType::Int
        } else {
            key_type.clone()
        };
        let mut map = self.new_map(&compare_key, value_type.as_ref(), span)?;
        for argument in arguments {
            self.push_scope();
            self.hold(map, &ty);
            let item = self.lower(&argument.value)?;
            self.end_hold();
            if item.ty == CType::Never {
                self.release(map, &ty)?;
                return Ok(item);
            }
            let next = match &value_type {
                Some(value_type) => {
                    let CType::Class(instance) = item.ty else {
                        return Err(CodegenError::new(
                            "internal error: a map entry is a pair",
                            argument.value.span,
                        ));
                    };
                    let (first, second) = self.pair_fields(instance, item.value)?;
                    self.map_with(
                        map,
                        true,
                        first,
                        &key_type,
                        Some((second, value_type)),
                        span,
                    )?
                }
                None => self.map_with(map, true, item, &key_type, None, span)?,
            };
            map = next;
        }
        Ok(Value { value: map, ty })
    }

    /// The fields of an owned pair object, retained, releasing the pair.
    pub(super) fn pair_fields(
        &mut self,
        instance: usize,
        pair: BasicValueEnum<'ctx>,
    ) -> Result<(Value<'ctx>, Value<'ctx>)> {
        let layout = self.instances[instance].llvm;
        let fields = self.instances[instance].fields.clone();
        let object = pair.into_pointer_value();
        let first = self.load_field(layout, object, 2)?;
        let second = self.load_field(layout, object, 3)?;
        self.retain(first, &fields[0])?;
        self.retain(second, &fields[1])?;
        self.release(pair, &CType::Class(instance))?;
        Ok((
            Value {
                value: first,
                ty: fields[0].clone(),
            },
            Value {
                value: second,
                ty: fields[1].clone(),
            },
        ))
    }

    /// Whether a key of this type can be shown: a class or an enum needs a
    /// `to_string` for that, and none to be a key.
    fn has_text(&mut self, ty: &CType) -> bool {
        match ty {
            CType::List(item) | CType::Set(item) | CType::Optional(item) => self.has_text(item),
            CType::Map(key, value) => self.has_text(key) && self.has_text(value),
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                let fields = self.instances[*instance].fields.clone();
                fields.iter().all(|field| self.has_text(field))
            }
            CType::Class(instance) => {
                self.method(self.class_of(*instance), "to_string").is_some()
                    || self.enum_method(ty, "to_string").is_some()
                    || self.has_exposed(ty, "to_string")
            }
            CType::Dynamic(shape) => {
                self.enum_method(ty, "to_string").is_some()
                    || self.dynamic_method(*shape, "to_string").is_some()
            }
            _ => true,
        }
    }

    /// `map[key]`: the value (retained) or a `KeyError` failure. Takes the
    /// map borrowed and the key owned.
    pub(super) fn map_index(
        &mut self,
        map: &Value<'ctx>,
        key: Value<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let CType::Map(key_type, value_type) = map.ty.clone() else {
            unreachable!("checked index on a map")
        };
        let instance = self
            .default_instance(self.key_error)
            .expect("KeyError has concrete fields");
        let ty = CType::fallible((*value_type).clone(), CType::Class(instance));
        // The key's text is made only when it is missing.
        let key_copy = key.clone();
        self.retain(key_copy.value, &key_copy.ty)?;
        let slot = self.map_find(map.value, key, &key_type, span)?;
        let found = self.is_found(slot)?;
        let good = self.append_block("key.found");
        let bad = self.append_block("key.missing");
        let merge = self.append_block("key.end");
        self.builder.build_conditional_branch(found, good, bad)?;
        self.builder.position_at_end(good);
        self.release(key_copy.value, &key_copy.ty)?;
        let item = self
            .builder
            .build_load(self.llvm_type(&value_type), slot, "")?;
        self.retain(item, &value_type)?;
        let good_value = self.success(item, &ty)?;
        let good_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(bad);
        let text = if self.has_text(&key_copy.ty) {
            self.text_of(key_copy, span)?
        } else {
            self.release(key_copy.value, &key_copy.ty)?;
            Value {
                value: self
                    .string_literal("this one (its type has no `to_string`)")
                    .into(),
                ty: CType::String,
            }
        };
        let error = self.build_object(instance, vec![text], span)?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        self.builder.build_unconditional_branch(merge)?;
        self.builder.position_at_end(merge);
        let phi = self.builder.build_phi(self.llvm_type(&ty), "")?;
        phi.add_incoming(&[(&good_value, good_end), (&bad_value, bad_end)]);
        Ok(Value {
            value: phi.as_basic_value(),
            ty,
        })
    }

    /// Methods of `Map` (borrowed receiver).
    fn map_method(
        &mut self,
        receiver: &Value<'ctx>,
        key_type: &CType,
        value_type: &CType,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let map = receiver.value;
        let map_type = receiver.ty.clone();
        let value = match name {
            "length" | "is_empty" => self.collection_size(map, name)?,
            "get" | "contains_key" => {
                let Some(values) =
                    self.arguments_of(&["key"], std::slice::from_ref(key_type), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let slot = self.map_find(map, values[0].clone(), key_type, span)?;
                let found = self.is_found(slot)?;
                if name == "contains_key" {
                    Value {
                        value: found.into(),
                        ty: CType::Bool,
                    }
                } else {
                    self.optional_from_slot(found, slot, value_type, span)?
                }
            }
            "with" => {
                // Taken before the arguments, whose own calls set it again.
                let consumed = self.consumable_receiver.take();
                self.tracked_map_finds += 1;
                let values = self.arguments_of(
                    &["key", "value"],
                    &[key_type.clone(), value_type.clone()],
                    arguments,
                    span,
                );
                self.tracked_map_finds -= 1;
                let Some(values) = values? else {
                    return Ok(Some(self.never_value()));
                };
                self.give_up_field(&consumed)?;
                let result = self.map_with(
                    map,
                    consumed.is_some(),
                    values[0].clone(),
                    key_type,
                    Some((values[1].clone(), value_type)),
                    span,
                )?;
                self.receiver_taken(consumed);
                Value {
                    value: result,
                    ty: map_type,
                }
            }
            "without" => {
                let consumed = self.consumable_receiver.take();
                let Some(values) =
                    self.arguments_of(&["key"], std::slice::from_ref(key_type), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let take = consumed.is_some();
                self.give_up_field(&consumed)?;
                let result = self.collection_without(
                    map,
                    take,
                    &map_type,
                    values[0].clone(),
                    key_type,
                    span,
                )?;
                self.receiver_taken(consumed);
                result
            }
            "with_all" => {
                let Some(values) = self.arguments_of(
                    &["other"],
                    std::slice::from_ref(&map_type),
                    arguments,
                    span,
                )?
                else {
                    return Ok(Some(self.never_value()));
                };
                self.collection_combine(map, &map_type, values[0].clone(), None, span)?
            }
            "keys" | "values" => {
                let keys = self.flag(name == "keys");
                let element = if name == "keys" { key_type } else { value_type };
                Value {
                    value: self.call_runtime_value("destrier_map_list", &[map, keys])?,
                    ty: CType::List(Rc::new(element.clone())),
                }
            }
            "entries" => {
                let checked = self.checked.expression_types.get(&span).cloned();
                let ty = checked.as_ref().and_then(|ty| self.concretize(ty));
                let Some(CType::List(pair)) = ty else {
                    return Err(CodegenError::new(
                        "code generation cannot pick concrete types for these entries",
                        span,
                    ));
                };
                let CType::Class(instance) = *pair else {
                    return Err(CodegenError::new("internal error: entries are pairs", span));
                };
                let info = self.type_info(&CType::Class(instance))?;
                let builder = self.pair_builder(instance, [key_type, value_type], span)?;
                let entries = self.call_runtime_value(
                    "destrier_map_entries",
                    &[
                        map,
                        info.into(),
                        builder.as_global_value().as_pointer_value().into(),
                    ],
                )?;
                Value {
                    value: entries,
                    ty: CType::List(pair.clone()),
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    /// Methods of `Set` (borrowed receiver).
    fn set_method(
        &mut self,
        receiver: &Value<'ctx>,
        item_type: &CType,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let set = receiver.value;
        let set_type = receiver.ty.clone();
        let value = match name {
            "length" | "is_empty" => self.collection_size(set, name)?,
            "contains" => {
                let Some(values) =
                    self.arguments_of(&["item"], std::slice::from_ref(item_type), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let slot = self.map_find(set, values[0].clone(), item_type, span)?;
                Value {
                    value: self.is_found(slot)?.into(),
                    ty: CType::Bool,
                }
            }
            "with" => {
                let consumed = self.consumable_receiver.take();
                let Some(values) =
                    self.arguments_of(&["item"], std::slice::from_ref(item_type), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let take = consumed.is_some();
                self.give_up_field(&consumed)?;
                let value = self.map_with(set, take, values[0].clone(), item_type, None, span)?;
                self.receiver_taken(consumed);
                Value {
                    value,
                    ty: set_type,
                }
            }
            "without" => {
                let consumed = self.consumable_receiver.take();
                let Some(values) =
                    self.arguments_of(&["item"], std::slice::from_ref(item_type), arguments, span)?
                else {
                    return Ok(Some(self.never_value()));
                };
                let take = consumed.is_some();
                self.give_up_field(&consumed)?;
                let result = self.collection_without(
                    set,
                    take,
                    &set_type,
                    values[0].clone(),
                    item_type,
                    span,
                )?;
                self.receiver_taken(consumed);
                result
            }
            "union" | "intersection" | "difference" => {
                let Some(values) = self.arguments_of(
                    &["other"],
                    std::slice::from_ref(&set_type),
                    arguments,
                    span,
                )?
                else {
                    return Ok(Some(self.never_value()));
                };
                let filter = match name {
                    "union" => None,
                    "intersection" => Some(true),
                    _ => Some(false),
                };
                self.collection_combine(set, &set_type, values[0].clone(), filter, span)?
            }
            "to_list" => Value {
                value: self.call_runtime_value("destrier_map_list", &[set, self.flag(true)])?,
                ty: CType::List(Rc::new(item_type.clone())),
            },
            _ => return Ok(None),
        };
        Ok(Some(value))
    }

    fn collection_size(&mut self, map: BasicValueEnum<'ctx>, name: &str) -> Result<Value<'ctx>> {
        let length = self
            .call_runtime_value("destrier_map_length", &[map])?
            .into_int_value();
        Ok(if name == "length" {
            Value {
                value: self.int_from_count(length)?.into(),
                ty: CType::Int,
            }
        } else {
            Value {
                value: self
                    .builder
                    .build_int_compare(
                        IntPredicate::EQ,
                        length,
                        self.context.i64_type().const_zero(),
                        "",
                    )?
                    .into(),
                ty: CType::Bool,
            }
        })
    }

    fn collection_without(
        &mut self,
        map: BasicValueEnum<'ctx>,
        take: bool,
        map_type: &CType,
        key: Value<'ctx>,
        key_type: &CType,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let key = self.convert(key, key_type, span)?;
        let slot = self.entry_alloca(key_type)?;
        self.builder.build_store(slot, key)?;
        let function = if take {
            "destrier_map_without_owned"
        } else {
            "destrier_map_without"
        };
        let result = self.call_runtime_value(function, &[map, slot.into()])?;
        self.release(key, key_type)?;
        Ok(Value {
            value: result,
            ty: map_type.clone(),
        })
    }

    /// `with_all` and `union` (`filter` none), `intersection` (keep keys in
    /// the other) and `difference` (keep keys not in it). Takes `other` owned.
    fn collection_combine(
        &mut self,
        map: BasicValueEnum<'ctx>,
        map_type: &CType,
        other: Value<'ctx>,
        filter: Option<bool>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let other_value = self.same_collection(other, map_type, span)?;
        let result = match filter {
            None => self.call_runtime_value("destrier_map_with_all", &[map, other_value])?,
            Some(keep) => self.call_runtime_value(
                "destrier_map_filter_keys",
                &[map, other_value, self.flag(keep)],
            )?,
        };
        self.release(other_value, map_type)?;
        Ok(Value {
            value: result,
            ty: map_type.clone(),
        })
    }

    /// An owned map or set as the receiver's type: an empty literal's has no
    /// key type of its own.
    fn same_collection(
        &mut self,
        value: Value<'ctx>,
        ty: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        if value.ty == *ty {
            return Ok(value.value);
        }
        self.convert(value, ty, span)
    }

    /// An empty map or set converted to a typed one: a new empty one, since
    /// the runtime map knows how to compare its keys.
    pub(super) fn retype_empty_collection(
        &mut self,
        value: Value<'ctx>,
        target: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        let empty = match target {
            CType::Map(key, value_type) => self.new_map(key, Some(value_type), span)?,
            CType::Set(item) => self.new_map(item, None, span)?,
            _ => unreachable!("only maps and sets are retyped"),
        };
        self.release(value.value, &value.ty)?;
        Ok(empty)
    }

    /// `T?` from a value slot the runtime found, or null.
    pub(super) fn optional_from_slot(
        &mut self,
        found: IntValue<'ctx>,
        slot: PointerValue<'ctx>,
        element: &CType,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let ty = CType::optional(element.clone());
        let present_block = self.append_block("slot.present");
        let absent_block = self.append_block("slot.absent");
        let merge = self.append_block("slot.end");
        self.builder
            .build_conditional_branch(found, present_block, absent_block)?;
        self.builder.position_at_end(present_block);
        let item = self.builder.build_load(self.llvm_type(element), slot, "")?;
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

    /// `void build(ptr first, ptr second, ptr out)`: a pair object from two
    /// owned values in memory, for the runtime.
    pub(super) fn pair_builder(
        &mut self,
        instance: usize,
        given: [&CType; 2],
        span: Span,
    ) -> Result<FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let function_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh("pair");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let fields = self.instances[instance].fields.clone();
        // Of a list that holds nothing, the builder is never called.
        let given = [0, 1].map(|index| match given[index] {
            CType::Never => fields[index].clone(),
            ty => ty.clone(),
        });
        let (result, _) = self.with_function(function, Returns::Known(CType::Unit), |this| {
            let first = function
                .get_nth_param(0)
                .expect("first")
                .into_pointer_value();
            let second = function
                .get_nth_param(1)
                .expect("second")
                .into_pointer_value();
            let out = function.get_nth_param(2).expect("out").into_pointer_value();
            let mut parts = Vec::new();
            for ((pointer, given), field) in [first, second].into_iter().zip(&given).zip(&fields) {
                let value = Value {
                    value: this
                        .builder
                        .build_load(this.llvm_type(given), pointer, "")?,
                    ty: given.clone(),
                };
                parts.push(Value {
                    value: this.convert(value, field, span)?,
                    ty: field.clone(),
                });
            }
            let pair = this.build_object(instance, parts, span)?;
            this.builder.build_store(out, pair.value)?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }

    /// A function `(item: *E, out: *T) -> i64` for `destrier_list_present`:
    /// when the list item (an optional or a fallible `element`) is there, it
    /// stores its value, retained, at `out` and gives 1; otherwise 0.
    /// `none` and `failure` say what is taken off the item.
    fn item_taker(
        &mut self,
        element: &CType,
        inner: &CType,
        none: bool,
        failure: bool,
    ) -> Result<FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let i64_type = self.context.i64_type();
        let function_type = i64_type.fn_type(&[pointer.into(), pointer.into()], false);
        let name = self.fresh("take");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let element = element.clone();
        let inner = inner.clone();
        let (result, _) = self.with_function(function, Returns::Known(CType::Unit), |this| {
            let item = function
                .get_nth_param(0)
                .expect("item")
                .into_pointer_value();
            let out = function.get_nth_param(1).expect("out").into_pointer_value();
            let value = this
                .builder
                .build_load(this.llvm_type(&element), item, "")?;
            let present = this.is_present(value, &element)?;
            let keep = this.append_block("take.present");
            let skip = this.append_block("take.absent");
            this.builder.build_conditional_branch(present, keep, skip)?;
            this.builder.position_at_end(keep);
            let part = this.strip(value, &element, none, failure)?;
            this.retain(part.value, &inner)?;
            this.builder.build_store(out, part.value)?;
            this.builder
                .build_return(Some(&i64_type.const_int(1, false)))?;
            this.builder.position_at_end(skip);
            this.builder.build_return(Some(&i64_type.const_zero()))?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }

    /// `to_set` on a list of keys, and `to_map` on a list of pairs.
    fn collected(
        &mut self,
        items: &Value<'ctx>,
        element: &CType,
        name: &str,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let checked = self.checked.expression_types.get(&span).cloned();
        let ty = checked
            .as_ref()
            .and_then(|ty| self.concretize(ty))
            .ok_or_else(|| {
                CodegenError::new(format!("code generation cannot type this `{name}`"), span)
            })?;
        let add_all = match items.ty {
            CType::Generator(_) => "destrier_map_from_generator",
            _ => "destrier_map_from_list",
        };
        let result = match (&ty, element) {
            (CType::Set(item), _) => {
                let item = if matches!(**item, CType::Never) {
                    CType::Int
                } else {
                    (**item).clone()
                };
                let empty = self.new_map(&item, None, span)?;
                let converter = if item == *element || *element == CType::Never {
                    self.null().into()
                } else {
                    let converter = self.key_converter(element, &item)?;
                    converter.as_global_value().as_pointer_value().into()
                };
                self.call_runtime_value(add_all, &[empty, items.value, converter])?
            }
            (CType::Map(key, value), CType::Class(instance)) => {
                let empty = self.new_map(key, Some(value), span)?;
                let splitter = self.pair_splitter(*instance, key, value)?;
                self.call_runtime_value(
                    add_all,
                    &[
                        empty,
                        items.value,
                        splitter.as_global_value().as_pointer_value().into(),
                    ],
                )?
            }
            (CType::Map(key, value), _) => {
                // An empty list literal.
                let key = if matches!(**key, CType::Never) {
                    CType::Int
                } else {
                    (**key).clone()
                };
                self.new_map(&key, Some(value), span)?
            }
            _ => unreachable!("checked collection type"),
        };
        Ok(Value { value: result, ty })
    }

    /// `void split(ptr item, ptr key_out, ptr value_out)` for a set: a
    /// borrowed item in memory, retained and converted to the set's type.
    fn key_converter(&mut self, element: &CType, key: &CType) -> Result<FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let function_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh("split");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let (element, key) = (element.clone(), key.clone());
        let (result, _) = self.with_function(function, Returns::Known(CType::Unit), |this| {
            let item = function
                .get_nth_param(0)
                .expect("item")
                .into_pointer_value();
            let key_out = function.get_nth_param(1).expect("key").into_pointer_value();
            let item = this
                .builder
                .build_load(this.llvm_type(&element), item, "")?;
            this.retain(item, &element)?;
            let item = Value {
                value: item,
                ty: element,
            };
            let converted = this.convert(item, &key, Span::default())?;
            this.builder.build_store(key_out, converted)?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }

    /// `void split(ptr pair, ptr key_out, ptr value_out)`: the fields of a
    /// borrowed pair in memory, retained and converted to the map's types.
    fn pair_splitter(
        &mut self,
        instance: usize,
        key: &CType,
        value: &CType,
    ) -> Result<FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let function_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh("split");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let key = key.clone();
        let value = value.clone();
        let (result, _) = self.with_function(function, Returns::Known(CType::Unit), |this| {
            let pair = function
                .get_nth_param(0)
                .expect("pair")
                .into_pointer_value();
            let key_out = function.get_nth_param(1).expect("key").into_pointer_value();
            let value_out = function
                .get_nth_param(2)
                .expect("value")
                .into_pointer_value();
            let object = this.builder.build_load(this.pointer_type(), pair, "")?;
            this.retain(object, &CType::Class(instance))?;
            let (first, second) = this.pair_fields(instance, object)?;
            let first = this.convert(first, &key, Span::default())?;
            let second = this.convert(second, &value, Span::default())?;
            this.builder.build_store(key_out, first)?;
            this.builder.build_store(value_out, second)?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        let _: () = result;
        Ok(function)
    }
}

// ----- Lists, maps, sets and pairs as text ------------------------------------

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// Whether a class instance is the built-in `Pair<A, B>`.
    pub(super) fn is_pair_instance(&self, instance: usize) -> bool {
        self.checked.types.is_pair(self.class_of(instance))
    }

    /// `to_string()` of an owned list, map, set or pair, or `None` for other
    /// values. Items are shown as they are written in Destrier: strings
    /// quoted, absent items as `none`.
    pub(super) fn container_text(
        &mut self,
        value: &Value<'ctx>,
        span: Span,
    ) -> Result<Option<BasicValueEnum<'ctx>>> {
        let text = match &value.ty {
            CType::List(item) => {
                let item = (**item).clone();
                let function = self.text_function(&item, span)?;
                self.call_runtime_value("destrier_list_text", &[value.value, function])?
            }
            CType::Map(key, item) => {
                let (key, item) = ((**key).clone(), (**item).clone());
                let key_function = self.text_function(&key, span)?;
                let value_function = self.text_function(&item, span)?;
                self.call_runtime_value(
                    "destrier_map_text",
                    &[value.value, key_function, value_function],
                )?
            }
            CType::Set(item) => {
                let item = (**item).clone();
                let function = self.text_function(&item, span)?;
                self.call_runtime_value(
                    "destrier_map_text",
                    &[value.value, function, self.null().into()],
                )?
            }
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                let (first, second) = self.pair_fields(*instance, value.value)?;
                let first = self.display_of(first, true, span)?;
                let second = self.display_of(second, true, span)?;
                let arrow = self.string_literal(" -> ");
                let start =
                    self.call_runtime_value("destrier_string_concat", &[first, arrow.into()])?;
                self.release(first, &CType::String)?;
                let text = self.call_runtime_value("destrier_string_concat", &[start, second])?;
                self.release(start, &CType::String)?;
                self.release(second, &CType::String)?;
                // `pair_fields` released the pair.
                return Ok(Some(text));
            }
            _ => return Ok(None),
        };
        self.release(value.value, &value.ty)?;
        Ok(Some(text))
    }

    /// The text of an owned item inside a list, map, set or pair.
    fn display_of(
        &mut self,
        value: Value<'ctx>,
        inside_pair: bool,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        match value.ty.clone() {
            CType::String => {
                let text = self.call_runtime_value("destrier_string_quote", &[value.value])?;
                self.release(value.value, &value.ty)?;
                Ok(text)
            }
            CType::Optional(inner) => {
                let present = self.is_present(value.value, &value.ty)?;
                let present_block = self.append_block("display.present");
                let absent_block = self.append_block("display.absent");
                let merge = self.append_block("display.end");
                self.builder
                    .build_conditional_branch(present, present_block, absent_block)?;
                self.builder.position_at_end(present_block);
                let item = self.strip(value.value, &value.ty, true, false)?;
                let shown = self.display_of(item, inside_pair, span)?;
                let present_end = self.current_block();
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(absent_block);
                let none: BasicValueEnum<'ctx> = self.string_literal("none").into();
                self.builder.build_unconditional_branch(merge)?;
                self.builder.position_at_end(merge);
                let phi = self.builder.build_phi(self.pointer_type(), "")?;
                phi.add_incoming(&[(&shown, present_end), (&none, absent_block)]);
                let _ = inner;
                Ok(phi.as_basic_value())
            }
            CType::Class(instance) if inside_pair && self.is_pair_instance(instance) => {
                let text = self.text_of(value, span)?.value;
                let open = self.string_literal("(");
                let close = self.string_literal(")");
                let start =
                    self.call_runtime_value("destrier_string_concat", &[open.into(), text])?;
                self.release(text, &CType::String)?;
                let whole =
                    self.call_runtime_value("destrier_string_concat", &[start, close.into()])?;
                self.release(start, &CType::String)?;
                Ok(whole)
            }
            _ => Ok(self.text_of(value, span)?.value),
        }
    }

    /// `String *text(ptr slot)` showing one borrowed item of a type, as a
    /// pointer for the runtime.
    pub(super) fn text_function(&mut self, ty: &CType, span: Span) -> Result<BasicValueEnum<'ctx>> {
        if matches!(ty, CType::Never) {
            // Items of an empty literal: never called.
            return self.text_function(&CType::Int, span);
        }
        let function = match self.text_helpers.get(ty) {
            Some(function) => *function,
            None => {
                let pointer = self.pointer_type();
                let function_type = pointer.fn_type(&[pointer.into()], false);
                let name = self.fresh("text");
                let function =
                    self.module
                        .add_function(&name, function_type, Some(Linkage::Private));
                self.text_helpers.insert(ty.clone(), function);
                let ty = ty.clone();
                let (result, _) =
                    self.with_function(function, Returns::Known(CType::String), |this| {
                        let slot = function
                            .get_nth_param(0)
                            .expect("slot")
                            .into_pointer_value();
                        let llvm = this.llvm_type(&ty);
                        let item = this.builder.build_load(llvm, slot, "")?;
                        this.retain(item, &ty)?;
                        let text = this.display_of(
                            Value {
                                value: item,
                                ty: ty.clone(),
                            },
                            false,
                            span,
                        )?;
                        this.builder.build_return(Some(&text))?;
                        Ok(())
                    })?;
                let _: () = result;
                function
            }
        };
        Ok(function.as_global_value().as_pointer_value().into())
    }
}
