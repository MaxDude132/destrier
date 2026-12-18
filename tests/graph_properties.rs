//! Checks the dependency graph against the spec's ordering rule by
//! simulating run time: every program under `tests/cases` that type checks
//! is analyzed, every target the compiler could not resolve is given random
//! concrete values, and the edges the runtime would drop (a "maybe" edge whose
//! two targets turn out to differ) are removed. Then, in every block, any two
//! statements whose effects act on the same concrete target must still be
//! ordered: the later one must reach the earlier one through the edges left.

use destrier::checker::check_program;
use destrier::graph::{
    self, BlockGraph, FilePath, FileUse, FunctionGraph, Reason, Target, Targets,
};
use destrier::parser::parse_program;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// A target as it is at run time, with whether the effect only reads it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Concrete {
    Console,
    Clock,
    Pause,
    File(String),
    Web(String),
    Table(String, String),
}

type Effect = (Concrete, bool);

/// Two effects must stay ordered when they act on the same target, unless
/// both only read it.
fn conflicts(first: &BTreeSet<Effect>, second: &BTreeSet<Effect>) -> Vec<Concrete> {
    first
        .iter()
        .flat_map(|(target, read)| {
            second
                .iter()
                .filter(move |(other, other_read)| other == target && !(*read && *other_read))
                .map(|(other, _)| other.clone())
        })
        .collect()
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
    fn concretize(&mut self, target: &Target) -> BTreeSet<Effect> {
        match target {
            Target::Console => BTreeSet::from([(Concrete::Console, false)]),
            Target::Clock => BTreeSet::from([(Concrete::Clock, false)]),
            Target::Pause => BTreeSet::from([(Concrete::Pause, false)]),
            Target::File(path, file_use) => {
                let file = match path {
                    FilePath::Literal(path) => Concrete::File(path.clone()),
                    FilePath::Parameter(index) => self.named_file(&format!("parameter {index}")),
                    FilePath::Local(name) => self.named_file(&format!("binding {name}")),
                    FilePath::Computed => self.any_file(),
                };
                BTreeSet::from([(file, *file_use == FileUse::Read)])
            }
            Target::Web(url, web_use) => {
                let web = match url {
                    FilePath::Literal(url) => Concrete::Web(url.clone()),
                    FilePath::Parameter(index) => self.named_web(&format!("parameter {index}")),
                    FilePath::Local(name) => self.named_web(&format!("binding {name}")),
                    FilePath::Computed => self.any_web(),
                };
                BTreeSet::from([(web, *web_use == FileUse::Read)])
            }
            Target::Table(database, table, table_use) => BTreeSet::from([(
                Concrete::Table(database.clone(), table.clone()),
                *table_use == FileUse::Read,
            )]),
            Target::Argument(_) | Target::Any => {
                let count = self.random.next() % 3;
                (0..count)
                    .map(|_| {
                        let target = self.random.pick(&self.universe).clone();
                        let read = matches!(target, Concrete::File(_) | Concrete::Web(_))
                            && self.random.next() & 1 == 0;
                        (target, read)
                    })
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

    fn any_web(&mut self) -> Concrete {
        loop {
            let candidate = self.random.pick(&self.universe).clone();
            if matches!(candidate, Concrete::Web(_)) {
                return candidate;
            }
        }
    }

    fn named_web(&mut self, key: &str) -> Concrete {
        if let Some(value) = self.named.get(key) {
            return value.clone();
        }
        let value = self.any_web();
        self.named.insert(key.to_string(), value.clone());
        value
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
        // A statement that is an `if`, `match` or presence block runs one
        // branch: pick it, and keep only what it and the code before any
        // branch act on. `None` when it is not such a statement or the
        // branch chosen is a missing `else`, which releases nothing early.
        let mut chosen: Vec<Option<Targets>> = Vec::new();
        let mut acts: Vec<Targets> = Vec::new();
        for node in &block.nodes {
            match &node.branches {
                Some(branching) if !branching.arms.is_empty() => {
                    let (span, arm) = self.random.pick(&branching.arms).clone();
                    let mut acted = branching.always.clone();
                    acted.extend(arm);
                    acts.push(acted.clone());
                    chosen.push(span.map(|_| acted));
                }
                _ => {
                    acts.push(node.effects.clone());
                    chosen.push(None);
                }
            }
        }
        // Each statement's targets, as concrete values per symbolic target.
        let concrete: Vec<Vec<(Target, BTreeSet<Effect>)>> = acts
            .iter()
            .map(|targets| {
                targets
                    .iter()
                    .map(|target| (target.clone(), self.concretize(target)))
                    .collect()
            })
            .collect();
        let all = |index: usize| -> BTreeSet<Effect> {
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
                // The runtime releases the edge once the earlier statement
                // picks a branch that cannot act on its targets.
                if let Some(acted) = &chosen[edge.node]
                    && graph::released_by_branch(acted, &edge.reasons)
                {
                    continue;
                }
                let keep = edge.reasons.iter().any(|reason| match reason {
                    Reason::Data(_) | Reason::Target(_) | Reason::Guard => true,
                    Reason::MaybeTarget(target) => concrete[index]
                        .iter()
                        .filter(|(symbolic, _)| symbolic == target)
                        .any(|(_, values)| !conflicts(values, &earlier).is_empty()),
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
                let shared = conflicts(&later_targets, &earlier_targets);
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
            match target {
                Target::File(FilePath::Literal(path), _) => {
                    files.insert(path.clone());
                }
                Target::Web(FilePath::Literal(url), _) => {
                    files.insert(format!("url {url}"));
                }
                _ => {}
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
        } else if path.extension().is_some_and(|extension| extension == "dst") {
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
        let (mut program, diagnostics) = parse_program(&text);
        if !diagnostics.is_empty() {
            continue;
        }
        let (mut checked, diagnostics) = check_program(&program);
        if !diagnostics.is_empty() {
            continue;
        }
        destrier::lift::lift(&mut program, &mut checked);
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
            Concrete::Web("fresh-url".to_string()),
        ];
        universe.extend(
            files
                .into_iter()
                .map(|name| match name.strip_prefix("url ") {
                    Some(url) => Concrete::Web(url.to_string()),
                    None => Concrete::File(name),
                }),
        );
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
