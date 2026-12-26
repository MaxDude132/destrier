//! Effect inference and the dependency graph (build step 4 of the spec).
//!
//! Every function gets a summary of the **targets** its effects act on: the
//! console, a file, or something only known at the call site, such as what an
//! argument does when called. A function that touches no target is pure.
//! Like code generation, the analysis makes one copy of a function per set
//! of argument classes, so a method call reaches exactly one method. Values
//! are followed into fields and lists, so a function stored in an object
//! keeps its effects. Summaries are found by iterating until nothing changes,
//! so recursion is handled.
//!
//! Inside each block, every statement is a node. A node waits for:
//!
//! - **data**: the statement that made each binding it reads (bindings never
//!   change, so this is exact), and
//! - **targets**: the previous statement whose effects act on the same
//!   target. When a target is not known at compile time (a path computed at
//!   run time, a function passed as an argument), the node also waits for
//!   every earlier statement that *might* share it, back to one that surely
//!   does. At run time such an edge is dropped once both targets are known
//!   and differ.
//!
//! Nothing else orders statements: pure code may run as soon as its inputs
//! exist. A statement holding a nested block (`if`, `match`, `for`, a
//! presence block) is one node whose effects include those of the block, and
//! the block has its own graph, built the same way.
//!
//! The analysis is conservative: when it cannot tell which code a call
//! reaches, it assumes every method that fits, or any target
//! ([`Target::Any`]), which orders the call after every earlier effect.
//! Code generation turns the graph of a block into tasks for the runtime's
//! thread pool (`codegen/parallel.rs`).

use crate::checker::Checked;
use crate::source::{SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::{ClassId, Type};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::sync::Arc;

/// What an effect acts on. Two effects on the same target run in source
/// order; effects on different targets may run at the same time.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    /// Standard input, output and error output: `print`, `eprint` and
    /// `read_line`, in one order so that a terminal shows them as written.
    Console,
    /// The system clock: `now`. A clock read comes after every statement
    /// written before it in its block, so that it sees their work done; it
    /// needs no order with other clock reads, which that already gives
    /// within a block.
    Clock,
    /// `sleep`: a pause that everything written before it in its block
    /// comes before, and everything written after it comes after.
    Pause,
    /// One file, named by its path, read or written.
    File(FilePath, FileUse),
    /// One URL of the web, query included: GET and HEAD requests read it,
    /// other requests write it.
    Web(FilePath, FileUse),
    /// One table of a declared database (its name, then the table's SQL
    /// name): reads of it may overlap, a write waits for every earlier read
    /// and write.
    Table(String, String, FileUse),
    /// Whatever calling or consuming a parameter (or a field of it, or a
    /// method called on it) does. Known only at each call site, where the
    /// argument replaces it.
    Argument(Access),
    /// Could be any target: the analysis cannot tell which code runs.
    Any,
}

/// Whether an effect on a file only reads it. Reads of the same file may
/// run together; a write waits for every earlier read and write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FileUse {
    Read,
    Write,
}

/// A parameter, or part of it, as seen from inside the function.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Access {
    /// The parameter's index, counting `self` first in methods.
    pub parameter: usize,
    /// Fields followed from it; `[]` stands for an element of a list.
    pub path: Vec<String>,
    /// A method called on it; `None` when the value itself is called or
    /// consumed.
    pub method: Option<String>,
}

/// How the path of a file target is known.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FilePath {
    /// A path written in the source, normalized: `"./out/../a.txt"` is `a.txt`.
    Literal(String),
    /// The value of the function's parameter at this index.
    Parameter(usize),
    /// The value of a binding of the function, computed at run time.
    Local(String),
    /// Computed at run time, without a name to compare it by.
    Computed,
}

pub type Targets = BTreeSet<Target>;

/// Whether two targets are the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Overlap {
    Different,
    /// Only known at run time.
    Maybe,
    Same,
}

/// Compares two targets at compile time.
pub fn overlap(first: &Target, second: &Target) -> Overlap {
    match (first, second) {
        (Target::Any | Target::Argument(_), _) | (_, Target::Any | Target::Argument(_)) => {
            Overlap::Maybe
        }
        (Target::Console, Target::Console) | (Target::Pause, Target::Pause) => Overlap::Same,
        (Target::File(first, _), Target::File(second, _)) => path_overlap(first, second),
        (Target::Web(first, _), Target::Web(second, _)) => url_overlap(first, second),
        (Target::Table(first_database, first, _), Target::Table(second_database, second, _)) => {
            if first_database == second_database && first == second {
                Overlap::Same
            } else {
                Overlap::Different
            }
        }
        _ => Overlap::Different,
    }
}

/// Whether two effects must keep their source order: they share a target,
/// unless both only read a file.
pub fn conflict(first: &Target, second: &Target) -> Overlap {
    match (first, second) {
        (Target::File(_, FileUse::Read), Target::File(_, FileUse::Read))
        | (Target::Web(_, FileUse::Read), Target::Web(_, FileUse::Read))
        | (Target::Table(_, _, FileUse::Read), Target::Table(_, _, FileUse::Read)) => {
            Overlap::Different
        }
        _ => overlap(first, second),
    }
}

/// Whether an earlier effect surely orders everything before it for this
/// target: it surely acts on the same target and is not a mere read, so
/// every earlier conflicting effect already comes before it.
fn ends_search(target: &Target, earlier: &Target) -> bool {
    overlap(target, earlier) == Overlap::Same
        && !matches!(
            earlier,
            Target::File(_, FileUse::Read)
                | Target::Web(_, FileUse::Read)
                | Target::Table(_, _, FileUse::Read)
        )
        && !only_part_of(earlier, target)
}

/// Whether an earlier effect acts on a file inside the target's folder, and
/// so does not order other effects on that folder before it: writing
/// `out/a.txt` says nothing about an earlier `create_folder("out/sub")`.
fn only_part_of(earlier: &Target, target: &Target) -> bool {
    match (earlier, target) {
        (
            Target::File(FilePath::Literal(earlier), _),
            Target::File(FilePath::Literal(target), _),
        ) => inside(earlier, target),
        _ => false,
    }
}

/// URLs are the same target only when their text is the same.
fn url_overlap(first: &FilePath, second: &FilePath) -> Overlap {
    match (first, second) {
        (FilePath::Literal(first), FilePath::Literal(second)) => {
            if first == second {
                Overlap::Same
            } else {
                Overlap::Different
            }
        }
        (FilePath::Parameter(first), FilePath::Parameter(second)) if first == second => {
            Overlap::Same
        }
        (FilePath::Local(first), FilePath::Local(second)) if first == second => Overlap::Same,
        _ => Overlap::Maybe,
    }
}

fn path_overlap(first: &FilePath, second: &FilePath) -> Overlap {
    match (first, second) {
        (FilePath::Literal(first), FilePath::Literal(second)) => {
            if first == second || inside(first, second) || inside(second, first) {
                // The same file, or a folder and a file in it.
                Overlap::Same
            } else if first.starts_with('/') == second.starts_with('/') {
                // Both relative to the same working directory, or both
                // absolute: different normalized text is a different file.
                Overlap::Different
            } else {
                // `a.txt` and `/home/max/a.txt` can be the same file.
                Overlap::Maybe
            }
        }
        (FilePath::Parameter(first), FilePath::Parameter(second)) if first == second => {
            Overlap::Same
        }
        (FilePath::Local(first), FilePath::Local(second)) if first == second => Overlap::Same,
        _ => Overlap::Maybe,
    }
}

/// Whether the normalized path `inner` is inside the folder `outer`, both
/// relative or both absolute.
fn inside(inner: &str, outer: &str) -> bool {
    if inner.starts_with('/') != outer.starts_with('/') {
        return false;
    }
    match outer {
        "/" => inner != "/",
        "." | "" => !inner.starts_with(".."),
        _ => inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/')),
    }
}

/// Normalizes a path written in the source without touching the file system:
/// removes `.` and empty parts and resolves `..` against the part before it.
/// Symbolic links are not followed, so two paths reaching one file through a
/// link count as different targets, as the spec allows in V1.
pub fn normalize_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(last) if *last != ".." => {
                    parts.pop();
                }
                _ if absolute => {} // `/..` is `/`
                _ => parts.push(".."),
            },
            _ => parts.push(part),
        }
    }
    let joined = parts.join("/");
    match (absolute, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_string(),
        (false, false) => joined,
    }
}

/// The graphs of a whole program.
pub struct ProgramGraph {
    /// Top-level functions and methods in source order, then the top-level
    /// statements as `top level`.
    pub functions: Vec<FunctionGraph>,
    /// The calls that act on no target and give back nothing that acts on
    /// one later, in every copy of the function they are in, by span. Code
    /// generation may run them apart from the rest of their statement.
    pub pure_calls: HashSet<Span>,
    /// What was found of every function, for [`build_split`].
    settled: Settled,
}

/// The summaries of every copy of a program's functions, and who read each.
#[derive(Default)]
struct Settled {
    summaries: HashMap<Instance, Arc<Summary>>,
    /// A copy, or `None` for the top-level statements.
    readers: HashMap<Instance, HashSet<Option<Instance>>>,
}

pub struct FunctionGraph {
    /// `name`, `Class.name`, or `top level`.
    pub name: String,
    /// Parameter names, `self` first in methods, for [`Target::Argument`]
    /// and [`FilePath::Parameter`].
    pub parameters: Vec<String>,
    /// Every target the function's effects can act on.
    pub effects: Targets,
    pub body: BlockGraph,
}

#[derive(Default)]
pub struct BlockGraph {
    /// The span of the block in the source; the default span for the
    /// top-level statements.
    pub span: Span,
    pub nodes: Vec<Node>,
}

impl BlockGraph {
    /// True when no statement has effects, waits for another, or can leave.
    pub fn is_trivial(&self) -> bool {
        self.nodes.iter().all(|node| {
            node.effects.is_empty()
                && node.deferred.is_empty()
                && node.after.is_empty()
                && !node.may_exit
                && node.children.iter().all(|(_, child)| child.is_trivial())
        })
    }
}

/// One statement of a block.
pub struct Node {
    pub span: Span,
    /// The name bound by `name = value`.
    pub binds: Option<String>,
    /// The targets this statement acts on when it runs, including the effects
    /// of the functions it calls and of its nested blocks.
    pub effects: Targets,
    /// The part of `effects` that only some branches act on: the statement
    /// is an `if`, `match` or presence block and only some of its branches
    /// touch these targets. Later statements get `maybe` edges for them,
    /// dropped at run time once a branch that does not touch them is chosen.
    pub partial: Targets,
    /// For a statement that is an `if`, `match` or presence block (or a
    /// binding of one): what it acts on whichever branch runs, and what each
    /// branch adds, by the span of the branch's body.
    pub branches: Option<Branching>,
    /// For a binding: the targets acted on later, when the bound value is
    /// called (a function value) or consumed (a generator).
    pub deferred: Targets,
    /// The statement can leave the function: `?`, `!`, `return`, `fail`, `panic`.
    pub may_exit: bool,
    /// The statement holds a `return` or `fail` written out, as a guard
    /// clause does: every later statement of the block with effects waits
    /// for it ([`Reason::Guard`]), so that nothing written after a `return`
    /// acts when the function returned there.
    pub guards: bool,
    /// The earlier nodes of the same block this one waits for, in order.
    pub after: Vec<Edge>,
    /// The graphs of the blocks nested in this statement.
    pub children: Vec<(Label, BlockGraph)>,
}

/// The branches of a statement that is an `if`, `match` or presence block.
#[derive(Clone, Debug, Default)]
pub struct Branching {
    /// Acted on before a branch is chosen: conditions, the subject, guards.
    pub always: Targets,
    /// Each branch: the span of its body and the targets it acts on. A
    /// missing `else` counts as a branch acting on nothing, without a span.
    pub arms: Vec<(Option<Span>, Targets)>,
}

impl Branching {
    /// The targets acted on whichever branch runs.
    pub fn sure(&self) -> Targets {
        let mut sure: Option<Targets> = None;
        for (_, arm) in &self.arms {
            sure = Some(match sure {
                None => arm.clone(),
                Some(sure) => sure.intersection(arm).cloned().collect(),
            });
        }
        let mut sure = sure.unwrap_or_default();
        sure.extend(self.always.iter().cloned());
        sure
    }
}

/// Whether an edge with these reasons is no longer needed once the earlier
/// statement has chosen a branch, when it then acts only on `acted` (what
/// runs before any branch, and the chosen branch): the edge carries no data
/// and none of its targets can be one of those. A pause or a clock read
/// comes after everything written before it, whatever that acts on: its
/// edge goes only when the chosen branch acts on nothing at all (`serve`
/// once started the job runners while the branch telling the runtime how
/// many to start still ran, and none started).
pub fn released_by_branch(acted: &Targets, reasons: &[Reason]) -> bool {
    !reasons.is_empty()
        && reasons.iter().all(|reason| match reason {
            Reason::Data(_) | Reason::Guard => false,
            Reason::Target(Target::Pause | Target::Clock)
            | Reason::MaybeTarget(Target::Pause | Target::Clock) => acted.is_empty(),
            Reason::Target(target) | Reason::MaybeTarget(target) => acted
                .iter()
                .all(|other| conflict(target, other) == Overlap::Different),
        })
}

pub struct Edge {
    /// Index of the earlier node in the block.
    pub node: usize,
    pub reasons: Vec<Reason>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reason {
    /// Reads this binding.
    Data(String),
    /// Both act on this target.
    Target(Target),
    /// This target might be one the earlier node acts on; known at run time.
    MaybeTarget(Target),
    /// The earlier node may leave the function through a `return` or `fail`
    /// written in it, and this one has effects: it never acts before the
    /// earlier node knows whether the function goes on.
    Guard,
}

/// What a nested block is.
#[derive(Clone, Copy, Debug)]
pub enum Label {
    Then,
    ElseIfThen,
    Else,
    WhenPresent,
    Otherwise,
    /// A `match` arm, with the span of its pattern.
    Arm(Span),
    Body,
    /// The body of a `for` expression: it runs when the generator is consumed.
    LazyBody,
    Block,
    /// The body of an `atomic` block.
    Atomic,
}

/// Infers effects and builds the dependency graph of every function and of
/// the top-level statements. The program must have type checked.
/// A graph built for a program and kept for code generation, which needs
/// the same one: by the addresses of the program and its checked
/// information, which stay put while both are borrowed.
static KEPT: std::sync::Mutex<Option<(usize, usize, ProgramGraph)>> = std::sync::Mutex::new(None);

fn identity(program: &Program, checked: &Checked) -> (usize, usize) {
    (
        program as *const Program as usize,
        checked as *const Checked as usize,
    )
}

/// Keeps `graph`, built for `program`, for [`build_or_kept`] (the atomic
/// blocks' check builds it before code generation does).
pub fn keep(program: &Program, checked: &Checked, graph: ProgramGraph) {
    let (program, checked) = identity(program, checked);
    if let Ok(mut kept) = KEPT.lock() {
        *kept = Some((program, checked, graph));
    }
}

/// The graph kept for this very program, or a new one.
pub fn build_or_kept(program: &Program, checked: &Checked) -> ProgramGraph {
    let wanted = identity(program, checked);
    // Another program (a page built beside the server) leaves it there.
    let kept = KEPT.lock().ok().and_then(|mut kept| match kept.as_ref() {
        Some((program_at, checked_at, _)) if (*program_at, *checked_at) == wanted => kept.take(),
        _ => None,
    });
    match kept {
        Some((_, _, graph)) => graph,
        None => build(program, checked),
    }
}

pub fn build(program: &Program, checked: &Checked) -> ProgramGraph {
    build_from(program, checked, Settled::default())
}

/// The graph of a program whose statements were split (codegen/split.rs),
/// from the graph of the program as written: only the functions holding a
/// split statement, and what depends on what they do, are analyzed again.
/// [`ProgramGraph::pure_calls`], which only splitting reads, is left empty.
pub fn build_split(program: &Program, checked: &Checked, written: ProgramGraph) -> ProgramGraph {
    ProgramGraph {
        pure_calls: HashSet::default(),
        ..build_from(program, checked, written.settled)
    }
}

fn build_from(program: &Program, checked: &Checked, settled: Settled) -> ProgramGraph {
    let mut workers = Workers::new(program, checked);
    let (summaries, readers) = settle(&mut workers, settled);

    let instances: Vec<Instance> = {
        let analyzer = &workers.analyzers[0];
        let keys = analyzer.keys().into_iter();
        keys.map(|key| analyzer.generic_instance(key)).collect()
    };
    let analyses = workers.analyze(&instances, &summaries, true);
    let analyzer = &mut workers.analyzers[0];
    let mut functions: Vec<FunctionGraph> = instances
        .iter()
        .zip(analyses)
        .map(|(instance, analysis)| {
            let (name, parameters) = analyzer.describe(&instance.key);
            FunctionGraph {
                name,
                parameters,
                effects: analysis.summary.effects,
                body: analysis.body,
            }
        })
        .collect();
    analyzer.summaries = summaries.clone();
    analyzer.graphs = true;
    let body = analyzer.analyze_script();
    let mut effects = Targets::new();
    for node in &body.nodes {
        effects.extend(node.effects.iter().cloned());
    }
    functions.push(FunctionGraph {
        name: "top level".to_string(),
        parameters: Vec::new(),
        effects,
        body,
    });
    let mut pure_calls = HashSet::default();
    for analyzer in &mut workers.analyzers {
        pure_calls.extend(analyzer.calls.drain());
        analyzer.summaries = Arc::default();
    }
    for analyzer in &workers.analyzers {
        for call in &analyzer.acting_calls {
            pure_calls.remove(call);
        }
    }
    ProgramGraph {
        functions,
        pure_calls,
        settled: Settled {
            summaries: Arc::unwrap_or_clone(summaries),
            readers,
        },
    }
}

/// What analyzing one copy of a function gave.
struct Analysis {
    summary: Summary,
    /// Whether the summary is not the one known before.
    changed: bool,
    body: BlockGraph,
    /// The copies whose summaries it read, and those of them without one.
    reads: HashSet<Instance>,
    wanted: HashSet<Instance>,
}

/// An analyzer for each core: an app reaches thousands of copies of the
/// `ui` module's functions, and analyzing them on one core was half of
/// building the app again after an edit.
struct Workers<'a> {
    analyzers: Vec<Analyzer<'a>>,
}

