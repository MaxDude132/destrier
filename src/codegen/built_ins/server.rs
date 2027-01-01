//! The web server, and the traces of its requests.

use crate::codegen::types::CType;
use crate::codegen::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use std::rc::Rc;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn server_built_in(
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
            "server_run" => {
                let [
                    host,
                    port,
                    certificate,
                    key,
                    files,
                    caches,
                    sockets,
                    body_limit,
                    answer,
                    request,
                ] = <[Value<'ctx>; 10]>::try_from(values).expect("ten arguments");
                let (CType::Function(function_type), CType::Function(request_type)) =
                    (answer.ty.clone(), request.ty.clone())
                else {
                    return Err(CodegenError::new(
                        "internal error: a server answers with a function",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                let request_adapter = self.adapter(&request_type)?;
                let problem = self.call_runtime_value(
                    "destrier_server_run",
                    &[
                        host.value,
                        port.value,
                        certificate.value,
                        key.value,
                        files.value,
                        caches.value,
                        sockets.value,
                        body_limit.value,
                        answer.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        request.value,
                        request_adapter.as_global_value().as_pointer_value().into(),
                    ],
                )?;
                for (value, ty) in [
                    (host, CType::String),
                    (port, CType::Int),
                    (certificate, CType::String),
                    (key, CType::String),
                    (files, CType::String),
                    (caches, CType::String),
                    (sockets, CType::String),
                    (body_limit, CType::Int),
                ] {
                    self.release(value.value, &ty)?;
                }
                self.release(answer.value, &answer.ty)?;
                self.release(request.value, &request.ty)?;
                Value {
                    value: problem,
                    ty: CType::String,
                }
            }
            "server_request_connection" => Value {
                value: self
                    .call_runtime_value("destrier_server_request_connection", &[values[0].value])?,
                ty: CType::Int,
            },
            "server_request_body" => Value {
                value: self
                    .call_runtime_value("destrier_server_request_body", &[values[0].value])?,
                ty: CType::Bytes,
            },
            "server_request_headers" => {
                let empty = self.new_map(&CType::String, Some(&CType::String), span)?;
                let map = self.call_runtime_value(
                    "destrier_server_request_headers",
                    &[values[0].value, empty],
                )?;
                Value {
                    value: map,
                    ty: CType::Map(Rc::new(CType::String), Rc::new(CType::String)),
                }
            }
            // Takes over the languages.
            "server_request_attributes" => {
                let [request, languages] =
                    <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let empty = self.new_map(&CType::String, Some(&CType::String), span)?;
                let map = self.call_runtime_value(
                    "destrier_server_request_attributes",
                    &[request.value, languages.value, empty],
                )?;
                Value {
                    value: map,
                    ty: CType::Map(Rc::new(CType::String), Rc::new(CType::String)),
                }
            }
            "server_request_query" => {
                let list = CType::List(Rc::new(CType::String));
                let empty = self.new_map(&CType::String, Some(&list), span)?;
                let info = self.type_info(&CType::String)?;
                let map = self.call_runtime_value(
                    "destrier_server_request_query",
                    &[values[0].value, empty, info.into()],
                )?;
                Value {
                    value: map,
                    ty: CType::Map(Rc::new(CType::String), Rc::new(list)),
                }
            }
            // Takes over the reason, headers and body.
            "server_reply" => {
                let [request, status, reason, headers, body] =
                    <[Value<'ctx>; 5]>::try_from(values).expect("five arguments");
                let text = self.call_runtime_value(
                    "destrier_server_reply",
                    &[
                        request.value,
                        status.value,
                        reason.value,
                        headers.value,
                        body.value,
                    ],
                )?;
                self.release(status.value, &CType::Int)?;
                Value {
                    value: text,
                    ty: CType::String,
                }
            }
            "server_fields" => {
                let text = values[0].clone();
                let info = self.type_info(&CType::String)?;
                let fields =
                    self.call_runtime_value("destrier_server_fields", &[text.value, info.into()])?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: fields,
                    ty: CType::List(Rc::new(CType::String)),
                }
            }
            "server_publish" => {
                let [topic, text] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                self.call_runtime("destrier_server_publish", &[topic.value, text.value])?;
                self.release(topic.value, &CType::String)?;
                self.release(text.value, &CType::String)?;
                unit
            }
            "server_stream" => {
                let [connection, text] =
                    <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let sent = self.call_runtime_value(
                    "destrier_server_stream",
                    &[connection.value, text.value],
                )?;
                self.release(connection.value, &CType::Int)?;
                self.release(text.value, &CType::String)?;
                Value {
                    value: sent,
                    ty: CType::Bool,
                }
            }
            "trace_id" => Value {
                value: self.call_runtime_value("destrier_trace_id", &[])?,
                ty: CType::String,
            },
            "server_route" => {
                let [path] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                self.call_runtime("destrier_server_route", &[path.value])?;
                self.release(path.value, &CType::String)?;
                unit
            }
            "trace_span" => {
                let [works, name, attributes] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let function_type = match &works.ty {
                    CType::List(work) => match &**work {
                        CType::Function(function_type) => Some(function_type.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(function_type) = function_type else {
                    return Err(CodegenError::new(
                        "internal error: `trace_span` takes a list of functions",
                        span,
                    ));
                };
                let result = function_type.return_type.clone();
                let adapter = self.adapter(&function_type)?;
                let info = self.type_info(&result)?;
                let failing = matches!(result, CType::Fallible(..));
                let made = self.call_runtime_value(
                    "destrier_trace_span",
                    &[
                        works.value,
                        name.value,
                        attributes.value,
                        adapter.as_global_value().as_pointer_value().into(),
                        info.into(),
                        self.context
                            .i32_type()
                            .const_int(u64::from(failing), false)
                            .into(),
                    ],
                )?;
                self.release(works.value, &works.ty)?;
                self.release(name.value, &CType::String)?;
                self.release(attributes.value, &CType::String)?;
                Value {
                    value: made,
                    ty: CType::List(Rc::new(result)),
                }
            }
            // The request is the runtime's pointer as a small Int, which
            // holds nothing to release.
            "server_request_text" => {
                let [request, part] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let text = self.call_runtime_value(
                    "destrier_server_request_text",
                    &[request.value, part.value],
                )?;
                self.release(part.value, &CType::Int)?;
                Value {
                    value: text,
                    ty: CType::String,
                }
            }
            // The same object, as the server's protocol text.
            "bytes_text" => Value {
                value: values[0].value,
                ty: CType::String,
            },
            _ => return Err(super::no_code(name, span)),
        })
    }
}
