//! SQL databases, Redis and stores.

use crate::codegen::types::CType;
use crate::codegen::{CodegenError, Generator, Result, Value};
use crate::source::Span;
use crate::syntax::{Argument, ExpressionKind, StringPart};
use crate::types::Type;
use std::rc::Rc;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn database_built_in(
        &mut self,
        name: &str,
        arguments: &[Argument],
        values: Vec<Value<'ctx>>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let unit = Value {
            value: self.unit_value(),
            ty: CType::Unit,
        };
        Ok(match name {
            "redis_run" => {
                let [target, operation, url, words] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                let info = self.type_info(&CType::String)?;
                let result = self.call_runtime_value(
                    "destrier_redis_run",
                    &[
                        target.value,
                        operation.value,
                        url.value,
                        words.value,
                        info.into(),
                    ],
                )?;
                for text in [target, operation, url] {
                    self.release(text.value, &CType::String)?;
                }
                self.release(words.value, &words.ty)?;
                Value {
                    value: result,
                    ty: CType::List(Rc::new(CType::String)),
                }
            }
            "redis_listen" => {
                let [target, url, key] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let info = self.type_info(&CType::String)?;
                let result = self.call_runtime_value(
                    "destrier_redis_listen",
                    &[target.value, url.value, key.value, info.into()],
                )?;
                for text in [target, url, key] {
                    self.release(text.value, &CType::String)?;
                }
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::String)),
                }
            }
            "redis_follow" => {
                let [target, url, key, after] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                let info = self.type_info(&CType::String)?;
                let result = self.call_runtime_value(
                    "destrier_redis_follow",
                    &[target.value, url.value, key.value, after.value, info.into()],
                )?;
                for text in [target, url, key, after] {
                    self.release(text.value, &CType::String)?;
                }
                Value {
                    value: result,
                    ty: CType::Generator(Rc::new(CType::String)),
                }
            }
            "redis_subscribe" => {
                let [target, url, key, handler] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                let CType::Function(function_type) = handler.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: a channel's handler is a function",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                self.call_runtime(
                    "destrier_redis_subscribe",
                    &[
                        target.value,
                        url.value,
                        key.value,
                        handler.value,
                        adapter.as_global_value().as_pointer_value().into(),
                    ],
                )?;
                for text in [target, url, key] {
                    self.release(text.value, &CType::String)?;
                }
                self.release(handler.value, &handler.ty)?;
                unit
            }
            "sql_run" => {
                let [name, driver, address, schema, tables, statement, parameters] =
                    <[Value<'ctx>; 7]>::try_from(values).expect("seven arguments");
                let slot = self.entry_alloca(&CType::String)?;
                let info = self.type_info(&CType::String)?;
                let cells = self
                    .call_runtime_value(
                        "destrier_sql_run",
                        &[
                            name.value,
                            driver.value,
                            address.value,
                            schema.value,
                            tables.value,
                            statement.value,
                            parameters.value,
                            info.into(),
                            slot.into(),
                        ],
                    )?
                    .into_pointer_value();
                for (value, ty) in [
                    (driver, CType::String),
                    (address, CType::String),
                    (schema, CType::String),
                    (tables, CType::String),
                    (statement, CType::String),
                    (parameters, CType::List(Rc::new(CType::String))),
                ] {
                    self.release(value.value, &ty)?;
                }
                let failed = self.builder.build_is_null(cells, "")?;
                let ty = CType::List(Rc::new(CType::String));
                self.file_result(name, ty, cells.into(), failed, slot, span)?
            }
            "sql_version" => {
                let [name, tables] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let version =
                    self.call_runtime_value("destrier_sql_version", &[name.value, tables.value])?;
                self.release(name.value, &CType::String)?;
                self.release(tables.value, &CType::String)?;
                Value {
                    value: version,
                    ty: CType::Int,
                }
            }
            "sql_numbered" => {
                let [text, start] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let numbered =
                    self.call_runtime_value("destrier_sql_numbered", &[text.value, start.value])?;
                self.release(text.value, &CType::String)?;
                self.release(start.value, &CType::Int)?;
                Value {
                    value: numbered,
                    ty: CType::String,
                }
            }
            "sql_places" => {
                let [first, count] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let places =
                    self.call_runtime_value("destrier_sql_places", &[first.value, count.value])?;
                self.release(first.value, &CType::Int)?;
                self.release(count.value, &CType::Int)?;
                Value {
                    value: places,
                    ty: CType::String,
                }
            }
            "sql_int" | "sql_float" => {
                let [cells, index] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let (ty, read) = match name {
                    "sql_int" => (CType::Int, "destrier_sql_int"),
                    _ => (CType::Float, "destrier_sql_float"),
                };
                let slot = self.entry_alloca(&ty)?;
                let found = self
                    .call_runtime_value(read, &[cells.value, index.value, slot.into()])?
                    .into_int_value();
                self.release(cells.value, &cells.ty)?;
                self.release(index.value, &CType::Int)?;
                self.optional_from_slot(found, slot, &ty, span)?
            }
            "sql_text" => {
                let [cells, index] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let text = self
                    .call_runtime_value("destrier_sql_text", &[cells.value, index.value])?
                    .into_pointer_value();
                self.release(cells.value, &cells.ty)?;
                self.release(index.value, &CType::Int)?;
                let present = self.builder.build_is_not_null(text, "")?;
                let ty = CType::optional(CType::String);
                Value {
                    value: self.build_struct(&ty, &[present.into(), text.into()])?,
                    ty,
                }
            }
            "store_get" => {
                let [store, limit, key] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let entry = self.store_entry(arguments, span)?;
                // The runtime hands out another reference, or null.
                let found = self
                    .call_runtime_value(
                        "destrier_store_get",
                        &[store.value, limit.value, key.value],
                    )?
                    .into_pointer_value();
                for (value, ty) in [
                    (store, CType::String),
                    (limit, CType::Int),
                    (key, CType::String),
                ] {
                    self.release(value.value, &ty)?;
                }
                let present = self.builder.build_is_not_null(found, "")?;
                let ty = CType::Optional(Rc::new(entry));
                Value {
                    value: self.build_struct(&ty, &[present.into(), found.into()])?,
                    ty,
                }
            }
            "store_put" | "store_forget" => {
                let mut values = values.into_iter();
                let store = values.next().expect("a store");
                let limit = values.next().expect("a limit");
                let key = values.next().expect("a key");
                // The store takes the entry's reference.
                let (entry, nanoseconds) = match (values.next(), values.next()) {
                    (Some(entry), Some(nanoseconds)) => (entry.value, nanoseconds.value),
                    _ => (
                        self.pointer_type().const_null().into(),
                        self.small_int(-1).into(),
                    ),
                };
                self.call_runtime(
                    "destrier_store_put",
                    &[store.value, limit.value, key.value, entry, nanoseconds],
                )?;
                for (value, ty) in [
                    (store, CType::String),
                    (limit, CType::Int),
                    (key, CType::String),
                ] {
                    self.release(value.value, &ty)?;
                }
                self.release(nanoseconds, &CType::Int)?;
                unit
            }
            "store_swap" => {
                let [store, limit, key, expected, entry, nanoseconds] =
                    <[Value<'ctx>; 6]>::try_from(values).expect("six arguments");
                // Compared by address: the object read before, or null.
                let expected_pointer = self.extract(expected.value, 1)?;
                let present = self.extract(expected.value, 0)?.into_int_value();
                let null = self.pointer_type().const_null();
                let expected_address =
                    self.builder
                        .build_select(present, expected_pointer, null.into(), "")?;
                let swapped = self.call_runtime_value(
                    "destrier_store_swap",
                    &[
                        store.value,
                        limit.value,
                        key.value,
                        expected_address,
                        entry.value,
                        nanoseconds.value,
                    ],
                )?;
                for (value, ty) in [
                    (store, CType::String),
                    (limit, CType::Int),
                    (key, CType::String),
                    (nanoseconds, CType::Int),
                ] {
                    self.release(value.value, &ty)?;
                }
                self.release(expected.value, &expected.ty)?;
                Value {
                    value: swapped,
                    ty: CType::Bool,
                }
            }
            "sql_batch_new" => {
                let [class, rows, count] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                // The batch takes the rows' reference.
                let batch =
                    self.call_runtime_value("destrier_sql_batch_new", &[rows.value, count.value])?;
                self.release(class.value, &CType::String)?;
                self.release(count.value, &CType::Int)?;
                Value {
                    value: batch,
                    ty: CType::String,
                }
            }
            "sql_batch_get" => {
                let [class, batch, slot] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                let held = self.batch_class(arguments, span)?;
                // Another reference, or null.
                let found = self
                    .call_runtime_value("destrier_sql_batch_get", &[batch.value, slot.value])?
                    .into_pointer_value();
                self.release(class.value, &CType::String)?;
                self.release(batch.value, &CType::String)?;
                self.release(slot.value, &CType::Int)?;
                let present = self.builder.build_is_not_null(found, "")?;
                let ty = CType::Optional(Rc::new(held));
                Value {
                    value: self.build_struct(&ty, &[present.into(), found.into()])?,
                    ty,
                }
            }
            "sql_batch_put" => {
                let [class, batch, slot, held] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                // The batch takes the value's reference.
                self.call_runtime(
                    "destrier_sql_batch_put",
                    &[batch.value, slot.value, held.value],
                )?;
                self.release(class.value, &CType::String)?;
                self.release(batch.value, &CType::String)?;
                self.release(slot.value, &CType::Int)?;
                unit
            }
            "sql_batch_drop" => {
                let [batch, slot] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let null = self.pointer_type().const_null();
                self.call_runtime(
                    "destrier_sql_batch_put",
                    &[batch.value, slot.value, null.into()],
                )?;
                self.release(batch.value, &CType::String)?;
                self.release(slot.value, &CType::Int)?;
                unit
            }
            "sql_batch_claim" => {
                let [batch, slot] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let claimed = self
                    .call_runtime_value("destrier_sql_batch_claim", &[batch.value, slot.value])?;
                self.release(batch.value, &CType::String)?;
                self.release(slot.value, &CType::Int)?;
                Value {
                    value: claimed,
                    ty: CType::Bool,
                }
            }
            _ => return Err(super::no_code(name, span)),
        })
    }

    /// The entry class of the store a store function's first argument
    /// names (see `crate::stores`).
    fn store_entry(&mut self, arguments: &[Argument], span: Span) -> Result<CType> {
        let store = arguments
            .first()
            .and_then(|argument| match &argument.value.kind {
                ExpressionKind::String(parts) => match parts.as_slice() {
                    [StringPart::Text(text)] => Some(text.clone()),
                    _ => None,
                },
                _ => None,
            });
        let wanted = format!("{}{}", store.unwrap_or_default(), crate::stores::ENTRY);
        let class = self
            .checked
            .types
            .classes
            .iter()
            .position(|class| class.name == wanted)
            .ok_or_else(|| CodegenError::new("internal error: no store entry class", span))?;
        self.concretize(&Type::Class(class))
            .ok_or_else(|| CodegenError::new("internal error: a store entry is concrete", span))
    }

    /// The class an `sql_batch_*` call names with its first argument.
    fn batch_class(&mut self, arguments: &[Argument], span: Span) -> Result<CType> {
        let wanted = arguments
            .first()
            .and_then(|argument| match &argument.value.kind {
                ExpressionKind::String(parts) => match parts.as_slice() {
                    [StringPart::Text(text)] => Some(text.clone()),
                    _ => None,
                },
                _ => None,
            })
            .unwrap_or_default();
        let class = self
            .checked
            .types
            .classes
            .iter()
            .position(|class| class.name == wanted)
            .ok_or_else(|| CodegenError::new("internal error: no class for a batch", span))?;
        self.concretize(&Type::Class(class))
            .ok_or_else(|| CodegenError::new("internal error: a batch's class is concrete", span))
    }
}