/// The most threads that analyze, and the fewest copies worth a thread more.
const MOST_WORKERS: usize = 8;
const WORTH_A_WORKER: usize = 8;

/// The stack of a thread that analyzes, as deep as the main thread's:
/// expressions nest.
const WORKER_STACK: usize = 8 << 20;

impl<'a> Workers<'a> {
    fn new(program: &'a Program, checked: &'a Checked) -> Workers<'a> {
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        Workers {
            analyzers: (0..cores.min(MOST_WORKERS))
                .map(|_| Analyzer::new(program, checked))
                .collect(),
        }
    }

    /// Analyzes each of `instances`, with what `summaries` says of the
    /// others: the results, in the same order, are the same whichever
    /// thread each ran on.
    fn analyze(
        &mut self,
        instances: &[Instance],
        summaries: &Arc<HashMap<Instance, Arc<Summary>>>,
        graphs: bool,
    ) -> Vec<Analysis> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let next = AtomicUsize::new(0);
        let work = |analyzer: &mut Analyzer| {
            analyzer.summaries = summaries.clone();
            analyzer.graphs = graphs;
            let mut found = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(instance) = instances.get(index) else {
                    break;
                };
                let (summary, body) = analyzer.analyze(instance);
                let before = summaries.get(instance);
                let analysis = Analysis {
                    changed: before.is_none_or(|before| **before != summary),
                    summary,
                    body,
                    reads: analyzer.reads.take(),
                    wanted: analyzer.wanted.take(),
                };
                found.push((index, analysis));
            }
            analyzer.summaries = Arc::default();
            found
        };
        let (first, others) = self.analyzers.split_at_mut(1);
        let helping = (instances.len() / WORTH_A_WORKER).min(others.len());
        let others = &mut others[..helping];
        let mut found = std::thread::scope(|scope| {
            let threads: Vec<_> = others
                .iter_mut()
                .filter_map(|analyzer| {
                    std::thread::Builder::new()
                        .stack_size(WORKER_STACK)
                        .spawn_scoped(scope, || work(analyzer))
                        .ok()
                })
                .collect();
            let mut found = work(&mut first[0]);
            for thread in threads {
                match thread.join() {
                    Ok(more) => found.extend(more),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            found
        });
        found.sort_unstable_by_key(|(index, _)| *index);
        found.into_iter().map(|(_, analysis)| analysis).collect()
    }
}

/// Every copy's summary, shared by the threads that read them, and who read
/// each: a copy, or `None` for the top level.
type Summaries = (
    Arc<HashMap<Instance, Arc<Summary>>>,
    HashMap<Instance, HashSet<Option<Instance>>>,
);

/// The most copies analyzed at a time, each with what the ones before had
/// found: more leaves more of them to analyze again. It does not depend on
/// the computer, so that every one finds the same.
const TOGETHER: usize = 256;

/// Finds every copy's summary. Effects only grow and there are finitely
/// many targets and copies, so this settles. A copy is analyzed again only
/// when a summary it read changed (and the top-level statements likewise),
/// not every copy in rounds: a server with its admin has some 1,500 copies
/// and needed some 15 rounds. What a call returns is not guaranteed to
/// settle; if it has not after many analyses, returned values are treated
/// as unknown, which is always safe, and the rest settles.
///
/// `before` is what was found of the same program before its statements were
/// split, or nothing: with it, only the functions with a split statement
/// start in the queue.
fn settle(workers: &mut Workers, before: Settled) -> Summaries {
    use std::collections::VecDeque;
    let analyzer = &workers.analyzers[0];
    let mut queue: VecDeque<Instance> = if before.summaries.is_empty() {
        analyzer
            .keys()
            .into_iter()
            .map(|key| analyzer.generic_instance(key))
            .collect()
    } else {
        let split: HashSet<Key> = analyzer
            .keys()
            .into_iter()
            .filter(|key| crate::codegen::split::has_gate(&analyzer.function(key).body))
            .collect();
        let mut changed: Vec<Instance> = before
            .summaries
            .keys()
            .filter(|instance| split.contains(&instance.key))
            .cloned()
            .collect();
        changed.sort();
        changed.into()
    };
    let mut summaries = Arc::new(before.summaries);
    let mut queued: HashSet<Instance> = queue.iter().cloned().collect();
    let mut known: Vec<Instance> = queue.iter().cloned().collect();
    // Who read each copy's summary: a copy, or `None` for the top level.
    let mut readers = before.readers;
    let mut script_stale = true;
    let mut forget_returns = false;
    let mut analyses = 0usize;
    loop {
        let mut wanted: Vec<Instance> = Vec::new();
        if queue.is_empty() {
            if !script_stale {
                break;
            }
            script_stale = false;
            let analyzer = &mut workers.analyzers[0];
            analyzer.summaries = summaries.clone();
            analyzer.analyze_script();
            analyzer.summaries = Arc::default();
            for read in analyzer.reads.take() {
                readers.entry(read).or_default().insert(None);
            }
            wanted.extend(analyzer.wanted.take());
            analyses += 1;
        }
        let batch: Vec<Instance> = queue.drain(..queue.len().min(TOGETHER)).collect();
        for instance in &batch {
            queued.remove(instance);
        }
        analyses += batch.len();
        let analyzed = workers.analyze(&batch, &summaries, false);
        let summaries = Arc::make_mut(&mut summaries);
        // Every read is noted before any change is passed on: a copy of this
        // batch may have read the summary another one of it changes.
        let mut found = Vec::new();
        for (instance, analysis) in batch.into_iter().zip(analyzed) {
            for read in analysis.reads {
                let reader = Some(instance.clone());
                readers.entry(read).or_default().insert(reader);
            }
            wanted.extend(analysis.wanted);
            if analysis.changed {
                found.push((instance, analysis.summary));
            }
        }
        for (instance, summary) in found {
            summaries.insert(instance.clone(), Arc::new(summary));
            for waiting in readers.get(&instance).into_iter().flatten() {
                match waiting {
                    Some(copy) => {
                        if queued.insert(copy.clone()) {
                            queue.push_back(copy.clone());
                        }
                    }
                    None => script_stale = true,
                }
            }
        }
        for instance in wanted {
            if !summaries.contains_key(&instance) && queued.insert(instance.clone()) {
                known.push(instance.clone());
                queue.push_back(instance);
            }
        }
        // About 50 rounds of every copy: returned values are forgotten,
        // and every copy is analyzed again with them unknown.
        if analyses >= 50 * known.len() && !forget_returns {
            forget_returns = true;
            for analyzer in &mut workers.analyzers {
                analyzer.forget_returns = true;
            }
            for instance in &known {
                if queued.insert(instance.clone()) {
                    queue.push_back(instance.clone());
                }
            }
            script_stale = true;
        }
        assert!(
            analyses < 500 * known.len().max(1),
            "effect inference did not settle"
        );
    }
    (summaries, readers)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    Function(usize),
    Method(ClassId, String),
}

/// One copy of a function, for the classes its parameters are known to have,
/// like the copies code generation makes. The generic copy knows nothing.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Instance {
    key: Key,
    /// Per parameter (`self` first in methods).
    parameters: Vec<Skeleton>,
}

/// The classes known in a value: its own, and its fields', to a small depth.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Skeleton {
    class: Option<ClassId>,
    fields: BTreeMap<String, Skeleton>,
}

/// How deep classes and values are followed into fields and list elements.
const DEPTH: usize = 3;

/// The most fields and elements a summary follows from a parameter. A
/// function going down a tree finds a longer path each time it is analyzed:
/// past this one, what is there is unknown, which is always safe.
const LONGEST_PATH: usize = 8;

#[derive(Clone, Debug, Default, PartialEq)]
struct Summary {
    /// Targets acted on by a call.
    effects: Targets,
    /// What is known of the returned value, in terms of the parameters.
    returns: Abstract,
}

/// What the analysis knows about a value.
#[derive(Clone, Debug, Default, PartialEq)]
struct Abstract {
    /// The value's class, when it is known exactly.
    class: Option<ClassId>,
    /// What calling or consuming it does: a function value or a generator.
    deferred: Targets,
    /// Known values of its fields.
    /// Shared: values are copied far more often than changed.
    fields: Arc<BTreeMap<String, Abstract>>,
    /// What is known of every element, for a list.
    element: Option<Arc<Abstract>>,
    /// The parameter (and fields) it comes from, for values the caller knows.
    origin: Option<Access>,
}

impl Abstract {
    fn any() -> Abstract {
        Abstract {
            deferred: Targets::from([Target::Any]),
            ..Abstract::default()
        }
    }

    fn deferred(targets: Targets) -> Abstract {
        Abstract {
            deferred: targets,
            ..Abstract::default()
        }
    }

    /// What is true of both values.
    fn join(&self, other: &Abstract) -> Abstract {
        Abstract {
            class: if self.class == other.class {
                self.class
            } else {
                None
            },
            deferred: self.deferred.union(&other.deferred).cloned().collect(),
            fields: self
                .fields
                .iter()
                .filter_map(|(name, field)| {
                    other
                        .fields
                        .get(name)
                        .map(|other| (name.clone(), field.join(other)))
                })
                .collect::<BTreeMap<_, _>>()
                .into(),
            element: match (&self.element, &other.element) {
                (Some(first), Some(second)) => Some(Arc::new(first.join(second))),
                _ => None,
            },
            origin: if self.origin == other.origin {
                self.origin.clone()
            } else {
                None
            },
        }
    }

    /// Forgets what lies deeper than `depth` fields or elements, so that
    /// summaries stay finite.
    fn truncate(mut self, depth: usize) -> Abstract {
        if !self.deeper_than(depth) {
            return self;
        }
        if depth == 0 {
            self.fields = Arc::default();
            self.element = None;
        } else {
            self.fields = self
                .fields
                .iter()
                .map(|(name, field)| (name.clone(), field.clone().truncate(depth - 1)))
                .collect::<BTreeMap<_, _>>()
                .into();
            self.element = self
                .element
                .map(|element| Arc::new((*element).clone().truncate(depth - 1)));
        }
        self
    }

    /// Forgets which part of a parameter it comes from, when that is further
    /// than [`LONGEST_PATH`], so that summaries stay finite.
    fn forget_far(self) -> Abstract {
        if self.origin.as_ref().is_some_and(Access::is_far) {
            return Abstract::any();
        }
        if self.fields.is_empty() && self.element.is_none() {
            return self;
        }
        Abstract {
            fields: self
                .fields
                .iter()
                .map(|(name, field)| (name.clone(), field.clone().forget_far()))
                .collect::<BTreeMap<_, _>>()
                .into(),
            element: self
                .element
                .map(|element| Arc::new((*element).clone().forget_far())),
            ..self
        }
    }

    /// Whether anything is known deeper than `depth` fields or elements.
    fn deeper_than(&self, depth: usize) -> bool {
        if depth == 0 {
            return !self.fields.is_empty() || self.element.is_some();
        }
        self.fields
            .values()
            .chain(self.element.as_deref())
            .any(|inside| inside.deeper_than(depth - 1))
    }

    /// Whether some target it holds is `wanted`.
    fn holds(&self, wanted: &impl Fn(&Target) -> bool) -> bool {
        self.deferred.iter().any(wanted)
            || self
                .fields
                .values()
                .chain(self.element.as_deref())
                .any(|inside| inside.holds(wanted))
    }

    fn skeleton(&self, depth: usize) -> Skeleton {
        Skeleton {
            class: self.class,
            fields: if depth == 0 || self.class.is_none() {
                BTreeMap::new()
            } else {
                self.fields
                    .iter()
                    .filter(|(_, field)| field.class.is_some())
                    .map(|(name, field)| (name.clone(), field.skeleton(depth - 1)))
                    .collect()
            },
        }
    }

    /// Applies `map` to every target it holds.
    fn map_targets(&self, map: &impl Fn(&Targets) -> Targets) -> Abstract {
        Abstract {
            class: self.class,
            deferred: map(&self.deferred),
            fields: self
                .fields
                .iter()
                .map(|(name, field)| (name.clone(), field.map_targets(map)))
                .collect::<BTreeMap<_, _>>()
                .into(),
            element: self
                .element
                .as_ref()
                .map(|element| Arc::new(element.map_targets(map))),
            origin: self.origin.clone(),
        }
    }

    /// The value of field `name`, without type information: unknown fields
    /// of a parameter stay tied to it, other unknown ones may be anything.
    fn field(&self, name: &str) -> Abstract {
        if let Some(field) = self.fields.get(name) {
            return field.clone();
        }
        match &self.origin {
            Some(origin) => Abstract {
                origin: Some(origin.child(name)),
                ..Abstract::default()
            },
            None => Abstract::any(),
        }
    }

    fn element(&self) -> Abstract {
        if let Some(element) = &self.element {
            return (**element).clone();
        }
        match &self.origin {
            Some(origin) => Abstract {
                origin: Some(origin.child(ELEMENT)),
                ..Abstract::default()
            },
            None => Abstract::any(),
        }
    }
}

/// The compiler's functions that act on no target.
pub fn acts_on_nothing(short: &str) -> bool {
    matches!(
        short,
        "code_of"
        | "character_of"
        | crate::equality::ORDER
        | "json_quoted"
        | "json_quoted_onto"
        | "json_tokens"
        | "json_build"
        | "json_decode"
        | "work_apart"
        | "work_pack"
        | "work_unpack"
        | "json_token_position"
        | "sql_int"
        | "sql_float"
        | "sql_places"
        | "sql_numbered"
        | "sql_text"
        | "arguments"
        | "environment"
        | "system_fact"
        | "server_fields"
        // The request being answered: never changed while its
        // handler runs. Its reply is kept apart for the runtime.
        | "server_request_text"
        | "server_request_connection"
        | "server_request_body"
        | "server_request_headers"
        | "server_request_query"
        | "server_request_attributes"
        | "server_reply"
        | "server_route"
        | "trace_id"
        | "regex_run"
        | "regex_error"
        | "regex_names"
        | "hash_run"
        | "sound_encode"
        | "sound_encode_wav"
        | "sound_shape"
        | "url_escape"
        | "url_unescape"
        | "image_run"
        | "zip_run"
        | "html_run"
        // The rows read together: a cache of what the program reads,
        // whose reads count as the table reads that fill it.
        | "sql_batch_new"
        | "sql_batch_get"
        | "sql_batch_claim"
        | "sql_batch_put"
        | "sql_batch_drop"
    )
}

