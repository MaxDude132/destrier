//! Code generation: from a checked program to LLVM IR.
//!
//! Statements compile in source order (build step 3), except in blocks where
//! the dependency graph (`crate::graph`) says that real work can overlap:
//! there each statement becomes a task for the runtime's thread pool, started
//! once the statements it waits for are done (build step 5, `parallel.rs`).
//!
//! How values are represented (the runtime in `runtime/runtime.c` shares the
//! heap layouts):
//!
//! | Type | LLVM value |
//! | --- | --- |
//! | `Int`, `Float`, `Bool` | `i64`, `double`, `i1` |
//! | `Unit` | `{}` |
//! | `String`, `List`, `Generator`, classes, functions | pointer to a counted heap object |
//! | `T?` | `{ i1 present, T }` |
//! | `T ! E` | `{ i1 failed, T, E }` |
//!
//! The part of an optional or a failure that is not in use is always zero,
//! so counting can retain and release every pointer in it without looking at
//! the tag (the runtime ignores null).
//!
//! Ownership: every expression produces an owned value. Functions take their
//! arguments owned, except borrowed parameters (borrow.rs), and return an
//! owned value. Bindings own their value and release it when their scope
//! ends; narrowed names and borrowed parameters borrow.
//!
//! Each function is compiled once per combination of concrete argument
//! types ([`types::CType`]), so field access and method calls are direct.

mod accumulate;
mod borrow;
mod built_ins;
mod calls;
mod dynamic;
mod fold;
mod foreign;
pub(crate) mod inline;
mod integers;
mod json_plan;
mod library;
mod lower;
mod parallel;
mod patterns;
mod pipeline;
mod probes;
mod recursion;
mod reuse;
pub(crate) mod split;
pub mod types;
mod unmade;
mod work_plan;

use crate::checker::Checked;
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::{ClassId, Signature, Type, TypeParameter};
use inkwell::AddressSpace;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::{Builder, BuilderError};
use inkwell::context::Context;
use inkwell::module::{Linkage, Module};
use inkwell::types::{
    BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType as LlvmFunctionType, StructType,
};
use inkwell::values::{
    BasicValueEnum, FunctionValue, GlobalValue, IntValue, PointerValue, StructValue,
};
use std::rc::Rc;
use types::{CType, FunctionType, InstanceId};

/// LLVM's `fastcc`, used for every Destrier function so that tail calls can be
/// guaranteed.
const FAST_CALL: u32 = 8;

/// A reason the program cannot be compiled yet, pointing at the source.
#[derive(Debug)]
pub struct CodegenError {
    pub message: String,
    pub span: Span,
    pub help: Option<String>,
}

impl CodegenError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        CodegenError {
            message: message.into(),
            span,
            help: None,
        }
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }
}

impl From<BuilderError> for CodegenError {
    fn from(error: BuilderError) -> Self {
        CodegenError::new(
            format!("internal error while building LLVM IR: {error}"),
            Span::default(),
        )
    }
}

pub type Result<T> = std::result::Result<T, CodegenError>;

/// A value and its concrete type. Values handed around during lowering are
/// owned unless said otherwise.
#[derive(Clone, Debug)]
pub struct Value<'ctx> {
    pub value: BasicValueEnum<'ctx>,
    pub ty: CType,
}

/// Compiles a checked program to an LLVM module.
pub fn generate<'ctx>(
    context: &'ctx Context,
    program: &Program,
    checked: &Checked,
) -> Result<Module<'ctx>> {
    generate_with_lines(context, program, checked, None)
}

/// Like [`generate`], with the program's source files, so that the
/// functions running a block's statements are named after their line
/// (`destrier.script.line17`), as `dst graph` numbers them, for profilers.
pub fn generate_with_lines<'ctx, 'program>(
    context: &'ctx Context,
    program: &'program Program,
    checked: &'program Checked,
    source: Option<&'program crate::source::SourceMap>,
) -> Result<Module<'ctx>> {
    generate_for(context, program, checked, source, true, false)
}

/// Like [`generate_with_lines`]; `threads` is false for targets without a
/// thread pool (the browser), where statements are not split; `windowless`
/// for programs that never show a window (the browser's, and a page's
/// renderer), where `ui`'s desktop part is left out.
pub fn generate_for<'ctx, 'program>(
    context: &'ctx Context,
    program: &'program Program,
    checked: &'program Checked,
    source: Option<&'program crate::source::SourceMap>,
    threads: bool,
    windowless: bool,
) -> Result<Module<'ctx>> {
    let graph = crate::graph::build_or_kept(program, checked);
    let mode = crate::probes::mode().filter(|_| source.is_some() && threads);
    let lines = match (mode, source) {
        (Some(_), Some(source)) => Some(crate::probes::Lines::of(program, source)),
        _ => None,
    };
    // Split statements run their parts apart, each with the statement's
    // line: probes would count it twice. The debugger also runs statements
    // in order, as written (see `debugging`).
    let split = if threads && mode.is_none() {
        split::split(program, checked, &graph)
    } else {
        None
    };
    let (program, checked, graph) = match &split {
        Some(split) => (
            &split.program,
            &split.checked,
            crate::graph::build_split(&split.program, &split.checked, graph),
        ),
        None => (program, checked, graph),
    };
    // (Probes count the lines of every arm, also of those that never run.)
    let mut unmade = match mode {
        Some(_) => HashSet::default(),
        None => unmade::unmade_variants(program, windowless),
    };
    let mut lines = lines;
    let generator = loop {
        let mut generator = Generator::new(context, program, checked, &graph);
        generator.source = source;
        generator.windowless = windowless;
        generator.threads = threads;
        generator.unmade = unmade;
        if let Some(split) = &split {
            generator.split_gates = split.gates.clone();
            generator.in_order = split.in_order.clone();
        }
        if threads {
            generator.define_probe_globals(mode.zip(lines.take()));
        }
        generator.generate_program()?;
        if generator.made_after_all.is_empty() {
            break generator;
        }
        unmade = generator.unmade;
        for name in &generator.made_after_all {
            unmade.remove(name);
        }
    };
    drop_limit_checks(&generator.module);
    if let Err(message) = generator.module.verify() {
        return Err(CodegenError::new(
            format!(
                "internal error: the generated LLVM IR is invalid:\n{}",
                message.to_string()
            ),
            Span::default(),
        ));
    }
    Ok(generator.module)
}

/// Called before each effect: leaves the work of a `within` or `first_of`
/// that nobody waits for any more.
const LIMIT_CHECK: &str = "destrier_limit_check";
/// Runs that work.
const FIRST_FINISHED: &str = "destrier_first_finished";

/// A program that puts no limit on any work has nothing to check.
fn drop_limit_checks(module: &Module) {
    use inkwell::values::BasicValue;
    if module.get_function(FIRST_FINISHED).is_some() {
        return;
    }
    let Some(check) = module.get_function(LIMIT_CHECK) else {
        return;
    };
    while let Some(usage) = check.as_global_value().as_pointer_value().get_first_use() {
        let inkwell::values::AnyValueEnum::InstructionValue(call) = usage.get_user() else {
            return;
        };
        call.erase_from_basic_block();
    }
    // SAFETY: nothing calls it any more.
    unsafe { check.delete() };
}

/// What can be called directly: a top-level function or a class method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Callable {
    Function(usize),
    /// A method, by its index in the class body. `has_self` methods take the
    /// object as their first parameter.
    Method {
        class: ClassId,
        index: usize,
        has_self: bool,
    },
}

/// A function value just made, and the function it calls.
struct KnownClosure<'ctx> {
    closure: PointerValue<'ctx>,
    /// The parameters are what it captured, then its own.
    key: FunctionKey,
    captured: usize,
}

/// One compiled copy of a function, for one set of parameter types.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FunctionKey {
    callable: Callable,
    /// For methods with `self`, the first entry is the object's type.
    parameters: Vec<CType>,
    /// Type parameters that no parameter's type tells, taken from the type
    /// the checker gives the call (`text<M>(value: String) -> Html<M>`
    /// called where an `Html<Msg>` is expected). Empty for most copies.
    fixed: Vec<(String, CType)>,
}

#[derive(Clone)]
struct FunctionInstance<'ctx> {
    function: FunctionValue<'ctx>,
    return_type: CType,
}

/// A class with concrete field types.
pub struct ClassInstance<'ctx> {
    pub class: ClassId,
    pub fields: Vec<CType>,
    pub llvm: StructType<'ctx>,
    drop: Option<FunctionValue<'ctx>>,
}

/// A binding visible in the function being compiled.
#[derive(Clone)]
struct Local<'ctx> {
    name: String,
    value: BasicValueEnum<'ctx>,
    ty: CType,
    /// Owned bindings are released when their scope ends. Narrowed names and
    /// captured values borrow.
    owned: bool,
}

/// How the function being compiled ends.
#[derive(Clone)]
enum Returns {
    /// A normal function with a known return type.
    Known(CType),
    /// The script: failures passed up print and exit.
    Script,
    /// Working out the return type of a function declared with a shape:
    /// the body is compiled into a scratch function, collecting what it
    /// returns.
    Inferring(Vec<CType>),
    /// The body of a lazy `for` expression, which cannot leave the
    /// enclosing function.
    LazyBody,
    /// One statement of a block run on the thread pool, compiled into a
    /// function of its own: leaving the enclosing function (described by the
    /// inner value) stores what it returns in the block's frame and returns 1.
    Node(Box<Returns>),
}

impl Returns {
    /// How the function the code belongs to ends, through any nodes.
    fn base(&self) -> &Returns {
        match self {
            Returns::Node(inner) => inner.base(),
            other => other,
        }
    }
}

/// A part of a value that holds a count: an object pointer, or an `Int`
/// word that may point to a big number.
enum Counted<'ctx> {
    Pointer(PointerValue<'ctx>),
    Int(IntValue<'ctx>),
}

/// A resource of a `with` block being compiled.
struct Closing<'ctx> {
    /// The call of its `close()`.
    close: crate::syntax::Expression,
    /// The atomic blocks open around it.
    depth: usize,
    /// What the runtime knows it by (`destrier_with_open`).
    opened: Option<BasicValueEnum<'ctx>>,
}

struct FunctionState<'ctx> {
    function: FunctionValue<'ctx>,
    scopes: Vec<Vec<Local<'ctx>>>,
    returns: Returns,
    /// Set while lowering an expression whose value the function returns,
    /// so that a call there can be a guaranteed tail call.
    tail: bool,
    /// The declared parameter types, for named arguments to function values.
    declared: Vec<(String, Type)>,
    /// Set in the function of a node of a parallel block.
    node: Option<parallel::NodeState<'ctx>>,
    /// The parameters the function borrows from its caller (see borrow.rs),
    /// which outlive everything the function holds.
    lent: Vec<BasicValueEnum<'ctx>>,
    /// How many `atomic` blocks are open at this point of the function: an
    /// early exit cancels each of them.
    atomic_depth: usize,
    /// The outermost open `atomic` block of the function, which runs again
    /// when its transaction conflicts with another: where it starts, the
    /// slot counting its tries, and how many scopes were open before it.
    atomic_retry: Option<(
        inkwell::basic_block::BasicBlock<'ctx>,
        PointerValue<'ctx>,
        usize,
    )>,
    /// The `close()` calls of the `with` blocks open at this point, the
    /// outermost first, each with the number of `atomic` blocks around it in
    /// this function: an early exit runs them before leaving.
    closing: Vec<Closing<'ctx>>,
    /// Set when the function adds up what it gives back instead of calling
    /// itself (see accumulate.rs), with its name.
    accumulator: Option<accumulate::Accumulator<'ctx>>,
    accumulated: String,
}

pub struct Generator<'ctx, 'program> {
    context: &'ctx Context,
    module: Module<'ctx>,
    builder: Builder<'ctx>,
    program: &'program Program,
    checked: &'program Checked,
    /// The program's files, to name functions after source lines.
    source: Option<&'program crate::source::SourceMap>,
    /// Split statements (see [`split`]): the span of each gate's condition
    /// and that of the block of parts it guards, and the profile the gate
    /// made for that block.
    split_gates: HashMap<Span, Span>,
    /// The blocks that run in order (see [`split::Split::in_order`]).
    in_order: HashSet<Span>,
    /// Compiling for the browser or a page's renderer: `ui`'s desktop part
    /// is left out.
    windowless: bool,
    /// Variants nothing makes, as far as is known (see unmade.rs): their arms
    /// are left out.
    unmade: HashSet<String>,
    /// Those of `unmade` that the code makes.
    made_after_all: Vec<String>,
    /// Whether the program has threads and gets signals: not a page.
    threads: bool,
    split_profiles: HashMap<Span, PointerValue<'ctx>>,
    /// Set while compiling the copy of a function where split statements
    /// run as written: their condition is `false`.
    plain_statements: bool,

    function_items: Vec<&'program Function>,
    function_names: HashMap<String, usize>,
    /// `None` for the built-in `FileError`.
    class_items: Vec<Option<&'program Class>>,
    class_names: HashMap<String, ClassId>,
    file_error: ClassId,
    index_error: ClassId,
    key_error: ClassId,
    division_by_zero: ClassId,
    float_error: ClassId,
    negative_exponent: ClassId,

    instances: Vec<ClassInstance<'ctx>>,
    instance_keys: HashMap<(ClassId, Vec<CType>), InstanceId>,
    default_instances: HashMap<ClassId, Option<InstanceId>>,
    /// Generic classes by template and concrete type arguments: `Box<Int>`.
    generic_instances: HashMap<(ClassId, Vec<CType>), Option<InstanceId>>,
    /// What the type parameters stand for in each generic class instance.
    instance_arguments: HashMap<InstanceId, Vec<(String, CType)>>,
    /// The checker's class for a generic class instance (`Box<Int>`), whose
    /// members have the type arguments put in.
    instance_classes: HashMap<InstanceId, ClassId>,

    function_instances: HashMap<FunctionKey, FunctionInstance<'ctx>>,
    /// What the type parameters of the copy being compiled stand for,
    /// innermost copy last.
    type_arguments: Vec<Vec<(String, CType)>>,
    /// The `fixed` bindings of the next function copy asked for (see
    /// `FunctionKey`), set by a call just before it asks.
    fixed_bindings: Vec<(String, CType)>,
    /// What the type parameters of a helper's class stand for, for the
    /// call about to be made on a value of another class (see
    /// `helper_bindings`).
    helper_bindings: Vec<(String, CType)>,
    /// The type expected of the call being lowered, from the place its
    /// value goes (see `lower_with_hint`); taken by the call.
    result_hint: Option<CType>,
    /// Functions declared but whose bodies are not compiled yet.
    pending: Vec<FunctionKey>,
    /// Functions whose return type is being inferred, to catch recursion.
    inferring: Vec<FunctionKey>,

