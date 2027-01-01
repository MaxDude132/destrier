//! Text and bytes read and made: JSON, regular expressions, hashes, images and archives.

use crate::codegen::types::CType;
use crate::codegen::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use std::rc::Rc;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn data_built_in(
        &mut self,
        name: &str,
        values: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        Ok(match name {
            "code_of" => {
                let text = values[0].clone();
                let code = self
                    .call_runtime_value("destrier_string_code", &[text.value])?
                    .into_int_value();
                self.release(text.value, &CType::String)?;
                Value {
                    value: self.int_from_count(code)?.into(),
                    ty: CType::Int,
                }
            }
            "character_of" => {
                let code = values[0].clone();
                let text = self.call_runtime_value("destrier_string_of_code", &[code.value])?;
                self.release(code.value, &CType::Int)?;
                Value {
                    value: text,
                    ty: CType::String,
                }
            }
            "pack_fields" => {
                let fields = values[0].clone();
                let text = self.call_runtime_value("destrier_pack_fields", &[fields.value])?;
                self.release(fields.value, &fields.ty)?;
                Value {
                    value: text,
                    ty: CType::String,
                }
            }
            "unpack_fields" => {
                let text = values[0].clone();
                let info = self.type_info(&CType::String)?;
                let fields =
                    self.call_runtime_value("destrier_unpack_fields", &[text.value, info.into()])?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: fields,
                    ty: CType::List(Rc::new(CType::String)),
                }
            }
            "json_quoted" => {
                let text = values[0].clone();
                let quoted = self.call_runtime_value("destrier_json_quoted", &[text.value])?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: quoted,
                    ty: CType::String,
                }
            }
            // `out` (owned) followed by the text in quotes, in place when
            // nothing else holds `out` (see `destrier_string_append_all`).
            "json_quoted_onto" => {
                let (out, text) = (values[0].clone(), values[1].clone());
                let quoted =
                    self.call_runtime_value("destrier_json_quoted_onto", &[out.value, text.value])?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: quoted,
                    ty: CType::String,
                }
            }
            "json_tokens" => {
                let text = values[0].clone();
                let info = self.type_info(&CType::String)?;
                let tokens =
                    self.call_runtime_value("destrier_json_tokens", &[text.value, info.into()])?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: tokens,
                    ty: CType::List(Rc::new(CType::String)),
                }
            }
            "json_build" => {
                let [text, make, field] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let (CType::Function(make_type), CType::Function(field_type)) =
                    (make.ty.clone(), field.ty.clone())
                else {
                    return Err(CodegenError::new(
                        "internal error: JSON values are made by functions",
                        span,
                    ));
                };
                let json = make_type.return_type.clone();
                let json_info = self.type_info(&json)?;
                let pair_info = self.type_info(&field_type.return_type)?;
                let make_adapter = self.adapter(&make_type)?;
                let field_adapter = self.adapter(&field_type)?;
                let built = self.call_runtime_value(
                    "destrier_json_build",
                    &[
                        text.value,
                        make.value,
                        make_adapter.as_global_value().as_pointer_value().into(),
                        field.value,
                        field_adapter.as_global_value().as_pointer_value().into(),
                        json_info.into(),
                        pair_info.into(),
                    ],
                )?;
                self.release(text.value, &CType::String)?;
                self.release(make.value, &make.ty)?;
                self.release(field.value, &field.ty)?;
                Value {
                    value: built,
                    ty: CType::List(Rc::new(json)),
                }
            }
            // The value of a JSON text built directly by the runtime from
            // the plan of the type `like` gives (json_plan.rs): a list of
            // one value, or empty when the runtime gives up.
            "json_decode" => {
                let [text, like] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let CType::List(item) = like.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: `json_decode` reads into a list",
                        span,
                    ));
                };
                let plan = self.json_plan(&item)?;
                let info = self.type_info(&item)?;
                let decoded = self.call_runtime_value(
                    "destrier_json_decode",
                    &[text.value, plan.into(), info.into()],
                )?;
                self.release(text.value, &CType::String)?;
                self.release(like.value, &like.ty)?;
                Value {
                    value: decoded,
                    ty: like.ty,
                }
            }
            "regex_run" => {
                let [pattern, text, start, mode] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                let info = self.type_info(&CType::Int)?;
                let found = self.call_runtime_value(
                    "destrier_regex_run",
                    &[
                        pattern.value,
                        text.value,
                        start.value,
                        mode.value,
                        info.into(),
                    ],
                )?;
                self.release(pattern.value, &CType::String)?;
                self.release(text.value, &CType::String)?;
                self.release(start.value, &CType::Int)?;
                self.release(mode.value, &CType::Int)?;
                Value {
                    value: found,
                    ty: CType::List(Rc::new(CType::Int)),
                }
            }
            "image_run" | "zip_run" | "html_run" => {
                let [request, data] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let answer = self.call_runtime_value(
                    &format!("destrier_{name}"),
                    &[request.value, data.value],
                )?;
                self.release(request.value, &CType::String)?;
                self.release(data.value, &CType::Bytes)?;
                Value {
                    value: answer,
                    ty: CType::Bytes,
                }
            }
            "hash_run" => {
                let [algorithm, secret, data] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let digest = self.call_runtime_value(
                    "destrier_hash_run",
                    &[algorithm.value, secret.value, data.value],
                )?;
                self.release(algorithm.value, &CType::String)?;
                self.release(secret.value, &CType::Bytes)?;
                self.release(data.value, &CType::Bytes)?;
                Value {
                    value: digest,
                    ty: CType::String,
                }
            }
            "regex_error" => {
                let pattern = values[0].clone();
                let error = self.call_runtime_value("destrier_regex_error", &[pattern.value])?;
                self.release(pattern.value, &CType::String)?;
                Value {
                    value: error,
                    ty: CType::String,
                }
            }
            "regex_names" => {
                let pattern = values[0].clone();
                let info = self.type_info(&CType::String)?;
                let names =
                    self.call_runtime_value("destrier_regex_names", &[pattern.value, info.into()])?;
                self.release(pattern.value, &CType::String)?;
                Value {
                    value: names,
                    ty: CType::List(Rc::new(CType::String)),
                }
            }
            "json_token_position" => {
                let [text, index] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let position = self
                    .call_runtime_value("destrier_json_token_position", &[text.value, index.value])?
                    .into_int_value();
                self.release(text.value, &CType::String)?;
                self.release(index.value, &CType::Int)?;
                Value {
                    value: self.int_from_count(position)?.into(),
                    ty: CType::Int,
                }
            }
            _ => return Err(super::no_code(name, span)),
        })
    }
}
