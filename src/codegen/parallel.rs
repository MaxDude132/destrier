//! Running the statements of a block on the thread pool (build step 5).
//!
//! When the dependency graph of a block says that some of its work can
//! overlap, each statement becomes a *node*: a function of its own that reads
//! the bindings it needs from the block's *frame* and stores the binding it
//! makes there. The block itself becomes a call to `destrier_run_block` with a
//! constant table of the nodes and of the graph's edges; the runtime starts
//! each node once every node it waits for has finished, and returns once all
//! of them are done. The bindings then move from the frame into the scope of
//! the block, as if the statements had run in order.
//!
//! The frame is an array of pointers to slots in the stack frame of the
//! function running the block. Slot `i` of each kind belongs to statement
//! `i`:
//!
//! | Slots | Contents |
//! | --- | --- |
//! | captures | values from around the block that the statements read (borrowed) |
//! | bindings | the value each binding statement makes (owned by the frame) |
//! | exits | what the function returns when this statement leaves it early |
//! | result | the value of the last statement, which is the block's value |
//!
//! Every slot starts zeroed, so releasing a slot whose statement never ran
//! (because an earlier statement left the function) does nothing.
//!
//! Granularity: spawning a task costs far more than an addition, so a block
//! only runs on the pool when one of its statements does real work (calls a
//! function of the program, calls a function value, runs a loop or touches a
//! file) and that statement does not depend, directly or not, on every other
//! statement of the block. Everything else runs in order, as before. The
//! value of a function body's last statement is computed after the others,
//! in the function itself, so a tail call stays a tail call.

use super::types::CType;
use super::{Generator, Result, Returns, Value};
use crate::graph::{
    BlockGraph, Branching, Edge, FilePath, Overlap, ProgramGraph, Reason, Target, Targets,
    conflict, released_by_branch,
};
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use inkwell::IntPredicate;
use inkwell::module::Linkage;
use inkwell::values::{BasicValueEnum, PointerValue};
use std::collections::BTreeSet;
use std::rc::Rc;

/// The dependency graph of one block, as code generation needs it.
pub struct BlockPlan {
    pub nodes: Vec<PlanNode>,
    /// The parameter names of the function the block is in, for file
    /// targets named by a parameter.
    pub parameters: Rc<Vec<String>>,
}

pub struct PlanNode {
    pub span: Span,
    /// The statement may leave the function (`?`, `!`, `return`, `fail`).
    pub may_exit: bool,
    /// The statement acts on no target.
    pub pure: bool,
    /// Every target the statement may act on.
    pub effects: Targets,
    pub after: Vec<(usize, Vec<Reason>)>,
    pub branches: Option<Branching>,
}

/// Collects the graph of every block, by the span of the block.
pub fn plans(graph: &ProgramGraph) -> HashMap<Span, Rc<BlockPlan>> {
    let mut plans = HashMap::default();
    for function in &graph.functions {
        let parameters = Rc::new(function.parameters.clone());
        collect(&function.body, &parameters, &mut plans);
    }
    plans
}

fn collect(
    block: &BlockGraph,
    parameters: &Rc<Vec<String>>,
    plans: &mut HashMap<Span, Rc<BlockPlan>>,
) {
    let nodes = block
        .nodes
        .iter()
        .map(|node| PlanNode {
            span: node.span,
            may_exit: node.may_exit,
            pure: node.effects.is_empty(),
            effects: node.effects.clone(),
            after: node
                .after
                .iter()
                .map(|Edge { node, reasons }| (*node, reasons.clone()))
                .collect(),
            branches: node.branches.clone(),
        })
        .collect();
    plans.insert(
        block.span,
        Rc::new(BlockPlan {
            nodes,
            parameters: parameters.clone(),
        }),
    );
    for node in &block.nodes {
        for (_, child) in &node.children {
            collect(child, parameters, plans);
        }
    }
}

/// What the function of a node needs while it is compiled.
pub(super) struct NodeState<'ctx> {
    /// The node's two parameters: the frame and the runtime's block.
    frame: PointerValue<'ctx>,
    block: PointerValue<'ctx>,
    index: u32,
    /// The frame slot for what the function returns when it leaves early.
    exit_slot: u32,
    /// The type stored there, once the node leaves somewhere.
    exit_type: Option<CType>,
    /// For each branch of the statement, by the span of its body: the edges
    /// (waiting node, edge index) released as soon as the branch is chosen.
    drops: HashMap<Span, Vec<(u32, u32)>>,
}

/// Where a check node finds a path.
enum PathSource {
    Literal(String),
    Slot(u32),
}

