//! Borrowed parameters: skipping reference counting for values a call only
//! lends (the spec's Memory section, "borrowed parameters").
//!
//! Every function used to take its arguments owned: the caller took a
//! reference for each argument (an atomic increment) and the callee gave it
//! back when its scope ended (an atomic decrement). For an argument that is
//! one of the caller's own bindings, that is two atomic operations for
//! nothing: the caller's binding keeps the value alive for the whole call
//! anyway. A recursive helper that passes the same text and token list
//! down at every step paid them at every step.
//!
//! A borrowed parameter is lent by the caller instead. The caller passes
//! its binding as it is, and releases afterwards only what it made for the
//! call (a temporary such as `f(make())`). The callee never releases the
//! parameter; whatever reads it keeps taking a reference of its own, as
//! with any binding, so a value stored in an object, a list or a closure,
//! or returned, is counted exactly as before. Nothing a program can observe
//! changes, and the count is never lower than the number of places that
//! hold the value: the caller's binding holds it during the call.
//!
//! Parameters are borrowed unless one of these makes them owned:
//!
//! - The function gives the parameter's reference to the runtime to reuse
//!   the value in place (`items.append(item)` or `"{text},"` reading
//!   `items` or `text` for the last time, see reuse.rs). That needs the
//!   only reference, which a lender still holds. The same goes for a field
//!   of the parameter read for the last time (`made.items.append(item)`).
//! - The function hands the parameter, read for the last time, or a field of
//!   it, to a parameter that is owned: `add(state, item)` where `add` adds to
//!   a list of `state` in place. Only an owned value can be handed on, so
//!   that the callee may hold the only reference.
//! - The function puts the parameter, read for the last time, in an object
//!   it makes. The object counts it either way; owned, the caller's
//!   reference goes into it, and the caller holds the value no longer.
//! - A call in tail position passes something other than a borrowed
//!   parameter of its own, or a constant, for the parameter. The caller
//!   would have to release that value after the call, so the call could not
//!   replace the caller's frame, and deep recursion would use the stack
//!   again. Which parameters are borrowed depends on the others, so this
//!   repeats until nothing changes.
//!
//! The analysis is by syntax and conservative: a tail call to `.name(...)`
//! on a value counts for every method and enum function called `name`. The
//! code generator checks again at each tail call and makes an ordinary call
//! followed by the releases whenever an argument it lends is not safe there,
//! so a miss here costs a stack frame, never a wrong count.
//!
//! Function values (closures, bound methods, runtime dispatch) keep the
//! owned convention: the adapters that call a function with borrowed
//! parameters release those arguments after the call.

use super::Callable;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;

/// For each callable, whether each of its parameters (`self` first for a
/// method that has it) is borrowed.
pub type Borrowing = HashMap<Callable, Vec<bool>>;

/// Methods that may take their receiver's reference to reuse it in place.
const REUSING_METHODS: [&str; 4] = ["append", "append_all", "with", "without"];

struct Callee {
    callable: Callable,
    /// The parameter the receiver goes to, if it is passed.
    receiver: Option<usize>,
    /// Where the first argument goes.
    first: usize,
}

