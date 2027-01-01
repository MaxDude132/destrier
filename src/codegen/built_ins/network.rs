//! Requests, connections and packets: the `http` and `network` modules.

use crate::codegen::types::CType;
use crate::codegen::{Generator, Result, Value};
use crate::source::Span;
use std::rc::Rc;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn network_built_in(
        &mut self,
        name: &str,
        values: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        Ok(match name {
            "url_escape" | "url_unescape" => {
                let text = values[0].clone();
                let made = self.call_runtime_value(&format!("destrier_{name}"), &[text.value])?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: made,
                    ty: CType::String,
                }
            }
            "socket_messages" => {
                let [arguments] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                let info = self.type_info(&CType::String)?;
                let result = self.call_runtime_value(
                    "destrier_socket_messages",
                    &[arguments.value, info.into()],
                )?;
                self.release(arguments.value, &CType::String)?;
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::String)),
                }
            }
            "network_run" => {
                let [operation, arguments, bytes] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let result = self.call_runtime_value(
                    "destrier_network_run",
                    &[operation.value, arguments.value, bytes.value],
                )?;
                for value in [&operation, &arguments, &bytes] {
                    self.release(value.value, &value.ty)?;
                }
                Value {
                    value: result,
                    ty: CType::Bytes,
                }
            }
            "network_coming" => {
                let [kind, number] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let info = self.type_info(&CType::Bytes)?;
                let result = self.call_runtime_value(
                    "destrier_network_coming",
                    &[kind.value, number.value, info.into()],
                )?;
                self.release(kind.value, &kind.ty)?;
                self.release(number.value, &number.ty)?;
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::Bytes)),
                }
            }
            "http_open" => {
                let number = self.call_runtime_value("destrier_http_open", &[])?;
                Value {
                    value: number,
                    ty: CType::Int,
                }
            }
            "http_stream" => {
                let [method, url, headers, body, milliseconds] =
                    <[Value<'ctx>; 5]>::try_from(values).expect("five arguments");
                let info = self.type_info(&CType::Bytes)?;
                let result = self.call_runtime_value(
                    "destrier_http_stream",
                    &[
                        method.value,
                        url.value,
                        headers.value,
                        body.value,
                        milliseconds.value,
                        info.into(),
                    ],
                )?;
                for (value, ty) in [
                    (method, CType::String),
                    (url, CType::String),
                    (headers, CType::String),
                    (body, CType::String),
                    (milliseconds, CType::Int),
                ] {
                    self.release(value.value, &ty)?;
                }
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::Bytes)),
                }
            }
            "http_head" => {
                let [url, stream] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let slot = self.entry_alloca(&CType::String)?;
                let answer = self
                    .call_runtime_value("destrier_http_head", &[stream.value, slot.into()])?
                    .into_pointer_value();
                self.release(stream.value, &stream.ty)?;
                let failed = self.builder.build_is_null(answer, "")?;
                self.file_result(url, CType::Bytes, answer.into(), failed, slot, span)?
            }
            "http_download" => {
                let [method, url, headers, body, milliseconds, path] =
                    <[Value<'ctx>; 6]>::try_from(values).expect("six arguments");
                let slot = self.entry_alloca(&CType::String)?;
                let answer = self
                    .call_runtime_value(
                        "destrier_http_download",
                        &[
                            method.value,
                            url.value,
                            headers.value,
                            body.value,
                            milliseconds.value,
                            path.value,
                            slot.into(),
                        ],
                    )?
                    .into_pointer_value();
                for (value, ty) in [
                    (method, CType::String),
                    (headers, CType::String),
                    (body, CType::String),
                    (milliseconds, CType::Int),
                    (path, CType::String),
                ] {
                    self.release(value.value, &ty)?;
                }
                let failed = self.builder.build_is_null(answer, "")?;
                self.file_result(url, CType::Bytes, answer.into(), failed, slot, span)?
            }
            "http_close" => {
                let client = values[0].clone();
                self.call_runtime("destrier_http_close", &[client.value])?;
                self.release(client.value, &CType::Int)?;
                Value {
                    value: self.unit_value(),
                    ty: CType::Unit,
                }
            }
            "client_read" | "client_write" => {
                let [client, method, url, headers, body, milliseconds] =
                    <[Value<'ctx>; 6]>::try_from(values).expect("six arguments");
                let slot = self.entry_alloca(&CType::String)?;
                let answer = self
                    .call_runtime_value(
                        "destrier_http_client",
                        &[
                            client.value,
                            method.value,
                            url.value,
                            headers.value,
                            body.value,
                            milliseconds.value,
                            slot.into(),
                        ],
                    )?
                    .into_pointer_value();
                for (value, ty) in [
                    (client, CType::Int),
                    (method, CType::String),
                    (headers, CType::String),
                    (body, CType::String),
                    (milliseconds, CType::Int),
                ] {
                    self.release(value.value, &ty)?;
                }
                let failed = self.builder.build_is_null(answer, "")?;
                self.file_result(url, CType::Bytes, answer.into(), failed, slot, span)?
            }
            "http_read" | "http_write" | "browser_fetch" => {
                let [method, url, headers, body, milliseconds] =
                    <[Value<'ctx>; 5]>::try_from(values).expect("five arguments");
                let slot = self.entry_alloca(&CType::String)?;
                let answer = self
                    .call_runtime_value(
                        "destrier_http",
                        &[
                            method.value,
                            url.value,
                            headers.value,
                            body.value,
                            milliseconds.value,
                            slot.into(),
                        ],
                    )?
                    .into_pointer_value();
                for (value, ty) in [
                    (method, CType::String),
                    (headers, CType::String),
                    (body, CType::String),
                    (milliseconds, CType::Int),
                ] {
                    self.release(value.value, &ty)?;
                }
                let failed = self.builder.build_is_null(answer, "")?;
                let ty = if name == "browser_fetch" {
                    CType::String
                } else {
                    CType::Bytes
                };
                self.file_result(url, ty, answer.into(), failed, slot, span)?
            }
            _ => return Err(super::no_code(name, span)),
        })
    }
}
