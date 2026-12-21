//! The code of probes (see `crate::probes`): a counter per line for
//! coverage, a call to the debugger for `dst debug`.
//!
//! Coverage adds one atomic increment before each statement of the
//! program's own files, on `destrier_coverage_counts`, an array of one
//! counter per line of code that the runtime writes to a file when the
//! program ends.
//!
//! The debugger calls `destrier_debug_probe(line, frame)` before each
//! statement, with the frame's address so that the runtime can tell a call
//! from a return when it steps. When it answers that the program stops
//! there, the probe hands it the bindings in scope, each as its type and
//! its text (what `print` shows), then waits until the debugger lets the
//! program go on.

use super::types::CType;
use super::{Generator, Result};
use crate::probes::{Lines, Mode};
use crate::stable::HashSet;
use inkwell::AddressSpace;
use inkwell::values::{BasicValueEnum, GlobalValue, PointerValue};
use inkwell::{AtomicOrdering, AtomicRMWBinOp, IntPredicate};

pub(super) struct Probes<'ctx> {
    mode: Mode,
    lines: Lines,
    /// Coverage: the counters.
    counts: Option<GlobalValue<'ctx>>,
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// Defines the globals the runtime reads to find the probes:
    /// `destrier_probe_mode` (0 none, 1 coverage, 2 debug),
    /// `destrier_probe_count`, the number of lines of code, and
    /// `destrier_coverage_counts`, a counter per line. Every native program
    /// defines all three, probes or not: the runtime refers to them, and a
    /// weak reference left undefined, which ELF linkers accept, is an error
    /// for the macOS linker.
    pub(super) fn define_probe_globals(&mut self, probes: Option<(Mode, Lines)>) {
        let i32_type = self.context.i32_type();
        let i64_type = self.context.i64_type();
        let mode = probes.as_ref().map(|(mode, _)| *mode);
        let line_count = probes.as_ref().map_or(0, |(_, lines)| lines.len());
        let mode_global = self
            .module
            .add_global(i32_type, None, "destrier_probe_mode");
        let mode_number = match mode {
            None => 0,
            Some(Mode::Coverage) => 1,
            Some(Mode::Debug) => 2,
        };
        mode_global.set_initializer(&i32_type.const_int(mode_number, false));
        mode_global.set_constant(true);
        let size = self
            .module
            .add_global(i64_type, None, "destrier_probe_count");
        size.set_initializer(&i64_type.const_int(line_count as u64, false));
        size.set_constant(true);
        let length = if mode == Some(Mode::Coverage) {
            line_count.max(1)
        } else {
            1
        };
        let array = i64_type.array_type(length as u32);
        let counts = self
            .module
            .add_global(array, None, "destrier_coverage_counts");
        counts.set_initializer(&array.const_zero());
        if let Some((mode, lines)) = probes {
            self.probes = Some(Probes {
                mode,
                lines,
                counts: (mode == Mode::Coverage).then_some(counts),
            });
        }
    }

    /// Whether the debugger's probes are on: values then live until their
    /// scope ends, so that it can show them.
    pub(super) fn debugging(&self) -> bool {
        self.probes
            .as_ref()
            .is_some_and(|probes| probes.mode == Mode::Debug)
    }

    /// The probe of the line `position` is on, when it is a line of code of
    /// the program's own files.
    pub(super) fn probe(&mut self, position: usize) -> Result<()> {
        let (Some(probes), Some(source)) = (&self.probes, self.source) else {
            return Ok(());
        };
        let Some(line) = probes.lines.probe_at(source, position) else {
            return Ok(());
        };
        // Code after a `return` has no block to go in.
        if self
            .builder
            .get_insert_block()
            .is_none_or(|block| block.get_terminator().is_some())
        {
            return Ok(());
        }
        match probes.mode {
            Mode::Coverage => {
                let counts = probes.counts.expect("coverage counters");
                let i64_type = self.context.i64_type();
                let counter = unsafe {
                    self.builder.build_in_bounds_gep(
                        counts.get_value_type().into_array_type(),
                        counts.as_pointer_value(),
                        &[
                            i64_type.const_zero(),
                            i64_type.const_int(line as u64, false),
                        ],
                        "",
                    )?
                };
                self.builder.build_atomicrmw(
                    AtomicRMWBinOp::Add,
                    counter,
                    i64_type.const_int(1, false),
                    AtomicOrdering::Monotonic,
                )?;
                Ok(())
            }
            Mode::Debug => self.debug_probe(line),
        }
    }

    fn debug_probe(&mut self, line: usize) -> Result<()> {
        let i64_type = self.context.i64_type();
        let pointer = self.pointer_type();
        let frame_address = match self.module.get_function("llvm.frameaddress.p0") {
            Some(function) => function,
            None => self.module.add_function(
                "llvm.frameaddress.p0",
                pointer.fn_type(&[self.context.i32_type().into()], false),
                None,
            ),
        };
        let frame = self
            .builder
            .build_call(
                frame_address,
                &[self.context.i32_type().const_zero().into()],
                "",
            )?
            .try_as_basic_value()
            .basic()
            .expect("an address");
        let probe = self.debug_function(
            "destrier_debug_probe",
            self.context
                .bool_type()
                .fn_type(&[i64_type.into(), pointer.into()], false),
        );
        let stops = self
            .builder
            .build_call(
                probe,
                &[i64_type.const_int(line as u64, false).into(), frame.into()],
                "",
            )?
            .try_as_basic_value()
            .basic()
            .expect("a flag")
            .into_int_value();
        let stop = self.append_block("debug.stop");
        let after = self.append_block("debug.after");
        self.builder.build_conditional_branch(stops, stop, after)?;
        self.builder.position_at_end(stop);
        // The bindings in scope, the innermost of each name, in the order
        // they were made.
        let mut seen = HashSet::default();
        let mut shown = Vec::new();
        for scope in self.state().scopes.iter().rev() {
            for local in scope.iter().rev() {
                if local.name.starts_with(' ') || !seen.insert(local.name.clone()) {
                    continue;
                }
                shown.push((local.name.clone(), local.value, local.ty.clone()));
            }
        }
        shown.reverse();
        let variable = self.debug_function(
            "destrier_debug_variable",
            self.context
                .void_type()
                .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false),
        );
        for (name, value, ty) in shown {
            if matches!(ty, CType::Unit | CType::Never | CType::None) {
                continue;
            }
            let name_text = self.c_string(&name)?;
            let type_text = self.c_string(&self.describe(&ty))?;
            let text: BasicValueEnum = match self.debug_text(value, &ty)? {
                Some(text) => text.into(),
                None => pointer.const_null().into(),
            };
            self.builder.build_call(
                variable,
                &[name_text.into(), type_text.into(), text.into()],
                "",
            )?;
        }
        let wait = self.debug_function(
            "destrier_debug_wait",
            self.context.void_type().fn_type(&[], false),
        );
        self.builder.build_call(wait, &[], "")?;
        self.builder.build_unconditional_branch(after)?;
        self.builder.position_at_end(after);
        Ok(())
    }

    fn debug_function(
        &self,
        name: &str,
        ty: inkwell::types::FunctionType<'ctx>,
    ) -> inkwell::values::FunctionValue<'ctx> {
        self.module
            .get_function(name)
            .unwrap_or_else(|| self.module.add_function(name, ty, None))
    }

    /// Whether a class without `to_string` is shown field by field:
    /// `Point(x = 1, y = 2)`, down to `depth` classes deep.
    fn shown_by_fields(&mut self, ty: &CType, depth: usize) -> bool {
        let CType::Class(instance) = ty else {
            return false;
        };
        let class = self.class_of(*instance);
        if depth == 0
            || self.class_items.get(class).is_none_or(Option::is_none)
            || self.method(class, "to_string").is_some()
            || self.enum_method(ty, "to_string").is_some()
            || self.has_exposed(ty, "to_string")
            || self.is_pair_instance(*instance)
            || self.checked.types.classes[class].fields.len()
                != self.instances[*instance].fields.len()
        {
            return false;
        }
        let fields = self.instances[*instance].fields.clone();
        fields
            .iter()
            .all(|field| self.has_debug_text_within(field, depth - 1))
    }

    /// Whether the items of a list, set or map have a text of their own.
    fn item_has_text(&mut self, item: &CType, depth: usize) -> bool {
        !matches!(
            item,
            CType::Dynamic(_) | CType::Optional(_) | CType::Fallible(..)
        ) && !self.shown_by_fields(item, depth)
            && self.has_debug_text_within(item, depth)
    }

    /// Whether the debugger can show a value of this type as text.
    fn has_debug_text_within(&mut self, ty: &CType, depth: usize) -> bool {
        if self.shown_by_fields(ty, depth) {
            return true;
        }
        match ty {
            CType::Int | CType::Float | CType::Bool | CType::String => true,
            // Items are shown by their own `to_string`.
            CType::List(item) | CType::Set(item) => self.item_has_text(item, depth),
            CType::Map(key, value) => {
                self.item_has_text(key, depth) && self.item_has_text(value, depth)
            }
            CType::Optional(inner) => self.has_debug_text_within(inner, depth),
            CType::Fallible(value, error) => {
                self.has_debug_text_within(value, depth) && self.has_debug_text_within(error, depth)
            }
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                let fields = self.instances[*instance].fields.clone();
                fields.iter().all(|field| self.item_has_text(field, depth))
            }
            CType::Class(instance) => {
                let class = self.class_of(*instance);
                class == self.file_error
                    || class == self.division_by_zero
                    || class == self.float_error
                    || class == self.key_error
                    || class == self.index_error
                    || self.enum_method(ty, "to_string").is_some()
                    || self.has_exposed(ty, "to_string")
                    || self.method(class, "to_string").is_some()
            }
            CType::Dynamic(shape) => {
                self.enum_method(ty, "to_string").is_some()
                    || self.dynamic_method(*shape, "to_string").is_some()
            }
            _ => false,
        }
    }

    /// The text of a borrowed value, as `print` shows it: a new `String`,
    /// or `None` when the type has no text (functions, generators).
    fn debug_text(
        &mut self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
    ) -> Result<Option<PointerValue<'ctx>>> {
        self.debug_text_within(value, ty, 4)
    }

    fn debug_text_within(
        &mut self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        depth: usize,
    ) -> Result<Option<PointerValue<'ctx>>> {
        if !self.has_debug_text_within(ty, depth) {
            return Ok(None);
        }
        if self.shown_by_fields(ty, depth) {
            let CType::Class(instance) = ty else {
                unreachable!("checked above")
            };
            let class = self.class_of(*instance);
            let names: Vec<String> = self.checked.types.classes[class]
                .fields
                .iter()
                .map(|(name, _)| name.clone())
                .collect();
            let fields = self.instances[*instance].fields.clone();
            let layout = self.instances[*instance].llvm;
            let class_name = self.checked.types.classes[class].name.clone();
            let mut text = self.string_literal(&format!("{class_name}(")).into();
            for (index, (name, field)) in names.iter().zip(&fields).enumerate() {
                let separator = if index == 0 { "" } else { ", " };
                let label = self.string_literal(&format!("{separator}{name} = "));
                let loaded =
                    self.load_field(layout, value.into_pointer_value(), index as u32 + 2)?;
                let shown = self
                    .debug_text_within(loaded, field, depth - 1)?
                    .expect("checked above");
                let with_label = self
                    .call_runtime_value("destrier_string_concat", &[label.into(), shown.into()])?;
                let longer =
                    self.call_runtime_value("destrier_string_concat", &[text, with_label])?;
                self.release(text, &CType::String)?;
                self.release(with_label, &CType::String)?;
                self.release(shown.into(), &CType::String)?;
                text = longer;
            }
            let end = self.string_literal(")");
            let whole = self.call_runtime_value("destrier_string_concat", &[text, end.into()])?;
            self.release(text, &CType::String)?;
            return Ok(Some(whole.into_pointer_value()));
        }
        match ty {
            CType::Optional(inner) => {
                let inner = (**inner).clone();
                let structure = value.into_struct_value();
                let present = self
                    .builder
                    .build_extract_value(structure, 0, "")?
                    .into_int_value();
                let item = self.builder.build_extract_value(structure, 1, "")?;
                let text = self.choose_text(
                    present,
                    |this| {
                        Ok(this
                            .debug_text_within(item, &inner, depth)?
                            .expect("checked"))
                    },
                    |this| Ok(this.string_literal("none")),
                )?;
                Ok(Some(text))
            }
            CType::Fallible(success, error) => {
                let (success, error) = ((**success).clone(), (**error).clone());
                let structure = value.into_struct_value();
                let failed = self
                    .builder
                    .build_extract_value(structure, 0, "")?
                    .into_int_value();
                let good = self.builder.build_extract_value(structure, 1, "")?;
                let bad = self.builder.build_extract_value(structure, 2, "")?;
                let text = self.choose_text(
                    failed,
                    |this| {
                        let inner = this
                            .debug_text_within(bad, &error, depth)?
                            .expect("checked");
                        let start = this.string_literal("Failure(");
                        let end = this.string_literal(")");
                        let opened = this.call_runtime_value(
                            "destrier_string_concat",
                            &[start.into(), inner.into()],
                        )?;
                        let whole = this
                            .call_runtime_value("destrier_string_concat", &[opened, end.into()])?;
                        this.release(inner.into(), &CType::String)?;
                        this.release(opened, &CType::String)?;
                        Ok(whole.into_pointer_value())
                    },
                    |this| {
                        Ok(this
                            .debug_text_within(good, &success, depth)?
                            .expect("checked"))
                    },
                )?;
                Ok(Some(text))
            }
            _ => {
                self.retain(value, ty)?;
                let text = self.text_of(
                    super::Value {
                        value,
                        ty: ty.clone(),
                    },
                    crate::source::Span::default(),
                )?;
                Ok(Some(text.value.into_pointer_value()))
            }
        }
    }

    /// `if flag { yes } else { no }`, each giving a `String`.
    fn choose_text(
        &mut self,
        flag: inkwell::values::IntValue<'ctx>,
        yes: impl FnOnce(&mut Self) -> Result<PointerValue<'ctx>>,
        no: impl FnOnce(&mut Self) -> Result<PointerValue<'ctx>>,
    ) -> Result<PointerValue<'ctx>> {
        let yes_block = self.append_block("debug.yes");
        let no_block = self.append_block("debug.no");
        let join = self.append_block("debug.join");
        let flag = self.builder.build_int_compare(
            IntPredicate::NE,
            flag,
            flag.get_type().const_zero(),
            "",
        )?;
        self.builder
            .build_conditional_branch(flag, yes_block, no_block)?;
        self.builder.position_at_end(yes_block);
        let yes_text = yes(self)?;
        let yes_end = self.current_block();
        self.builder.build_unconditional_branch(join)?;
        self.builder.position_at_end(no_block);
        let no_text = no(self)?;
        let no_end = self.current_block();
        self.builder.build_unconditional_branch(join)?;
        self.builder.position_at_end(join);
        let phi = self
            .builder
            .build_phi(self.context.ptr_type(AddressSpace::default()), "")?;
        phi.add_incoming(&[(&yes_text, yes_end), (&no_text, no_end)]);
        Ok(phi.as_basic_value().into_pointer_value())
    }
}