/// The path step for "an element of this list".
const ELEMENT: &str = "[]";

impl Access {
    fn child(&self, step: &str) -> Access {
        let mut path = self.path.clone();
        path.push(step.to_string());
        Access {
            parameter: self.parameter,
            path,
            method: None,
        }
    }

    fn is_far(&self) -> bool {
        self.path.len() > LONGEST_PATH
    }

    fn with_method(&self, method: &str) -> Access {
        Access {
            method: Some(method.to_string()),
            ..self.clone()
        }
    }
}

/// What evaluating an expression does now, and what its value is.
#[derive(Clone, Debug, Default)]
struct Value {
    effects: Targets,
    value: Abstract,
}

impl Value {
    fn of(value: Abstract) -> Value {
        Value {
            effects: Targets::new(),
            value,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Local {
    parameter: Option<usize>,
    value: Abstract,
    /// The string the binding holds, when it is a literal.
    literal: Option<String>,
}

#[derive(Default)]
struct StatementState {
    may_exit: bool,
    /// The statement holds a `return` or `fail` (see [`Node::guards`]).
    guards: bool,
    children: Vec<(Label, BlockGraph)>,
    /// The span of the expression that is the whole statement (or the value
    /// of the binding), whose branches are recorded.
    top: Option<Span>,
    branching: Option<Branching>,
}

/// The arguments of a call, one slot per parameter of the callee (`self`
/// first for methods).
struct CallSite<'s> {
    slots: Vec<Option<Slot<'s>>>,
}

struct Slot<'s> {
    value: Abstract,
    /// The argument as written, to find a file path in it.
    expression: Option<&'s Expression>,
}

impl CallSite<'_> {
    fn skeletons(&self) -> Vec<Skeleton> {
        self.slots
            .iter()
            .map(|slot| {
                slot.as_ref()
                    .map_or_else(Skeleton::default, |slot| slot.value.skeleton(DEPTH))
            })
            .collect()
    }
}

struct Analyzer<'a> {
    checked: &'a Checked,
    functions: Vec<&'a Function>,
    function_names: HashMap<&'a str, usize>,
    classes: Vec<&'a Class>,
    class_names: HashMap<&'a str, ClassId>,
    script: Vec<&'a Statement>,
    /// Shared with the analyzers of the other threads (see [`Workers`]).
    summaries: Arc<HashMap<Instance, Arc<Summary>>>,
    /// Copies asked for that have no summary yet.
    wanted: RefCell<HashSet<Instance>>,
    /// The copies whose summaries the body being analyzed read.
    reads: RefCell<HashSet<Instance>>,
    /// The copies whose summaries are being put into a caller's terms. A
    /// recursive method on a recursive class (`next.count()`) would
    /// otherwise unfold forever: its inner calls' effects are those of the
    /// copy already being applied.
    applying: RefCell<Vec<Instance>>,
    /// Set when returned values did not settle: they are then unknown.
    forget_returns: bool,
    /// Whether the bodies' graphs are wanted: not while the summaries
    /// settle, where only what each statement does counts.
    graphs: bool,
    /// The members of the types asked for, by the type's address (types
    /// stay put in [`Checked`]).
    members: RefCell<HashMap<usize, Option<Arc<crate::types::Members>>>>,
    // State of the body being analyzed.
    scopes: Vec<HashMap<String, Local>>,
    returns: Option<Abstract>,
    statements: Vec<StatementState>,
    /// Every call analyzed, and those that acted on a target (or gave back
    /// something that may act later) in some copy: see
    /// [`ProgramGraph::pure_calls`].
    calls: HashSet<Span>,
    acting_calls: HashSet<Span>,
    /// The classes found for a method and a receiver's type, by the
    /// method's name and the type's text: each search checks every class
    /// against the type, and a program asks the same ones many times.
    fitting: RefCell<HashMap<(String, String), Vec<ClassId>>>,
    /// The instances of each generic class (`Box<Int>` of `Box`).
    instances: Vec<Vec<ClassId>>,
}

impl<'a> Analyzer<'a> {
    fn new(program: &'a Program, checked: &'a Checked) -> Self {
        let mut analyzer = Analyzer {
            checked,
            functions: Vec::new(),
            function_names: HashMap::default(),
            classes: Vec::new(),
            class_names: HashMap::default(),
            script: Vec::new(),
            summaries: Arc::default(),
            wanted: RefCell::new(HashSet::default()),
            reads: RefCell::new(HashSet::default()),
            applying: RefCell::new(Vec::new()),
            forget_returns: false,
            graphs: false,
            members: RefCell::new(HashMap::default()),
            scopes: Vec::new(),
            returns: None,
            statements: Vec::new(),
            calls: HashSet::default(),
            acting_calls: HashSet::default(),
            fitting: RefCell::new(HashMap::default()),
            instances: {
                let classes = &checked.types.classes;
                let mut instances = vec![Vec::new(); classes.len()];
                for (other, class) in classes.iter().enumerate() {
                    if let Some((template, _)) = &class.instance_of
                        && *template < instances.len()
                    {
                        instances[*template].push(other);
                    }
                }
                instances
            },
        };
        for item in &program.items {
            match item {
                Item::Function(function) => {
                    analyzer
                        .function_names
                        .insert(&function.name.name, analyzer.functions.len());
                    analyzer.functions.push(function);
                }
                Item::Class(class) => {
                    analyzer
                        .class_names
                        .insert(&class.name.name, analyzer.classes.len());
                    analyzer.classes.push(class);
                }
                Item::Statement(statement) => analyzer.script.push(statement),
                Item::TypeDeclaration(_)
                | Item::Enum(_)
                | Item::Import(_)
                | Item::Database(_)
                | Item::Table(_)
                | Item::Migration(_)
                | Item::Foreign(_)
                | Item::Annotated(_)
                | Item::App(_)
                | Item::Store(_)
                | Item::Redis(_) => {}
            }
        }
        analyzer
    }

    /// Every function and method, in source order.
    fn keys(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = (0..self.functions.len()).map(Key::Function).collect();
        for (id, class) in self.classes.iter().enumerate() {
            for method in &class.methods {
                keys.push(Key::Method(id, method.name.name.clone()));
            }
        }
        keys.sort_by_key(|key| self.function(key).span.start);
        keys
    }

