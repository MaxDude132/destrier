//! Which code may run into recursion, so that it never runs ahead of a
//! statement that may leave the function.
//!
//! The thread pool runs a statement as soon as what it reads is ready, even
//! when an earlier statement may still leave the function. For most work
//! that only costs time. But recursion is how Destrier loops, and its base
//! case is usually an early exit:
//!
//! ```text
//! fun count(n: Int) -> Int {
//!     if n == 0 { return 0 }
//!     rest = count(n - 1)
//!     rest + 1
//! }
//! ```
//!
//! Starting `count(n - 1)` before the `if` has decided would recurse
//! forever. So a statement that may call a recursive function (directly or
//! through other functions) waits for every earlier statement that may
//! leave. The same rule keeps loops from computing items ahead when the loop
//! may stop early.

use super::parallel::visit;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;

/// The call graph of a program, by name: functions are `name`, methods
/// `Class.name`.
pub struct Recursion {
    /// Functions and methods that may run into a recursive call.
    reaching: HashSet<String>,
    /// Method names some method that may recurse has.
    reaching_methods: HashSet<String>,
    /// Whether calling a function value may recurse: some function used as
    /// a value may.
    values_reach: bool,
}

const UNKNOWN: &str = " value";

impl Recursion {
    pub fn new(program: &Program) -> Recursion {
        let mut functions: Vec<(String, &Block)> = Vec::new();
        let mut methods: HashMap<String, Vec<String>> = HashMap::default();
        let mut function_names = HashSet::default();
        for item in &program.items {
            match item {
                Item::Function(function) => {
                    function_names.insert(function.name.name.clone());
                    functions.push((function.name.name.clone(), &function.body));
                }
                Item::Class(class) => {
                    for method in &class.methods {
                        let name = format!("{}.{}", class.name.name, method.name.name);
                        methods
                            .entry(method.name.name.clone())
                            .or_default()
                            .push(name.clone());
                        functions.push((name, &method.body));
                    }
                }
                // `value.area()` may run the function `Shape.area`.
                Item::Enum(enumeration) => {
                    for method in &enumeration.methods {
                        methods
                            .entry(method.name.clone())
                            .or_default()
                            .push(format!("{}.{}", enumeration.name.name, method.name));
                    }
                }
                _ => {}
            }
        }
        let class_names: HashSet<String> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Class(class) => Some(class.name.name.clone()),
                _ => None,
            })
            .collect();

        // Edges: every function a body names or calls.
        let mut edges: HashMap<String, HashSet<String>> = HashMap::default();
        let mut used_as_values: HashSet<String> = HashSet::default();
        for (name, body) in &functions {
            let mut callees = HashSet::default();
            for statement in &body.statements {
                callees_of(
                    statement,
                    &function_names,
                    &class_names,
                    &methods,
                    &mut callees,
                    &mut used_as_values,
                );
            }
            edges.insert(name.clone(), callees);
        }
        edges.insert(UNKNOWN.to_string(), used_as_values);

        // A function is recursive when it reaches itself: it is in a cycle
        // of the call graph, or calls itself. It reaches recursion when it
        // reaches a recursive function. The cycles come from the strongly
        // connected components, and what reaches them from following the
        // edges backwards: both in time linear in the edges, where reading
        // every function's whole reach was quadratic.
        let names: Vec<&String> = edges.keys().collect();
        let index: HashMap<&str, usize> = names
            .iter()
            .enumerate()
            .map(|(number, name)| (name.as_str(), number))
            .collect();
        let successors: Vec<Vec<usize>> = names
            .iter()
            .map(|name| {
                edges[*name]
                    .iter()
                    .filter_map(|callee| index.get(callee.as_str()).copied())
                    .collect()
            })
            .collect();
        let component = strongly_connected(&successors);
        let mut sizes = vec![0usize; successors.len()];
        for &found in &component {
            sizes[found] += 1;
        }
        let recursive: Vec<bool> = (0..successors.len())
            .map(|node| sizes[component[node]] > 1 || successors[node].contains(&node))
            .collect();
        let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); successors.len()];
        for (node, callees) in successors.iter().enumerate() {
            for &callee in callees {
                predecessors[callee].push(node);
            }
        }
        let mut reaches = recursive.clone();
        let mut stack: Vec<usize> = (0..successors.len())
            .filter(|&node| recursive[node])
            .collect();
        while let Some(node) = stack.pop() {
            for &caller in &predecessors[node] {
                if !reaches[caller] {
                    reaches[caller] = true;
                    stack.push(caller);
                }
            }
        }
        let reaching: HashSet<String> = names
            .iter()
            .enumerate()
            .filter(|(node, _)| reaches[*node])
            .map(|(_, name)| (*name).clone())
            .collect();
        let values_reach = reaching.contains(UNKNOWN);
        let reaching_methods = methods
            .iter()
            .filter(|(_, names)| names.iter().any(|name| reaching.contains(name)))
            .map(|(method, _)| method.clone())
            .collect();
        Recursion {
            reaching,
            reaching_methods,
            values_reach,
        }
    }

    /// Whether running the statement may call a recursive function.
    /// `is_local` says whether a name is a binding where the statement is.
    pub fn may_recurse(&self, statement: &Statement, is_local: &dyn Fn(&str) -> bool) -> bool {
        let expression = match statement {
            Statement::Binding { value, .. } => value,
            Statement::Expression(expression) => expression,
            Statement::Function(_) => {
                unreachable!("local functions are lifted out before this phase")
            }
        };
        let mut found = false;
        visit(expression, &mut |expression| match &expression.kind {
            ExpressionKind::Name(name) if !is_local(name) => {
                if self.reaching.contains(name) {
                    found = true;
                }
            }
            ExpressionKind::Call { callee, .. } => match &callee.kind {
                ExpressionKind::Name(name) if is_local(name) => {
                    found |= self.values_reach;
                }
                ExpressionKind::Name(_) => {}
                ExpressionKind::Field { object, field } => match &object.kind {
                    ExpressionKind::Name(class) if !is_local(class) => {
                        if self.reaching.contains(&format!("{class}.{}", field.name)) {
                            found = true;
                        }
                    }
                    _ => {
                        if self.reaching_methods.contains(&field.name)
                            || (field.name == "call" && self.values_reach)
                        {
                            found = true;
                        }
                    }
                },
                _ => found |= self.values_reach,
            },
            ExpressionKind::Partial { function, .. } if self.reaching.contains(function) => {
                found = true;
            }
            // A bound method used as a value.
            ExpressionKind::Field { field, .. } if self.reaching_methods.contains(&field.name) => {
                found = true;
            }
            _ => {}
        });
        found
    }
}