    type_infos: HashMap<CType, GlobalValue<'ctx>>,
    /// Plans for `json_decode` by type (json_plan.rs); `None` for a type
    /// the runtime does not build directly.
    json_plans: HashMap<CType, Option<GlobalValue<'ctx>>>,
    /// The plans of the types `work` passes between copies of a page
    /// (work_plan.rs), and those of shapes, written last.
    work_plans: HashMap<CType, GlobalValue<'ctx>>,
    work_dynamics: Vec<(usize, GlobalValue<'ctx>)>,
    adapters: HashMap<Rc<FunctionType>, FunctionValue<'ctx>>,
    /// `bool equal(ptr, ptr)` helpers for list methods, per item type.
    equality_helpers: HashMap<CType, FunctionValue<'ctx>>,
    /// `compare` helpers for classes used as keys or sorted, by class.
    compare_helpers: HashMap<CType, FunctionValue<'ctx>>,
    /// Lookups for maps with class keys, by key type and whether tracked.
    class_find_helpers: HashMap<(CType, bool), FunctionValue<'ctx>>,
    /// `to_string` of one item, for printing lists, maps and sets.
    text_helpers: HashMap<CType, FunctionValue<'ctx>>,
    static_closures: HashMap<FunctionKey, GlobalValue<'ctx>>,
    bound_methods: HashMap<FunctionKey, FunctionValue<'ctx>>,
    /// Each closure code's twin that borrows its last argument
    /// (`lending_code`), or `None` when the function takes it owned.
    lending_codes: HashMap<FunctionKey, Option<FunctionValue<'ctx>>>,
    /// The function value made last, whose code is known (`known_code`).
    last_closure: Option<KnownClosure<'ctx>>,
    strings: HashMap<String, PointerValue<'ctx>>,
    /// The constant objects made so far (`constant_object`).
    constant_objects: HashMap<StructValue<'ctx>, PointerValue<'ctx>>,

    states: Vec<FunctionState<'ctx>>,
    /// Names read for the last time, by the span of the `Name` expression
    /// (see reuse.rs), for the function bodies lowered so far.
    last_uses: reuse::LastUses,
    /// The names of every method (see reuse.rs).
    methods: reuse::Methods<'program>,
    /// Which parameters of each function and method are borrowed (see
    /// borrow.rs).
    borrowing: borrow::Borrowing,
    /// The span of a `list.get(index)` whose item is borrowed, not owned,
    /// while it is being lowered (lower.rs `borrowable_read`).
    borrowed_read: Option<Span>,
    /// Set while lowering a library method whose receiver is a binding read
    /// for the last time, or a temporary: the method may take the reference.
    consumable_receiver: Option<calls::Consumable<'ctx>>,
    /// The temporary a method is called on (or that is called), until the
    /// call's arguments are evaluated: they hold it (see `hold_receiver`).
    held_receiver: Option<Value<'ctx>>,
    /// Above 0 while the arguments of a map's `with` are generated: their
    /// lookups keep where they found their key (library.rs `map_find`).
    tracked_map_finds: u32,
    /// Set by a library method that took its temporary receiver's reference,
    /// so that it is not released after the call.
    receiver_moved: bool,
    /// What a call of a program's method may take its receiver from, when
    /// the method owns `self` (see reuse.rs).
    handed_receiver: Option<calls::Consumable<'ctx>>,
    /// The dependency graph of every block, by the block's span (the default
    /// span for the top-level statements).
    plans: HashMap<Span, Rc<parallel::BlockPlan>>,
    /// Functions and methods (`Class.name`) whose effects are none: calling
    /// them on many values at once cannot change what the program does.
    pure_functions: crate::stable::HashSet<String>,
    /// Every target each top-level function may act on, by name, for `map`
    /// with a function that has effects.
    function_effects: HashMap<String, crate::graph::Targets>,
    counters: HashMap<String, usize>,
    /// Which code may call a recursive function.
    recursion: recursion::Recursion,
    exit_narrowing: Option<lower::ExitNarrowing>,
    /// Shapes whose values can be of several classes (runtime dispatch).
    dynamics: Vec<dynamic::DynamicShape<'ctx>>,
    dynamic_keys: HashMap<String, usize>,
    /// What the type parameters stand for in a shape value of a generic
    /// enum (`Tree<Int>`).
    dynamic_arguments: HashMap<usize, Vec<(String, CType)>>,
    /// The generic enum a shape value with type arguments belongs to.
    dynamic_enums: HashMap<usize, usize>,
    /// The table of each (class instance, shape) pair made so far.
    vtables: HashMap<(InstanceId, usize), GlobalValue<'ctx>>,
    /// Functions turning the table of one shape into the table of another,
    /// filled in once every class that can reach them is known.
    dynamic_conversions: HashMap<(usize, usize), FunctionValue<'ctx>>,
    /// The functions copying an object into another instance of its class
    /// (see `class_conversion`).
    class_conversions: HashMap<(InstanceId, InstanceId), FunctionValue<'ctx>>,
    /// The id a shape's table holds for an instance: the first instance of
    /// its class with the same field layout (see `Generator::instance_key`).
    layout_keys: HashMap<usize, usize>,
    first_of_layout: HashMap<(usize, Vec<String>), usize>,
    /// The probes put before each line of the program's own files, for
    /// `dst coverage` and `dst debug` (see `crate::probes`).
    probes: Option<probes::Probes<'ctx>>,
}

impl<'ctx, 'program> Generator<'ctx, 'program> {
    fn new(
        context: &'ctx Context,
        program: &'program Program,
        checked: &'program Checked,
        graph: &crate::graph::ProgramGraph,
    ) -> Self {
        let mut function_items = Vec::new();
        let mut function_names = HashMap::default();
        let mut class_items = Vec::new();
        let mut class_names = HashMap::default();
        for item in &program.items {
            match item {
                Item::Function(function) => {
                    function_names.insert(function.name.name.clone(), function_items.len());
                    function_items.push(function);
                }
                Item::Class(class) => {
                    class_names.insert(class.name.name.clone(), class_items.len());
                    class_items.push(Some(class));
                }
                _ => {}
            }
        }
        // The checker appends the built-in classes after the program's own.
        let file_error = class_items.len();
        class_names.insert("FileError".to_string(), file_error);
        class_items.push(None);
        let index_error = class_items.len();
        class_names.insert("IndexError".to_string(), index_error);
        class_items.push(None);
        let key_error = class_items.len();
        class_names.insert("KeyError".to_string(), key_error);
        class_items.push(None);
        let division_by_zero = class_items.len();
        class_names.insert("DivisionByZero".to_string(), division_by_zero);
        class_items.push(None);
        let float_error = class_items.len();
        class_names.insert("FloatError".to_string(), float_error);
        class_items.push(None);
        let negative_exponent = class_items.len();
        class_names.insert("NegativeExponent".to_string(), negative_exponent);
        class_items.push(None);

        let mut callables: Vec<(Callable, &Function)> = function_items
            .iter()
            .enumerate()
            .map(|(index, function)| (Callable::Function(index), *function))
            .collect();
        for (class, item) in class_items.iter().enumerate() {
            for (index, method) in item.iter().flat_map(|item| item.methods.iter()).enumerate() {
                let has_self = method
                    .parameters
                    .iter()
                    .any(|parameter| matches!(parameter, Parameter::SelfParameter(_)));
                callables.push((
                    Callable::Method {
                        class,
                        index,
                        has_self,
                    },
                    method,
                ));
            }
        }
        let methods = reuse::methods(
            callables.iter().filter_map(|(callable, function)| {
                let method =
                    matches!(callable, Callable::Method { .. }) || function.name.name.contains('.');
                method.then_some(*function)
            }),
            checked,
        );
        let borrowing = borrow::infer(
            &callables,
            &function_names,
            &class_names,
            &methods,
            &|expression| {
                matches!(
                    checked.expression_types.get(&expression.span),
                    Some(crate::types::Type::List(_))
                )
            },
        );

        let module = context.create_module("program");
        let plans = parallel::plans(graph);
        let pure_functions = graph
            .functions
            .iter()
            .filter(|function| function.effects.is_empty() && function.name != "top level")
            .map(|function| function.name.clone())
            .collect();
        let function_effects = graph
            .functions
            .iter()
            .filter(|function| function.name != "top level")
            .map(|function| (function.name.clone(), function.effects.clone()))
            .collect();
        Generator {
            context,
            module,
            builder: context.create_builder(),
            program,
            checked,
            function_items,
            function_names,
            class_items,
            class_names,
            file_error,
            index_error,
            key_error,
            division_by_zero,
            float_error,
            negative_exponent,
            instances: Vec::new(),
            instance_keys: HashMap::default(),
            default_instances: HashMap::default(),
            generic_instances: HashMap::default(),
            instance_arguments: HashMap::default(),
            instance_classes: HashMap::default(),
            function_instances: HashMap::default(),
            pending: Vec::new(),
            source: None,
            split_gates: HashMap::default(),
            in_order: HashSet::default(),
            windowless: false,
            unmade: HashSet::default(),
            made_after_all: Vec::new(),
            threads: true,
            split_profiles: HashMap::default(),
            plain_statements: false,
            type_arguments: Vec::new(),
            fixed_bindings: Vec::new(),
            helper_bindings: Vec::new(),
            result_hint: None,
            inferring: Vec::new(),
            type_infos: HashMap::default(),
            json_plans: HashMap::default(),
            work_plans: HashMap::default(),
            work_dynamics: Vec::new(),
            adapters: HashMap::default(),
            equality_helpers: HashMap::default(),
            compare_helpers: HashMap::default(),
            class_find_helpers: HashMap::default(),
            text_helpers: HashMap::default(),
            static_closures: HashMap::default(),
            bound_methods: HashMap::default(),
            lending_codes: HashMap::default(),
            last_closure: None,
            strings: HashMap::default(),
            constant_objects: HashMap::default(),
            states: Vec::new(),
            last_uses: reuse::LastUses::default(),
            methods,
            borrowing,
            borrowed_read: None,
            consumable_receiver: None,
            held_receiver: None,
            tracked_map_finds: 0,
            receiver_moved: false,
            handed_receiver: None,
            plans,
            pure_functions,
            function_effects,
            counters: HashMap::default(),
            recursion: recursion::Recursion::new(program),
            exit_narrowing: None,
            dynamics: Vec::new(),
            dynamic_keys: HashMap::default(),
            dynamic_arguments: HashMap::default(),
            dynamic_enums: HashMap::default(),
            vtables: HashMap::default(),
            dynamic_conversions: HashMap::default(),
            class_conversions: HashMap::default(),
            layout_keys: HashMap::default(),
            first_of_layout: HashMap::default(),
            probes: None,
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        let counter = self.counters.entry(prefix.to_string()).or_insert(0);
        *counter += 1;
        format!("{prefix}.{counter}")
    }

    /// `line17` for a statement on line 17 of the entry file, `shapes.dst.line4`
    /// in another file; `none` without the source files.
    fn line_name(&self, span: Span) -> Option<String> {
        let source = self.source?;
        if span.is_empty() && span.start == 0 {
            return None;
        }
        let file = source.file(span.start);
        let (line, _) = file.line_column(span.start);
        if std::ptr::eq(file, source.entry()) {
            Some(format!("line{line}"))
        } else {
            let name = std::path::Path::new(&file.name)
                .file_name()
                .map_or(file.name.clone(), |name| {
                    name.to_string_lossy().into_owned()
                });
            Some(format!("{name}.line{line}"))
        }
    }

    /// The name of the function being lowered.
    pub(crate) fn enclosing_name(&self) -> Option<String> {
        self.builder
            .get_insert_block()
            .and_then(|block| block.get_parent())
            .and_then(|function| function.get_name().to_str().ok().map(str::to_string))
            .filter(|name| !name.is_empty())
    }

    /// A fresh name for a function that is part of the one being lowered
    /// (a loop body, a node of a block), after it: `count.for.body.5`, so
    /// a profiler shows whose work it is.
    fn fresh_inside(&mut self, prefix: &str) -> String {
        match self.enclosing_name() {
            Some(enclosing) if !enclosing.is_empty() => {
                self.fresh(&format!("{enclosing}.{prefix}"))
            }
            _ => self.fresh(prefix),
        }
    }

    // ----- The program -------------------------------------------------------

    fn generate_program(&mut self) -> Result<()> {
        // The script becomes `destrier_script`, called by `main`.
        let unit = self.unit_type();
        let script_type = unit.fn_type(&[], false);
        let script =
            self.module
                .add_function("destrier.script", script_type, Some(Linkage::Internal));
        let statements: Vec<&Statement> = self
            .program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Statement(statement) => Some(statement),
                _ => None,
            })
            .collect();
        self.begin_function(script, Returns::Script);
        self.push_scope();
        let value = self.lower_statements(&statements, Span::default(), false)?;
        self.discard(value)?;
        self.pop_scope()?;
        let unit_value = self.unit_value();
        self.builder.build_return(Some(&unit_value))?;
        self.end_function();

        // A program with an admin also adds accounts when it is started as
        // `./app admin user add <name>`: a second script, picked by the
        // runtime from the program's arguments.
        let admin_script = match self
            .function_names
            .get(crate::web::admin::ADD_ACCOUNT)
            .copied()
        {
            Some(index) => {
                let function = self.module.add_function(
                    "destrier.admin_script",
                    script_type,
                    Some(Linkage::Internal),
                );
                self.begin_function(function, Returns::Script);
                self.push_scope();
                let value = self.call_function(
                    Callable::Function(index),
                    None,
                    &[],
                    Span::default(),
                    false,
                )?;
                self.discard(value)?;
                self.pop_scope()?;
                let unit_value = self.unit_value();
                self.builder.build_return(Some(&unit_value))?;
                self.end_function();
                Some(function)
            }
            None => None,
        };

        // Every function the script reaches, and every function they reach.
        self.finish_functions()?;

        let i32_type = self.context.i32_type();
        let pointer = self.pointer_type();
        // A program's own `main` function steps aside for the C entry point.
        if let Some(function) = self.module.get_function("main") {
            function.as_global_value().set_name("main.program");
        }
        let main = self.module.add_function(
            "main",
            i32_type.fn_type(&[i32_type.into(), pointer.into()], false),
            None,
        );
        let entry = self.context.append_basic_block(main, "entry");
        self.builder.position_at_end(entry);
        self.intern_literals()?;
        let argument_count = main.get_nth_param(0).expect("argc");
        let arguments = main.get_nth_param(1).expect("argv");
        if let Some(admin_script) = admin_script {
            self.call_runtime(
                "destrier_admin_command",
                &[admin_script.as_global_value().as_pointer_value().into()],
            )?;
        }
        let code = self.call_runtime_value(
            "destrier_main",
            &[
                script.as_global_value().as_pointer_value().into(),
                argument_count,
                arguments,
            ],
        )?;
        self.builder.build_return(Some(&code))?;
        Ok(())
    }

    // ----- Function states ---------------------------------------------------

    fn begin_function(&mut self, function: FunctionValue<'ctx>, returns: Returns) {
        let entry = self.context.append_basic_block(function, "entry");
        self.builder.position_at_end(entry);
        self.states.push(FunctionState {
            function,
            scopes: Vec::new(),
            returns,
            tail: false,
            declared: Vec::new(),
            node: None,
            lent: Vec::new(),
            atomic_depth: 0,
            atomic_retry: None,
            closing: Vec::new(),
            accumulator: None,
            accumulated: String::new(),
        });
    }

