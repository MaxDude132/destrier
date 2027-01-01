//! Files, programs, the clock and the rest of the machine: the `files`, `system`, `updates`, `time` and `random` modules.

use crate::codegen::types::CType;
use crate::codegen::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use crate::types::Type;
use std::rc::Rc;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn machine_built_in(
        &mut self,
        name: &str,
        values: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let unit = Value {
            value: self.unit_value(),
            ty: CType::Unit,
        };
        Ok(match name {
            "read_file" => {
                let path = values[0].clone();
                let slot = self.entry_alloca(&CType::String)?;
                let contents = self
                    .call_runtime_value("destrier_read_file", &[path.value, slot.into()])?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(contents, "")?;
                self.file_result(path, CType::String, contents.into(), failed, slot, span)?
            }
            "file_facts" => {
                let path = values[0].clone();
                let slot = self.entry_alloca(&CType::String)?;
                let facts = self
                    .call_runtime_value("destrier_file_facts", &[path.value, slot.into()])?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(facts, "")?;
                self.file_result(path, CType::String, facts.into(), failed, slot, span)?
            }
            "file_part" => {
                let [path, start, count] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let slot = self.entry_alloca(&CType::String)?;
                let part = self
                    .call_runtime_value(
                        "destrier_file_part",
                        &[path.value, start.value, count.value, slot.into()],
                    )?
                    .into_pointer_value();
                self.release(start.value, &CType::Int)?;
                self.release(count.value, &CType::Int)?;
                let failed = self.builder.build_is_null(part, "")?;
                self.file_result(path, CType::Bytes, part.into(), failed, slot, span)?
            }
            "file_mode" => {
                let path = values[0].clone();
                let mode = values[1].clone();
                let message = self
                    .call_runtime_value("destrier_file_mode", &[path.value, mode.value])?
                    .into_pointer_value();
                self.release(mode.value, &CType::Int)?;
                let failed = self.builder.build_is_not_null(message, "")?;
                let slot = self.entry_alloca(&CType::String)?;
                self.builder.build_store(slot, message)?;
                self.file_result(path, CType::Unit, self.unit_value(), failed, slot, span)?
            }
            "input_bytes" | "system_fact" => {
                let number = values.into_iter().next().expect("a number");
                let (function, ty) = if name == "input_bytes" {
                    ("destrier_input_bytes", CType::Bytes)
                } else {
                    ("destrier_system_fact", CType::String)
                };
                let result = self.call_runtime_value(function, &[number.value])?;
                self.release(number.value, &CType::Int)?;
                Value { value: result, ty }
            }
            "output_bytes" => {
                let contents = values.into_iter().next().expect("the contents");
                self.call_runtime("destrier_output_bytes", &[contents.value])?;
                self.release(contents.value, &CType::Bytes)?;
                unit
            }
            "copy_file" | "move_file" => {
                let path = values[0].clone();
                let to = values[1].clone();
                let function = if name == "copy_file" {
                    "destrier_copy_file"
                } else {
                    "destrier_move_file"
                };
                let message = self
                    .call_runtime_value(function, &[path.value, to.value])?
                    .into_pointer_value();
                self.release(to.value, &CType::String)?;
                let failed = self.builder.build_is_not_null(message, "")?;
                let slot = self.entry_alloca(&CType::String)?;
                self.builder.build_store(slot, message)?;
                self.file_result(path, CType::Unit, self.unit_value(), failed, slot, span)?
            }
            "read_bytes" => {
                let path = values[0].clone();
                let slot = self.entry_alloca(&CType::String)?;
                let contents = self
                    .call_runtime_value("destrier_read_bytes", &[path.value, slot.into()])?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(contents, "")?;
                self.file_result(path, CType::Bytes, contents.into(), failed, slot, span)?
            }
            "list_folder" => {
                let path = values[0].clone();
                let slot = self.entry_alloca(&CType::String)?;
                let info = self.type_info(&CType::String)?;
                let names = self
                    .call_runtime_value(
                        "destrier_list_folder",
                        &[path.value, info.into(), slot.into()],
                    )?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(names, "")?;
                let ty = CType::List(Rc::new(CType::String));
                self.file_result(path, ty, names.into(), failed, slot, span)?
            }
            "now" => {
                let nanoseconds = self.call_runtime_value("destrier_now", &[])?;
                // By name, not by the call's type: generated code may wrap
                // the call in another with the same span (a database
                // value's encoding).
                let class = self
                    .checked
                    .types
                    .classes
                    .iter()
                    .position(|class| class.name == "time.Instant")
                    .expect("`now` comes from the time module");
                let ty = self
                    .concretize(&Type::Class(class))
                    .expect("Instant is concrete");
                let CType::Class(instant) = ty.clone() else {
                    unreachable!("now gives an Instant")
                };
                self.build_object(
                    instant,
                    vec![Value {
                        value: nanoseconds,
                        ty: CType::Int,
                    }],
                    span,
                )?
            }
            "process_start" => {
                let [request] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                let result = self.call_runtime_value("destrier_process_start", &[request.value])?;
                self.release(request.value, &CType::String)?;
                Value {
                    value: result,
                    ty: CType::String,
                }
            }
            "update_run" => {
                let [operation, path] =
                    <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let result =
                    self.call_runtime_value("destrier_update_run", &[operation.value, path.value])?;
                self.release(operation.value, &CType::String)?;
                self.release(path.value, &CType::String)?;
                Value {
                    value: result,
                    ty: CType::String,
                }
            }
            "process_control" => {
                let [number, operation, text] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let result = self.call_runtime_value(
                    "destrier_process_control",
                    &[number.value, operation.value, text.value],
                )?;
                self.release(number.value, &CType::Int)?;
                self.release(operation.value, &CType::String)?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: result,
                    ty: CType::String,
                }
            }
            "process_lines" => {
                let [number, which] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let info = self.type_info(&CType::String)?;
                let result = self.call_runtime_value(
                    "destrier_process_lines",
                    &[number.value, which.value, info.into()],
                )?;
                self.release(number.value, &CType::Int)?;
                self.release(which.value, &CType::Int)?;
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::String)),
                }
            }
            "process_run" => {
                let [request] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                let result = self.call_runtime_value("destrier_process_run", &[request.value])?;
                self.release(request.value, &CType::String)?;
                Value {
                    value: result,
                    ty: CType::String,
                }
            }
            "pause" => {
                let nanoseconds = values[0].clone();
                self.call_runtime("destrier_pause", &[nanoseconds.value])?;
                self.release(nanoseconds.value, &CType::Int)?;
                unit
            }
            "measured" | "network_serve" => {
                let mut values = values.into_iter();
                let works = values.next().expect("the functions");
                let listener = values.next();
                let function_type = match &works.ty {
                    CType::List(work) => match &**work {
                        CType::Function(function_type) => Some(function_type.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(function_type) = function_type else {
                    return Err(CodegenError::new(
                        "internal error: this takes a list of functions",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                let info = self.type_info(&function_type.return_type)?;
                let adapter = adapter.as_global_value().as_pointer_value().into();
                if let Some(listener) = listener {
                    self.call_runtime(
                        "destrier_network_serve",
                        &[works.value, listener.value, adapter, info.into()],
                    )?;
                    self.release(listener.value, &listener.ty)?;
                } else {
                    self.call_runtime("destrier_measured", &[works.value, adapter, info.into()])?;
                }
                self.release(works.value, &works.ty)?;
                unit
            }
            "first_finished" => {
                let [works, limit] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let function_type = match &works.ty {
                    CType::List(work) => match &**work {
                        CType::Function(function_type) => Some(function_type.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(function_type) = function_type else {
                    return Err(CodegenError::new(
                        "internal error: `first_finished` takes a list of functions",
                        span,
                    ));
                };
                let result = function_type.return_type.clone();
                let adapter = self.adapter(&function_type)?;
                let info = self.type_info(&result)?;
                // The runtime takes the list's reference.
                let finished = self.call_runtime_value(
                    crate::codegen::FIRST_FINISHED,
                    &[
                        works.value,
                        limit.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        info.into(),
                    ],
                )?;
                self.release(limit.value, &CType::Int)?;
                Value {
                    value: finished,
                    ty: CType::List(Rc::new(result)),
                }
            }
            "local_zone" => Value {
                value: self.call_runtime_value("destrier_local_zone", &[])?,
                ty: CType::String,
            },
            "zone_data" => {
                let path = values[0].clone();
                let slot = self.entry_alloca(&CType::String)?;
                let info = self.type_info(&CType::Int)?;
                let changes = self
                    .call_runtime_value(
                        "destrier_zone_data",
                        &[path.value, info.into(), slot.into()],
                    )?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(changes, "")?;
                let ty = CType::List(Rc::new(CType::Int));
                self.file_result(path, ty, changes.into(), failed, slot, span)?
            }
            "piece_lines" => {
                let source = values[0].clone();
                let info = self.type_info(&CType::Bytes)?;
                let result =
                    self.call_runtime_value("destrier_piece_lines", &[source.value, info.into()])?;
                self.release(source.value, &source.ty)?;
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::Bytes)),
                }
            }
            "arguments" => {
                let info = self.type_info(&CType::String)?;
                Value {
                    value: self.call_runtime_value("destrier_arguments", &[info.into()])?,
                    ty: CType::List(Rc::new(CType::String)),
                }
            }
            "environment" => {
                let name = values[0].clone();
                let found = self
                    .call_runtime_value("destrier_environment", &[name.value])?
                    .into_pointer_value();
                self.release(name.value, &CType::String)?;
                let present = self.builder.build_is_not_null(found, "")?;
                let ty = CType::optional(CType::String);
                // Absent is all zero: a null string with the flag off.
                Value {
                    value: self.build_struct(&ty, &[present.into(), found.into()])?,
                    ty,
                }
            }
            "system_seed" => {
                let seed = self
                    .call_runtime_value("destrier_system_seed", &[])?
                    .into_int_value();
                Value {
                    value: self.int_from_count(seed)?.into(),
                    ty: CType::Int,
                }
            }
            "file_exists" => {
                let path = values[0].clone();
                let exists = self.call_runtime_value("destrier_file_exists", &[path.value])?;
                self.release(path.value, &CType::String)?;
                Value {
                    value: exists,
                    ty: CType::Bool,
                }
            }
            "temporary_folder_path" => {
                let slot = self.entry_alloca(&CType::String)?;
                let made = self
                    .call_runtime_value("destrier_temporary_folder", &[slot.into()])?
                    .into_pointer_value();
                let failed = self.builder.build_is_null(made, "")?;
                let path = Value {
                    value: self.string_literal("temporary folder").into(),
                    ty: CType::String,
                };
                self.file_result(path, CType::String, made.into(), failed, slot, span)?
            }
            "delete_file" | "create_folder" | "delete_folder" => {
                let path = values[0].clone();
                let function = match name {
                    "delete_file" => "destrier_delete_file",
                    "delete_folder" => "destrier_delete_folder",
                    _ => "destrier_create_folder",
                };
                let message = self
                    .call_runtime_value(function, &[path.value])?
                    .into_pointer_value();
                let failed = self.builder.build_is_not_null(message, "")?;
                let slot = self.entry_alloca(&CType::String)?;
                self.builder.build_store(slot, message)?;
                self.file_result(path, CType::Unit, self.unit_value(), failed, slot, span)?
            }
            "write_file" | "append_file" => {
                let path = values[0].clone();
                let contents = values[1].clone();
                let function = if name == "write_file" {
                    "destrier_write_file"
                } else {
                    "destrier_append_file"
                };
                let message = self
                    .call_runtime_value(function, &[path.value, contents.value])?
                    .into_pointer_value();
                self.release(contents.value, &CType::String)?;
                let failed = self.builder.build_is_not_null(message, "")?;
                let slot = self.entry_alloca(&CType::String)?;
                self.builder.build_store(slot, message)?;
                self.file_result(path, CType::Unit, self.unit_value(), failed, slot, span)?
            }
            "exit" => {
                let code = values.into_iter().next().expect("one argument");
                self.call_runtime("destrier_exit", &[code.value])?;
                self.builder.build_unreachable()?;
                self.start_dead_block();
                self.never()
            }
            _ => return Err(super::no_code(name, span)),
        })
    }
}