pub fn infer(
    callables: &[(Callable, &Function)],
    function_names: &HashMap<String, usize>,
    class_names: &HashMap<String, usize>,
    methods: &super::reuse::Methods,
    is_list_field: &dyn Fn(&Expression) -> bool,
) -> Borrowing {
    let parameters: HashMap<Callable, Vec<String>> = callables
        .iter()
        .map(|(callable, function)| (*callable, super::parameter_names(function)))
        .collect();
    let mut borrowing: Borrowing = parameters
        .iter()
        .map(|(callable, names)| (*callable, vec![true; names.len()]))
        .collect();

    // Parameters a method reuses in place.
    let mut last_uses = Vec::new();
    for (callable, function) in callables {
        let mut last = HashSet::default();
        super::reuse::last_uses(&function.body, methods, &mut last);
        let names = &parameters[callable];
        visit_block(&function.body, &mut |expression| {
            if let ExpressionKind::Call { callee, .. } = &expression.kind
                && let ExpressionKind::Field { object, field } = &callee.kind
                && REUSING_METHODS.contains(&field.name.as_str())
                && last.contains(&object.span)
                && let Some(name) = holder_of(object)
                && let Some(index) = names.iter().position(|other| other == name)
            {
                borrowing.get_mut(callable).expect("callable")[index] = false;
            }
            // `done + [item]` reading the list `done` for the last time adds
            // to it in place, as `append_all` does.
            if let ExpressionKind::Binary {
                operator: BinaryOperator::Add,
                left,
                ..
            } = &expression.kind
                && last.contains(&left.span)
                && let Some(name) = holder_of(left)
                && let Some(index) = names.iter().position(|other| other == name)
                && match &left.kind {
                    ExpressionKind::Field { .. } => is_list_field(left),
                    _ => is_list(&function.parameters[index]),
                }
            {
                borrowing.get_mut(callable).expect("callable")[index] = false;
            }
            // `"{out},"` reading `out` for the last time adds to it in
            // place (lower.rs, `lower_string_onto`).
            if let ExpressionKind::String(parts) = &expression.kind
                && let Some(StringPart::Interpolation(first)) = parts.first()
                && last.contains(&first.span)
                && let Some(name) = name_of(first)
                && let Some(index) = names.iter().position(|other| other == name)
            {
                borrowing.get_mut(callable).expect("callable")[index] = false;
            }
        });
        last_uses.push(last);
    }

    // Methods and enum functions by name, for calls on a value.
    let mut by_name: HashMap<&str, Vec<Callee>> = HashMap::default();
    for (callable, function) in callables {
        let name = function.name.name.as_str();
        match callable {
            Callable::Method { has_self, .. } => by_name.entry(name).or_default().push(Callee {
                callable: *callable,
                receiver: has_self.then_some(0),
                first: usize::from(*has_self),
            }),
            Callable::Function(_) => {
                // `Enum.method`, called on a value with it as `self`.
                if let Some((_, method)) = name.rsplit_once('.') {
                    by_name.entry(method).or_default().push(Callee {
                        callable: *callable,
                        receiver: Some(0),
                        first: 1,
                    })
                }
            }
        }
    }

    let mut tail_calls: Vec<(Callable, Vec<&Expression>)> = Vec::new();
    for (callable, function) in callables {
        let mut calls = Vec::new();
        tail_block(&function.body, &mut calls);
        visit_block(&function.body, &mut |expression| {
            if let ExpressionKind::Return(Some(value)) = &expression.kind {
                tail_expression(value, &mut calls);
            }
        });
        tail_calls.push((*callable, calls));
    }

    // Parameters handed on, read for the last time: which one, and the
    // callee's parameter each goes to.
    let mut handed: Vec<(Callable, usize, Callable, usize)> = Vec::new();
    let mut kept: Vec<(Callable, usize)> = Vec::new();
    for ((callable, function), last) in callables.iter().zip(&last_uses) {
        let names = &parameters[callable];
        visit_block(&function.body, &mut |expression| {
            let ExpressionKind::Call { callee, arguments } = &expression.kind else {
                return;
            };
            let given = |value: &Expression| {
                (last.contains(&value.span))
                    .then(|| holder_of(value))
                    .flatten()
                    .and_then(|name| names.iter().position(|other| other == name))
            };
            let receiver = match &callee.kind {
                ExpressionKind::Field { object, .. } => given(object),
                _ => None,
            };
            let values: Vec<Option<usize>> = (arguments.iter())
                .map(|argument| given(&argument.value))
                .collect();
            if receiver.is_none() && values.iter().all(Option::is_none) {
                return;
            }
            // A parameter that goes into a new object is counted there
            // anyway. Owned, it goes with the caller's reference, and the
            // object has the only one.
            if makes_object(callee, class_names, names) {
                for (argument, index) in arguments.iter().zip(&values) {
                    if let Some(index) = index
                        && name_of(&argument.value).is_some()
                    {
                        kept.push((*callable, *index));
                    }
                }
                return;
            }
            for target in callees(callee, function_names, class_names, &by_name, names) {
                let Some(target_names) = parameters.get(&target.callable) else {
                    continue;
                };
                if let (Some(slot), Some(index)) = (target.receiver, receiver) {
                    handed.push((*callable, index, target.callable, slot));
                }
                for (value, slot) in values.iter().zip(slots(&target, target_names, arguments)) {
                    if let (Some(index), Some(slot)) = (value, slot) {
                        handed.push((*callable, *index, target.callable, slot));
                    }
                }
            }
        });
    }

    for (callable, index) in kept {
        borrowing.get_mut(&callable).expect("callable")[index] = false;
    }

    loop {
        let mut changed = false;
        for (caller, index, target, slot) in &handed {
            if borrowing[target].get(*slot) == Some(&false) && borrowing[caller][*index] {
                borrowing.get_mut(caller).expect("callable")[*index] = false;
                changed = true;
            }
        }
        for (caller, calls) in &tail_calls {
            let names = &parameters[caller];
            for call in calls {
                let ExpressionKind::Call { callee, arguments } = &call.kind else {
                    continue;
                };
                let targets = callees(callee, function_names, class_names, &by_name, names);
                for target in targets {
                    let Some(target_names) = parameters.get(&target.callable) else {
                        continue;
                    };
                    let mut unsafe_slots = Vec::new();
                    if let (Some(slot), ExpressionKind::Field { object, .. }) =
                        (target.receiver, &callee.kind)
                        && !lent(object, names, &borrowing[caller])
                    {
                        unsafe_slots.push(slot);
                    }
                    let given = slots(&target, target_names, arguments);
                    for (argument, slot) in arguments.iter().zip(given) {
                        if let Some(slot) = slot
                            && !lent(&argument.value, names, &borrowing[caller])
                        {
                            unsafe_slots.push(slot);
                        }
                    }
                    let flags = borrowing.get_mut(&target.callable).expect("callable");
                    for slot in unsafe_slots {
                        if let Some(flag) = flags.get_mut(slot)
                            && *flag
                        {
                            *flag = false;
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    borrowing
}

/// Whether a call makes an object of its arguments: `Code(lines, text)`, or
/// `code.with(lines = lines)`.
fn makes_object(
    callee: &Expression,
    class_names: &HashMap<String, usize>,
    caller_parameters: &[String],
) -> bool {
    match &callee.kind {
        ExpressionKind::Name(name) => {
            class_names.contains_key(name) && !caller_parameters.contains(name)
        }
        ExpressionKind::Field { field, .. } => field.name == "with",
        _ => false,
    }
}

/// The parameter of `target` each argument of a call goes to.
fn slots(target: &Callee, names: &[String], arguments: &[Argument]) -> Vec<Option<usize>> {
    let mut position = target.first;
    (arguments.iter())
        .map(|argument| match &argument.name {
            Some(name) => names.iter().position(|other| *other == name.name),
            None => {
                position += 1;
                Some(position - 1)
            }
        })
        .collect()
}

/// Whether a parameter is declared as a list.
fn is_list(parameter: &Parameter) -> bool {
    matches!(
        parameter,
        Parameter::Named { type_expression, .. }
            if matches!(&type_expression.kind, TypeKind::Named { name, .. } if name.name == "List")
    )
}

fn name_of(expression: &Expression) -> Option<&str> {
    match &expression.kind {
        ExpressionKind::Name(name) => Some(name),
        ExpressionKind::SelfValue => Some("self"),
        _ => None,
    }
}

/// The binding a value is held by: `items`, or `made` for `made.items`.
fn holder_of(expression: &Expression) -> Option<&str> {
    match super::reuse::binding_field(expression) {
        Some((name, _)) => Some(name),
        None => name_of(expression),
    }
}

/// Whether a tail call can pass this value to a borrowed parameter: a
/// parameter the caller borrows itself, or a constant.
fn lent(expression: &Expression, names: &[String], borrowed: &[bool]) -> bool {
    match &expression.kind {
        ExpressionKind::Integer(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit => true,
        ExpressionKind::String(parts) => {
            parts.iter().all(|part| matches!(part, StringPart::Text(_)))
        }
        _ => name_of(expression)
            .and_then(|name| names.iter().position(|other| other == name))
            .is_some_and(|index| borrowed[index]),
    }
}

fn callees(
    callee: &Expression,
    function_names: &HashMap<String, usize>,
    class_names: &HashMap<String, usize>,
    by_name: &HashMap<&str, Vec<Callee>>,
    caller_parameters: &[String],
) -> Vec<Callee> {
    match &callee.kind {
        ExpressionKind::Name(name) => match function_names.get(name) {
            Some(index) if !caller_parameters.contains(name) => vec![Callee {
                callable: Callable::Function(*index),
                receiver: None,
                first: 0,
            }],
            _ => Vec::new(),
        },
        ExpressionKind::Field { object, field } => {
            let static_class = match &object.kind {
                ExpressionKind::Name(name) if !caller_parameters.contains(name) => {
                    class_names.get(name).copied()
                }
                _ => None,
            };
            let mut found = Vec::new();
            for candidate in by_name.get(field.name.as_str()).into_iter().flatten() {
                match (static_class, candidate.callable) {
                    // `Class.function(...)`: no receiver.
                    (Some(class), Callable::Method { class: owner, .. }) if class == owner => found
                        .push(Callee {
                            callable: candidate.callable,
                            receiver: None,
                            first: 0,
                        }),
                    (Some(_), _) => {}
                    (None, _) => found.push(Callee { ..*candidate }),
                }
            }
            if static_class.is_some()
                && let ExpressionKind::Name(class) = &object.kind
                && let Some(index) = function_names.get(&format!("{class}.{}", field.name))
            {
                found.push(Callee {
                    callable: Callable::Function(*index),
                    receiver: None,
                    first: 0,
                });
            }
            found
        }
        _ => Vec::new(),
    }
}

fn tail_block<'a>(block: &'a Block, calls: &mut Vec<&'a Expression>) {
    block_results(block, &mut |value| {
        if matches!(value.kind, ExpressionKind::Call { .. }) {
            calls.push(value);
        }
    });
}

fn tail_expression<'a>(expression: &'a Expression, calls: &mut Vec<&'a Expression>) {
    results(expression, &mut |value| {
        if matches!(value.kind, ExpressionKind::Call { .. }) {
            calls.push(value);
        }
    });
}

/// Calls `visit` on every expression whose value may be the block's.
pub(super) fn block_results<'a>(block: &'a Block, visit: &mut dyn FnMut(&'a Expression)) {
    if let Some(Statement::Expression(last)) = block.statements.last() {
        results(last, visit);
    }
}

/// Calls `visit` on every expression whose value may be the expression's:
/// itself, or the ends of its branches.
pub(super) fn results<'a>(expression: &'a Expression, visit: &mut dyn FnMut(&'a Expression)) {
    match &expression.kind {
        ExpressionKind::Block(block) => block_results(block, visit),
        ExpressionKind::If {
            then_block,
            else_branch,
            ..
        } => {
            block_results(then_block, visit);
            if let Some(branch) = else_branch {
                results(branch, visit);
            }
        }
        ExpressionKind::Match { arms, .. } => {
            for arm in arms {
                results(&arm.body, visit);
            }
        }
        ExpressionKind::Presence {
            then_block,
            else_block,
            ..
        } => {
            block_results(then_block, visit);
            if let Some(block) = else_block {
                block_results(block, visit);
            }
        }
        ExpressionKind::Choose {
            when_present,
            when_absent,
            ..
        } => {
            results(when_present, visit);
            results(when_absent, visit);
        }
        _ => visit(expression),
    }
}

pub(super) fn visit_block<'a>(block: &'a Block, visit: &mut dyn FnMut(&'a Expression)) {
    for statement in &block.statements {
        match statement {
            Statement::Binding { value, .. } => visit_expression(value, visit),
            Statement::Expression(expression) => visit_expression(expression, visit),
            Statement::Function(function) => visit_block(&function.body, visit),
        }
    }
}

/// Calls `visit` on the expression and every expression inside it.
pub(super) fn visit_expression<'a>(
    expression: &'a Expression,
    visit: &mut dyn FnMut(&'a Expression),
) {
    visit(expression);
    match &expression.kind {
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    visit_expression(inner, visit);
                }
            }
        }
        ExpressionKind::List(items) => items.iter().for_each(|item| visit_expression(item, visit)),
        ExpressionKind::Partial { captured, .. } => captured
            .iter()
            .for_each(|item| visit_expression(item, visit)),
        ExpressionKind::Foreign(call) => call
            .arguments
            .iter()
            .for_each(|item| visit_expression(item, visit)),
        ExpressionKind::Unary { operand, .. } => visit_expression(operand, visit),
        ExpressionKind::Binary { left, right, .. } => {
            visit_expression(left, visit);
            visit_expression(right, visit);
        }
        ExpressionKind::Call { callee, arguments } => {
            visit_expression(callee, visit);
            for argument in arguments {
                visit_expression(&argument.value, visit);
            }
        }
        ExpressionKind::Field { object, .. } => visit_expression(object, visit),
        ExpressionKind::Index { object, index } => {
            visit_expression(object, visit);
            visit_expression(index, visit);
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => visit_expression(inner, visit),
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
            ..
        } => {
            visit_expression(subject, visit);
            visit_block(then_block, visit);
            if let Some(block) = else_block {
                visit_block(block, visit);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            visit_expression(subject, visit);
            visit_expression(when_present, visit);
            visit_expression(when_absent, visit);
        }
        ExpressionKind::Is { value, .. } => visit_expression(value, visit),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            visit_expression(condition, visit);
            visit_block(then_block, visit);
            if let Some(branch) = else_branch {
                visit_expression(branch, visit);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            visit_expression(subject, visit);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    visit_expression(guard, visit);
                }
                visit_expression(&arm.body, visit);
            }
        }
        ExpressionKind::For { iterable, body, .. } => {
            visit_expression(iterable, visit);
            visit_block(body, visit);
        }
        ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => visit_block(block, visit),
        ExpressionKind::With { bindings, body } => {
            for binding in bindings {
                visit_expression(&binding.value, visit);
                visit_expression(&binding.close, visit);
            }
            visit_block(body, visit);
        }
        ExpressionKind::Return(Some(value)) => visit_expression(value, visit),
        _ => {}
    }
}
