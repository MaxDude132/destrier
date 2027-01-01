//! The code of the functions the compiler provides, each described by its row
//! in [`built_ins`](crate::built_ins): a file for each kind.

use super::types::CType;
use super::{CodegenError, Generator, Result, Value};
use crate::built_ins::BuiltIn;
use crate::source::Span;
use crate::syntax::Argument;
use inkwell::values::BasicValueEnum;

mod data;
mod database;
mod interface;
mod language;
mod machine;
mod network;
mod server;

/// The files of code.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Data,
    Database,
    Interface,
    Language,
    Machine,
    Network,
    Server,
}

/// The file the code of a built-in function is in.
fn kind(built_in: &BuiltIn) -> Kind {
    match (built_in.modules.first().copied(), built_in.name) {
        // Each does as one of another module.
        (_, "url_unescape" | "browser_fetch") => Kind::Network,
        (_, "network_serve") => Kind::Machine,
        (_, "pack_fields" | "unpack_fields") => Kind::Data,
        (None, _) => Kind::Language,
        (Some("files" | "system" | "updates" | "time" | "random"), _) => Kind::Machine,
        (Some("json" | "regex" | "hashing" | "images" | "zip" | "html"), _) => Kind::Data,
        (Some("http" | "network"), _) => Kind::Network,
        (Some("server" | "trace"), _) => Kind::Server,
        (Some("sql" | crate::redis::MODULE | crate::stores::MODULE), _) => Kind::Database,
        _ => Kind::Interface,
    }
}

/// A row of the table without code here: a mistake in the compiler.
fn no_code(name: &str, span: Span) -> CodegenError {
    CodegenError::new(
        format!("internal error: no code for the built-in `{name}`"),
        span,
    )
}

impl<'ctx> Generator<'ctx, '_> {
    /// A call of a built-in function; `None` when `name` is not one.
    pub(super) fn built_in_call(
        &mut self,
        name: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Result<Option<Value<'ctx>>> {
        let Some(built_in) = crate::built_ins::find(name) else {
            return Ok(None);
        };
        let name = built_in.name;
        if name == "asset" {
            return self.asset(span).map(Some);
        }
        let names = built_in.parameters();
        let hints = vec![None; names.len()];
        let Some(values) = self.evaluate_arguments(&names, &hints, arguments, span)? else {
            return Ok(Some(self.never()));
        };
        if !crate::graph::acts_on_nothing(name) {
            self.call_runtime(super::LIMIT_CHECK, &[])?;
        }
        if built_in.is_operation() {
            return self.operation(name, values).map(Some);
        }
        let made = match kind(built_in) {
            Kind::Data => self.data_built_in(name, values, span),
            Kind::Database => self.database_built_in(name, arguments, values, span),
            Kind::Interface => self.interface_built_in(name, values, span),
            Kind::Language => self.language_built_in(name, values, span),
            Kind::Machine => self.machine_built_in(name, values, span),
            Kind::Network => self.network_built_in(name, values, span),
            Kind::Server => self.server_built_in(name, values, span),
        };
        made.map(Some)
    }

    /// A part of the runtime with several operations: `security_run` is its
    /// `destrier_security_run`, given the operation and its fields as text.
    fn operation(&mut self, name: &str, values: Vec<Value<'ctx>>) -> Result<Value<'ctx>> {
        let texts: Vec<_> = values.iter().map(|value| value.value).collect();
        let value = self.call_runtime_value(&format!("destrier_{name}"), &texts)?;
        for text in texts {
            self.release(text, &CType::String)?;
        }
        Ok(Value {
            value,
            ty: CType::String,
        })
    }

    /// `asset("images/hero.png")`: the file's bytes, read now and kept in
    /// the program as a constant.
    fn asset(&mut self, span: Span) -> Result<Value<'ctx>> {
        let Some(bytes) = self.checked.assets.get(&span) else {
            return Err(CodegenError::new(
                "internal error: an asset that was not read",
                span,
            ));
        };
        let bytes = bytes.clone();
        let pointer = self.bytes_literal(&bytes);
        Ok(Value {
            value: pointer.into(),
            ty: CType::Bytes,
        })
    }

    /// The `T ! FileError` result of a file operation. On failure, `slot`
    /// holds the error message. Takes ownership of `path`.
    fn file_result(
        &mut self,
        path: Value<'ctx>,
        success_type: CType,
        success: BasicValueEnum<'ctx>,
        failed: inkwell::values::IntValue<'ctx>,
        slot: inkwell::values::PointerValue<'ctx>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let instance = self
            .default_instance(self.file_error)
            .expect("FileError has concrete fields");
        let ty = CType::fallible(success_type, CType::Class(instance));
        let good = self.append_block("file.success");
        let bad = self.append_block("file.failure");
        self.builder.build_conditional_branch(failed, bad, good)?;
        self.builder.position_at_end(good);
        self.release(path.value, &CType::String)?;
        let good_value = self.success(success, &ty)?;
        let good_end = self.current_block();
        self.builder.position_at_end(bad);
        let message = self.builder.build_load(self.pointer_type(), slot, "")?;
        let error = self.build_object(
            instance,
            vec![
                path,
                Value {
                    value: message,
                    ty: CType::String,
                },
            ],
            span,
        )?;
        let bad_value = self.failure(error.value, &ty)?;
        let bad_end = self.current_block();
        let merge = self.append_block("file.end");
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row of the table without code stops the compiler only when a program
    /// calls it: this says so at once.
    #[test]
    fn every_row_has_code() {
        // Replaced by other code before this one is written.
        const REPLACED: [&str; 4] = ["to_json", "asset", "sql_batch_of", "sql_column_of"];
        for built_in in crate::built_ins::BUILT_INS {
            if built_in.is_operation() || REPLACED.contains(&built_in.name) {
                continue;
            }
            let kind = kind(built_in);
            let code = match kind {
                Kind::Data => include_str!("data.rs"),
                Kind::Database => include_str!("database.rs"),
                Kind::Interface => include_str!("interface.rs"),
                Kind::Language => include_str!("language.rs"),
                Kind::Machine => include_str!("machine.rs"),
                Kind::Network => include_str!("network.rs"),
                Kind::Server => include_str!("server.rs"),
            };
            let written = match built_in.name {
                crate::expect::COMPARED => "crate::expect::COMPARED".to_string(),
                crate::equality::ORDER => "crate::equality::ORDER".to_string(),
                name => format!("{name:?}"),
            };
            assert!(code.contains(&written), "no {written} in {kind:?}");
        }
    }
}
