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
//! there, the probe tells it of the bindings in scope, each with what is in
//! it, by a function made for each type (`debug_teller`), then waits until
//! the debugger lets the program go on.

use super::types::CType;
use super::{Generator, Result, Returns};
use crate::probes::{Lines, Mode};
use crate::stable::{HashMap, HashSet};
use crate::syntax::Statement;
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, FunctionValue, GlobalValue, PointerValue};
use inkwell::{AtomicOrdering, AtomicRMWBinOp, IntPredicate};

pub(super) struct Probes<'ctx> {
    mode: Mode,
    lines: Lines,
    /// Coverage: the counters.
    counts: Option<GlobalValue<'ctx>>,
    /// The debugger: the function telling it of a value, for each type.
    tellers: HashMap<CType, FunctionValue<'ctx>>,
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
                tellers: HashMap::default(),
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

    /// The probe of the line a statement starts on.
    pub(super) fn probe_statement(&mut self, statement: &Statement) -> Result<()> {
        if crate::early::is_read_early(statement) {
            return Ok(());
        }
        self.probe(super::parallel::statement_span(statement).start)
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
        for (name, value, ty) in shown {
            if matches!(ty, CType::Unit | CType::Never | CType::None) {
                continue;
            }
            let name = self.c_string(&name)?;
            self.debug_show(value, &ty, name, None)?;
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
    ) -> FunctionValue<'ctx> {
        self.module
            .get_function(name)
            .unwrap_or_else(|| self.module.add_function(name, ty, None))
    }

    /// Whether a value of this type has a text of its own: a number, a text,
    /// a class with a `to_string`. Other values are shown by what is in them.
    fn has_debug_text(&mut self, ty: &CType) -> bool {
        match ty {
            CType::Int | CType::Float | CType::Bool | CType::String | CType::Bytes => true,
            CType::Class(instance) if self.is_pair_instance(*instance) => false,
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
            _ => false,
        }
    }

    /// Tells the debugger of a borrowed value called `name`, and of what is
    /// in it, through its type's function (see [`Self::debug_teller`]).
    fn debug_show(
        &mut self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        name: PointerValue<'ctx>,
        called: Option<PointerValue<'ctx>>,
    ) -> Result<()> {
        let teller = self.debug_teller(ty)?;
        let slot = self.entry_alloca(ty)?;
        self.builder.build_store(slot, value)?;
        let called = called.unwrap_or_else(|| self.pointer_type().const_null());
        self.builder
            .build_call(teller, &[slot.into(), name.into(), called.into()], "")?;
        Ok(())
    }

    /// `void tell(ptr slot, ptr name, ptr type)`: tells the debugger of the
    /// value in `slot`, of a type written `type` (its own when null). Made
    /// once for each type; types that hold themselves call themselves.
    fn debug_teller(&mut self, ty: &CType) -> Result<FunctionValue<'ctx>> {
        let made = self
            .probes
            .as_ref()
            .and_then(|probes| probes.tellers.get(ty))
            .copied();
        if let Some(function) = made {
            return Ok(function);
        }
        let pointer = self.pointer_type();
        let function_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh("debug.tell");
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        if let Some(probes) = &mut self.probes {
            probes.tellers.insert(ty.clone(), function);
            if let CType::Dynamic(_) = ty {
                // Written last, once every class it can hold is known.
                return Ok(function);
            }
        }
        let ty = ty.clone();
        self.with_function(function, Returns::Known(CType::Unit), |this| {
            let parameter = |index| {
                function
                    .get_nth_param(index)
                    .expect("three parameters")
                    .into_pointer_value()
            };
            let (slot, name, given) = (parameter(0), parameter(1), parameter(2));
            let own = this.c_string(&this.describe(&ty))?;
            let is_own = this.builder.build_is_null(given, "")?;
            let shown = this
                .builder
                .build_select(is_own, own, given, "")?
                .into_pointer_value();
            this.debug_tell(slot, &ty, name, shown)?;
            this.builder.build_return(None)?;
            Ok(())
        })?;
        Ok(function)
    }

    fn debug_tell(
        &mut self,
        slot: PointerValue<'ctx>,
        ty: &CType,
        name: PointerValue<'ctx>,
        shown: PointerValue<'ctx>,
    ) -> Result<()> {
        let pointer = self.pointer_type();
        if matches!(ty, CType::Unit | CType::Never | CType::None) {
            return self.debug_value('n', name, shown, None);
        }
        let llvm = self.llvm_type(ty);
        let value = self.builder.build_load(llvm, slot, "")?;
        let void = self.context.void_type();
        match ty {
            CType::List(item) => {
                let teller = self.debug_teller(item)?;
                let list = self.debug_function(
                    "destrier_debug_list",
                    void.fn_type(&[pointer.into(); 4], false),
                );
                let teller = teller.as_global_value().as_pointer_value();
                self.builder.build_call(
                    list,
                    &[value.into(), name.into(), shown.into(), teller.into()],
                    "",
                )?;
            }
            CType::Set(key) | CType::Map(key, _) => {
                let null = pointer.const_null();
                let key_text = if self.has_debug_text(key) {
                    self.text_function(key, crate::source::Span::default())?
                } else {
                    null.into()
                };
                let key_teller = self.debug_teller(key)?;
                let value_teller = match ty {
                    CType::Map(_, held) => self
                        .debug_teller(held)?
                        .as_global_value()
                        .as_pointer_value(),
                    _ => null,
                };
                let map = self.debug_function(
                    "destrier_debug_map",
                    void.fn_type(&[pointer.into(); 6], false),
                );
                self.builder.build_call(
                    map,
                    &[
                        value.into(),
                        name.into(),
                        shown.into(),
                        key_text.into(),
                        key_teller.as_global_value().as_pointer_value().into(),
                        value_teller.into(),
                    ],
                    "",
                )?;
            }
            CType::Optional(inner) => {
                let present = self.is_present(value, ty)?;
                let item = self.strip(value, ty, true, false)?;
                let inner = (**inner).clone();
                self.debug_either(
                    present,
                    |this| this.debug_show(item.value, &inner, name, Some(shown)),
                    |this| this.debug_value('n', name, shown, None),
                )?;
            }
            CType::Fallible(success, error) => {
                let (success, error) = ((**success).clone(), (**error).clone());
                let failed = self.extract(value, 0)?.into_int_value();
                let good = self.extract(value, 1)?;
                let bad = self.extract(value, 2)?;
                self.debug_either(
                    failed,
                    |this| {
                        this.debug_inside('x', name, shown, None, |this| {
                            let label = this.c_string("failure")?;
                            this.debug_show(bad, &error, label, None)
                        })
                    },
                    |this| {
                        if matches!(success, CType::Unit | CType::Never | CType::None) {
                            this.debug_value('n', name, shown, None)
                        } else {
                            this.debug_show(good, &success, name, Some(shown))
                        }
                    },
                )?;
            }
            _ => {
                let text = if self.has_debug_text(ty) {
                    self.retain(value, ty)?;
                    let text = self.text_of(
                        super::Value {
                            value,
                            ty: ty.clone(),
                        },
                        crate::source::Span::default(),
                    )?;
                    Some(text.value.into_pointer_value())
                } else {
                    None
                };
                let kind = match ty {
                    CType::Int => 'i',
                    CType::Float => 'f',
                    CType::Bool => 'b',
                    CType::String => 't',
                    CType::Class(instance) if self.is_pair_instance(*instance) => 'p',
                    CType::Class(_) => 'o',
                    _ => 'v',
                };
                let CType::Class(instance) = ty else {
                    return self.debug_value(kind, name, shown, text);
                };
                let class = self.class_of(*instance);
                let fields = self.instances[*instance].fields.clone();
                let names: Vec<String> = self.checked.types.classes[class]
                    .fields
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect();
                if names.len() != fields.len() || fields.is_empty() {
                    return self.debug_value(kind, name, shown, text);
                }
                let layout = self.instances[*instance].llvm;
                let object = value.into_pointer_value();
                self.debug_inside(kind, name, shown, text, |this| {
                    for (index, (name, field)) in names.iter().zip(&fields).enumerate() {
                        if matches!(field, CType::Unit | CType::Never | CType::None) {
                            continue;
                        }
                        let held = this.load_field(layout, object, index as u32 + 2)?;
                        let label = this.c_string(name)?;
                        this.debug_show(held, field, label, None)?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    /// Tells the debugger of a value with nothing in it.
    fn debug_value(
        &mut self,
        kind: char,
        name: PointerValue<'ctx>,
        shown: PointerValue<'ctx>,
        text: Option<PointerValue<'ctx>>,
    ) -> Result<()> {
        let pointer = self.pointer_type();
        let kind_type = self.context.i32_type();
        let value = self.debug_function(
            "destrier_debug_value",
            self.context.void_type().fn_type(
                &[
                    kind_type.into(),
                    pointer.into(),
                    pointer.into(),
                    pointer.into(),
                ],
                false,
            ),
        );
        let kind = kind_type.const_int(kind as u64, false);
        let text = text.unwrap_or_else(|| pointer.const_null());
        self.builder.build_call(
            value,
            &[kind.into(), name.into(), shown.into(), text.into()],
            "",
        )?;
        Ok(())
    }

    /// Tells the debugger of a value, then of what is in it, unless enough
    /// was told.
    fn debug_inside(
        &mut self,
        kind: char,
        name: PointerValue<'ctx>,
        shown: PointerValue<'ctx>,
        text: Option<PointerValue<'ctx>>,
        inside: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let pointer = self.pointer_type();
        let kind_type = self.context.i32_type();
        let open = self.debug_function(
            "destrier_debug_open",
            self.context.bool_type().fn_type(
                &[
                    kind_type.into(),
                    pointer.into(),
                    pointer.into(),
                    pointer.into(),
                ],
                false,
            ),
        );
        let close = self.debug_function(
            "destrier_debug_close",
            self.context.void_type().fn_type(&[], false),
        );
        let kind = kind_type.const_int(kind as u64, false);
        let text = text.unwrap_or_else(|| pointer.const_null());
        let goes_on = self
            .builder
            .build_call(
                open,
                &[kind.into(), name.into(), shown.into(), text.into()],
                "",
            )?
            .try_as_basic_value()
            .basic()
            .expect("a flag")
            .into_int_value();
        self.debug_either(
            goes_on,
            |this| {
                inside(this)?;
                this.builder.build_call(close, &[], "")?;
                Ok(())
            },
            |_| Ok(()),
        )
    }

    /// `if flag { yes } else { no }`.
    fn debug_either(
        &mut self,
        flag: inkwell::values::IntValue<'ctx>,
        yes: impl FnOnce(&mut Self) -> Result<()>,
        no: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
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
        yes(self)?;
        self.builder.build_unconditional_branch(join)?;
        self.builder.position_at_end(no_block);
        no(self)?;
        self.builder.build_unconditional_branch(join)?;
        self.builder.position_at_end(join);
        Ok(())
    }

    /// The shapes the debugger tells of, and the instances of classes a
    /// value of each can hold as far as is known now, by their keys.
    fn debug_shapes(&mut self) -> Vec<(usize, Vec<(usize, usize)>)> {
        let shapes: Vec<usize> = self.probes.as_ref().map_or_else(Vec::new, |probes| {
            probes
                .tellers
                .keys()
                .filter_map(|ty| match ty {
                    CType::Dynamic(shape) => Some(*shape),
                    _ => None,
                })
                .collect()
        });
        shapes
            .into_iter()
            .map(|shape| {
                let held: Vec<usize> = self
                    .vtables
                    .keys()
                    .filter(|(_, of)| *of == shape)
                    .map(|(instance, _)| *instance)
                    .collect();
                let mut keys = HashSet::default();
                let mut cases = Vec::new();
                for instance in held {
                    let key = self.instance_key(instance);
                    if keys.insert(key) {
                        cases.push((key, instance));
                    }
                }
                (shape, cases)
            })
            .collect()
    }

    /// Makes the functions that tell of the classes held by values known by
    /// their shape. Whether there were new ones: they may need more code.
    pub(super) fn plan_debug_shapes(&mut self) -> Result<bool> {
        let mut new = false;
        for (_, cases) in self.debug_shapes() {
            for (_, instance) in cases {
                let ty = CType::Class(instance);
                let made = self
                    .probes
                    .as_ref()
                    .is_some_and(|probes| probes.tellers.contains_key(&ty));
                if !made {
                    self.debug_teller(&ty)?;
                    new = true;
                }
            }
        }
        Ok(new)
    }

    /// Writes the functions that tell of values known by their shape: which
    /// class the value is of says which other function goes on.
    pub(super) fn finish_debug_shapes(&mut self) -> Result<()> {
        for (shape, cases) in self.debug_shapes() {
            let ty = CType::Dynamic(shape);
            let function = self.debug_teller(&ty)?;
            let entry = self.context.append_basic_block(function, "entry");
            let end = self.context.append_basic_block(function, "end");
            self.builder.position_at_end(entry);
            let slot = function
                .get_nth_param(0)
                .expect("a slot")
                .into_pointer_value();
            let name = function.get_nth_param(1).expect("a name");
            let value = self.builder.build_load(self.llvm_type(&ty), slot, "")?;
            let object = self.extract(value, 0)?;
            let table = self.extract(value, 1)?.into_pointer_value();
            let held = self.builder.build_alloca(self.pointer_type(), "")?;
            self.builder.build_store(held, object)?;
            let key_slot =
                self.builder
                    .build_struct_gep(self.dynamics[shape].table, table, 0, "")?;
            let i64_type = self.context.i64_type();
            let key = self
                .builder
                .build_load(i64_type, key_slot, "")?
                .into_int_value();
            let mut blocks = Vec::new();
            for (key, instance) in cases {
                let teller = self.debug_teller(&CType::Class(instance))?;
                let block = self.context.append_basic_block(function, "case");
                self.builder.position_at_end(block);
                let null = self.pointer_type().const_null();
                self.builder
                    .build_call(teller, &[held.into(), name.into(), null.into()], "")?;
                self.builder.build_unconditional_branch(end)?;
                blocks.push((i64_type.const_int(key as u64, false), block));
            }
            self.builder.position_at_end(entry);
            self.builder.build_switch(key, end, &blocks)?;
            self.builder.position_at_end(end);
            self.builder.build_return(None)?;
        }
        Ok(())
    }
}
