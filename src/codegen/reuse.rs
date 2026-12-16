//! Reusing a list in place when nothing else holds it (the spec's Memory
//! section: "in-place reuse when unique").
//!
//! `items.append(item)` makes a new list. When `items` is a binding the
//! function owns and this is the last time anything reads it, on every path,
//! the binding's reference can be handed to the runtime instead of being
//! released afterwards. The runtime then checks the reference count: when it
//! is 1, no other value can see the list, and the item is added in place, so
//! that building a list one item at a time takes linear time, not quadratic.
//! Otherwise it copies as before. Nothing a program can observe changes.
//!
//! This file finds those last uses, by syntax: a name is read for the last
//! time when no later statement of any enclosing block reads it, no other
//! part of the enclosing expressions does either (they may still hold it
//! borrowed), and the code around it is only blocks, calls, operators,
//! `if`, `match` and `return`. Inside loops, lazy `for`, `??`, `&&`, `||`,
//! presence checks and closures nothing counts, which keeps the analysis
//! simple and safe.

use crate::source::Span;
use crate::syntax::*;
use std::collections::HashSet;

/// Names that may be read after the code being looked at.
#[derive(Clone, Default)]
struct Live(HashSet<String>);

impl Live {
    fn with(&self, names: &[String]) -> Live {
        let mut set = self.0.clone();
        set.extend(names.iter().cloned());
        Live(set)
    }

    fn contains(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// The spans of the `Name` expressions in a function body that read their
/// binding for the last time.
pub fn last_uses(body: &Block, found: &mut HashSet<Span>) {
    // Under the debugger a value is never taken over: it shows them all.
    if crate::probes::mode() == Some(crate::probes::Mode::Debug) {
        return;
    }
    block(body, &Live::default(), found);
}

fn names_in(expression: &Expression) -> Vec<String> {
    let mut names = Vec::new();
    super::lower::collect_names(expression, &mut names);
    names
}

fn names_in_statement(statement: &Statement) -> Vec<String> {
    let mut names = Vec::new();
    super::parallel::collect_statement_names(statement, &mut names);
    names
}

fn block(block: &Block, after: &Live, found: &mut HashSet<Span>) {
    let statements = &block.statements;
    for (index, statement) in statements.iter().enumerate() {
        let mut later = Vec::new();
        for next in &statements[index + 1..] {
            later.extend(names_in_statement(next));
        }
        let live = after.with(&later);
        match statement {
            Statement::Binding { value, .. } => expression(value, &live, found),
            Statement::Expression(value) => expression(value, &live, found),
            Statement::Function(_) => {}
        }
    }
}

/// Children that are all evaluated, in some order: each may be the last use
/// only if no other child reads the same name.
fn together(children: &[&Expression], after: &Live, found: &mut HashSet<Span>) {
    let names: Vec<Vec<String>> = children.iter().map(|child| names_in(child)).collect();
    for (index, child) in children.iter().enumerate() {
        let mut others = Vec::new();
        for (other, list) in names.iter().enumerate() {
            if other != index {
                others.extend(list.iter().cloned());
            }
        }
        expression(child, &after.with(&others), found);
    }
}

fn expression(expression_: &Expression, after: &Live, found: &mut HashSet<Span>) {
    match &expression_.kind {
        ExpressionKind::Name(name) => {
            if !after.contains(name) {
                found.insert(expression_.span);
            }
        }
        ExpressionKind::Field { object, .. } => expression(object, after, found),
        ExpressionKind::Unary { operand, .. } => expression(operand, after, found),
        ExpressionKind::Binary {
            operator: BinaryOperator::And | BinaryOperator::Or | BinaryOperator::Default,
            ..
        } => {}
        ExpressionKind::Binary { left, right, .. } => together(&[left, right], after, found),
        ExpressionKind::Index { object, index } => together(&[object, index], after, found),
        ExpressionKind::List(items) => {
            let children: Vec<&Expression> = items.iter().collect();
            together(&children, after, found);
        }
        ExpressionKind::String(parts) => {
            let children: Vec<&Expression> = parts
                .iter()
                .filter_map(|part| match part {
                    StringPart::Interpolation(inner) => Some(inner),
                    StringPart::Text(_) => None,
                })
                .collect();
            together(&children, after, found);
        }
        // `items.method(arguments)`: the arguments are evaluated, owned,
        // before the method runs, so the receiver's read is the last one
        // even when they read the same name (`counts.with(key,
        // counts.get(key) ?? 0)`). They never take it themselves.
        ExpressionKind::Call { callee, arguments }
            if matches!(&callee.kind, ExpressionKind::Field { object, .. }
                if matches!(object.kind, ExpressionKind::Name(_))) =>
        {
            let receiver = names_in(callee);
            let children: Vec<&Expression> =
                arguments.iter().map(|argument| &argument.value).collect();
            together(&children, &after.with(&receiver), found);
            // A closure among them that captures the receiver holds a
            // reference, which the runtime sees in the count.
            expression(callee, after, found);
        }
        ExpressionKind::Call { callee, arguments } => {
            let mut children: Vec<&Expression> = vec![callee];
            children.extend(arguments.iter().map(|argument| &argument.value));
            together(&children, after, found);
        }
        ExpressionKind::PassUp(inner, _) => expression(inner, after, found),
        // Nothing runs after these but the function's exit.
        ExpressionKind::Return(Some(value)) | ExpressionKind::Fail(value) => {
            expression(value, &Live::default(), found)
        }
        ExpressionKind::Block(inner) => block(inner, after, found),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            let mut branches = Vec::new();
            for statement in &then_block.statements {
                branches.extend(names_in_statement(statement));
            }
            if let Some(branch) = else_branch {
                branches.extend(names_in(branch));
            }
            expression(condition, &after.with(&branches), found);
            // `if x is Pattern` binds parts of `x` for the body.
            let branch_after = if matches!(condition.kind, ExpressionKind::Is { .. }) {
                after.with(&names_in(condition))
            } else {
                after.clone()
            };
            self::block(then_block, &branch_after, found);
            if let Some(branch) = else_branch {
                expression(branch, &branch_after, found);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            let mut in_arms = Vec::new();
            for arm in arms {
                in_arms.extend(names_in(&arm.body));
                if let Some(guard) = &arm.guard {
                    in_arms.extend(names_in(guard));
                }
            }
            expression(subject, &after.with(&in_arms), found);
            // The arms' bindings may borrow from the subject.
            let arm_after = after.with(&names_in(subject));
            for arm in arms {
                if arm.guard.is_none() {
                    expression(&arm.body, &arm_after, found);
                }
            }
        }
        // Loops, lazy code, conditional operands, closures and the rest: no
        // last uses inside.
        _ => {}
    }
}
