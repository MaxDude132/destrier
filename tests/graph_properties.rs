//! Checks the dependency graph against the spec's ordering rule by
//! simulating run time: every program under `tests/cases` that type checks
//! is analyzed, every target the compiler could not resolve is given random
//! concrete values, and the edges the runtime would drop (a "maybe" edge whose
//! two targets turn out to differ) are removed. Then, in every block, any two
//! statements whose effects act on the same concrete target must still be
//! ordered: the later one must reach the earlier one through the edges left.

use maxlang::checker::check_program;
use maxlang::graph::{self, BlockGraph, FilePath, FunctionGraph, Reason, Target};
use maxlang::parser::parse_program;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// A target as it is at run time.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Concrete {
    Console,
    File(String),
}

/// A small deterministic random number generator (xorshift).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next() % items.len() as u64) as usize]
    }
}

struct Simulation<'a> {
    random: Random,
    /// Every concrete target the program could reach.
    universe: Vec<Concrete>,
    /// Parameters and bindings name one value for the whole function.
    named: HashMap<String, Concrete>,
    function: &'a FunctionGraph,
}

impl Simulation<'_> {
    /// The concrete targets of one symbolic target in one statement.
    fn concretize(&mut self, target: &Target) -> BTreeSet<Concrete> {
        match target {
            Target::Console => BTreeSet::from([Concrete::Console]),
            Target::File(FilePath::Literal(path)) => BTreeSet::from([Concrete::File(path.clone())]),
            Target::File(FilePath::Parameter(index)) => {
                BTreeSet::from([self.named_file(&format!("parameter {index}"))])
            }
            Target::File(FilePath::Local(name)) => {
                BTreeSet::from([self.named_file(&format!("binding {name}"))])
            }
            Target::File(FilePath::Computed) => BTreeSet::from([self.any_file()]),
            Target::Argument(_) | Target::Any => {
                let count = self.random.next() % 3;
                (0..count)
                    .map(|_| self.random.pick(&self.universe).clone())
                    .collect()
            }
        }
    }

    fn any_file(&mut self) -> Concrete {
        loop {
            let candidate = self.random.pick(&self.universe).clone();
            if matches!(candidate, Concrete::File(_)) {
                return candidate;
            }
        }
    }

    fn named_file(&mut self, key: &str) -> Concrete {
        if let Some(value) = self.named.get(key) {
            return value.clone();
        }
        let value = self.any_file();
        self.named.insert(key.to_string(), value.clone());
        value
    }

    fn check_block(&mut self, block: &BlockGraph, path: &str) -> Result<(), String> {
        // Each statement's targets, as concrete values per symbolic target.
        let concrete: Vec<Vec<(Target, BTreeSet<Concrete>)>> = block
            .nodes
            .iter()
            .map(|node| {
                node.effects
                    .iter()
                    .map(|target| (target.clone(), self.concretize(target)))
                    .collect()
            })
            .collect();
        let all = |index: usize| -> BTreeSet<Concrete> {
            concrete[index]
                .iter()
                .flat_map(|(_, values)| values.iter().cloned())
                .collect()
        };

        // The edges left at run time.
        let mut kept: Vec<Vec<usize>> = vec![Vec::new(); block.nodes.len()];
        for (index, node) in block.nodes.iter().enumerate() {
            for edge in &node.after {
                assert!(edge.node < index, "edges point to earlier statements");
                let earlier = all(edge.node);
                let keep = edge.reasons.iter().any(|reason| match reason {
                    Reason::Data(_) | Reason::Target(_) => true,
                    Reason::MaybeTarget(target) => concrete[index]
                        .iter()
                        .filter(|(symbolic, _)| symbolic == target)
                        .any(|(_, values)| !values.is_disjoint(&earlier)),
                });
                if keep {
                    kept[index].push(edge.node);
                }
            }
        }

        for later in 0..block.nodes.len() {
            let mut reached = BTreeSet::new();
            let mut stack = vec![later];
            while let Some(node) = stack.pop() {
                for &earlier in &kept[node] {
                    if reached.insert(earlier) {
                        stack.push(earlier);
                    }
                }
            }
            let later_targets = all(later);
            for earlier in 0..later {
                let earlier_targets = all(earlier);
                let shared: Vec<&Concrete> = later_targets.intersection(&earlier_targets).collect();
                if !shared.is_empty() && !reached.contains(&earlier) {
                    return Err(format!(
                        "{path}: statements {earlier} and {later} both act on {shared:?} but are not ordered"
                    ));
                }
            }
        }

        for (index, node) in block.nodes.iter().enumerate() {
            for (child_index, (_, child)) in node.children.iter().enumerate() {
                self.check_block(
                    child,
                    &format!("{path} > statement {index} block {child_index}"),
                )?;
            }
        }
        Ok(())
    }
}

fn literal_files(block: &BlockGraph, files: &mut BTreeSet<String>) {
    for node in &block.nodes {
        for target in node.effects.iter().chain(&node.deferred) {
            if let Target::File(FilePath::Literal(path)) = target {
                files.insert(path.clone());
            }
        }
        for (_, child) in &node.children {
            literal_files(child, files);
        }
    }
}

fn collect(directory: &Path, cases: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("readable directory") {
        let path = entry.expect("readable entry").path();
        if path.is_dir() {
            collect(&path, cases);
        } else if path.extension().is_some_and(|extension| extension == "max") {
            cases.push(path);
        }
    }
}

#[test]
fn same_target_effects_stay_ordered_at_run_time() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cases");
    let mut cases = Vec::new();
    collect(&root, &mut cases);
    cases.sort();
    let mut analyzed = 0;
    for case in cases {
        let text = std::fs::read_to_string(&case).expect("readable case");
        let (program, diagnostics) = parse_program(&text);
        if !diagnostics.is_empty() {
            continue;
        }
        let (checked, diagnostics) = check_program(&program);
        if !diagnostics.is_empty() {
            continue;
        }
        analyzed += 1;
        let program_graph = graph::build(&program, &checked);
        let mut files = BTreeSet::new();
        for function in &program_graph.functions {
            literal_files(&function.body, &mut files);
        }
        let mut universe = vec![
            Concrete::Console,
            Concrete::File("fresh-1".to_string()),
            Concrete::File("fresh-2".to_string()),
        ];
        universe.extend(files.into_iter().map(Concrete::File));
        for function in &program_graph.functions {
            for seed in 1..=200u64 {
                let mut simulation = Simulation {
                    random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
                    universe: universe.clone(),
                    named: HashMap::new(),
                    function,
                };
                let path = format!("{} > {}", case.display(), simulation.function.name);
                if let Err(message) = simulation.check_block(&function.body, &path) {
                    panic!("{message} (seed {seed})");
                }
            }
        }
    }
    assert!(analyzed > 20, "expected the example programs to type check");
}
