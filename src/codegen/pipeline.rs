//! Running the iterations of a `for` statement ahead of each other.
//!
//! A `for` statement whose body starts with bindings that act on no target
//! and do real work, followed by statements that do act on targets, is split
//! in two:
//!
//! - the *prepare* part (the leading pure bindings) becomes a function that
//!   computes those bindings for one item and packs them in a small heap
//!   object. It is mapped over the loop's source like a lazy `for`
//!   expression, so the runtime computes it for many items at once on the
//!   thread pool, a window of items ahead of the loop;
//! - the *consume* part (the rest of the body) runs in the loop itself, one
//!   item after the other, in order, with the bindings unpacked from the
//!   object.
//!
//! The order of effects is therefore exactly that of a one-thread run. A
//! panic in the prepare part of an item is raised when the loop reaches that
//! item, after the effects of the items before it, as in a one-thread run.
//! Only loops whose body never leaves the function are split: computing
//! items ahead of a loop that may stop early could start work that a
//! one-thread run never does, such as a recursion that never ends.

use super::types::{CType, FunctionType};
use super::{Generator, Result, Returns, Value};
use crate::graph::{FilePath, FileUse, Target, Targets};
use crate::syntax::*;
use inkwell::values::BasicValueEnum;
use std::rc::Rc;

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// Whether a `for` statement over a list would run its items one after
    /// the other, as written: neither part of the body run ahead
    /// (`lower_pipelined_for`) nor items with effects run together
    /// (`lower_keyed_for`).
    pub(super) fn for_runs_in_order(
        &mut self,
        variable: &Identifier,
        element: &CType,
        body: &Block,
    ) -> bool {
        self.prepare_count(body) == 0 && self.keyed_for_keys(variable, element, body).is_none()
    }

    /// How many leading statements of a `for` body may run ahead of the
    /// loop, or 0 when the loop should run as written.
    fn prepare_count(&mut self, body: &Block) -> usize {
        if matches!(self.state().returns.base(), Returns::Inferring(_)) {
            return 0;
        }
        let Some(plan) = self.plans.get(&body.span).cloned() else {
            return 0;
        };
        if plan.nodes.len() != body.statements.len() {
            return 0;
        }
        // Items are computed ahead only for loops that never stop early: an
        // item after the one where the loop stops might never finish (see
        // recursion.rs).
        if body_may_leave(body) {
            return 0;
        }
        let mut count = 0;
        for (node, statement) in plan.nodes.iter().zip(&body.statements) {
            let Statement::Binding { value, .. } = statement else {
                break;
            };
            if !node.pure || super::parallel::may_leave(value) {
                break;
            }
            count += 1;
        }
        // Something must stay in the loop, or there is nothing to overlap
        // with, and something ahead must be worth a task.
        if count == body.statements.len()
            || !body.statements[..count]
                .iter()
                .any(|statement| self.does_work(statement))
        {
            return 0;
        }
        count
    }

    /// Compiles a `for` statement as a pipeline when that is worth it.
    /// Returns false, having emitted nothing, when it is not.
    pub(super) fn lower_pipelined_for(
        &mut self,
        variable: &Identifier,
        source: &Value<'ctx>,
        owned: bool,
        body: &Block,
    ) -> Result<bool> {
        let element = match &source.ty {
            CType::List(element) | CType::Generator(element) => (**element).clone(),
            _ => return Ok(false),
        };
        let count = self.prepare_count(body);
        if count == 0 {
            return Ok(false);
        }
        let (ahead, rest) = body.statements.split_at(count);

        // The values the prepare part reads from around the loop.
        let mut names = Vec::new();
        for statement in ahead {
            if let Statement::Binding { value, .. } = statement {
                super::lower::collect_names(value, &mut names);
            }
        }
        let mut captured: Vec<(String, BasicValueEnum<'ctx>, CType)> = Vec::new();
        for name in names {
            if name == variable.name || captured.iter().any(|(other, _, _)| *other == name) {
                continue;
            }
            if let Some(local) = self.lookup(&name) {
                captured.push((name, local.value, local.ty.clone()));
            }
        }
        let captured_types: Vec<CType> = captured.iter().map(|(_, _, ty)| ty.clone()).collect();
        let layout = self.closure_struct(&captured_types);

        // What the rest of the body reads from the prepare part: its
        // bindings, and the item itself when the rest uses it.
        let mut later = Vec::new();
        for statement in rest {
            super::parallel::collect_statement_names(statement, &mut later);
        }
        let mut packed: Vec<String> = ahead
            .iter()
            .filter_map(|statement| match statement {
                Statement::Binding { name, .. } if later.contains(&name.name) => {
                    Some(name.name.clone())
                }
                _ => None,
            })
            .collect();
        if later.contains(&variable.name) {
            packed.push(variable.name.clone());
        }

        // void prepare(closure, item slot, result slot)
        let pointer = self.pointer_type();
        let prepare_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh_inside("for.prepare");
        let prepare =
            self.module
                .add_function(&name, prepare_type, Some(inkwell::module::Linkage::Private));
        let names_and_types: Vec<(String, CType)> = captured
            .iter()
            .map(|(name, _, ty)| (name.clone(), ty.clone()))
            .collect();
        let variable_name = variable.name.clone();
        let element_type = element.clone();
        let packed_names = packed.clone();
        let ((packed_types, packed_layout), _) =
            self.with_function(prepare, Returns::LazyBody, |this| {
                this.push_scope();
                let closure = prepare
                    .get_nth_param(0)
                    .expect("closure")
                    .into_pointer_value();
                for (index, (name, ty)) in names_and_types.iter().enumerate() {
                    let value = this.load_field(layout, closure, index as u32 + 3)?;
                    this.bind(name, value, ty.clone(), false);
                }
                let item_slot = prepare.get_nth_param(1).expect("item").into_pointer_value();
                let item = this
                    .builder
                    .build_load(this.llvm_type(&element_type), item_slot, "")?;
                this.bind(&variable_name, item, element_type.clone(), true);
                for statement in ahead {
                    let value = this.lower_statement(statement, false)?;
                    this.discard(value)?;
                }
                let mut values = Vec::new();
                for name in &packed_names {
                    let local = this.lookup(name).expect("bound").clone();
                    values.push((local.value, local.ty));
                }
                let types: Vec<CType> = values.iter().map(|(_, ty)| ty.clone()).collect();
                let packed_layout = this.closure_struct(&types);
                let drop = this.closure_drop(&types, packed_layout)?;
                let object = this.allocate(packed_layout, drop)?;
                this.store_field(packed_layout, object, 2, this.null().into())?;
                for (index, (value, ty)) in values.iter().enumerate() {
                    this.retain(*value, ty)?;
                    this.store_field(packed_layout, object, index as u32 + 3, *value)?;
                }
                let out = prepare
                    .get_nth_param(2)
                    .expect("result")
                    .into_pointer_value();
                this.builder.build_store(out, object)?;
                this.pop_scope()?;
                this.builder.build_return(None)?;
                Ok((types, packed_layout))
            })?;

        // The mapped source: computed ahead, on the pool.
        let generator = match &source.ty {
            CType::List(_) => {
                self.call_runtime_value("destrier_list_generator", &[source.value])?
            }
            _ => {
                self.retain(source.value, &source.ty)?;
                source.value
            }
        };
        self.done_with(source, owned)?;
        let drop = self.closure_drop(&captured_types, layout)?;
        let closure = self.allocate(layout, drop)?;
        self.store_field(layout, closure, 2, self.null().into())?;
        for (index, (_, value, ty)) in captured.iter().enumerate() {
            self.retain(*value, ty)?;
            self.store_field(layout, closure, index as u32 + 3, *value)?;
        }
        // The packed object is released like a closure: through its header.
        let packed_type = CType::Function(Rc::new(FunctionType {
            parameters: Vec::new(),
            return_type: CType::Unit,
        }));
        let info = self.type_info(&packed_type)?;
        let profile = self.new_profile();
        let mapped = self.call_runtime_value(
            "destrier_generator_map",
            &[
                generator,
                closure.into(),
                prepare.as_global_value().as_pointer_value().into(),
                info.into(),
                profile.into(),
            ],
        )?;
        self.release(generator, &CType::Generator(Rc::new(element)))?;
        self.call_runtime("destrier_release", &[closure.into()])?;

        // The loop itself: the rest of the body, item after item.
        self.push_scope();
        let mapped_type = CType::Generator(Rc::new(packed_type.clone()));
        self.bind(" pipeline", mapped, mapped_type.clone(), true);
        let iterator = self.call_runtime_value("destrier_generator_start", &[mapped])?;
        self.bind(" iterator", iterator, mapped_type, true);
        let slot = self.entry_alloca(&packed_type)?;
        let header = self.append_block("for.header");
        let body_start = self.append_block("for.body");
        let exit = self.append_block("for.exit");
        self.builder.build_unconditional_branch(header)?;
        self.builder.position_at_end(header);
        let more = self
            .call_runtime_value("destrier_iterator_next", &[iterator, slot.into()])?
            .into_int_value();
        self.builder
            .build_conditional_branch(more, body_start, exit)?;
        self.builder.position_at_end(body_start);
        let object = self
            .builder
            .build_load(self.llvm_type(&packed_type), slot, "")?;
        self.push_scope();
        self.bind(" packed", object, packed_type, true);
        for (index, (name, ty)) in packed.iter().zip(&packed_types).enumerate() {
            let value =
                self.load_field(packed_layout, object.into_pointer_value(), index as u32 + 3)?;
            self.bind(name, value, ty.clone(), false);
        }
        let statements: Vec<&Statement> = rest.iter().collect();
        let value = self.lower_statements(&statements, body.span, false)?;
        self.discard(value)?;
        self.pop_scope()?;
        self.builder.build_unconditional_branch(header)?;
        self.builder.position_at_end(exit);
        self.pop_scope()?;
        Ok(true)
    }
}