    /// Finishes the current function and puts the builder back where the
    /// enclosing one was.
    fn end_function(&mut self) -> FunctionState<'ctx> {
        let state = self.states.pop().expect("a function is being compiled");
        // Blocks left open after a `return` or a call that never returns.
        for block in state.function.get_basic_blocks() {
            if block.get_terminator().is_none() {
                self.builder.position_at_end(block);
                self.builder
                    .build_unreachable()
                    .expect("builder is positioned");
            }
        }
        state
    }

    fn state(&mut self) -> &mut FunctionState<'ctx> {
        self.states
            .last_mut()
            .expect("a function is being compiled")
    }

    fn current_function(&self) -> FunctionValue<'ctx> {
        self.states
            .last()
            .expect("a function is being compiled")
            .function
    }

    fn append_block(&self, name: &str) -> BasicBlock<'ctx> {
        self.context
            .append_basic_block(self.current_function(), name)
    }

    fn current_block(&self) -> BasicBlock<'ctx> {
        self.builder
            .get_insert_block()
            .expect("builder is positioned")
    }

    /// After `return`, `fail` or a call that never returns, code that
    /// follows goes into a block nothing jumps to.
    fn start_dead_block(&mut self) {
        let block = self.append_block("dead");
        self.builder.position_at_end(block);
    }

    fn push_scope(&mut self) {
        self.state().scopes.push(Vec::new());
    }

    /// Ends a scope, releasing the values its bindings own.
    fn pop_scope(&mut self) -> Result<()> {
        let scope = self.state().scopes.pop().expect("a scope is open");
        for local in scope.iter().rev() {
            if local.owned {
                self.release(local.value, &local.ty)?;
            }
        }
        Ok(())
    }

    fn bind(&mut self, name: &str, value: BasicValueEnum<'ctx>, ty: CType, owned: bool) {
        let scope = self.state().scopes.last_mut().expect("a scope is open");
        scope.push(Local {
            name: name.to_string(),
            value,
            ty,
            owned,
        });
    }

    /// Holds an owned value that is part of an expression still being
    /// evaluated (an item of a list, a piece of a text, an operand), in the
    /// scope opened for the rest of it: when a later part leaves the
    /// function (`!`, `?? fail ...`, `?? return ...`), the value is released
    /// with the bindings. The expression then takes the values back with
    /// `end_hold`.
    fn hold(&mut self, value: BasicValueEnum<'ctx>, ty: &CType) {
        if *ty != CType::Never {
            self.bind(" held", value, ty.clone(), true);
        }
    }

    /// Ends a scope of held values without releasing them.
    fn end_hold(&mut self) {
        self.state().scopes.pop();
    }

    /// Opens a scope for a call's arguments holding the call's receiver, if
    /// it is a temporary.
    fn hold_receiver(&mut self) {
        self.push_scope();
        if let Some(receiver) = self.held_receiver.take() {
            self.hold(receiver.value, &receiver.ty);
        }
    }

    fn lookup(&self, name: &str) -> Option<&Local<'ctx>> {
        let state = self.states.last()?;
        state
            .scopes
            .iter()
            .rev()
            .flat_map(|scope| scope.iter().rev())
            .find(|local| local.name == name)
    }

    /// Releases the bindings of the scopes opened after the first `from`,
    /// leaving them open: before an `atomic` block runs again.
    fn release_locals_from(&mut self, from: usize) -> Result<()> {
        let locals: Vec<Local<'ctx>> = self
            .states
            .last()
            .expect("a function is being compiled")
            .scopes
            .iter()
            .skip(from)
            .flatten()
            .filter(|local| local.owned)
            .cloned()
            .collect();
        for local in locals.iter().rev() {
            self.release(local.value, &local.ty)?;
        }
        Ok(())
    }

    /// The type of what `leave_with_exit_value` is given.
    pub(super) fn exit_value_type(&self) -> Option<CType> {
        match self.states.last()?.returns.base() {
            Returns::Known(ty) => Some(ty.clone()),
            Returns::Script => Some(CType::String),
            _ => None,
        }
    }

    /// Releases every binding of the function, before leaving it early.
    fn release_all_locals(&mut self) -> Result<()> {
        let locals: Vec<Local<'ctx>> = self
            .states
            .last()
            .expect("a function is being compiled")
            .scopes
            .iter()
            .flatten()
            .filter(|local| local.owned)
            .cloned()
            .collect();
        for local in locals.iter().rev() {
            self.release(local.value, &local.ty)?;
        }
        Ok(())
    }

    // ----- LLVM types --------------------------------------------------------

    fn unit_type(&self) -> StructType<'ctx> {
        self.context.struct_type(&[], false)
    }

    fn unit_value(&self) -> BasicValueEnum<'ctx> {
        self.unit_type().const_zero().into()
    }

    fn pointer_type(&self) -> inkwell::types::PointerType<'ctx> {
        self.context.ptr_type(AddressSpace::default())
    }

    fn null(&self) -> PointerValue<'ctx> {
        self.pointer_type().const_null()
    }

    pub fn llvm_type(&self, ty: &CType) -> BasicTypeEnum<'ctx> {
        match ty {
            CType::Int => self.context.i64_type().into(),
            CType::Float => self.context.f64_type().into(),
            CType::Bool => self.context.bool_type().into(),
            CType::Unit | CType::None | CType::Never => self.unit_type().into(),
            CType::String
            | CType::Bytes
            | CType::List(_)
            | CType::Generator(_)
            | CType::Map(_, _)
            | CType::Set(_)
            | CType::Class(_)
            | CType::Function(_) => self.pointer_type().into(),
            CType::Dynamic(_) => self
                .context
                .struct_type(
                    &[self.pointer_type().into(), self.pointer_type().into()],
                    false,
                )
                .into(),
            CType::Optional(inner) => self
                .context
                .struct_type(
                    &[self.context.bool_type().into(), self.llvm_type(inner)],
                    false,
                )
                .into(),
            CType::Fallible(success, error) => self
                .context
                .struct_type(
                    &[
                        self.context.bool_type().into(),
                        self.llvm_type(success),
                        self.llvm_type(error),
                    ],
                    false,
                )
                .into(),
        }
    }

    fn zero(&self, ty: &CType) -> BasicValueEnum<'ctx> {
        self.llvm_type(ty).const_zero()
    }

    fn function_llvm_type(
        &self,
        parameters: &[CType],
        return_type: &CType,
        closure: bool,
    ) -> LlvmFunctionType<'ctx> {
        let mut llvm_parameters: Vec<BasicMetadataTypeEnum<'ctx>> = Vec::new();
        if closure {
            llvm_parameters.push(self.pointer_type().into());
        }
        llvm_parameters.extend(
            parameters
                .iter()
                .map(|ty| BasicMetadataTypeEnum::from(self.llvm_type(ty))),
        );
        self.llvm_type(return_type).fn_type(&llvm_parameters, false)
    }

    /// `{ i64 count, ptr drop }`, the start of every heap value.
    fn header_types(&self) -> [BasicTypeEnum<'ctx>; 2] {
        [self.context.i64_type().into(), self.pointer_type().into()]
    }

    fn string_struct(&self) -> StructType<'ctx> {
        let [count, drop] = self.header_types();
        self.context
            .struct_type(&[count, drop, self.context.i64_type().into()], false)
    }

    fn list_struct(&self) -> StructType<'ctx> {
        let [count, drop] = self.header_types();
        self.context.struct_type(
            &[
                count,
                drop,
                self.context.i64_type().into(),
                self.pointer_type().into(),
            ],
            false,
        )
    }

    /// `{ header, ptr code, captured values... }`
    fn closure_struct(&self, captured: &[CType]) -> StructType<'ctx> {
        let [count, drop] = self.header_types();
        let mut fields = vec![count, drop, self.pointer_type().into()];
        fields.extend(captured.iter().map(|ty| self.llvm_type(ty)));
        self.context.struct_type(&fields, false)
    }

    // ----- Building values ---------------------------------------------------

    fn extract(&self, value: BasicValueEnum<'ctx>, index: u32) -> Result<BasicValueEnum<'ctx>> {
        Ok(self
            .builder
            .build_extract_value(value.into_struct_value(), index, "")?)
    }

    fn build_struct(
        &self,
        ty: &CType,
        fields: &[BasicValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>> {
        let struct_type = self.llvm_type(ty).into_struct_type();
        let mut value: StructValue<'ctx> = struct_type.const_zero();
        for (index, field) in fields.iter().enumerate() {
            value = self
                .builder
                .build_insert_value(value, *field, index as u32, "")?
                .into_struct_value();
        }
        Ok(value.into())
    }

    fn bool_constant(&self, value: bool) -> BasicValueEnum<'ctx> {
        self.context
            .bool_type()
            .const_int(value as u64, false)
            .into()
    }

    /// A present optional: `{ true, value }`.
    fn some(&self, value: BasicValueEnum<'ctx>, ty: &CType) -> Result<BasicValueEnum<'ctx>> {
        self.build_struct(ty, &[self.bool_constant(true), value])
    }

    /// A successful `T ! E`: `{ false, value, zero }`.
    fn success(&self, value: BasicValueEnum<'ctx>, ty: &CType) -> Result<BasicValueEnum<'ctx>> {
        let CType::Fallible(_, error) = ty else {
            unreachable!("success of a type that cannot fail")
        };
        self.build_struct(ty, &[self.bool_constant(false), value, self.zero(error)])
    }

    /// A failed `T ! E`: `{ true, zero, error }`.
    fn failure(&self, error: BasicValueEnum<'ctx>, ty: &CType) -> Result<BasicValueEnum<'ctx>> {
        let CType::Fallible(success, _) = ty else {
            unreachable!("failure of a type that cannot fail")
        };
        self.build_struct(ty, &[self.bool_constant(true), self.zero(success), error])
    }

    /// `none` as a value of an optional type (or `T? ! E`).
    fn none_of(&self, ty: &CType) -> BasicValueEnum<'ctx> {
        // All zero: absent, and not failed.
        self.zero(ty)
    }

    /// Converts an owned value to another representation of the same value:
    /// `Int` to `Int?`, `none` to `User?`, `Int` to `Int ! String`, ...
    fn convert(
        &mut self,
        value: Value<'ctx>,
        target: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        if value.ty == *target {
            return Ok(value.value);
        }
        if value.ty == CType::Never {
            return Ok(self.zero(target));
        }
        match (target, &value.ty) {
            (CType::Optional(_), CType::None) => Ok(self.none_of(target)),
            (CType::Never, CType::None) => {
                // `none` for an `M?` whose `M` holds nothing (`Never?`,
                // which is `Never`): a value no code reads.
                Ok(self.zero(target))
            }
            (CType::Optional(inner), CType::Optional(actual)) => {
                let present = self.extract(value.value, 0)?;
                let payload = self.extract(value.value, 1)?;
                let converted = self.convert_when(
                    (present.into_int_value(), true),
                    Value {
                        value: payload,
                        ty: (**actual).clone(),
                    },
                    inner,
                    span,
                )?;
                self.build_struct(target, &[present, converted])
            }
            (CType::Optional(inner), _) => {
                let converted = self.convert(value, inner, span)?;
                self.some(converted, target)
            }
            (CType::Fallible(success, _), CType::Fallible(..)) if **success == value.ty => {
                // A result that is a failure or not itself (`within`).
                self.success(value.value, target)
            }
            (CType::Fallible(success, error), CType::Fallible(actual_success, actual_error)) => {
                let failed = self.extract(value.value, 0)?;
                let payload = self.extract(value.value, 1)?;
                let carried = self.extract(value.value, 2)?;
                let payload = self.convert_when(
                    (failed.into_int_value(), false),
                    Value {
                        value: payload,
                        ty: (**actual_success).clone(),
                    },
                    success,
                    span,
                )?;
                let carried = self.convert_when(
                    (failed.into_int_value(), true),
                    Value {
                        value: carried,
                        ty: (**actual_error).clone(),
                    },
                    error,
                    span,
                )?;
                self.build_struct(target, &[failed, payload, carried])
            }
            (CType::Fallible(success, _), _) => {
                let converted = self.convert(value, success, span)?;
                self.success(converted, target)
            }
            (CType::Dynamic(target), CType::Class(_) | CType::Dynamic(_)) => {
                self.make_dynamic(value, *target, span)
            }
            (CType::List(element), CType::List(actual)) if **actual == CType::Never => {
                // An empty list literal: a new empty list that knows its
                // items' type, which later copies rely on.
                let element = (**element).clone();
                let list = self.new_list(&element, 0)?;
                self.release(value.value, &value.ty)?;
                Ok(list.into())
            }
            (CType::List(element), CType::List(actual))
                if **actual != CType::Never && self.list_items_convert(actual, element) =>
            {
                let (element, actual) = ((**element).clone(), (**actual).clone());
                let list = value.value.into_pointer_value();
                Ok(self.convert_list(list, &actual, &element, span)?.into())
            }
            (CType::Map(..), CType::Map(key, _)) | (CType::Set(_), CType::Set(key))
                if **key == CType::Never =>
            {
                self.retype_empty_collection(value, target, span)
            }
            (CType::Map(key, element), CType::Map(actual_key, actual))
                if self.list_items_convert(actual_key, key)
                    && self.list_items_convert(actual, element) =>
            {
                // A copy with each key and value converted: both as lists,
                // their items converted, put in a new map.
                let (key, actual_key) = ((**key).clone(), (**actual_key).clone());
                let (element, actual) = ((**element).clone(), (**actual).clone());
                let keys = self.call_runtime_value(
                    "destrier_map_list",
                    &[
                        value.value,
                        self.context.i64_type().const_int(1, false).into(),
                    ],
                )?;
                let values = self.call_runtime_value(
                    "destrier_map_list",
                    &[value.value, self.context.i64_type().const_zero().into()],
                )?;
                let values =
                    self.convert_list(values.into_pointer_value(), &actual, &element, span)?;
                let keys = if key == actual_key {
                    keys
                } else {
                    self.convert_list(keys.into_pointer_value(), &actual_key, &key, span)?
                        .into()
                };
                let empty = self.new_map(&key, Some(&element), span)?;
                let copy = self
                    .call_runtime_value("destrier_map_from_lists", &[empty, keys, values.into()])?;
                self.release(keys, &CType::List(Rc::new(key)))?;
                self.release(values.into(), &CType::List(Rc::new(element)))?;
                self.release(value.value, &value.ty)?;
                Ok(copy)
            }
            (CType::Class(target_instance), CType::Class(actual_instance))
                if self.instances[*target_instance].class
                    == self.instances[*actual_instance].class
                    && self.instances[*target_instance].fields.len()
                        == self.instances[*actual_instance].fields.len() =>
            {
                // A generic class whose type arguments differ only where
                // the value holds nothing (`Step<Counter, Never>`, built
                // with no commands, returned as a `Step<Counter, Msg>`): a
                // copy with each field converted.
                let convert = self.class_conversion(*actual_instance, *target_instance, span)?;
                Ok(self
                    .builder
                    .build_call(convert, &[value.value.into()], "")?
                    .try_as_basic_value()
                    .basic()
                    .expect("an object"))
            }
            (CType::Unit, _) => {
                // A value thrown away where Unit is expected.
                self.release(value.value, &value.ty)?;
                Ok(self.unit_value())
            }
            _ => Err(self.unsupported_conversion(&value.ty, target, span)),
        }
    }

    /// Converts what a `T?` or a `T ! E` holds, if it holds it: when `test`
    /// is `wanted`. What it does not hold is all zero, and converting a
    /// list, a map or an object reads it.
    fn convert_when(
        &mut self,
        (test, wanted): (IntValue<'ctx>, bool),
        value: Value<'ctx>,
        target: &CType,
        span: Span,
    ) -> Result<BasicValueEnum<'ctx>> {
        if value.ty == *target || !value.ty.is_counted() {
            return self.convert(value, target, span);
        }
        if let Some(known) = test.get_zero_extended_constant() {
            return if (known != 0) == wanted {
                self.convert(value, target, span)
            } else {
                Ok(self.zero(target))
            };
        }
        let start = self.current_block();
        let function = start.get_parent().expect("the block is in a function");
        let held = self.context.append_basic_block(function, "convert.held");
        let done = self.context.append_basic_block(function, "convert.done");
        let (then, otherwise) = if wanted { (held, done) } else { (done, held) };
        self.builder
            .build_conditional_branch(test, then, otherwise)?;
        self.builder.position_at_end(held);
        let converted = self.convert(value, target, span)?;
        let end = self.current_block();
        self.builder.build_unconditional_branch(done)?;
        self.builder.position_at_end(done);
        let phi = self.builder.build_phi(self.llvm_type(target), "")?;
        phi.add_incoming(&[(&converted, end), (&self.zero(target), start)]);
        Ok(phi.as_basic_value())
    }

    /// Whether a list's items can be copied into a list of `to` items:
    /// objects to shape values, and the same inside `T?`, `T ! E` and
    /// nested lists.
    fn list_items_convert(&self, from: &CType, to: &CType) -> bool {
        match (from, to) {
            _ if from == to => true,
            (CType::Dynamic(_) | CType::Class(_), CType::Dynamic(_) | CType::Class(_)) => true,
            (CType::Optional(from), CType::Optional(to)) | (CType::List(from), CType::List(to)) => {
                self.list_items_convert(from, to)
            }
            (CType::None, CType::Optional(_)) => true,
            (inner, CType::Optional(to)) => self.list_items_convert(inner, to),
            (CType::Fallible(from, from_error), CType::Fallible(to, to_error)) => {
                self.list_items_convert(from, to) && self.list_items_convert(from_error, to_error)
            }
            _ => false,
        }
    }

    fn unsupported_conversion(&self, from: &CType, to: &CType, span: Span) -> CodegenError {
        let both_classes = matches!((from, to), (CType::Class(_), CType::Class(_)));
        let error = CodegenError::new(
            format!(
                "code generation cannot use a `{}` where a `{}` is expected",
                self.describe(from),
                self.describe(to)
            ),
            span,
        );
        if both_classes {
            error.with_help(
                "V1 compiles one copy of the code per concrete class, so one value cannot hold different classes; runtime dispatch is planned after V1",
            )
        } else {
            error
        }
    }

    /// A type as the programmer would write it, for messages.
    pub fn describe(&self, ty: &CType) -> String {
        match ty {
            CType::Class(id) => self.checked.types.classes[self.instances[*id].class]
                .name
                .clone(),
            CType::Dynamic(id) => self
                .checked
                .types
                .display(&Type::Shape(self.dynamics[*id].shape.clone())),
            CType::List(element) => format!("List<{}>", self.describe(element)),
            CType::Set(element) => format!("Set<{}>", self.describe(element)),
            CType::Map(key, value) => {
                format!("Map<{}, {}>", self.describe(key), self.describe(value))
            }
            CType::Generator(element) => format!("Generator<{}>", self.describe(element)),
            CType::Optional(inner) => format!("{}?", self.describe(inner)),
            CType::Fallible(success, error) => {
                format!("{} ! {}", self.describe(success), self.describe(error))
            }
            CType::Function(function) => {
                let parameters: Vec<String> = function
                    .parameters
                    .iter()
                    .map(|ty| self.describe(ty))
                    .collect();
                format!(
                    "({}) -> {}",
                    parameters.join(", "),
                    self.describe(&function.return_type)
                )
            }
            other => other.to_string(),
        }
    }

    /// The common type of two branches.
    /// Whether a type has `Never` among its type arguments, however deep:
    /// a value of it was built where a type parameter was not known.
    pub(super) fn mentions_never(&self, ty: &CType) -> bool {
        match ty {
            CType::Never => true,
            CType::List(inner)
            | CType::Generator(inner)
            | CType::Set(inner)
            | CType::Optional(inner) => self.mentions_never(inner),
            CType::Map(key, value) | CType::Fallible(key, value) => {
                self.mentions_never(key) || self.mentions_never(value)
            }
            CType::Class(instance) => self
                .instance_type_arguments(*instance)
                .iter()
                .any(|(_, argument)| self.mentions_never(argument)),
            CType::Dynamic(id) => self.dynamic_arguments.get(id).is_some_and(|arguments| {
                arguments
                    .iter()
                    .any(|(_, argument)| self.mentions_never(argument))
            }),
            _ => false,
        }
    }

    fn join(&mut self, first: &CType, second: &CType, span: Span) -> Result<CType> {
        Ok(match (first, second) {
            (CType::Never, other) | (other, CType::Never) => other.clone(),
            _ if first == second => first.clone(),
            (CType::None, other) | (other, CType::None) => match other {
                CType::Fallible(success, error) => CType::Fallible(
                    Rc::new(CType::optional((**success).clone())),
                    error.clone(),
                ),
                _ => CType::optional(other.clone()),
            },
            // A generic value built where nothing told one of its type
            // parameters (`Step(state)` with no commands, a
            // `Step<Notes, Never>`) joins one that knows it.
            (CType::Class(a), CType::Class(b))
                if self.instances[*a].class == self.instances[*b].class
                    && self.mentions_never(first) != self.mentions_never(second) =>
            {
                if self.mentions_never(first) { second.clone() } else { first.clone() }
            }
            (CType::Dynamic(_), CType::Dynamic(_))
                if self.mentions_never(first) != self.mentions_never(second) =>
            {
                if self.mentions_never(first) { second.clone() } else { first.clone() }
            }
            (CType::List(a), CType::List(b))
                if matches!(**a, CType::Class(_) | CType::Dynamic(_))
                    && matches!(**b, CType::Class(_) | CType::Dynamic(_))
                    && self.mentions_never(a) != self.mentions_never(b) =>
            {
                if self.mentions_never(a) { second.clone() } else { first.clone() }
            }
            // An empty collection (`[]`, `Map()`) joins any other of its
            // kind; `convert` gives it the other's item types.
            (CType::List(empty), other @ CType::List(_))
            | (other @ CType::List(_), CType::List(empty))
            | (CType::Set(empty), other @ CType::Set(_))
            | (other @ CType::Set(_), CType::Set(empty))
            | (CType::Map(empty, _), other @ CType::Map(..))
            | (other @ CType::Map(..), CType::Map(empty, _))
                if **empty == CType::Never =>
            {
                other.clone()
            }
            // Lists of different classes (`if flag { cats } else { dogs }`)
            // make a list of what their items share: lists never change, so
            // each branch's list is copied into one of shape values.
            (CType::List(a), CType::List(b))
                if **a != CType::Never && **b != CType::Never =>
            {
                CType::List(Rc::new(self.join(a, b, span)?))
            }
            // The same for maps' values, under the same keys.
            (CType::Map(key, a), CType::Map(other_key, b))
                if key == other_key && **a != CType::Never && **b != CType::Never =>
            {
                CType::Map(key.clone(), Rc::new(self.join(a, b, span)?))
            }
            (CType::Set(_), CType::Set(_)) => {
                return Err(CodegenError::new(
                    format!(
                        "a `{}` and a `{}` cannot be joined into one set",
                        self.describe(first),
                        self.describe(second)
                    ),
                    span,
                )
                .with_help(
                    "the items of a set compare with one another, and items of different classes cannot; join them as lists (`.to_list()`)",
                ));
            }
            (CType::Fallible(success, error), CType::Fallible(other_success, other_error)) => {
                let success = self.join(success, other_success, span)?;
                let error = self.join(error, other_error, span)?;
                CType::Fallible(Rc::new(success), Rc::new(error))
            }
            (CType::Fallible(success, error), other) | (other, CType::Fallible(success, error)) => {
                CType::Fallible(Rc::new(self.join(success, other, span)?), error.clone())
            }
            (CType::Optional(inner), other) | (other, CType::Optional(inner)) => {
                CType::optional(self.join(inner, other, span)?)
            }
            (CType::Class(_) | CType::Dynamic(_), CType::Class(_) | CType::Dynamic(_))
                if self.join_objects(first, second).is_some() =>
            {
                self.join_objects(first, second).expect("joined")
            }
            _ => {
                return Err(CodegenError::new(
                    format!(
                        "code generation cannot join a `{}` and a `{}` into one value",
                        self.describe(first),
                        self.describe(second)
                    ),
                    span,
                )
                .with_help(
                    "values of different classes join only as their shared shape: directly, in lists, as map values, or inside `T?` and `T ! E`",
                ))
            }
        })
    }

    // ----- Reference counting ------------------------------------------------

    fn counted_pointers(
        &self,
        value: BasicValueEnum<'ctx>,
        ty: &CType,
        out: &mut Vec<Counted<'ctx>>,
    ) -> Result<()> {
        match ty {
            CType::String
            | CType::Bytes
            | CType::List(_)
            | CType::Generator(_)
            | CType::Map(_, _)
            | CType::Set(_)
            | CType::Class(_)
            | CType::Function(_) => out.push(Counted::Pointer(value.into_pointer_value())),
            CType::Int => out.push(Counted::Int(value.into_int_value())),
            CType::Dynamic(_) => out.push(Counted::Pointer(
                self.extract(value, 0)?.into_pointer_value(),
            )),
            CType::Optional(inner) if inner.is_counted() => {
                let payload = self.extract(value, 1)?;
                self.counted_pointers(payload, inner, out)?;
            }
            CType::Fallible(success, error) => {
                if success.is_counted() {
                    let payload = self.extract(value, 1)?;
                    self.counted_pointers(payload, success, out)?;
                }
                if error.is_counted() {
                    let carried = self.extract(value, 2)?;
                    self.counted_pointers(carried, error, out)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn retain(&mut self, value: BasicValueEnum<'ctx>, ty: &CType) -> Result<()> {
        let mut pointers = Vec::new();
        self.counted_pointers(value, ty, &mut pointers)?;
        let retain = self.runtime("destrier_retain");
        for counted in pointers {
            match counted {
                Counted::Pointer(pointer) => {
                    self.builder.build_call(retain, &[pointer.into()], "")?;
                }
                Counted::Int(word) => self.count_int(word, false)?,
            }
        }
        Ok(())
    }

    fn release(&mut self, value: BasicValueEnum<'ctx>, ty: &CType) -> Result<()> {
        let mut pointers = Vec::new();
        self.counted_pointers(value, ty, &mut pointers)?;
        let release = self.runtime("destrier_release");
        for counted in pointers {
            match counted {
                Counted::Pointer(pointer) => {
                    self.builder.build_call(release, &[pointer.into()], "")?;
                }
                Counted::Int(word) => self.count_int(word, true)?,
            }
        }
        Ok(())
    }

    /// Throws away a value nobody uses.
    fn discard(&mut self, value: Value<'ctx>) -> Result<()> {
        self.release(value.value, &value.ty)
    }

    // ----- The runtime -------------------------------------------------------

    /// Declares (once) and returns a function of the runtime.
    fn runtime(&self, name: &str) -> FunctionValue<'ctx> {
        if let Some(function) = self.module.get_function(name) {
            return function;
        }
        let i64_type: BasicMetadataTypeEnum = self.context.i64_type().into();
        let f64_type: BasicMetadataTypeEnum = self.context.f64_type().into();
        let pointer: BasicMetadataTypeEnum = self.pointer_type().into();
        let void = self.context.void_type();
        let bool_type = self.context.bool_type();
        let pointer_return = self.pointer_type();
        let function_type = match name {
            "destrier_allocate" => pointer_return.fn_type(&[i64_type, pointer], false),
            "destrier_retain"
            | "destrier_release"
            | "destrier_retain_slot"
            | "destrier_release_slot"
            | "destrier_retain_int_slot"
            | "destrier_release_int_slot"
            | "destrier_print"
            | "destrier_output_bytes"
            | "destrier_eprint"
            | "destrier_panic_text"
            | "destrier_script_failed" => void.fn_type(&[pointer], false),
            "destrier_index_error_text" => pointer_return.fn_type(&[i64_type, i64_type], false),
            "destrier_float_error_text" => pointer_return.fn_type(&[f64_type], false),
            "destrier_key_error_text" => pointer_return.fn_type(&[pointer], false),
            "destrier_string_new" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_bytes_text_error" => self.context.i64_type().fn_type(&[pointer], false),
            "destrier_bytes_get" => self.context.i64_type().fn_type(&[pointer, i64_type], false),
            "destrier_bytes_slice" => pointer_return.fn_type(&[pointer, i64_type, i64_type], false),
            "destrier_bytes_index_of" => {
                self.context.i64_type().fn_type(&[pointer, pointer], false)
            }
            "destrier_bytes_to_list" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_bytes_to_base64" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_bytes_to_hex"
            | "destrier_bytes_from_hex"
            | "destrier_bytes_from_base64"
            | "destrier_bytes_to_base32"
            | "destrier_bytes_from_base32"
            | "destrier_bytes_from_list" => pointer_return.fn_type(&[pointer], false),
            "destrier_string_concat" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_string_concat_all" | "destrier_string_append_all" => {
                pointer_return.fn_type(&[pointer, i64_type], false)
            }
            "destrier_string_equal" => bool_type.fn_type(&[pointer, pointer], false),
            "destrier_string_compare" => {
                self.context.i64_type().fn_type(&[pointer, pointer], false)
            }
            "destrier_string_length" => self.context.i64_type().fn_type(&[pointer], false),
            "destrier_int_to_string" | "destrier_bool_to_string" => {
                pointer_return.fn_type(&[i64_type], false)
            }
            "destrier_float_to_string" => pointer_return.fn_type(&[f64_type], false),
            "destrier_string_to_int" | "destrier_string_to_float" => {
                bool_type.fn_type(&[pointer, pointer], false)
            }
            "destrier_read_line" => pointer_return.fn_type(&[], false),
            "destrier_process_run" | "destrier_process_start" => {
                pointer_return.fn_type(&[pointer], false)
            }
            "destrier_process_control" => {
                pointer_return.fn_type(&[i64_type, pointer, pointer], false)
            }
            "destrier_process_lines" => {
                pointer_return.fn_type(&[i64_type, i64_type, pointer], false)
            }
            "destrier_exit" => void.fn_type(&[i64_type], false),
            "destrier_int_from_i64" | "destrier_int_negate" => {
                self.context.i64_type().fn_type(&[i64_type], false)
            }
            "destrier_int_from_text" => self.context.i64_type().fn_type(&[pointer], false),
            "destrier_int_add"
            | "destrier_int_subtract"
            | "destrier_int_multiply"
            | "destrier_int_divide"
            | "destrier_int_remainder"
            | "destrier_int_compare" => self
                .context
                .i64_type()
                .fn_type(&[i64_type, i64_type], false),
            "destrier_int_equal" => bool_type.fn_type(&[i64_type, i64_type], false),
            "destrier_int_to_float" => self.context.f64_type().fn_type(&[i64_type], false),
            "destrier_float_to_int" => self.context.i64_type().fn_type(&[f64_type], false),
            "llvm.sadd.with.overflow.i64"
            | "llvm.ssub.with.overflow.i64"
            | "llvm.smul.with.overflow.i64" => self
                .context
                .struct_type(&[self.context.i64_type().into(), bool_type.into()], false)
                .fn_type(&[i64_type, i64_type], false),
            "destrier_atomic_begin" => void.fn_type(&[pointer], false),
            "destrier_atomic_commit" | "destrier_atomic_abort" => void.fn_type(&[], false),
            "destrier_atomic_end" | "destrier_atomic_retry" => self
                .context
                .i64_type()
                .fn_type(&[i64_type, i64_type], false),
            "destrier_with_open" => pointer_return.fn_type(&[pointer, pointer, i64_type], false),
            "destrier_with_closing" | "destrier_with_closed" => void.fn_type(&[pointer], false),
            "destrier_run_block" => self.context.i32_type().fn_type(&[pointer, pointer], false),
            "destrier_split_wanted" => self.context.i32_type().fn_type(&[pointer], false),
            "destrier_release_edges" => void.fn_type(
                &[
                    pointer,
                    self.context.i32_type().into(),
                    pointer,
                    self.context.i32_type().into(),
                ],
                false,
            ),
            "destrier_finish" => self.context.i32_type().fn_type(&[], false),
            "destrier_intern_literals" => void.fn_type(&[pointer, i64_type], false),
            "destrier_admin_command" => void.fn_type(&[pointer], false),
            "destrier_main" => self
                .context
                .i32_type()
                .fn_type(&[pointer, self.context.i32_type().into(), pointer], false),
            "destrier_arguments" | "destrier_environment" => {
                pointer_return.fn_type(&[pointer], false)
            }
            "destrier_input_bytes" | "destrier_system_fact" => {
                pointer_return.fn_type(&[i64_type], false)
            }
            "destrier_file_mode" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_read_file"
            | "destrier_read_bytes"
            | "destrier_file_facts"
            | "destrier_copy_file"
            | "destrier_move_file"
            | "destrier_write_file"
            | "destrier_append_file" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_temporary_folder" => pointer_return.fn_type(&[pointer], false),
            "destrier_delete_file" | "destrier_create_folder" | "destrier_delete_folder" => {
                pointer_return.fn_type(&[pointer], false)
            }
            "destrier_file_exists" => bool_type.fn_type(&[pointer], false),
            "destrier_system_seed" | "destrier_now" => self.context.i64_type().fn_type(&[], false),
            "destrier_local_zone" => pointer_return.fn_type(&[], false),
            "destrier_string_code" => self.context.i64_type().fn_type(&[pointer], false),
            "destrier_json_quoted" | "destrier_pack_fields" => {
                pointer_return.fn_type(&[pointer], false)
            }
            "destrier_json_quoted_onto" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_json_tokens" | "destrier_regex_names" => {
                pointer_return.fn_type(&[pointer, pointer], false)
            }
            "destrier_regex_error" => pointer_return.fn_type(&[pointer], false),
            "destrier_url_escape" | "destrier_url_unescape" => {
                pointer_return.fn_type(&[pointer], false)
            }
            "destrier_hash_run" => pointer_return.fn_type(&[pointer; 3], false),
            "destrier_image_run" | "destrier_zip_run" | "destrier_html_run" => {
                pointer_return.fn_type(&[pointer; 2], false)
            }
            "destrier_regex_run" => {
                pointer_return.fn_type(&[pointer, pointer, i64_type, i64_type, pointer], false)
            }
            "destrier_json_build" => pointer_return.fn_type(&[pointer; 7], false),
            "destrier_json_decode" => pointer_return.fn_type(&[pointer; 3], false),
            "destrier_work_apart" => self.context.bool_type().fn_type(&[pointer], false),
            "destrier_work_pack" => pointer_return.fn_type(&[pointer; 2], false),
            "destrier_work_unpack" => pointer_return.fn_type(&[pointer; 3], false),
            "destrier_work_give" => {
                let mut parameters = [pointer; 7];
                parameters[0] = i64_type;
                void.fn_type(&parameters, false)
            }
            "destrier_work_take" => pointer_return.fn_type(&[i64_type, pointer], false),
            "destrier_json_token_position" => {
                self.context.i64_type().fn_type(&[pointer, i64_type], false)
            }
            "destrier_string_of_code" => {
                pointer_return.fn_type(&[self.context.i64_type().into()], false)
            }
            "destrier_limit_check" => void.fn_type(&[], false),
            "destrier_trace_id" => pointer_return.fn_type(&[], false),
            "destrier_server_route" => void.fn_type(&[pointer], false),
            "destrier_trace_span" => pointer_return.fn_type(
                &[
                    pointer,
                    pointer,
                    pointer,
                    pointer,
                    pointer,
                    self.context.i32_type().into(),
                ],
                false,
            ),
            "destrier_network_run" | "destrier_network_coming" => {
                pointer_return.fn_type(&[pointer, pointer, pointer], false)
            }
            "destrier_network_serve" => void.fn_type(&[pointer, pointer, pointer, pointer], false),
            "destrier_measured" => void.fn_type(&[pointer, pointer, pointer], false),
            "destrier_first_finished" => pointer_return.fn_type(
                &[pointer, self.context.i64_type().into(), pointer, pointer],
                false,
            ),
            "destrier_pause" => void.fn_type(&[self.context.i64_type().into()], false),
            "destrier_http" => pointer_return.fn_type(
                &[pointer, pointer, pointer, pointer, i64_type, pointer],
                false,
            ),
            "destrier_http_client" => pointer_return.fn_type(
                &[
                    i64_type, pointer, pointer, pointer, pointer, i64_type, pointer,
                ],
                false,
            ),
            "destrier_http_open" => self.context.i64_type().fn_type(&[], false),
            "destrier_http_stream" => pointer_return.fn_type(
                &[pointer, pointer, pointer, pointer, i64_type, pointer],
                false,
            ),
            "destrier_http_head" | "destrier_piece_lines" => {
                pointer_return.fn_type(&[pointer, pointer], false)
            }
            "destrier_http_download" => pointer_return.fn_type(
                &[
                    pointer, pointer, pointer, pointer, i64_type, pointer, pointer,
                ],
                false,
            ),
            "destrier_http_close" => void.fn_type(&[i64_type], false),
            "destrier_sql_int" | "destrier_sql_float" => {
                bool_type.fn_type(&[pointer, i64_type, pointer], false)
            }
            "destrier_sql_version" => self.context.i64_type().fn_type(&[pointer, pointer], false),
            "destrier_sql_numbered" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_sql_places" => pointer_return.fn_type(&[i64_type, i64_type], false),
            "destrier_sql_text" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_place_keep" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_store_get" => pointer_return.fn_type(&[pointer, i64_type, pointer], false),
            "destrier_store_put" => {
                void.fn_type(&[pointer, i64_type, pointer, pointer, i64_type], false)
            }
            "destrier_store_swap" => bool_type.fn_type(
                &[pointer, i64_type, pointer, pointer, pointer, i64_type],
                false,
            ),
            "destrier_zone_data" => pointer_return.fn_type(&[pointer, pointer, pointer], false),
            "destrier_file_part" => {
                pointer_return.fn_type(&[pointer, i64_type, i64_type, pointer], false)
            }
            "destrier_list_folder" => pointer_return.fn_type(&[pointer, pointer, pointer], false),
            "destrier_sql_run" => pointer_return.fn_type(&[pointer; 9], false),
            "destrier_sql_batch_new" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_sql_batch_get" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_sql_batch_claim" => bool_type.fn_type(&[pointer, i64_type], false),
            "destrier_sql_batch_put" => void.fn_type(&[pointer, i64_type, pointer], false),
            "destrier_server_run" => pointer_return.fn_type(
                &[
                    pointer, i64_type, pointer, pointer, pointer, pointer, pointer, i64_type,
                    pointer, pointer, pointer, pointer,
                ],
                false,
            ),
            "destrier_server_request_text" => pointer_return.fn_type(&[i64_type, i64_type], false),
            "destrier_server_request_connection" => {
                self.context.i64_type().fn_type(&[i64_type], false)
            }
            "destrier_server_request_body" => pointer_return.fn_type(&[i64_type], false),
            "destrier_server_request_headers" => {
                pointer_return.fn_type(&[i64_type, pointer], false)
            }
            "destrier_server_request_attributes" => {
                pointer_return.fn_type(&[i64_type, pointer, pointer], false)
            }
            "destrier_server_request_query" => {
                pointer_return.fn_type(&[i64_type, pointer, pointer], false)
            }
            "destrier_server_reply" => {
                pointer_return.fn_type(&[i64_type, i64_type, pointer, pointer, pointer], false)
            }
            "destrier_graphics_run" => void.fn_type(&[pointer, pointer, pointer], false),
            "destrier_graphics_images" => void.fn_type(&[pointer], false),
            "destrier_graphics_requests" => void.fn_type(&[pointer], false),
            "destrier_sound_kind" | "destrier_sound_shape" => {
                self.context.i64_type().fn_type(&[pointer], false)
            }
            "destrier_ui_kept" => pointer_return.fn_type(&[pointer; 5], false),
            "destrier_ui_target" => self.context.i64_type().fn_type(&[], false),
            "destrier_sound_run" => void.fn_type(&[pointer, pointer, pointer], false),
            "destrier_sound_ready" => pointer_return.fn_type(&[], false),
            "destrier_sound_record" => {
                pointer_return.fn_type(&[self.context.f64_type().into()], false)
            }
            "destrier_sound_encode_wav" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_sound_encode" => {
                pointer_return.fn_type(&[pointer, i64_type, i64_type, i64_type], false)
            }
            "destrier_sound_wait" => void.fn_type(&[pointer], false),
            "destrier_graphics_frame" => {
                let float = self.context.f64_type();
                self.context
                    .i64_type()
                    .fn_type(&[pointer, pointer, float.into(), float.into()], false)
            }
            "destrier_graphics_measure" => {
                let float = self.context.f64_type();
                float.fn_type(
                    &[
                        pointer,
                        pointer,
                        float.into(),
                        float.into(),
                        float.into(),
                        float.into(),
                        self.context.i64_type().into(),
                    ],
                    false,
                )
            }
            "destrier_graphics_pick" => {
                let float = self.context.f64_type();
                self.context.i64_type().fn_type(
                    &[
                        pointer,
                        pointer,
                        float.into(),
                        float.into(),
                        float.into(),
                        float.into(),
                    ],
                    false,
                )
            }
            "destrier_server_publish" | "destrier_browser_next" | "destrier_graphics_next" => {
                void.fn_type(&[pointer, pointer], false)
            }
            "destrier_unpack_fields" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_redis_run" => pointer_return.fn_type(&[pointer; 5], false),
            "destrier_redis_listen" => pointer_return.fn_type(&[pointer; 4], false),
            "destrier_redis_follow" => pointer_return.fn_type(&[pointer; 5], false),
            "destrier_redis_subscribe" => void.fn_type(&[pointer; 5], false),
            "destrier_server_state"
            | "destrier_security_run"
            | "destrier_mail_run"
            | "destrier_update_run"
            | "destrier_metrics_run"
            | "destrier_socket_run"
            | "destrier_log_run" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_socket_messages" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_server_stream" => bool_type.fn_type(&[i64_type, pointer], false),
            "destrier_list_new" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_list_map" | "destrier_generator_map" => {
                pointer_return.fn_type(&[pointer, pointer, pointer, pointer, pointer], false)
            }
            "destrier_list_map_keyed" => pointer_return.fn_type(
                &[
                    pointer,
                    pointer,
                    pointer,
                    pointer,
                    pointer,
                    self.context.i32_type().into(),
                    pointer,
                ],
                false,
            ),
            "destrier_list_filter" | "destrier_generator_filter" => {
                pointer_return.fn_type(&[pointer, pointer, pointer, pointer], false)
            }
            "destrier_list_map_bulk"
            | "destrier_list_map_owned_bulk"
            | "destrier_generator_map_bulk" => pointer_return.fn_type(
                &[pointer, pointer, pointer, pointer, pointer, pointer],
                false,
            ),
            "destrier_list_filter_bulk" | "destrier_list_filter_owned_bulk" => {
                pointer_return.fn_type(&[pointer, pointer, pointer, pointer, pointer], false)
            }
            "destrier_list_count_bulk" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, pointer, pointer, pointer], false),
            "destrier_fold_chunks" => self.context.i64_type().fn_type(&[i64_type, pointer], false),
            "destrier_fold_run" => pointer_return.fn_type(
                &[pointer, i64_type, pointer, pointer, i64_type, pointer],
                false,
            ),
            "destrier_fold_free" => void.fn_type(&[pointer], false),
            "destrier_list_fold" | "destrier_generator_fold" => {
                void.fn_type(&[pointer, pointer, pointer, pointer, pointer], false)
            }
            "destrier_generator_start"
            | "destrier_generator_start_in_order"
            | "destrier_list_generator"
            | "destrier_generator_to_list" => pointer_return.fn_type(&[pointer], false),
            "destrier_iterator_next" => bool_type.fn_type(&[pointer, pointer], false),
            "destrier_same_file" => bool_type.fn_type(&[pointer, pointer], false),
            "destrier_range" => pointer_return.fn_type(&[i64_type, i64_type, i64_type], false),
            "destrier_string_contains"
            | "destrier_string_icontains"
            | "destrier_string_istarts_with"
            | "destrier_string_iends_with"
            | "destrier_string_starts_with"
            | "destrier_string_ends_with" => bool_type.fn_type(&[pointer, pointer], false),
            "destrier_string_index_of"
            | "destrier_compare_int"
            | "destrier_compare_float"
            | "destrier_compare_string" => {
                self.context.i64_type().fn_type(&[pointer, pointer], false)
            }
            "destrier_string_count_lines" | "destrier_string_count_words" => {
                self.context.i64_type().fn_type(&[pointer], false)
            }
            "destrier_string_split" | "destrier_string_replace" => {
                pointer_return.fn_type(&[pointer, pointer, pointer], false)
            }
            "destrier_string_lines"
            | "destrier_string_characters"
            | "destrier_string_words"
            | "destrier_list_append"
            | "destrier_list_append_owned"
            | "destrier_list_append_all"
            | "destrier_list_append_all_owned"
            | "destrier_list_join" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_string_trim"
            | "destrier_string_case"
            | "destrier_string_case_owned"
            | "destrier_string_repeat" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_string_slice" | "destrier_list_slice" => {
                pointer_return.fn_type(&[pointer, i64_type, i64_type], false)
            }
            "destrier_int_power" => self.context.i64_type().fn_type(
                &[
                    self.context.i64_type().into(),
                    self.context.i64_type().into(),
                ],
                false,
            ),
            "destrier_int_clamp" | "destrier_int_absolute" => {
                self.context.i64_type().fn_type(&[i64_type], false)
            }
            "destrier_list_compare" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, pointer], false),
            "destrier_list_extreme_by" => self.context.i64_type().fn_type(
                &[pointer, pointer, pointer, pointer, pointer, i64_type],
                false,
            ),
            "destrier_int_bits" | "destrier_int_shift" => self
                .context
                .i64_type()
                .fn_type(&[i64_type, i64_type, i64_type], false),
            "destrier_int_to_string_in" => pointer_return.fn_type(&[i64_type, i64_type], false),
            "destrier_string_to_int_in" => bool_type.fn_type(&[pointer, i64_type, pointer], false),
            "destrier_bytes_from_int" => {
                pointer_return.fn_type(&[i64_type, i64_type, i64_type], false)
            }
            "destrier_bytes_to_int" => self.context.i64_type().fn_type(&[pointer, i64_type], false),
            "destrier_bytes_join" => pointer_return.fn_type(&[pointer], false),
            "destrier_int_pick" => self
                .context
                .i64_type()
                .fn_type(&[i64_type, i64_type, i64_type], false),
            "destrier_float_math" => self
                .context
                .f64_type()
                .fn_type(&[f64_type, i64_type], false),
            "destrier_float_power" | "destrier_float_arc_tangent2" => self
                .context
                .f64_type()
                .fn_type(&[f64_type, f64_type], false),
            "destrier_float_pick" => self
                .context
                .f64_type()
                .fn_type(&[f64_type, f64_type, i64_type], false),
            "destrier_list_last_reversed" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_list_reversed" => pointer_return.fn_type(&[pointer], false),
            "destrier_list_equal" | "destrier_map_equal" => {
                bool_type.fn_type(&[pointer, pointer, pointer], false)
            }
            "destrier_list_index_of" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, pointer], false),
            "destrier_list_search" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, pointer, i64_type], false),
            "destrier_generator_search" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, pointer, i64_type, pointer], false),
            "destrier_list_flatten" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_list_sorted" => pointer_return.fn_type(&[pointer, pointer, i64_type], false),
            "destrier_list_sorted_by" => pointer_return.fn_type(
                &[
                    pointer, pointer, pointer, pointer, pointer, i64_type, i64_type,
                ],
                false,
            ),
            "destrier_string_pad" => {
                pointer_return.fn_type(&[pointer, i64_type, pointer, i64_type], false)
            }
            "destrier_float_to_string_with" => pointer_return.fn_type(&[f64_type, i64_type], false),
            "destrier_float_to_short" => pointer_return.fn_type(&[f64_type, i64_type], false),
            "destrier_list_builder_new" | "destrier_list_builder_finish" => {
                pointer_return.fn_type(&[pointer], false)
            }
            "destrier_list_builder_add" => void.fn_type(&[pointer, pointer], false),
            "destrier_list_with_index" => {
                pointer_return.fn_type(&[pointer, pointer, pointer], false)
            }
            "destrier_give_up_field" => void.fn_type(&[pointer, i64_type], false),
            "destrier_list_group_by" => {
                pointer_return.fn_type(&[pointer, pointer, pointer, pointer], false)
            }
            "destrier_zip" => pointer_return.fn_type(
                &[pointer, i64_type, pointer, i64_type, pointer, pointer],
                false,
            ),
            "destrier_list_present" => {
                pointer_return.fn_type(&[pointer, pointer, pointer, i64_type, pointer], false)
            }
            "destrier_list_extreme" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, i64_type], false),
            "destrier_map_new" => pointer_return.fn_type(&[pointer, pointer, pointer], false),
            "destrier_map_length" => self.context.i64_type().fn_type(&[pointer], false),
            "destrier_map_find"
            | "destrier_map_find_tracked"
            | "destrier_map_without"
            | "destrier_map_without_owned"
            | "destrier_map_with_all" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_packed_key" => self
                .context
                .i64_type()
                .fn_type(&[pointer, pointer, pointer], false),
            "destrier_map_found" => {
                pointer_return.fn_type(&[pointer, pointer, i64_type, bool_type.into()], false)
            }
            "destrier_map_with"
            | "destrier_map_with_owned"
            | "destrier_map_from_list"
            | "destrier_map_from_generator"
            | "destrier_map_from_lists" => {
                pointer_return.fn_type(&[pointer, pointer, pointer], false)
            }
            "destrier_map_list" => pointer_return.fn_type(&[pointer, i64_type], false),
            "destrier_string_quote" => pointer_return.fn_type(&[pointer], false),
            "destrier_list_text" => pointer_return.fn_type(&[pointer, pointer], false),
            "destrier_map_text" => pointer_return.fn_type(&[pointer, pointer, pointer], false),
            "destrier_map_filter_keys" => {
                pointer_return.fn_type(&[pointer, pointer, i64_type], false)
            }
            "destrier_map_entries" => pointer_return.fn_type(&[pointer, pointer, pointer], false),
            "destrier_map_cursor" => pointer_return.fn_type(&[pointer], false),
            "destrier_map_cursor_next" => bool_type.fn_type(&[pointer, pointer, pointer], false),
            "destrier_list_zip" => {
                pointer_return.fn_type(&[pointer, pointer, pointer, pointer], false)
            }
            "destrier_compare_bool" => self.context.i64_type().fn_type(&[pointer, pointer], false),
            "destrier_panic" => void.fn_type(&[pointer, pointer], false),
            "destrier_expect_failed" => void.fn_type(&[pointer, pointer, pointer], false),
            "destrier_list_sum_int" => self.context.i64_type().fn_type(&[pointer], false),
            "destrier_list_sum_float" => self.context.f64_type().fn_type(&[pointer], false),
            other => panic!("unknown runtime function `{other}`"),
        };
        let function = self.module.add_function(name, function_type, None);
        if matches!(
            name,
            "destrier_panic" | "destrier_panic_text" | "destrier_script_failed" | "destrier_exit"
        ) {
            let noreturn = inkwell::attributes::Attribute::get_named_enum_kind_id("noreturn");
            function.add_attribute(
                inkwell::attributes::AttributeLoc::Function,
                self.context.create_enum_attribute(noreturn, 0),
            );
        }
        if name == "destrier_split_wanted" {
            // Called only while some thread is idle: keep the code around
            // the call out of the way of the plain path.
            let cold = inkwell::attributes::Attribute::get_named_enum_kind_id("cold");
            function.add_attribute(
                inkwell::attributes::AttributeLoc::Function,
                self.context.create_enum_attribute(cold, 0),
            );
        }
        function
    }

    fn call_runtime(
        &self,
        name: &str,
        arguments: &[BasicValueEnum<'ctx>],
    ) -> Result<Option<BasicValueEnum<'ctx>>> {
        let function = self.runtime(name);
        let arguments: Vec<_> = arguments
            .iter()
            .map(|argument| (*argument).into())
            .collect();
        let call = self.builder.build_call(function, &arguments, "")?;
        Ok(call.try_as_basic_value().basic())
    }

    fn call_runtime_value(
        &self,
        name: &str,
        arguments: &[BasicValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>> {
        Ok(self
            .call_runtime(name, arguments)?
            .expect("runtime function returns a value"))
    }

    fn c_string(&self, text: &str) -> Result<PointerValue<'ctx>> {
        Ok(self
            .builder
            .build_global_string_ptr(text, "message")?
            .as_pointer_value())
    }

    /// A string literal: a constant `String` object that is never freed.
    fn string_literal(&mut self, text: &str) -> PointerValue<'ctx> {
        if let Some(pointer) = self.strings.get(text) {
            return *pointer;
        }
        let i64_type = self.context.i64_type();
        let bytes = self.context.const_string(text.as_bytes(), true);
        let value = self.context.const_struct(
            &[
                i64_type.const_int(-1i64 as u64, true).into(),
                self.null().into(),
                i64_type.const_int(text.len() as u64, false).into(),
                bytes.into(),
            ],
            false,
        );
        let name = self.fresh("string");
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        let pointer = global.as_pointer_value();
        self.strings.insert(text.to_string(), pointer);
        pointer
    }

    /// An object whose fields are all constants (`Style()`, `Pair(1, "a")`):
    /// one constant that every evaluation gives, never counted or freed, as
    /// a string literal is. Nothing can tell it from a new one, since values
    /// never change (what changes an object in place first checks that its
    /// count is one). `fields` are those after the header.
    fn constant_object(
        &mut self,
        layout: StructType<'ctx>,
        fields: &[BasicValueEnum<'ctx>],
    ) -> PointerValue<'ctx> {
        let count = self.context.i64_type().const_int(-1i64 as u64, true);
        let mut values: Vec<BasicValueEnum<'ctx>> = vec![count.into(), self.null().into()];
        values.extend_from_slice(fields);
        let value = if layout.get_name().is_some() {
            layout.const_named_struct(&values)
        } else {
            self.context.const_struct(&values, layout.is_packed())
        };
        // LLVM keeps one copy of equal constants, so equal objects are one.
        if let Some(pointer) = self.constant_objects.get(&value) {
            return *pointer;
        }
        let name = self.fresh("object");
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        let pointer = global.as_pointer_value();
        self.constant_objects.insert(value, pointer);
        pointer
    }

    /// Bytes kept in the program as an immortal constant (`asset`).
    fn bytes_literal(&mut self, bytes: &[u8]) -> PointerValue<'ctx> {
        let i64_type = self.context.i64_type();
        let data = self.context.const_string(bytes, true);
        let value = self.context.const_struct(
            &[
                i64_type.const_int(-1i64 as u64, true).into(),
                self.null().into(),
                i64_type.const_int(bytes.len() as u64, false).into(),
                data.into(),
            ],
            false,
        );
        let name = self.fresh("asset");
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global.as_pointer_value()
    }

    /// Hands the runtime the string literals longer than 8 bytes, so that
    /// maps store these literals in place of equal keys (collections.c,
    /// "Interned keys").
    fn intern_literals(&mut self) -> Result<()> {
        let mut long: Vec<(&String, &PointerValue<'ctx>)> = self
            .strings
            .iter()
            .filter(|(text, _)| text.len() > 8)
            .collect();
        if long.is_empty() {
            return Ok(());
        }
        long.sort_by(|a, b| a.0.cmp(b.0));
        let pointer = self.pointer_type();
        let values: Vec<PointerValue<'ctx>> = long.iter().map(|(_, value)| **value).collect();
        let array = pointer.const_array(&values);
        let global = self
            .module
            .add_global(array.get_type(), None, "destrier.literals");
        global.set_initializer(&array);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        let count = self
            .context
            .i64_type()
            .const_int(values.len() as u64, false);
        self.call_runtime(
            "destrier_intern_literals",
            &[global.as_pointer_value().into(), count.into()],
        )?;
        Ok(())
    }

    /// Allocates a heap object of the given layout, with its count at one.
    fn allocate(
        &mut self,
        layout: StructType<'ctx>,
        drop: Option<FunctionValue<'ctx>>,
    ) -> Result<PointerValue<'ctx>> {
        let size = layout.size_of().expect("sized struct");
        let drop = match drop {
            Some(function) => function.as_global_value().as_pointer_value(),
            None => self.null(),
        };
        Ok(self
            .call_runtime_value("destrier_allocate", &[size.into(), drop.into()])?
            .into_pointer_value())
    }

    fn load_field(
        &self,
        layout: StructType<'ctx>,
        object: PointerValue<'ctx>,
        index: u32,
    ) -> Result<BasicValueEnum<'ctx>> {
        let field_type = layout.get_field_type_at_index(index).expect("field exists");
        let pointer = self.builder.build_struct_gep(layout, object, index, "")?;
        Ok(self.builder.build_load(field_type, pointer, "")?)
    }

    fn store_field(
        &self,
        layout: StructType<'ctx>,
        object: PointerValue<'ctx>,
        index: u32,
        value: BasicValueEnum<'ctx>,
    ) -> Result<()> {
        let pointer = self.builder.build_struct_gep(layout, object, index, "")?;
        self.builder.build_store(pointer, value)?;
        Ok(())
    }

    // ----- Type information for the runtime ---------------------------------

    /// `{ i64 size, ptr retain, ptr release }` for one type, used by lists
    /// and generators.
    fn type_info(&mut self, ty: &CType) -> Result<PointerValue<'ctx>> {
        if let Some(global) = self.type_infos.get(ty) {
            return Ok(global.as_pointer_value());
        }
        let llvm = self.llvm_type(ty);
        let size = llvm.size_of().expect("sized type");
        let one_object = matches!(
            ty,
            CType::String
                | CType::Bytes
                | CType::List(_)
                | CType::Generator(_)
                | CType::Map(_, _)
                | CType::Set(_)
                | CType::Class(_)
                | CType::Function(_)
        );
        let (retain, release) = if one_object {
            // The runtime's own, which it recognizes (`list_drop`).
            (
                self.runtime("destrier_retain_slot")
                    .as_global_value()
                    .as_pointer_value(),
                self.runtime("destrier_release_slot")
                    .as_global_value()
                    .as_pointer_value(),
            )
        } else if *ty == CType::Int {
            // Also the runtime's own: a list of Ints is dropped with a test
            // of each word, no call.
            (
                self.runtime("destrier_retain_int_slot")
                    .as_global_value()
                    .as_pointer_value(),
                self.runtime("destrier_release_int_slot")
                    .as_global_value()
                    .as_pointer_value(),
            )
        } else if ty.is_counted() {
            let retain = self.value_helper(ty, true)?;
            let release = self.value_helper(ty, false)?;
            (
                retain.as_global_value().as_pointer_value(),
                release.as_global_value().as_pointer_value(),
            )
        } else {
            (self.null(), self.null())
        };
        // The fields a map keeps of a class key (`TypeInfo` in the runtime).
        let i64_type = self.context.i64_type();
        let mut leading = [i64_type.const_zero(); 3];
        if let CType::Class(instance) = ty
            && let Some((first, second, whole)) = self.leading_fields(ty)
        {
            let layout = self.instances[*instance].llvm;
            let i32_type = self.context.i32_type();
            let offset = |index: usize| {
                let path = [
                    i32_type.const_zero(),
                    i32_type.const_int(index as u64 + 2, false),
                ];
                // SAFETY: only the offset of the field is taken.
                unsafe { self.null().const_in_bounds_gep(layout, &path) }.const_to_int(i64_type)
            };
            leading[0] = offset(first);
            if let Some(second) = second {
                leading[1] = offset(second);
            }
            leading[2] = i64_type.const_int(u64::from(whole), false);
        }
        let value = self.context.const_struct(
            &[
                size.into(),
                retain.into(),
                release.into(),
                leading[0].into(),
                leading[1].into(),
                leading[2].into(),
            ],
            false,
        );
        let name = self.fresh("type");
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        self.type_infos.insert(ty.clone(), global);
        Ok(global.as_pointer_value())
    }

    /// `void retain(ptr value)` or `release`, for a value stored in memory.
    fn value_helper(&mut self, ty: &CType, retain: bool) -> Result<FunctionValue<'ctx>> {
        let name = self.fresh(if retain { "retain" } else { "release" });
        let function_type = self
            .context
            .void_type()
            .fn_type(&[self.pointer_type().into()], false);
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let saved = self.builder.get_insert_block();
        let entry = self.context.append_basic_block(function, "entry");
        self.builder.position_at_end(entry);
        let pointer = function
            .get_nth_param(0)
            .expect("parameter")
            .into_pointer_value();
        let value = self.builder.build_load(self.llvm_type(ty), pointer, "")?;
        if retain {
            self.retain(value, ty)?;
        } else {
            self.release(value, ty)?;
        }
        self.builder.build_return(None)?;
        if let Some(block) = saved {
            self.builder.position_at_end(block);
        }
        Ok(function)
    }

    /// The adapter through which the runtime calls a function value: it moves
    /// the arguments out of the given slots and stores the result.
    fn adapter(&mut self, function_type: &Rc<FunctionType>) -> Result<FunctionValue<'ctx>> {
        if let Some(adapter) = self.adapters.get(function_type) {
            return Ok(*adapter);
        }
        let count = function_type.parameters.len();
        let pointer = self.pointer_type();
        let parameters: Vec<BasicMetadataTypeEnum> = vec![pointer.into(); count + 2];
        let adapter_type = self.context.void_type().fn_type(&parameters, false);
        let name = self.fresh("adapter");
        let adapter = self
            .module
            .add_function(&name, adapter_type, Some(Linkage::Private));
        let saved = self.builder.get_insert_block();
        let entry = self.context.append_basic_block(adapter, "entry");
        self.builder.position_at_end(entry);
        let closure = adapter
            .get_nth_param(0)
            .expect("closure")
            .into_pointer_value();
        let mut arguments: Vec<BasicValueEnum<'ctx>> = Vec::new();
        for (index, ty) in function_type.parameters.iter().enumerate() {
            let slot = adapter
                .get_nth_param(index as u32 + 1)
                .expect("argument")
                .into_pointer_value();
            arguments.push(self.builder.build_load(self.llvm_type(ty), slot, "")?);
        }
        let result = self.call_closure(closure, function_type, &arguments)?;
        let out = adapter
            .get_nth_param(count as u32 + 1)
            .expect("result")
            .into_pointer_value();
        self.builder.build_store(out, result)?;
        self.builder.build_return(None)?;
        if let Some(block) = saved {
            self.builder.position_at_end(block);
        }
        self.adapters.insert(function_type.clone(), adapter);
        Ok(adapter)
    }

    /// Calls a function value. The closure is borrowed; the arguments are
    /// moved in.
    fn call_closure(
        &mut self,
        closure: PointerValue<'ctx>,
        function_type: &FunctionType,
        arguments: &[BasicValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>> {
        self.call_closure_code(closure, None, function_type, arguments)
    }

    /// Calls a function value whose code is `code`, when it is known: LLVM
    /// then sees the function and can inline it.
    fn call_closure_code(
        &mut self,
        closure: PointerValue<'ctx>,
        code: Option<FunctionValue<'ctx>>,
        function_type: &FunctionType,
        arguments: &[BasicValueEnum<'ctx>],
    ) -> Result<BasicValueEnum<'ctx>> {
        let code = match code {
            Some(code) => code.as_global_value().as_pointer_value(),
            None => {
                let layout = self.closure_struct(&[]);
                self.load_field(layout, closure, 2)?.into_pointer_value()
            }
        };
        let llvm_type =
            self.function_llvm_type(&function_type.parameters, &function_type.return_type, true);
        let mut llvm_arguments: Vec<inkwell::values::BasicMetadataValueEnum> = vec![closure.into()];
        llvm_arguments.extend(
            arguments
                .iter()
                .map(|argument| inkwell::values::BasicMetadataValueEnum::from(*argument)),
        );
        let call = self
            .builder
            .build_indirect_call(llvm_type, code, &llvm_arguments, "")?;
        call.set_call_convention(FAST_CALL);
        Ok(call
            .try_as_basic_value()
            .basic()
            .expect("functions return a value"))
    }

    /// A function with its own entry block, compiled while another function
    /// is in progress. Returns the builder to where it was afterwards.
    fn with_function<T>(
        &mut self,
        function: FunctionValue<'ctx>,
        returns: Returns,
        body: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<(T, FunctionState<'ctx>)> {
        let saved = self.builder.get_insert_block();
        self.begin_function(function, returns);
        let result = body(self);
        let state = self.end_function();
        if let Some(block) = saved {
            self.builder.position_at_end(block);
        }
        Ok((result?, state))
    }

    // ----- Concrete types from declared types --------------------------------

    /// The concrete type of a declared type, when it does not depend on what
    /// is passed (no shapes in it).
    fn concretize(&mut self, ty: &Type) -> Option<CType> {
        Some(match ty {
            Type::Int => CType::Int,
            Type::Float => CType::Float,
            Type::Bool => CType::Bool,
            Type::String => CType::String,
            Type::Bytes => CType::Bytes,
            Type::Unit => CType::Unit,
            Type::List(element) => CType::List(Rc::new(self.concretize(element)?)),
            Type::Generator(element) => CType::Generator(Rc::new(self.concretize(element)?)),
            Type::Set(element) => {
                let element = self.concretize(element)?;
                CType::Set(Rc::new(self.key_of(element)))
            }
            Type::Map(key, value) => {
                let key = self.concretize(key)?;
                CType::Map(Rc::new(self.key_of(key)), Rc::new(self.concretize(value)?))
            }
            Type::Optional(inner) => CType::optional(self.concretize(inner)?),
            Type::Fallible(success, error) => {
                CType::fallible(self.concretize(success)?, self.concretize(error)?)
            }
            Type::Class(id) => match self.checked.types.class_arguments(*id) {
                None => CType::Class(self.default_instance(*id)?),
                Some((template, arguments)) => {
                    let mut concrete = Vec::new();
                    for argument in &arguments {
                        concrete.push(self.concretize(argument)?);
                    }
                    let instance = self.generic_instance(template, concrete)?;
                    if !self.checked.types.is_generic(ty) {
                        self.instance_classes.entry(instance).or_insert(*id);
                    }
                    CType::Class(instance)
                }
            },
            Type::Enum(id) => {
                let shape = self.checked.types.enum_shape(ty);
                let Some((template, arguments)) = self.checked.types.enum_arguments(*id) else {
                    // Its own concrete type, even when another enum has the
                    // same shape (no fields shared by every variant, say):
                    // its methods are found by it.
                    return self
                        .dynamic_for_enum(&shape, *id, Vec::new())
                        .map(CType::Dynamic);
                };
                let mut bindings = Vec::new();
                let parameters = self.checked.types.enums[template].type_parameters.clone();
                for (parameter, argument) in parameters.iter().zip(&arguments) {
                    bindings.push((parameter.name.clone(), self.concretize(argument)?));
                }
                return self
                    .dynamic_for_enum(&shape, template, bindings)
                    .map(CType::Dynamic);
            }
            Type::Shape(shape) => {
                // A function type is a shape with only `call`; any other
                // shape is a value of any class that fits it.
                if !shape.fields.is_empty()
                    || shape.methods.len() != 1
                    || shape.methods[0].name != "call"
                {
                    return self.dynamic_for(shape).map(CType::Dynamic);
                }
                CType::Function(Rc::new(self.concretize_signature(&shape.methods[0])?))
            }
            Type::Function(signature) => {
                CType::Function(Rc::new(self.concretize_signature(signature)?))
            }
            Type::Parameter(parameter) => return self.type_argument(parameter),
            Type::None => CType::None,
            Type::Never => CType::Never,
            Type::Error => return None,
        })
    }

    fn concretize_signature(&mut self, signature: &Signature) -> Option<FunctionType> {
        let mut parameters = Vec::new();
        for (_, ty) in &signature.parameters {
            parameters.push(self.concretize(ty)?);
        }
        Some(FunctionType {
            parameters,
            return_type: self.concretize(&signature.return_type)?,
        })
    }

    /// The concrete type for a value of type `actual` stored where `declared`
    /// is expected: the declared structure (optional, failure) around the
    /// actual class.
    fn adapt(&mut self, declared: &Type, actual: &CType, span: Span) -> Result<CType> {
        let missing = |this: &Self| {
            CodegenError::new(
                format!(
                    "code generation cannot pick a concrete type for `{}` from a `{}`",
                    this.checked.types.display(declared),
                    this.describe(actual)
                ),
                span,
            )
            .with_help("give the value a concrete type, such as a class, where it is created")
        };
        Ok(match declared {
            Type::Optional(inner) => match actual {
                CType::None | CType::Never => match self.concretize(inner) {
                    Some(inner) => CType::optional(inner),
                    None => return Err(missing(self)),
                },
                CType::Optional(actual_inner) => {
                    CType::optional(self.adapt(inner, actual_inner, span)?)
                }
                _ => CType::optional(self.adapt(inner, actual, span)?),
            },
            Type::Fallible(success, error) => match actual {
                CType::Fallible(actual_success, actual_error) => CType::fallible(
                    self.adapt(success, actual_success, span)?,
                    self.adapt(error, actual_error, span)?,
                ),
                _ => {
                    let error = match self.concretize(error) {
                        Some(error) => error,
                        None => return Err(missing(self)),
                    };
                    CType::fallible(self.adapt(success, actual, span)?, error)
                }
            },
            Type::List(element) => match actual {
                CType::List(actual_element) if **actual_element != CType::Never => {
                    let adapted = self.adapt(element, actual_element, span)?;
                    let adapted = self.widen_item(element, adapted);
                    let target = CType::List(Rc::new(adapted.clone()));
                    // `convert` copies the items: `[none]` where a
                    // `List<String?>` goes.
                    if !self.list_items_convert(actual_element, &adapted) {
                        return Err(self.unsupported_conversion(actual, &target, span));
                    }
                    target
                }
                _ => match self.concretize(declared) {
                    Some(ty) => ty,
                    // An empty list passed for a parameter of a generic
                    // function that nothing else pins down: the function's
                    // copy takes it as it is (`type_bindings`).
                    None if *actual == CType::List(Rc::new(CType::Never)) => actual.clone(),
                    None => return Err(missing(self)),
                },
            },
            // An empty map or set (`goal(Map())`) is one of the declared type.
            Type::Map(..) | Type::Set(_) if matches!(actual, CType::Map(key, _) | CType::Set(key) if **key == CType::Never) => {
                self.concretize(declared).unwrap_or_else(|| actual.clone())
            }
            Type::Map(_, element) => match actual {
                CType::Map(key, actual_element) => CType::Map(
                    key.clone(),
                    Rc::new(self.widen_item(element, (**actual_element).clone())),
                ),
                _ => actual.clone(),
            },
            Type::Generator(_) => match actual {
                CType::Generator(actual_element) if **actual_element != CType::Never => {
                    actual.clone()
                }
                _ => match self.concretize(declared) {
                    Some(ty) => ty,
                    None => return Err(missing(self)),
                },
            },
            // A variant passed for a type parameter the call's type binds
            // to its enum: `on_click(Msg.Increment)` is an `Attribute<Msg>`.
            Type::Parameter(parameter)
                if matches!(actual, CType::Class(_))
                    && matches!(self.type_argument(parameter), Some(CType::Dynamic(_))) =>
            {
                self.type_argument(parameter).expect("bound")
            }
            Type::Class(_) | Type::Shape(_) | Type::Function(_) => match actual {
                CType::Never | CType::None => match self.concretize(declared) {
                    Some(ty) => ty,
                    None => return Err(missing(self)),
                },
                _ => actual.clone(),
            },
            _ => match actual {
                CType::Never => self.concretize(declared).ok_or_else(|| missing(self))?,
                _ => actual.clone(),
            },
        })
    }

    /// The concrete type of the keys of a map, or of the items of a set,
    /// made with one of type `ty`: a variant is a value of its enum there
    /// (see `Types::key_of`).
    pub(super) fn key_of(&mut self, ty: CType) -> CType {
        match &ty {
            CType::Class(instance) if self.is_pair_instance(*instance) => {
                let template = match self.checked.types.class_arguments(self.class_of(*instance)) {
                    Some((template, _)) => template,
                    None => self.class_of(*instance),
                };
                let fields = self.instances[*instance].fields.clone();
                let keys: Vec<CType> = fields
                    .iter()
                    .map(|field| self.key_of(field.clone()))
                    .collect();
                if keys == fields {
                    return ty;
                }
                self.generic_instance(template, keys)
                    .map_or(ty, CType::Class)
            }
            CType::Class(instance) => {
                let own = Type::Class(self.class_of(*instance));
                match self.checked.types.enum_of(&own) {
                    Some(id) => self.concretize(&Type::Enum(id)).unwrap_or(ty),
                    None => ty,
                }
            }
            CType::List(item) => CType::List(Rc::new(self.key_of((**item).clone()))),
            CType::Optional(inner) => CType::optional(self.key_of((**inner).clone())),
            _ => ty,
        }
    }

    /// The concrete type of a collection's items declared as `declared`,
    /// when those given are `actual`: items that are all of one variant are
    /// values of their enum, since the function may add others to them.
    fn widen_item(&mut self, declared: &Type, actual: CType) -> CType {
        match (declared, &actual) {
            (Type::Enum(_), CType::Class(_)) => self.concretize(declared).unwrap_or(actual),
            (Type::Optional(inner), CType::Optional(given)) => {
                CType::optional(self.widen_item(inner, (**given).clone()))
            }
            _ => actual,
        }
    }

    /// The concrete type of a field of a new object of `class`, given a value
    /// of type `actual`. A copy of a class for its fields' exact classes is
    /// not made inside a copy of the same class: `Node(Node(Leaf()))` holds
    /// the declared type in the outer one, a shape or an enum. Otherwise a
    /// function that wraps what it is given and calls itself with it
    /// (`build(count - 1, Tree.Node(tree))`) would need one copy for each
    /// depth, without end.
    fn widen_nested(&mut self, class: ClassId, declared: &Type, actual: CType) -> CType {
        if !self.holds_copy_of(&actual, class, &mut Vec::new()) {
            return actual;
        }
        self.concretize(declared).unwrap_or(actual)
    }

    /// Whether values of a type hold, however deep, an object of `class` in a
    /// copy made for the exact classes of its fields.
    fn holds_copy_of(&self, ty: &CType, class: ClassId, seen: &mut Vec<InstanceId>) -> bool {
        match ty {
            CType::List(inner)
            | CType::Generator(inner)
            | CType::Set(inner)
            | CType::Optional(inner) => self.holds_copy_of(inner, class, seen),
            CType::Map(key, value) | CType::Fallible(key, value) => {
                self.holds_copy_of(key, class, seen) || self.holds_copy_of(value, class, seen)
            }
            CType::Class(instance) => {
                let own = self.class_of(*instance);
                if seen.contains(instance)
                    || self.default_instances.get(&own) == Some(&Some(*instance))
                {
                    return false;
                }
                seen.push(*instance);
                own == class
                    || (self.instances[*instance].fields.iter())
                        .any(|field| self.holds_copy_of(field, class, seen))
            }
            _ => false,
        }
    }

    // ----- Classes -----------------------------------------------------------

    /// The instance of a class whose declared field types are all concrete.
    fn default_instance(&mut self, class: ClassId) -> Option<InstanceId> {
        if let Some(instance) = self.default_instances.get(&class) {
            return *instance;
        }
        // Reserve the instance first, so recursive classes refer to it.
        let id = self.instances.len();
        let name = format!("class.{}", self.checked.types.classes[class].name);
        let llvm = self.context.opaque_struct_type(&name);
        self.instances.push(ClassInstance {
            class,
            fields: Vec::new(),
            llvm,
            drop: None,
        });
        self.default_instances.insert(class, Some(id));
        let declared: Vec<Type> = self.checked.types.classes[class]
            .fields
            .iter()
            .map(|(_, ty)| ty.clone())
            .collect();
        let mut fields = Vec::new();
        for ty in &declared {
            match self.concretize(ty) {
                Some(field) => fields.push(field),
                None => {
                    self.default_instances.insert(class, None);
                    return None;
                }
            }
        }
        // An instance with these exact fields may already exist, made by a
        // constructor before the default was asked for. Use it, so that the
        // class has one copy for these fields. The reserved id is new, so
        // no existing key can refer to it.
        if let Some(&existing) = self.instance_keys.get(&(class, fields.clone())) {
            self.default_instances.insert(class, Some(existing));
            self.finish_instance(id, fields);
            return Some(existing);
        }
        self.finish_instance(id, fields);
        Some(id)
    }

    /// The instance of a generic class for concrete type arguments: its
    /// fields with the arguments put in.
    fn generic_instance(&mut self, template: ClassId, arguments: Vec<CType>) -> Option<InstanceId> {
        let key = (template, arguments.clone());
        if let Some(instance) = self.generic_instances.get(&key) {
            return *instance;
        }
        // Reserve the instance first, so recursive classes refer to it.
        let id = self.instances.len();
        let name = format!("class.{}", self.checked.types.classes[template].name);
        let llvm = self.context.opaque_struct_type(&name);
        self.instances.push(ClassInstance {
            class: template,
            fields: Vec::new(),
            llvm,
            drop: None,
        });
        self.generic_instances.insert(key.clone(), Some(id));
        let bindings: Vec<(String, CType)> = self.checked.types.classes[template]
            .type_parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .zip(arguments)
            .collect();
        self.instance_arguments.insert(id, bindings.clone());
        let declared: Vec<Type> = self.checked.types.classes[template]
            .fields
            .iter()
            .map(|(_, ty)| ty.clone())
            .collect();
        self.type_arguments.push(bindings);
        let mut fields = Vec::new();
        let mut complete = true;
        for ty in &declared {
            match self.concretize(ty) {
                Some(field) => fields.push(field),
                None => {
                    complete = false;
                    break;
                }
            }
        }
        self.type_arguments.pop();
        if !complete {
            self.generic_instances.insert(key, None);
            return None;
        }
        // A constructor may already have made an instance with these
        // fields: use it, so the class has one copy for them.
        if let Some(&existing) = self.instance_keys.get(&(template, fields.clone())) {
            self.generic_instances.insert(key, Some(existing));
            let bindings = self.instance_arguments[&id].clone();
            self.instance_arguments.entry(existing).or_insert(bindings);
            self.finish_instance(id, fields);
            return Some(existing);
        }
        self.instance_keys.insert((template, fields.clone()), id);
        self.finish_instance(id, fields);
        Some(id)
    }

    /// What the type parameters of an instance's class stand for, read
    /// from its concrete fields.
    pub(super) fn instance_type_arguments(&self, instance: InstanceId) -> Vec<(String, CType)> {
        if let Some(bindings) = self.instance_arguments.get(&instance) {
            return bindings.clone();
        }
        // Made from field values alone: read the parameters off the fields
        // that are a parameter themselves (never through a class, which
        // could be this one again).
        let class = self.class_of(instance);
        let mut bindings = Vec::new();
        let fields = &self.instances[instance].fields;
        for ((_, declared), actual) in self.checked.types.classes[class].fields.iter().zip(fields) {
            if let Type::Parameter(parameter) = declared
                && !bindings.iter().any(|(name, _)| *name == parameter.name)
            {
                bindings.push((parameter.name.clone(), actual.clone()));
            }
        }
        bindings
    }

    /// The checker's type for values of an instance: for a generic class,
    /// the filled-in class such as `Box<Int>`.
    fn instance_type(&self, instance: InstanceId) -> Type {
        Type::Class(
            self.instance_classes
                .get(&instance)
                .copied()
                .unwrap_or_else(|| self.class_of(instance)),
        )
    }

    /// The instance objects of `class` have inside a shape value: the
    /// default one, or for a variant of a generic enum the one for the
    /// enum's type arguments.
    fn shape_value_instance(&mut self, class: ClassId, shape: usize) -> Option<InstanceId> {
        if self.checked.types.classes[class].type_parameters.is_empty() {
            return self.default_instance(class);
        }
        let bindings = self.dynamic_arguments.get(&shape)?.clone();
        self.type_arguments.push(bindings);
        let instance = self.concretize(&Type::Class(class));
        self.type_arguments.pop();
        match instance? {
            CType::Class(instance) => Some(instance),
            _ => None,
        }
    }

    /// The instance of a class for the given concrete field types.
    fn instance(&mut self, class: ClassId, fields: Vec<CType>) -> InstanceId {
        if let Some(Some(default)) = self.default_instances.get(&class)
            && self.instances[*default].fields == fields
        {
            return *default;
        }
        if let Some(id) = self.instance_keys.get(&(class, fields.clone())) {
            return *id;
        }
        let id = self.instances.len();
        let name = format!("class.{}", self.checked.types.classes[class].name);
        let llvm = self.context.opaque_struct_type(&name);
        self.instances.push(ClassInstance {
            class,
            fields: Vec::new(),
            llvm,
            drop: None,
        });
        self.instance_keys.insert((class, fields.clone()), id);
        self.finish_instance(id, fields);
        id
    }

    fn finish_instance(&mut self, id: InstanceId, fields: Vec<CType>) {
        let [count, drop] = self.header_types();
        let mut body = vec![count, drop];
        body.extend(fields.iter().map(|ty| self.llvm_type(ty)));
        self.instances[id].llvm.set_body(&body, false);
        self.instances[id].fields = fields.clone();
        if let Some(class) = self
            .default_instances
            .get(&self.instances[id].class)
            .copied()
            .flatten()
            && class == id
        {
            self.instance_keys
                .insert((self.instances[id].class, fields.clone()), id);
        }
        if fields.iter().any(CType::is_counted) {
            let name = format!(
                "drop.{}",
                self.checked.types.classes[self.instances[id].class].name
            );
            let function_type = self
                .context
                .void_type()
                .fn_type(&[self.pointer_type().into()], false);
            let function = self
                .module
                .add_function(&name, function_type, Some(Linkage::Private));
            self.instances[id].drop = Some(function);
            let saved = self.builder.get_insert_block();
            let entry = self.context.append_basic_block(function, "entry");
            self.builder.position_at_end(entry);
            let object = function
                .get_nth_param(0)
                .expect("object")
                .into_pointer_value();
            let layout = self.instances[id].llvm;
            for (index, ty) in fields.iter().enumerate() {
                if ty.is_counted() {
                    let value = self
                        .load_field(layout, object, index as u32 + 2)
                        .expect("field");
                    self.release(value, ty).expect("release");
                }
            }
            self.builder.build_return(None).expect("return");
            if let Some(block) = saved {
                self.builder.position_at_end(block);
            }
        }
    }

    fn class_of(&self, instance: InstanceId) -> ClassId {
        self.instances[instance].class
    }

    fn field_index(&self, instance: InstanceId, name: &str) -> Option<usize> {
        let class = self.class_of(instance);
        self.checked.types.classes[class]
            .fields
            .iter()
            .position(|(field, _)| field == name)
    }

    /// The method of a class by name, as a callable. A helper for default
    /// values is that of the class it was written for, whatever class the
    /// value is of.
    fn method(&self, class: ClassId, name: &str) -> Option<Callable> {
        let class = match crate::defaults::method_helper_owner(name) {
            Some(owner) => *self.class_names.get(owner)?,
            None => class,
        };
        let item = self.class_items[class]?;
        item.methods
            .iter()
            .position(|method| method.name.name == name)
            .map(|index| {
                let has_self = item.methods[index]
                    .parameters
                    .iter()
                    .any(|parameter| matches!(parameter, Parameter::SelfParameter(_)));
                Callable::Method {
                    class,
                    index,
                    has_self,
                }
            })
    }

    // ----- Functions ---------------------------------------------------------

    fn callable_item(&self, callable: Callable) -> &'program Function {
        match callable {
            Callable::Function(index) => self.function_items[index],
            Callable::Method { class, index, .. } => {
                &self.class_items[class].expect("program class").methods[index]
            }
        }
    }

    /// The checker's signature of a callable (without `self`).
    fn callable_signature(&self, callable: Callable) -> Signature {
        match callable {
            Callable::Function(index) => (*self.checked.functions[index]).clone(),
            Callable::Method { class, index, .. } => {
                let info = &self.checked.types.classes[class];
                let name = &self.callable_item(callable).name.name;
                let _ = index;
                info.methods
                    .iter()
                    .chain(&info.static_methods)
                    .find(|signature| &signature.name == name)
                    .cloned()
                    .expect("method has a signature")
            }
        }
    }

    fn callable_name(&self, callable: Callable) -> String {
        match callable {
            Callable::Function(index) => self.function_items[index].name.name.clone(),
            Callable::Method { class, .. } => format!(
                "{}.{}",
                self.checked.types.classes[class].name,
                self.callable_item(callable).name.name
            ),
        }
    }

    /// The compiled copy of a function for these parameter types, declaring
    /// it (and queueing its body) the first time.
    fn function_instance(
        &mut self,
        callable: Callable,
        parameters: Vec<CType>,
        span: Span,
    ) -> Result<FunctionInstance<'ctx>> {
        let key = self.function_key(callable, parameters);
        self.keyed_instance(key, span)
    }

    /// The copy of `callable` for `parameters`, called or made into a value
    /// here.
    fn function_key(&mut self, callable: Callable, parameters: Vec<CType>) -> FunctionKey {
        let mut key = FunctionKey {
            callable,
            parameters,
            fixed: std::mem::take(&mut self.fixed_bindings),
        };
        // A local function of a generic one speaks of the type parameters
        // around it, which its own parameters may not tell: they stand for
        // what they do here.
        let Callable::Function(index) = callable else {
            return key;
        };
        let name = &self.function_items[index].name.name;
        let (Some(outer), Some(here)) = (
            self.checked.outer_parameters.get(name),
            self.type_arguments.last(),
        ) else {
            return key;
        };
        let mut told = key.fixed.clone();
        let signature = self.callable_signature(callable);
        for ((_, declared), actual) in signature.parameters.iter().zip(&key.parameters) {
            self.bind_concrete(declared, actual, &mut told);
        }
        for name in outer {
            if !told.iter().any(|(known, _)| known == name)
                && let Some((_, ty)) = here.iter().find(|(known, _)| known == name)
                && *ty != CType::Never
            {
                key.fixed.push((name.clone(), ty.clone()));
            }
        }
        key
    }

    fn keyed_instance(&mut self, key: FunctionKey, span: Span) -> Result<FunctionInstance<'ctx>> {
        let callable = key.callable;
        if let Some(instance) = self.function_instances.get(&key) {
            return Ok(instance.clone());
        }
        let signature = self.callable_signature(callable);
        let arguments = self.type_bindings(&key);
        self.type_arguments.push(arguments);
        let return_type = self.instance_return_type(&key, &signature, span);
        self.type_arguments.pop();
        let return_type = return_type?;
        if let Some(instance) = self.function_instances.get(&key) {
            return Ok(instance.clone());
        }
        let name = self.callable_name(callable);
        let function_type = self.function_llvm_type(&key.parameters, &return_type, false);
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Internal));
        function.set_call_conventions(FAST_CALL);
        let instance = FunctionInstance {
            function,
            return_type,
        };
        self.function_instances
            .insert(key.clone(), instance.clone());
        self.pending.push(key);
        Ok(instance)
    }

    /// What a copy's type parameters stand for, from the concrete types of
    /// its parameters.
    fn type_bindings(&self, key: &FunctionKey) -> Vec<(String, CType)> {
        let signature = self.callable_signature(key.callable);
        let skip = usize::from(matches!(
            key.callable,
            Callable::Method { has_self: true, .. }
        ));
        // A method of a generic class: the class's type parameters come
        // from `self`.
        let mut bindings = match (key.callable, key.parameters.first()) {
            (
                Callable::Method {
                    has_self: true,
                    class,
                    ..
                },
                Some(CType::Class(instance)),
            ) if self.class_of(*instance) == class => self.instance_type_arguments(*instance),
            _ => Vec::new(),
        };
        bindings.extend(key.fixed.iter().cloned());
        for ((_, declared), actual) in signature.parameters.iter().zip(&key.parameters[skip..]) {
            self.bind_concrete(declared, actual, &mut bindings);
        }
        // A parameter only empty values tell about (`div([], [])`) holds
        // nothing: `Never`.
        let mut mentioned = Vec::new();
        for (_, declared) in &signature.parameters {
            self.checked.types.parameters_in(declared, &mut mentioned);
        }
        self.checked
            .types
            .parameters_in(&signature.return_type, &mut mentioned);
        for parameter in mentioned {
            if !bindings.iter().any(|(name, _)| *name == parameter.name) {
                bindings.push((parameter.name.clone(), CType::Never));
            }
        }
        bindings
    }

    fn bind_concrete(&self, declared: &Type, actual: &CType, bindings: &mut Vec<(String, CType)>) {
        match (declared, actual) {
            (Type::Parameter(parameter), _) => {
                if !matches!(actual, CType::Never | CType::None)
                    && !bindings.iter().any(|(name, _)| *name == parameter.name)
                {
                    bindings.push((parameter.name.clone(), actual.clone()));
                }
            }
            (Type::List(declared), CType::List(actual))
            | (Type::Generator(declared), CType::Generator(actual))
            | (Type::Optional(declared), CType::Optional(actual)) => {
                self.bind_concrete(declared, actual, bindings)
            }
            (Type::Optional(declared), _) => self.bind_concrete(declared, actual, bindings),
            (Type::Fallible(success, error), CType::Fallible(actual_success, actual_error)) => {
                self.bind_concrete(success, actual_success, bindings);
                self.bind_concrete(error, actual_error, bindings);
            }
            (Type::Fallible(success, _), _) => self.bind_concrete(success, actual, bindings),
            (Type::Class(class), CType::Class(instance)) => {
                let Some((template, arguments)) = self.checked.types.class_arguments(*class) else {
                    return;
                };
                if self.class_of(*instance) != template {
                    return;
                }
                let inner = self.instance_type_arguments(*instance);
                let parameters = &self.checked.types.classes[template].type_parameters;
                for (parameter, argument) in parameters.iter().zip(&arguments) {
                    if let Some((_, actual)) =
                        inner.iter().find(|(name, _)| *name == parameter.name)
                    {
                        self.bind_concrete(argument, actual, bindings);
                    }
                }
            }
            (Type::Enum(enumeration), CType::Dynamic(_) | CType::Class(_)) => {
                let Some((template, arguments)) = self.checked.types.enum_arguments(*enumeration)
                else {
                    return;
                };
                let inner = match actual {
                    CType::Dynamic(id) => match self.dynamic_arguments.get(id) {
                        Some(inner) => inner.clone(),
                        None => return,
                    },
                    CType::Class(instance) => {
                        let class = self.class_of(*instance);
                        let belongs = self.checked.types.classes[class]
                            .enumeration
                            .is_some_and(|own| self.checked.types.enum_template(own) == template);
                        if !belongs {
                            return;
                        }
                        self.instance_type_arguments(*instance)
                    }
                    _ => return,
                };
                let parameters = &self.checked.types.enums[template].type_parameters;
                for (parameter, argument) in parameters.iter().zip(&arguments) {
                    if let Some((_, actual)) =
                        inner.iter().find(|(name, _)| *name == parameter.name)
                    {
                        self.bind_concrete(argument, actual, bindings);
                    }
                }
            }
            (Type::Shape(shape), CType::Function(function))
                if shape.fields.is_empty()
                    && shape.methods.len() == 1
                    && shape.methods[0].name == "call" =>
            {
                let call = &shape.methods[0];
                for ((_, declared), actual) in call.parameters.iter().zip(&function.parameters) {
                    self.bind_concrete(declared, actual, bindings);
                }
                self.bind_concrete(&call.return_type, &function.return_type, bindings);
            }
            _ => {}
        }
    }

    /// What a type parameter stands for in the copy being compiled.
    fn type_argument(&self, parameter: &TypeParameter) -> Option<CType> {
        self.type_arguments
            .last()?
            .iter()
            .find(|(name, _)| *name == parameter.name)
            .map(|(_, ty)| ty.clone())
    }

    /// Whether a copy is of a helper for default values running on a value
    /// of another class than the one it was written for.
    fn helps_another(&self, key: &FunctionKey) -> bool {
        let Callable::Method {
            class,
            has_self: true,
            ..
        } = key.callable
        else {
            return false;
        };
        crate::defaults::method_helper_owner(&self.callable_item(key.callable).name.name).is_some()
            && !matches!(
                key.parameters.first(),
                Some(CType::Class(instance)) if self.class_of(*instance) == class
            )
    }

    fn instance_return_type(
        &mut self,
        key: &FunctionKey,
        signature: &Signature,
        span: Span,
    ) -> Result<CType> {
        let key = key.clone();
        // A function declared to return a shape returns the class its body
        // gives when there is one; a shape value only when it gives several
        // classes, or when it is recursive.
        // So does a helper for default values on a value of another class
        // than its own: it returns what that value's method does.
        let infers = mentions_object_shape(&signature.return_type) || self.helps_another(&key);
        Ok(if infers {
            match self.infer_return_type(&key, signature, span) {
                Ok(ty) => ty,
                Err(error) => match self.concretize(&signature.return_type) {
                    Some(ty) if !self.function_instances.contains_key(&key) => ty,
                    _ => return Err(error),
                },
            }
        } else {
            match self.concretize(&signature.return_type) {
                Some(ty) => ty,
                None => self.infer_return_type(&key, signature, span)?,
            }
        })
    }

    /// For a function declared to return a shape: compiles the body into a
    /// scratch function to see which concrete type it returns.
    fn infer_return_type(
        &mut self,
        key: &FunctionKey,
        signature: &Signature,
        span: Span,
    ) -> Result<CType> {
        if self.inferring.contains(key) {
            return Err(CodegenError::new(
                format!(
                    "code generation cannot work out what `{}` returns: it is recursive and declared to return the shape `{}`",
                    self.callable_name(key.callable),
                    self.checked.types.display(&signature.return_type)
                ),
                span,
            )
            .with_help("declare a concrete return type, such as a class"));
        }
        self.inferring.push(key.clone());
        let scratch_type = self.context.void_type().fn_type(&[], false);
        let scratch =
            self.module
                .add_function("destrier.scratch", scratch_type, Some(Linkage::Private));
        let item = self.callable_item(key.callable);
        let parameters = key.parameters.clone();
        let result = self.with_function(scratch, Returns::Inferring(Vec::new()), |this| {
            this.push_scope();
            // Placeholder parameter values: the scratch body is never run.
            let names = parameter_names(item);
            for (name, ty) in names.iter().zip(&parameters) {
                let placeholder = this.zero(ty);
                this.bind(name, placeholder, ty.clone(), false);
            }
            let value = this.lower_block_contents(&item.body, true)?;
            if let Returns::Inferring(found) = &mut this.state().returns {
                found.push(value.ty);
            }
            Ok(())
        });
        self.inferring.retain(|other| other != key);
        let (_, state) = result?;
        unsafe { scratch.delete() };
        let Returns::Inferring(found) = state.returns else {
            unreachable!("scratch state")
        };
        let mut joined = CType::Never;
        for ty in &found {
            joined = self.join(&joined, ty, span)?;
        }
        self.adapt(&signature.return_type, &joined, span)
    }

    /// Compiles the body of a declared function instance.
    fn lower_function_body(&mut self, key: &FunctionKey) -> Result<()> {
        let arguments = self.type_bindings(key);
        self.type_arguments.push(arguments);
        let result = self.lower_function_body_with(key);
        self.type_arguments.pop();
        result
    }

    /// A function with split statements (see [`split`]) is compiled twice:
    /// as written, where the function is called, and with the split parts,
    /// as `name.split`. The first goes to the second when it starts while a
    /// thread of the pool is idle. Asking at each statement instead left a
    /// branch where the paths before the statement meet, and LLVM no longer
    /// kept them apart: naive fibonacci ran up to half again as long on one
    /// thread.
    fn lower_function_body_with(&mut self, key: &FunctionKey) -> Result<()> {
        let instance = self.function_instances[key].clone();
        let item = self.callable_item(key.callable);
        if self.split_gates.is_empty() || !split::has_gate(&item.body) {
            return self.lower_function_body_into(key, instance.function, false, None);
        }
        let function = instance.function;
        let name = format!("{}.split", function.get_name().to_string_lossy());
        let split = self
            .module
            .add_function(&name, function.get_type(), Some(Linkage::Private));
        split.set_call_conventions(function.get_call_conventions());
        self.lower_function_body_into(key, split, false, None)?;
        self.lower_function_body_into(key, function, true, Some(split))
    }

    /// Compiles the body of a function instance into `function`. With
    /// `plain`, split statements run as written; `split` is the function to
    /// go to instead while a thread is idle.
    fn lower_function_body_into(
        &mut self,
        key: &FunctionKey,
        function: FunctionValue<'ctx>,
        plain: bool,
        split: Option<FunctionValue<'ctx>>,
    ) -> Result<()> {
        let outer_plain = std::mem::replace(&mut self.plain_statements, plain);
        let result = self.lower_function_body_in(key, function, split);
        self.plain_statements = outer_plain;
        result
    }

    fn lower_function_body_in(
        &mut self,
        key: &FunctionKey,
        function: FunctionValue<'ctx>,
        split: Option<FunctionValue<'ctx>>,
    ) -> Result<()> {
        let instance = self.function_instances[key].clone();
        let item = self.callable_item(key.callable);
        let return_type = instance.return_type.clone();
        self.begin_function(function, Returns::Known(return_type.clone()));
        if let Some(split) = split {
            self.go_to_split(function, split)?;
        }
        let kept = self
            .callable_name(key.callable)
            .ends_with(crate::sql::KEPT_LOCATION);
        let kept = if kept {
            Some(self.kept_location(function)?)
        } else {
            None
        };
        self.state().declared = self.callable_signature(key.callable).parameters;
        reuse::last_uses(&item.body, &self.methods, &mut self.last_uses);
        let borrowed = self.borrowed_parameters(key.callable);
        let mut values: Vec<BasicValueEnum> = function.get_param_iter().collect();
        // Not in the copy with split statements: how deep a call is tells it
        // how much work is left (see `destrier_split_wanted`).
        if function == instance.function && kept.is_none() && self.accumulates(item, &return_type) {
            values = self.begin_accumulating(&values)?;
            self.state().accumulated = item.name.name.clone();
        }
        self.push_scope();
        for (index, (name, ty)) in parameter_names(item)
            .iter()
            .zip(&key.parameters)
            .enumerate()
        {
            let value = values[index];
            let lent = borrowed.get(index).copied().unwrap_or(false) && ty.is_lendable();
            if lent {
                self.state().lent.push(value);
            }
            self.bind(name, value, ty.clone(), !lent);
        }
        // A Unit function throws away the value of its last statement, unless
        // it is a failure the function passes on.
        let unit_success = match &return_type {
            CType::Unit => true,
            CType::Fallible(success, _) => **success == CType::Unit,
            _ => false,
        };
        // A kept location comes back here to be kept: no tail call.
        self.state().tail = !unit_success && kept.is_none();
        let value = self.lower_block_contents(&item.body, !unit_success)?;
        self.state().tail = false;
        let span = item.body.span;
        let result = if unit_success {
            match (&value.ty, &return_type) {
                (CType::Fallible(..), CType::Fallible(..)) => {
                    self.convert(value, &return_type, span)?
                }
                (CType::Never, _) => self.zero(&return_type),
                _ => {
                    self.discard(value)?;
                    match &return_type {
                        CType::Unit => self.unit_value(),
                        _ => self.success(self.unit_value(), &return_type)?,
                    }
                }
            }
        } else {
            self.convert(value, &return_type, span)?
        };
        self.release_all_locals()?;
        let result = match kept {
            Some(slot) => self.call_runtime_value("destrier_place_keep", &[slot.into(), result])?,
            None => self.with_sum(result)?,
        };
        self.builder.build_return(Some(&result))?;
        self.end_function();
        Ok(())
    }

    /// At the start of the function giving a database's location when it
    /// stays the same (see `sql::KEPT_LOCATION`): returns the one worked out
    /// before, if any. Gives where to keep it. Every statement asks for its
    /// database's location, which read the environment and cut the URL each
    /// time (13% of the time of short SQLite queries).
    fn kept_location(&mut self, function: FunctionValue<'ctx>) -> Result<PointerValue<'ctx>> {
        let pointer = self.pointer_type();
        let name = format!("{}.kept", function.get_name().to_string_lossy());
        let global = self.module.add_global(pointer, None, &name);
        global.set_linkage(Linkage::Private);
        global.set_initializer(&pointer.const_null());
        let slot = global.as_pointer_value();
        let load = self.builder.build_load(pointer, slot, "kept")?;
        let instruction = load
            .into_pointer_value()
            .as_instruction()
            .expect("a load is an instruction");
        instruction
            .set_alignment(8)
            .and_then(|_| instruction.set_atomic_ordering(inkwell::AtomicOrdering::Acquire))
            .map_err(|error| CodegenError::new(error.to_string(), Span::default()))?;
        let known = self
            .builder
            .build_is_not_null(load.into_pointer_value(), "")?;
        let found = self.context.append_basic_block(function, "kept.found");
        let body = self.context.append_basic_block(function, "kept.first");
        self.builder.build_conditional_branch(known, found, body)?;
        self.builder.position_at_end(found);
        self.builder.build_return(Some(&load))?;
        self.builder.position_at_end(body);
        Ok(slot)
    }

    /// At the start of a function with split statements: when a thread of
    /// the pool is idle, calls the copy with the split parts and returns
    /// what it returns.
    fn go_to_split(
        &mut self,
        function: FunctionValue<'ctx>,
        split: FunctionValue<'ctx>,
    ) -> Result<()> {
        let i32_type = self.context.i32_type();
        let idle = self.idle_threads_global();
        let load = self
            .builder
            .build_load(i32_type, idle.as_pointer_value(), "idle")?
            .into_int_value();
        let instruction = load.as_instruction().expect("a load is an instruction");
        instruction
            .set_alignment(4)
            .and_then(|_| instruction.set_atomic_ordering(inkwell::AtomicOrdering::Unordered))
            .map_err(|error| CodegenError::new(error.to_string(), Span::default()))?;
        let some_idle = self.builder.build_int_compare(
            inkwell::IntPredicate::SGT,
            load,
            i32_type.const_zero(),
            "some_idle",
        )?;
        let check = self.context.append_basic_block(function, "split.check");
        let go = self.context.append_basic_block(function, "split.go");
        let body = self.context.append_basic_block(function, "body");
        let branch = self
            .builder
            .build_conditional_branch(some_idle, check, body)?;
        self.rarely(branch)?;
        // Not when this call is deeper than one the runtime just said was too
        // small to split: in a recursion, every call below it would ask.
        self.builder.position_at_end(check);
        let pointer = self.pointer_type();
        let floor_global = match self.module.get_global("destrier_split_floor") {
            Some(global) => global,
            None => {
                let global = self
                    .module
                    .add_global(pointer, None, "destrier_split_floor");
                global.set_linkage(Linkage::External);
                global.set_thread_local(true);
                global
            }
        };
        let floor = self
            .builder
            .build_load(pointer, floor_global.as_pointer_value(), "floor")?
            .into_pointer_value();
        // The stack pointer (`llvm.frameaddress` would force a frame pointer
        // even when built without them).
        let stack_save = inkwell::intrinsics::Intrinsic::find("llvm.stacksave")
            .and_then(|intrinsic| intrinsic.get_declaration(&self.module, &[pointer.into()]))
            .expect("llvm.stacksave exists");
        let here = self
            .builder
            .build_call(stack_save, &[], "here")?
            .try_as_basic_value()
            .basic()
            .expect("an address")
            .into_pointer_value();
        let i64_type = self.context.i64_type();
        let here = self.builder.build_ptr_to_int(here, i64_type, "")?;
        let floor = self.builder.build_ptr_to_int(floor, i64_type, "")?;
        let above =
            self.builder
                .build_int_compare(inkwell::IntPredicate::UGT, here, floor, "above")?;
        self.builder.build_conditional_branch(above, go, body)?;
        self.builder.position_at_end(go);
        let arguments: Vec<inkwell::values::BasicMetadataValueEnum> = function
            .get_param_iter()
            .map(|value| value.into())
            .collect();
        let call = self.builder.build_call(split, &arguments, "")?;
        call.set_call_convention(function.get_call_conventions());
        call.set_tail_call(true);
        match call.try_as_basic_value().basic() {
            Some(value) => self.builder.build_return(Some(&value))?,
            None => self.builder.build_return(None)?,
        };
        self.builder.position_at_end(body);
        Ok(())
    }

    /// `destrier_idle_threads`, the runtime's count of idle pool threads.
    pub(super) fn idle_threads_global(&mut self) -> inkwell::values::GlobalValue<'ctx> {
        match self.module.get_global("destrier_idle_threads") {
            Some(global) => global,
            None => {
                let i32_type = self.context.i32_type();
                let global = self
                    .module
                    .add_global(i32_type, None, "destrier_idle_threads");
                global.set_linkage(Linkage::External);
                global
            }
        }
    }

    /// Tells LLVM a conditional branch is rarely taken (threads are rarely
    /// idle, an `Int` rarely overflows a small word).
    pub(super) fn rarely(&self, branch: inkwell::values::InstructionValue<'ctx>) -> Result<()> {
        let i32_type = self.context.i32_type();
        let weights = self.context.metadata_node(&[
            self.context.metadata_string("branch_weights").into(),
            i32_type.const_int(1, false).into(),
            i32_type.const_int(1000, false).into(),
        ]);
        let prof = self.context.get_kind_id("prof");
        branch
            .set_metadata(weights, prof)
            .map_err(|error| CodegenError::new(error.to_string(), Span::default()))
    }

    /// Tells LLVM a conditional branch nearly always takes its first
    /// successor: an `Int` is nearly always small.
    pub(super) fn usually(&self, branch: inkwell::values::InstructionValue<'ctx>) -> Result<()> {
        let i32_type = self.context.i32_type();
        let weights = self.context.metadata_node(&[
            self.context.metadata_string("branch_weights").into(),
            i32_type.const_int(2000, false).into(),
            i32_type.const_int(1, false).into(),
        ]);
        let prof = self.context.get_kind_id("prof");
        branch
            .set_metadata(weights, prof)
            .map_err(|error| CodegenError::new(error.to_string(), Span::default()))
    }

    /// Marks a call made on a rarely taken path (a big `Int`) cold, so
    /// LLVM moves it out of the way of the common path, and free for the
    /// inliner: a small function is judged by its common path alone and
    /// can be inlined (an integer loop's step ran 3.7x faster inlined).
    pub(super) fn mark_cold(&self, call: inkwell::values::CallSiteValue<'ctx>) {
        use inkwell::attributes::{Attribute, AttributeLoc};
        let cold = Attribute::get_named_enum_kind_id("cold");
        call.add_attribute(
            AttributeLoc::Function,
            self.context.create_enum_attribute(cold, 0),
        );
        call.add_attribute(
            AttributeLoc::Function,
            self.context
                .create_string_attribute("call-inline-cost", "0"),
        );
    }

    /// Ends an adapter that got `arguments` owned (each with its type in
    /// `owned`, in parameter order) by calling `function` with them and
    /// returning what it returns: the arguments for borrowed parameters
    /// are released after the call. Entries of type `Unit` in `owned` are
    /// not the adapter's to release. A tail call when nothing is left to
    /// release.
    fn call_owning(
        &mut self,
        callable: Callable,
        function: FunctionValue<'ctx>,
        arguments: &[BasicValueEnum<'ctx>],
        owned: &[(BasicValueEnum<'ctx>, CType)],
    ) -> Result<()> {
        let borrowed = self.borrowed_parameters(callable);
        let releases: Vec<(BasicValueEnum<'ctx>, CType)> = owned
            .iter()
            .zip(&borrowed)
            .filter(|((_, ty), lent)| **lent && ty.is_lendable())
            .map(|(entry, _)| entry.clone())
            .collect();
        let arguments: Vec<inkwell::values::BasicMetadataValueEnum> =
            arguments.iter().map(|value| (*value).into()).collect();
        let call = self.builder.build_call(function, &arguments, "")?;
        call.set_call_convention(FAST_CALL);
        let result = call.try_as_basic_value().basic().expect("value");
        if releases.is_empty() {
            call.set_tail_call(true);
        }
        for (value, ty) in releases {
            self.release(value, &ty)?;
        }
        self.builder.build_return(Some(&result))?;
        Ok(())
    }

    /// A function value for a compiled function: a closure that is never
    /// freed and captures nothing.
    fn static_closure(
        &mut self,
        callable: Callable,
        parameters: Vec<CType>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let key = self.function_key(callable, parameters.clone());
        let instance = self.keyed_instance(key.clone(), span)?;
        let function_type = Rc::new(FunctionType {
            parameters: parameters.clone(),
            return_type: instance.return_type.clone(),
        });
        if let Some(global) = self.static_closures.get(&key).copied() {
            let closure = global.as_pointer_value();
            self.last_closure = Some(KnownClosure {
                closure,
                key,
                captured: 0,
            });
            return Ok(Value {
                value: global.as_pointer_value().into(),
                ty: CType::Function(function_type),
            });
        }
        // The code takes the closure first, then the arguments.
        let name = self.fresh(&format!("{}.value", self.callable_name(callable)));
        let llvm_type = self.function_llvm_type(&parameters, &instance.return_type, true);
        let code = self
            .module
            .add_function(&name, llvm_type, Some(Linkage::Private));
        code.set_call_conventions(FAST_CALL);
        let returns = Returns::Known(instance.return_type.clone());
        self.with_function(code, returns, |this| {
            let arguments: Vec<BasicValueEnum<'ctx>> = (0..parameters.len())
                .map(|index| code.get_nth_param(index as u32 + 1).expect("argument"))
                .collect();
            let lent: Vec<(BasicValueEnum<'ctx>, CType)> = arguments
                .iter()
                .copied()
                .zip(parameters.iter().cloned())
                .collect();
            this.call_owning(callable, instance.function, &arguments, &lent)
        })?;
        let i64_type = self.context.i64_type();
        let value = self.context.const_struct(
            &[
                i64_type.const_int(-1i64 as u64, true).into(),
                self.null().into(),
                code.as_global_value().as_pointer_value().into(),
            ],
            false,
        );
        let global_name = self.fresh("closure");
        let global = self.module.add_global(value.get_type(), None, &global_name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        self.static_closures.insert(key.clone(), global);
        self.last_closure = Some(KnownClosure {
            closure: global.as_pointer_value(),
            key,
            captured: 0,
        });
        Ok(Value {
            value: global.as_pointer_value().into(),
            ty: CType::Function(function_type),
        })
    }

    /// `object.method` as a value: a closure that holds the object.
    fn bound_method(
        &mut self,
        object: Value<'ctx>,
        callable: Callable,
        parameters: Vec<CType>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        if let Callable::Method {
            has_self: false, ..
        } = callable
        {
            // A class function that does not use `self`.
            self.discard(object)?;
            return self.static_closure(callable, parameters, span);
        }
        self.partial_closure(vec![object], callable, parameters, span)
    }

    /// A function value that calls `callable` with the captured values
    /// first: a bound method (the object captured) or a local function (the
    /// bindings it reads). The captured values are owned and move into it.
    fn partial_closure(
        &mut self,
        captured: Vec<Value<'ctx>>,
        callable: Callable,
        parameters: Vec<CType>,
        span: Span,
    ) -> Result<Value<'ctx>> {
        let captured_types: Vec<CType> = captured.iter().map(|value| value.ty.clone()).collect();
        let mut all = captured_types.clone();
        all.extend(parameters.iter().cloned());
        let key = self.function_key(callable, all);
        let instance = self.keyed_instance(key.clone(), span)?;
        let function_type = Rc::new(FunctionType {
            parameters: parameters.clone(),
            return_type: instance.return_type.clone(),
        });
        let layout = self.closure_struct(&captured_types);
        let code = match self.bound_methods.get(&key) {
            Some(code) => *code,
            None => {
                let name = self.fresh(&format!("{}.bound", self.callable_name(callable)));
                let llvm_type = self.function_llvm_type(&parameters, &instance.return_type, true);
                let code = self
                    .module
                    .add_function(&name, llvm_type, Some(Linkage::Private));
                code.set_call_conventions(FAST_CALL);
                let returns = Returns::Known(instance.return_type.clone());
                let borrowed = self.borrowed_parameters(callable);
                self.with_function(code, returns, |this| {
                    let closure = code.get_nth_param(0).expect("closure").into_pointer_value();
                    let mut arguments: Vec<BasicValueEnum<'ctx>> = Vec::new();
                    let mut lent = Vec::new();
                    for (index, ty) in captured_types.iter().enumerate() {
                        let value = this.load_field(layout, closure, index as u32 + 3)?;
                        // The closure holds what it captured for as long as
                        // the call: a borrowed parameter takes it as it is.
                        if !(borrowed.get(index).copied().unwrap_or(false) && ty.is_lendable()) {
                            this.retain(value, ty)?;
                        }
                        arguments.push(value);
                        lent.push((this.null().into(), CType::Unit));
                    }
                    for (index, ty) in parameters.iter().enumerate() {
                        let value = code.get_nth_param(index as u32 + 1).expect("argument");
                        arguments.push(value);
                        lent.push((value, ty.clone()));
                    }
                    this.call_owning(callable, instance.function, &arguments, &lent)
                })?;
                self.bound_methods.insert(key.clone(), code);
                code
            }
        };
        let drop = self.closure_drop(&captured_types, layout)?;
        let closure = self.allocate(layout, drop)?;
        self.store_field(
            layout,
            closure,
            2,
            code.as_global_value().as_pointer_value().into(),
        )?;
        for (index, value) in captured.iter().enumerate() {
            self.store_field(layout, closure, index as u32 + 3, value.value)?;
        }
        self.last_closure = Some(KnownClosure {
            closure,
            key,
            captured: captured_types.len(),
        });
        Ok(Value {
            value: closure.into(),
            ty: CType::Function(function_type),
        })
    }

    /// The code to call `function` with when it is the function value made
    /// last, in a loop that keeps each item it passes: the function's code,
    /// and whether it borrows its last argument.
    fn known_code(
        &mut self,
        function: &Value<'ctx>,
    ) -> Result<Option<(FunctionValue<'ctx>, bool)>> {
        let Some(known) = self.last_closure.take() else {
            return Ok(None);
        };
        if function.value.into_pointer_value() != known.closure {
            return Ok(None);
        }
        // The library's interface modules are compiled for size.
        let current = self
            .current_function()
            .get_name()
            .to_string_lossy()
            .into_owned();
        if crate::modules::is_interface_name(&current) {
            return Ok(None);
        }
        if let Some(code) = self.lending_code(&known)? {
            return Ok(Some((code, true)));
        }
        if known.captured == 0 {
            // A constant: LLVM reads the code from it.
            return Ok(None);
        }
        Ok(self
            .bound_methods
            .get(&known.key)
            .map(|code| (*code, false)))
    }

    /// A twin of a closure's code that borrows its last argument, for a loop
    /// that holds the item anyway (`fold`, `map`): without it each item is
    /// counted once more for the call and once less after it. `None` when
    /// the function takes that argument owned (borrow.rs).
    fn lending_code(&mut self, known: &KnownClosure<'ctx>) -> Result<Option<FunctionValue<'ctx>>> {
        if let Some(code) = self.lending_codes.get(&known.key) {
            return Ok(*code);
        }
        let callable = known.key.callable;
        let borrowed = self.borrowed_parameters(callable);
        let all = known.key.parameters.clone();
        let lends = all.len() > known.captured
            && all.last().is_some_and(CType::is_lendable)
            && borrowed.get(all.len() - 1).copied().unwrap_or(false);
        if !lends {
            self.lending_codes.insert(known.key.clone(), None);
            return Ok(None);
        }
        let instance = self.function_instance(callable, all.clone(), Span::default())?;
        let (captured_types, parameters) = all.split_at(known.captured);
        let layout = self.closure_struct(captured_types);
        let name = self.fresh(&format!("{}.lent", self.callable_name(callable)));
        let llvm_type = self.function_llvm_type(parameters, &instance.return_type, true);
        let code = self
            .module
            .add_function(&name, llvm_type, Some(Linkage::Private));
        code.set_call_conventions(FAST_CALL);
        let returns = Returns::Known(instance.return_type.clone());
        self.with_function(code, returns, |this| {
            let closure = code.get_nth_param(0).expect("closure").into_pointer_value();
            let mut arguments: Vec<BasicValueEnum<'ctx>> = Vec::new();
            let mut owned = Vec::new();
            for (index, ty) in captured_types.iter().enumerate() {
                let value = this.load_field(layout, closure, index as u32 + 3)?;
                if !(borrowed.get(index).copied().unwrap_or(false) && ty.is_lendable()) {
                    this.retain(value, ty)?;
                }
                arguments.push(value);
                owned.push((this.null().into(), CType::Unit));
            }
            for (index, ty) in parameters.iter().enumerate() {
                let value = code.get_nth_param(index as u32 + 1).expect("argument");
                arguments.push(value);
                owned.push(if index + 1 == parameters.len() {
                    (value, CType::Unit)
                } else {
                    (value, ty.clone())
                });
            }
            this.call_owning(callable, instance.function, &arguments, &owned)
        })?;
        self.lending_codes.insert(known.key.clone(), Some(code));
        Ok(Some(code))
    }

    /// The drop function of a closure: releases what it captured.
    fn closure_drop(
        &mut self,
        captured: &[CType],
        layout: StructType<'ctx>,
    ) -> Result<Option<FunctionValue<'ctx>>> {
        if !captured.iter().any(CType::is_counted) {
            return Ok(None);
        }
        let name = self.fresh("drop.closure");
        let function_type = self
            .context
            .void_type()
            .fn_type(&[self.pointer_type().into()], false);
        let function = self
            .module
            .add_function(&name, function_type, Some(Linkage::Private));
        let saved = self.builder.get_insert_block();
        let entry = self.context.append_basic_block(function, "entry");
        self.builder.position_at_end(entry);
        let closure = function
            .get_nth_param(0)
            .expect("closure")
            .into_pointer_value();
        for (index, ty) in captured.iter().enumerate() {
            if ty.is_counted() {
                let value = self.load_field(layout, closure, index as u32 + 3)?;
                self.release(value, ty)?;
            }
        }
        self.builder.build_return(None)?;
        if let Some(block) = saved {
            self.builder.position_at_end(block);
        }
        Ok(Some(function))
    }
}

/// Whether a declared type holds a shape that is not a function type.
fn mentions_object_shape(ty: &Type) -> bool {
    match ty {
        Type::Shape(shape) => {
            !shape.fields.is_empty() || shape.methods.len() != 1 || shape.methods[0].name != "call"
        }
        Type::List(inner) | Type::Generator(inner) | Type::Optional(inner) => {
            mentions_object_shape(inner)
        }
        Type::Fallible(success, error) => {
            mentions_object_shape(success) || mentions_object_shape(error)
        }
        _ => false,
    }
}

/// The names a function binds for its parameters, `self` first.
fn parameter_names(function: &Function) -> Vec<String> {
    function
        .parameters
        .iter()
        .map(|parameter| match parameter {
            Parameter::SelfParameter(_) => "self".to_string(),
            Parameter::Named { name, .. } => name.name.clone(),
        })
        .collect()
}