/// A name narrowed by a statement that always leaves when the name is absent
/// or failed, for the statements after it.
struct Narrowing {
    node: usize,
    narrowing: super::lower::ExitNarrowing,
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    /// Compiles the statements as a parallel block when that is worth it,
    /// returning the block's value; `None` when they should run in order.
    pub(super) fn lower_parallel(
        &mut self,
        statements: &[&Statement],
        span: Span,
        used: bool,
    ) -> Result<Option<Value<'ctx>>> {
        // Working out a return type compiles into a scratch function, and
        // the debugger runs statements in order.
        if self.debugging()
            || self.in_order.contains(&span)
            || matches!(self.state().returns.base(), Returns::Inferring(_))
        {
            return Ok(None);
        }
        let Some(plan) = self.plans.get(&span).cloned() else {
            return Ok(None);
        };
        if plan.nodes.len() != statements.len()
            || plan
                .nodes
                .iter()
                .zip(statements)
                .any(|(node, statement)| node.span != statement_span(statement))
        {
            return Ok(None);
        }
        // An interface module's code works on one widget at a time, and that
        // of `server` and `sql` on one request or statement: a block
        // of it with nothing to wait for runs in order, compiled into its
        // function (drawing a page of rows ran a million such blocks). What
        // the functions given to it do (the app's way to draw or measure)
        // counts as nothing to wait for.
        let name = self.state().function.get_name().to_string_lossy();
        if crate::modules::is_short_steps_name(&name)
            && plan.nodes.iter().all(|node| {
                node.effects
                    .iter()
                    .all(|target| matches!(target, Target::Argument(_) | Target::Any))
            })
        {
            return Ok(None);
        }
        let tail = self.state().tail;
        // The last statement of a function body stays in the function, after
        // the others, so that a tail call stays a tail call.
        let inline_last = tail && matches!(statements.last(), Some(Statement::Expression(_)));
        let count = statements.len() - usize::from(inline_last);
        let barriers = self.exit_barriers(&statements[..count], &plan);
        if !self.worth_running_in_parallel(&statements[..count], &plan, &barriers) {
            return Ok(None);
        }
        self.state().tail = false;
        let profile = self.split_profiles.get(&span).copied();
        let value = self.emit_parallel(statements, &plan, count, used, &barriers, profile, tail)?;
        Ok(Some(value))
    }

    /// The condition of a split statement (see [`super::split`]): whether
    /// the block of its parts should run now, which the runtime answers
    /// from the pool's idle threads and the block's profile. The profile is
    /// made here and given to the block when it is compiled next. In the
    /// plain copy of a function (see `lower_function_body_with`), `false`.
    pub(super) fn lower_split_gate(&mut self, span: Span) -> Result<Value<'ctx>> {
        let bool_type = self.context.bool_type();
        if self.plain_statements {
            return Ok(Value {
                value: bool_type.const_zero().into(),
                ty: CType::Bool,
            });
        }
        let profile = self.new_profile();
        if let Some(block) = self.split_gates.get(&span).copied() {
            self.split_profiles.insert(block, profile);
        }
        let i32_type = self.context.i32_type();
        let wanted = self
            .call_runtime_value("destrier_split_wanted", &[profile.into()])?
            .into_int_value();
        let wanted = self.builder.build_int_compare(
            IntPredicate::NE,
            wanted,
            i32_type.const_zero(),
            "wanted",
        )?;
        Ok(Value {
            value: wanted.into(),
            ty: CType::Bool,
        })
    }

    /// Edges (earlier, later) keeping a statement that may call a recursive
    /// function from starting before an earlier statement that may leave
    /// the function has finished (see recursion.rs).
    fn exit_barriers(&self, statements: &[&Statement], plan: &BlockPlan) -> Vec<(usize, usize)> {
        let bound: Vec<&str> = statements
            .iter()
            .filter_map(|statement| match statement {
                Statement::Binding { name, .. } => Some(name.name.as_str()),
                _ => None,
            })
            .collect();
        let is_local = |name: &str| bound.contains(&name) || self.lookup(name).is_some();
        let mut barriers = Vec::new();
        for (later, statement) in statements.iter().enumerate() {
            if !(0..later).any(|earlier| plan.nodes[earlier].may_exit) {
                continue;
            }
            if !self.recursion.may_recurse(statement, &is_local) {
                continue;
            }
            for (earlier, node) in plan.nodes[..later].iter().enumerate() {
                if node.may_exit {
                    barriers.push((earlier, later));
                }
            }
        }
        barriers
    }

    /// True when two statements doing real work do not depend on each other,
    /// directly or not. One beside statements that only read a field or
    /// build a value gains nothing from the pool, and while a block is on it
    /// every reference is counted with atomic steps (an app's frames took a
    /// third longer on 4 threads than on one).
    fn worth_running_in_parallel(
        &self,
        statements: &[&Statement],
        plan: &BlockPlan,
        barriers: &[(usize, usize)],
    ) -> bool {
        let count = statements.len();
        if count < 2 || statements.iter().any(|statement| reads_together(statement)) {
            return false;
        }
        // before[i][j]: statement i waits for statement j, directly or not.
        let mut before = vec![vec![false; count]; count];
        for index in 0..count {
            let extra = barriers
                .iter()
                .filter(|(_, later)| *later == index)
                .map(|(earlier, _)| *earlier);
            let waits: Vec<usize> = plan.nodes[index]
                .after
                .iter()
                .map(|(earlier, _)| *earlier)
                .chain(extra)
                .collect();
            for earlier in &waits {
                if *earlier >= count {
                    continue;
                }
                before[index][*earlier] = true;
                let further = before[*earlier].clone();
                for (reached, through) in before[index].iter_mut().zip(further) {
                    *reached |= through;
                }
            }
        }
        let working: Vec<usize> = (0..count)
            .filter(|index| self.does_work(statements[*index]))
            .collect();
        working.iter().enumerate().any(|(position, later)| {
            working[..position]
                .iter()
                .any(|earlier| !before[*later][*earlier])
        })
    }

    /// Whether a statement may do enough work to be worth a task of its own.
    pub(super) fn does_work(&self, statement: &Statement) -> bool {
        let expression = match statement {
            Statement::Binding { value, .. } => value,
            Statement::Expression(expression) => expression,
            Statement::Function(_) => {
                unreachable!("local functions are lifted out before this phase")
            }
        };
        let mut found = false;
        visit(expression, &mut |expression| match &expression.kind {
            ExpressionKind::For { .. } => found = true,
            ExpressionKind::Call { callee, .. } => match &callee.kind {
                ExpressionKind::Name(name) => {
                    let built_in = crate::built_ins::find(name);
                    let builtin_file = built_in.is_some_and(|built_in| {
                        !matches!(
                            built_in.name,
                            "print" | "eprint" | "panic" | "exit" | "expect"
                        )
                    });
                    let program_function = self.function_names.contains_key(name);
                    let class = self.class_names.contains_key(name);
                    // `Map(...)` and `Set(...)` build a collection from the
                    // items written in the call (visited on their own), like
                    // a list literal: a default `aria: Map<...> = Map()`
                    // is no task's worth of work.
                    let collection =
                        matches!(name.as_str(), "Map" | "Set") && self.lookup(name).is_none();
                    let value = !program_function && !class && !collection && built_in.is_none();
                    if builtin_file || program_function || value {
                        found = true;
                    }
                }
                ExpressionKind::Field { field, .. } => {
                    let cheap = matches!(
                        field.name.as_str(),
                        "to_string"
                            | "to_int"
                            | "to_float"
                            | "length"
                            | "is_empty"
                            | "get"
                            | "with"
                            | "first"
                            | "last"
                            | "absolute"
                            | "square_root"
                            | "sine"
                            | "cosine"
                            | "tangent"
                            | "arc_sine"
                            | "arc_cosine"
                            | "arc_tangent"
                            | "exponential"
                            | "log"
                            | "log10"
                            | "floor"
                            | "ceiling"
                            | "round"
                            | "power"
                            | "starts_with"
                            | "ends_with"
                    );
                    if !cheap {
                        found = true;
                    }
                }
                _ => found = true,
            },
            _ => {}
        });
        found
    }

    /// `tail`: nothing of the function runs after the block.
    #[allow(clippy::too_many_arguments)]
    fn emit_parallel(
        &mut self,
        statements: &[&Statement],
        plan: &BlockPlan,
        count: usize,
        used: bool,
        barriers: &[(usize, usize)],
        profile: Option<PointerValue<'ctx>>,
        tail: bool,
    ) -> Result<Value<'ctx>> {
        // The names each statement reads, and which come from around the
        // block.
        let mut reads: Vec<Vec<String>> = Vec::new();
        let mut bound_by: HashMap<String, usize> = HashMap::default();
        let mut captures: Vec<(String, BasicValueEnum<'ctx>, CType)> = Vec::new();
        for (index, statement) in statements[..count].iter().enumerate() {
            let mut names = Vec::new();
            collect_statement_names(statement, &mut names);
            let mut unique = Vec::new();
            for name in names {
                if unique.contains(&name) {
                    continue;
                }
                if !bound_by.contains_key(&name)
                    && !captures.iter().any(|(other, _, _)| *other == name)
                    && let Some(local) = self.lookup(&name)
                {
                    captures.push((name.clone(), local.value, local.ty.clone()));
                }
                unique.push(name);
            }
            reads.push(unique);
            if let Statement::Binding { name, .. } = statement {
                bound_by.insert(name.name.clone(), index);
            }
        }
        let capture_count = captures.len() as u32;
        let binding_slot = |index: usize| capture_count + index as u32;
        let exit_slot = |index: usize| capture_count + (count + index) as u32;
        let result_slot = capture_count + 2 * count as u32;
        let frame_length = result_slot + 1;

        // Edge indices: the graph's edges first, then the edges that
        // narrowing adds, as they are found.
        let mut edges: Vec<(usize, usize, bool)> = Vec::new(); // (from, to, droppable reasons)
        let mut edge_reasons: Vec<Vec<Reason>> = Vec::new();
        for (index, node) in plan.nodes[..count].iter().enumerate() {
            for (earlier, reasons) in &node.after {
                edges.push((*earlier, index, true));
                edge_reasons.push(reasons.clone());
            }
        }
        for (earlier, later) in barriers {
            edges.push((*earlier, *later, false));
            edge_reasons.push(Vec::new());
        }

        // The statements that take a value out of the frame, to hand it on
        // or add to it in place.
        let taken = self.taken(
            &statements[..count],
            &reads,
            &bound_by,
            tail,
            &mut edges,
            &mut edge_reasons,
        );

        let block_owner = self.enclosing_name().unwrap_or_else(|| "block".to_string());
        let block_name = self.fresh_inside("block");
        let pointer = self.pointer_type();
        let i32_type = self.context.i32_type();
        let node_type = i32_type.fn_type(&[pointer.into(), pointer.into(), i32_type.into()], false);

        let mut functions = Vec::new();
        let mut binding_types: Vec<Option<CType>> = vec![None; count];
        // Bindings whose value never comes (`pile = match zone { ... => fail
        // ... }` in the copy where every arm fails): a statement reading one
        // never runs, so it is not lowered.
        let mut never_bound = vec![false; count];
        let mut exit_types: Vec<Option<CType>> = vec![None; count];
        let mut result_type: Option<CType> = None;
        let mut never = false;
        let mut narrowings: Vec<Narrowing> = Vec::new();
        let last = statements.len() - 1;
        for (index, statement) in statements[..count].iter().copied().enumerate() {
            // After the function and the statement's line (`count.line12`)
            // when the source is known, as `dst graph` shows it.
            let name = match self.line_name(statement_span(statement)) {
                Some(line) => format!("{}.{line}", block_owner),
                None => format!("{block_name}.node{index}"),
            };
            let function = self
                .module
                .add_function(&name, node_type, Some(Linkage::Private));
            functions.push(function);
            // Edges this node can release as soon as it picks a branch.
            let drops = self.branch_drops(plan, index, &edges, &edge_reasons);

            // The bindings it reads: (name, frame slot, type).
            let mut inputs: Vec<(String, u32, CType)> = Vec::new();
            for name in &reads[index] {
                if let Some(&earlier) = bound_by.get(name)
                    && earlier < index
                {
                    if let Some(ty) = &binding_types[earlier] {
                        inputs.push((name.clone(), binding_slot(earlier), ty.clone()));
                    }
                } else if let Some(position) =
                    captures.iter().position(|(other, _, _)| other == name)
                {
                    inputs.push((name.clone(), position as u32, captures[position].2.clone()));
                }
            }
            let dead = reads[index].iter().any(|name| {
                bound_by
                    .get(name)
                    .is_some_and(|&earlier| earlier < index && never_bound[earlier])
            });
            // Statements narrowing a name it reads must come first.
            let mut narrowed = Vec::new();
            for narrowing in &narrowings {
                let read: Vec<super::lower::NarrowedName> = narrowing
                    .narrowing
                    .names
                    .iter()
                    .filter(|narrowed| reads[index].contains(&narrowed.name))
                    .cloned()
                    .collect();
                if !read.is_empty() {
                    edges.push((narrowing.node, index, false));
                    edge_reasons.push(Vec::new());
                    narrowed.extend(read);
                }
            }

            let is_result = index == last && matches!(statement, Statement::Expression(_));
            let returns = Returns::Node(Box::new(self.state().returns.clone()));
            let ((made, exited, narrowing), _) = self.with_function(function, returns, |this| {
                let frame = function
                    .get_nth_param(0)
                    .expect("frame")
                    .into_pointer_value();
                let block = function
                    .get_nth_param(1)
                    .expect("block")
                    .into_pointer_value();
                this.state().node = Some(NodeState {
                    frame,
                    block,
                    index: index as u32,
                    exit_slot: exit_slot(index),
                    exit_type: None,
                    drops,
                });
                this.push_scope();
                let mut held = Vec::new();
                for (name, slot, ty) in &inputs {
                    let value = this.load_frame_slot(frame, *slot, ty)?;
                    let takes = taken.contains(&(index, name.clone())) && can_be_taken(ty);
                    if takes {
                        let slot = this.frame_slot(frame, *slot)?;
                        this.builder.build_store(slot, this.null())?;
                        held.push((name.clone(), slot));
                    }
                    this.bind(name, value, ty.clone(), takes);
                }
                this.narrow_names(&narrowed)?;
                this.probe_statement(statement)?;
                let made = match statement {
                    _ if dead => None,
                    Statement::Binding { .. } => {
                        let value = this.lower_binding_value(statement)?;
                        if value.ty != CType::Never {
                            let slot = this.frame_slot(frame, binding_slot(index))?;
                            this.builder.build_store(slot, value.value)?;
                        }
                        Some(value.ty)
                    }
                    Statement::Function(_) => {
                        unreachable!("local functions are lifted out before this phase")
                    }
                    Statement::Expression(expression) => {
                        let value = this.lower_expression(expression, is_result && used)?;
                        if is_result {
                            if value.ty != CType::Never {
                                let slot = this.frame_slot(frame, result_slot)?;
                                this.builder.build_store(slot, value.value)?;
                            }
                            Some(value.ty)
                        } else {
                            let ty = value.ty.clone();
                            this.discard(value)?;
                            (ty == CType::Never).then_some(CType::Never)
                        }
                    }
                };
                let narrowing = match (this.exit_narrowing.take(), statement) {
                    (Some(narrowing), Statement::Expression(expression))
                        if narrowing.span == expression.span =>
                    {
                        Some(narrowing)
                    }
                    _ => None,
                };
                // What the statement did not hand on goes back.
                for (name, slot) in held {
                    let scope = this.state().scopes.last_mut().expect("the node's scope");
                    let local = scope.iter_mut().find(|local| local.name == name);
                    if let Some(local) = local.filter(|local| local.owned) {
                        local.owned = false;
                        let value = local.value;
                        this.builder.build_store(slot, value)?;
                    }
                }
                this.pop_scope()?;
                let zero = this.context.i32_type().const_zero();
                this.builder.build_return(Some(&zero))?;
                let exited = this
                    .state()
                    .node
                    .as_ref()
                    .and_then(|node| node.exit_type.clone());
                Ok((made, exited, narrowing))
            })?;
            if let Some(narrowing) = narrowing {
                narrowings.push(Narrowing {
                    node: index,
                    narrowing,
                });
            }
            exit_types[index] = exited;
            if dead {
                never_bound[index] = matches!(statement, Statement::Binding { .. });
            }
            match (statement, made) {
                (_, Some(CType::Never)) => {
                    never = true;
                    never_bound[index] = matches!(statement, Statement::Binding { .. });
                }
                (Statement::Binding { .. }, Some(ty)) => binding_types[index] = Some(ty),
                (Statement::Expression(_), Some(ty)) if is_result => result_type = Some(ty),
                _ => {}
            }
        }

        // Nodes that compare file paths known only at run time, and release
        // the edges between effects on files that turn out to differ.
        let graph_edges = edges.len();
        let mut path_readers: Vec<(usize, usize)> = Vec::new();
        for edge in 0..graph_edges {
            let (from, to, droppable) = edges[edge];
            if !droppable {
                continue;
            }
            let Some(pairs) = self.path_pairs(plan, from, &edge_reasons[edge]) else {
                continue;
            };
            let mut resolved = Vec::new();
            let mut waits = BTreeSet::new();
            let mut resolve = |path: &FilePath| -> Option<PathSource> {
                let name = match path {
                    FilePath::Literal(text) => return Some(PathSource::Literal(text.clone())),
                    FilePath::Local(name) => name.clone(),
                    FilePath::Parameter(index) => plan.parameters.get(*index)?.clone(),
                    FilePath::Computed => return None,
                };
                if let Some(&binder) = bound_by.get(&name) {
                    if binding_types[binder] != Some(CType::String) {
                        return None;
                    }
                    waits.insert(binder);
                    return Some(PathSource::Slot(binding_slot(binder)));
                }
                let position = captures.iter().position(|(other, _, _)| *other == name)?;
                (captures[position].2 == CType::String).then_some(PathSource::Slot(position as u32))
            };
            for (first, second) in &pairs {
                match (resolve(first), resolve(second)) {
                    (Some(first), Some(second)) => resolved.push((first, second)),
                    _ => {
                        resolved.clear();
                        break;
                    }
                }
            }
            if resolved.is_empty() {
                continue;
            }
            let check = functions.len();
            let function = self.path_check(&block_name, check, &resolved, (to, edge))?;
            functions.push(function);
            for binder in waits {
                edges.push((binder, check, false));
                path_readers.push((binder, check));
            }
        }

        // Drop after last use: a binding no statement after the block reads
        // is released by a small task once every statement reading it is
        // done, instead of when the block ends.
        let mut read_after = Vec::new();
        for statement in &statements[count..] {
            collect_statement_names(statement, &mut read_after);
        }
        for (binder, statement) in statements[..count].iter().enumerate() {
            let Statement::Binding { name, .. } = statement else {
                continue;
            };
            let Some(ty) = binding_types[binder].clone() else {
                continue;
            };
            if !ty.is_counted()
                || read_after.contains(&name.name)
                || narrowings.iter().any(|narrowing| {
                    narrowing
                        .narrowing
                        .names
                        .iter()
                        .any(|narrowed| narrowed.name == name.name)
                })
            {
                continue;
            }
            let mut waits: BTreeSet<usize> = BTreeSet::from([binder]);
            for (reader, names) in reads.iter().enumerate() {
                if reader > binder && names.contains(&name.name) {
                    waits.insert(reader);
                }
            }
            for (path_binder, check) in &path_readers {
                if *path_binder == binder {
                    waits.insert(*check);
                }
            }
            let drop = functions.len();
            let function = self.drop_node(&block_name, drop, binding_slot(binder), &ty)?;
            functions.push(function);
            for waited in waits {
                edges.push((waited, drop, false));
            }
        }

        // The table the runtime reads.
        let info = self.block_info(&block_name, &functions, &edges, count, profile)?;

        // The frame, in this function's stack frame.
        let frame_array = pointer.array_type(frame_length);
        let frame = self.entry_alloca_llvm(frame_array.into())?;
        let mut lent = Vec::new();
        for (index, (name, value, ty)) in captures.iter().enumerate() {
            let slot = self.entry_alloca(ty)?;
            self.builder.build_store(slot, *value)?;
            self.set_frame_slot(frame, index as u32, slot)?;
            if can_be_taken(ty) && taken.iter().any(|(_, other)| other == name) {
                lent.push((name, slot, ty));
            }
        }
        let mut binding_slots = Vec::new();
        for (index, ty) in binding_types.iter().enumerate() {
            binding_slots.push(match ty {
                Some(ty) => Some(self.zeroed_frame_slot(frame, binding_slot(index), ty)?),
                None => None,
            });
        }
        let mut exit_slots = Vec::new();
        for (index, ty) in exit_types.iter().enumerate() {
            exit_slots.push(match ty {
                Some(ty) => Some((
                    index,
                    self.zeroed_frame_slot(frame, exit_slot(index), ty)?,
                    ty.clone(),
                )),
                None => None,
            });
        }
        let result = match &result_type {
            Some(ty) if *ty != CType::Never => {
                Some(self.zeroed_frame_slot(frame, result_slot, ty)?)
            }
            _ => None,
        };

        let winner = self
            .call_runtime_value("destrier_run_block", &[info.into(), frame.into()])?
            .into_int_value();

        // What is left of the values statements could take: nothing when one
        // did.
        for (name, slot, ty) in lent {
            self.consume_local(name);
            let value = self.builder.build_load(self.llvm_type(ty), slot, "")?;
            self.bind(name, value, ty.clone(), true);
        }

        // The bindings move into the block's scope.
        for (index, statement) in statements[..count].iter().enumerate() {
            if let (Statement::Binding { name, .. }, Some(slot), Some(ty)) =
                (statement, binding_slots[index], &binding_types[index])
            {
                let value = self.builder.build_load(self.llvm_type(ty), slot, "")?;
                self.bind(&name.name, value, ty.clone(), true);
            }
        }
        for narrowing in &narrowings {
            self.narrow_names(&narrowing.narrowing.names)?;
        }

        // Leaving early: the earliest exit wins, the others are released.
        let exits: Vec<(usize, PointerValue<'ctx>, CType)> =
            exit_slots.into_iter().flatten().collect();
        if !exits.is_empty() {
            for (index, slot, ty) in &exits {
                let keep = self.builder.build_int_compare(
                    IntPredicate::EQ,
                    winner,
                    i32_type.const_int(*index as u64, false),
                    "",
                )?;
                let release = self.append_block("exit.release");
                let next = self.append_block("exit.next");
                self.builder.build_conditional_branch(keep, next, release)?;
                self.builder.position_at_end(release);
                let value = self.builder.build_load(self.llvm_type(ty), *slot, "")?;
                self.release(value, ty)?;
                self.builder.build_unconditional_branch(next)?;
                self.builder.position_at_end(next);
            }
            for (index, slot, ty) in &exits {
                let leaves = self.builder.build_int_compare(
                    IntPredicate::EQ,
                    winner,
                    i32_type.const_int(*index as u64, false),
                    "",
                )?;
                let leave = self.append_block("exit.leave");
                let next = self.append_block("exit.next");
                self.builder.build_conditional_branch(leaves, leave, next)?;
                self.builder.position_at_end(leave);
                // The block's last statement may have run alongside the
                // statement that left; its value (zero when it did not run)
                // is no one's now.
                if let (Some(result_ty), Some(result_slot)) = (&result_type, result) {
                    let unused =
                        self.builder
                            .build_load(self.llvm_type(result_ty), result_slot, "")?;
                    self.release(unused, result_ty)?;
                }
                let value = self.builder.build_load(self.llvm_type(ty), *slot, "")?;
                self.leave_with_exit_value(value)?;
                self.builder.position_at_end(next);
            }
        }
        if never {
            // A statement that never finishes normally: the block only ends
            // by leaving the function.
            self.builder.build_unreachable()?;
            self.start_dead_block();
            return Ok(Value {
                value: self.unit_value(),
                ty: CType::Never,
            });
        }

        if count < statements.len() {
            // The last statement, in the function itself.
            self.state().tail = true;
            let statement = statements[last];
            let value = self.lower_statement(statement, used)?;
            self.state().tail = false;
            self.apply_exit_narrowing(statement)?;
            return Ok(value);
        }
        Ok(match (result_type, result) {
            (Some(ty), Some(slot)) => Value {
                value: self.builder.build_load(self.llvm_type(&ty), slot, "")?,
                ty,
            },
            _ => Value {
                value: self.unit_value(),
                ty: CType::Unit,
            },
        })
    }

    /// The statements that read a binding for the last time on some path
    /// (see reuse.rs), and that binding, when its value can leave the frame
    /// then: the function or the frame holds it, and no statement reading it
    /// can run at the same time. For that, new edges make a statement with no
    /// work of its own wait for the others, and the statements after an `if`
    /// that returns the value wait for it.
    fn taken(
        &self,
        statements: &[&Statement],
        reads: &[Vec<String>],
        bound_by: &HashMap<String, usize>,
        tail: bool,
        edges: &mut Vec<(usize, usize, bool)>,
        reasons: &mut Vec<Vec<Reason>>,
    ) -> HashSet<(usize, String)> {
        let count = statements.len();
        let mut taken = HashSet::default();
        let works: Vec<bool> = statements
            .iter()
            .map(|statement| self.does_work(statement))
            .collect();
        for (index, statement) in statements.iter().enumerate() {
            let expression = match statement {
                Statement::Binding { value, .. } => value,
                Statement::Expression(expression) => expression,
                Statement::Function(_) => continue,
            };
            let mut names: Vec<String> = Vec::new();
            visit(expression, &mut |expression| {
                let name = super::reuse::binding(expression)
                    .or_else(|| super::reuse::binding_field(expression).map(|(name, _)| name));
                if let Some(name) = name
                    && self.last_uses.contains(expression)
                    && !names.iter().any(|other| other == name)
                {
                    names.push(name.to_string());
                }
            });
            for name in names {
                // Named in the statement itself: not the block's binding.
                if !reads[index].contains(&name) {
                    continue;
                }
                let binder = bound_by.get(&name).copied();
                let held = match binder {
                    Some(binder) => binder < index,
                    // The function's reference is the frame's only when the
                    // function needs it no more once the block is done.
                    None => {
                        tail && self
                            .lookup(&name)
                            .is_some_and(|local| local.owned && can_be_taken(&local.ty))
                    }
                };
                if !held {
                    continue;
                }
                let before = waits(edges, reasons, count);
                let mut added = Vec::new();
                let readers = (0..count).filter(|other| *other != index);
                let ordered = readers
                    .filter(|other| reads[*other].contains(&name))
                    .all(|other| {
                        let (first, second) = (index.min(other), index.max(other));
                        if !before[second][first] {
                            added.push((first, second, false));
                        }
                        // A value read for the last time before another
                        // statement reads it is on its way out of the
                        // function: what follows can wait to know.
                        before[second][first] || !works[first] || !works[second] || other > index
                    });
                if !ordered {
                    continue;
                }
                let (old_edges, old_reasons) = (edges.len(), reasons.len());
                reasons.extend(added.iter().map(|_| Vec::new()));
                edges.extend(added);
                // Work that could run at the same time still can.
                let after = waits(edges, reasons, count);
                let slower = (0..count).any(|second| {
                    (0..second).any(|first| {
                        let leaving = second > index && (first == index || before[index][first]);
                        works[first]
                            && works[second]
                            && after[second][first]
                            && !before[second][first]
                            && !leaving
                    })
                });
                if slower {
                    edges.truncate(old_edges);
                    reasons.truncate(old_reasons);
                } else {
                    taken.insert((index, name));
                }
            }
        }
        taken
    }

    /// The edges node `index` may release once it has chosen a branch, by
    /// the span of the branch's body: those whose only reasons are targets
    /// the branch (and what runs before any branch) cannot act on.
    fn branch_drops(
        &self,
        plan: &BlockPlan,
        index: usize,
        edges: &[(usize, usize, bool)],
        reasons: &[Vec<Reason>],
    ) -> HashMap<Span, Vec<(u32, u32)>> {
        let mut drops = HashMap::default();
        let Some(branching) = &plan.nodes[index].branches else {
            return drops;
        };
        for (span, arm) in &branching.arms {
            let Some(span) = span else { continue };
            let mut acted: Targets = branching.always.clone();
            acted.extend(arm.iter().cloned());
            let mut released = Vec::new();
            for (edge, (from, to, droppable)) in edges.iter().enumerate() {
                if *from != index || !droppable {
                    continue;
                }
                if released_by_branch(&acted, &reasons[edge]) {
                    released.push((*to as u32, edge as u32));
                }
            }
            if !released.is_empty() {
                drops.insert(*span, released);
            }
        }
        drops
    }

    /// A profile for the runtime when calling this function value on many
    /// values at once cannot change what the program does (it acts on no
    /// target), or a null pointer.
    pub(super) fn purity_profile(&mut self, function: &Expression) -> BasicValueEnum<'ctx> {
        let pure = match &function.kind {
            ExpressionKind::Name(name) => {
                self.lookup(name).is_none() && self.pure_functions.contains(name)
            }
            // A function written inside another, with the bindings it reads:
            // they never change, so any thread may read them.
            ExpressionKind::Partial { function, .. } => self.pure_functions.contains(function),
            ExpressionKind::Field { object, field } => {
                match self.checked.expression_types.get(&object.span) {
                    Some(crate::types::Type::Class(class)) => {
                        let class_name = self.checked.types.classes[*class].name.clone();
                        self.pure_functions
                            .contains(&format!("{class_name}.{}", field.name))
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if pure {
            self.new_profile().into()
        } else {
            self.pointer_type().const_null().into()
        }
    }

    /// Whether every statement of a block acts on no target.
    pub(super) fn block_is_pure(&self, block: &Block) -> bool {
        self.plans.get(&block.span).is_some_and(|plan| {
            plan.nodes.len() == block.statements.len() && plan.nodes.iter().all(|node| node.pure)
        })
    }

    /// A zeroed profile the runtime fills with how long calls take.
    pub(super) fn new_profile(&mut self) -> PointerValue<'ctx> {
        let i64_type = self.context.i64_type();
        let pointer_type = self.context.ptr_type(inkwell::AddressSpace::default());
        // runs, average, depth limit, the order of an in-order run, and how
        // long runs take on the pool and in order.
        let profile_type = self.context.struct_type(
            &[
                i64_type.into(),
                i64_type.into(),
                i64_type.into(),
                pointer_type.into(),
                i64_type.into(),
                i64_type.into(),
            ],
            false,
        );
        let name = self.fresh("profile");
        let profile = self.module.add_global(profile_type, None, &name);
        profile.set_initializer(&profile_type.const_zero());
        profile.set_linkage(Linkage::Private);
        profile.as_pointer_value()
    }

    /// Called where the body of a branch starts: in the function of a node,
    /// releases the edges that this branch makes unnecessary.
    /// For an edge whose only reasons are files that may be the same: each
    /// pair of paths (later statement, earlier statement) to compare. `None`
    /// when some reason cannot be settled by comparing paths.
    fn path_pairs(
        &self,
        plan: &BlockPlan,
        earlier: usize,
        reasons: &[Reason],
    ) -> Option<Vec<(FilePath, FilePath)>> {
        if reasons.is_empty() {
            return None;
        }
        let mut pairs = Vec::new();
        for reason in reasons {
            let Reason::MaybeTarget(target @ Target::File(path, _)) = reason else {
                return None;
            };
            for other in &plan.nodes[earlier].effects {
                match (conflict(target, other), other) {
                    (Overlap::Different, _) => {}
                    (Overlap::Maybe, Target::File(other_path, _)) => {
                        pairs.push((path.clone(), other_path.clone()));
                    }
                    _ => return None,
                }
            }
        }
        (!pairs.is_empty()).then_some(pairs)
    }

    /// `i32 check(frame, block, index)`: releases the edge when every pair
    /// of paths names different files.
    fn path_check(
        &mut self,
        block_name: &str,
        index: usize,
        pairs: &[(PathSource, PathSource)],
        (to, edge): (usize, usize),
    ) -> Result<inkwell::values::FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let i32_type = self.context.i32_type();
        let node_type = i32_type.fn_type(&[pointer.into(), pointer.into(), i32_type.into()], false);
        let function = self.module.add_function(
            &format!("{block_name}.paths{index}"),
            node_type,
            Some(Linkage::Private),
        );
        let saved = self.builder.get_insert_block();
        let entry = self.context.append_basic_block(function, "entry");
        let release = self.context.append_basic_block(function, "release");
        let done = self.context.append_basic_block(function, "done");
        self.builder.position_at_end(entry);
        let frame = function
            .get_nth_param(0)
            .expect("frame")
            .into_pointer_value();
        let block = function
            .get_nth_param(1)
            .expect("block")
            .into_pointer_value();
        let mut same = self.context.bool_type().const_zero();
        for (first, second) in pairs {
            let load = |this: &mut Self, source: &PathSource| -> Result<BasicValueEnum<'ctx>> {
                Ok(match source {
                    PathSource::Literal(text) => this.string_literal(text).into(),
                    PathSource::Slot(slot) => this.load_frame_slot(frame, *slot, &CType::String)?,
                })
            };
            let first = load(self, first)?;
            let second = load(self, second)?;
            let result = self
                .call_runtime_value("destrier_same_file", &[first, second])?
                .into_int_value();
            same = self.builder.build_or(same, result, "")?;
        }
        self.builder.build_conditional_branch(same, done, release)?;
        self.builder.position_at_end(release);
        let pair = self
            .context
            .struct_type(&[i32_type.into(), i32_type.into()], false);
        let array = pair.const_array(&[pair.const_named_struct(&[
            i32_type.const_int(to as u64, false).into(),
            i32_type.const_int(edge as u64, false).into(),
        ])]);
        let name = self.fresh("released");
        let global = self.module.add_global(array.get_type(), None, &name);
        global.set_initializer(&array);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        self.call_runtime(
            "destrier_release_edges",
            &[
                block.into(),
                i32_type.const_int(index as u64, false).into(),
                global.as_pointer_value().into(),
                i32_type.const_int(1, false).into(),
            ],
        )?;
        self.builder.build_unconditional_branch(done)?;
        self.builder.position_at_end(done);
        self.builder.build_return(Some(&i32_type.const_zero()))?;
        if let Some(saved) = saved {
            self.builder.position_at_end(saved);
        }
        Ok(function)
    }

    /// `i32 drop(frame, block, index)`: releases a binding's value and
    /// zeroes its slot, so that the end of the block releases nothing.
    fn drop_node(
        &mut self,
        block_name: &str,
        index: usize,
        slot: u32,
        ty: &CType,
    ) -> Result<inkwell::values::FunctionValue<'ctx>> {
        let pointer = self.pointer_type();
        let i32_type = self.context.i32_type();
        let node_type = i32_type.fn_type(&[pointer.into(), pointer.into(), i32_type.into()], false);
        let function = self.module.add_function(
            &format!("{block_name}.drop{index}"),
            node_type,
            Some(Linkage::Private),
        );
        let saved = self.builder.get_insert_block();
        let entry = self.context.append_basic_block(function, "entry");
        self.builder.position_at_end(entry);
        let frame = function
            .get_nth_param(0)
            .expect("frame")
            .into_pointer_value();
        let memory = self.frame_slot(frame, slot)?;
        let value = self.builder.build_load(self.llvm_type(ty), memory, "")?;
        self.builder.build_store(memory, self.zero(ty))?;
        self.release(value, ty)?;
        self.builder.build_return(Some(&i32_type.const_zero()))?;
        if let Some(saved) = saved {
            self.builder.position_at_end(saved);
        }
        Ok(function)
    }

    pub(super) fn enter_branch(&mut self, span: Span) -> Result<()> {
        let Some(node) = self.state().node.as_mut() else {
            return Ok(());
        };
        let Some(released) = node.drops.remove(&span) else {
            return Ok(());
        };
        let block = node.block;
        let index = node.index;
        let i32_type = self.context.i32_type();
        let pair = self
            .context
            .struct_type(&[i32_type.into(), i32_type.into()], false);
        let entries: Vec<_> = released
            .iter()
            .map(|(to, edge)| {
                pair.const_named_struct(&[
                    i32_type.const_int(*to as u64, false).into(),
                    i32_type.const_int(*edge as u64, false).into(),
                ])
            })
            .collect();
        let array = pair.const_array(&entries);
        let name = self.fresh("released");
        let global = self.module.add_global(array.get_type(), None, &name);
        global.set_initializer(&array);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        self.call_runtime(
            "destrier_release_edges",
            &[
                block.into(),
                i32_type.const_int(index as u64, false).into(),
                global.as_pointer_value().into(),
                i32_type.const_int(released.len() as u64, false).into(),
            ],
        )?;
        Ok(())
    }

    /// Stores what the function returns, in the function of a node.
    pub(super) fn store_exit_value(&mut self, value: BasicValueEnum<'ctx>) -> Result<()> {
        let base = self.state().returns.base().clone();
        let ty = match base {
            Returns::Known(ty) => ty,
            _ => CType::String,
        };
        let node = self
            .state()
            .node
            .as_mut()
            .expect("in the function of a node");
        node.exit_type = Some(ty);
        let (frame, slot) = (node.frame, node.exit_slot);
        let pointer = self.frame_slot(frame, slot)?;
        self.builder.build_store(pointer, value)?;
        Ok(())
    }

    /// The constant table describing a block to the runtime.
    fn block_info(
        &mut self,
        name: &str,
        functions: &[inkwell::values::FunctionValue<'ctx>],
        edges: &[(usize, usize, bool)],
        statement_count: usize,
        profile: Option<PointerValue<'ctx>>,
    ) -> Result<PointerValue<'ctx>> {
        let i32_type = self.context.i32_type();
        let pointer = self.pointer_type();
        let successor = self
            .context
            .struct_type(&[i32_type.into(), i32_type.into()], false);
        let node_info = self.context.struct_type(
            &[
                pointer.into(),
                i32_type.into(),
                i32_type.into(),
                pointer.into(),
            ],
            false,
        );
        let mut nodes = Vec::new();
        for (index, function) in functions.iter().enumerate() {
            let predecessors = edges.iter().filter(|(_, to, _)| *to == index).count();
            let successors: Vec<_> = edges
                .iter()
                .enumerate()
                .filter(|(_, (from, _, _))| *from == index)
                .map(|(edge, (_, to, _))| {
                    successor.const_named_struct(&[
                        i32_type.const_int(*to as u64, false).into(),
                        i32_type.const_int(edge as u64, false).into(),
                    ])
                })
                .collect();
            let successors_pointer = if successors.is_empty() {
                pointer.const_null()
            } else {
                let array = successor.const_array(&successors);
                let global = self.module.add_global(
                    array.get_type(),
                    None,
                    &format!("{name}.successors{index}"),
                );
                global.set_initializer(&array);
                global.set_constant(true);
                global.set_linkage(Linkage::Private);
                global.as_pointer_value()
            };
            nodes.push(node_info.const_named_struct(&[
                function.as_global_value().as_pointer_value().into(),
                i32_type.const_int(predecessors as u64, false).into(),
                i32_type.const_int(successors.len() as u64, false).into(),
                successors_pointer.into(),
            ]));
        }
        let nodes_array = node_info.const_array(&nodes);
        let nodes_global =
            self.module
                .add_global(nodes_array.get_type(), None, &format!("{name}.nodes"));
        nodes_global.set_initializer(&nodes_array);
        nodes_global.set_constant(true);
        nodes_global.set_linkage(Linkage::Private);
        // Written by the runtime: how long the block's runs take.
        // A split statement's gate reads the same profile.
        let profile = match profile {
            Some(profile) => profile,
            None => self.new_profile(),
        };
        let info_type = self.context.struct_type(
            &[
                i32_type.into(),
                i32_type.into(),
                pointer.into(),
                pointer.into(),
                i32_type.into(),
            ],
            false,
        );
        let info = info_type.const_named_struct(&[
            i32_type.const_int(functions.len() as u64, false).into(),
            i32_type.const_int(edges.len() as u64, false).into(),
            nodes_global.as_pointer_value().into(),
            profile.into(),
            i32_type.const_int(statement_count as u64, false).into(),
        ]);
        let global = self.module.add_global(info_type, None, name);
        global.set_initializer(&info);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        Ok(global.as_pointer_value())
    }

    /// The address of entry `slot` of a frame.
    fn frame_slot(&self, frame: PointerValue<'ctx>, slot: u32) -> Result<PointerValue<'ctx>> {
        let pointer = self.pointer_type();
        let entry = unsafe {
            self.builder.build_gep(
                pointer,
                frame,
                &[self.context.i32_type().const_int(slot as u64, false)],
                "",
            )?
        };
        Ok(self
            .builder
            .build_load(pointer, entry, "")?
            .into_pointer_value())
    }

    fn set_frame_slot(
        &self,
        frame: PointerValue<'ctx>,
        slot: u32,
        value: PointerValue<'ctx>,
    ) -> Result<()> {
        let pointer = self.pointer_type();
        let entry = unsafe {
            self.builder.build_gep(
                pointer,
                frame,
                &[self.context.i32_type().const_int(slot as u64, false)],
                "",
            )?
        };
        self.builder.build_store(entry, value)?;
        Ok(())
    }

    fn load_frame_slot(
        &self,
        frame: PointerValue<'ctx>,
        slot: u32,
        ty: &CType,
    ) -> Result<BasicValueEnum<'ctx>> {
        let pointer = self.frame_slot(frame, slot)?;
        Ok(self.builder.build_load(self.llvm_type(ty), pointer, "")?)
    }

    /// Stack memory for a slot, zeroed here and pointed to by the frame.
    fn zeroed_frame_slot(
        &self,
        frame: PointerValue<'ctx>,
        slot: u32,
        ty: &CType,
    ) -> Result<PointerValue<'ctx>> {
        let memory = self.entry_alloca(ty)?;
        self.builder.build_store(memory, self.zero(ty))?;
        self.set_frame_slot(frame, slot, memory)?;
        Ok(memory)
    }

    /// Stack memory of any LLVM type, allocated once in the entry block.
    pub(super) fn entry_alloca_llvm(
        &self,
        ty: inkwell::types::BasicTypeEnum<'ctx>,
    ) -> Result<PointerValue<'ctx>> {
        let function = self.current_function();
        let entry = function.get_first_basic_block().expect("entry block");
        let saved = self.current_block();
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let slot = self.builder.build_alloca(ty, "frame")?;
        self.builder.position_at_end(saved);
        Ok(slot)
    }
}

