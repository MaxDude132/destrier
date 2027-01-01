//! What every file can call: printing, reading a line, panics and expectations.

use crate::codegen::types::CType;
use crate::codegen::{Generator, Result, Value};
use crate::source::Span;
use std::rc::Rc;

impl<'ctx> Generator<'ctx, '_> {
    pub(super) fn language_built_in(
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
            "expect" | crate::expect::COMPARED => {
                let mut values = values.into_iter();
                let condition = values.next().expect("a condition");
                // The two sides of a comparison, as text.
                let mut shown = Vec::new();
                for side in values {
                    // Text is shown in quotes, so that `"1"` and `1` differ.
                    let quoted = matches!(side.ty, CType::String);
                    let text = self.text_of(side, span)?;
                    shown.push(if quoted {
                        let quoted =
                            self.call_runtime_value("destrier_string_quote", &[text.value])?;
                        self.release(text.value, &CType::String)?;
                        Value {
                            value: quoted,
                            ty: CType::String,
                        }
                    } else {
                        text
                    });
                }
                let failed = self.append_block("expect.failed");
                let after = self.append_block("expect.after");
                self.builder.build_conditional_branch(
                    condition.value.into_int_value(),
                    after,
                    failed,
                )?;
                self.builder.position_at_end(failed);
                let place = self.string_literal(&self.expect_place(span));
                let null = self.null();
                let (left, right) = match shown.as_slice() {
                    [left, right] => (left.value, right.value),
                    _ => (null.into(), null.into()),
                };
                self.call_runtime("destrier_expect_failed", &[place.into(), left, right])?;
                self.builder.build_unconditional_branch(after)?;
                self.builder.position_at_end(after);
                for text in shown {
                    self.release(text.value, &CType::String)?;
                }
                unit
            }
            crate::equality::ORDER => {
                let mut values = values.into_iter();
                let left = values.next().expect("left");
                let right = values.next().expect("right");
                self.order_of(left, right, span)?
            }
            "print" | "eprint" => {
                let value = values.into_iter().next().expect("one argument");
                let text = self.text_of(value, span)?;
                let function = if name == "print" {
                    "destrier_print"
                } else {
                    "destrier_eprint"
                };
                self.call_runtime(function, &[text.value])?;
                self.release(text.value, &CType::String)?;
                unit
            }
            "read_line" => {
                let line = self
                    .call_runtime_value("destrier_read_line", &[])?
                    .into_pointer_value();
                let present = self.builder.build_is_not_null(line, "")?;
                let ty = CType::Optional(Rc::new(CType::String));
                Value {
                    value: self.build_struct(&ty, &[present.into(), line.into()])?,
                    ty,
                }
            }
            "panic" => {
                let message = values.into_iter().next().expect("one argument");
                let place = match self.panic_place(span) {
                    Some(place) => self
                        .builder
                        .build_global_string_ptr(&place, "place")?
                        .as_pointer_value(),
                    None => self.null(),
                };
                self.call_runtime("destrier_panic", &[message.value, place.into()])?;
                self.builder.build_unreachable()?;
                self.start_dead_block();
                self.never()
            }
            _ => return Err(super::no_code(name, span)),
        })
    }

    /// `value.to_string()`, consuming the value.
    /// What a failed `expect` reports: `file.dst:12:5: expect(total == 42)`.
    fn expect_place(&self, span: Span) -> String {
        let Some(source) = self.source else {
            return "expect".to_string();
        };
        let file = source.file(span.start);
        let (line, column) = file.line_column(span.start);
        let name = file.name.strip_prefix("./").unwrap_or(&file.name);
        format!("{name}:{line}:{column}: {}", file.slice(span))
    }

    /// Where a `panic` is written, and the function it is in:
    /// `shop.dst:12 total`.
    fn panic_place(&self, span: Span) -> Option<String> {
        let source = self.source?;
        let file = source.file(span.start);
        let (line, _) = file.line_column(span.start);
        let name = file.name.strip_prefix("./").unwrap_or(&file.name);
        let function = self.enclosing_name().unwrap_or_default();
        // Without the part of it that runs a statement (`total.line14`).
        let function = function
            .split(".<")
            .next()
            .and_then(|name| name.split(".line").next())
            .unwrap_or("");
        Some(format!(
            "{} {function}",
            name.replace(' ', "_") + &format!(":{line}")
        ))
    }
}