    fn function(&self, key: &Key) -> &'a Function {
        match key {
            Key::Function(index) => self.functions[*index],
            Key::Method(class, name) => self.method(*class, name).expect("method exists"),
        }
    }

    /// A helper for default values is that of the class it was written for,
    /// whatever class the value is of.
    fn method(&self, class: ClassId, name: &str) -> Option<&'a Function> {
        let class = match crate::defaults::method_helper_owner(name) {
            Some(owner) => *self.class_names.get(owner)?,
            None => class,
        };
        self.classes
            .get(self.checked.types.template(class))
            .and_then(|class| class.methods.iter().find(|method| method.name.name == name))
    }

    /// The copy that knows nothing of its arguments, except that `self` in a
    /// method is an object of its class.
    fn generic_instance(&self, key: Key) -> Instance {
        let function = self.function(&key);
        let mut parameters = vec![Skeleton::default(); parameter_names(function).len()];
        if let Key::Method(class, _) = &key
            && has_self(function)
        {
            parameters[0].class = Some(*class);
        }
        Instance { key, parameters }
    }

    fn describe(&self, key: &Key) -> (String, Vec<String>) {
        let function = self.function(key);
        let name = match key {
            Key::Function(_) => function.name.name.clone(),
            Key::Method(class, name) => format!("{}.{name}", self.classes[*class].name.name),
        };
        (name, parameter_names(function))
    }

    /// The summary of a copy. A copy not analyzed yet acts on nothing for
    /// now, and is analyzed in the next round.
    fn summary(&self, instance: Instance) -> Arc<Summary> {
        self.reads.borrow_mut().insert(instance.clone());
        match self.summaries.get(&instance) {
            Some(summary) => summary.clone(),
            None => {
                self.wanted.borrow_mut().insert(instance);
                Arc::default()
            }
        }
    }

    fn analyze(&mut self, instance: &Instance) -> (Summary, BlockGraph) {
        let function = self.function(&instance.key);
        let mut parameters = HashMap::default();
        for (index, name) in parameter_names(function).into_iter().enumerate() {
            let skeleton = instance.parameters.get(index).cloned().unwrap_or_default();
            let origin = Access {
                parameter: index,
                path: Vec::new(),
                method: None,
            };
            parameters.insert(
                name,
                Local {
                    parameter: Some(index),
                    value: from_skeleton(&skeleton, origin),
                    literal: None,
                },
            );
        }
        self.scopes = vec![parameters];
        self.returns = None;
        let statements: Vec<&Statement> = function.body.statements.iter().collect();
        // A function returning `Unit` discards its last statement's value,
        // so a `for` there is a statement that runs at once, not a lazy
        // generator.
        // So does one returning `Unit ! E`.
        let returns_value = !function.return_type.as_ref().is_none_or(is_unit_type);
        let (mut graph, value) = self.block_statements(&statements, returns_value);
        graph.span = function.body.span;
        self.scopes.clear();
        let returned = match self.returns.take() {
            Some(returned) => returned.join(&value.value),
            None => value.value,
        };
        let summary = Summary {
            effects: forget_far(&forget_locals(&value.effects)),
            returns: returned
                .map_targets(&|targets| forget_far(&forget_locals(targets)))
                .truncate(DEPTH)
                .forget_far(),
        };
        (summary, graph)
    }

    fn analyze_script(&mut self) -> BlockGraph {
        self.scopes = vec![HashMap::default()];
        self.returns = None;
        let statements = self.script.clone();
        let (graph, _) = self.block_statements(&statements, false);
        self.scopes.clear();
        graph
    }

    // ----- Blocks and statements -------------------------------------------

    /// A nested block with its own scope. Bindings made inside are unknown
    /// outside it, so file targets named by them become `Computed`.
    fn block(&mut self, block: &Block, used: bool) -> (BlockGraph, Value) {
        self.scopes.push(HashMap::default());
        let statements: Vec<&Statement> = block.statements.iter().collect();
        let (mut graph, value) = self.block_statements(&statements, used);
        graph.span = block.span;
        let scope = self.scopes.pop().expect("block scope");
        (graph, forget_scope(value, &scope))
    }

    fn block_statements(&mut self, statements: &[&Statement], used: bool) -> (BlockGraph, Value) {
        let mut nodes: Vec<Node> = Vec::new();
        let mut bound: HashMap<String, usize> = HashMap::default();
        let mut value = Value::default();
        let count = statements.len();
        for (index, statement) in statements.iter().enumerate() {
            let last = index + 1 == count;
            self.statements.push(StatementState {
                top: Some(match statement {
                    Statement::Binding { value, .. } => value.span,
                    Statement::Expression(expression) => expression.span,
                    Statement::Function(function) => function.span,
                }),
                ..StatementState::default()
            });
            let (binds, result) = self.statement(statement, last && used);
            let state = self.statements.pop().expect("statement state");
            if let Some(parent) = self.statements.last_mut() {
                parent.may_exit |= state.may_exit;
                parent.guards |= state.guards;
            }

            if !self.graphs {
                value.effects.extend(result.effects);
                if last && matches!(statement, Statement::Expression(_)) {
                    value.value = result.value;
                }
                continue;
            }

            let mut after: BTreeMap<usize, Vec<Reason>> = BTreeMap::new();
            let mut reads = BTreeSet::new();
            statement_names(statement, &mut reads);
            for name in reads {
                if let Some(&node) = bound.get(&name) {
                    after.entry(node).or_default().push(Reason::Data(name));
                }
            }
            for target in &result.effects {
                for (earlier, node) in nodes.iter().enumerate().rev() {
                    // Targets only some branches of the earlier statement
                    // act on give `maybe` edges and never end the search.
                    let sure = node
                        .effects
                        .iter()
                        .filter(|other| !node.partial.contains(other));
                    let found_sure = sure
                        .clone()
                        .map(|other| conflict(target, other))
                        .max()
                        .unwrap_or(Overlap::Different);
                    let found_partial = node
                        .partial
                        .iter()
                        .map(|other| conflict(target, other))
                        .max()
                        .unwrap_or(Overlap::Different);
                    match found_sure.max(found_partial.min(Overlap::Maybe)) {
                        Overlap::Different => {}
                        Overlap::Maybe => after
                            .entry(earlier)
                            .or_default()
                            .push(Reason::MaybeTarget(target.clone())),
                        Overlap::Same => {
                            after
                                .entry(earlier)
                                .or_default()
                                .push(Reason::Target(target.clone()));
                            // A read after reads keeps looking for the
                            // write before them; a write ends the search.
                            if sure.clone().any(|other| ends_search(target, other)) {
                                break;
                            }
                        }
                    }
                }
            }

            // A statement with effects waits for every earlier statement that
            // may `return` or `fail` (issue #143): what is written after a
            // guard clause never acts once the function has left there.
            if !result.effects.is_empty() {
                for (earlier, node) in nodes.iter().enumerate() {
                    if node.guards {
                        after.entry(earlier).or_default().push(Reason::Guard);
                    }
                }
            }

            // A pause comes after every earlier statement, and every later
            // statement comes after the last pause before it. A clock read
            // comes after every earlier statement too.
            if result.effects.contains(&Target::Clock) && !result.effects.contains(&Target::Pause) {
                for earlier in 0..nodes.len() {
                    after
                        .entry(earlier)
                        .or_default()
                        .push(Reason::Target(Target::Clock));
                }
            }
            if result.effects.contains(&Target::Pause) {
                for earlier in 0..nodes.len() {
                    after
                        .entry(earlier)
                        .or_default()
                        .push(Reason::Target(Target::Pause));
                }
            } else {
                for (earlier, node) in nodes.iter().enumerate().rev() {
                    if !node.effects.contains(&Target::Pause) {
                        continue;
                    }
                    let reason = if node.partial.contains(&Target::Pause) {
                        Reason::MaybeTarget(Target::Pause)
                    } else {
                        Reason::Target(Target::Pause)
                    };
                    let sure = matches!(reason, Reason::Target(_));
                    let reasons = after.entry(earlier).or_default();
                    if !reasons.contains(&reason) {
                        reasons.push(reason);
                    }
                    if sure {
                        break;
                    }
                }
            }
            for reasons in after.values_mut() {
                reasons.dedup();
            }

            if let Some(name) = &binds {
                bound.insert(name.clone(), index);
            }
            value.effects.extend(result.effects.iter().cloned());
            if last {
                value.value = if matches!(statement, Statement::Expression(_)) {
                    result.value.clone()
                } else {
                    Abstract::default()
                };
            }
            let partial = match &state.branching {
                Some(branching) => {
                    let sure = branching.sure();
                    result.effects.difference(&sure).cloned().collect()
                }
                None => Targets::new(),
            };
            nodes.push(Node {
                partial,
                branches: state.branching,
                span: statement_span(statement),
                deferred: if binds.is_some() {
                    result.value.deferred
                } else {
                    Targets::new()
                },
                binds,
                effects: result.effects,
                may_exit: state.may_exit,
                guards: state.guards,
                after: after
                    .into_iter()
                    .map(|(node, reasons)| Edge { node, reasons })
                    .collect(),
                children: state.children,
            });
        }
        (
            BlockGraph {
                span: Span::default(),
                nodes,
            },
            value,
        )
    }

    fn statement(&mut self, statement: &Statement, used: bool) -> (Option<String>, Value) {
        match statement {
            Statement::Binding { name, value, .. } => {
                let result = self.expression(value, true);
                let literal = self.literal(value);
                self.declare(&name.name, result.value.clone()).literal = literal;
                (Some(name.name.clone()), result)
            }
            Statement::Expression(expression) => (None, self.expression(expression, used)),
            Statement::Function(_) => {
                unreachable!("local functions are lifted out before this phase")
            }
        }
    }

    fn declare(&mut self, name: &str, value: Abstract) -> &mut Local {
        let scope = self.scopes.last_mut().expect("a scope");
        scope.insert(
            name.to_string(),
            Local {
                value,
                ..Local::default()
            },
        );
        scope.get_mut(name).expect("just inserted")
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn mark_exit(&mut self) {
        if let Some(state) = self.statements.last_mut() {
            state.may_exit = true;
        }
    }

    /// Marks a `return` or `fail` written in the current statement.
    fn mark_guard(&mut self) {
        self.mark_exit();
        if let Some(state) = self.statements.last_mut() {
            state.guards = true;
        }
    }

    /// Keeps the branches of the expression that is the whole statement.
    fn record_branching(&mut self, span: Span, branching: Branching) {
        if let Some(state) = self.statements.last_mut()
            && state.top == Some(span)
            && state.branching.is_none()
        {
            state.branching = Some(branching);
        }
    }

    fn add_child(&mut self, label: Label, graph: BlockGraph) {
        if let Some(state) = self.statements.last_mut() {
            state.children.push((label, graph));
        }
    }

    // ----- Expressions -----------------------------------------------------

    fn type_of(&self, expression: &Expression) -> Option<&'a Type> {
        self.checked.expression_types.get(&expression.span)
    }

    fn expression(&mut self, expression: &Expression, used: bool) -> Value {
        let mut result = self.expression_value(expression, used);
        // Only functions, generators and objects can run code later.
        if let Some(ty) = self.type_of(expression)
            && !carries_effects(ty)
            && !is_object(ty)
        {
            result.value.deferred.clear();
        }
        result
    }

    fn expression_value(&mut self, expression: &Expression, used: bool) -> Value {
        let mut value = Value::default();
        match &expression.kind {
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit => {}
            ExpressionKind::Foreign(call) => {
                for (argument, ty) in call.arguments.iter().zip(&call.parameters) {
                    let result = self.expression(argument, true);
                    value.effects.extend(result.effects);
                    // C calls a callback's function while the call runs.
                    if ty.callback.is_some() {
                        let called = self.callable(&result.value, CallSite { slots: Vec::new() });
                        value.effects.extend(called);
                    }
                }
                // Calls into one C library run in the order written, and
                // alongside every other target; `pure` ones need no order.
                if !call.pure {
                    let path = FilePath::Literal(format!("<foreign {}>", call.library));
                    value.effects.insert(Target::File(path, FileUse::Write));
                }
            }
            ExpressionKind::Partial { function, captured } => {
                // A local function used as a value: calling it later runs
                // the lifted function with these captured values first.
                let mut slots = Vec::new();
                for item in captured {
                    let result = self.expression(item, true);
                    value.effects.extend(result.effects);
                    slots.push(Some(Slot {
                        value: result.value,
                        expression: Some(item),
                    }));
                }
                if let Some(&index) = self.function_names.get(function.as_str()) {
                    let total = parameter_names(self.functions[index]).len();
                    slots.resize_with(total, || None);
                    let (effects, _) = self.run(Key::Function(index), &CallSite { slots }, None);
                    value.value = Abstract::deferred(effects);
                }
            }
            ExpressionKind::SelfValue => {
                if let Some(local) = self.lookup("self") {
                    value.value = local.value.clone();
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        let result = self.expression(inner, true);
                        let implicit = self.implicit_method(inner, &result.value, "to_string", &[]);
                        value.effects.extend(result.effects);
                        value.effects.extend(implicit);
                    }
                }
            }
            ExpressionKind::Name(name) => value.value = self.name_value(name, expression),
            ExpressionKind::TypeApplied { .. } => {}
            ExpressionKind::List(items) => {
                let mut element: Option<Abstract> = None;
                for item in items {
                    let result = self.expression(item, true);
                    value.effects.extend(result.effects);
                    element = Some(match element {
                        Some(element) => element.join(&result.value),
                        None => result.value,
                    });
                }
                value.value.element = element.map(Arc::new);
            }
            ExpressionKind::Unary { operand, .. } => {
                value.effects = self.expression(operand, true).effects;
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => {
                let left_value = self.expression(left, true);
                let right_value = self.expression(right, true);
                value.effects.extend(left_value.effects);
                value.effects.extend(right_value.effects);
                match operator {
                    BinaryOperator::Pair => {
                        value.value.class = match self.type_of(expression) {
                            Some(Type::Class(class)) => Some(*class),
                            _ => None,
                        };
                        Arc::make_mut(&mut value.value.fields)
                            .insert("first".to_string(), left_value.value);
                        Arc::make_mut(&mut value.value.fields)
                            .insert("second".to_string(), right_value.value);
                    }
                    BinaryOperator::Equal | BinaryOperator::NotEqual => {
                        let implicit = self.implicit_method(
                            left,
                            &left_value.value,
                            "equals",
                            &[(right_value.value, right)],
                        );
                        value.effects.extend(implicit);
                    }
                    BinaryOperator::Default => {
                        value.value = left_value.value.join(&right_value.value);
                    }
                    BinaryOperator::Add
                        if matches!(self.type_of(expression), Some(Type::List(_))) =>
                    {
                        value.value = list_of(
                            left_value
                                .value
                                .element()
                                .join(&right_value.value.element()),
                        );
                    }
                    _ => {}
                }
            }
            ExpressionKind::Call { callee, arguments } => {
                value = self.call(callee, arguments, expression);
                self.calls.insert(expression.span);
                if !value.effects.is_empty() || !value.value.deferred.is_empty() {
                    self.acting_calls.insert(expression.span);
                }
            }
            ExpressionKind::Field { object, field } => {
                value = self.field(object, field, expression);
            }
            ExpressionKind::Index { object, index } => {
                let list = self.expression(object, true);
                value.effects = list.effects;
                value.effects.extend(self.expression(index, true).effects);
                value.value = self.with_type(list.value.element(), expression);
            }
            ExpressionKind::PassUp(inner, _) => {
                value = self.expression(inner, true);
                self.mark_exit();
            }
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                value.effects = self.expression(subject, true).effects;
                let mut branching = Branching {
                    always: value.effects.clone(),
                    arms: Vec::new(),
                };
                let (graph, then_value) = self.block(then_block, used);
                self.add_child(Label::WhenPresent, graph);
                branching
                    .arms
                    .push((Some(then_block.span), then_value.effects.clone()));
                value.effects.extend(then_value.effects);
                value.value = then_value.value;
                if let Some(else_block) = else_block {
                    let (graph, else_value) = self.block(else_block, used);
                    self.add_child(Label::Otherwise, graph);
                    branching
                        .arms
                        .push((Some(else_block.span), else_value.effects.clone()));
                    value.effects.extend(else_value.effects);
                    value.value = value.value.join(&else_value.value);
                } else {
                    branching.arms.push((None, Targets::new()));
                }
                self.record_branching(expression.span, branching);
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                value.effects = self.expression(subject, true).effects;
                let present = self.expression(when_present, used);
                let absent = self.expression(when_absent, used);
                value.effects.extend(present.effects);
                value.effects.extend(absent.effects);
                value.value = present.value.join(&absent.value);
            }
            ExpressionKind::Is {
                value: subject,
                pattern,
            } => {
                let result = self.expression(subject, true);
                value.effects = result.effects;
                // `if result is Failure(message) { ... }` binds `message`.
                self.declare_pattern(pattern, &result.value);
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                let mut branching = Branching::default();
                value = self.if_expression(
                    condition,
                    then_block,
                    else_branch.as_deref(),
                    used,
                    Label::Then,
                    &mut branching,
                );
                self.record_branching(expression.span, branching);
            }
            ExpressionKind::Match { subject, arms } => {
                let matched = self.expression(subject, true);
                value.effects = matched.effects;
                let mut branching = Branching {
                    always: value.effects.clone(),
                    arms: Vec::new(),
                };
                let mut joined: Option<Abstract> = None;
                for arm in arms {
                    self.scopes.push(HashMap::default());
                    self.declare_pattern(&arm.pattern, &matched.value);
                    if let Some(guard) = &arm.guard {
                        let result = self.expression(guard, true);
                        let implicit = self.implicit_method(guard, &result.value, "to_bool", &[]);
                        // Guards run before an arm is chosen.
                        branching.always.extend(result.effects.iter().cloned());
                        branching.always.extend(implicit.iter().cloned());
                        value.effects.extend(result.effects);
                        value.effects.extend(implicit);
                    }
                    let result = if let ExpressionKind::Block(block) = &arm.body.kind {
                        let (graph, result) = self.block(block, used);
                        self.add_child(Label::Arm(arm.pattern.span), graph);
                        result
                    } else {
                        self.expression(&arm.body, used)
                    };
                    let scope = self.scopes.pop().expect("arm scope");
                    let result = forget_scope(result, &scope);
                    branching
                        .arms
                        .push((Some(arm.body.span), result.effects.clone()));
                    value.effects.extend(result.effects);
                    joined = Some(match joined {
                        Some(joined) => joined.join(&result.value),
                        None => result.value,
                    });
                }
                value.value = joined.unwrap_or_default();
                self.record_branching(expression.span, branching);
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                let iterated = self.expression(iterable, true);
                value.effects = iterated.effects;
                self.scopes.push(HashMap::default());
                let element = match self.type_of(iterable) {
                    Some(Type::List(_)) => iterated.value.element(),
                    _ => Abstract::any(),
                };
                self.declare(&variable.name, element);
                let (graph, body_value) = self.block(body, used);
                let scope = self.scopes.pop().expect("loop scope");
                let body_value = forget_scope(body_value, &scope);
                if used {
                    // A `for` expression is a lazy generator: the loop, and
                    // the generator it goes through, run when it is consumed.
                    self.add_child(Label::LazyBody, graph);
                    value.value.deferred.extend(body_value.effects);
                    value.value.deferred.extend(iterated.value.deferred);
                } else {
                    // A `for` statement consumes its generator at once.
                    self.add_child(Label::Body, graph);
                    value.effects.extend(iterated.value.deferred);
                    value.effects.extend(body_value.effects);
                }
            }
            ExpressionKind::Block(block) => {
                let (graph, result) = self.block(block, used);
                self.add_child(Label::Block, graph);
                value = result;
            }
            ExpressionKind::Atomic(block) => {
                let (graph, result) = self.block(block, used);
                self.add_child(Label::Atomic, graph);
                value = result;
            }
            ExpressionKind::With { bindings, body } => {
                self.scopes.push(HashMap::default());
                for binding in bindings {
                    let opened = self.expression(&binding.value, true);
                    value.effects.extend(opened.effects);
                    self.declare(&binding.name.name, opened.value);
                }
                let (graph, result) = self.block(body, used);
                self.add_child(Label::Block, graph);
                value.effects.extend(result.effects);
                value.value = result.value;
                // The resources are closed after the block, the last first.
                for binding in bindings.iter().rev() {
                    let closed = self.expression(&binding.close, false);
                    value.effects.extend(closed.effects);
                }
                let scope = self.scopes.pop().expect("with scope");
                value = forget_scope(value, &scope);
            }
            ExpressionKind::Return(returned) => {
                if let Some(returned) = returned {
                    let result = self.expression(returned, true);
                    value.effects = result.effects;
                    self.returns = Some(match self.returns.take() {
                        Some(previous) => previous.join(&result.value),
                        None => result.value,
                    });
                }
                self.mark_guard();
            }
            ExpressionKind::Spread(inner) => {
                value.effects = self.expression(inner, true).effects;
            }
            ExpressionKind::Fail(error) => {
                value.effects = self.expression(error, true).effects;
                self.mark_guard();
            }
        }
        value
    }

    fn if_expression(
        &mut self,
        condition: &Expression,
        then_block: &Block,
        else_branch: Option<&Expression>,
        used: bool,
        then_label: Label,
        branching: &mut Branching,
    ) -> Value {
        let mut value = Value::default();
        // The scope holds names bound by `if value is Failure(message)`.
        self.scopes.push(HashMap::default());
        let tested = self.expression(condition, true);
        value.effects = tested.effects;
        value
            .effects
            .extend(self.implicit_method(condition, &tested.value, "to_bool", &[]));
        // Counting every condition of an `else if` chain as run before a
        // branch is chosen overstates what surely runs, which is safe.
        branching.always.extend(value.effects.iter().cloned());
        let (graph, then_value) = self.block(then_block, used);
        let scope = self.scopes.pop().expect("condition scope");
        let then_value = forget_scope(then_value, &scope);
        self.add_child(then_label, graph);
        branching
            .arms
            .push((Some(then_block.span), then_value.effects.clone()));
        value.effects.extend(then_value.effects);
        value.value = then_value.value;
        let other = match else_branch.map(|branch| &branch.kind) {
            Some(ExpressionKind::Block(block)) => {
                let (graph, else_value) = self.block(block, used);
                self.add_child(Label::Else, graph);
                branching
                    .arms
                    .push((Some(block.span), else_value.effects.clone()));
                Some(else_value)
            }
            Some(ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            }) => Some(self.if_expression(
                condition,
                then_block,
                else_branch.as_deref(),
                used,
                Label::ElseIfThen,
                branching,
            )),
            Some(_) => {
                let other = else_branch.expect("matched above");
                let result = self.expression(other, used);
                branching
                    .arms
                    .push((Some(other.span), result.effects.clone()));
                Some(result)
            }
            None => {
                branching.arms.push((None, Targets::new()));
                None
            }
        };
        if let Some(other) = other {
            value.effects.extend(other.effects);
            value.value = value.value.join(&other.value);
        }
        value
    }

    fn declare_pattern(&mut self, pattern: &Pattern, matched: &Abstract) {
        match &pattern.kind {
            PatternKind::Binding(name) => {
                self.declare(name, matched.clone());
            }
            // The error of a failure: not tracked.
            PatternKind::Failure(inner) => self.declare_pattern(inner, &Abstract::any()),
            PatternKind::List {
                before,
                rest,
                after,
            } => {
                let element = matched.element();
                for item in before.iter().chain(after) {
                    self.declare_pattern(item, &element);
                }
                if let Some(name) = rest.as_ref().and_then(|rest| rest.name.as_ref()) {
                    self.declare(&name.name, matched.clone());
                }
            }
            PatternKind::Destructure { fields, .. } => {
                for field in fields {
                    let value = self
                        .reach(matched.clone(), &field.name.name)
                        .field(&field.name.name);
                    match &field.pattern {
                        Some(pattern) => self.declare_pattern(pattern, &value),
                        None => {
                            self.declare(&field.name.name, value);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Completes what is known of a value with what its type says: a value
    /// tied to a parameter that can be called does what the argument does.
    fn with_type(&self, mut value: Abstract, expression: &Expression) -> Abstract {
        if let Some(origin) = &value.origin
            && value.class.is_none()
            && value.deferred.is_empty()
            && self.may_be_called(expression)
        {
            value.deferred.insert(Target::Argument(origin.clone()));
        }
        value
    }

    fn name_value(&self, name: &str, expression: &Expression) -> Abstract {
        if let Some(local) = self.lookup(name) {
            return self.with_type(local.value.clone(), expression);
        }
        if let Some(&index) = self.function_names.get(name) {
            // A named function used as a value: called later with arguments
            // not known here.
            let instance = self.generic_instance(Key::Function(index));
            return Abstract::deferred(generalize(&self.summary(instance).effects));
        }
        Abstract::default()
    }

    /// Whether calling or consuming this value can run code: functions,
    /// generators, and objects (which may have a `call` method).
    fn may_be_called(&self, expression: &Expression) -> bool {
        match self.type_of(expression) {
            None => true,
            Some(ty) => carries_effects(ty) || is_object(ty),
        }
    }

    fn field(&mut self, object: &Expression, field: &Identifier, expression: &Expression) -> Value {
        if let Some(class) = self.class_named(object) {
            // `User.guest`: a static method used as a value.
            let instance = self.generic_instance(Key::Method(class, field.name.clone()));
            return Value::of(Abstract::deferred(generalize(
                &self.summary(instance).effects,
            )));
        }
        let object_value = self.expression(object, true);
        let object_type = self.type_of(object);
        let is_method = object_type
            .and_then(|ty| self.members(ty))
            .is_some_and(|members| {
                members.field(&field.name).is_none() && members.method(&field.name).is_some()
            });
        let value = if is_method {
            // A bound method: `max.greeting` runs `greeting` when called,
            // with arguments not known here.
            let call_site = CallSite {
                slots: vec![Some(Slot {
                    value: object_value.value.clone(),
                    expression: Some(object),
                })],
            };
            let (effects, _) = self.method_effects(
                &object_value.value,
                object_type,
                &field.name,
                call_site,
                None,
            );
            Abstract::deferred(effects)
        } else {
            let reached = self.reach(object_value.value.clone(), &field.name);
            self.with_type(reached.field(&field.name), expression)
        };
        Value {
            effects: object_value.effects,
            value,
        }
    }

    fn members(&self, ty: &'a Type) -> Option<Arc<crate::types::Members>> {
        self.members
            .borrow_mut()
            .entry(std::ptr::from_ref(ty) as usize)
            .or_insert_with(|| self.checked.types.members(ty))
            .clone()
    }

    fn class_named(&self, expression: &Expression) -> Option<ClassId> {
        match &expression.kind {
            ExpressionKind::Name(name)
                if self.lookup(name).is_none()
                    && !self.function_names.contains_key(name.as_str()) =>
            {
                self.class_names.get(name.as_str()).copied()
            }
            _ => None,
        }
    }

    /// A value the analysis does not follow: if it could run code, it may do
    /// anything.
    fn unknown(&self, expression: &Expression) -> Abstract {
        if self
            .type_of(expression)
            .is_none_or(|ty| carries_effects(ty) || is_object(ty))
        {
            Abstract::any()
        } else {
            Abstract::default()
        }
    }

    fn call(&mut self, callee: &Expression, arguments: &[Argument], call: &Expression) -> Value {
        let mut value = Value::default();
        let argument_values: Vec<Abstract> = arguments
            .iter()
            .map(|argument| {
                let result = self.expression(&argument.value, true);
                value.effects.extend(result.effects);
                result.value
            })
            .collect();
        let site = |parameters: &[String], skip: usize| -> CallSite {
            let mut slots: Vec<Option<Slot>> = (0..skip).map(|_| None).collect();
            for slot in line_up(&parameters[skip..], arguments) {
                slots.push(slot.map(|index| Slot {
                    value: argument_values[index].clone(),
                    expression: Some(&arguments[index].value),
                }));
            }
            CallSite { slots }
        };

        if let ExpressionKind::Name(name) = &callee.kind
            && self.lookup(name).is_none()
        {
            if name == crate::codegen::split::GATE {
                // Asks the pool whether to run a split statement's parts.
                return value;
            }
            let short = crate::modules::built_in_function(name).unwrap_or("");
            match short {
                "print" | "eprint" => {
                    value.effects.insert(Target::Console);
                    if let (Some(argument), Some(printed)) =
                        (arguments.first(), argument_values.first())
                    {
                        let implicit =
                            self.implicit_method(&argument.value, printed, "to_string", &[]);
                        value.effects.extend(implicit);
                    }
                    return value;
                }
                "read_line" | "expect" | "input_bytes" | "output_bytes" => {
                    value.effects.insert(Target::Console);
                    return value;
                }
                crate::expect::COMPARED => {
                    // Shown with `to_string` when the check fails.
                    value.effects.insert(Target::Console);
                    for (argument, shown) in arguments.iter().zip(&argument_values).skip(1) {
                        let implicit =
                            self.implicit_method(&argument.value, shown, "to_string", &[]);
                        value.effects.extend(implicit);
                    }
                    return value;
                }
                crate::equality::ORDER => {
                    // The parts of the values are ordered by their `compare`.
                    if let Some(ty) = arguments
                        .first()
                        .and_then(|argument| self.type_of(&argument.value))
                    {
                        value.effects.extend(self.compare_effects(ty));
                    }
                    return value;
                }
                "now" => {
                    value.effects.insert(Target::Clock);
                    return value;
                }
                "pause" => {
                    value.effects.insert(Target::Pause);
                    return value;
                }
                "first_finished" | "trace_span" | "measured" | "network_serve" => {
                    // What each function of the list does, when called.
                    if let Some(works) = argument_values.first() {
                        value.effects.extend(
                            self.callable(&works.element(), CallSite { slots: Vec::new() }),
                        );
                    }
                    if short == "measured" {
                        value.effects.insert(Target::Clock);
                    }
                    if short == "network_serve" {
                        // Until the listener is closed: a barrier.
                        value.effects.insert(Target::Pause);
                    }
                    value.value = self.unknown(call);
                    return value;
                }
                "local_zone" => {
                    // Reads the environment and where /etc/localtime points.
                    let path = FilePath::Literal("/etc/localtime".to_string());
                    value.effects.insert(Target::File(path, FileUse::Read));
                    return value;
                }
                "zone_data" => {
                    let parameters = ["path".to_string()];
                    let path = match line_up(&parameters, arguments)[0] {
                        Some(index) => self.path_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    value.effects.insert(Target::File(path, FileUse::Read));
                    return value;
                }
                // The arguments and environment never change while the
                // program runs: reading them acts on no target.
                short if acts_on_nothing(short) => {
                    return value;
                }
                "ui_kept" => {
                    // What the function does, when it is called.
                    if let Some(make) = argument_values.last() {
                        value
                            .effects
                            .extend(self.callable(make, CallSite { slots: Vec::new() }));
                    }
                    value.value = self.unknown(call);
                    return value;
                }
                "sql_run" | "sql_version" => {
                    // The database's name and the tables the compiler
                    // worked out, as `user:r order:w`, are literals in the
                    // generated code that calls this.
                    let names: &[&str] = match short {
                        "sql_run" => &["name", "driver", "address", "schema", "tables"],
                        _ => &["name", "tables"],
                    };
                    let parameters: Vec<String> =
                        names.iter().map(|name| name.to_string()).collect();
                    let slots = line_up(&parameters, arguments);
                    let database = slots[0].and_then(|index| self.literal(&arguments[index].value));
                    let tables = slots[names.len() - 1]
                        .and_then(|index| self.literal(&arguments[index].value));
                    match (database, tables) {
                        // Applying migrations: everything before it comes
                        // first, everything after waits.
                        (_, Some(tables)) if tables == crate::sql::MIGRATE => {
                            value.effects.insert(Target::Pause);
                        }
                        (Some(database), Some(tables)) => {
                            for entry in tables.split_whitespace() {
                                let (table, table_use) = match entry.rsplit_once(':') {
                                    Some((table, "r")) => (table, FileUse::Read),
                                    Some((table, _)) => (table, FileUse::Write),
                                    None => (entry, FileUse::Write),
                                };
                                value.effects.insert(Target::Table(
                                    database.clone(),
                                    table.to_string(),
                                    table_use,
                                ));
                            }
                        }
                        _ => {
                            value.effects.insert(Target::Any);
                        }
                    }
                    return value;
                }
                "process_run" | "process_start" | "process_control" | "process_lines"
                | "update_run" => {
                    // Another program may act on any file, URL or table: a
                    // barrier, like `sleep`.
                    value.effects.insert(Target::Pause);
                    return value;
                }
                "server_run" => {
                    // Serving runs until the program is stopped.
                    value.effects.insert(Target::Pause);
                    return value;
                }
                "store_get" | "store_put" | "store_swap" | "store_forget" => {
                    // Each store is a target: reads of it may overlap,
                    // writes wait for the reads and writes before them.
                    let store = arguments
                        .first()
                        .and_then(|argument| self.literal(&argument.value))
                        .unwrap_or_default();
                    let store_use = if short == "store_get" {
                        FileUse::Read
                    } else {
                        FileUse::Write
                    };
                    value.effects.insert(Target::Web(
                        FilePath::Literal(format!("#store {store}")),
                        store_use,
                    ));
                    return value;
                }
                "server_state" => {
                    // Rate limits and stored sessions: shared state, used in
                    // order.
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#state".to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                "log_run" => {
                    // Log lines keep their order with each other and with
                    // what `print` writes, wherever they go.
                    value.effects.insert(Target::Console);
                    return value;
                }
                "redis_run" | "redis_listen" | "redis_follow" | "redis_subscribe" => {
                    // Each declared key is a target: reads of it may
                    // overlap, writes wait for what came before. A block's
                    // `run` (any command) is a target of its own.
                    let target = arguments
                        .first()
                        .and_then(|argument| self.literal(&argument.value))
                        .unwrap_or_default();
                    let operation = arguments
                        .get(1)
                        .and_then(|argument| self.literal(&argument.value))
                        .unwrap_or_default();
                    let key_use = if short == "redis_run"
                        && matches!(operation.as_str(), "read" | "peek" | "watch")
                    {
                        FileUse::Read
                    } else {
                        FileUse::Write
                    };
                    value.effects.insert(Target::Web(
                        FilePath::Literal(format!("#redis {target}")),
                        key_use,
                    ));
                    return value;
                }
                short @ ("socket_run" | "socket_messages") => {
                    // A websocket's messages: those sent keep their order,
                    // as do those received; a send does not wait for a
                    // receive, nor a receive for a send. Opening and closing
                    // act on both.
                    let operation = if short == "socket_messages" {
                        "receive".to_string()
                    } else {
                        arguments
                            .first()
                            .and_then(|argument| self.literal(&argument.value))
                            .unwrap_or_default()
                    };
                    let sides: &[&str] = match operation.as_str() {
                        "send" => &["#websocket sent"],
                        "receive" => &["#websocket received"],
                        _ => &["#websocket sent", "#websocket received"],
                    };
                    for side in sides {
                        value.effects.insert(Target::Web(
                            FilePath::Literal(side.to_string()),
                            FileUse::Write,
                        ));
                    }
                    return value;
                }
                "network_run" | "network_coming" => {
                    // Connections and packets, in the order written.
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#network".to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                "metrics_run" => {
                    // Adding needs no order with other adding; setting a
                    // value and reading them all do.
                    let operation = arguments
                        .first()
                        .and_then(|argument| self.literal(&argument.value));
                    let metrics_use = match operation.as_deref() {
                        Some("add" | "observe") => FileUse::Read,
                        _ => FileUse::Write,
                    };
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#metrics".to_string()),
                        metrics_use,
                    ));
                    return value;
                }
                "mail_run" => {
                    // Mail goes out in the order it is written.
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#mail".to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                "security_run" => {
                    // Salts, nonces and tokens read the system's source of
                    // randomness; reads may overlap.
                    let path = FilePath::Literal("/dev/urandom".to_string());
                    value.effects.insert(Target::File(path, FileUse::Read));
                    return value;
                }
                "graphics_run" | "graphics_next" | "graphics_images" | "graphics_requests"
                | "graphics_pick" | "work_give" | "work_take" => {
                    // The app's window and its next handler: in order.
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#app".to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                "sound_run" | "sound_wait" | "sound_ready" | "sound_record" => {
                    // The speakers: sounds start and are waited for in order.
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#sound".to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                "browser_next" => {
                    // The page's next handler: set in order.
                    value.effects.insert(Target::Web(
                        FilePath::Literal("#page".to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                short @ ("server_publish" | "server_stream") => {
                    // Messages to websockets, and the chunks of a streamed
                    // answer, keep their order.
                    let target = if short == "server_publish" {
                        "#topics"
                    } else {
                        "#stream"
                    };
                    value.effects.insert(Target::Web(
                        FilePath::Literal(target.to_string()),
                        FileUse::Write,
                    ));
                    return value;
                }
                "http_open" | "http_close" => {
                    // Ordered only with the other clients opened and closed.
                    let path = FilePath::Literal("<http clients>".to_string());
                    value.effects.insert(Target::File(path, FileUse::Write));
                    return value;
                }
                short @ ("client_read" | "client_write") => {
                    let parameters = [
                        "client".to_string(),
                        "method".to_string(),
                        "url".to_string(),
                    ];
                    let url = match line_up(&parameters, arguments)[2] {
                        Some(index) => self.url_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    let web_use = if short == "client_read" {
                        FileUse::Read
                    } else {
                        FileUse::Write
                    };
                    value.effects.insert(Target::Web(url, web_use));
                    return value;
                }
                "piece_lines" => {
                    // Reads its source where the program loops over it.
                    if let Some(source) = argument_values.first() {
                        value.value.deferred.extend(source.deferred.clone());
                    }
                    if name.starts_with("http.") {
                        let url = FilePath::Computed;
                        value.effects.insert(Target::Web(url, FileUse::Read));
                    }
                    return value;
                }
                "http_stream" | "http_head" => {
                    // A streamed answer: the request starts at once, and
                    // its body is read where the program loops over it.
                    let url = match arguments.get(1).filter(|_| short == "http_stream") {
                        Some(argument) => self.url_of(&argument.value),
                        None => FilePath::Computed,
                    };
                    value.effects.insert(Target::Web(url, FileUse::Read));
                    return value;
                }
                "http_download" => {
                    let parameters = [
                        "method".to_string(),
                        "url".to_string(),
                        "headers".to_string(),
                        "body".to_string(),
                        "milliseconds".to_string(),
                        "path".to_string(),
                    ];
                    let lined = line_up(&parameters, arguments);
                    let url = match lined[1] {
                        Some(index) => self.url_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    let path = match lined[5] {
                        Some(index) => self.path_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    value.effects.insert(Target::Web(url, FileUse::Read));
                    value.effects.insert(Target::File(path, FileUse::Write));
                    return value;
                }
                short @ ("http_read" | "http_write" | "browser_fetch") => {
                    let parameters = ["method".to_string(), "url".to_string()];
                    let url = match line_up(&parameters, arguments)[1] {
                        Some(index) => self.url_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    let web_use = if short != "http_write" {
                        FileUse::Read
                    } else {
                        FileUse::Write
                    };
                    value.effects.insert(Target::Web(url, web_use));
                    return value;
                }
                "temporary_folder_path" => {
                    // Makes a folder of a new name: ordered only with the
                    // other temporary folders made.
                    let path = FilePath::Literal("<temporary folders>".to_string());
                    value.effects.insert(Target::File(path, FileUse::Write));
                    return value;
                }
                "system_seed" => {
                    // Reads the system's source of randomness.
                    let path = FilePath::Literal("/dev/urandom".to_string());
                    value.effects.insert(Target::File(path, FileUse::Read));
                    return value;
                }
                short @ ("read_file" | "read_bytes" | "write_file" | "append_file"
                | "delete_file" | "file_exists" | "list_folder" | "create_folder"
                | "delete_folder" | "file_facts" | "file_part" | "file_mode") => {
                    let parameters = ["path".to_string(), "contents".to_string()];
                    let path = match line_up(&parameters, arguments)[0] {
                        Some(index) => self.path_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    let file_use = if matches!(
                        short,
                        "read_file"
                            | "read_bytes"
                            | "file_exists"
                            | "list_folder"
                            | "file_facts"
                            | "file_part"
                    ) {
                        FileUse::Read
                    } else {
                        FileUse::Write
                    };
                    value.effects.insert(Target::File(path, file_use));
                    return value;
                }
                "copy_file" | "move_file" => {
                    let parameters = ["path".to_string(), "to".to_string()];
                    let lined = line_up(&parameters, arguments);
                    let named = |index: Option<usize>| match index {
                        Some(index) => self.path_of(&arguments[index].value),
                        None => FilePath::Computed,
                    };
                    let (from, to) = (named(lined[0]), named(lined[1]));
                    let from_use = if short == "copy_file" {
                        FileUse::Read
                    } else {
                        FileUse::Write
                    };
                    value.effects.insert(Target::File(from, from_use));
                    value.effects.insert(Target::File(to, FileUse::Write));
                    return value;
                }
                "exit" => {
                    // A barrier, unlike `panic`: nothing written after an
                    // `exit` starts early, so it never runs ahead of it.
                    value.effects.insert(Target::Pause);
                    self.mark_exit();
                    return value;
                }
                "panic" => {
                    self.mark_exit();
                    return value;
                }
                _ => {}
            }
            if let Some(&index) = self.function_names.get(name.as_str()) {
                let parameters = parameter_names(self.functions[index]);
                let call_site = site(&parameters, 0);
                let (effects, returned) = self.run(Key::Function(index), &call_site, Some(call));
                value.effects.extend(effects);
                value.value = returned;
                return value;
            }
            if matches!(name.as_str(), "Map" | "Set")
                && !self.class_names.contains_key(name.as_str())
            {
                // `Map(...)` and `Set(...)` are pure, unless their keys
                // are a class ordered by its `compare` method.
                if let Some(Type::Map(key, _) | Type::Set(key)) = self.type_of(call) {
                    value.effects.extend(self.compare_effects(key));
                }
                return value;
            }
            if let Some(&class) = self.class_names.get(name.as_str()) {
                // Constructors are pure; the object remembers its fields.
                let fields: Vec<String> = self.classes[class]
                    .fields
                    .iter()
                    .map(|field| field.name.name.clone())
                    .collect();
                let mut object = Abstract {
                    class: Some(class),
                    ..Abstract::default()
                };
                for (field, slot) in fields.iter().zip(line_up(&fields, arguments)) {
                    if let Some(index) = slot {
                        Arc::make_mut(&mut object.fields)
                            .insert(field.clone(), argument_values[index].clone());
                    }
                }
                value.value = object.truncate(DEPTH);
                return value;
            }
        }

        if let ExpressionKind::Field { object, field } = &callee.kind {
            if let Some(class) = self.class_named(object) {
                let key = Key::Method(class, field.name.clone());
                let parameters = parameter_names(self.function(&key));
                let call_site = site(&parameters, 0);
                let (effects, returned) = self.run(key, &call_site, Some(call));
                value.effects.extend(effects);
                value.value = returned;
                return value;
            }
            let object_value = self.expression(object, true);
            value.effects.extend(object_value.effects.iter().cloned());
            let receiver = object_value.value;
            let object_type = self.type_of(object);
            let method = field.name.as_str();
            // Keys, and items sorted, of a class are ordered by its
            // `compare` method.
            let ordered = match (object_type, method) {
                (Some(Type::Map(key, _) | Type::Set(key)), _) => Some(&**key),
                (Some(Type::List(item)), "sorted" | "minimum" | "maximum" | "to_set")
                | (Some(Type::Generator(item)), "to_set") => Some(&**item),
                (Some(Type::List(_) | Type::Generator(_)), "to_map") => match self.type_of(call) {
                    Some(Type::Map(key, _)) => Some(&**key),
                    _ => None,
                },
                _ => None,
            };
            if let Some(ordered) = ordered {
                value.effects.extend(self.compare_effects(ordered));
            }
            match (object_type, method) {
                (Some(Type::List(_) | Type::Generator(_)), "map" | "filter" | "fold") => {
                    let function = match argument_values.last() {
                        Some(function) => self.callable(function, CallSite { slots: Vec::new() }),
                        None => Targets::new(),
                    };
                    let lazy = matches!(object_type, Some(Type::Generator(_)));
                    if lazy && method != "fold" {
                        value.value.deferred.extend(receiver.deferred);
                        value.value.deferred.extend(function);
                    } else {
                        if lazy {
                            value.effects.extend(receiver.deferred);
                        }
                        value.effects.extend(function);
                        value.value = self.unknown(call);
                    }
                }
                (Some(Type::Generator(_)), "to_list") => {
                    value.effects.extend(receiver.deferred);
                }
                (Some(Type::Generator(_)), "to_set" | "to_map") => {
                    value.effects.extend(receiver.deferred);
                    value.value = self.unknown(call);
                }
                (Some(Type::Generator(_)), "find" | "any" | "all" | "count") => {
                    value.effects.extend(receiver.deferred);
                    if let Some(function) = argument_values.last() {
                        value
                            .effects
                            .extend(self.callable(function, CallSite { slots: Vec::new() }));
                    }
                    value.value = self.unknown(call);
                }
                (Some(Type::List(_)), "flat_map") => {
                    if let Some(function) = argument_values.last() {
                        value
                            .effects
                            .extend(self.callable(function, CallSite { slots: Vec::new() }));
                    }
                    value.value = self.unknown(call);
                }
                (Some(Type::List(_)), "flatten") => value.value = self.unknown(call),
                (
                    Some(Type::List(_)),
                    "find"
                    | "any"
                    | "all"
                    | "count"
                    | "sorted_by"
                    | "sorted_by_descending"
                    | "minimum_by"
                    | "maximum_by"
                    | "group_by",
                ) => {
                    if let Some(function) = argument_values.last() {
                        value
                            .effects
                            .extend(self.callable(function, CallSite { slots: Vec::new() }));
                    }
                    if matches!(method, "find" | "minimum_by" | "maximum_by") {
                        value.value = self.with_type(receiver.element(), call);
                    } else if method.starts_with("sorted_by") {
                        value.value = list_of(receiver.element());
                    } else if method == "group_by" {
                        value.value = self.unknown(call);
                    }
                }
                // Generators are read here, so what they do happens now.
                (Some(Type::List(_) | Type::Generator(_)), "zip") => {
                    value.effects.extend(receiver.deferred);
                    if let Some(other) = argument_values.first() {
                        value.effects.extend(other.deferred.clone());
                    }
                    value.value = self.unknown(call);
                }
                (Some(Type::List(element)), "contains" | "index_of") => {
                    // Items are compared with their `equals` method.
                    if self.is_pair(element) {
                        value.effects.extend(self.part_effects(element, "equals"));
                    } else if is_object(element)
                        && let Some(item) = argument_values.first()
                    {
                        let slots = vec![
                            Some(Slot {
                                value: receiver.element(),
                                expression: None,
                            }),
                            Some(Slot {
                                value: item.clone(),
                                expression: arguments.first().map(|argument| &argument.value),
                            }),
                        ];
                        let (effects, _) = self.method_effects(
                            &receiver.element(),
                            Some(element),
                            "equals",
                            CallSite { slots },
                            None,
                        );
                        value.effects.extend(effects);
                    }
                }
                (Some(Type::List(_)), "get" | "first" | "last" | "minimum" | "maximum") => {
                    value.value = self.with_type(receiver.element(), call);
                }
                (Some(Type::List(_)), "reversed" | "slice" | "take" | "skip" | "sorted") => {
                    value.value = list_of(receiver.element());
                }
                // What maps and sets hold is not followed: values taken out
                // of them may do anything their type allows.
                (Some(Type::Map(..) | Type::Set(_)), _) => {
                    value.value = self.unknown(call);
                }
                (
                    Some(Type::List(_)),
                    "to_map" | "to_set" | "with_index" | "present" | "all_or_failure",
                ) => {
                    value.value = self.unknown(call);
                }
                (Some(Type::List(_)), "append") => {
                    let item = argument_values
                        .first()
                        .cloned()
                        .unwrap_or_else(Abstract::any);
                    value.value = list_of(receiver.element().join(&item));
                }
                (Some(Type::List(_)), "append_all") => {
                    let other = argument_values
                        .first()
                        .map_or_else(Abstract::any, Abstract::element);
                    value.value = list_of(receiver.element().join(&other));
                }
                (
                    Some(
                        Type::Int
                        | Type::Float
                        | Type::Bool
                        | Type::String
                        | Type::List(_)
                        | Type::Generator(_),
                    ),
                    _,
                ) => {}
                (Some(Type::Class(_)), "with") => {
                    let mut copy = receiver.clone();
                    copy.origin = None;
                    for (argument, argument_value) in arguments.iter().zip(&argument_values) {
                        if let Some(name) = &argument.name {
                            match receiver.class.and_then(|class| {
                                self.checked
                                    .types
                                    .exposed_via(class, &name.name)
                                    .map(|index| {
                                        self.checked.types.classes[class].fields[index].0.clone()
                                    })
                            }) {
                                // Changed through an exposed field: what that
                                // field now holds is not followed.
                                Some(exposed) => {
                                    Arc::make_mut(&mut copy.fields).remove(&exposed);
                                }
                                None => {
                                    Arc::make_mut(&mut copy.fields)
                                        .insert(name.name.clone(), argument_value.clone());
                                }
                            }
                        }
                    }
                    if receiver.class.is_none() {
                        // Fields not changed stay tied to the original.
                        copy.fields = Arc::default();
                    }
                    value.value = copy.truncate(DEPTH);
                }
                _ => {
                    let is_field = object_type
                        .and_then(|ty| self.members(ty))
                        .is_some_and(|members| members.field(method).is_some());
                    if is_field {
                        // A field holding a function, called.
                        let held = self.with_type(receiver.field(method), callee);
                        let call_site = site(&["self".to_string()], 0);
                        value.effects.extend(self.callable(&held, call_site));
                        value.value = self.unknown(call);
                    } else {
                        let parameters = self.method_parameters(&receiver, object_type, method);
                        let mut call_site = site(&parameters, 1);
                        call_site.slots[0] = Some(Slot {
                            value: receiver.clone(),
                            expression: Some(object),
                        });
                        let (effects, returned) = self.method_effects(
                            &receiver,
                            object_type,
                            method,
                            call_site,
                            Some(call),
                        );
                        value.effects.extend(effects);
                        value.value = returned;
                    }
                }
            }
            return value;
        }

        // Calling a value: a function value, a bound method, an object with
        // a `call` method.
        let callee_value = self.expression(callee, true);
        value.effects.extend(callee_value.effects.iter().cloned());
        let parameters = self.method_parameters(&callee_value.value, self.type_of(callee), "call");
        let mut call_site = site(&parameters, 1.min(parameters.len()));
        if !call_site.slots.is_empty() {
            call_site.slots[0] = Some(Slot {
                value: callee_value.value.clone(),
                expression: Some(callee),
            });
        }
        value
            .effects
            .extend(self.callable(&callee_value.value, call_site));
        value.value = self.unknown(call);
        value
    }

    /// Parameter names of the method a call reaches, `self` first, when its
    /// class is known; otherwise `self` and the arguments in order.
    fn method_parameters(
        &self,
        receiver: &Abstract,
        receiver_type: Option<&Type>,
        method: &str,
    ) -> Vec<String> {
        if let Some(class) = receiver.class
            && let Some(function) = self.method(class, method)
        {
            return with_receiver(function);
        }
        // Classes that fit share the method's signature, and so its
        // parameter names; take them from the first one.
        let fitting = self.fitting_classes(method, receiver_type);
        if let Some(&class) = fitting.first()
            && let Some(function) = self.method(class, method)
        {
            return with_receiver(function);
        }
        vec!["self".to_string()]
    }

    /// Runs a copy of a function: its effects and returned value, in the
    /// caller's terms.
    fn run(
        &self,
        key: Key,
        call_site: &CallSite,
        result: Option<&Expression>,
    ) -> (Targets, Abstract) {
        let mut parameters = call_site.skeletons();
        parameters.resize(
            parameter_names(self.function(&key)).len(),
            Skeleton::default(),
        );
        let instance = Instance { key, parameters };
        if self.applying.borrow().contains(&instance) {
            let returned = result.map_or_else(Abstract::any, |result| self.unknown(result));
            return (Targets::new(), returned);
        }
        let summary = self.summary(instance.clone());
        self.applying.borrow_mut().push(instance);
        let effects = self.substitute(&summary.effects, call_site);
        let returned = match result {
            Some(result) if self.forget_returns => self.unknown(result),
            _ => self.substitute_value(&summary.returns, call_site),
        };
        self.applying.borrow_mut().pop();
        (effects, returned)
    }

    /// The effects of calling `method` on a receiver: exact when its class
    /// is known, left to the caller when it comes from a parameter, and
    /// otherwise every class's method of that name that fits its type.
    /// What a class's `compare` method acts on, when maps, sets and sorting
    /// order its values with it; nothing for other types.
    fn compare_effects(&self, ty: &Type) -> Targets {
        self.part_effects(ty, "compare")
    }

    /// What `method` (`compare` or `equals`) of the classes a type is made
    /// of acts on: a pair's parts and a list's items use theirs.
    fn part_effects(&self, ty: &Type, method: &str) -> Targets {
        let class = match ty {
            Type::List(item) | Type::Optional(item) => return self.part_effects(item, method),
            Type::Class(class) if self.checked.types.is_pair(*class) => {
                return self.checked.types.classes[*class]
                    .fields
                    .iter()
                    .flat_map(|(_, part)| self.part_effects(part, method))
                    .collect();
            }
            Type::Enum(id) => {
                return self.checked.types.enums[*id]
                    .variants
                    .iter()
                    .flat_map(|variant| self.part_effects(&Type::Class(*variant), method))
                    .collect();
            }
            Type::Class(class) => class,
            _ => return Targets::new(),
        };
        let receiver = Abstract {
            class: Some(*class),
            ..Abstract::default()
        };
        let slots = vec![
            Some(Slot {
                value: receiver.clone(),
                expression: None,
            }),
            Some(Slot {
                value: receiver.clone(),
                expression: None,
            }),
        ];
        self.method_effects(&receiver, Some(ty), method, CallSite { slots }, None)
            .0
    }

    fn method_effects(
        &self,
        receiver: &Abstract,
        receiver_type: Option<&Type>,
        method: &str,
        call_site: CallSite,
        result: Option<&Expression>,
    ) -> (Targets, Abstract) {
        let unknown_result = || result.map_or_else(Abstract::any, |result| self.unknown(result));
        let reached = self.reach(receiver.clone(), method);
        let (receiver, receiver_type, call_site) = if reached.class != receiver.class {
            let mut call_site = call_site;
            if let Some(Some(slot)) = call_site.slots.first_mut() {
                slot.value = reached.clone();
                slot.expression = None;
            }
            (&reached, None, call_site)
        } else {
            (receiver, receiver_type, call_site)
        };
        // A method of an enum: the function `Enum.method`, with the value as
        // its first argument.
        let enumeration = receiver
            .class
            .and_then(|class| {
                self.method(class, method)
                    .is_none()
                    .then(|| self.checked.types.classes.get(class)?.enumeration)
                    .flatten()
            })
            .or_else(|| match receiver_type {
                Some(Type::Enum(id)) if receiver.class.is_none() => Some(*id),
                _ => None,
            });
        if let Some(enumeration) = enumeration {
            let info = &self.checked.types.enums[enumeration];
            if info
                .methods
                .iter()
                .any(|signature| signature.name == method)
                && let Some(&index) = self
                    .function_names
                    .get(format!("{}.{method}", info.name).as_str())
            {
                return self.run(Key::Function(index), &call_site, result);
            }
        }
        if let Some(class) = receiver.class {
            let class = self.checked.types.template(class);
            if self.method(class, method).is_none() {
                // A built-in class such as `FileError`.
                return (Targets::new(), unknown_result());
            }
            return self.run_method(class, method, &call_site, result);
        }
        // A value whose type is a class is of that very class (classes
        // have no subclasses), even when it comes from a parameter.
        if let Some(Type::Class(class)) = receiver_type {
            let class = self.checked.types.template(*class);
            if self.method(class, method).is_some() {
                return self.run_method(class, method, &call_site, result);
            }
        }
        if let Some(origin) = &receiver.origin {
            return (
                Targets::from([Target::Argument(origin.with_method(method))]),
                unknown_result(),
            );
        }
        let mut effects = Targets::new();
        let mut returned: Option<Abstract> = None;
        for class in self.fitting_classes(method, receiver_type) {
            let mut call_site = CallSite {
                slots: call_site
                    .slots
                    .iter()
                    .map(|slot| {
                        slot.as_ref().map(|slot| Slot {
                            value: slot.value.clone(),
                            expression: slot.expression,
                        })
                    })
                    .collect(),
            };
            if let Some(Some(receiver_slot)) = call_site.slots.first_mut() {
                receiver_slot.value.class = Some(class);
            }
            let (class_effects, class_returned) =
                self.run_method(class, method, &call_site, result);
            effects.extend(class_effects);
            returned = Some(match returned {
                Some(previous) => previous.join(&class_returned),
                None => class_returned,
            });
        }
        // Enums whose variants fit and that have the method themselves.
        for info in &self.checked.types.enums {
            let fits = info.variants.iter().any(|&variant| {
                receiver_type.is_none_or(|ty| self.checked.types.fits(&Type::Class(variant), ty))
            });
            if !fits
                || !info
                    .methods
                    .iter()
                    .any(|signature| signature.name == method)
            {
                continue;
            }
            let Some(&index) = self
                .function_names
                .get(format!("{}.{method}", info.name).as_str())
            else {
                continue;
            };
            let (enum_effects, enum_returned) = self.run(Key::Function(index), &call_site, result);
            effects.extend(enum_effects);
            returned = Some(match returned {
                Some(previous) => previous.join(&enum_returned),
                None => enum_returned,
            });
        }
        (effects, returned.unwrap_or_else(unknown_result))
    }

    /// Runs a method called on a value; the call site's first slot is the
    /// value. A class function that does not use `self` is not given it.
    fn run_method(
        &self,
        class: ClassId,
        method: &str,
        call_site: &CallSite,
        result: Option<&Expression>,
    ) -> (Targets, Abstract) {
        let key = Key::Method(class, method.to_string());
        if self.method(class, method).is_some_and(has_self) {
            return self.run(key, call_site, result);
        }
        let without_receiver = CallSite {
            slots: call_site
                .slots
                .iter()
                .skip(1)
                .map(|slot| {
                    slot.as_ref().map(|slot| Slot {
                        value: slot.value.clone(),
                        expression: slot.expression,
                    })
                })
                .collect(),
        };
        self.run(key, &without_receiver, result)
    }

    /// Whether values of a program class may fit `ty`: for a generic class,
    /// whether it or any of its filled-in classes (`Box<Int>`) does.
    fn class_may_fit(&self, class: ClassId, ty: &Type) -> bool {
        let types = &self.checked.types;
        types.fits(&Type::Class(class), ty)
            || self.instances.get(class).is_some_and(|instances| {
                instances
                    .iter()
                    .any(|&other| types.fits(&Type::Class(other), ty))
            })
    }

    /// Program classes with an instance method `method` that fit the type,
    /// or that a fitting class reaches through its exposed fields.
    fn fitting_classes(&self, method: &str, receiver_type: Option<&Type>) -> Vec<ClassId> {
        let key = (
            method.to_string(),
            receiver_type.map_or_else(String::new, |ty| format!("{ty:?}")),
        );
        if let Some(found) = self.fitting.borrow().get(&key) {
            return found.clone();
        }
        let found = self.search_fitting_classes(method, receiver_type);
        self.fitting.borrow_mut().insert(key, found.clone());
        found
    }

    fn search_fitting_classes(&self, method: &str, receiver_type: Option<&Type>) -> Vec<ClassId> {
        let mut found = Vec::new();
        for class in 0..self.classes.len() {
            // Few classes have the method, and whether one fits the type
            // compares all of its members: asked last (it was an eighth of
            // building a page again after an edit).
            let own = match crate::defaults::method_helper_owner(method) {
                // Nothing says what the value is: of the helper's class.
                Some(owner) if receiver_type.is_none() => {
                    self.class_names.get(owner) == Some(&class)
                }
                _ => self.method(class, method).is_some(),
            };
            if !own && self.checked.types.exposed_via(class, method).is_none() {
                continue;
            }
            if receiver_type.is_some_and(|ty| !self.class_may_fit(class, ty)) {
                continue;
            }
            if own {
                if !found.contains(&class) {
                    found.push(class);
                }
                continue;
            }
            for provider in self.providers(class, method) {
                if !found.contains(&provider) {
                    found.push(provider);
                }
            }
        }
        found.sort_unstable();
        found
    }

    /// The classes whose own method `method` a value of `class` runs through
    /// its exposed fields.
    fn providers(&self, class: ClassId, method: &str) -> Vec<ClassId> {
        let Some(index) = self.checked.types.exposed_via(class, method) else {
            return Vec::new();
        };
        match &self.checked.types.classes[class].fields[index].1 {
            Type::Class(next) if self.method(*next, method).is_some() => {
                vec![self.checked.types.template(*next)]
            }
            Type::Class(next) => self.providers(*next, method),
            shape => self.fitting_classes(method, Some(shape)),
        }
    }

    /// Follows exposed fields from a value of a known class to the object
    /// that has `name` itself, as `account.greeting()` acts on
    /// `account.owner`.
    fn reach(&self, mut value: Abstract, name: &str) -> Abstract {
        let mut hops = 0;
        while let Some(class) = value.class
            && class < self.checked.types.classes.len()
            && let Some(index) = self.checked.types.exposed_via(class, name)
            && hops < DEPTH
        {
            let field = self.checked.types.classes[class].fields[index].0.clone();
            let mut inner = value.field(&field);
            if inner.class.is_none()
                && let Type::Class(next) = self.checked.types.classes[class].fields[index].1
            {
                inner.class = Some(self.checked.types.template(next));
            }
            value = inner;
            hops += 1;
        }
        value
    }

    /// What calling or consuming a value does. `call_site` holds the value
    /// itself in its first slot when the call's arguments are known.
    fn callable(&self, value: &Abstract, mut call_site: CallSite) -> Targets {
        if call_site.slots.is_empty() {
            call_site.slots.push(Some(Slot {
                value: value.clone(),
                expression: None,
            }));
        }
        let mut targets = value.deferred.clone();
        if value.class.is_some() {
            let (effects, _) = self.method_effects(value, None, "call", call_site, None);
            targets.extend(effects);
        } else if value.deferred.is_empty() && value.origin.is_some() {
            let origin = value.origin.clone().expect("checked");
            targets.insert(Target::Argument(origin));
        }
        targets
    }

    /// Methods the language calls without them being written: `to_string`
    /// in `print` and interpolation, `equals` for `==`, `to_bool` in
    /// conditions. Only objects have user-written ones.
    fn implicit_method(
        &self,
        receiver: &Expression,
        receiver_value: &Abstract,
        method: &str,
        arguments: &[(Abstract, &Expression)],
    ) -> Targets {
        let ty = self.type_of(receiver);
        if method == "to_string"
            && let Some(ty) = ty
            && !is_object(ty)
        {
            // A list, map, set or pair shows each item with its own
            // `to_string`, which may have effects (item 38).
            return self.items_text_effects(receiver_value, ty);
        }
        if method == "equals"
            && let Some(ty) = ty
            && self.is_pair(ty)
        {
            return self.part_effects(ty, method);
        }
        if ty.is_some_and(|ty| !is_object(ty)) {
            return Targets::new();
        }
        let mut slots = vec![Some(Slot {
            value: receiver_value.clone(),
            expression: Some(receiver),
        })];
        for (value, expression) in arguments {
            slots.push(Some(Slot {
                value: value.clone(),
                expression: Some(*expression),
            }));
        }
        self.method_effects(receiver_value, ty, method, CallSite { slots }, None)
            .0
    }

    fn is_pair(&self, ty: &Type) -> bool {
        match ty {
            Type::Class(class) => self.checked.types.is_pair(*class),
            Type::Optional(inner) => self.is_pair(inner),
            _ => false,
        }
    }

    /// The effects of showing the items of a list, map or set as text.
    fn items_text_effects(&self, value: &Abstract, ty: &Type) -> Targets {
        let mut targets = Targets::new();
        let item = |element: &Abstract, item_type: &Type, targets: &mut Targets| {
            if is_object(item_type) {
                let slots = vec![Some(Slot {
                    value: element.clone(),
                    expression: None,
                })];
                let (effects, _) = self.method_effects(
                    element,
                    Some(item_type),
                    "to_string",
                    CallSite { slots },
                    None,
                );
                targets.extend(effects);
            } else {
                targets.extend(self.items_text_effects(element, item_type));
            }
        };
        match ty {
            Type::List(element) => item(&value.element(), element, &mut targets),
            Type::Set(element) => item(&Abstract::any(), element, &mut targets),
            Type::Map(key, element) => {
                item(&Abstract::any(), key, &mut targets);
                item(&Abstract::any(), element, &mut targets);
            }
            _ => {}
        }
        targets
    }

    /// Replaces the callee's parameters in its targets by the arguments.
    fn substitute(&self, targets: &Targets, call_site: &CallSite) -> Targets {
        let mut result = Targets::new();
        for target in targets {
            match target {
                Target::Argument(access) => result.extend(self.resolve(access, call_site)),
                Target::File(FilePath::Parameter(index), file_use) => {
                    let path = match call_site.slots.get(*index) {
                        Some(Some(Slot {
                            expression: Some(expression),
                            ..
                        })) => self.path_of(expression),
                        _ => FilePath::Computed,
                    };
                    result.insert(Target::File(path, *file_use));
                }
                Target::Web(FilePath::Parameter(index), web_use) => {
                    let url = match call_site.slots.get(*index) {
                        Some(Some(Slot {
                            expression: Some(expression),
                            ..
                        })) => self.url_of(expression),
                        _ => FilePath::Computed,
                    };
                    result.insert(Target::Web(url, *web_use));
                }
                other => {
                    result.insert(other.clone());
                }
            }
        }
        result
    }

    /// What `parameter.path` (or a method called on it) does, given the
    /// arguments of a call.
    fn resolve(&self, access: &Access, call_site: &CallSite) -> Targets {
        let Some(Some(slot)) = call_site.slots.get(access.parameter) else {
            return Targets::from([Target::Any]);
        };
        let mut value = slot.value.clone();
        for step in &access.path {
            value = if step == ELEMENT {
                value.element()
            } else {
                self.reach(value, step).field(step)
            };
        }
        match &access.method {
            None => {
                let call_site = CallSite {
                    slots: vec![Some(Slot {
                        value: value.clone(),
                        expression: None,
                    })],
                };
                self.callable(&value, call_site)
            }
            Some(method) => {
                let call_site = CallSite {
                    slots: vec![Some(Slot {
                        value: value.clone(),
                        expression: None,
                    })],
                };
                self.method_effects(&value, None, method, call_site, None).0
            }
        }
    }

    /// A value returned by a callee, in the caller's terms.
    fn substitute_value(&self, value: &Abstract, call_site: &CallSite) -> Abstract {
        if let Some(origin) = &value.origin
            && origin.method.is_none()
            && let Some(Some(slot)) = call_site.slots.get(origin.parameter)
        {
            // The callee returns (part of) an argument.
            let mut found = slot.value.clone();
            for step in &origin.path {
                found = if step == ELEMENT {
                    found.element()
                } else {
                    self.reach(found, step).field(step)
                };
            }
            return found;
        }
        Abstract {
            class: value.class,
            deferred: self.substitute(&value.deferred, call_site),
            fields: value
                .fields
                .iter()
                .map(|(name, field)| (name.clone(), self.substitute_value(field, call_site)))
                .collect::<BTreeMap<_, _>>()
                .into(),
            element: value
                .element
                .as_ref()
                .map(|element| Arc::new(self.substitute_value(element, call_site))),
            origin: None,
        }
    }

    /// How a path argument is known at compile time.
    fn path_of(&self, expression: &Expression) -> FilePath {
        if let Some(text) = string_literal(expression) {
            return FilePath::Literal(normalize_path(&text));
        }
        if let ExpressionKind::Name(name) = &expression.kind
            && let Some(local) = self.lookup(name)
        {
            if let Some(index) = local.parameter {
                return FilePath::Parameter(index);
            }
            if let Some(text) = &local.literal {
                return FilePath::Literal(normalize_path(text));
            }
            return FilePath::Local(name.clone());
        }
        FilePath::Computed
    }

    /// How the URL an expression gives is known: like a path, but its text
    /// is compared as written.
    fn url_of(&self, expression: &Expression) -> FilePath {
        if let Some(text) = string_literal(expression) {
            return FilePath::Literal(text);
        }
        if let ExpressionKind::Name(name) = &expression.kind
            && let Some(local) = self.lookup(name)
        {
            if let Some(index) = local.parameter {
                return FilePath::Parameter(index);
            }
            if let Some(text) = &local.literal {
                return FilePath::Literal(text.clone());
            }
            return FilePath::Local(name.clone());
        }
        FilePath::Computed
    }

    /// The text a binding holds when it is a string literal, or a name for one.
    fn literal(&self, expression: &Expression) -> Option<String> {
        if let Some(text) = string_literal(expression) {
            return Some(text);
        }
        if let ExpressionKind::Name(name) = &expression.kind {
            return self.lookup(name).and_then(|local| local.literal.clone());
        }
        None
    }
}

/// What a parameter holds in a copy that knows its classes.
fn from_skeleton(skeleton: &Skeleton, origin: Access) -> Abstract {
    Abstract {
        class: skeleton.class,
        deferred: Targets::new(),
        fields: skeleton
            .fields
            .iter()
            .map(|(name, field)| (name.clone(), from_skeleton(field, origin.child(name))))
            .collect::<BTreeMap<_, _>>()
            .into(),
        element: None,
        origin: Some(origin),
    }
}

/// For each parameter, the index of its argument: positional ones first,
/// then named ones.
fn line_up(parameters: &[String], arguments: &[Argument]) -> Vec<Option<usize>> {
    let mut slots = vec![None; parameters.len()];
    for (position, argument) in arguments.iter().enumerate() {
        let slot = match &argument.name {
            None => Some(position),
            Some(name) => parameters
                .iter()
                .position(|parameter| *parameter == name.name),
        };
        if let Some(slot) = slot
            && slot < slots.len()
        {
            slots[slot] = Some(position);
        }
    }
    slots
}

/// Parameter names of a method called on a value, the value first: a class
/// function that does not use `self` still has the value in the call (it is
/// dropped when the function runs, see `run_method`).
fn with_receiver(function: &Function) -> Vec<String> {
    let mut names = parameter_names(function);
    if !has_self(function) {
        names.insert(0, "self".to_string());
    }
    names
}

fn has_self(function: &Function) -> bool {
    function
        .parameters
        .iter()
        .any(|parameter| matches!(parameter, Parameter::SelfParameter(_)))
}

/// Parameter names, with `self` first for methods that take it.
fn parameter_names(function: &Function) -> Vec<String> {
    function
        .parameters
        .iter()
        .map(|parameter| match parameter {
            Parameter::Named { name, .. } => name.name.clone(),
            Parameter::SelfParameter(_) => "self".to_string(),
        })
        .collect()
}

fn string_literal(expression: &Expression) -> Option<String> {
    let ExpressionKind::String(parts) = &expression.kind else {
        return None;
    };
    let mut text = String::new();
    for part in parts {
        match part {
            StringPart::Text(part) => text.push_str(part),
            StringPart::Interpolation(_) => return None,
        }
    }
    Some(text)
}

/// Types whose values can run code later: functions and generators.
fn carries_effects(ty: &Type) -> bool {
    match ty {
        Type::Generator(_) | Type::Function(_) | Type::Error => true,
        Type::Shape(shape) => shape.methods.iter().any(|method| method.name == "call"),
        Type::Optional(inner) | Type::Fallible(inner, _) => carries_effects(inner),
        _ => false,
    }
}

/// Values that can have methods written in Destrier.
/// A list whose items are like `element`.
fn list_of(element: Abstract) -> Abstract {
    Abstract {
        element: Some(Arc::new(element)),
        ..Abstract::default()
    }
}

fn is_object(ty: &Type) -> bool {
    match ty {
        Type::Class(_) | Type::Shape(_) | Type::Error => true,
        Type::Optional(inner) | Type::Fallible(inner, _) => is_object(inner),
        _ => false,
    }
}

/// Targets of a function used as a value, where its arguments are not known.
fn generalize(targets: &Targets) -> Targets {
    targets
        .iter()
        .map(|target| match target {
            Target::Argument(_) => Target::Any,
            Target::File(FilePath::Parameter(_) | FilePath::Local(_), file_use) => {
                Target::File(FilePath::Computed, *file_use)
            }
            Target::Web(FilePath::Parameter(_) | FilePath::Local(_), web_use) => {
                Target::Web(FilePath::Computed, *web_use)
            }
            other => other.clone(),
        })
        .collect()
}

/// Targets seen from outside the function: its bindings mean nothing there.
fn forget_locals(targets: &Targets) -> Targets {
    targets
        .iter()
        .map(|target| match target {
            Target::File(FilePath::Local(_), file_use) => {
                Target::File(FilePath::Computed, *file_use)
            }
            Target::Web(FilePath::Local(_), web_use) => Target::Web(FilePath::Computed, *web_use),
            other => other.clone(),
        })
        .collect()
}

/// What far parts of the parameters do is not followed: it may be anything.
fn forget_far(targets: &Targets) -> Targets {
    targets
        .iter()
        .map(|target| match target {
            Target::Argument(access) if access.is_far() => Target::Any,
            other => other.clone(),
        })
        .collect()
}

/// `()`, `Unit` or `Unit ! E`: a type whose function throws its last value
/// away.
fn is_unit_type(ty: &TypeExpression) -> bool {
    match &ty.kind {
        TypeKind::Unit => true,
        TypeKind::Named { name, arguments } => name.name == "Unit" && arguments.is_empty(),
        TypeKind::Fallible { success, .. } => is_unit_type(success),
        _ => false,
    }
}

/// A value seen from outside a block: the bindings made inside it are gone.
fn forget_scope(value: Value, scope: &HashMap<String, Local>) -> Value {
    // Most blocks act on no file or address named by a binding.
    let named = |target: &Target| {
        matches!(
            target,
            Target::File(FilePath::Local(_), _) | Target::Web(FilePath::Local(_), _)
        )
    };
    if scope.is_empty() || !(value.effects.iter().any(named) || value.value.holds(&named)) {
        return value;
    }
    let forget = |targets: &Targets| -> Targets {
        targets
            .iter()
            .map(|target| match target {
                Target::File(FilePath::Local(name), file_use) if scope.contains_key(name) => {
                    Target::File(FilePath::Computed, *file_use)
                }
                Target::Web(FilePath::Local(name), web_use) if scope.contains_key(name) => {
                    Target::Web(FilePath::Computed, *web_use)
                }
                other => other.clone(),
            })
            .collect()
    };
    Value {
        effects: forget(&value.effects),
        value: value.value.map_targets(&forget),
    }
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
        Statement::Function(function) => function.span,
    }
}

// ----- Names read by a statement -------------------------------------------

fn statement_names(statement: &Statement, names: &mut BTreeSet<String>) {
    match statement {
        Statement::Binding { value, .. } => expression_names(value, names),
        Statement::Expression(expression) => expression_names(expression, names),
        Statement::Function(function) => block_names(&function.body, names),
    }
}

fn block_names(block: &Block, names: &mut BTreeSet<String>) {
    for statement in &block.statements {
        statement_names(statement, names);
    }
}

/// Every name an expression reads, including inside nested blocks. Names
/// cannot be rebound while in scope, so a name read inside a nested block
/// that matches a binding of the enclosing block is that binding.
fn expression_names(expression: &Expression, names: &mut BTreeSet<String>) {
    match &expression.kind {
        ExpressionKind::TypeApplied { .. } => {}
        ExpressionKind::Name(name) => {
            names.insert(name.clone());
        }
        ExpressionKind::Partial { captured, .. } => {
            for value in captured {
                expression_names(value, names);
            }
        }
        ExpressionKind::Foreign(call) => {
            for value in &call.arguments {
                expression_names(value, names);
            }
        }
        ExpressionKind::String(parts) => {
            for part in parts {
                if let StringPart::Interpolation(inner) = part {
                    expression_names(inner, names);
                }
            }
        }
        ExpressionKind::List(items) => {
            for item in items {
                expression_names(item, names);
            }
        }
        ExpressionKind::Unary { operand, .. } => expression_names(operand, names),
        ExpressionKind::Binary { left, right, .. } => {
            expression_names(left, names);
            expression_names(right, names);
        }
        ExpressionKind::Call { callee, arguments } => {
            expression_names(callee, names);
            for argument in arguments {
                expression_names(&argument.value, names);
            }
        }
        ExpressionKind::Field { object, .. } => expression_names(object, names),
        ExpressionKind::Index { object, index } => {
            expression_names(object, names);
            expression_names(index, names);
        }
        ExpressionKind::PassUp(inner, _)
        | ExpressionKind::Fail(inner)
        | ExpressionKind::Spread(inner) => expression_names(inner, names),
        ExpressionKind::Presence {
            subject,
            then_block,
            else_block,
            ..
        } => {
            expression_names(subject, names);
            block_names(then_block, names);
            if let Some(block) = else_block {
                block_names(block, names);
            }
        }
        ExpressionKind::Choose {
            subject,
            when_present,
            when_absent,
            ..
        } => {
            expression_names(subject, names);
            expression_names(when_present, names);
            expression_names(when_absent, names);
        }
        ExpressionKind::Is { value, .. } => expression_names(value, names),
        ExpressionKind::If {
            condition,
            then_block,
            else_branch,
        } => {
            expression_names(condition, names);
            block_names(then_block, names);
            if let Some(branch) = else_branch {
                expression_names(branch, names);
            }
        }
        ExpressionKind::Match { subject, arms } => {
            expression_names(subject, names);
            for arm in arms {
                if let Some(guard) = &arm.guard {
                    expression_names(guard, names);
                }
                expression_names(&arm.body, names);
            }
        }
        ExpressionKind::For { iterable, body, .. } => {
            expression_names(iterable, names);
            block_names(body, names);
        }
        ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => block_names(block, names),
        ExpressionKind::With { bindings, body } => {
            for binding in bindings {
                expression_names(&binding.value, names);
            }
            block_names(body, names);
        }
        ExpressionKind::Return(value) => {
            if let Some(value) = value {
                expression_names(value, names);
            }
        }
        ExpressionKind::Integer(_)
        | ExpressionKind::BigInteger(_)
        | ExpressionKind::Float(_)
        | ExpressionKind::Bool(_)
        | ExpressionKind::None
        | ExpressionKind::Unit
        | ExpressionKind::SelfValue => {}
    }
}

// ----- Printing --------------------------------------------------------------

/// The graph as text, printed by `dst graph`.
pub fn print(graph: &ProgramGraph, source: &SourceMap) -> String {
    let mut out = String::new();
    // Functions of library modules are left out: they are not the
    // program's own code.
    let shown = graph.functions.iter().filter(|function| {
        function.name == "top level" || !source.file(function.body.span.start).name.starts_with('<')
    });
    for (index, function) in shown.enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let printer = Printer {
            source,
            parameters: &function.parameters,
        };
        if function.name == "top level" {
            out.push_str("top level\n");
        } else {
            let _ = writeln!(out, "fun {}", function.name);
        }
        let _ = writeln!(out, "  effects: {}", printer.targets(&function.effects));
        printer.block(&function.body, 2, &mut out);
    }
    out
}

struct Printer<'p> {
    source: &'p SourceMap,
    parameters: &'p [String],
}

impl Printer<'_> {
    fn block(&self, block: &BlockGraph, indent: usize, out: &mut String) {
        let pad = " ".repeat(indent);
        for node in &block.nodes {
            let line = self.line(node.span);
            let number = line.to_string();
            let _ = writeln!(out, "{pad}{number}: {}", self.text(node.span));
            let detail = " ".repeat(indent + number.len() + 2);
            if !node.effects.is_empty() {
                let _ = writeln!(out, "{detail}effects: {}", self.targets(&node.effects));
            }
            if !node.deferred.is_empty() {
                let _ = writeln!(
                    out,
                    "{detail}when called or consumed: {}",
                    self.targets(&node.deferred)
                );
            }
            if !node.after.is_empty() {
                let edges: Vec<String> = node
                    .after
                    .iter()
                    .map(|edge| {
                        let reasons: Vec<String> = edge
                            .reasons
                            .iter()
                            .map(|reason| self.reason(reason))
                            .collect();
                        format!(
                            "{} ({})",
                            self.line(block.nodes[edge.node].span),
                            reasons.join(", ")
                        )
                    })
                    .collect();
                let _ = writeln!(out, "{detail}after: {}", edges.join(", "));
            }
            if node.may_exit {
                let _ = writeln!(out, "{detail}may leave early");
            }
            // A nested block of pure statements that wait for nothing adds
            // nothing to read.
            for (label, child) in node
                .children
                .iter()
                .filter(|(_, child)| !child.is_trivial())
            {
                let _ = writeln!(out, "{detail}{}:", self.label(*label));
                self.block(child, detail.len() + 2, out);
            }
        }
    }

    fn line(&self, span: Span) -> usize {
        let span = crate::items::source_of(span);
        self.source.file(span.start).line_column(span.start).0
    }

    /// What the file holds at `span`, or at the code it stands for when the
    /// compiler wrote it. Nothing when it is not in any file.
    fn written(&self, span: Span) -> &str {
        let span = crate::items::source_of(span);
        self.source.file(span.start).get(span).unwrap_or("…")
    }

    /// The statement's first line, with ` …` when it goes on.
    fn text(&self, span: Span) -> String {
        let text = self.written(span);
        match text.split_once('\n') {
            Some((first, _)) => format!("{} …", without_comment(first).trim_end()),
            None => text.to_string(),
        }
    }

    fn label(&self, label: Label) -> String {
        match label {
            Label::Then => "then".to_string(),
            Label::ElseIfThen => "else if".to_string(),
            Label::Else => "else".to_string(),
            Label::WhenPresent => "when present".to_string(),
            Label::Otherwise => "otherwise".to_string(),
            Label::Arm(span) => format!("arm {}", self.written(span)),
            Label::Body => "body".to_string(),
            Label::LazyBody => "body, run when consumed".to_string(),
            Label::Block => "block".to_string(),
            Label::Atomic => "atomic".to_string(),
        }
    }

    fn reason(&self, reason: &Reason) -> String {
        match reason {
            Reason::Data(name) => name.clone(),
            Reason::Target(target) => self.target(target),
            Reason::MaybeTarget(target) => format!("maybe {}", self.target(target)),
            Reason::Guard => "guard".to_string(),
        }
    }

    fn targets(&self, targets: &Targets) -> String {
        if targets.is_empty() {
            return "none".to_string();
        }
        targets
            .iter()
            .map(|target| self.target(target))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn target(&self, target: &Target) -> String {
        match target {
            Target::Console => "console".to_string(),
            Target::Clock => "clock".to_string(),
            Target::Pause => "pause".to_string(),
            Target::File(path, file_use) => {
                let file = match path {
                    FilePath::Literal(path) => match path
                        .strip_prefix("<foreign ")
                        .and_then(|rest| rest.strip_suffix('>'))
                    {
                        Some(library) => format!("C library {library:?}"),
                        None => format!("file {path:?}"),
                    },
                    FilePath::Parameter(index) => format!("file <{}>", self.parameter(*index)),
                    FilePath::Local(name) => format!("file <{name}>"),
                    FilePath::Computed => "file <computed>".to_string(),
                };
                match file_use {
                    FileUse::Read => format!("{file} (read)"),
                    FileUse::Write => file,
                }
            }
            Target::Web(url, web_use) => {
                let web = match url {
                    FilePath::Literal(url) => {
                        match (url.strip_prefix("#store "), url.strip_prefix("#redis ")) {
                            (Some(store), _) => format!("store {store}"),
                            (_, Some(key)) => format!("redis {key}"),
                            _ => format!("url {url:?}"),
                        }
                    }
                    FilePath::Parameter(index) => format!("url <{}>", self.parameter(*index)),
                    FilePath::Local(name) => format!("url <{name}>"),
                    FilePath::Computed => "url <computed>".to_string(),
                };
                match web_use {
                    FileUse::Read => format!("{web} (read)"),
                    FileUse::Write => web,
                }
            }
            Target::Table(database, table, table_use) => match table_use {
                FileUse::Read => format!("table {database}.{table} (read)"),
                FileUse::Write => format!("table {database}.{table}"),
            },
            Target::Argument(access) => {
                let mut name = self.parameter(access.parameter).to_string();
                for step in &access.path {
                    if step == ELEMENT {
                        name.push_str(ELEMENT);
                    } else {
                        name.push('.');
                        name.push_str(step);
                    }
                }
                match &access.method {
                    Some(method) => format!("effects of <{name}>.{method}"),
                    None => format!("effects of <{name}>"),
                }
            }
            Target::Any => "any target".to_string(),
        }
    }

    fn parameter(&self, index: usize) -> &str {
        self.parameters.get(index).map_or("?", String::as_str)
    }
}

/// A line without its `//` comment, if any.
fn without_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    let mut previous_slash = false;
    for (index, character) in line.char_indices() {
        if in_string {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '/' if previous_slash => return &line[..index - 1],
            _ => {}
        }
        previous_slash = character == '/';
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_comments() {
        assert_eq!(without_comment("for x in y {  // loop"), "for x in y {  ");
        assert_eq!(
            without_comment("print(\"a // b\") {"),
            "print(\"a // b\") {"
        );
        assert_eq!(without_comment("x = 1 / 2"), "x = 1 / 2");
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize_path("a.txt"), "a.txt");
        assert_eq!(normalize_path("./a.txt"), "a.txt");
        assert_eq!(normalize_path("out/../a.txt"), "a.txt");
        assert_eq!(normalize_path("out//logs/./x.log"), "out/logs/x.log");
        assert_eq!(normalize_path("../a.txt"), "../a.txt");
        assert_eq!(normalize_path("/tmp/../a"), "/a");
        assert_eq!(normalize_path("/.."), "/");
        assert_eq!(normalize_path("."), ".");
        assert_eq!(normalize_path("a/.."), ".");
    }

    #[test]
    fn a_branch_keeps_a_later_pause_waiting_while_it_acts() {
        let state = Target::Web(FilePath::Literal("#state".to_string()), FileUse::Write);
        let file = Target::File(FilePath::Literal("a.txt".to_string()), FileUse::Write);
        let acting: Targets = [state.clone()].into_iter().collect();
        let nothing = Targets::new();
        for target in [Target::Pause, Target::Clock] {
            let reasons = [Reason::Target(target.clone())];
            // The branch still runs its effect: the pause or clock read waits.
            assert!(!released_by_branch(&acting, &reasons), "{target:?}");
            // The branch chosen does nothing: nothing is left to wait for.
            assert!(released_by_branch(&nothing, &reasons), "{target:?}");
            let maybe = [Reason::MaybeTarget(target.clone())];
            assert!(!released_by_branch(&acting, &maybe), "{target:?}");
        }
        // A file the branch does not touch no longer needs it.
        assert!(released_by_branch(&acting, &[Reason::Target(file.clone())]));
        let writing: Targets = [file.clone()].into_iter().collect();
        assert!(!released_by_branch(&writing, &[Reason::Target(file)]));
    }

    #[test]
    fn compares_targets() {
        let file = |path: &str| Target::File(FilePath::Literal(path.to_string()), FileUse::Write);
        assert_eq!(overlap(&Target::Console, &Target::Console), Overlap::Same);
        assert_eq!(overlap(&Target::Console, &file("a")), Overlap::Different);
        assert_eq!(overlap(&file("a"), &file("a")), Overlap::Same);
        assert_eq!(overlap(&file("a"), &file("b")), Overlap::Different);
        assert_eq!(overlap(&file("a"), &file("/home/a")), Overlap::Maybe);
        assert_eq!(overlap(&file("/a"), &file("/b")), Overlap::Different);
        let parameter = Target::File(FilePath::Parameter(0), FileUse::Write);
        assert_eq!(overlap(&parameter, &parameter), Overlap::Same);
        assert_eq!(overlap(&parameter, &file("a")), Overlap::Maybe);
        assert_eq!(
            overlap(
                &parameter,
                &Target::File(FilePath::Parameter(1), FileUse::Write)
            ),
            Overlap::Maybe
        );
        assert_eq!(overlap(&Target::Any, &Target::Console), Overlap::Maybe);
        let argument = Target::Argument(Access {
            parameter: 0,
            path: Vec::new(),
            method: None,
        });
        assert_eq!(overlap(&argument, &file("a")), Overlap::Maybe);
        let computed = Target::File(FilePath::Computed, FileUse::Write);
        assert_eq!(overlap(&computed, &computed), Overlap::Maybe);
        let read = |path: &str| Target::File(FilePath::Literal(path.to_string()), FileUse::Read);
        assert_eq!(conflict(&read("a"), &read("a")), Overlap::Different);
        assert_eq!(conflict(&read("a"), &file("a")), Overlap::Same);
        assert_eq!(conflict(&file("a"), &read("a")), Overlap::Same);
        assert!(ends_search(&read("a"), &file("a")));
        assert!(!ends_search(&file("a"), &read("a")));
    }
}