pub(super) fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
        Statement::Function(function) => function.span,
    }
}

pub(super) fn collect_statement_names(statement: &Statement, names: &mut Vec<String>) {
    let mut set = BTreeSet::new();
    let expression = match statement {
        Statement::Binding { value, .. } => value,
        Statement::Expression(expression) => expression,
        Statement::Function(_) => unreachable!("local functions are lifted out before this phase"),
    };
    visit(expression, &mut |expression| match &expression.kind {
        ExpressionKind::Name(name) => {
            set.insert(name.clone());
        }
        ExpressionKind::SelfValue => {
            set.insert("self".to_string());
        }
        _ => {}
    });
    names.extend(set);
}

/// Calls `f` on an expression and every expression inside it, including
/// inside nested blocks.
/// Whether evaluating the expression may leave the function early.
pub(super) fn may_leave(expression: &Expression) -> bool {
    let mut found = false;
    visit(expression, &mut |expression| {
        if matches!(
            expression.kind,
            ExpressionKind::PassUp(_, _) | ExpressionKind::Return(_) | ExpressionKind::Fail(_)
        ) {
            found = true;
        }
    });
    found
}

pub(super) fn visit(expression: &Expression, f: &mut impl FnMut(&Expression)) {
    f(expression);
    let block = |block: &Block, f: &mut dyn FnMut(&Expression)| {
        for statement in &block.statements {
            match statement {
                Statement::Binding { value, .. } => visit_dyn(value, f),
                Statement::Expression(expression) => visit_dyn(expression, f),
                Statement::Function(_) => {}
            }
        }
    };
    match &expression.kind {
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    visit(inner, f);
                }
            }
        }
        ExpressionKind::List(items) => items.iter().for_each(|item| visit(item, f)),
        ExpressionKind::Partial { captured, .. } => captured.iter().for_each(|item| visit(item, f)),
        ExpressionKind::Foreign(call) => call.arguments.iter().for_each(|item| visit(item, f)),
        ExpressionKind::Unary { operand, .. } => visit(operand, f),
        ExpressionKind::Binary { left, right, .. } => {
            visit(left, f);
            visit(right, f);
        }
        ExpressionKind::Call { callee, arguments } => {
            visit(callee, f);
            for argument in arguments {
                visit(&argument.value, f);
            }
        }
        ExpressionKind::Field { object, .. } => visit(object, f),
        ExpressionKind::Index { object, index } => {
            visit(object, f);
            visit(index, f);
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => visit(inner, f),
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
            ..
        } => {
            visit(subject, f);
            block(then_block, f);
            if let Some(else_block) = else_block {
                block(else_block, f);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            visit(subject, f);
            visit(when_present, f);
            visit(when_absent, f);
        }
        ExpressionKind::Is { value, .. } => visit(value, f),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            visit(condition, f);
            block(then_block, f);
            if let Some(branch) = else_branch {
                visit(branch, f);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            visit(subject, f);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    visit(guard, f);
                }
                visit(&arm.body, f);
            }
        }
        ExpressionKind::For { iterable, body, .. } => {
            visit(iterable, f);
            block(body, f);
        }
        ExpressionKind::Block(inner) | ExpressionKind::Atomic(inner) => block(inner, f),
        ExpressionKind::With { bindings, body } => {
            for binding in bindings {
                visit(&binding.value, f);
                visit(&binding.close, f);
            }
            block(body, f);
        }
        ExpressionKind::Return(value) => {
            if let Some(value) = value {
                visit(value, f);
            }
        }
        ExpressionKind::Integer(_)
        | ExpressionKind::BigInteger(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit
        | ExpressionKind::Name(_)
        | ExpressionKind::TypeApplied { .. }
        | ExpressionKind::SelfValue => {}
    }
}