fn callees_of(
    statement: &Statement,
    function_names: &HashSet<String>,
    class_names: &HashSet<String>,
    methods: &HashMap<String, Vec<String>>,
    callees: &mut HashSet<String>,
    used_as_values: &mut HashSet<String>,
) {
    let expression = match statement {
        Statement::Binding { value, .. } => value,
        Statement::Expression(expression) => expression,
        Statement::Function(_) => unreachable!("local functions are lifted out before this phase"),
    };
    // Names in call position are calls, not functions used as values.
    let mut called_names = HashSet::default();
    visit(expression, &mut |expression| {
        if let ExpressionKind::Call { callee, .. } = &expression.kind
            && matches!(callee.kind, ExpressionKind::Name(_))
        {
            called_names.insert(callee.span);
        }
    });
    visit(expression, &mut |expression| match &expression.kind {
        ExpressionKind::Partial { function, .. } if function_names.contains(function) => {
            callees.insert(function.clone());
            used_as_values.insert(function.clone());
        }
        ExpressionKind::Name(name) if function_names.contains(name) => {
            callees.insert(name.clone());
            if !called_names.contains(&expression.span) {
                used_as_values.insert(name.clone());
            }
        }
        ExpressionKind::Call { callee, .. } => match &callee.kind {
            ExpressionKind::Name(name) if !function_names.contains(name) => {
                // A function value (or a built-in, which never recurses).
                if !class_names.contains(name) && !is_built_in(name) {
                    callees.insert(UNKNOWN.to_string());
                }
            }
            ExpressionKind::Field { object, field } => match &object.kind {
                ExpressionKind::Name(class) if class_names.contains(class) => {
                    callees.insert(format!("{class}.{}", field.name));
                }
                _ => {
                    if let Some(names) = methods.get(&field.name) {
                        callees.extend(names.iter().cloned());
                    }
                    if field.name == "call" {
                        callees.insert(UNKNOWN.to_string());
                    }
                }
            },
            ExpressionKind::Name(_) => {}
            _ => {
                callees.insert(UNKNOWN.to_string());
            }
        },
        ExpressionKind::Field { field, .. } => {
            // A method used as a value, or `map(f)`-style calls of methods.
            if let Some(names) = methods.get(&field.name) {
                callees.extend(names.iter().cloned());
                used_as_values.extend(names.iter().cloned());
            }
        }
        _ => {}
    });
}

fn is_built_in(name: &str) -> bool {
    crate::modules::built_in_function(name).is_some()
}

/// The strongly connected component of each node of a graph given by its
/// successors (Tarjan's algorithm, without recursion so that long call
/// chains cannot overflow the stack).
fn strongly_connected(successors: &[Vec<usize>]) -> Vec<usize> {
    const UNSEEN: usize = usize::MAX;
    let count = successors.len();
    let mut order = vec![UNSEEN; count];
    let mut low = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut component = vec![UNSEEN; count];
    let mut stack = Vec::new();
    let mut next = 0;
    let mut components = 0;
    for root in 0..count {
        if order[root] != UNSEEN {
            continue;
        }
        // (node, index of the next successor to look at)
        let mut work = vec![(root, 0)];
        order[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (node, ref mut position)) = work.last_mut() {
            if let Some(&successor) = successors[node].get(*position) {
                *position += 1;
                if order[successor] == UNSEEN {
                    order[successor] = next;
                    low[successor] = next;
                    next += 1;
                    stack.push(successor);
                    on_stack[successor] = true;
                    work.push((successor, 0));
                } else if on_stack[successor] {
                    low[node] = low[node].min(order[successor]);
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == order[node] {
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component[member] = components;
                    if member == node {
                        break;
                    }
                }
                components += 1;
            }
        }
    }
    component
}