/// Whether a statement of the block may leave the function.
pub(super) fn body_may_leave(body: &Block) -> bool {
    body.statements.iter().any(|statement| match statement {
        Statement::Binding { value, .. } => super::parallel::may_leave(value),
        Statement::Expression(expression) => super::parallel::may_leave(expression),
        Statement::Function(_) => false,
    })
}

/// The targets of one item of a `map` or `for` statement, as the runtime
/// compares them between items (spec item 79).
pub(super) struct ItemKey {
    web: bool,
    write: bool,
    /// `None`: the item itself names the file or URL. `Some(None)`: a path
    /// computed in the body, compared as "maybe any". `Some(Some(text))`: a
    /// path written in the source.
    path: Option<Option<String>>,
}

/// The keys of an item acting on `targets`, where `is_item` tells which
/// paths are the item itself. `None` when the items cannot overlap: a target
/// every item shares and writes (the console, a file named in the source,
/// a path computed in the body), a pause, or code the analysis cannot see.
pub(super) fn item_keys(
    targets: &Targets,
    is_item: &dyn Fn(&FilePath) -> bool,
) -> Option<Vec<ItemKey>> {
    let mut keys = Vec::new();
    for target in targets {
        let (path, usage, web) = match target {
            Target::Clock => continue,
            // Reads of a table overlap; any item writing one makes the items
            // run in order.
            Target::Table(_, _, FileUse::Read) => continue,
            Target::Table(..) => return None,
            Target::Console | Target::Pause | Target::Argument(_) | Target::Any => return None,
            Target::File(path, usage) => (path, usage, false),
            Target::Web(path, usage) => (path, usage, true),
        };
        let write = *usage == FileUse::Write;
        let path = if is_item(path) {
            None
        } else if write {
            return None;
        } else {
            match path {
                FilePath::Literal(text) => Some(Some(text.clone())),
                _ => Some(None),
            }
        };
        keys.push(ItemKey { web, write, path });
    }
    Some(keys)
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// A constant array of item keys for `destrier_list_map_keyed`, and its
    /// length.
    pub(super) fn key_table(
        &mut self,
        keys: &[ItemKey],
    ) -> Result<(BasicValueEnum<'ctx>, BasicValueEnum<'ctx>)> {
        let i32_type = self.context.i32_type();
        let pointer = self.pointer_type();
        let key_type = self.context.struct_type(
            &[
                i32_type.into(),
                i32_type.into(),
                i32_type.into(),
                pointer.into(),
            ],
            false,
        );
        let mut entries = Vec::new();
        for key in keys {
            let (source, literal) = match &key.path {
                None => (0, pointer.const_null()),
                Some(Some(text)) => (
                    1,
                    self.builder
                        .build_global_string_ptr(text, "key")?
                        .as_pointer_value(),
                ),
                Some(None) => (2, pointer.const_null()),
            };
            entries.push(key_type.const_named_struct(&[
                i32_type.const_int(key.web as u64, false).into(),
                i32_type.const_int(key.write as u64, false).into(),
                i32_type.const_int(source, false).into(),
                literal.into(),
            ]));
        }
        let array = key_type.const_array(&entries);
        let name = self.fresh("item.keys");
        let global = self.module.add_global(array.get_type(), None, &name);
        global.set_initializer(&array);
        global.set_constant(true);
        global.set_linkage(inkwell::module::Linkage::Private);
        Ok((
            global.as_pointer_value().into(),
            i32_type.const_int(keys.len() as u64, false).into(),
        ))
    }

    /// The keys of `map` over items of type `element` with this function,
    /// when the items may run at the same time: a top-level function that
    /// acts on targets the runtime can tell apart item by item.
    pub(super) fn map_keys(&self, function: &Expression, element: &CType) -> Option<Vec<ItemKey>> {
        let ExpressionKind::Name(name) = &function.kind else {
            return None;
        };
        if self.lookup(name).is_some() {
            return None;
        }
        let targets = self.function_effects.get(name)?;
        if targets.is_empty() {
            return None;
        }
        let keys = item_keys(targets, &|path| *path == FilePath::Parameter(0))?;
        if keys.iter().any(|key| key.path.is_none()) && *element != CType::String {
            return None;
        }
        Some(keys)
    }

    /// The keys telling the items of a `for` statement apart, when its items
    /// may run at the same time (see `lower_keyed_for`).
    fn keyed_for_keys(
        &mut self,
        variable: &Identifier,
        element: &CType,
        body: &Block,
    ) -> Option<Vec<ItemKey>> {
        if matches!(self.state().returns.base(), Returns::Inferring(_)) || body_may_leave(body) {
            return None;
        }
        let plan = self.plans.get(&body.span).cloned()?;
        if plan.nodes.len() != body.statements.len() {
            return None;
        }
        let mut targets = Targets::new();
        for node in &plan.nodes {
            targets.extend(node.effects.iter().cloned());
        }
        if targets.is_empty() {
            return None;
        }
        let item = FilePath::Local(variable.name.clone());
        let keys = item_keys(&targets, &|path| *path == item)?;
        if keys.iter().any(|key| key.path.is_none()) && *element != CType::String {
            return None;
        }
        Some(keys)
    }

    /// Compiles a `for` statement over a list whose items may run at the same
    /// time (spec item 79): its body acts on targets the runtime can tell
    /// apart item by item, and never leaves the function. Returns false,
    /// having emitted nothing, when it does not.
    pub(super) fn lower_keyed_for(
        &mut self,
        variable: &Identifier,
        source: &Value<'ctx>,
        owned: bool,
        body: &Block,
    ) -> Result<bool> {
        let CType::List(element) = &source.ty else {
            return Ok(false);
        };
        let element = (**element).clone();
        let Some(keys) = self.keyed_for_keys(variable, &element, body) else {
            return Ok(false);
        };

        // The bindings the body uses from around it.
        let mut names = Vec::new();
        super::lower::collect_names_in_block(body, &mut names);
        let mut captured: Vec<(String, BasicValueEnum<'ctx>, CType)> = Vec::new();
        for name in names {
            if name == variable.name || captured.iter().any(|(other, _, _)| *other == name) {
                continue;
            }
            if let Some(local) = self.lookup(&name) {
                captured.push((name, local.value, local.ty.clone()));
            }
        }
        let captured_types: Vec<CType> = captured.iter().map(|(_, _, ty)| ty.clone()).collect();
        let layout = self.closure_struct(&captured_types);

        // void body(closure, item slot, result slot), the shape of an adapter.
        let pointer = self.pointer_type();
        let body_type = self
            .context
            .void_type()
            .fn_type(&[pointer.into(), pointer.into(), pointer.into()], false);
        let name = self.fresh_inside("for.item");
        let function =
            self.module
                .add_function(&name, body_type, Some(inkwell::module::Linkage::Private));
        let names_and_types: Vec<(String, CType)> = captured
            .iter()
            .map(|(name, _, ty)| (name.clone(), ty.clone()))
            .collect();
        let variable_name = variable.name.clone();
        let element_type = element.clone();
        self.with_function(function, Returns::LazyBody, |this| {
            this.push_scope();
            let closure = function
                .get_nth_param(0)
                .expect("closure")
                .into_pointer_value();
            for (index, (name, ty)) in names_and_types.iter().enumerate() {
                let value = this.load_field(layout, closure, index as u32 + 3)?;
                this.bind(name, value, ty.clone(), false);
            }
            let item_slot = function
                .get_nth_param(1)
                .expect("item")
                .into_pointer_value();
            let item = this
                .builder
                .build_load(this.llvm_type(&element_type), item_slot, "")?;
            this.bind(&variable_name, item, element_type.clone(), true);
            let value = this.lower_block(body, false)?;
            this.discard(value)?;
            this.pop_scope()?;
            this.builder.build_return(None)?;
            Ok(())
        })?;

        let drop = self.closure_drop(&captured_types, layout)?;
        let closure = self.allocate(layout, drop)?;
        self.store_field(layout, closure, 2, self.null().into())?;
        for (index, (_, value, ty)) in captured.iter().enumerate() {
            self.retain(*value, ty)?;
            self.store_field(layout, closure, index as u32 + 3, *value)?;
        }
        let info = self.type_info(&CType::Unit)?;
        let (table, count) = self.key_table(&keys)?;
        let profile = self.new_profile();
        let results = self.call_runtime_value(
            "destrier_list_map_keyed",
            &[
                source.value,
                closure.into(),
                function.as_global_value().as_pointer_value().into(),
                info.into(),
                table,
                count,
                profile.into(),
            ],
        )?;
        self.release(results, &CType::List(Rc::new(CType::Unit)))?;
        self.call_runtime("destrier_release", &[closure.into()])?;
        self.done_with(source, owned)?;
        Ok(true)
    }
}