fn visit_dyn(expression: &Expression, f: &mut dyn FnMut(&Expression)) {
    visit(expression, &mut |inner| f(inner));
}

/// Whether a statement claims a slot of the rows read together
/// (`sql_batch_claim`): the thread that claims it also reads for it and puts
/// what it read, since the others wait for that thread.
fn reads_together(statement: &Statement) -> bool {
    let (Statement::Binding { value, .. } | Statement::Expression(value)) = statement else {
        return false;
    };
    let mut found = false;
    visit(value, &mut |expression| {
        if let ExpressionKind::Call { callee, .. } = &expression.kind {
            found |= match &callee.kind {
                ExpressionKind::Name(name) => name.ends_with("sql_batch_claim"),
                ExpressionKind::Field { field, .. } => field.name.ends_with("sql_batch_claim"),
                _ => false,
            };
        }
    });
    found
}

/// Whether a value of this type is one reference that a statement can take
/// out of the frame, leaving null.
fn can_be_taken(ty: &CType) -> bool {
    matches!(
        ty,
        CType::List(_) | CType::Map(..) | CType::Set(_) | CType::Class(_)
    )
}

/// `waits[later][earlier]`: whether a statement always starts after another
/// one is done, directly or not. Edges for what the statements act on do not
/// count: they may be released while the block runs.
fn waits(edges: &[(usize, usize, bool)], reasons: &[Vec<Reason>], count: usize) -> Vec<Vec<bool>> {
    let mut waits = vec![vec![false; count]; count];
    for later in 0..count {
        for (index, (from, to, droppable)) in edges.iter().enumerate() {
            let stays = !droppable
                || (reasons[index].iter())
                    .any(|reason| matches!(reason, Reason::Data(_) | Reason::Guard));
            if *to != later || *from >= later || !stays {
                continue;
            }
            waits[later][*from] = true;
            let further = waits[*from].clone();
            for (reached, through) in waits[later].iter_mut().zip(further) {
                *reached |= through;
            }
        }
    }
    waits
}
