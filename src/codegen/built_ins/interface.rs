//! Pages, windows, their work apart and sound: the `browser`, `graphics`, `ui`, `device` and `sound` modules.

use crate::codegen::types::CType;
use crate::codegen::{CodegenError, Generator, Result, Value};
use crate::source::Span;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn interface_built_in(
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
            "work_apart" | "work_pack" | "work_unpack" | "work_give" | "work_take" => {
                self.work_call(name, values, span)?
            }
            "graphics_pick" => {
                let [list, files, width, height, x, y] =
                    <[Value<'ctx>; 6]>::try_from(values).expect("six arguments");
                let found = self
                    .call_runtime_value(
                        "destrier_graphics_pick",
                        &[
                            list.value,
                            files.value,
                            width.value,
                            height.value,
                            x.value,
                            y.value,
                        ],
                    )?
                    .into_int_value();
                self.release(list.value, &list.ty)?;
                self.release(files.value, &files.ty)?;
                Value {
                    value: self.int_from_count(found)?.into(),
                    ty: CType::Int,
                }
            }
            "graphics_frame" => {
                let [list, files, width, height] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                let count = self
                    .call_runtime_value(
                        "destrier_graphics_frame",
                        &[list.value, files.value, width.value, height.value],
                    )?
                    .into_int_value();
                self.release(list.value, &list.ty)?;
                self.release(files.value, &files.ty)?;
                Value {
                    value: self.int_from_count(count)?.into(),
                    ty: CType::Int,
                }
            }
            "graphics_measure" => {
                let [text, font, size, width, line_height, spacing, part] =
                    <[Value<'ctx>; 7]>::try_from(values).expect("seven arguments");
                let measured = self.call_runtime_value(
                    "destrier_graphics_measure",
                    &[
                        text.value,
                        font.value,
                        size.value,
                        width.value,
                        line_height.value,
                        spacing.value,
                        part.value,
                    ],
                )?;
                self.release(part.value, &CType::Int)?;
                self.release(text.value, &text.ty)?;
                self.release(font.value, &font.ty)?;
                Value {
                    value: measured,
                    ty: CType::Float,
                }
            }
            "ui_kept" => {
                let [app, desk, place, like, make] =
                    <[Value<'ctx>; 5]>::try_from(values).expect("five arguments");
                let CType::Function(function_type) = make.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: `ui_kept` takes a function",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                // A state that is no object (a number, an enum's value) has
                // no address to know it by: nothing is kept.
                let known = if desk.value.is_pointer_value() {
                    desk.value
                } else {
                    self.null().into()
                };
                let kept = self.call_runtime_value(
                    "destrier_ui_kept",
                    &[
                        app.value,
                        known,
                        place.value,
                        make.value,
                        adapter.as_global_value().as_pointer_value().into(),
                    ],
                )?;
                for value in [&app, &desk, &place, &like, &make] {
                    self.release(value.value, &value.ty)?;
                }
                Value {
                    value: kept,
                    ty: like.ty,
                }
            }
            "ui_target" => {
                let target = self
                    .call_runtime_value("destrier_ui_target", &[])?
                    .into_int_value();
                Value {
                    value: self.int_from_count(target)?.into(),
                    ty: CType::Int,
                }
            }
            "sound_kind" | "sound_shape" => {
                let [file] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                let kind = self
                    .call_runtime_value(&format!("destrier_{name}"), &[file.value])?
                    .into_int_value();
                self.release(file.value, &file.ty)?;
                Value {
                    value: self.int_from_count(kind)?.into(),
                    ty: CType::Int,
                }
            }
            "sound_run" => {
                let [numbers, files, names] =
                    <[Value<'ctx>; 3]>::try_from(values).expect("three arguments");
                self.call_runtime(
                    "destrier_sound_run",
                    &[numbers.value, files.value, names.value],
                )?;
                self.release(numbers.value, &numbers.ty)?;
                self.release(files.value, &files.ty)?;
                self.release(names.value, &names.ty)?;
                unit
            }
            "sound_encode_wav" => {
                let [file, format] = <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                let made = self
                    .call_runtime_value("destrier_sound_encode_wav", &[file.value, format.value])?;
                self.release(file.value, &file.ty)?;
                self.release(format.value, &format.ty)?;
                Value {
                    value: made,
                    ty: CType::Bytes,
                }
            }
            "sound_encode" => {
                let [samples, rate, channels, format] =
                    <[Value<'ctx>; 4]>::try_from(values).expect("four arguments");
                let made = self.call_runtime_value(
                    "destrier_sound_encode",
                    &[samples.value, rate.value, channels.value, format.value],
                )?;
                for value in [&samples, &rate, &channels, &format] {
                    self.release(value.value, &value.ty)?;
                }
                Value {
                    value: made,
                    ty: CType::Bytes,
                }
            }
            "sound_record" => {
                let [seconds] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                Value {
                    value: self.call_runtime_value("destrier_sound_record", &[seconds.value])?,
                    ty: CType::Bytes,
                }
            }
            "sound_ready" => Value {
                value: self.call_runtime_value("destrier_sound_ready", &[])?,
                ty: CType::String,
            },
            "sound_wait" => {
                let [channel] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                self.call_runtime("destrier_sound_wait", &[channel.value])?;
                self.release(channel.value, &channel.ty)?;
                unit
            }
            "graphics_images" => {
                let [images] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                self.call_runtime("destrier_graphics_images", &[images.value])?;
                self.release(images.value, &images.ty)?;
                unit
            }
            "graphics_requests" => {
                let [text] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                self.call_runtime("destrier_graphics_requests", &[text.value])?;
                self.release(text.value, &text.ty)?;
                unit
            }
            "graphics_next" | "graphics_run" => {
                let (settings, handler) = if name == "graphics_run" {
                    let [settings, handler] =
                        <[Value<'ctx>; 2]>::try_from(values).expect("two arguments");
                    (Some(settings), handler)
                } else {
                    let [handler] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                    (None, handler)
                };
                let CType::Function(function_type) = handler.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: an app answers with a function",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                let adapter = adapter.as_global_value().as_pointer_value().into();
                match &settings {
                    Some(settings) => self.call_runtime(
                        "destrier_graphics_run",
                        &[settings.value, handler.value, adapter],
                    )?,
                    None => {
                        self.call_runtime("destrier_graphics_next", &[handler.value, adapter])?
                    }
                };
                if let Some(settings) = settings {
                    self.release(settings.value, &CType::String)?;
                }
                self.release(handler.value, &handler.ty)?;
                unit
            }
            "browser_next" => {
                let [handler] = <[Value<'ctx>; 1]>::try_from(values).expect("one argument");
                let CType::Function(function_type) = handler.ty.clone() else {
                    return Err(CodegenError::new(
                        "internal error: a page answers with a function",
                        span,
                    ));
                };
                let adapter = self.adapter(&function_type)?;
                self.call_runtime(
                    "destrier_browser_next",
                    &[
                        handler.value,
                        adapter.as_global_value().as_pointer_value().into(),
                    ],
                )?;
                self.release(handler.value, &handler.ty)?;
                unit
            }
            _ => return Err(super::no_code(name, span)),
        })
    }
}
