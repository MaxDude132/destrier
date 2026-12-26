//! The type checker.
//!
//! Checks a parsed program against the V1 spec's static rules:
//!
//! - structural (duck) typing: a value fits a type when it has the type's
//!   fields and methods, whatever class made it;
//! - named `type` declarations, `&` intersections, and class names as shapes;
//! - absence (`T?`) and failure (`T ! E`), with narrowing through `value? { }`,
//!   `value ? a : b`, `match` and `is`;
//! - failures that are never used, checked or passed up are errors;
//! - `match` must cover every case;
//! - bindings are immutable and a name still in scope cannot be bound again.
//!
//! Every function is checked on its own: parameter and return types are
//! written down, and the types of local bindings are inferred. The top-level
//! statements of the script are the program, checked like the body of a
//! function returning `Unit ! E` where `E` is anything printable.

use crate::diagnostic::Diagnostic;
use crate::source::Span;
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use crate::types::*;
use std::fmt::Write;
use std::sync::Arc;

mod again;

pub use again::{check_again, finish};

/// What the checker learned about a program: the resolved declarations and
/// the inferred type of every binding, printed by `dst check`.
#[derive(Clone, Default)]
pub struct Checked {
    /// What `dst check` prints, once [`finish`] wrote it.
    pub summary: String,
    /// The class table: program classes in declaration order, then the
    /// built-in `FileError`, `IndexError`, `KeyError`, `DivisionByZero`,
    /// `FloatError` and `NegativeExponent`.
    pub types: Types,
    /// Signatures of the top-level functions, in declaration order.
    pub functions: Vec<Arc<Signature>>,
    /// The resolved type of every binding annotation (`name: Type = value`),
    /// keyed by the annotation's span.
    pub annotations: HashMap<Span, Type>,
    /// The type of every expression, keyed by its span. The effect analysis
    /// uses it to find which methods a call can reach.
    pub expression_types: HashMap<Span, Type>,
    /// Every function declared inside a function body, by the span of its
    /// name.
    pub local_functions: HashMap<Span, LocalFunction>,
    /// For each lifted local function that needs them, the type parameters
    /// of the functions around it that it speaks of: its own parameters may
    /// not tell what they stand for (`fun shapes(size: Size) -> Scene<M>`
    /// inside `strip<M>`). Filled in by [`crate::lift`].
    pub outer_parameters: HashMap<String, Vec<String>>,
    /// Local functions with default values, by where their name starts,
    /// for the helpers of calls leaving arguments out.
    pub local_defaults: HashMap<usize, Function>,
    /// The calls `parse<T>(text)` and `to_json(value)` of the `json` module,
    /// for which code is generated (see [`crate::json`]).
    pub json_requests: Vec<JsonRequest>,
    /// The enums compared with `==` that have no `equals` method, and every
    /// enum their fields compare, for which `equals` is generated (see
    /// [`crate::equality`]).
    pub equality_requests: Vec<EnumId>,
    /// The enums put in order (map keys, `sorted`) that have no `compare`
    /// method, for which it is generated too.
    pub order_requests: Vec<EnumId>,
    /// The calls that leave out arguments with default values, for which
    /// helper functions are generated (see [`crate::defaults`]).
    pub default_requests: Vec<DefaultRequest>,
    /// Built-in functions and methods used as values, for which wrapper
    /// functions are generated (see [`crate::values`]).
    pub value_requests: Vec<ValueRequest>,
    /// For each block written after a call (an argument named `#block`, by
    /// the span of its `{`), the parameter it fills: the last one taking a
    /// list (see [`crate::items`]).
    pub block_parameters: HashMap<Span, String>,
    /// List items the list's item type converts with its static `from`, by
    /// span, with the name of that type.
    /// The flag tells an enum (called as `Enum.from`) from a class.
    pub item_conversions: HashMap<Span, (String, bool)>,
    /// `.map_failure(f)` calls and `!` that convert a failure through the
    /// target class's `from`, rewritten to calls of a helper (see
    /// [`crate::failures`]).
    pub failure_requests: Vec<FailureRequest>,
    /// Reads of a field path narrowed by a presence check (`item.supplier`
    /// inside `item.supplier ? a : b`), by span: whether absence and whether
    /// failure are taken off the field's value.
    pub narrowed_fields: HashMap<Span, (bool, bool)>,
    /// `for` expressions consumed at once by `.to_list()` whose body may
    /// leave the function (`?`, `!`, `return`, `fail`), by span. They run as a
    /// loop in place instead of as a generator.
    pub eager_fors: HashSet<Span>,
    /// `==` and `!=` between lists, maps or sets of two different types
    /// (`[Color.Red] == colors`), by the comparison's span: the type both
    /// sides are compared as: `true` for the left side's, `false` for the
    /// right's.
    pub comparison_types: HashMap<Span, bool>,
    /// The `==` and `!=` comparing values typed by a shape or a type
    /// parameter, by span: values of different classes are never equal
    /// there, whatever their `equals` would say (`Self` in shapes).
    pub shape_equalities: HashSet<Span>,
    /// Calls writing their type arguments (`first<Int>([])`), by the call's
    /// span: the type of each parameter with them filled in. The type
    /// arguments are then taken off the call (see [`crate::lift`]).
    pub explicit_calls: HashMap<Span, Vec<Type>>,
    /// Reads of a reference of a database row (`order.user`), by the span
    /// of the field's name: the generated method that fetches the row
    /// (`fetch#user`). See [`crate::sql::fetch`].
    pub fetches: HashMap<Span, String>,
    /// `sql.sql_batch_of(value)` and `sql.sql_column_of(value, "field")`
    /// calls, by their span: the position of the field in the value's
    /// class when the value is a table's row (it has `batch#`), else none.
    /// [`crate::sql::fetch`] writes them out.
    pub batch_values: HashMap<Span, Option<usize>>,
    /// Those of `batch_values` asked about an Int or a String under a name:
    /// perhaps the item of a loop.
    pub batch_items: HashSet<Span>,
    /// For each match arm, by the span of its pattern: whether the arms
    /// above it covered absence and failure, so its bindings are narrowed.
    pub match_covers: HashMap<Span, (bool, bool)>,
    /// Every `asset("path")` call, by its span, with the path written.
    pub asset_paths: Vec<(Span, String)>,
    /// The bytes of each asset, by the span of its call, read by
    /// [`crate::assets::read`] once the files' names are known.
    pub assets: HashMap<Span, Vec<u8>>,
    /// The checker itself, for [`check_again`].
    memory: again::Memory,
}

/// One call leaving out arguments that have default values.
#[derive(Clone, Debug)]
pub struct DefaultRequest {
    /// The span of the whole call.
    pub span: Span,
    pub defaults: Defaults,
    /// For each parameter (or field), whether the call gives it.
    pub given: Vec<bool>,
}

/// A built-in function (`print`) or a method of a built-in type
/// (`text.uppercase`) used as a value.
#[derive(Clone, Debug)]
pub struct ValueRequest {
    /// The span of the name or of the whole `object.method`.
    pub span: Span,
    /// The function's full name (`print`, `files.read_file`), or the method.
    pub name: String,
    /// For a method: the type of the value it is taken from.
    pub receiver: Option<Type>,
    pub parameters: Vec<(String, Type)>,
    pub return_type: Type,
    /// A method taken from its type rather than from a value
    /// (`Int.to_string`): a function taking the value first.
    pub unbound: bool,
}

/// A function of a class as it is called on the class (`Counter.zero()`):
/// its default values are given there, with no value to ask.
fn called_on_class(signature: &Signature) -> Signature {
    let mut signature = signature.clone();
    if let Some(defaults) = &mut signature.defaults
        && let DefaultsOwner::Method { class, method } = &defaults.owner
    {
        *defaults = Arc::new(Defaults {
            owner: DefaultsOwner::ClassFunction {
                class: class.clone(),
                method: method.clone(),
            },
            required: defaults.required,
        });
    }
    signature
}

/// The full name of the `sql` module's class of translated values.
pub const TRANSLATED_CLASS: &str = "sql.Translated";

/// A failure changed into another, rewritten before code generation.
#[derive(Clone, Debug)]
pub enum FailureRequest {
    /// `value.map_failure(change)`, by the span of the whole call.
    Map(Span),
    /// `value?` in a function failing with a class whose static
    /// `from(error)` takes the value's failure: by the span of the `!`
    /// expression, with the class's full name.
    Convert(Span, String),
    /// A plain value given where a `sql.Translated<T>` of its type is
    /// expected (`Post.create(title = "Hello")`): by the value's span. It
    /// becomes the default language's value.
    /// Whether its `T` is optional.
    Translated(Span, bool),
    /// Not a failure, but rewritten the same way: the map a `for` goes
    /// through, by its span. It becomes `map.entries()`.
    Entries(Span),
}

/// One call needing JSON code generated for a type.
#[derive(Clone, Debug)]
pub struct JsonRequest {
    /// The span of the whole call.
    pub span: Span,
    pub ty: Type,
    /// `parse<T>`: reads `ty` from text; otherwise `to_json`: writes it.
    pub reads: bool,
}

/// Checks `program`, without the summary (see [`finish`]).
pub fn check_program(program: &Program) -> (Checked, Vec<Diagnostic>) {
    again::check_hashed(program, again::Hashes::of(program))
}

/// The summary without the declarations of library modules (`json.Json`,
/// `time.Date`, ...), which are not the program's own.
fn without_library(summary: &str) -> String {
    let mut out = String::new();
    let mut hidden = false;
    for line in summary.lines() {
        if !line.starts_with(' ') {
            let name = line
                .split_once(' ')
                .map_or("", |(_, rest)| rest)
                .trim_start();
            hidden =
                crate::modules::is_library_name(name) || name.starts_with(crate::values::PREFIX);
        }
        if !hidden {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Whether methods taken from values of this type are built into the
/// compiler (`text.uppercase`), rather than written in Destrier.
fn is_built_in_value(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int
            | Type::Float
            | Type::Bool
            | Type::String
            | Type::List(_)
            | Type::Map(..)
            | Type::Set(_)
            | Type::Generator(_)
    )
}

/// The type of the items of a list that goes where `expected` is wanted:
/// its item type converts them (see `converts_item`).
fn items_type(expected: &Type) -> Option<Type> {
    match expected {
        Type::List(item) => Some((**item).clone()),
        Type::Optional(inner) | Type::Fallible(inner, _) => items_type(inner),
        _ => None,
    }
}

/// The names of `name` and the parameters after it.
fn later_parameters(parameters: &[Parameter], name: &str) -> Vec<String> {
    parameters
        .iter()
        .filter_map(|parameter| match parameter {
            Parameter::Named { name, .. } => Some(name.name.clone()),
            Parameter::SelfParameter(_) => None,
        })
        .skip_while(|parameter| parameter != name)
        .collect()
}

/// A function used as a value: its default values stay with the
/// declaration, so calls through the value give every argument.
fn without_defaults(signature: &Signature) -> Arc<Signature> {
    Arc::new(Signature {
        defaults: None,
        ..signature.clone()
    })
}

/// Whether a divisor, already checked, is plainly never zero: a literal,
/// or an `Int` with a floor above zero or a ceiling under it.
pub fn never_zero(divisor: &Expression, types: &HashMap<Span, Type>) -> bool {
    divisor.is_nonzero_integer_literal()
        || divisor
            .kept_off_zero()
            .is_some_and(|value| types.get(&value.span) == Some(&Type::Int))
}

/// What messages call a list or a generator.
fn sequence_kind(sequence: &Type) -> &'static str {
    match sequence {
        Type::Generator(_) => "generator",
        _ => "list",
    }
}

/// The type of any function called with `count` arguments, for the
/// parameter of a method that checks the function itself.
fn any_function(count: usize) -> Type {
    Type::Function(Arc::new(Signature {
        defaults: None,
        name: "call".to_string(),
        parameters: (0..count)
            .map(|position| (format!("item{position}"), Type::Error))
            .collect(),
        return_type: Type::Error,
    }))
}

/// The defaults of a function written in an enum body, called on the enum:
/// `skipped` is 1 when `self` is left out of the parameters.
fn enum_defaults(
    signature: &Signature,
    enumeration: &str,
    skipped: usize,
) -> Option<Arc<Defaults>> {
    let defaults = signature.defaults.as_ref()?;
    let DefaultsOwner::Function(name) = &defaults.owner else {
        return Some(defaults.clone());
    };
    let method = name
        .strip_prefix(&format!("{enumeration}."))
        .unwrap_or(name)
        .to_string();
    Some(Arc::new(Defaults {
        owner: DefaultsOwner::EnumFunction {
            enumeration: enumeration.to_string(),
            method,
        },
        required: defaults.required - skipped,
    }))
}

/// Binding names and their inferred types, in order.
type Bindings = Vec<(String, Type)>;

/// What a top-level name refers to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Declaration {
    Type(usize),
    Class(ClassId),
    Enum(EnumId),
    Function(usize),
}

#[derive(Clone, Debug, PartialEq)]
enum Resolution {
    Unresolved,
    Resolving,
    Done(Type),
}

/// The built-in functions of V1.
const BUILT_IN_FUNCTIONS: [&str; 5] = ["print", "eprint", "read_line", "panic", "expect"];
const BUILT_IN_TYPES: [&str; 15] = [
    "Int",
    "Float",
    "Bool",
    "String",
    "Unit",
    "List",
    "Generator",
    "Map",
    "Set",
    "KeyError",
    "FileError",
    "IndexError",
    "DivisionByZero",
    "FloatError",
    "NegativeExponent",
];

/// Whether the language has a function or a type named `name`. A file may
/// declare its own: it is then the one meant in that file and in those
/// importing it (see `modules::Module::full_name`).
pub fn is_built_in_name(name: &str) -> bool {
    BUILT_IN_FUNCTIONS.contains(&name)
        || BUILT_IN_TYPES.contains(&name)
        || crate::modules::BUILT_IN_NAMES.contains(&name)
}

struct Local {
    name: String,
    ty: Type,
    span: Span,
    used: bool,
    /// For a narrowed copy (`user` inside `user? { }`), the binding it narrows.
    origin: Option<usize>,
    /// How many loop bodies enclosed the binding.
    loop_depth: usize,
    /// For a local function, its declaration's name span: the key of its
    /// entry in `local_functions`.
    function: Option<Span>,
}

/// A local function being checked: which outer bindings its body reads.
struct CaptureFrame {
    /// Locals with a smaller index belong to the code around it.
    boundary: usize,
    /// The function's own key, so that calling itself captures nothing.
    own: Span,
    captures: Vec<(String, Type)>,
}

impl CaptureFrame {
    fn add(&mut self, name: &str, ty: &Type) {
        if !self.captures.iter().any(|(known, _)| known == name) {
            self.captures.push((name.to_string(), ty.clone()));
        }
    }
}

/// A function declared inside another one's body.
#[derive(Clone, Debug)]
pub struct LocalFunction {
    /// The bindings around it that its body reads, in order of first use,
    /// with their types there. `self` is one when the body uses it.
    pub captures: Vec<(String, Type)>,
    /// Its own signature, without the captured values.
    pub signature: Signature,
}

/// The function whose body is being checked.
struct Context {
    /// The declared return type. The script returns `Unit ! Printable`.
    return_type: Type,
    is_script: bool,
    /// The class whose method is being checked, for `self`.
    self_class: Option<ClassId>,
    /// The bindings made with `=`, in order, for the summary.
    bindings: Vec<(String, Type)>,
    /// How many `atomic` blocks the checker is inside.
    atomic_depth: usize,
    /// The types of the resources of the `with` blocks the checker is
    /// inside: a `return` or `fail` may not carry one out.
    resources: Vec<Type>,
}

/// Which cases of a matched value a pattern, or a set of arms, covers.
#[derive(Clone, Copy, Debug, Default)]
struct Cover {
    none: bool,
    failure: bool,
    success: bool,
    bool_true: bool,
    bool_false: bool,
    /// For a value of an enum: the variants covered, by position.
    variants: u128,
    /// For a failure carrying an enum: the variants covered, by position.
    failure_variants: u128,
    /// For a list: the lengths covered, one bit each; the last bit is for
    /// every length from [`LAST_LENGTH`] on.
    lengths: u64,
}

/// The longest length of a list a [`Cover`] tells from longer ones, less one.
const LAST_LENGTH: usize = 63;

impl Cover {
    fn everything() -> Cover {
        Cover {
            none: true,
            failure: true,
            success: true,
            bool_true: true,
            bool_false: true,
            variants: 0,
            failure_variants: 0,
            lengths: 0,
        }
    }

    fn add(&mut self, other: Cover) {
        self.none |= other.none;
        self.failure |= other.failure;
        self.success |= other.success;
        self.bool_true |= other.bool_true;
        self.bool_false |= other.bool_false;
        self.variants |= other.variants;
        self.failure_variants |= other.failure_variants;
        self.lengths |= other.lengths;
        if (self.bool_true && self.bool_false) || self.lengths == u64::MAX {
            self.success = true;
        }
    }
}

/// A matched type taken apart: `User? ! Error` is a `User`, possibly absent,
/// possibly a failure carrying an `Error`.
struct Parts {
    success: Type,
    optional: bool,
    error: Option<Type>,
}

fn parts(ty: &Type) -> Parts {
    match ty {
        // A result that may be a failure of its own (`within`): matched
        // once this one's failure is out of the way.
        Type::Fallible(success, error) if matches!(**success, Type::Fallible(..)) => Parts {
            success: (**success).clone(),
            optional: false,
            error: Some((**error).clone()),
        },
        Type::Fallible(success, error) => {
            let inner = parts(success);
            Parts {
                success: inner.success,
                optional: inner.optional,
                error: Some((**error).clone()),
            }
        }
        Type::Optional(inner) => Parts {
            success: (**inner).clone(),
            optional: true,
            error: None,
        },
        Type::None => Parts {
            success: Type::Never,
            optional: true,
            error: None,
        },
        _ => Parts {
            success: ty.clone(),
            optional: false,
            error: None,
        },
    }
}

/// Rebuilds a type from the cases of it that are still possible.
fn rebuild(success: &Type, optional: bool, error: Option<&Type>) -> Type {
    let mut ty = success.clone();
    if optional {
        ty = Type::optional(ty);
    }
    if let Some(error) = error {
        ty = Type::Fallible(Box::new(ty), Box::new(error.clone()));
    }
    ty
}

#[derive(Default)]
pub(crate) struct Checker {
    types: Types,
    /// What was found for each declaration and for the script, and the
    /// hashes of what they were then (see [`again`]).
    units: Vec<again::Unit>,
    hashes: again::Hashes,
    /// Whether an intersection (`A & B`) copied the members of a class.
    combined_classes: bool,
    /// The keys written to `expression_types` for the unit being checked.
    typed: Vec<Span>,
    /// The type parameters in scope: a generic function's, and its class's
    /// for a method.
    type_parameters: Vec<Arc<TypeParameter>>,
    /// Where the entry script ends (`Program::entry_end`). A type parameter
    /// declared after it, in an imported file, cannot see the entry script's
    /// declarations, so it does not hide them: the built-in `Pair<A, B>` and
    /// `json`'s `parse<T>` stay valid when the program has a class `A` or `T`.
    entry_end: usize,
    /// Where the source files end (`Program::sources_end`): code past it is
    /// the compiler's, which may use private members.
    sources_end: usize,
    /// The members declared `private`, by their name's span.
    private_spans: HashMap<Span, PrivateMember>,
    diagnostics: Vec<Diagnostic>,
    declarations: HashMap<String, Declaration>,
    /// Indexed like the program's type declarations.
    type_declarations: Vec<(String, Span)>,
    type_resolutions: Vec<Resolution>,
    /// A generic type declaration's parameters (`type Source<T> = ...`),
    /// indexed like `type_declarations`: how many at first, their bounds
    /// once the declaration is resolved.
    type_declaration_parameters: Vec<Vec<Arc<TypeParameter>>>,
    /// Each top-level function's type parameters in declaration order,
    /// indexed like `functions`, for calls that write them (`first<Int>(...)`).
    function_type_parameters: Vec<Vec<Arc<TypeParameter>>>,
    /// The type parameters of the last signature resolved.
    last_type_parameters: Vec<Arc<TypeParameter>>,
    /// Signatures of top-level functions, indexed like `functions`.
    functions: Vec<Arc<Signature>>,
    /// Class name spans, for messages.
    class_spans: Vec<Span>,
    locals: Vec<Local>,
    /// The local functions whose bodies are being checked, outermost first.
    capture_frames: Vec<CaptureFrame>,
    local_functions: HashMap<Span, LocalFunction>,
    local_defaults: HashMap<usize, Function>,
    /// How many shapes `{ ... }` are being resolved: `Self` names the
    /// value's type inside one.
    shape_depth: usize,
    scopes: Vec<Vec<usize>>,
    context: Option<Context>,
    /// Bindings of each function, in program order, for the summary.
    function_bindings: HashMap<(Option<ClassId>, String), Bindings>,
    script_bindings: Vec<(String, Type)>,
    /// Set by an `if` or presence block whose absent or failing branch always
    /// exits: after that statement, the name keeps its narrowed type.
    exit_narrowing: Option<(Span, Vec<(String, Type)>)>,
    annotations: HashMap<Span, Type>,
    expression_types: HashMap<Span, Type>,
    json_requests: Vec<JsonRequest>,
    equality_requests: Vec<EnumId>,
    order_requests: Vec<EnumId>,
    /// The two above, for the keys of the types in declarations rather than
    /// in a body: the enums to give `equals` to, and `compare`.
    declared_requests: (Vec<EnumId>, Vec<EnumId>),
    /// While declarations are resolved, the types used as keys in them: what
    /// their classes and enums hold is only known at the end.
    awaited_keys: Option<Vec<(Type, Span, &'static str)>>,
    default_requests: Vec<DefaultRequest>,
    value_requests: Vec<ValueRequest>,
    block_parameters: HashMap<Span, String>,
    item_conversions: HashMap<Span, (String, bool)>,
    /// The item type of the list argument being checked, for the items its
    /// static `from` converts (see [`crate::items`]).
    item_hint: Option<Type>,
    /// The function value awaited where the expression with this span
    /// stands, by its number of parameters: a function named there may
    /// leave out the ones after that which have default values.
    function_hint: Option<(Span, usize)>,
    failure_requests: Vec<FailureRequest>,
    narrowed_fields: HashMap<Span, (bool, bool)>,
    match_covers: HashMap<Span, (bool, bool)>,
    asset_paths: Vec<(Span, String)>,
    /// Generators already consumed on the path being checked: the root local
    /// and where it was first used. A generator runs once.
    consumed: HashMap<usize, Span>,
    /// How many loop bodies enclose the code being checked.
    loop_depth: usize,
    /// For each `for` expression being checked whose value is used: the
    /// `return`, `fail` `?` and `!` found in its body. They are errors if the
    /// `for` turns out to be a lazy generator.
    lazy_exits: Vec<Vec<(Span, &'static str)>>,
    /// `for` expressions consumed at once by `.to_list()`, by span: their
    /// body may leave the function.
    consumed_fors: HashSet<Span>,
    eager_fors: HashSet<Span>,
    comparison_types: HashMap<Span, bool>,
    shape_equalities: HashSet<Span>,
    explicit_calls: HashMap<Span, Vec<Type>>,
    fetches: HashMap<Span, String>,
    batch_values: HashMap<Span, Option<usize>>,
    batch_items: HashSet<Span>,
}

impl Checker {
    /// Reports a pattern written as a literal in `Regex(...)` that is not
    /// a valid one, with the parser the program uses (spec item 147).
    fn check_regex_literal(&mut self, arguments: &[Argument]) {
        let pattern = arguments
            .iter()
            .find(|argument| {
                argument
                    .name
                    .as_ref()
                    .is_none_or(|name| name.name == "pattern")
            })
            .map(|argument| &argument.value);
        let Some(Expression {
            kind: ExpressionKind::String(parts),
            span,
            ..
        }) = pattern
        else {
            return;
        };
        let mut text = String::new();
        for part in parts {
            match part {
                StringPart::Text(piece) => text.push_str(piece),
                StringPart::Interpolation(_) => return,
            }
        }
        if let Some(problem) = crate::regex::pattern_error(&text) {
            self.error(
                Diagnostic::error(format!("not a valid pattern: {problem}"), *span)
                    .with_label("this pattern")
                    .with_help(
                        "patterns use the syntax of RE2, Go and Rust (see the regex module's page)",
                    ),
            );
        }
    }

    fn error(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// Reports the use at `span` of a member of `class` that is private to
    /// another file.
    fn check_private(&mut self, class: ClassId, name: &str, span: Span) {
        let Some((owner, member)) = self.types.private_member(class, name) else {
            return;
        };
        let written = crate::items::source_of(span);
        if written.start >= self.sources_end
            || (member.file.start <= written.start && written.end <= member.file.end)
        {
            return;
        }
        let diagnostic = Diagnostic::error(format!("`{name}` is private to `{owner}`"), span)
            .with_label("cannot be used here")
            .with_related(member.name, "declared `private` here")
            .with_help(format!(
                "only the file declaring `{owner}` can use it; remove `private`, or give the \
                 class a method for what you need"
            ));
        self.error(diagnostic);
    }

    fn display(&self, ty: &Type) -> String {
        self.types.display(ty)
    }

    // ----- Declarations ----------------------------------------------------

    /// Records every top-level name, so that declarations can refer to each
    /// other in any order.
    fn declare(&mut self, program: &Program) {
        let mut seen: HashMap<String, Span> = HashMap::default();
        for item in &program.items {
            let (name, declaration) = match item {
                Item::TypeDeclaration(declaration) => {
                    self.type_declarations
                        .push((declaration.name.name.clone(), declaration.name.span));
                    self.type_resolutions.push(Resolution::Unresolved);
                    self.type_declaration_parameters.push(
                        declaration
                            .type_parameters
                            .iter()
                            .map(|parameter| {
                                Arc::new(TypeParameter {
                                    name: parameter.name.name.clone(),
                                    bound: None,
                                })
                            })
                            .collect(),
                    );
                    (
                        &declaration.name,
                        Declaration::Type(self.type_declarations.len() - 1),
                    )
                }
                Item::Class(class) => {
                    // Bounds are resolved with the class; the names are
                    // needed now, to count type arguments.
                    let type_parameters = class
                        .type_parameters
                        .iter()
                        .map(|parameter| {
                            Arc::new(TypeParameter {
                                name: parameter.name.name.clone(),
                                bound: None,
                            })
                        })
                        .collect();
                    self.types.classes.push(ClassInfo {
                        name: class.name.name.clone(),
                        type_parameters,
                        ..ClassInfo::default()
                    });
                    self.class_spans.push(class.name.span);
                    (
                        &class.name,
                        Declaration::Class(self.types.classes.len() - 1),
                    )
                }
                Item::Function(function) => {
                    self.functions.push(Arc::new(Signature {
                        defaults: None,
                        name: function.name.name.clone(),
                        parameters: Vec::new(),
                        return_type: Type::Error,
                    }));
                    (
                        &function.name,
                        Declaration::Function(self.functions.len() - 1),
                    )
                }
                Item::Enum(enumeration) => {
                    let type_parameters = enumeration
                        .type_parameters
                        .iter()
                        .map(|parameter| {
                            Arc::new(TypeParameter {
                                name: parameter.name.name.clone(),
                                bound: None,
                            })
                        })
                        .collect();
                    self.types.enums.push(EnumInfo {
                        name: enumeration.name.name.clone(),
                        type_parameters,
                        ..EnumInfo::default()
                    });
                    (
                        &enumeration.name,
                        Declaration::Enum(self.types.enums.len() - 1),
                    )
                }
                Item::Statement(_)
                | Item::Import(_)
                | Item::Database(_)
                | Item::Table(_)
                | Item::Migration(_)
                | Item::Foreign(_)
                | Item::Annotated(_)
                | Item::App(_)
                | Item::Store(_)
                | Item::Redis(_) => {
                    continue;
                }
            };
            if let Some(previous) = seen.get(&name.name) {
                let previous = *previous;
                self.error(
                    Diagnostic::error(format!("`{}` is declared twice", name.name), name.span)
                        .with_label("second declaration")
                        .with_related(previous, "first declared here")
                        .with_help("every function, class and type needs its own name"),
                );
                continue;
            }
            seen.insert(name.name.clone(), name.span);
            self.declarations.insert(name.name.clone(), declaration);
        }

        // Variants are the classes named `Enum.Variant` right after it.
        for item in &program.items {
            if let Item::Enum(enumeration) = item
                && let Some(Declaration::Enum(id)) =
                    self.declarations.get(&enumeration.name.name).copied()
            {
                for variant in &enumeration.variants {
                    let name = format!("{}.{}", enumeration.name.name, variant.name);
                    if let Some(Declaration::Class(class)) = self.declarations.get(&name).copied()
                        && self.types.classes[class].enumeration.is_none()
                    {
                        self.types.classes[class].enumeration = Some(id);
                        self.types.enums[id].variants.push(class);
                    }
                }
            }
        }

        // Built-in classes come after the program's own, so that program
        // classes keep their positions.
        self.types.classes.push(ClassInfo {
            name: "FileError".to_string(),
            fields: vec![
                ("path".to_string(), Type::String),
                ("message".to_string(), Type::String),
            ],
            methods: vec![Signature {
                defaults: None,
                name: "to_string".to_string(),
                parameters: Vec::new(),
                return_type: Type::String,
            }],
            ..ClassInfo::default()
        });
        self.declarations.insert(
            "FileError".to_string(),
            Declaration::Class(self.types.classes.len() - 1),
        );
        self.types.classes.push(ClassInfo {
            name: "IndexError".to_string(),
            fields: vec![
                ("index".to_string(), Type::Int),
                ("length".to_string(), Type::Int),
            ],
            methods: vec![Signature {
                defaults: None,
                name: "to_string".to_string(),
                parameters: Vec::new(),
                return_type: Type::String,
            }],
            ..ClassInfo::default()
        });
        self.declarations.insert(
            "IndexError".to_string(),
            Declaration::Class(self.types.classes.len() - 1),
        );
        self.types.classes.push(ClassInfo {
            name: "KeyError".to_string(),
            fields: vec![("key".to_string(), Type::String)],
            methods: vec![Signature {
                defaults: None,
                name: "to_string".to_string(),
                parameters: Vec::new(),
                return_type: Type::String,
            }],
            ..ClassInfo::default()
        });
        self.declarations.insert(
            "KeyError".to_string(),
            Declaration::Class(self.types.classes.len() - 1),
        );
        self.types.classes.push(ClassInfo {
            name: "DivisionByZero".to_string(),
            fields: vec![("dividend".to_string(), Type::Int)],
            methods: vec![Signature {
                defaults: None,
                name: "to_string".to_string(),
                parameters: Vec::new(),
                return_type: Type::String,
            }],
            ..ClassInfo::default()
        });
        self.declarations.insert(
            "DivisionByZero".to_string(),
            Declaration::Class(self.types.classes.len() - 1),
        );
        self.types.classes.push(ClassInfo {
            name: "FloatError".to_string(),
            fields: vec![("value".to_string(), Type::Float)],
            methods: vec![Signature {
                defaults: None,
                name: "to_string".to_string(),
                parameters: Vec::new(),
                return_type: Type::String,
            }],
            ..ClassInfo::default()
        });
        self.declarations.insert(
            "FloatError".to_string(),
            Declaration::Class(self.types.classes.len() - 1),
        );
        self.types.classes.push(ClassInfo {
            name: "NegativeExponent".to_string(),
            fields: vec![("exponent".to_string(), Type::Int)],
            methods: vec![Signature {
                defaults: None,
                name: "to_string".to_string(),
                parameters: Vec::new(),
                return_type: Type::String,
            }],
            ..ClassInfo::default()
        });
        self.declarations.insert(
            "NegativeExponent".to_string(),
            Declaration::Class(self.types.classes.len() - 1),
        );
    }

    fn division_by_zero(&self) -> Type {
        match self.declarations.get("DivisionByZero") {
            Some(Declaration::Class(id)) => Type::Class(*id),
            _ => Type::Error,
        }
    }

    /// `Map(key -> value, ...)` and `Set(item, ...)`.
    fn collection_of(&mut self, name: &str, arguments: &[Argument], span: Span) -> Type {
        let pair = match self.declarations.get("Pair").copied() {
            Some(Declaration::Class(id)) => Some(id),
            _ => None,
        };
        let mut key = Type::Never;
        let mut value = Type::Never;
        for argument in arguments {
            if let Some(argument_name) = &argument.name {
                self.error(
                    Diagnostic::error(
                        format!("`{name}` takes no named arguments"),
                        argument_name.span,
                    )
                    .with_label("named argument"),
                );
            }
            let ty = self.expression(&argument.value, true);
            if ty.is_error() {
                continue;
            }
            let (item_key, item_value) = if name == "Map" {
                let parts = match &ty {
                    Type::Class(id) => self
                        .types
                        .class_arguments(*id)
                        .filter(|(template, _)| Some(*template) == pair)
                        .map(|(_, arguments)| (arguments[0].clone(), arguments[1].clone())),
                    _ => None,
                };
                let Some(parts) = parts else {
                    self.error(
                        Diagnostic::error(
                            format!("`Map` takes pairs, but this is `{}`", self.display(&ty)),
                            argument.value.span,
                        )
                        .with_label("not a pair")
                        .with_help("write each entry as `key -> value`"),
                    );
                    key = Type::Error;
                    value = Type::Error;
                    continue;
                };
                parts
            } else {
                (ty, Type::Never)
            };
            let what = if name == "Map" { "keys" } else { "items" };
            match self.types.join_mut(&key, &item_key) {
                Some(joined) => key = joined,
                None => {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "{what} must have one type, but this one is `{}` and the ones before are `{}`",
                                self.display(&item_key),
                                self.display(&key)
                            ),
                            argument.value.span,
                        )
                        .with_label("different type"),
                    );
                    key = Type::Error;
                }
            }
            match self.types.join_mut(&value, &item_value) {
                Some(joined) => value = joined,
                None => {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "values must have one type, but this one is `{}` and the ones before are `{}`",
                                self.display(&item_value),
                                self.display(&value)
                            ),
                            argument.value.span,
                        )
                        .with_label("different type"),
                    );
                    value = Type::Error;
                }
            }
        }
        let what = if name == "Map" {
            "map keys"
        } else {
            "set items"
        };
        self.require_key(&key, span, what);
        let key = self.types.key_of(&key);
        if name == "Map" {
            Type::Map(Box::new(key), Box::new(value))
        } else {
            Type::Set(Box::new(key))
        }
    }

    /// `A` and `B` of a `Pair<A, B>`.
    fn pair_parts(&self, ty: &Type) -> Option<(Type, Type)> {
        let Some(Declaration::Class(pair)) = self.declarations.get("Pair").copied() else {
            return None;
        };
        let Type::Class(id) = ty else {
            return None;
        };
        let (template, arguments) = self.types.class_arguments(*id)?;
        (template == pair).then(|| (arguments[0].clone(), arguments[1].clone()))
    }

    /// `Pair<A, B>`, the type of `a -> b`.
    fn pair_type(&mut self, first: Type, second: Type) -> Type {
        let Some(Declaration::Class(template)) = self.declarations.get("Pair").copied() else {
            return Type::Error;
        };
        let instance = self.types.instantiate(template, vec![first, second]);
        Type::Class(instance)
    }

    fn key_error(&self) -> Type {
        match self.declarations.get("KeyError") {
            Some(Declaration::Class(id)) => Type::Class(*id),
            _ => Type::Error,
        }
    }

    /// Map keys and set items must be ordered basic values.
    fn require_key(&mut self, ty: &Type, span: Span, what: &'static str) {
        if let Some(awaited) = &mut self.awaited_keys {
            awaited.push((ty.clone(), span, what));
            return;
        }
        if !self.is_key_type(ty) {
            let help = if self.pair_parts(ty).is_some() || matches!(ty, Type::List(_)) {
                "a pair or a list is a key when each of its parts can be one".to_string()
            } else if matches!(ty, Type::Class(_)) {
                format!(
                    "give `{0}` the methods `fun equals(other: {0}) -> Bool` and `fun compare(other: {0}) -> Int`, or use a field of it as the key, such as an id or a name",
                    self.display(ty)
                )
            } else if matches!(ty, Type::Enum(_)) {
                "an enum is a key when each field of its variants can be put in order; give it the methods `equals` and `compare` otherwise".to_string()
            } else {
                "use a field of it as the key, such as an id or a name".to_string()
            };
            self.error(
                Diagnostic::error(
                    format!(
                        "{what} must be `Int`, `Float`, `String`, `Bool`, an enum, a class with `equals` and `compare`, or a pair or a list of these, not `{}`",
                        self.display(ty)
                    ),
                    span,
                )
                .with_label("cannot be a key")
                .with_help(help),
            );
        }
    }

    /// Checks the keys met since `awaited_keys` was set.
    fn require_awaited_keys(&mut self) {
        for (ty, span, what) in self.awaited_keys.take().unwrap_or_default() {
            self.require_key(&ty, span, what);
        }
        let (equality, order) = &mut self.declared_requests;
        equality.append(&mut self.equality_requests);
        order.append(&mut self.order_requests);
    }

    /// Map keys and set items: basic values, or a class ordered by its
    /// `compare` method (spec-questions item 139).
    fn is_key_type(&mut self, ty: &Type) -> bool {
        if let Type::List(item) = ty {
            return self.is_key_type(item);
        }
        if let Some((first, second)) = self.pair_parts(ty) {
            return self.is_key_type(&first) && self.is_key_type(&second);
        }
        is_key(ty) || self.ordered_object(ty)
    }

    /// What `sorted_by`, `minimum_by` and `maximum_by` order by: an `Int`,
    /// a `Float` or a `String`, or several of them compared in turn, as a
    /// pair (`time -> pitch`, `(time -> stops) -> pitch`) or a list.
    fn is_sort_key(&self, ty: &Type) -> bool {
        match ty {
            Type::List(item) => self.is_sort_key(item),
            Type::Class(class) if self.types.is_pair(*class) => self.types.classes[*class]
                .instance_of
                .as_ref()
                .is_some_and(|(_, parts)| parts.iter().all(|part| self.is_sort_key(part))),
            _ => is_ordered(ty),
        }
    }

    /// What `sorted`, `minimum` and `maximum` order: basic values, classes
    /// with `compare`, and pairs and lists of them, by their first parts
    /// that differ.
    fn is_ordered_type(&mut self, ty: &Type) -> bool {
        if let Type::List(item) = ty {
            return self.is_ordered_type(item);
        }
        if let Some((first, second)) = self.pair_parts(ty) {
            return self.is_ordered_type(&first) && self.is_ordered_type(&second);
        }
        is_ordered(ty) || self.ordered_object(ty)
    }

    /// A class with `fun equals(other: C) -> Bool` and
    /// `fun compare(other: C) -> Int`: a negative number when `self` comes
    /// first, zero when the two are the same key, a positive one otherwise.
    /// Or an enum: its variants are in the order they are declared, and two
    /// values of one variant in that of their fields.
    fn ordered_object(&mut self, ty: &Type) -> bool {
        if !matches!(ty, Type::Class(_) | Type::Enum(_)) {
            return false;
        }
        let mut enums = Vec::new();
        if !self.has_order(ty, &mut enums) || !self.supports_equality(ty) {
            return false;
        }
        for enumeration in enums {
            if !self.order_requests.contains(&enumeration) {
                self.order_requests.push(enumeration);
            }
        }
        true
    }

    /// Whether `compare`, as the compiler writes it, can order two values of
    /// a type; `enums` gains those whose own `compare` is to be written.
    fn has_order(&self, ty: &Type, enums: &mut Vec<EnumId>) -> bool {
        match ty {
            Type::Bool | Type::Bytes => return true,
            Type::List(item) | Type::Optional(item) => return self.has_order(item, enums),
            _ if is_ordered(ty) => return true,
            _ => {}
        }
        if let Some((first, second)) = self.pair_parts(ty) {
            return self.has_order(&first, enums) && self.has_order(&second, enums);
        }
        let compare = self
            .types
            .members(ty)
            .and_then(|members| members.method("compare").cloned());
        if let Some(compare) = compare {
            return matches!(ty, Type::Class(_) | Type::Enum(_))
                && compare.parameters.len() == 1
                && compare.return_type == Type::Int
                && self.types.fits(ty, &compare.parameters[0].1);
        }
        let Some(enumeration) = self.types.enum_of(ty) else {
            return false;
        };
        if enums.contains(&enumeration) {
            return true;
        }
        if self.enum_writes(enumeration, "compare", &Type::Int) {
            return true;
        }
        let info = &self.types.enums[enumeration];
        if !info.type_parameters.is_empty() || info.instance_of.is_some() {
            return false;
        }
        enums.push(enumeration);
        info.variants.iter().all(|&variant| {
            self.types.classes[variant]
                .fields
                .iter()
                .all(|(_, field)| self.has_order(field, enums))
        })
    }

    /// Reports a field that `compare`, as the compiler writes it, cannot
    /// order.
    fn require_order(&mut self, ty: &Type, span: Span) {
        let mut enums = Vec::new();
        if ty.is_error() || self.has_order(ty, &mut enums) {
            for enumeration in enums {
                if !self.order_requests.contains(&enumeration) {
                    self.order_requests.push(enumeration);
                }
            }
            return;
        }
        let shown = self.display(ty);
        let help = if matches!(ty, Type::Class(_)) {
            format!(
                "give `{shown}` a method `fun compare(other: {shown}) -> Int`, or write the body here"
            )
        } else {
            "write the body of `compare`, leaving this field out or ordering it your way"
                .to_string()
        };
        self.error(
            Diagnostic::error(format!("`compare` cannot order `{shown}` values"), span)
                .with_label("this field has no order")
                .with_help(help),
        );
    }

    fn index_error(&self) -> Type {
        match self.declarations.get("IndexError") {
            Some(Declaration::Class(id)) => Type::Class(*id),
            _ => Type::Error,
        }
    }

    fn file_error(&self) -> Type {
        match self.declarations.get("FileError") {
            Some(Declaration::Class(id)) => Type::Class(*id),
            _ => Type::Error,
        }
    }

    fn resolve_declarations(&mut self, program: &Program) {
        self.awaited_keys = Some(Vec::new());
        let declarations: Vec<&TypeDeclaration> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::TypeDeclaration(declaration) => Some(declaration),
                _ => None,
            })
            .collect();
        for index in 0..declarations.len() {
            self.resolve_type_declaration(index, &declarations);
        }
        // A generic enum's bounds. Its variants and methods declare the same
        // parameters again, and report any mistake in them.
        for item in &program.items {
            if let Item::Enum(enumeration) = item
                && !enumeration.type_parameters.is_empty()
                && let Some(Declaration::Enum(id)) =
                    self.declarations.get(&enumeration.name.name).copied()
            {
                let before = self.type_parameters.len();
                let errors = self.diagnostics.len();
                self.push_type_parameters(&enumeration.type_parameters, &declarations);
                self.diagnostics.truncate(errors);
                self.types.enums[id].type_parameters = self.type_parameters[before..].to_vec();
                self.type_parameters.truncate(before);
            }
        }

        let mut class_index = 0;
        let mut function_index = 0;
        for item in &program.items {
            match item {
                Item::Class(class) => {
                    self.resolve_class(class_index, class, &declarations);
                    class_index += 1;
                }
                Item::Function(function) => {
                    self.resolve_function(function_index, function, &declarations);
                    function_index += 1;
                }
                _ => {}
            }
        }
        self.types.finish_templates();
        self.check_exposures(program);
        self.resolve_enum_methods(program);
        self.types.finish_enums();
        self.require_awaited_keys();
    }

    /// Resolves the signature of the top-level function at `index`.
    fn resolve_function(
        &mut self,
        index: usize,
        function: &Function,
        declarations: &[&TypeDeclaration],
    ) {
        let (signature, _) = self.signature(function, declarations, None);
        self.functions[index] = Arc::new(signature);
        if self.function_type_parameters.len() <= index {
            self.function_type_parameters.resize(index + 1, Vec::new());
        }
        self.function_type_parameters[index] = std::mem::take(&mut self.last_type_parameters);
    }

    /// The methods of an enum are the functions `Enum.method`; those whose
    /// first parameter is `self` are methods of its values.
    fn resolve_enum_methods(&mut self, program: &Program) {
        for item in &program.items {
            if let Item::Enum(enumeration) = item
                && let Some(Declaration::Enum(id)) =
                    self.declarations.get(&enumeration.name.name).copied()
            {
                self.resolve_methods_of(id, enumeration, 0);
            }
        }
    }

    /// Resolves the methods of the enum `id` from the one at `first` on.
    fn resolve_methods_of(&mut self, id: EnumId, enumeration: &Enum, first: usize) {
        for method in &enumeration.methods[first..] {
            let name = format!("{}.{}", enumeration.name.name, method.name);
            let Some(Declaration::Function(index)) = self.declarations.get(&name).copied() else {
                continue;
            };
            let signature = (*self.functions[index]).clone();
            let has_self = signature
                .parameters
                .first()
                .is_some_and(|(parameter, _)| parameter == "self");
            if has_self {
                for &variant in &self.types.enums[id].variants.clone() {
                    let class = &self.types.classes[variant];
                    if class.fields.iter().any(|(field, _)| *field == method.name)
                        || class.methods.iter().any(|other| other.name == method.name)
                    {
                        let class_name = class.name.clone();
                        self.error(
                            Diagnostic::error(
                                format!("`{class_name}` also defines `{}`", method.name),
                                self.class_spans[variant],
                            )
                            .with_label(format!("has its own `{}`", method.name))
                            .with_related(method.span, "the enum's method")
                            .with_help(
                                "a variant cannot replace a method of its enum: rename one of them",
                            ),
                        );
                    }
                }
                let defaults = enum_defaults(&signature, &enumeration.name.name, 1);
                self.types.enums[id].methods.push(Signature {
                    defaults,
                    name: method.name.clone(),
                    parameters: signature.parameters[1..].to_vec(),
                    return_type: signature.return_type,
                });
            } else {
                let defaults = enum_defaults(&signature, &enumeration.name.name, 0);
                self.types.enums[id].static_methods.push(Signature {
                    defaults,
                    name: method.name.clone(),
                    parameters: signature.parameters,
                    return_type: signature.return_type,
                });
            }
        }
    }

    /// Exposed fields may not lead back to their own class, and two of them
    /// may not offer the same member unless the class defines it itself.
    fn check_exposures(&mut self, program: &Program) {
        let classes: Vec<&Class> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Class(class) => Some(class),
                _ => None,
            })
            .collect();
        let field_span = |class: &Class, name: &str| {
            class
                .fields
                .iter()
                .find(|field| field.name.name == name)
                .map_or(class.name.span, |field| field.type_expression.span)
        };
        // Cycles: `class A { expose b: B }` with `class B { expose a: A }`.
        for (id, class) in classes.iter().enumerate() {
            let mut stack: Vec<ClassId> = vec![id];
            let mut seen = vec![id];
            let mut cyclic = false;
            while let Some(current) = stack.pop() {
                let info = &self.types.classes[current];
                for &index in &info.exposed {
                    if let Type::Class(next) = info.fields[index].1 {
                        if next == id {
                            cyclic = true;
                        } else if !seen.contains(&next) {
                            seen.push(next);
                            stack.push(next);
                        }
                    }
                }
            }
            if cyclic {
                self.error(
                    Diagnostic::error(
                        format!("`{}` exposes itself", class.name.name),
                        class.name.span,
                    )
                    .with_label("its exposed fields lead back to this class")
                    .with_help("remove `expose` from one of the fields on the way"),
                );
            }
        }
        // Clear cyclic exposures before anything asks for members, so that
        // looking members up always ends.
        let cyclic: Vec<ClassId> = (0..classes.len())
            .filter(|&id| self.exposes_class(id, id, &mut Vec::new()))
            .collect();
        for id in cyclic {
            self.types.classes[id].exposed.clear();
        }
        // Conflicts between exposed fields.
        for (id, class) in classes.iter().enumerate() {
            let info = self.types.classes[id].clone();
            let mut offered: Vec<(String, String)> = Vec::new();
            let mut reported: Vec<String> = Vec::new();
            for &index in &info.exposed {
                let (field, ty) = &info.fields[index];
                let Some(members) = self.types.members(ty) else {
                    continue;
                };
                let names = members
                    .fields
                    .iter()
                    .map(|(name, _)| name.clone())
                    .chain(members.methods.iter().map(|method| method.name.clone()));
                for name in names {
                    if info.fields.iter().any(|(own, _)| *own == name)
                        || info.methods.iter().any(|method| method.name == name)
                    {
                        continue;
                    }
                    if let Some((_, first)) = offered.iter().find(|(other, _)| *other == name) {
                        if !reported.contains(&name) {
                            reported.push(name.clone());
                            self.error(
                                Diagnostic::error(
                                    format!(
                                        "`{name}` is exposed by both `{first}` and `{field}`"
                                    ),
                                    field_span(class, field),
                                )
                                .with_label(format!("also offers `{name}`"))
                                .with_related(field_span(class, first), format!("offers `{name}`"))
                                .with_help(format!(
                                    "define `{name}` in `{}` itself to choose, or reach it through the field: `value.{first}.{name}`",
                                    class.name.name
                                )),
                            );
                        }
                    } else {
                        offered.push((name, field.clone()));
                    }
                }
            }
        }
    }

    /// Whether `class`'s exposed fields lead to `target`.
    fn exposes_class(&self, class: ClassId, target: ClassId, seen: &mut Vec<ClassId>) -> bool {
        for &index in &self.types.classes[class].exposed {
            if let Type::Class(next) = self.types.classes[class].fields[index].1 {
                if next == target {
                    return true;
                }
                if !seen.contains(&next) {
                    seen.push(next);
                    if self.exposes_class(next, target, seen) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn resolve_type_declaration(
        &mut self,
        index: usize,
        declarations: &[&TypeDeclaration],
    ) -> Type {
        match &self.type_resolutions[index] {
            Resolution::Done(ty) => return ty.clone(),
            Resolution::Resolving => {
                let (name, span) = self.type_declarations[index].clone();
                self.error(
                    Diagnostic::error(format!("type `{name}` refers to itself"), span)
                        .with_label("recursive type")
                        .with_help(
                            "a `type` declaration cannot contain itself; use a class for recursive data, \
                             as in `class Node { next: Node? }`",
                        ),
                );
                self.type_resolutions[index] = Resolution::Done(Type::Error);
                return Type::Error;
            }
            Resolution::Unresolved => {}
        }
        self.type_resolutions[index] = Resolution::Resolving;
        let declaration = declarations[index];
        // The declaration sees only its own type parameters, never those of
        // the function or class where it is first used.
        let outer = std::mem::take(&mut self.type_parameters);
        self.push_type_parameters(&declaration.type_parameters, declarations);
        self.type_declaration_parameters[index] = self.type_parameters.clone();
        let mut ty = self.resolve_type(&declaration.value, declarations);
        self.type_parameters = outer;
        if let Type::Shape(shape) = &ty {
            let mut named = (**shape).clone();
            named.name = Some(declaration.name.name.clone());
            ty = Type::Shape(Arc::new(named));
        }
        if self.type_resolutions[index] == Resolution::Resolving {
            self.type_resolutions[index] = Resolution::Done(ty.clone());
        }
        match &self.type_resolutions[index] {
            Resolution::Done(ty) => ty.clone(),
            _ => Type::Error,
        }
    }

    fn resolve_class(&mut self, id: ClassId, class: &Class, declarations: &[&TypeDeclaration]) {
        let before = self.type_parameters.len();
        self.push_type_parameters(&class.type_parameters, declarations);
        self.types.classes[id].type_parameters = self.type_parameters[before..].to_vec();
        self.resolve_class_members(id, class, declarations);
        self.type_parameters.truncate(before);
    }

    fn resolve_class_members(
        &mut self,
        id: ClassId,
        class: &Class,
        declarations: &[&TypeDeclaration],
    ) {
        let mut fields: Vec<(String, Type)> = Vec::new();
        let mut exposed = Vec::new();
        let mut names: HashMap<String, Span> = HashMap::default();
        for field in &class.fields {
            let ty = self.resolve_type(&field.type_expression, declarations);
            if let Some(previous) = names.insert(field.name.name.clone(), field.name.span) {
                self.duplicate_member(&field.name, previous, &class.name.name);
                continue;
            }
            if field.exposed {
                match &ty {
                    Type::Class(_) | Type::Shape(_) | Type::Error => exposed.push(fields.len()),
                    // A type parameter with a bound exposes the bound's
                    // members; a filled-in class exposes all of its type
                    // argument's.
                    Type::Parameter(parameter) if parameter.bound.is_some() => {
                        exposed.push(fields.len())
                    }
                    _ => self.error(
                        Diagnostic::error(
                            format!("`{}` cannot be exposed", field.name.name),
                            field.type_expression.span,
                        )
                        .with_label(format!("`{}` is not a class or a shape", self.display(&ty)))
                        .with_help(if matches!(ty, Type::Optional(_) | Type::Fallible(..)) {
                            "an exposed field must always hold a value: remove `expose` and reach its members through the field"
                        } else {
                            "only fields whose type is a class, a shape, or a type parameter with a bound can be exposed"
                        }),
                    ),
                }
            }
            fields.push((field.name.name.clone(), ty));
        }
        let mut methods = Vec::new();
        let mut static_methods = Vec::new();
        for method in &class.methods {
            let (signature, has_self) = self.signature(method, declarations, Some(id));
            if let Some(previous) = names.insert(method.name.name.clone(), method.name.span) {
                self.duplicate_member(&method.name, previous, &class.name.name);
                continue;
            }
            if method.name.name == "with" {
                self.error(
                    Diagnostic::error("`with` is built into every class", method.name.span)
                        .with_label("reserved method name")
                        .with_help("`value.with(field = new_value)` makes an updated copy; choose another name"),
                );
                continue;
            }
            // A function that never uses `self` is called on the class
            // (`Counter.zero()`), and on a value too, so that it still counts
            // as a method for shapes (`fun corners() -> Int { 4 }`).
            if !has_self {
                static_methods.push(called_on_class(&signature));
            }
            methods.push(signature);
        }
        let mut required = None;
        for (index, field) in class.fields.iter().enumerate() {
            match (&field.default, required) {
                (Some(_), None) => required = Some(index),
                (None, Some(first)) => {
                    let first: &Field = &class.fields[first];
                    self.error(
                        Diagnostic::error(
                            format!("field `{}` needs a default value", field.name.name),
                            field.name.span,
                        )
                        .with_label("no default")
                        .with_related(first.name.span, "this field before it has one")
                        .with_help("fields with default values come after all the others"),
                    );
                }
                _ => {}
            }
        }
        let defaults = required.map(|required| {
            Arc::new(Defaults {
                owner: DefaultsOwner::Constructor(class.name.name.clone()),
                required,
            })
        });
        for (name, &span) in &names {
            if let Some(member) = self.private_spans.get(&span) {
                self.types
                    .private_members
                    .insert((class.name.name.clone(), name.clone()), *member);
            }
        }
        let info = &mut self.types.classes[id];
        info.defaults = defaults;
        info.fields = fields;
        info.exposed = exposed;
        info.methods = methods;
        info.static_methods = static_methods;
    }

    fn duplicate_member(&mut self, name: &Identifier, previous: Span, class: &str) {
        self.error(
            Diagnostic::error(
                format!("`{class}` has two members named `{}`", name.name),
                name.span,
            )
            .with_label("second member")
            .with_related(previous, "first one here"),
        );
    }

    /// Resolves a function's signature. Returns whether it takes `self`.
    fn signature(
        &mut self,
        function: &Function,
        declarations: &[&TypeDeclaration],
        class: Option<ClassId>,
    ) -> (Signature, bool) {
        let pushed = self.push_type_parameters(&function.type_parameters, declarations);
        let (parameters, has_self) =
            self.parameters(&function.parameters, declarations, class.is_some());
        let return_type = match &function.return_type {
            Some(ty) => self.resolve_type(ty, declarations),
            None => Type::Unit,
        };
        self.last_type_parameters =
            self.type_parameters[self.type_parameters.len() - pushed..].to_vec();
        self.type_parameters
            .truncate(self.type_parameters.len() - pushed);
        let required = function
            .parameters
            .iter()
            .filter(|parameter| matches!(parameter, Parameter::Named { .. }))
            .position(|parameter| {
                matches!(
                    parameter,
                    Parameter::Named {
                        default: Some(_),
                        ..
                    }
                )
            });
        let defaults = required.map(|required| {
            let owner = match class {
                Some(id) => DefaultsOwner::Method {
                    class: self.types.classes[id].name.clone(),
                    method: function.name.name.clone(),
                },
                None => DefaultsOwner::Function(function.name.name.clone()),
            };
            Arc::new(Defaults { owner, required })
        });
        (
            Signature {
                defaults,
                name: function.name.name.clone(),
                parameters,
                return_type,
            },
            has_self,
        )
    }

    /// Brings declared type parameters into scope, resolving their bounds;
    /// returns how many were added, for the caller to remove.
    fn push_type_parameters(
        &mut self,
        declared: &[TypeParameterDeclaration],
        declarations: &[&TypeDeclaration],
    ) -> usize {
        let mut seen: Vec<&str> = Vec::new();
        for parameter in declared {
            if seen.contains(&parameter.name.name.as_str()) {
                self.error(
                    Diagnostic::error(
                        format!("type parameter `{}` is declared twice", parameter.name.name),
                        parameter.name.span,
                    )
                    .with_label("declared again"),
                );
            }
            seen.push(&parameter.name.name);
            let in_entry = parameter.name.span.start < self.entry_end;
            if (in_entry && self.declarations.contains_key(&parameter.name.name))
                || BUILT_IN_TYPES.contains(&parameter.name.name.as_str())
            {
                self.error(
                    Diagnostic::error(
                        format!("type parameter `{}` hides a type", parameter.name.name),
                        parameter.name.span,
                    )
                    .with_label("already a type")
                    .with_help("choose another name for the type parameter"),
                );
            }
            let bound = parameter
                .bound
                .as_ref()
                .map(|bound| self.resolve_type(bound, declarations));
            self.type_parameters.push(Arc::new(TypeParameter {
                name: parameter.name.name.clone(),
                bound,
            }));
        }
        declared.len()
    }

    fn parameters(
        &mut self,
        parameters: &[Parameter],
        declarations: &[&TypeDeclaration],
        in_class: bool,
    ) -> (Vec<(String, Type)>, bool) {
        let mut resolved: Vec<(String, Type)> = Vec::new();
        let mut has_self = false;
        let mut names: HashMap<String, Span> = HashMap::default();
        for (index, parameter) in parameters.iter().enumerate() {
            match parameter {
                Parameter::SelfParameter(span) => {
                    if !in_class {
                        self.error(
                            Diagnostic::error("`self` outside a class", *span)
                                .with_label("not in a method")
                                .with_help("only methods inside a class or a shape take `self`"),
                        );
                    } else if index != 0 {
                        self.error(
                            Diagnostic::error("`self` must be the first parameter", *span)
                                .with_label("move this first"),
                        );
                    } else {
                        has_self = true;
                    }
                }
                Parameter::Named {
                    name,
                    type_expression,
                    ..
                } => {
                    let ty = self.resolve_type(type_expression, declarations);
                    if let Some(previous) = names.insert(name.name.clone(), name.span) {
                        self.error(
                            Diagnostic::error(
                                format!("two parameters are named `{}`", name.name),
                                name.span,
                            )
                            .with_label("second parameter")
                            .with_related(previous, "first one here"),
                        );
                        continue;
                    }
                    resolved.push((name.name.clone(), ty));
                }
            }
        }
        (resolved, has_self)
    }

    // ----- Type expressions ------------------------------------------------

    fn resolve_type(&mut self, ty: &TypeExpression, declarations: &[&TypeDeclaration]) -> Type {
        match &ty.kind {
            TypeKind::Unit => Type::Unit,
            TypeKind::Pack(name) => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "`...{}` is an argument pack, allowed only in an annotation's function",
                            name.name
                        ),
                        ty.span,
                    )
                    .with_label("not expanded"),
                );
                Type::Error
            }
            TypeKind::Named { name, arguments } => {
                self.resolve_named_type(name, arguments, ty.span, declarations)
            }
            TypeKind::Shape(members) => {
                // `Self` in the members is the type of the value.
                self.shape_depth += 1;
                let shape = self.resolve_shape_members(members, declarations);
                self.shape_depth -= 1;
                shape
            }
            TypeKind::Function {
                parameters,
                return_type,
            } => {
                let parameters = parameters
                    .iter()
                    .enumerate()
                    .map(|(index, parameter)| {
                        let name = match &parameter.name {
                            Some(name) => name.name.clone(),
                            None if parameters.len() == 1 => "value".to_string(),
                            None => format!("value{}", index + 1),
                        };
                        (
                            name,
                            self.resolve_type(&parameter.type_expression, declarations),
                        )
                    })
                    .collect();
                let return_type = self.resolve_type(return_type, declarations);
                Type::Shape(Arc::new(Shape {
                    name: None,
                    fields: Vec::new(),
                    methods: vec![Signature {
                        defaults: None,
                        name: "call".to_string(),
                        parameters,
                        return_type,
                    }],
                }))
            }
            TypeKind::Intersection(left, right) => {
                let left_type = self.resolve_type(left, declarations);
                let right_type = self.resolve_type(right, declarations);
                self.intersect(&left_type, left.span, &right_type, right.span)
            }
            TypeKind::Optional(inner) => {
                let inner_type = self.resolve_type(inner, declarations);
                match inner_type {
                    Type::Optional(_) => {
                        self.error(
                            Diagnostic::error("an optional cannot be optional again", ty.span)
                                .with_label(format!(
                                    "`{}` is already optional",
                                    self.display(&inner_type)
                                ))
                                .with_help("when \"absent\" needs a reason, use a failure instead: `T ! E`"),
                        );
                        inner_type
                    }
                    Type::Fallible(..) => {
                        self.error(
                            Diagnostic::error("a failure type cannot be made optional", ty.span)
                                .with_label("`?` around `T ! E`")
                                .with_help("write `T? ! E`: the `!` comes last"),
                        );
                        Type::Error
                    }
                    Type::Unit => {
                        self.error(
                            Diagnostic::error("`Unit` cannot be optional", ty.span)
                                .with_label("`Unit?`")
                                .with_help("use `Bool` to say whether something happened"),
                        );
                        Type::Error
                    }
                    other => Type::optional(other),
                }
            }
            TypeKind::Fallible { success, error } => {
                let success_type = self.resolve_type(success, declarations);
                let error_type = self.resolve_type(error, declarations);
                for (part, span) in [(&success_type, success.span), (&error_type, error.span)] {
                    if matches!(part, Type::Fallible(..)) {
                        self.error(
                            Diagnostic::error("a type can have only one `!`", span)
                                .with_label(format!("`{}` already has one", self.display(part))),
                        );
                        return Type::Error;
                    }
                }
                if matches!(error_type, Type::Optional(_)) {
                    self.error(
                        Diagnostic::error("the error of a failure cannot be optional", error.span)
                            .with_label("optional error type"),
                    );
                    return Type::Error;
                }
                Type::Fallible(Box::new(success_type), Box::new(error_type))
            }
        }
    }

    /// The members of a shape written `{ ... }`.
    fn resolve_shape_members(
        &mut self,
        members: &[ShapeMember],
        declarations: &[&TypeDeclaration],
    ) -> Type {
        let mut shape = Shape::default();
        let mut names: HashMap<String, Span> = HashMap::default();
        for member in members {
            match member {
                ShapeMember::Field(field) => {
                    let field_type = self.resolve_type(&field.type_expression, declarations);
                    if let Some(previous) = names.insert(field.name.name.clone(), field.name.span) {
                        self.duplicate_member(&field.name, previous, "this shape");
                        continue;
                    }
                    shape.fields.push((field.name.name.clone(), field_type));
                }
                ShapeMember::Method(method) => {
                    let (parameters, has_self) =
                        self.parameters(&method.parameters, declarations, true);
                    debug_assert!(has_self, "the parser gives shape methods `self`");
                    let return_type = match &method.return_type {
                        Some(ty) => self.resolve_type(ty, declarations),
                        None => Type::Unit,
                    };
                    if let Some(previous) = names.insert(method.name.name.clone(), method.name.span)
                    {
                        self.duplicate_member(&method.name, previous, "this shape");
                        continue;
                    }
                    shape.methods.push(Signature {
                        defaults: None,
                        name: method.name.name.clone(),
                        parameters,
                        return_type,
                    });
                }
            }
        }
        Type::Shape(Arc::new(shape))
    }

    fn resolve_named_type(
        &mut self,
        name: &Identifier,
        arguments: &[TypeExpression],
        span: Span,
        declarations: &[&TypeDeclaration],
    ) -> Type {
        if name.name == SELF_TYPE
            && arguments.is_empty()
            && !self.declarations.contains_key(SELF_TYPE)
        {
            if self.shape_depth > 0 {
                return self_type();
            }
            self.error(
                Diagnostic::error("`Self` is only known inside a shape", span)
                    .with_label("not in a shape")
                    .with_help(
                        "`Self` stands for the value's own type in a shape: `type Equatable = { fun equals(other: Self) -> Bool }`; elsewhere, name the type",
                    ),
            );
            return Type::Error;
        }
        let generic = matches!(name.name.as_str(), "List" | "Generator" | "Set" | "Map");
        let generic_class = match self.declarations.get(&name.name) {
            Some(Declaration::Class(id)) if !self.types.classes[*id].type_parameters.is_empty() => {
                Some(Generic::Class(*id))
            }
            Some(Declaration::Enum(id)) if !self.types.enums[*id].type_parameters.is_empty() => {
                Some(Generic::Enum(*id))
            }
            _ => None,
        };
        if let Some(generic) = generic_class
            && !self
                .type_parameters
                .iter()
                .any(|parameter| parameter.name == name.name)
        {
            return self.generic_class_type(generic, name, arguments, span, declarations);
        }
        if let Some(Declaration::Type(index)) = self.declarations.get(&name.name).copied()
            && !self.type_declaration_parameters[index].is_empty()
            && !self
                .type_parameters
                .iter()
                .any(|parameter| parameter.name == name.name)
        {
            return self.generic_declaration_type(index, name, arguments, span, declarations);
        }
        let expected_arguments = match name.name.as_str() {
            "Map" => 2,
            _ => usize::from(generic),
        };
        if arguments.len() != expected_arguments {
            let message = if name.name == "Map" {
                Diagnostic::error("`Map` needs two type arguments", span)
                    .with_label("missing key or value type")
                    .with_help("write the key and value types, as in `Map<String, Int>`")
            } else if generic {
                Diagnostic::error(format!("`{}` needs one type argument", name.name), span)
                    .with_label("missing element type")
                    .with_help(format!(
                        "write the element type, as in `{}<Int>`",
                        name.name
                    ))
            } else {
                Diagnostic::error(
                    format!("`{}` does not take type arguments", name.name),
                    span,
                )
                .with_label("unexpected `<...>`")
                .with_help(
                    if matches!(
                        self.declarations.get(&name.name),
                        Some(Declaration::Class(_))
                    ) {
                        format!(
                            "declare type parameters to make it generic, as in `class {}<T>`",
                            name.name
                        )
                    } else {
                        "only `List`, `Generator`, `Map`, `Set` and generic classes take type arguments"
                            .to_string()
                    },
                )
            };
            self.error(message);
            return Type::Error;
        }
        match name.name.as_str() {
            "Int" => return Type::Int,
            "Float" => return Type::Float,
            "Bool" => return Type::Bool,
            "String" => return Type::String,
            "Bytes" => return Type::Bytes,
            "Unit" => return Type::Unit,
            "List" => {
                let element = self.resolve_type(&arguments[0], declarations);
                return Type::List(Box::new(element));
            }
            "Generator" => {
                let element = self.resolve_type(&arguments[0], declarations);
                return Type::Generator(Box::new(element));
            }
            "Set" => {
                let element = self.resolve_type(&arguments[0], declarations);
                self.require_key(&element, arguments[0].span, "set items");
                return Type::Set(Box::new(element));
            }
            "Map" => {
                let key = self.resolve_type(&arguments[0], declarations);
                self.require_key(&key, arguments[0].span, "map keys");
                let value = self.resolve_type(&arguments[1], declarations);
                return Type::Map(Box::new(key), Box::new(value));
            }
            _ => {}
        }
        if let Some(parameter) = self
            .type_parameters
            .iter()
            .rev()
            .find(|parameter| parameter.name == name.name)
        {
            return Type::Parameter(parameter.clone());
        }
        match self.declarations.get(&name.name).copied() {
            Some(Declaration::Class(id)) => Type::Class(id),
            Some(Declaration::Enum(id)) => Type::Enum(id),
            Some(Declaration::Type(index)) => self.resolve_type_declaration(index, declarations),
            Some(Declaration::Function(_)) => {
                self.error(
                    Diagnostic::error(
                        format!("`{}` is a function, not a type", name.name),
                        name.span,
                    )
                    .with_label("not a type")
                    .with_help(
                        "to accept a function, use a shape with a `call` method, \
                             such as `{ fun call(value: Int) -> Int }`",
                    ),
                );
                Type::Error
            }
            None => {
                let mut candidates: Vec<&str> = BUILT_IN_TYPES.to_vec();
                candidates.extend(self.declarations.iter().filter_map(|(name, declaration)| {
                    matches!(
                        declaration,
                        Declaration::Class(_) | Declaration::Type(_) | Declaration::Enum(_)
                    )
                    .then_some(name.as_str())
                }));
                let mut diagnostic =
                    Diagnostic::error(format!("unknown type `{}`", name.name), name.span)
                        .with_label("not declared");
                if let Some(suggestion) = closest(&name.name, candidates) {
                    diagnostic = diagnostic.with_help(format!("did you mean `{suggestion}`?"));
                }
                self.error(diagnostic);
                Type::Error
            }
        }
    }

    fn intersect(&mut self, left: &Type, left_span: Span, right: &Type, right_span: Span) -> Type {
        if left.is_error() || right.is_error() {
            return Type::Error;
        }
        let mut shape = Shape::default();
        self.combined_classes |= matches!(left, Type::Class(_)) || matches!(right, Type::Class(_));
        for (ty, span) in [(left, left_span), (right, right_span)] {
            let members = match ty {
                Type::Class(_) | Type::Shape(_) => {
                    Arc::unwrap_or_clone(self.types.members(ty).unwrap_or_default())
                }
                _ => {
                    self.error(
                        Diagnostic::error("`&` combines shapes", span)
                            .with_label(format!("`{}` is not a shape", self.display(ty)))
                            .with_help(
                                "both sides of `&` must be shapes, `type` names or class names",
                            ),
                    );
                    return Type::Error;
                }
            };
            for (name, field_type) in members.fields {
                match shape.fields.iter().find(|(other, _)| *other == name) {
                    Some((_, existing)) if *existing != field_type => {
                        let message = format!(
                            "field `{name}` is `{}` on one side of `&` and `{}` on the other",
                            self.display(existing),
                            self.display(&field_type)
                        );
                        self.error(
                            Diagnostic::error(message, left_span.to(right_span))
                                .with_label("conflicting field"),
                        );
                        return Type::Error;
                    }
                    Some(_) => {}
                    None => shape.fields.push((name, field_type)),
                }
            }
            for method in members.methods {
                match shape.methods.iter().find(|other| other.name == method.name) {
                    Some(existing) if *existing != method => {
                        let message = format!(
                            "method `{}` has different signatures on each side of `&`",
                            method.name
                        );
                        self.error(
                            Diagnostic::error(message, left_span.to(right_span))
                                .with_label("conflicting method"),
                        );
                        return Type::Error;
                    }
                    Some(_) => {}
                    None => shape.methods.push(method),
                }
            }
        }
        Type::Shape(Arc::new(shape))
    }

    // ----- Bodies ----------------------------------------------------------

    /// `Box<Int>`: a generic class with its type arguments.
    fn generic_class_type(
        &mut self,
        generic: Generic,
        name: &Identifier,
        arguments: &[TypeExpression],
        span: Span,
        declarations: &[&TypeDeclaration],
    ) -> Type {
        let parameters = match generic {
            Generic::Class(class) => self.types.classes[class].type_parameters.clone(),
            Generic::Enum(enumeration) => self.types.enums[enumeration].type_parameters.clone(),
        };
        if arguments.len() != parameters.len() {
            let names: Vec<&str> = parameters.iter().map(|p| p.name.as_str()).collect();
            let count = parameters.len();
            let noun = if count == 1 {
                "type argument"
            } else {
                "type arguments"
            };
            self.error(
                Diagnostic::error(format!("`{}` needs {count} {noun}", name.name), span)
                    .with_label(format!("given {}", arguments.len()))
                    .with_help(format!("write `{}<{}>`", name.name, names.join(", "))),
            );
            return Type::Error;
        }
        let resolved: Vec<Type> = arguments
            .iter()
            .map(|argument| self.resolve_type(argument, declarations))
            .collect();
        if resolved.iter().any(|ty| matches!(ty, Type::Error)) {
            return Type::Error;
        }
        let bindings: Vec<(String, Type)> = parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .zip(resolved.iter().cloned())
            .collect();
        // Bounds are known once the class is resolved; a use before that
        // (in an earlier class) is checked at its constructor calls.
        self.check_bounds(&parameters, &bindings, span);
        match generic {
            Generic::Class(class) => Type::Class(self.types.instantiate(class, resolved)),
            Generic::Enum(enumeration) => {
                Type::Enum(self.types.instantiate_enum(enumeration, resolved))
            }
        }
    }

    /// `Source<Int>` for `type Source<T> = { fun next() -> T? }`: the
    /// declaration with its parameters replaced by the arguments.
    fn generic_declaration_type(
        &mut self,
        index: usize,
        name: &Identifier,
        arguments: &[TypeExpression],
        span: Span,
        declarations: &[&TypeDeclaration],
    ) -> Type {
        let count = self.type_declaration_parameters[index].len();
        if arguments.len() != count {
            let names: Vec<String> = self.type_declaration_parameters[index]
                .iter()
                .map(|parameter| parameter.name.clone())
                .collect();
            let noun = if count == 1 {
                "type argument"
            } else {
                "type arguments"
            };
            self.error(
                Diagnostic::error(format!("`{}` needs {count} {noun}", name.name), span)
                    .with_label(format!("given {}", arguments.len()))
                    .with_help(format!("write `{}<{}>`", name.name, names.join(", "))),
            );
            return Type::Error;
        }
        let body = self.resolve_type_declaration(index, declarations);
        let resolved: Vec<Type> = arguments
            .iter()
            .map(|argument| self.resolve_type(argument, declarations))
            .collect();
        if matches!(body, Type::Error) || resolved.iter().any(|ty| matches!(ty, Type::Error)) {
            return Type::Error;
        }
        let parameters = self.type_declaration_parameters[index].clone();
        let bindings: Vec<(String, Type)> = parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .zip(resolved.iter().cloned())
            .collect();
        self.check_bounds(&parameters, &bindings, span);
        let ty = self.types.substitute(&body, &bindings);
        match ty {
            Type::Shape(shape) => {
                let shown: Vec<String> = resolved.iter().map(|ty| self.display(ty)).collect();
                let mut named = (*shape).clone();
                named.name = Some(format!("{}<{}>", name.name, shown.join(", ")));
                Type::Shape(Arc::new(named))
            }
            other => other,
        }
    }

    /// Reports each type argument that does not fit its parameter's bound.
    fn check_bounds(
        &mut self,
        parameters: &[Arc<TypeParameter>],
        bindings: &[(String, Type)],
        span: Span,
    ) {
        for parameter in parameters {
            let (Some(bound), Some((_, actual))) = (
                &parameter.bound,
                bindings.iter().find(|(name, _)| *name == parameter.name),
            ) else {
                continue;
            };
            let actual = actual.clone();
            let bound = self.types.substitute(bound, bindings);
            if !self.types.fits(&actual, &bound) {
                let actual_name = self.types.display(&actual);
                let bound_name = self.types.display(&bound);
                let message = format!(
                    "`{actual_name}` does not fit `{bound_name}`, the bound of `{}`",
                    parameter.name
                );
                let mut diagnostic = Diagnostic::error(message, span).with_label("bound not met");
                if let Some(missing) = self.types.missing_member(&actual, &bound) {
                    diagnostic = diagnostic.with_help(missing);
                }
                self.error(diagnostic);
            }
        }
    }

    /// Checks the bodies of the units marked in `stale`, the script's last.
    fn check_bodies(
        &mut self,
        program: &Program,
        units: &mut [again::Unit],
        stale: &[bool],
        checked: &mut Checked,
    ) {
        let mut class_index = 0;
        let mut function_index = 0;
        let mut index = 0;
        for item in &program.items {
            match item {
                Item::Statement(_) => continue,
                Item::Function(function) => {
                    if stale[index] {
                        let signature = self.functions[function_index].clone();
                        self.check_function(function, &signature, None);
                    }
                    function_index += 1;
                }
                Item::Class(class) => {
                    if stale[index] {
                        self.check_class(class, class_index);
                    }
                    class_index += 1;
                }
                _ => {}
            }
            if stale[index] {
                self.settle(&mut units[index], checked);
            }
            index += 1;
        }
        if stale[index] {
            self.check_script(program);
            self.settle(&mut units[index], checked);
        }
    }

    /// Checks the default values and the methods of a class.
    fn check_class(&mut self, class: &Class, class_index: ClassId) {
        let before = self.type_parameters.len();
        let own = self.types.classes[class_index].type_parameters.clone();
        self.type_parameters.extend(own);
        self.check_field_defaults(class, class_index);
        for method in &class.methods {
            let info = &self.types.classes[class_index];
            let signature = info
                .methods
                .iter()
                .chain(&info.static_methods)
                .find(|signature| signature.name == method.name.name)
                .cloned();
            if let Some(signature) = signature {
                self.check_function(method, &signature, Some(class_index));
            }
        }
        self.type_parameters.truncate(before);
    }

    /// Checks the script: every top-level statement, in order.
    fn check_script(&mut self, program: &Program) {
        let statements: Vec<&Statement> = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Statement(statement) => Some(statement),
                _ => None,
            })
            .collect();
        self.context = Some(Context {
            return_type: Type::Fallible(Box::new(Type::Unit), Box::new(Type::printable())),
            is_script: true,
            self_class: None,
            bindings: Vec::new(),
            atomic_depth: 0,
            resources: Vec::new(),
        });
        self.locals.clear();
        self.consumed.clear();
        self.scopes = vec![Vec::new()];
        let count = statements.len();
        for (index, statement) in statements.into_iter().enumerate() {
            let last = index + 1 == count;
            let ty = self.statement(statement, false);
            if last && let Statement::Expression(expression) = statement {
                self.ignored_failure(&ty, expression.span);
            }
            self.narrow_after(statement);
        }
        self.report_unhandled_bindings();
        let context = self.context.take().expect("script context");
        self.script_bindings = context.bindings;
    }

    fn check_function(
        &mut self,
        function: &Function,
        signature: &Signature,
        class: Option<ClassId>,
    ) {
        let has_self = function
            .parameters
            .iter()
            .any(|parameter| matches!(parameter, Parameter::SelfParameter(_)));
        self.context = Some(Context {
            return_type: signature.return_type.clone(),
            is_script: false,
            self_class: if has_self { class } else { None },
            bindings: Vec::new(),
            atomic_depth: 0,
            resources: Vec::new(),
        });
        self.locals.clear();
        self.consumed.clear();
        self.scopes = vec![Vec::new()];
        // Type parameters, for annotations in the body. Their bounds were
        // checked with the signature.
        let pushed = function.type_parameters.len();
        for parameter in &function.type_parameters {
            let bound = parameter.bound.as_ref().map(|bound| {
                let errors = self.diagnostics.len();
                let ty = self.resolve_type(bound, &[]);
                self.diagnostics.truncate(errors);
                ty
            });
            self.type_parameters.push(Arc::new(TypeParameter {
                name: parameter.name.name.clone(),
                bound,
            }));
        }
        for parameter in &function.parameters {
            if let Parameter::Named { name, default, .. } = parameter
                && let Some((_, ty)) = signature
                    .parameters
                    .iter()
                    .find(|(parameter, _)| *parameter == name.name)
            {
                // A default value sees the parameters before it.
                if let Some(default) = default {
                    let later = later_parameters(&function.parameters, &name.name);
                    self.check_default(default, ty, &name.name, &later);
                }
                let index = self.push_local(&name.name, ty.clone(), name.span, None);
                // Parameters are the caller's business: an unused fallible
                // parameter is not an ignored failure.
                self.locals[index].used = true;
            }
        }

        let hint = std::mem::replace(&mut self.item_hint, items_type(&signature.return_type));
        let body_type = self.block_contents(&function.body, true);
        self.item_hint = hint;
        self.type_parameters
            .truncate(self.type_parameters.len() - pushed);
        self.check_returned(function, signature, &body_type);
        self.report_unhandled_bindings();
        let context = self.context.take().expect("function context");
        self.function_bindings
            .insert((class, function.name.name.clone()), context.bindings);
    }

    /// Checks the default value of a parameter or a field against its type.
    fn check_default(
        &mut self,
        default: &Expression,
        expected: &Type,
        name: &str,
        later: &[String],
    ) {
        let errors = self.diagnostics.len();
        let hint = std::mem::replace(&mut self.item_hint, items_type(expected));
        let ty = self.expression(default, true);
        self.item_hint = hint;
        // Naming one that comes after is the likely mistake.
        for diagnostic in &mut self.diagnostics[errors..] {
            if let Some(unknown) = diagnostic
                .message
                .strip_prefix("unknown name `")
                .and_then(|rest| rest.strip_suffix('`'))
                && later.iter().any(|name| name == unknown)
            {
                diagnostic.label = "comes later".to_string();
                diagnostic.help = vec![format!(
                    "a default value can only use what comes before it: move `{unknown}` before `{name}`"
                )];
            }
        }
        if !self.types.fits(&ty, expected) {
            self.mismatch(
                &ty,
                expected,
                default.span,
                &format!("the default value of `{name}`"),
            );
        }
    }

    /// Checks the default values of a class's fields, each with the fields
    /// before it in view, as if they were parameters of the constructor.
    fn check_field_defaults(&mut self, class: &Class, class_index: ClassId) {
        if class.fields.iter().all(|field| field.default.is_none()) {
            return;
        }
        let fields = self.types.classes[class_index].fields.clone();
        self.context = Some(Context {
            return_type: Type::Class(class_index),
            is_script: false,
            self_class: None,
            bindings: Vec::new(),
            atomic_depth: 0,
            resources: Vec::new(),
        });
        self.locals.clear();
        self.consumed.clear();
        self.scopes = vec![Vec::new()];
        for field in &class.fields {
            let Some((_, ty)) = fields.iter().find(|(name, _)| *name == field.name.name) else {
                continue;
            };
            if let Some(default) = &field.default {
                let later: Vec<String> = class
                    .fields
                    .iter()
                    .skip_while(|other| other.name.name != field.name.name)
                    .map(|other| other.name.name.clone())
                    .collect();
                self.check_default(default, ty, &field.name.name, &later);
            }
            let index = self.push_local(&field.name.name, ty.clone(), field.name.span, None);
            self.locals[index].used = true;
        }
        self.context = None;
    }

    /// Reports the item of the list literal `value` that is not what
    /// `expected` lists, when its items are of types with nothing in
    /// common: their list's own type (`List<{}>`) says nothing. Gives
    /// whether it did.
    fn misfit_item(&mut self, value: &Expression, actual: &Type, expected: &Type) -> bool {
        let made_up = matches!(actual, Type::List(element)
            if matches!(&**element, Type::Shape(shape) if shape.name.is_none()));
        let (ExpressionKind::List(items), true, Some(wanted)) =
            (&value.kind, made_up, items_type(expected))
        else {
            return false;
        };
        let misfit = items.iter().find_map(|item| {
            let ty = self.expression_types.get(&item.span)?;
            (!self.types.fits(ty, &wanted)).then(|| (ty.clone(), item.span))
        });
        let Some((ty, span)) = misfit else {
            return false;
        };
        let context = format!("an item of a `{}`", self.display(expected));
        self.mismatch(&ty, &wanted, span, &context);
        true
    }

    /// Checks what a body gives back against the declared return type.
    fn check_returned(&mut self, function: &Function, signature: &Signature, body_type: &Type) {
        let body_type = body_type.clone();
        let return_type = signature.return_type.clone();
        let end_span = function
            .body
            .statements
            .last()
            .map_or(function.body.span, statement_span);
        let unit_success = match &return_type {
            Type::Unit => true,
            Type::Fallible(success, _) => **success == Type::Unit,
            _ => false,
        };
        if unit_success {
            // A Unit function discards the value of its last statement, but
            // must not discard a failure its own type cannot carry.
            match (&body_type, &return_type) {
                (Type::Fallible(_, error), Type::Fallible(_, expected_error)) => {
                    if !self.types.fits(error, expected_error) {
                        self.mismatch(
                            &body_type,
                            &return_type,
                            end_span,
                            "the last expression can fail with an error the function cannot return",
                        );
                    }
                }
                (Type::Fallible(..), _) => self.ignored_failure(&body_type, end_span),
                _ => {}
            }
        } else if !self.types.fits(&body_type, &return_type) {
            if let Some(Statement::Expression(last)) = function.body.statements.last()
                && self.misfit_item(last, &body_type, &return_type)
            {
                return;
            }
            let message = format!(
                "`{}` returns `{}`, but its body ends with `{}`",
                function.name.name,
                self.display(&return_type),
                self.display(&body_type)
            );
            let mut diagnostic = Diagnostic::error(message, end_span)
                .with_label(format!("this is `{}`", self.display(&body_type)))
                .with_related(
                    function
                        .return_type
                        .as_ref()
                        .map_or(function.name.span, |ty| ty.span),
                    "return type declared here",
                );
            for help in self.mismatch_help(&body_type, &return_type) {
                diagnostic = diagnostic.with_help(help);
            }
            self.error(diagnostic);
        }
    }

    fn report_unhandled_bindings(&mut self) {
        self.report_unhandled_bindings_from(0);
    }

    fn report_unhandled_bindings_from(&mut self, start: usize) {
        // In `dst repl` the value was shown: what it held is told.
        if std::env::var_os("DESTRIER_SESSION").is_some() {
            return;
        }
        let unhandled: Vec<(String, Span, Type)> = self
            .locals
            .iter()
            .skip(start)
            .filter(|local| {
                local.origin.is_none() && !local.used && matches!(local.ty, Type::Fallible(..))
            })
            .map(|local| (local.name.clone(), local.span, local.ty.clone()))
            .collect();
        for (name, span, ty) in unhandled {
            self.error(
                Diagnostic::error(format!("the possible failure in `{name}` is never handled"), span)
                    .with_label(format!("`{name}` is `{}`", self.display(&ty)))
                    .with_help(format!(
                        "use it: pass it up with `{name}!`, or check it with `{name}! {{ }} else {{ }}` or `match`"
                    )),
            );
        }
    }

    // ----- Scopes ----------------------------------------------------------

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|scope| scope.iter().rev())
            .copied()
            .find(|&index| self.locals[index].name == name)
    }

    fn push_local(&mut self, name: &str, ty: Type, span: Span, origin: Option<usize>) -> usize {
        self.locals.push(Local {
            name: name.to_string(),
            ty,
            span,
            used: false,
            origin,
            loop_depth: self.loop_depth,
            function: None,
        });
        let index = self.locals.len() - 1;
        self.scopes
            .last_mut()
            .expect("there is always a scope")
            .push(index);
        index
    }

    /// Binds a new name, refusing one that is still in scope.
    fn bind(&mut self, name: &str, ty: Type, span: Span) {
        if let Some(previous) = self.lookup(name) {
            let previous_span = self.locals[previous].span;
            self.error(
                Diagnostic::error(format!("`{name}` is already bound"), span)
                    .with_label("bound again here")
                    .with_related(previous_span, "first bound here")
                    .with_help(
                        "bindings never change, so a name still in scope cannot be bound again; choose a new name",
                    ),
            );
            return;
        }
        self.push_local(name, ty, span, None);
    }

    /// Gives a name a more precise type inside a branch (`user? { ... }`).
    /// A path of fields (`item.supplier`, from [`Checker::path_key`]) is
    /// narrowed the same way, as a local named by the path: nothing can
    /// change, so every read of the path gives the same value.
    fn narrow(&mut self, name: &str, ty: Type) {
        if let Some((root, _)) = name.split_once('.') {
            if let Some(index) = self.lookup(root) {
                let origin = self.locals[index].origin.unwrap_or(index);
                let span = self.locals[index].span;
                self.push_local(name, ty, span, Some(origin));
            } else if root == "self" {
                // `self` is not a local: the path stands on its own, and is
                // never reported as unused.
                let index = self.push_local(name, ty, Span::default(), None);
                self.locals[index].used = true;
            }
            return;
        }
        if let Some(index) = self.lookup(name) {
            let origin = self.locals[index].origin.unwrap_or(index);
            let span = self.locals[index].span;
            self.push_local(name, ty, span, Some(origin));
        }
    }

    /// The narrowed types a condition gives names and paths when it is
    /// `outcome`: `x is none` false gives `x` without `none`, `x is
    /// Failure(_)` false without the failure, `!` swaps, `||` false and `&&`
    /// true give what both sides give.
    fn condition_facts(
        &self,
        condition: &Expression,
        outcome: bool,
        facts: &mut Vec<(String, Type)>,
    ) {
        match &condition.kind {
            ExpressionKind::Is { value, pattern } if !outcome => {
                let Some(name) = self.path_key(value) else {
                    return;
                };
                let Some(ty) = self.expression_types.get(&value.span) else {
                    return;
                };
                let Parts {
                    success,
                    optional,
                    error,
                } = parts(ty);
                let narrowed = match &pattern.kind {
                    PatternKind::None if optional => rebuild(&success, false, error.as_ref()),
                    PatternKind::Failure(_) if error.is_some() => rebuild(&success, optional, None),
                    _ => return,
                };
                match facts.iter_mut().find(|(known, _)| *known == name) {
                    // `x is none || x is Failure(_)`: neither.
                    Some((_, known)) => {
                        let both = parts(known);
                        let this = parts(&narrowed);
                        *known = rebuild(
                            &both.success,
                            both.optional && this.optional,
                            if this.error.is_some() {
                                both.error.as_ref()
                            } else {
                                None
                            },
                        );
                    }
                    None => facts.push((name, narrowed)),
                }
            }
            ExpressionKind::Unary {
                operator: UnaryOperator::Not,
                operand,
            } => self.condition_facts(operand, !outcome, facts),
            ExpressionKind::Binary {
                operator: BinaryOperator::Or,
                left,
                right,
            } if !outcome => {
                self.condition_facts(left, false, facts);
                self.condition_facts(right, false, facts);
            }
            ExpressionKind::Binary {
                operator: BinaryOperator::And,
                left,
                right,
            } if outcome => {
                self.condition_facts(left, true, facts);
                self.condition_facts(right, true, facts);
            }
            _ => {}
        }
    }

    /// What a presence check narrows: a name, or a path of fields from a
    /// name or `self` (`item.supplier`, `self.owner.email`).
    fn path_key(&self, expression: &Expression) -> Option<String> {
        match &expression.kind {
            ExpressionKind::Name(name) => Some(name.clone()),
            ExpressionKind::SelfValue => Some("self".to_string()),
            ExpressionKind::Field { object, field } => {
                let object = self.path_key(object)?;
                // A class's static method (`Zone.utc`) is not a path.
                let root = object.split('.').next().unwrap_or_default();
                if root != "self" && self.lookup(root).is_none() {
                    return None;
                }
                Some(format!("{object}.{}", field.name))
            }
            _ => None,
        }
    }

    /// The type of a field read: its narrowed type when the path is narrowed
    /// here, recorded for code generation.
    fn narrowed_path(&mut self, expression: &Expression, ty: Type) -> Type {
        let Some(key) = self.path_key(expression) else {
            return ty;
        };
        let Some(index) = self.lookup(&key) else {
            return ty;
        };
        self.mark_used(index);
        let narrowed = self.locals[index].ty.clone();
        let before = parts(&ty);
        let after = parts(&narrowed);
        let none = before.optional && !after.optional;
        let failure = before.error.is_some() && after.error.is_none();
        if ty.is_error() || !(none || failure) {
            return ty;
        }
        self.narrowed_fields
            .insert(expression.span, (none, failure));
        narrowed
    }

    fn mark_used(&mut self, index: usize) {
        self.locals[index].used = true;
        if let Some(origin) = self.locals[index].origin {
            self.locals[origin].used = true;
        }
    }

    /// Records a use of a generator. A generator runs when it is consumed,
    /// and only once: using it again, or inside a loop that would use it on
    /// every iteration, is an error.
    fn consume(&mut self, name: &str, index: usize, span: Span) {
        if !is_generator(&self.locals[index].ty) {
            return;
        }
        let root = self.locals[index].origin.unwrap_or(index);
        let help = "a generator runs only once: call `.to_list()` once and use the list";
        if self.loop_depth > self.locals[root].loop_depth {
            self.error(
                Diagnostic::error(format!("generator `{name}` is used inside a loop"), span)
                    .with_label("would be consumed on every iteration")
                    .with_related(self.locals[root].span, "bound outside the loop")
                    .with_help(help),
            );
            return;
        }
        if let Some(&first) = self.consumed.get(&root) {
            self.error(
                Diagnostic::error(format!("generator `{name}` is already consumed"), span)
                    .with_label("used again here")
                    .with_related(first, "consumed here")
                    .with_help(help),
            );
            return;
        }
        self.consumed.insert(root, span);
    }

    /// Starts the next of several branches, only one of which runs: the
    /// generators it consumes are those consumed before the branches.
    fn next_branch(&mut self, before: &HashMap<usize, Span>, done: &mut HashMap<usize, Span>) {
        for (root, span) in std::mem::replace(&mut self.consumed, before.clone()) {
            done.entry(root).or_insert(span);
        }
    }

    /// After the last branch: a generator consumed in any branch is consumed.
    fn end_branches(&mut self, done: HashMap<usize, Span>) {
        for (root, span) in done {
            self.consumed.entry(root).or_insert(span);
        }
    }

    fn context(&self) -> &Context {
        self.context.as_ref().expect("checking inside a body")
    }

    // ----- Statements ------------------------------------------------------

    /// Checks a block in a new scope and returns its value's type.
    fn block(&mut self, block: &Block, used: bool) -> Type {
        self.push_scope();
        let ty = self.block_contents(block, used);
        self.pop_scope();
        ty
    }

    fn block_contents(&mut self, block: &Block, used: bool) -> Type {
        let mut ty = Type::Unit;
        let count = block.statements.len();
        for (index, statement) in block.statements.iter().enumerate() {
            let last = index + 1 == count;
            ty = self.statement(statement, last && used);
            if !last && let Statement::Expression(expression) = statement {
                self.ignored_failure(&ty, expression.span);
            }
            self.narrow_after(statement);
        }
        match block.statements.last() {
            Some(Statement::Expression(_)) => ty,
            _ => Type::Unit,
        }
    }

    /// After `if user is none { return 0 }` or `user? { } else { fail error }`,
    /// `user` is known to be present for the rest of the block.
    fn narrow_after(&mut self, statement: &Statement) {
        let Some((span, narrowed)) = self.exit_narrowing.take() else {
            return;
        };
        if let Statement::Expression(expression) = statement
            && expression.span == span
        {
            for (name, ty) in narrowed {
                self.narrow(&name, ty);
            }
        }
    }

    fn statement(&mut self, statement: &Statement, used: bool) -> Type {
        match statement {
            Statement::Function(function) => {
                self.local_function(function);
                Type::Unit
            }
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                let hint = self.item_hint.take();
                let annotated = type_expression.as_ref().map(|annotation| {
                    let annotated = self.resolve_type(annotation, &[]);
                    self.annotations.insert(annotation.span, annotated.clone());
                    annotated
                });
                let awaited = match &annotated {
                    Some(annotated) => self.await_function(value, annotated),
                    None => self.function_hint.take(),
                };
                self.item_hint = annotated.as_ref().and_then(items_type);
                let value_type = self.expression(value, true);
                self.function_hint = awaited;
                self.item_hint = hint;
                let ty = match annotated {
                    Some(annotated) => {
                        if !self.types.fits(&value_type, &annotated)
                            && !self.misfit_item(value, &value_type, &annotated)
                        {
                            self.mismatch(
                                &value_type,
                                &annotated,
                                value.span,
                                &format!(
                                    "`{}` is declared as `{}`",
                                    name.name,
                                    self.display(&annotated)
                                ),
                            );
                        }
                        annotated
                    }
                    None => {
                        match &value_type {
                            Type::None => {
                                self.error(
                                Diagnostic::error(
                                    format!("the type of `{}` cannot be worked out from `none` alone", name.name),
                                    value.span,
                                )
                                .with_label("`none` of what?")
                                .with_help(format!("write the type: `{}: User? = none`", name.name)),
                            );
                                Type::Error
                            }
                            Type::Map(key, _) | Type::Set(key) if **key == Type::Never => {
                                let example = if matches!(value_type, Type::Map(..)) {
                                    "Map<String, Int> = Map()"
                                } else {
                                    "Set<Int> = Set()"
                                };
                                self.error(
                                Diagnostic::error(
                                    format!("the type of `{}` cannot be worked out from an empty collection", name.name),
                                    value.span,
                                )
                                .with_label("of what?")
                                .with_help(format!("write the type: `{}: {example}`", name.name)),
                            );
                                Type::Error
                            }
                            Type::List(element) if **element == Type::Never => {
                                self.error(
                                Diagnostic::error(
                                    format!("the type of `{}` cannot be worked out from an empty list", name.name),
                                    value.span,
                                )
                                .with_label("a list of what?")
                                .with_help(format!("write the type: `{}: List<Int> = []`", name.name)),
                            );
                                Type::Error
                            }
                            Type::Unit if !matches!(value.kind, ExpressionKind::Unit) => {
                                self.error(
                                    Diagnostic::error(
                                        format!("`{}` would hold no value", name.name),
                                        value.span,
                                    )
                                    .with_label("this produces `Unit`")
                                    .with_help(
                                        "call it as a statement instead of binding its result",
                                    ),
                                );
                                Type::Unit
                            }
                            Type::Never => Type::Error,
                            _ => value_type,
                        }
                    }
                };
                self.bind(&name.name, ty.clone(), name.span);
                if let Some(context) = self.context.as_mut() {
                    context.bindings.push((name.name.clone(), ty));
                }
                Type::Unit
            }
            Statement::Expression(expression) => self.expression(expression, used),
        }
    }

    /// Reports a failure that is dropped on the floor.
    fn ignored_failure(&mut self, ty: &Type, span: Span) {
        if let Type::Fallible(..) = ty {
            self.error(
                Diagnostic::error("this can fail, but the failure is ignored", span)
                    .with_label(format!("this is `{}`", self.display(ty)))
                    .with_help(
                        "pass it up with `!`, or handle it with `match` or `value! { } else { }`",
                    ),
            );
        }
    }

    // ----- Expressions -----------------------------------------------------

    /// Checks an expression and returns its type. `used` is false when the
    /// value is thrown away, such as a statement in the middle of a block;
    /// branches then do not need to agree on a type.
    fn expression(&mut self, expression: &Expression, used: bool) -> Type {
        let mut ty = self.expression_type(expression, used);
        if let Some(item) = self.item_hint.clone()
            && crate::items::is_item(expression.span)
            && let Some((name, converted)) = self.converts_item(&ty, &item)
        {
            self.item_conversions.insert(expression.span, name);
            ty = converted;
        }
        self.expression_types.insert(expression.span, ty.clone());
        self.typed.push(expression.span);
        ty
    }

    /// Checks what a `for`, an `if` or a `match` inside a list goes by: the
    /// items of a list written there are not items of the list around it.
    fn outside_items(&mut self, expression: &Expression) -> Type {
        let hint = self.item_hint.take();
        let ty = self.expression(expression, true);
        self.item_hint = hint;
        ty
    }

    /// The type that converts a list item of type `ty` to `item`: `item`'s
    /// class or enum, when `ty` does not fit it and it has a static
    /// `from` taking `ty`.
    fn converts_item(&mut self, ty: &Type, item: &Type) -> Option<((String, bool), Type)> {
        if ty.is_error() || *ty == Type::Never || self.types.fits(ty, item) {
            return None;
        }
        // What `from` gives: the class or enum, with its type parameters
        // left to the code around (`Never`, as an empty list's item).
        let (name, parameter, converted) = match item {
            Type::Class(class) => {
                let info = &self.types.classes[*class];
                let base = info.instance_of.as_ref().map_or(*class, |(base, _)| *base);
                let info = &self.types.classes[base];
                let from = info
                    .static_methods
                    .iter()
                    .find(|method| method.name == "from")?;
                let [(_, parameter)] = from.parameters.as_slice() else {
                    return None;
                };
                let parameter = parameter.clone();
                let name = info.name.clone();
                let count = info.type_parameters.len();
                let converted = if count == 0 {
                    Type::Class(base)
                } else {
                    Type::Class(self.types.instantiate(base, vec![Type::Never; count]))
                };
                ((name, false), parameter, converted)
            }
            Type::Enum(id) => {
                let info = &self.types.enums[*id];
                let base = info.instance_of.as_ref().map_or(*id, |(base, _)| *base);
                let info = &self.types.enums[base];
                let from = info
                    .static_methods
                    .iter()
                    .find(|method| method.name == "from")?;
                let [(_, parameter)] = from.parameters.as_slice() else {
                    return None;
                };
                let parameter = parameter.clone();
                let name = info.name.clone();
                let count = info.type_parameters.len();
                let converted = if count == 0 {
                    Type::Enum(base)
                } else {
                    Type::Enum(self.types.instantiate_enum(base, vec![Type::Never; count]))
                };
                ((name, true), parameter, converted)
            }
            _ => return None,
        };
        self.types.fits(ty, &parameter).then_some((name, converted))
    }

    /// `with name = value, ... { body }`: each value is bound for the block
    /// and closed after it. The value is the block's, with the failures of
    /// `close()` added when it can fail.
    fn with_expression(&mut self, bindings: &[WithBinding], body: &Block, used: bool) -> Type {
        self.push_scope();
        let mut failures: Vec<(Type, Span)> = Vec::new();
        let mut resources = Vec::new();
        for binding in bindings {
            let ty = self.expression(&binding.value, true);
            let ty = match ty {
                Type::Optional(_) | Type::None => {
                    self.error(
                        Diagnostic::error("a resource of `with` may be absent", binding.value.span)
                            .with_label(format!("this is `{}`", self.display(&ty)))
                            .with_help("pass absence up with `?`, or give a default with `??`: the block only runs with a value"),
                    );
                    Type::Error
                }
                Type::Fallible(..) => {
                    self.error(
                        Diagnostic::error("a resource of `with` may be a failure", binding.value.span)
                            .with_label(format!("this is `{}`", self.display(&ty)))
                            .with_help("pass the failure up with `!`: a value that failed to open never enters the block"),
                    );
                    Type::Error
                }
                other => other,
            };
            self.bind(&binding.name.name, ty.clone(), binding.name.span);
            if ty.is_error() || ty == Type::Never {
                continue;
            }
            let close = self
                .types
                .members(&ty)
                .and_then(|members| members.method("close").cloned());
            match close {
                None => {
                    self.error(
                        Diagnostic::error(
                            format!("`{}` has no `close()` method", self.display(&ty)),
                            binding.value.span,
                        )
                        .with_label("a resource of `with` is closed with `close()` after the block")
                        .with_help("give the class a method `fun close() -> Unit` (or `-> Unit ! SomeError`)"),
                    );
                    continue;
                }
                Some(signature)
                    if signature
                        .defaults
                        .as_ref()
                        .map_or(signature.parameters.len(), |defaults| defaults.required)
                        > 0 =>
                {
                    self.error(
                        Diagnostic::error(
                            format!("the `close` method of `{}` takes arguments", self.display(&ty)),
                            binding.value.span,
                        )
                        .with_label("`with` calls `close()` with none")
                        .with_help("give every parameter of `close` a default value, or write a `close()` without parameters"),
                    );
                    continue;
                }
                Some(_) => {}
            }
            let closed = self.expression(&binding.close, true);
            match closed {
                Type::Unit | Type::Error | Type::Never => {}
                Type::Fallible(value, failure) if *value == Type::Unit => {
                    failures.push((*failure, binding.value.span));
                }
                other => {
                    self.error(
                        Diagnostic::error(
                            format!("the `close` method of `{}` gives `{}`", self.display(&ty), self.display(&other)),
                            binding.value.span,
                        )
                        .with_label("`close()` must give `Unit`, or `Unit ! SomeError`")
                        .with_help("make `close()` return `Unit`, or `Unit ! SomeError` when closing can fail"),
                    );
                }
            }
            resources.push(ty);
        }
        let depth = self.context().resources.len();
        self.context
            .as_mut()
            .expect("context")
            .resources
            .extend(resources);
        let body_type = self.block(body, used);
        let value_span = match body.statements.last() {
            Some(Statement::Expression(last)) => last.span,
            _ => body.span,
        };
        self.check_kept_resource(&body_type, value_span, "the block's value");
        self.context
            .as_mut()
            .expect("context")
            .resources
            .truncate(depth);
        self.pop_scope();
        // One failure type for the whole: the block's own (when its value is
        // a failure) and those of every `close()` must agree.
        let (value, mut failure) = match body_type {
            Type::Fallible(value, failure) if !failures.is_empty() => (*value, Some(*failure)),
            other => (other, None),
        };
        if failures.is_empty() {
            return value;
        }
        for (ty, span) in failures {
            match &failure {
                None => failure = Some(ty),
                Some(existing) => {
                    if self.types.fits(&ty, existing) {
                    } else if self.types.fits(existing, &ty) {
                        failure = Some(ty);
                    } else {
                        let message = format!(
                            "closing fails with `{}`, which is not `{}`",
                            self.display(&ty),
                            self.display(existing)
                        );
                        self.error(
                            Diagnostic::error(message, span)
                                .with_label("the `with` gives one failure type")
                                .with_help("close resources failing the same way in one `with`, or nest two `with` blocks and convert one failure with `map_failure`"),
                        );
                    }
                }
            }
        }
        match failure {
            Some(failure) => Type::Fallible(Box::new(value), Box::new(failure)),
            None => value,
        }
    }

    /// Reports a resource of an enclosing `with` that `ty` could carry out of
    /// its block, where it would be used after `close()`.
    fn check_kept_resource(&mut self, ty: &Type, span: Span, what: &str) {
        let Some(context) = &self.context else { return };
        let found = context
            .resources
            .iter()
            .find(|resource| type_holds(&self.types, ty, resource, &mut Vec::new()))
            .cloned();
        if let Some(resource) = found {
            let message = format!(
                "{what} could carry a `{}` out of its `with` block",
                self.display(&resource)
            );
            self.error(
                Diagnostic::error(message, span)
                    .with_label("it is closed when the block ends")
                    .with_help(
                        "keep a resource inside its block: give back what you read from it instead",
                    ),
            );
        }
    }

    fn expression_type(&mut self, expression: &Expression, used: bool) -> Type {
        let span = expression.span;
        match &expression.kind {
            ExpressionKind::Integer(_) | ExpressionKind::BigInteger(_) => Type::Int,
            ExpressionKind::Float(_) => Type::Float,
            ExpressionKind::Bool(_) => Type::Bool,
            ExpressionKind::None => Type::None,
            ExpressionKind::Unit => Type::Unit,
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        let ty = self.expression(inner, true);
                        self.require_printable(&ty, inner.span, "interpolated");
                    }
                }
                Type::String
            }
            ExpressionKind::Name(name) => self.name(name, span),
            ExpressionKind::TypeApplied { name, .. } => {
                self.error(
                    Diagnostic::error(
                        format!("`{}` with type arguments must be called", name.name),
                        span,
                    )
                    .with_label("not called"),
                );
                Type::Error
            }
            ExpressionKind::SelfValue => match self.context().self_class {
                Some(class) => {
                    for frame in &mut self.capture_frames {
                        frame.add("self", &Type::Class(class));
                    }
                    Type::Class(class)
                }
                // A method written in an enum body: `self` is its parameter.
                None if self.lookup("self").is_some() => self.name("self", span),
                None => {
                    self.error(
                        Diagnostic::error("`self` is only available in methods", span)
                            .with_label("no `self` here")
                            .with_help("add `self` as the first parameter of the method"),
                    );
                    Type::Error
                }
            },
            ExpressionKind::List(items) => {
                let mut element = Type::Never;
                for item in items {
                    let ty = self.expression(item, true);
                    match self.types.join_mut(&element, &ty) {
                        Some(joined) => element = joined,
                        None => {
                            let message = format!(
                                "list items must have one type, but this one is `{}` and the ones before are `{}`",
                                self.display(&ty),
                                self.display(&element)
                            );
                            self.error(
                                Diagnostic::error(message, item.span)
                                    .with_label("different type")
                                    .with_help("lists in V1 hold values of one type"),
                            );
                            element = Type::Error;
                        }
                    }
                }
                Type::List(Box::new(element))
            }
            ExpressionKind::Unary { operator, operand } => {
                let ty = self.expression(operand, true);
                let ok = match operator {
                    UnaryOperator::Negate => matches!(ty, Type::Int | Type::Float),
                    UnaryOperator::Not => ty == Type::Bool,
                };
                if ok || ty.is_error() || ty == Type::Never {
                    return ty;
                }
                let wanted = match operator {
                    UnaryOperator::Negate => "an `Int` or a `Float`",
                    UnaryOperator::Not => "a `Bool`",
                };
                self.error(
                    Diagnostic::error(
                        format!("`{}` needs {wanted}", operator.symbol()),
                        operand.span,
                    )
                    .with_label(format!("this is `{}`", self.display(&ty))),
                );
                Type::Error
            }
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.binary(*operator, left, right, span),
            ExpressionKind::Call { callee, arguments } => self.call(callee, arguments, span),
            ExpressionKind::Field { object, field } => {
                let ty = self.field(object, field, span);
                self.narrowed_path(expression, ty)
            }
            ExpressionKind::Index { object, index } => {
                let object_type = self.expression(object, true);
                let index_type = self.expression(index, true);
                if let Type::Map(key, value) = &object_type {
                    // Getting a value gives the value or a failure.
                    if !self.types.fits(&index_type, key) {
                        let key = (**key).clone();
                        self.mismatch(&index_type, &key, index.span, "the map's keys");
                    }
                    return Type::Fallible(value.clone(), Box::new(self.key_error()));
                }
                if !self.types.fits(&index_type, &Type::Int) {
                    self.mismatch(
                        &index_type,
                        &Type::Int,
                        index.span,
                        "list indexes are `Int`",
                    );
                }
                match object_type {
                    // Getting an item gives the item or a failure.
                    Type::List(element) => Type::Fallible(element, Box::new(self.index_error())),
                    Type::Error | Type::Never => Type::Error,
                    Type::Generator(_) => {
                        self.error(
                            Diagnostic::error("a generator cannot be indexed", object.span)
                                .with_label(format!("this is `{}`", self.display(&object_type)))
                                .with_help(
                                    "generators are lazy; make a list first with `.to_list()`",
                                ),
                        );
                        Type::Error
                    }
                    other => {
                        let message = format!("`{}` cannot be indexed", self.display(&other));
                        self.error(
                            Diagnostic::error(message, object.span)
                                .with_label("not a list")
                                .with_help("only lists support `value[index]`"),
                        );
                        Type::Error
                    }
                }
            }
            ExpressionKind::PassUp(inner, operator) => self.pass_up(inner, *operator, span),
            ExpressionKind::Presence {
                subject,
                test,
                test_span,
                then_block,
                else_block,
            } => {
                let subject_type = self.outside_items(subject);
                let success =
                    self.presence_subject(&subject_type, subject.span, *test, *test_span, true);
                let success_type = success.clone();
                let before = self.consumed.clone();
                let mut done = HashMap::default();
                self.push_scope();
                let subject_key = self.path_key(subject);
                if let Some(name) = &subject_key {
                    self.narrow(name, success);
                }
                let then_type = self.block(then_block, used);
                self.pop_scope();
                self.next_branch(&before, &mut done);
                let else_type = else_block
                    .as_ref()
                    .map(|else_block| self.block(else_block, used));
                self.end_branches(done);
                match else_block {
                    Some(else_block) => {
                        let else_type = else_type.expect("checked with the else block");
                        // `name? { } else { exit }` narrows `name` afterwards.
                        if else_type == Type::Never
                            && let Some(name) = subject_key
                            && !success_type.is_error()
                        {
                            self.exit_narrowing = Some((span, vec![(name, success_type)]));
                        }
                        self.join_branches(&then_type, &else_type, else_block.span, used)
                    }
                    None => Type::optional(then_type),
                }
            }
            ExpressionKind::Choose {
                subject,
                test,
                test_span,
                when_present,
                when_absent,
            } => {
                let subject_type = self.outside_items(subject);
                let success =
                    self.presence_subject(&subject_type, subject.span, *test, *test_span, false);
                self.push_scope();
                if let Some(name) = self.path_key(subject) {
                    self.narrow(&name, success);
                }
                let before = self.consumed.clone();
                let mut done = HashMap::default();
                let present = self.expression(when_present, used);
                self.pop_scope();
                self.next_branch(&before, &mut done);
                let absent = self.expression(when_absent, used);
                self.end_branches(done);
                self.join_branches(&present, &absent, when_absent.span, used)
            }
            ExpressionKind::Is { value, pattern } => {
                let value_type = self.expression(value, true);
                let mut bindings = Vec::new();
                self.pattern(pattern, &value_type, &mut bindings);
                if let Some((name, _, span)) = bindings.first() {
                    let name = name.clone();
                    self.error(
                        Diagnostic::error(format!("`{name}` would be bound nowhere"), *span)
                            .with_label("binding in `is` outside an `if` condition")
                            .with_help("bindings in `is` are only available in the body of `if value is Pattern { }`; use `_` here"),
                    );
                }
                Type::Bool
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.push_scope();
                if let ExpressionKind::Is { value, pattern } = &condition.kind {
                    let value_type = self.expression(value, true);
                    let mut bindings = Vec::new();
                    self.pattern(pattern, &value_type, &mut bindings);
                    for (name, ty, span) in bindings {
                        self.bind(&name, ty, span);
                    }
                } else {
                    let condition_type = self.outside_items(condition);
                    self.require_condition(&condition_type, condition.span);
                }
                // What the condition tells of names and paths in each branch:
                // in `if a is none || b is none { } else { }`, the else branch
                // has both, and so has the rest of the block when the then
                // branch always exits.
                let mut when_true = Vec::new();
                self.condition_facts(condition, true, &mut when_true);
                let mut when_false = Vec::new();
                self.condition_facts(condition, false, &mut when_false);
                for (name, ty) in &when_true {
                    self.narrow(name, ty.clone());
                }
                let before = self.consumed.clone();
                let mut done = HashMap::default();
                let then_type = self.block(then_block, used);
                self.pop_scope();
                self.next_branch(&before, &mut done);
                let else_type = else_branch.as_ref().map(|else_branch| {
                    self.push_scope();
                    for (name, ty) in &when_false {
                        self.narrow(name, ty.clone());
                    }
                    let else_type = self.expression(else_branch, used);
                    self.pop_scope();
                    else_type
                });
                self.end_branches(done);
                if else_branch.is_none() && then_type == Type::Never && !when_false.is_empty() {
                    self.exit_narrowing = Some((span, when_false));
                }
                match else_branch {
                    Some(else_branch) => {
                        let else_type = else_type.expect("checked with the else branch");
                        self.join_branches(&then_type, &else_type, else_branch.span, used)
                    }
                    None => Type::optional(then_type),
                }
            }
            ExpressionKind::Match { subject, arms } => self.match_expression(subject, arms, used),
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                let iterable_type = self.outside_items(iterable);
                let element = match iterable_type {
                    Type::List(element) | Type::Generator(element) => *element,
                    // A map's entries in key order, as `.entries()` gives
                    // them; the loop is rewritten to go through it.
                    Type::Map(key, value) => {
                        self.failure_requests
                            .push(FailureRequest::Entries(iterable.span));
                        self.pair_type(*key, *value)
                    }
                    Type::Error | Type::Never => Type::Error,
                    other => {
                        let message =
                            format!("`for` cannot go through a `{}`", self.display(&other));
                        self.error(
                            Diagnostic::error(message, iterable.span)
                                .with_label("not a list, a map or a generator")
                                .with_help(
                                    "loop over a list, a map, a range such as `1..=10`, or another `for`",
                                ),
                        );
                        Type::Error
                    }
                };
                self.push_scope();
                // The variable is new on every iteration, so it is inside
                // the loop.
                self.loop_depth += 1;
                self.bind(&variable.name, element, variable.span);
                if used {
                    self.lazy_exits.push(Vec::new());
                }
                let body_type = self.block(body, used);
                self.loop_depth -= 1;
                self.pop_scope();
                if used {
                    let exits = self.lazy_exits.pop().unwrap_or_default();
                    let lazy = !matches!(body_type, Type::Unit | Type::Never);
                    let consumed = self.consumed_fors.contains(&span);
                    if lazy && consumed && !exits.is_empty() {
                        // Consumed at once: a way out leaves the function
                        // around it, as from a `for` statement.
                        self.eager_fors.insert(span);
                        if let Some(outer) = self.lazy_exits.last_mut() {
                            outer.extend(exits);
                        }
                    } else if lazy {
                        for (exit_span, construct) in exits {
                            self.error(
                                Diagnostic::error(
                                    format!("{construct} cannot leave the function from inside a lazy `for` expression"),
                                    exit_span,
                                )
                                .with_label("the body runs later, when the generator is consumed")
                                .with_help("consume it at once with `.to_list()`, use a `for` statement, or handle absence and failure inside the body, for example with `??` or `match`"),
                            );
                        }
                    } else if let Some(outer) = self.lazy_exits.last_mut() {
                        outer.extend(exits);
                    }
                }
                // A `for` expression is a lazy generator: nothing runs until it
                // is consumed. A `for` statement consumes it at once.
                match body_type {
                    Type::Unit | Type::Never => Type::Unit,
                    other => Type::Generator(Box::new(other)),
                }
            }
            ExpressionKind::Block(block) => self.block(block, used),
            ExpressionKind::With { bindings, body } => self.with_expression(bindings, body, used),
            ExpressionKind::Atomic(block) => {
                self.context.as_mut().expect("context").atomic_depth += 1;
                let ty = self.block(block, used);
                self.context.as_mut().expect("context").atomic_depth -= 1;
                ty
            }
            // The body of a foreign function: its arguments are the
            // function's parameters and its value the function's result.
            ExpressionKind::Foreign(call) => {
                for argument in &call.arguments {
                    self.expression(argument, true);
                }
                self.context().return_type.clone()
            }
            // A built-in method used as a value, after its wrapper was
            // generated: the wrapper with the value filled in first.
            ExpressionKind::Partial { function, captured } => {
                for value in captured {
                    self.expression(value, true);
                }
                match self.declarations.get(function).copied() {
                    Some(Declaration::Function(index)) => {
                        let signature = &self.functions[index];
                        Type::Function(Arc::new(Signature {
                            defaults: None,
                            name: "call".to_string(),
                            parameters: signature
                                .parameters
                                .iter()
                                .skip(captured.len())
                                .cloned()
                                .collect(),
                            return_type: signature.return_type.clone(),
                        }))
                    }
                    _ => Type::Error,
                }
            }
            ExpressionKind::Return(value) => {
                self.note_lazy_exit(span, "`return`");
                if self.context().atomic_depth > 0 {
                    self.error(
                        Diagnostic::error("`return` inside an atomic block", span)
                            .with_label("the block would stop halfway")
                            .with_help(
                                "let the block finish and return after it, or use `fail` to cancel everything it did",
                            ),
                    );
                }
                let return_type = self.context().return_type.clone();
                if self.context().is_script {
                    self.error(
                        Diagnostic::error("`return` outside a function", span)
                            .with_label("the script has nothing to return to")
                            .with_help("to stop the script with an error, use `fail error`"),
                    );
                    return Type::Never;
                }
                match value {
                    Some(value) => {
                        let hint = std::mem::replace(&mut self.item_hint, items_type(&return_type));
                        let ty = self.expression(value, true);
                        self.item_hint = hint;
                        self.check_kept_resource(&ty, value.span, "`return`");
                        if !self.types.fits(&ty, &return_type)
                            && !self.misfit_item(value, &ty, &return_type)
                        {
                            let message =
                                format!("the function returns `{}`", self.display(&return_type));
                            self.mismatch(&ty, &return_type, value.span, &message);
                        }
                    }
                    None => {
                        let unit = Type::Unit;
                        if !self.types.fits(&unit, &return_type) {
                            self.error(
                                Diagnostic::error("`return` needs a value here", span).with_label(
                                    format!(
                                        "the function returns `{}`",
                                        self.display(&return_type)
                                    ),
                                ),
                            );
                        }
                    }
                }
                Type::Never
            }
            ExpressionKind::Spread(inner) => {
                self.error(
                    Diagnostic::error(
                        "`...` passes an argument pack, in a function with one",
                        span,
                    )
                    .with_label("no argument pack here"),
                );
                self.expression(inner, true);
                Type::Error
            }
            ExpressionKind::Fail(value) => {
                self.note_lazy_exit(span, "`fail`");
                let ty = self.expression(value, true);
                self.check_kept_resource(&ty, value.span, "`fail`");
                match self.context().return_type.clone() {
                    Type::Fallible(_, error) => {
                        if !self.types.fits(&ty, &error) {
                            let message = if self.context().is_script {
                                "the script fails with errors it can print".to_string()
                            } else {
                                format!("the function fails with `{}`", self.display(&error))
                            };
                            self.mismatch(&ty, &error, value.span, &message);
                        }
                    }
                    other => {
                        let help = format!(
                            "declare that the function can fail: `-> {} ! {}`",
                            self.display(&other),
                            self.display(&ty)
                        );
                        self.error(
                            Diagnostic::error("`fail` in a function that cannot fail", span)
                                .with_label(format!(
                                    "the function returns `{}`",
                                    self.display(&other)
                                ))
                                .with_help(help),
                        );
                    }
                }
                Type::Never
            }
        }
    }

    fn name(&mut self, name: &str, span: Span) -> Type {
        if let Some(index) = self.lookup(name) {
            self.note_capture(index, span);
            self.mark_used(index);
            self.consume(name, index, span);
            if self.locals[index].function.is_some()
                && let Type::Function(signature) = self.locals[index].ty.clone()
                && let Some(shorter) = self.shortened(&signature, span)
            {
                return Type::Function(Arc::new(shorter));
            }
            return self.locals[index].ty.clone();
        }
        match self.declarations.get(name).copied() {
            Some(Declaration::Function(index)) => {
                let signature = self.functions[index].clone();
                match self.shortened(&signature, span) {
                    Some(shorter) => Type::Function(Arc::new(shorter)),
                    None => Type::Function(without_defaults(&signature)),
                }
            }
            Some(Declaration::Class(_)) => {
                self.error(
                    Diagnostic::error(format!("`{name}` is a class, not a value"), span)
                        .with_label("used as a value")
                        .with_help(format!("call it to make one: `{name}(field = value)`")),
                );
                Type::Error
            }
            Some(Declaration::Type(_)) => {
                self.error(
                    Diagnostic::error(format!("`{name}` is a type, not a value"), span)
                        .with_label("used as a value"),
                );
                Type::Error
            }
            Some(Declaration::Enum(_)) => {
                self.error(
                    Diagnostic::error(format!("`{name}` is an enum, not a value"), span)
                        .with_label("used as a value")
                        .with_help(format!("make one of its variants: `{name}.Variant(...)`")),
                );
                Type::Error
            }
            None if let Some(short) = crate::modules::built_in_function(name)
                && let Some((parameters, return_type)) = self.built_in_signature(short) =>
            {
                // Passed around through a generated wrapper function.
                self.value_requests.push(ValueRequest {
                    span,
                    name: name.to_string(),
                    receiver: None,
                    parameters: parameters.clone(),
                    return_type: return_type.clone(),
                    unbound: false,
                });
                Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: name.to_string(),
                    parameters,
                    return_type,
                }))
            }
            None if let Some(short) = crate::modules::built_in_function(name) => {
                self.error(
                    Diagnostic::error(
                        format!("built-in `{short}` cannot be used as a value"),
                        span,
                    )
                    .with_label("not called")
                    .with_help(
                        "call it directly, or wrap it in a named function to pass it around",
                    ),
                );
                Type::Error
            }
            None => {
                let mut candidates: Vec<&str> = self
                    .scopes
                    .iter()
                    .flatten()
                    .map(|&index| self.locals[index].name.as_str())
                    .collect();
                candidates.extend(self.declarations.iter().filter_map(|(name, declaration)| {
                    matches!(declaration, Declaration::Function(_)).then_some(name.as_str())
                }));
                candidates.extend(BUILT_IN_FUNCTIONS);
                let mut diagnostic = Diagnostic::error(format!("unknown name `{name}`"), span)
                    .with_label("not found");
                if name.starts_with("TODO_") {
                    diagnostic = diagnostic
                        .with_label("a value to fill in")
                        .with_help("`dst migrations make` left this for you: replace it with the value the rows that exist get");
                } else if crate::modules::FILE_FUNCTIONS.contains(&name) {
                    diagnostic = diagnostic.with_help(format!(
                        "`{name}` is in the `files` module: add `from files import {name}`"
                    ));
                } else if let Some(suggestion) = closest(name, candidates) {
                    diagnostic = diagnostic.with_help(format!("did you mean `{suggestion}`?"));
                } else if self.context().is_script {
                    diagnostic = diagnostic.with_help("bindings must be made before they are used");
                } else {
                    diagnostic = diagnostic.with_help(
                        "functions only see their parameters, bindings and local functions declared above the use, and top-level declarations",
                    );
                }
                self.error(diagnostic);
                Type::Error
            }
        }
    }

    /// A local read inside a local function's body: when it belongs to the
    /// code around the function, the function captures it. Reading another
    /// local function captures what that one captures.
    fn note_capture(&mut self, index: usize, span: Span) {
        if self.capture_frames.is_empty() {
            return;
        }
        let name = self.locals[index].name.clone();
        let ty = self.locals[index].ty.clone();
        let function = self.locals[index].function;
        let inner = match function {
            Some(key) => match self.local_functions.get(&key) {
                Some(info) => Some(info.captures.clone()),
                None => {
                    // Still being checked: only the function itself may
                    // call it.
                    let own = self.capture_frames.last().map(|frame| frame.own);
                    if own != Some(key) {
                        self.error(
                            Diagnostic::error(
                                format!("`{name}` cannot be used inside a function declared in it"),
                                span,
                            )
                            .with_label("its body is not finished here")
                            .with_help(format!(
                                "a function declared inside `{name}` cannot call it; move this function out of `{name}`, next to it"
                            )),
                        );
                    }
                    None
                }
            },
            None => None,
        };
        for frame in &mut self.capture_frames {
            if index >= frame.boundary || function == Some(frame.own) {
                continue;
            }
            match &inner {
                Some(captures) => {
                    for (name, ty) in captures {
                        frame.add(name, ty);
                    }
                }
                None if function.is_none() => frame.add(&name, &ty),
                None => {}
            }
        }
    }

    /// `fun name(...) { ... }` inside a body: checked where it stands, with
    /// the bindings around it in view.
    fn local_function(&mut self, function: &Function) {
        let key = function.name.span;
        let (mut signature, _) = self.signature(function, &[], None);
        // Its default values belong to this declaration, found again by
        // where its name stands (local names need not be unique).
        if let Some(defaults) = &signature.defaults {
            signature.defaults = Some(Arc::new(Defaults {
                owner: DefaultsOwner::Local {
                    name: function.name.name.clone(),
                    at: function.name.span.start,
                },
                required: defaults.required,
            }));
            self.local_defaults
                .insert(function.name.span.start, function.clone());
        }
        let before = self.locals.len();
        self.bind(
            &function.name.name,
            Type::Function(Arc::new(signature.clone())),
            function.name.span,
        );
        if self.locals.len() > before {
            let index = self.locals.len() - 1;
            self.locals[index].function = Some(key);
            self.locals[index].used = true;
        }
        let boundary = self.locals.len();
        self.capture_frames.push(CaptureFrame {
            boundary,
            own: key,
            captures: Vec::new(),
        });
        let enclosing = self.context.take().expect("a body is being checked");
        self.context = Some(Context {
            return_type: signature.return_type.clone(),
            is_script: false,
            self_class: enclosing.self_class,
            bindings: Vec::new(),
            atomic_depth: 0,
            resources: Vec::new(),
        });
        let consumed = std::mem::take(&mut self.consumed);
        let loop_depth = std::mem::replace(&mut self.loop_depth, 0);
        let pushed = function.type_parameters.len();
        for parameter in &function.type_parameters {
            let bound = parameter.bound.as_ref().map(|bound| {
                let errors = self.diagnostics.len();
                let ty = self.resolve_type(bound, &[]);
                self.diagnostics.truncate(errors);
                ty
            });
            self.type_parameters.push(Arc::new(TypeParameter {
                name: parameter.name.name.clone(),
                bound,
            }));
        }
        self.push_scope();
        for parameter in &function.parameters {
            if let Parameter::Named { name, default, .. } = parameter
                && let Some((_, ty)) = signature
                    .parameters
                    .iter()
                    .find(|(parameter, _)| *parameter == name.name)
            {
                // A default value sees the parameters before it and the
                // bindings around the function.
                if let Some(default) = default {
                    let later = later_parameters(&function.parameters, &name.name);
                    self.check_default(default, ty, &name.name, &later);
                }
                self.bind(&name.name, ty.clone(), name.span);
                if let Some(index) = self.lookup(&name.name)
                    && index >= boundary
                {
                    self.locals[index].used = true;
                }
            }
        }
        let hint = std::mem::replace(&mut self.item_hint, items_type(&signature.return_type));
        let body_type = self.block_contents(&function.body, true);
        self.item_hint = hint;
        self.check_returned(function, &signature, &body_type);
        self.report_unhandled_bindings_from(boundary);
        self.pop_scope();
        self.locals.truncate(boundary);
        self.type_parameters
            .truncate(self.type_parameters.len() - pushed);
        self.loop_depth = loop_depth;
        self.consumed = consumed;
        self.context = Some(enclosing);
        let frame = self.capture_frames.pop().expect("pushed above");
        self.local_functions.insert(
            key,
            LocalFunction {
                captures: frame.captures,
                signature,
            },
        );
    }
    /// Whether an enum has its own method `name(other: E) -> result`. Its
    /// variants do not list it: a value known to be one of them is compared
    /// with it all the same.
    fn enum_writes(&self, enumeration: EnumId, name: &str, result: &Type) -> bool {
        self.types.enums[enumeration].methods.iter().any(|method| {
            method.name == name
                && method.return_type == *result
                && matches!(&method.parameters[..], [(_, other)] if *other == Type::Enum(enumeration))
        })
    }

    /// Whether `==` can compare two values of an enum with no `equals`
    /// method: every field of every variant compares with `==`. Fills
    /// `enums` with it and the enums its fields compare the same way; the
    /// error is a help line naming a field that does not compare.
    fn enum_comparable(&self, enumeration: EnumId, enums: &mut Vec<EnumId>) -> Result<(), String> {
        if enums.contains(&enumeration) {
            return Ok(());
        }
        if self.enum_writes(enumeration, "equals", &Type::Bool) {
            return Ok(());
        }
        let info = &self.types.enums[enumeration];
        if !info.type_parameters.is_empty() || info.instance_of.is_some() {
            return Err(format!(
                "`==` compares the values of an enum without type parameters; give `{}` a `fun equals(other: {}) -> Bool` method",
                info.name, info.name
            ));
        }
        enums.push(enumeration);
        for &variant in &info.variants {
            for (field, ty) in &self.types.classes[variant].fields {
                if !self.field_comparable(ty, enums) {
                    return Err(format!(
                        "`==` compares two `{}` values field by field, but the field `{field}` of `{}` is `{}`, which `==` cannot compare",
                        info.name,
                        self.types.classes[variant].name,
                        self.display(ty)
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether `==` compares two values of a field's type.
    fn field_comparable(&self, ty: &Type, enums: &mut Vec<EnumId>) -> bool {
        match ty {
            Type::Int | Type::Float | Type::Bool | Type::String | Type::Bytes | Type::Unit => true,
            Type::Optional(inner) | Type::List(inner) => self.field_comparable(inner, enums),
            Type::Set(_) => true,
            Type::Map(_, value) => self.field_comparable(value, enums),
            _ => {
                if let Some((first, second)) = self.pair_parts(ty) {
                    return self.field_comparable(&first, enums)
                        && self.field_comparable(&second, enums);
                }
                let equals = self
                    .types
                    .members(ty)
                    .and_then(|members| members.method("equals").cloned());
                if let Some(equals) = equals {
                    return equals.parameters.len() == 1
                        && equals.return_type == Type::Bool
                        && self.types.fits(ty, &equals.parameters[0].1);
                }
                match self.types.enum_of(ty) {
                    Some(enumeration) => self.enum_comparable(enumeration, enums).is_ok(),
                    None => false,
                }
            }
        }
    }

    fn binary(
        &mut self,
        operator: BinaryOperator,
        left: &Expression,
        right: &Expression,
        span: Span,
    ) -> Type {
        if operator == BinaryOperator::Default {
            return self.default_operator(left, right);
        }
        let left_type = self.expression(left, true);
        // The right side of `||` runs only when the left is false, and that
        // of `&&` only when it is true: it sees what that outcome tells of
        // names and paths (`x is none || x.length() == 0`).
        let right_type = match operator {
            BinaryOperator::Or | BinaryOperator::And => {
                let mut facts = Vec::new();
                self.condition_facts(left, operator == BinaryOperator::And, &mut facts);
                if facts.is_empty() {
                    self.expression(right, true)
                } else {
                    self.push_scope();
                    for (name, ty) in &facts {
                        self.narrow(name, ty.clone());
                    }
                    let ty = self.expression(right, true);
                    self.pop_scope();
                    ty
                }
            }
            _ => self.expression(right, true),
        };
        if left_type.is_error() || right_type.is_error() {
            return match operator {
                BinaryOperator::Equal
                | BinaryOperator::NotEqual
                | BinaryOperator::Less
                | BinaryOperator::LessOrEqual
                | BinaryOperator::Greater
                | BinaryOperator::GreaterOrEqual
                | BinaryOperator::And
                | BinaryOperator::Or => Type::Bool,
                _ => Type::Error,
            };
        }
        if operator == BinaryOperator::Pair {
            return self.pair_type(left_type, right_type);
        }
        let symbol = operator.symbol();
        let same = left_type == right_type;
        match operator {
            BinaryOperator::Add
            | BinaryOperator::Subtract
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::Remainder => {
                // `+` joins two lists into a new one.
                if operator == BinaryOperator::Add
                    && let (Type::List(_), Type::List(_)) = (&left_type, &right_type)
                {
                    if self.types.fits(&right_type, &left_type) {
                        return left_type;
                    }
                    if self.types.fits(&left_type, &right_type) {
                        return right_type;
                    }
                    // Lists of two variants of one enum (or other types
                    // with a common type) join as their items would in
                    // one list.
                    if let (Type::List(left_item), Type::List(right_item)) =
                        (&left_type, &right_type)
                        && let Some(joined) = self.types.join_mut(left_item, right_item)
                    {
                        return Type::List(Box::new(joined));
                    }
                }
                let numeric = matches!(left_type, Type::Int | Type::Float);
                if same
                    && (numeric
                        || (operator == BinaryOperator::Add
                            && matches!(left_type, Type::String | Type::Bytes)))
                {
                    // Dividing an `Int` gives a failure when the divisor is
                    // zero, unless it is a literal other than zero, or a
                    // number kept off zero (`parts.maximum(1)`).
                    if left_type == Type::Int
                        && matches!(operator, BinaryOperator::Divide | BinaryOperator::Remainder)
                        && !never_zero(right, &self.expression_types)
                    {
                        return Type::Fallible(
                            Box::new(Type::Int),
                            Box::new(self.division_by_zero()),
                        );
                    }
                    return left_type;
                }
                let mut diagnostic = Diagnostic::error(
                    format!(
                        "`{symbol}` cannot combine `{}` and `{}`",
                        self.display(&left_type),
                        self.display(&right_type)
                    ),
                    span,
                )
                .with_label("incompatible operands");
                let both_numbers = matches!(left_type, Type::Int | Type::Float)
                    && matches!(right_type, Type::Int | Type::Float);
                if both_numbers {
                    diagnostic = diagnostic.with_help(
                        "numbers are never converted implicitly: use `.to_float()` or `.to_int()`",
                    );
                } else if left_type == Type::Bytes || right_type == Type::Bytes {
                    diagnostic = diagnostic.with_help(
                        "bytes join only bytes: turn text into bytes with `.to_bytes()`",
                    );
                } else if left_type == Type::String || right_type == Type::String {
                    diagnostic = diagnostic.with_help(
                        "to build text from values, use interpolation: `\"total: {value}\"`",
                    );
                } else if matches!(left_type, Type::Optional(_) | Type::Fallible(..))
                    || matches!(right_type, Type::Optional(_) | Type::Fallible(..))
                {
                    diagnostic = diagnostic.with_help(
                        "handle absence first with `value ?? fallback`, or a failure with `match` or `!`",
                    );
                }
                self.error(diagnostic);
                Type::Error
            }
            BinaryOperator::Equal | BinaryOperator::NotEqual => {
                // An optional compares with a value of its type, or with
                // another optional: absence equals only absence.
                let (written_left, written_right) = (left_type.clone(), right_type.clone());
                let (left_type, right_type) = match (&left_type, &right_type) {
                    (Type::Optional(left_inner), Type::Optional(right_inner)) => {
                        ((**left_inner).clone(), (**right_inner).clone())
                    }
                    (Type::Optional(left_inner), _) => ((**left_inner).clone(), right_type),
                    (_, Type::Optional(right_inner)) => (left_type, (**right_inner).clone()),
                    _ => (left_type, right_type),
                };
                let same = left_type == right_type;
                let basic = same
                    && matches!(
                        left_type,
                        Type::Int
                            | Type::Float
                            | Type::Bool
                            | Type::String
                            | Type::Bytes
                            | Type::Unit
                    );
                // Lists, maps and sets compare item by item when their items
                // (a map's values) do, and pairs part by part; an empty
                // literal compares with any.
                let pairs =
                    self.pair_parts(&left_type).is_some() && self.pair_parts(&right_type).is_some();
                let collections = match (&left_type, &right_type) {
                    _ if pairs && self.pairs_comparable(&left_type, &right_type, span) => true,
                    (Type::List(_), Type::List(_))
                    | (Type::Map(..), Type::Map(..))
                    | (Type::Set(_), Type::Set(_)) => {
                        let joined = self.types.join_mut(&left_type, &right_type);
                        let common = if let Some(joined) =
                            joined.filter(|joined| *joined == left_type || *joined == right_type)
                        {
                            Some(joined)
                        } else if self.types.fits(&right_type, &left_type) {
                            Some(left_type.clone())
                        } else if self.types.fits(&left_type, &right_type) {
                            Some(right_type.clone())
                        } else {
                            None
                        };
                        match common {
                            Some(common) if self.supports_equality(&common) => {
                                if left_type != right_type {
                                    self.comparison_types.insert(span, common == left_type);
                                }
                                true
                            }
                            _ => false,
                        }
                    }
                    _ => false,
                };
                if collections {
                    return Type::Bool;
                }
                // Other values opt in with `fun equals(other: T) -> Bool`.
                let equals = self
                    .types
                    .members(&left_type)
                    .and_then(|members| members.method("equals").cloned());
                let opted_in = equals.as_ref().is_some_and(|equals| {
                    equals.parameters.len() == 1
                        && equals.return_type == Type::Bool
                        && self.types.fits(&right_type, &equals.parameters[0].1)
                });
                if opted_in
                    && [&left_type, &right_type]
                        .iter()
                        .any(|ty| matches!(ty, Type::Shape(_) | Type::Parameter(_)))
                {
                    self.shape_equalities.insert(span);
                }
                // Two values of one enum compare variant and fields, when
                // every field compares with `==`.
                let mut enum_problem = None;
                if !(basic || opted_in)
                    && equals.is_none()
                    && let Some(enumeration) = self.types.enum_of(&left_type)
                    && self.types.enum_of(&right_type) == Some(enumeration)
                {
                    let mut enums = Vec::new();
                    match self.enum_comparable(enumeration, &mut enums) {
                        Ok(()) => {
                            for enumeration in enums {
                                if !self.equality_requests.contains(&enumeration) {
                                    self.equality_requests.push(enumeration);
                                }
                            }
                            return Type::Bool;
                        }
                        Err(problem) => enum_problem = Some(problem),
                    }
                }
                if !(basic || opted_in) {
                    let mut diagnostic = Diagnostic::error(
                        format!(
                            "`{symbol}` cannot compare `{}` with `{}`",
                            self.display(&written_left),
                            self.display(&written_right)
                        ),
                        span,
                    )
                    .with_label("incompatible operands");
                    if left_type == Type::None
                        || right_type == Type::None
                        || matches!(left_type, Type::Optional(_))
                    {
                        diagnostic = diagnostic.with_help(
                            "to test for absence, use `value is none` or `value ? a : b`",
                        );
                    } else if matches!(
                        (&left_type, &right_type),
                        (Type::List(_), Type::List(_))
                            | (Type::Map(..), Type::Map(..))
                            | (Type::Set(_), Type::Set(_))
                    ) {
                        diagnostic = diagnostic.with_help(
                            "lists, maps and sets compare item by item: their items (a map's values) must compare with `==`, and both sides must hold the same type",
                        );
                    } else if pairs {
                        diagnostic = diagnostic.with_help(
                            "pairs compare part by part: both parts must compare with `==`, and both sides must hold the same types",
                        );
                    } else if let Some(problem) = enum_problem {
                        diagnostic = diagnostic.with_help(problem);
                    } else if let Some(equals) = &equals {
                        diagnostic = diagnostic.with_help(format!(
                            "`==` calls `equals`, but `{}` is not `fun equals(other: {}) -> Bool`",
                            self.types.display_signature(equals),
                            self.display(&right_type)
                        ));
                    } else if matches!(left_type, Type::Class(_)) {
                        diagnostic = diagnostic.with_help(format!(
                            "to compare `{}` values, give the class a `fun equals(other: {}) -> Bool` method",
                            self.display(&left_type),
                            self.display(&right_type)
                        ));
                    } else {
                        diagnostic = diagnostic.with_help(
                            "`==` compares two values of the same basic type, or values whose type has an `equals` method",
                        );
                    }
                    self.error(diagnostic);
                }
                Type::Bool
            }
            BinaryOperator::Less
            | BinaryOperator::LessOrEqual
            | BinaryOperator::Greater
            | BinaryOperator::GreaterOrEqual => {
                if !(same && matches!(left_type, Type::Int | Type::Float | Type::String)) {
                    let mut diagnostic = Diagnostic::error(
                        format!(
                            "`{symbol}` cannot compare `{}` with `{}`",
                            self.display(&left_type),
                            self.display(&right_type)
                        ),
                        span,
                    )
                    .with_label("incompatible operands")
                    .with_help("ordering works on two `Int`, two `Float` or two `String` values");
                    if matches!(left_type, Type::Optional(_) | Type::Fallible(..)) {
                        diagnostic =
                            diagnostic.with_help("give a fallback first, as in `value ?? 0 > 18`");
                    }
                    self.error(diagnostic);
                }
                Type::Bool
            }
            BinaryOperator::And | BinaryOperator::Or => {
                for (ty, operand) in [(&left_type, left), (&right_type, right)] {
                    if *ty != Type::Bool && *ty != Type::Never {
                        let message = format!("`{symbol}` needs `Bool` values");
                        self.error(
                            Diagnostic::error(message, operand.span)
                                .with_label(format!("this is `{}`", self.display(ty)))
                                .with_help("truthiness is never inferred: compare explicitly, as in `count > 0`"),
                        );
                    }
                }
                Type::Bool
            }
            BinaryOperator::RangeExclusive | BinaryOperator::RangeInclusive => {
                for (ty, operand) in [(&left_type, left), (&right_type, right)] {
                    if *ty != Type::Int && *ty != Type::Never {
                        self.error(
                            Diagnostic::error("ranges are made of `Int` values", operand.span)
                                .with_label(format!("this is `{}`", self.display(ty))),
                        );
                    }
                }
                Type::Generator(Box::new(Type::Int))
            }
            BinaryOperator::Default | BinaryOperator::Pair => unreachable!("handled above"),
            // The parser writes these as calls of their methods; only a
            // tree kept as written still holds them.
            BinaryOperator::BitAnd
            | BinaryOperator::BitOr
            | BinaryOperator::BitXor
            | BinaryOperator::ShiftLeft
            | BinaryOperator::ShiftRight => Type::Error,
        }
    }

    /// `value ?? fallback`
    fn default_operator(&mut self, left: &Expression, right: &Expression) -> Type {
        let left_type = self.expression(left, true);
        let right_type = self.expression(right, true);
        if left_type.is_error() {
            return Type::Error;
        }
        let success = match &left_type {
            Type::Optional(inner) => (**inner).clone(),
            Type::Fallible(success, _) => {
                // `??` is only for absence: a fallback would hide which
                // failure happened (decided 2026-12-15).
                self.error(self.default_on_failure(left, right, &left_type));
                (**success).clone()
            }
            Type::None => Type::Never,
            other => {
                let message = format!(
                    "`??` needs an optional on its left, but this is `{}`",
                    self.display(other)
                );
                self.error(
                    Diagnostic::error(message, left.span)
                        .with_label("always present")
                        .with_help("remove `?? ...`: the value is never absent"),
                );
                return right_type;
            }
        };
        match self.types.join_mut(&success, &right_type) {
            Some(joined) => joined,
            None => {
                let message = format!(
                    "the fallback is `{}`, but the value is `{}`",
                    self.display(&right_type),
                    self.display(&success)
                );
                self.error(
                    Diagnostic::error(message, right.span)
                        .with_label("different type")
                        .with_help("both sides of `??` must give the same type"),
                );
                Type::Error
            }
        }
    }

    /// The error for `value ?? fallback` on a value that can fail, with a
    /// fix that keeps what the program did: `items.get(i) ?? d` for an
    /// index, `value ! value : d` for a name, a `match` otherwise.
    fn default_on_failure(&self, left: &Expression, right: &Expression, ty: &Type) -> Diagnostic {
        let between = Span::new(left.span.end, right.span.start);
        let mut diagnostic = Diagnostic::error(
            format!(
                "`??` gives a fallback for `none`, but this value can fail: it is `{}`",
                self.display(ty)
            ),
            left.span,
        )
        .with_label("can fail")
        .with_help(
            "a fallback would hide which failure happened: handle it with `match` and a `Failure(error)` arm, `value! { } else { }`, `value ! a : b`, or pass it up with `!`",
        );
        match &left.kind {
            ExpressionKind::Index { object, index } => {
                diagnostic = diagnostic
                    .with_help("to read an item that may be missing, use `.get(index)`, which gives a `T?`")
                    .with_fix(Span::new(object.span.end, index.span.start), ".get(")
                    .with_fix(Span::new(index.span.end, left.span.end), ")");
            }
            ExpressionKind::Name(name) => {
                diagnostic = diagnostic
                    .with_fix(Span::at(left.span.start), "(")
                    .with_fix(between, format!(" ! {name} : "))
                    .with_fix(Span::at(right.span.end), ")");
            }
            _ => {
                diagnostic = diagnostic
                    .with_fix(Span::at(left.span.start), "(match ")
                    .with_fix(between, " {\nFailure(_) => ")
                    .with_fix(Span::at(right.span.end), "\nsucceeded => succeeded\n})");
            }
        }
        diagnostic
    }

    /// `value?`
    /// Records a way out of the function, in case it is inside the body of
    /// a lazy `for` expression.
    fn note_lazy_exit(&mut self, span: Span, construct: &'static str) {
        if let Some(exits) = self.lazy_exits.last_mut() {
            exits.push((span, construct));
        }
    }

    fn pass_up(&mut self, inner: &Expression, operator: PassUpOperator, span: Span) -> Type {
        let ty = self.expression(inner, true);
        let symbol = operator.symbol();
        // The `?` or `!` itself, which touches the value. (The end of `span`
        // is not it when the whole is in parentheses.)
        let operator_span = Span::new(inner.span.end, inner.span.end + 1);
        if matches!(ty, Type::Optional(_) | Type::Fallible(..)) {
            self.note_lazy_exit(
                span,
                match operator {
                    PassUpOperator::Absence => "`?`",
                    PassUpOperator::Failure => "`!`",
                },
            );
        }
        let return_type = self.context().return_type.clone();
        let is_script = self.context().is_script;
        match (&ty, operator) {
            (Type::Error, _) => Type::Error,
            (Type::Optional(success), PassUpOperator::Absence) => {
                // A `T? ! E` function can leave with `none` too.
                let can_be_absent = match &return_type {
                    Type::Optional(_) => true,
                    Type::Fallible(success, _) => matches!(success.as_ref(), Type::Optional(_)),
                    _ => false,
                };
                if !can_be_absent {
                    let help = if is_script {
                        "turn absence into a failure with `?? fail error`, or give a fallback with `??`"
                            .to_string()
                    } else if let Type::Fallible(success, error) = &return_type {
                        format!(
                            "make the function return `{}? ! {}`, turn absence into a failure with `?? fail error`, or give a fallback with `??`",
                            self.display(success),
                            self.display(error)
                        )
                    } else {
                        format!(
                            "make the function return `{}?`, or give a fallback with `??`",
                            self.display(&return_type)
                        )
                    };
                    let message = if is_script {
                        "`?` would pass `none` up, but the script cannot be absent".to_string()
                    } else {
                        format!(
                            "`?` would pass `none` up, but the function returns `{}`",
                            self.display(&return_type)
                        )
                    };
                    self.error(
                        Diagnostic::error(message, span)
                            .with_label(format!("this is `{}`", self.display(&ty)))
                            .with_help(help),
                    );
                }
                (**success).clone()
            }
            (Type::Fallible(success, _), PassUpOperator::Absence) => {
                // `?` is only about absence: a failure goes up with `!`.
                let both = matches!(success.as_ref(), Type::Optional(_));
                let mut diagnostic = Diagnostic::error(
                    format!(
                        "`?` passes `none` up, but this value can fail: it is `{}`",
                        self.display(&ty)
                    ),
                    operator_span,
                )
                .with_label("write `!` to pass the failure up")
                .with_help("`?` is for absence (`T?`), `!` is for failure (`T ! E`)");
                if both {
                    diagnostic = diagnostic
                        .with_help("to pass up both the failure and then `none`, write `value!?`");
                }
                self.error(diagnostic.with_fix(operator_span, "!"));
                (**success).clone()
            }
            (Type::Fallible(success, _), PassUpOperator::Failure) => {
                self.pass_failure_up(&ty, span, is_script, &return_type);
                (**success).clone()
            }
            (Type::Optional(success), PassUpOperator::Failure) => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "`!` passes a failure up, but `{}` cannot fail: it can only be absent",
                            self.display(&ty)
                        ),
                        operator_span,
                    )
                    .with_label("write `?` to pass `none` up")
                    .with_help("`!` is for failure (`T ! E`), `?` is for absence (`T?`)")
                    .with_help(
                        "`!` after a value never means \"surely present\": to stop when it is absent, write `value ?? panic(\"...\")`",
                    )
                    .with_fix(operator_span, "?"),
                );
                (**success).clone()
            }
            (other, _) => {
                let (needs, help) = match operator {
                    PassUpOperator::Absence => ("an optional (`T?`)", "remove the `?`"),
                    PassUpOperator::Failure => (
                        "a value that can fail (`T ! E`)",
                        "remove the `!`; for \"not\", put it before the value: `!ready`",
                    ),
                };
                let message = format!(
                    "`{symbol}` needs {needs}, but this is `{}`",
                    self.display(other)
                );
                self.error(
                    Diagnostic::error(message, span)
                        .with_label("nothing to pass up")
                        .with_help(help),
                );
                ty
            }
        }
    }

    /// Whether `expected` is the `sql` module's `Translated<T>` and
    /// `actual` fits its `T`: a plain value standing for the default
    /// language's.
    /// Gives whether that `T` is optional.
    fn translated_value(&self, actual: &Type, expected: &Type) -> Option<bool> {
        let Type::Class(class) = expected else {
            return None;
        };
        let (template, arguments) = self.types.classes[*class].instance_of.as_ref()?;
        let [inner] = arguments.as_slice() else {
            return None;
        };
        (self.types.classes[*template].name == TRANSLATED_CLASS && self.types.fits(actual, inner))
            .then_some(matches!(inner, Type::Optional(_)))
    }

    /// The checks of `value!` on a `T ! E`: the function must be able to
    /// fail with `E`, or convert it with `from`.
    fn pass_failure_up(&mut self, ty: &Type, span: Span, is_script: bool, return_type: &Type) {
        let Type::Fallible(_, error) = ty else {
            return;
        };
        match return_type {
            Type::Fallible(_, expected) => {
                if !self.types.fits(error, expected)
                    && let Some(class) = self.converts_through_from(error, expected)
                {
                    self.failure_requests
                        .push(FailureRequest::Convert(span, class));
                } else if !self.types.fits(error, expected) {
                    let message = if is_script {
                        format!(
                            "`!` would end the script with a `{}`, which cannot be printed",
                            self.display(error)
                        )
                    } else {
                        format!(
                            "`!` would pass up a `{}`, but the function fails with `{}`",
                            self.display(error),
                            self.display(expected)
                        )
                    };
                    let mut diagnostic =
                        Diagnostic::error(message, span).with_label("incompatible error type");
                    if let Some(reason) = self.types.missing_member(error, expected) {
                        diagnostic = diagnostic.with_help(reason);
                    }
                    if matches!(expected.as_ref(), Type::Class(_)) && !is_script {
                        diagnostic = diagnostic.with_help(format!(
                            "to convert it, give `{expected_name}` a `fun from(error: {error_name}) -> {expected_name}`, or use `.map_failure(change)`",
                            expected_name = self.display(expected),
                            error_name = self.display(error)
                        ));
                    }
                    self.error(diagnostic);
                }
            }
            other => {
                let help = format!(
                    "declare that the function can fail: `-> {} ! {}`, or handle the failure with `match` or `value! {{ }} else {{ }}`",
                    self.display(other),
                    self.display(error)
                );
                self.error(
                    Diagnostic::error(
                        format!(
                            "`!` would pass a failure up, but the function returns `{}`",
                            self.display(other)
                        ),
                        span,
                    )
                    .with_label(format!("this is `{}`", self.display(ty)))
                    .with_help(help),
                );
            }
        }
    }

    /// The class `!` converts a failure to: `expected` when it is a class
    /// with a static `fun from(error: E) -> C` that takes `error`.
    fn converts_through_from(&self, error: &Type, expected: &Type) -> Option<String> {
        let Type::Class(class) = expected else {
            return None;
        };
        let info = &self.types.classes[*class];
        if !info.type_parameters.is_empty() {
            return None;
        }
        let from = info
            .static_methods
            .iter()
            .find(|method| method.name == "from")?;
        let [(_, parameter)] = from.parameters.as_slice() else {
            return None;
        };
        (self.types.fits(error, parameter) && self.types.fits(&from.return_type, expected))
            .then(|| info.name.clone())
    }

    /// The present (or successful) type of the subject of `value? { }` or `value ? a : b`.
    /// The type of the subject of `value? { }` or `value ? a : b` (and their
    /// `!` and `!?` forms) inside the branch that has the value.
    fn presence_subject(
        &mut self,
        ty: &Type,
        span: Span,
        test: ValueTest,
        test_span: Span,
        block: bool,
    ) -> Type {
        let symbol = test.symbol();
        let construct = if block {
            format!("`value{symbol} {{ }}`")
        } else {
            format!("`value {symbol} a : b`")
        };
        let spelled = |symbol: &str| {
            if block {
                format!("`value{symbol} {{ }}`")
            } else {
                format!("`value {symbol} a : b`")
            }
        };
        match (ty, test) {
            (Type::Error | Type::Never | Type::None, _) => Type::Error,
            (Type::Optional(inner), ValueTest::Absence) => (**inner).clone(),
            (Type::Fallible(success, _), ValueTest::Failure) => (**success).clone(),
            (Type::Fallible(success, _), ValueTest::Both) => match success.as_ref() {
                Type::Optional(inner) => (**inner).clone(),
                _ => {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "{construct} tests failure and absence, but `{}` cannot be absent",
                                self.display(ty)
                            ),
                            test_span,
                        )
                        .with_label("write `!` to test only for failure")
                        .with_help(format!("{} runs on success", spelled("!")))
                        .with_fix(test_span, "!"),
                    );
                    (**success).clone()
                }
            },
            (Type::Fallible(success, _), ValueTest::Absence) => {
                let mut diagnostic = Diagnostic::error(
                    format!(
                        "{construct} tests absence, but this value can fail: it is `{}`",
                        self.display(ty)
                    ),
                    test_span,
                )
                .with_label("write `!` to test for failure")
                .with_help(format!(
                    "`?` is for absence (`T?`), `!` is for failure (`T ! E`): {} runs on success",
                    spelled("!")
                ));
                if matches!(success.as_ref(), Type::Optional(_)) {
                    diagnostic = diagnostic.with_help(format!(
                        "to test for both success and a value, write {}",
                        spelled("!?")
                    ));
                }
                self.error(diagnostic.with_fix(test_span, "!"));
                (**success).clone()
            }
            (Type::Optional(inner), ValueTest::Failure | ValueTest::Both) => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "{construct} tests for failure, but `{}` cannot fail: it can only be absent",
                            self.display(ty)
                        ),
                        test_span,
                    )
                    .with_label("write `?` to test for absence")
                    .with_help(format!(
                        "`!` is for failure (`T ! E`), `?` is for absence (`T?`): {} runs when there is a value",
                        spelled("?")
                    ))
                    .with_fix(test_span, "?"),
                );
                (**inner).clone()
            }
            (other, _) => {
                let (what, never) = match test {
                    ValueTest::Absence => ("presence", "is always present"),
                    ValueTest::Failure => ("success", "cannot fail"),
                    ValueTest::Both => ("success and presence", "cannot fail or be absent"),
                };
                let message = format!(
                    "{construct} tests {what}, but `{}` {never}",
                    self.display(other)
                );
                let mut diagnostic = Diagnostic::error(message, span).with_label(never);
                if *other == Type::Bool {
                    diagnostic = diagnostic
                        .with_help(format!("`{symbol}` is never about truth: choose on a `Bool` with `if condition {{ a }} else {{ b }}`"));
                }
                self.error(diagnostic);
                Type::Error
            }
        }
    }

    fn require_condition(&mut self, ty: &Type, span: Span) {
        if matches!(ty, Type::Bool | Type::Error | Type::Never) {
            return;
        }
        let has_to_bool = self
            .types
            .members(ty)
            .and_then(|members| members.method("to_bool").cloned())
            .is_some_and(|method| method.parameters.is_empty() && method.return_type == Type::Bool);
        if has_to_bool {
            return;
        }
        let mut diagnostic = Diagnostic::error(
            format!(
                "an `if` condition must be a `Bool`, but this is `{}`",
                self.display(ty)
            ),
            span,
        )
        .with_label("not a condition");
        if matches!(ty, Type::Optional(_) | Type::Fallible(..)) {
            diagnostic =
                diagnostic.with_help("to test presence, use `value? { ... }` or `value ? a : b`");
        } else {
            diagnostic = diagnostic.with_help(
                "truthiness is never inferred: compare explicitly, or give the type a `fun to_bool() -> Bool` method",
            );
        }
        self.error(diagnostic);
    }

    fn require_printable(&mut self, ty: &Type, span: Span, role: &str) {
        let printable = Type::printable();
        if self.types.fits(ty, &printable) {
            return;
        }
        let mut diagnostic = Diagnostic::error(
            format!("`{}` cannot be {role} as text", self.display(ty)),
            span,
        )
        .with_label("no `to_string` method");
        diagnostic = match ty {
            Type::Optional(_) => {
                diagnostic.with_help("it may be absent: use `value ?? fallback` first")
            }
            Type::Fallible(..) => diagnostic
                .with_help("it may be a failure: handle it with `!` or `match` first"),
            Type::List(_) | Type::Set(_) | Type::Map(..) => diagnostic.with_help(
                "a list, map or set prints when every item has a `fun to_string() -> String` method",
            ),
            Type::Bytes => diagnostic.with_help(
                "show bytes with `.to_hex()`, or read them as text with `.to_text()` (a body's `.text()`)",
            ),
            _ if self.is_plain_enum(ty) => diagnostic.with_help(
                "a variant's name is its `.name()`; or give the enum a `fun to_string() -> String` method",
            ),
            _ => diagnostic.with_help("give the type a `fun to_string() -> String` method"),
        };
        self.error(diagnostic);
    }

    /// Whether `ty` is an enum whose variants all hold nothing, or one of
    /// its variants.
    fn is_plain_enum(&self, ty: &Type) -> bool {
        let enumeration = match ty {
            Type::Enum(id) => Some(*id),
            Type::Class(id) => self.types.classes[*id].enumeration,
            _ => None,
        };
        enumeration.is_some_and(|id| {
            self.types.enums[id]
                .variants
                .iter()
                .all(|variant| self.types.classes[*variant].fields.is_empty())
        })
    }

    fn join_branches(&mut self, first: &Type, second: &Type, span: Span, used: bool) -> Type {
        match self.types.join_mut(first, second) {
            Some(joined) => joined,
            None if !used => Type::Unit,
            None => {
                let message = format!(
                    "the branches give different types: `{}` and `{}`",
                    self.display(first),
                    self.display(second)
                );
                self.error(
                    Diagnostic::error(message, span)
                        .with_label(format!("this is `{}`", self.display(second)))
                        .with_help("every branch of a value must give the same type"),
                );
                Type::Error
            }
        }
    }

    /// Reports that `actual` does not fit `expected`, with hints.
    fn mismatch(&mut self, actual: &Type, expected: &Type, span: Span, context: &str) {
        let message = format!(
            "expected `{}`, found `{}`",
            self.display(expected),
            self.display(actual)
        );
        let mut diagnostic = Diagnostic::error(message, span).with_label(context.to_string());
        for help in self.mismatch_help(actual, expected) {
            diagnostic = diagnostic.with_help(help);
        }
        // An email's `html` was text until it took widgets (spec item 379).
        if matches!(
            self.display(expected).as_str(),
            "ui.Ui<mail.Mail>" | "ui.Ui<mail.Mail>?"
        ) {
            if matches!(actual, Type::String) {
                diagnostic = diagnostic.with_help(
                    "an email is written with widgets of the `ui` module, not HTML: `html = column { heading(\"Welcome\") }`",
                );
            } else if self.display(actual).starts_with("ui.Ui<") {
                diagnostic = diagnostic.with_help(
                    "nothing in an email sends a message to the program (no `on_click`); a component for pages and emails alike takes any message: `fun card<M>(...) -> Ui<M>`",
                );
            }
        }
        // A server's `media` was a folder's path until it took a folder or
        // a bucket (spec item 135): `dst fix` writes `Folder(...)` around
        // it (and the import, see fix.rs).
        let media = matches!(
            self.display(expected).as_str(),
            "storage.Media" | "storage.Media?"
        );
        // Bodies became bytes (spec item 146): text is turned into bytes
        // with `.to_bytes()`, which `dst fix` writes.
        if matches!(actual, Type::String) && matches!(expected, Type::Bytes) {
            diagnostic = diagnostic
                .with_help("turn text into bytes with `.to_bytes()`; `dst fix` writes it")
                .with_fix(Span::at(span.start), "(")
                .with_fix(Span::at(span.end), ").to_bytes()");
        }
        if matches!(actual, Type::Bytes) && matches!(expected, Type::String) {
            diagnostic = diagnostic.with_help(
                "read bytes as text with `.to_text()` (or a body's `.text()`), which fails with a `TextError` when they are not UTF-8",
            );
        }
        if media && matches!(actual, Type::String) {
            diagnostic = diagnostic
                .with_help(
                    "a server's `media` is a `Folder(...)` or a `Bucket` from the `storage` module: `media = Folder(\"uploads\")`; `dst fix` writes it",
                )
                .with_fix(Span::at(span.start), "Folder(")
                .with_fix(Span::at(span.end), ")");
        }
        self.error(diagnostic);
    }

    fn mismatch_help(&self, actual: &Type, expected: &Type) -> Vec<String> {
        let mut help = Vec::new();
        match actual {
            Type::Optional(inner) if self.types.fits(inner, expected) => help.push(
                "the value may be absent: check it with `value? { }`, `value ? a : b`, or give a fallback with `??`"
                    .to_string(),
            ),
            Type::Fallible(success, _) if self.types.fits(success, expected) => help.push(
                "the value may be a failure: pass it up with `!`, or handle it with `match` or `value! { } else { }`"
                    .to_string(),
            ),
            Type::Generator(element)
                if matches!(expected, Type::List(_))
                    && self.types.fits(&Type::List(element.clone()), expected) =>
            {
                help.push("a generator is lazy: turn it into a list with `.to_list()`".to_string())
            }
            Type::None => help.push(format!(
                "`none` only fits an optional type, such as `{}?`",
                self.display(expected)
            )),
            _ => {
                if let Some(reason) = self.types.missing_member(actual, expected) {
                    help.push(reason);
                } else if matches!(
                    (actual, expected),
                    (Type::Int, Type::Float) | (Type::Float, Type::Int)
                ) {
                    help.push("numbers are never converted implicitly: use `.to_float()` or `.to_int()`".to_string());
                }
            }
        }
        help
    }

    // ----- Fields and calls ------------------------------------------------

    /// `Shape.Triangle` where `Shape` is an enum without that variant or
    /// function (known ones were resolved after parsing). Reports it.
    fn unknown_enum_member(&mut self, object: &Expression, field: &Identifier) -> bool {
        let ExpressionKind::Name(name) = &object.kind else {
            return false;
        };
        if self.lookup(name).is_some() {
            return false;
        }
        let Some(Declaration::Enum(id)) = self.declarations.get(name).copied() else {
            return false;
        };
        let info = &self.types.enums[id];
        let prefix = format!("{name}.");
        let candidates: Vec<String> = info
            .variants
            .iter()
            .map(|variant| self.types.classes[*variant].name[prefix.len()..].to_string())
            .chain(info.methods.iter().map(|method| method.name.clone()))
            .chain(info.static_methods.iter().map(|method| method.name.clone()))
            .collect();
        let mut diagnostic = Diagnostic::error(
            format!("`{name}` has no variant or function `{}`", field.name),
            field.span,
        )
        .with_label("not found");
        if let Some(suggestion) = closest(&field.name, candidates.iter().map(String::as_str)) {
            diagnostic = diagnostic.with_help(format!("did you mean `{name}.{suggestion}`?"));
        }
        self.error(diagnostic);
        true
    }

    /// A function named where one with fewer parameters is awaited: its
    /// signature without the last ones, when those have default values.
    /// `texts.map(String.to_int)` leaves the base out.
    fn shortened(&mut self, signature: &Signature, span: Span) -> Option<Signature> {
        self.shortened_by(signature, span, 0)
    }

    /// [`Self::shortened`] for a function whose first `taken` parameters
    /// are not in the signature (the value of `String.to_int`).
    fn shortened_by(
        &mut self,
        signature: &Signature,
        span: Span,
        taken: usize,
    ) -> Option<Signature> {
        let (at, awaited) = self.function_hint?;
        let count = awaited.checked_sub(taken)?;
        let defaults = signature.defaults.as_ref()?;
        if at != span || count < defaults.required || count >= signature.parameters.len() {
            return None;
        }
        if defaults.owner != DefaultsOwner::BuiltIn {
            self.default_requests.push(DefaultRequest {
                span,
                defaults: (**defaults).clone(),
                given: (0..signature.parameters.len())
                    .map(|position| position < count)
                    .collect(),
            });
        }
        Some(Signature {
            defaults: None,
            parameters: signature.parameters[..count].to_vec(),
            ..signature.clone()
        })
    }

    /// Notes how many parameters a function written as `value` is called
    /// with, when `expected` is a function's type; gives back the note it
    /// replaces.
    fn await_function(&mut self, value: &Expression, expected: &Type) -> Option<(Span, usize)> {
        let expected = match expected {
            Type::Optional(inner) => inner,
            other => other,
        };
        let count = match expected {
            Type::Function(_) | Type::Shape(_) => self
                .callable(expected)
                .map(|signature| signature.parameters.len()),
            _ => None,
        };
        std::mem::replace(
            &mut self.function_hint,
            count.map(|count| (value.span, count)),
        )
    }

    fn class_named(&self, expression: &Expression) -> Option<ClassId> {
        if let ExpressionKind::Name(name) = &expression.kind
            && self.lookup(name).is_none()
            && let Some(Declaration::Class(id)) = self.declarations.get(name)
        {
            return Some(*id);
        }
        None
    }

    fn field(&mut self, object: &Expression, field: &Identifier, span: Span) -> Type {
        if self.unknown_enum_member(object, field) {
            return Type::Error;
        }
        if let Some(class) = self.class_named(object) {
            let info = &self.types.classes[class];
            let name = info.name.clone();
            // A static method is a plain function: it can be passed around.
            if let Some(signature) = info
                .static_methods
                .iter()
                .find(|method| method.name == field.name)
                .cloned()
            {
                self.check_private(class, &field.name, field.span);
                return Type::Function(match self.shortened(&signature, span) {
                    Some(shorter) => Arc::new(shorter),
                    None => without_defaults(&signature),
                });
            }
            let diagnostic = if info.methods.iter().any(|method| method.name == field.name) {
                Diagnostic::error(
                    format!("`{}` needs a value to act on", field.name),
                    field.span,
                )
                .with_label("method taken from the class")
                .with_help(format!(
                    "take it from a value instead: `value.{}` is a function bound to `value`",
                    field.name
                ))
            } else {
                Diagnostic::error(
                    format!("`{name}` has no static method `{}`", field.name),
                    field.span,
                )
                .with_label("not found")
            };
            self.error(diagnostic);
            return Type::Error;
        }
        // `Int.to_string`: a method of a basic type taken from the type is a
        // function taking the value first, `(Int) -> String`.
        if let ExpressionKind::Name(name) = &object.kind
            && self.lookup(name).is_none()
            && !self.declarations.contains_key(name.as_str())
            && let Some(receiver) = match name.as_str() {
                "Int" => Some(Type::Int),
                "Float" => Some(Type::Float),
                "String" => Some(Type::String),
                "Bool" => Some(Type::Bool),
                _ => None,
            }
        {
            self.expression_types.insert(object.span, receiver.clone());
            self.typed.push(object.span);
            let Some(Member::Method(mut signature)) = self.member(&receiver, field, object.span)
            else {
                return Type::Error;
            };
            if let Some(shorter) = self.shortened_by(&signature, span, 1) {
                signature = shorter;
            }
            self.value_requests.push(ValueRequest {
                span,
                name: field.name.clone(),
                receiver: Some(receiver.clone()),
                parameters: signature.parameters.clone(),
                return_type: signature.return_type.clone(),
                unbound: true,
            });
            let mut parameters = vec![("value".to_string(), receiver)];
            parameters.extend(signature.parameters);
            return Type::Function(Arc::new(Signature {
                defaults: None,
                name: "call".to_string(),
                parameters,
                return_type: signature.return_type,
            }));
        }
        let object_type = self.expression(object, true);
        // `order.user` on a database row fetches the row it refers to.
        if let Some(members) = self.types.members(&object_type)
            && members.field(&field.name).is_none()
        {
            let fetch = format!("fetch#{}", field.name);
            if let Some(method) = members.method(&fetch)
                && method.parameters.is_empty()
            {
                let ty = method.return_type.clone();
                self.fetches.insert(field.span, fetch);
                return ty;
            }
        }
        let member = match self.item_method_value(&object_type, field, span) {
            Some(signature) if signature.return_type.is_error() => return Type::Error,
            Some(signature) => Some(Member::Method(signature)),
            None => self.member(&object_type, field, object.span),
        };
        let member = match member {
            Some(Member::Method(signature)) => Some(Member::Method(
                self.shortened(&signature, span).unwrap_or(signature),
            )),
            other => other,
        };
        match member {
            Some(Member::Field(ty)) => ty,
            // A bound method: `max.greeting` is a `() -> String` that
            // remembers `max`.
            Some(Member::Method(signature)) if is_built_in_value(&object_type) => {
                // A method of a built-in type: passed around through a
                // generated wrapper that holds the value.
                self.value_requests.push(ValueRequest {
                    span,
                    name: field.name.clone(),
                    receiver: Some(object_type.clone()),
                    parameters: signature.parameters.clone(),
                    return_type: signature.return_type.clone(),
                    unbound: false,
                });
                Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: signature.parameters,
                    return_type: signature.return_type,
                }))
            }
            Some(Member::Method(signature)) => Type::Shape(Arc::new(Shape {
                name: None,
                fields: Vec::new(),
                methods: vec![Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: signature.parameters,
                    return_type: signature.return_type,
                }],
            })),
            None => Type::Error,
        }
    }

    /// Looks a member up on a value, reporting why when it is missing.
    fn member(
        &mut self,
        object_type: &Type,
        field: &Identifier,
        object_span: Span,
    ) -> Option<Member> {
        if matches!(object_type, Type::Error | Type::Never) {
            return None;
        }
        let name = &field.name;
        match object_type {
            Type::Optional(_) | Type::None => {
                self.error(
                    Diagnostic::error(format!("`.{name}` on a value that may be absent"), field.span)
                        .with_label(format!("the value is `{}`", self.display(object_type)))
                        .with_related(object_span, "may be `none`")
                        .with_help(
                            "check presence first: `value? { value.field }`, `value ? value.field : fallback`, or use `value?`",
                        ),
                );
                return None;
            }
            Type::Fallible(..) => {
                self.error(
                    Diagnostic::error(
                        format!("`.{name}` on a value that may be a failure"),
                        field.span,
                    )
                    .with_label(format!("the value is `{}`", self.display(object_type)))
                    .with_related(object_span, "may be a failure")
                    .with_help(
                        "handle the failure first: `value!`, `value! { } else { }`, or `match`",
                    ),
                );
                return None;
            }
            _ => {}
        }
        if let Type::Class(class) = object_type {
            self.check_private(*class, name, field.span);
        }
        let members = self.types.members(object_type).unwrap_or_default();
        if let Some(ty) = members.field(name) {
            return Some(Member::Field(ty.clone()));
        }
        if let Some(method) = members.method(name) {
            return Some(Member::Method(method.clone()));
        }
        let mut candidates: Vec<&str> = members
            .fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        candidates.extend(members.methods.iter().map(|method| method.name.as_str()));
        let mut diagnostic = Diagnostic::error(
            format!(
                "`{}` has no field or method `{name}`",
                self.display(object_type)
            ),
            field.span,
        )
        .with_label("not found");
        // An operator on bits, written as its sign: the span is the sign's.
        let sign = [
            ("bit_and", "&"),
            ("bit_or", "|"),
            ("bit_xor", "^"),
            ("shift_left", "<<"),
            ("shift_right", ">>"),
        ]
        .into_iter()
        .find(|(method, sign)| *method == name && field.span.end - field.span.start == sign.len());
        if let Some((method, sign)) = sign {
            diagnostic = diagnostic.with_help(format!(
                "`{sign}` calls the method `{method}` of its left side; `Int` has it, and a \
                 class may write its own"
            ));
        } else if let Some(suggestion) = closest(name, candidates) {
            diagnostic = diagnostic.with_help(format!("did you mean `{suggestion}`?"));
        } else if matches!(object_type, Type::Shape(_)) {
            diagnostic = diagnostic.with_help(
                "only the members listed in the parameter's type can be used; add it to the shape",
            );
        }
        self.error(diagnostic);
        None
    }

    fn call(&mut self, callee: &Expression, arguments: &[Argument], span: Span) -> Type {
        // The items of a list argument are those of this call's own
        // arguments, except through the calls listing a `for`'s items.
        let keeps_items = match &callee.kind {
            ExpressionKind::Name(name) => crate::items::is_flatten(name),
            ExpressionKind::Field { object, field } => {
                field.name == "to_list" && matches!(object.kind, ExpressionKind::For { .. })
            }
            _ => false,
        };
        let hint = if keeps_items {
            self.item_hint.clone()
        } else {
            self.item_hint.take()
        };
        let ty = self.call_checked(callee, arguments, span);
        self.item_hint = hint;
        ty
    }

    fn call_checked(&mut self, callee: &Expression, arguments: &[Argument], span: Span) -> Type {
        // `(for item in items { ... }).to_list()` runs the loop at once.
        if let ExpressionKind::Field { object, field } = &callee.kind
            && field.name == "to_list"
            && arguments.is_empty()
            && matches!(object.kind, ExpressionKind::For { .. })
        {
            self.consumed_fors.insert(object.span);
        }
        if let ExpressionKind::TypeApplied { name, types } = &callee.kind {
            return self.type_applied_call(name, types, arguments, span);
        }
        // Built-in functions, top-level functions and constructors.
        if let ExpressionKind::Name(name) = &callee.kind
            && self.lookup(name).is_none()
        {
            if let Some(ty) = self.built_in_call(name, arguments, span) {
                return ty;
            }
            match self.declarations.get(name).copied() {
                Some(Declaration::Function(index)) => {
                    let signature = self.functions[index].clone();
                    return self.call_signature(&signature, arguments, span, &format!("`{name}`"));
                }
                Some(Declaration::Class(id)) => {
                    if name == "regex.Regex" {
                        self.check_regex_literal(arguments);
                    }
                    return self.construct(id, arguments, span);
                }
                None if matches!(name.as_str(), "Map" | "Set") => {
                    return self.collection_of(name, arguments, span);
                }
                _ => {}
            }
        }

        if let ExpressionKind::Field { object, field } = &callee.kind
            && let ExpressionKind::Name(name) = &object.kind
            && matches!(name.as_str(), "Map" | "Set")
            && self.lookup(name).is_none()
            && !self.declarations.contains_key(name.as_str())
        {
            self.error(
                Diagnostic::error(format!("`{name}` has no `{}`", field.name), field.span)
                    .with_label("not found")
                    .with_help(format!(
                        "make a {} by passing its contents to `{name}(...)`",
                        name.to_lowercase()
                    )),
            );
            self.skip_arguments(arguments);
            return Type::Error;
        }

        if let ExpressionKind::Field { object, field } = &callee.kind {
            if self.unknown_enum_member(object, field) {
                self.skip_arguments(arguments);
                return Type::Error;
            }
            // `Bytes.from_hex(...)`
            if let ExpressionKind::Name(name) = &object.kind
                && name == "Bytes"
                && self.lookup(name).is_none()
                && !self.declarations.contains_key(name)
            {
                // `Bytes.of(77, 84, 104, 100)`: any count of bytes, and
                // plain `Bytes` when each is a number written from 0 to 255.
                if field.name == "of" {
                    let mut known = true;
                    for argument in arguments {
                        if let Some(name) = &argument.name {
                            self.error(
                                Diagnostic::error(
                                    "`Bytes.of` takes bytes without names",
                                    name.span,
                                )
                                .with_label("a named argument"),
                            );
                        }
                        known = known && argument.value.is_byte_literal();
                        let ty = self.expression(&argument.value, true);
                        if ty != Type::Int && !ty.is_error() {
                            self.mismatch(&ty, &Type::Int, argument.value.span, "a byte");
                        }
                        if let ExpressionKind::Integer(value) = argument.value.kind
                            && !(0..=255).contains(&value)
                        {
                            self.error(
                                Diagnostic::error(
                                    format!("{value} is not a byte"),
                                    argument.value.span,
                                )
                                .with_label("a byte is from 0 to 255"),
                            );
                        }
                    }
                    return if known {
                        Type::Bytes
                    } else {
                        Type::optional(Type::Bytes)
                    };
                }
                let Some(signature) = crate::types::bytes_static(&field.name) else {
                    self.error(
                        Diagnostic::error(
                            format!("`Bytes` has no static method `{}`", field.name),
                            field.span,
                        )
                        .with_label("not found")
                        .with_help("make bytes with `Bytes.of`, `Bytes.from_hex`, `Bytes.from_base64`, `Bytes.from_base32`, `Bytes.from_list`, `Bytes.from_int`, `Bytes.join` or `text.to_bytes()`"),
                    );
                    self.skip_arguments(arguments);
                    return Type::Error;
                };
                return self.call_signature(
                    &signature,
                    arguments,
                    span,
                    &format!("`Bytes.{}`", field.name),
                );
            }
            // `Float.pi()`, `Float.arc_tangent2(y, x)`
            if let ExpressionKind::Name(name) = &object.kind
                && name == "Float"
                && self.lookup(name).is_none()
                && !self.declarations.contains_key(name)
            {
                let Some(signature) = crate::types::float_static(&field.name) else {
                    self.error(
                        Diagnostic::error(
                            format!("`Float` has no static method `{}`", field.name),
                            field.span,
                        )
                        .with_label("not found")
                        .with_help("`Float` has `Float.pi()`, `Float.tau()` and `Float.arc_tangent2(y, x)`"),
                    );
                    self.skip_arguments(arguments);
                    return Type::Error;
                };
                return self.call_signature(
                    &signature,
                    arguments,
                    span,
                    &format!("`Float.{}`", field.name),
                );
            }
            // `Class.static_method(...)`
            if let Some(class) = self.class_named(object) {
                let info = &self.types.classes[class];
                let class_name = info.name.clone();
                if let Some(signature) = info
                    .static_methods
                    .iter()
                    .find(|method| method.name == field.name)
                    .cloned()
                {
                    self.check_private(class, &field.name, field.span);
                    return self.call_signature(
                        &signature,
                        arguments,
                        span,
                        &format!("`{class_name}.{}`", field.name),
                    );
                }
                let message = if info.methods.iter().any(|method| method.name == field.name) {
                    Diagnostic::error(format!("`{}` takes `self`", field.name), field.span)
                        .with_label("called on the class")
                        .with_help(format!("call it on a value: `value.{}()`", field.name))
                } else {
                    Diagnostic::error(
                        format!("`{class_name}` has no static method `{}`", field.name),
                        field.span,
                    )
                    .with_label("not found")
                };
                self.error(message);
                self.skip_arguments(arguments);
                return Type::Error;
            }

            let object_type = self.expression(object, true);
            if let Some(ty) = self.built_in_method(&object_type, field, arguments, span) {
                return ty;
            }
            return match self.member(&object_type, field, object.span) {
                Some(Member::Method(signature)) => {
                    self.call_signature(&signature, arguments, span, &format!("`.{}`", field.name))
                }
                Some(Member::Field(field_type)) => self.call_value(
                    &field_type,
                    arguments,
                    span,
                    field.span,
                    &format!("`.{}`", field.name),
                ),
                None => {
                    self.skip_arguments(arguments);
                    Type::Error
                }
            };
        }

        let callee_type = self.expression(callee, true);
        let description = match &callee.kind {
            ExpressionKind::Name(name) => format!("`{name}`"),
            _ => "this value".to_string(),
        };
        // A function declared in this body, called by its own name, keeps
        // its default values.
        if let ExpressionKind::Name(name) = &callee.kind
            && let Some(index) = self.lookup(name)
            && let Some(key) = self.locals[index].function
            && let Type::Function(signature) = &callee_type
            && signature.defaults.is_some()
        {
            let requests = self.default_requests.len();
            let ty = self.call_signature(&signature.clone(), arguments, span, &description);
            let own = self.capture_frames.iter().any(|frame| frame.own == key);
            if own && self.default_requests.len() > requests {
                self.default_requests.truncate(requests);
                self.error(
                    Diagnostic::error(
                        format!("`{name}` must be given every argument when it calls itself"),
                        span,
                    )
                    .with_label("arguments left out")
                    .with_help(format!(
                        "a function declared inside a body cannot use its default values in its own body; pass them, or move `{name}` to the top level"
                    )),
                );
            }
            return ty;
        }
        self.call_value(&callee_type, arguments, span, callee.span, &description)
    }

    /// Calls a value: a function value or anything with a `call` method.
    fn call_value(
        &mut self,
        ty: &Type,
        arguments: &[Argument],
        span: Span,
        callee_span: Span,
        description: &str,
    ) -> Type {
        if matches!(ty, Type::Error | Type::Never) {
            self.skip_arguments(arguments);
            return Type::Error;
        }
        match self.callable(ty) {
            // Default values belong to the declaration: a call through a
            // value gives every argument.
            Some(mut signature) => {
                signature.defaults = None;
                self.call_signature(&signature, arguments, span, description)
            }
            None => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "{description} cannot be called: `{}` has no `call` method",
                            self.display(ty)
                        ),
                        callee_span,
                    )
                    .with_label("not callable")
                    .with_help("a value can be called when its type has a `call` method"),
                );
                self.skip_arguments(arguments);
                Type::Error
            }
        }
    }

    /// The signature used when calling a value of this type.
    fn callable(&self, ty: &Type) -> Option<Signature> {
        self.types
            .members(ty)
            .and_then(|members| members.method("call").cloned())
    }

    fn skip_arguments(&mut self, arguments: &[Argument]) {
        for argument in arguments {
            self.expression(&argument.value, true);
        }
    }

    /// Checks arguments against parameters and returns the call's type.
    fn call_signature(
        &mut self,
        signature: &Signature,
        arguments: &[Argument],
        span: Span,
        description: &str,
    ) -> Type {
        let parameters = signature.parameters.clone();
        let matched = self.match_arguments_with_defaults(
            &parameters,
            arguments,
            span,
            description,
            signature.defaults.as_ref(),
        );
        // A generic function: its type parameters come from the arguments.
        let signature = if self.types.is_generic_signature(signature) {
            let mut bindings = Vec::new();
            for ((_, expected), argument) in parameters.iter().zip(&matched) {
                if let Some((ty, _)) = argument {
                    self.types.bind(expected, ty, &mut bindings);
                }
            }
            let mut declared = Vec::new();
            self.types.parameters_in_signature(signature, &mut declared);
            self.check_bounds(&declared, &bindings, span);
            // Type parameters of the code being checked stand for
            // themselves: a method of `Tree<T>` called inside `Tree` gives
            // back a `T`.
            for parameter in &self.type_parameters {
                if !bindings.iter().any(|(name, _)| *name == parameter.name) {
                    bindings.push((parameter.name.clone(), Type::Parameter(parameter.clone())));
                }
            }
            self.types.substitute_signature(signature, &bindings)
        } else {
            signature.clone()
        };
        for ((name, expected), argument) in signature.parameters.iter().zip(matched) {
            if let Some((ty, value_span)) = argument
                && !self.types.fits(&ty, expected)
            {
                if let Some(optional) = self.translated_value(&ty, expected) {
                    self.failure_requests
                        .push(FailureRequest::Translated(value_span, optional));
                    continue;
                }
                self.mismatch(&ty, expected, value_span, &format!("argument `{name}`"));
            }
        }
        signature.return_type
    }

    /// Lines arguments up with parameters: positional ones in order, then
    /// named ones by name. Returns each parameter's argument type and span.
    fn match_arguments(
        &mut self,
        parameters: &[(String, Type)],
        arguments: &[Argument],
        span: Span,
        description: &str,
    ) -> Vec<Option<(Type, Span)>> {
        self.match_arguments_with_defaults(parameters, arguments, span, description, None)
    }

    /// Like [`Checker::match_arguments`], for a declaration whose last
    /// parameters have default values: a call may leave those out. Records
    /// the call when it does, for [`crate::defaults`].
    fn match_arguments_with_defaults(
        &mut self,
        parameters: &[(String, Type)],
        arguments: &[Argument],
        span: Span,
        description: &str,
        defaults: Option<&Arc<Defaults>>,
    ) -> Vec<Option<(Type, Span)>> {
        let required = defaults.map_or(parameters.len(), |defaults| defaults.required);
        let mut matched: Vec<Option<(Type, Span)>> = vec![None; parameters.len()];
        for (position, argument) in arguments.iter().enumerate() {
            let parameter = match &argument.name {
                None => parameters.get(position),
                Some(name) if name.name == crate::items::BLOCK_ARGUMENT => parameters
                    .iter()
                    .rfind(|(_, ty)| matches!(ty, Type::List(_))),
                Some(name) => parameters
                    .iter()
                    .find(|(parameter, _)| *parameter == name.name),
            };
            let hint = match parameter {
                // The lists of a `for`'s items: items of the list around it.
                _ if crate::items::is_flatten(description.trim_matches('`')) => {
                    self.item_hint.clone()
                }
                Some((_, ty)) => items_type(ty),
                None => None,
            };
            let saved = std::mem::replace(&mut self.item_hint, hint);
            let awaited = match parameter {
                Some((_, expected)) => self.await_function(&argument.value, expected),
                None => self.function_hint.take(),
            };
            let ty = self.expression(&argument.value, true);
            self.function_hint = awaited;
            self.item_hint = saved;
            let slot = match &argument.name {
                None => {
                    if position >= parameters.len() {
                        let expected = parameters.len();
                        let noun = if expected == 1 {
                            "argument"
                        } else {
                            "arguments"
                        };
                        self.error(
                            Diagnostic::error(
                                format!(
                                    "{description} takes {expected} {noun}, but more are given"
                                ),
                                argument.value.span,
                            )
                            .with_label("extra argument"),
                        );
                        continue;
                    }
                    position
                }
                Some(name) if name.name == crate::items::BLOCK_ARGUMENT => {
                    match parameters
                        .iter()
                        .rposition(|(_, ty)| matches!(ty, Type::List(_)))
                    {
                        Some(slot) => {
                            self.block_parameters
                                .insert(name.span, parameters[slot].0.clone());
                            slot
                        }
                        None => {
                            self.error(
                                Diagnostic::error(
                                    format!("{description} takes no list, so it can't take a block"),
                                    name.span,
                                )
                                .with_label("a block here gives the items of a list")
                                .with_help("a block after a call fills its last parameter of type `List<T>`"),
                            );
                            continue;
                        }
                    }
                }
                Some(name) => match parameters
                    .iter()
                    .position(|(parameter, _)| *parameter == name.name)
                {
                    Some(slot) => slot,
                    None => {
                        let candidates = parameters.iter().map(|(name, _)| name.as_str());
                        let mut diagnostic = Diagnostic::error(
                            format!("{description} has no parameter `{}`", name.name),
                            name.span,
                        )
                        .with_label("unknown parameter");
                        if let Some(suggestion) = closest(&name.name, candidates) {
                            diagnostic =
                                diagnostic.with_help(format!("did you mean `{suggestion}`?"));
                        }
                        self.error(diagnostic);
                        continue;
                    }
                },
            };
            if matched[slot].is_some() {
                let name = &parameters[slot].0;
                self.error(
                    Diagnostic::error(format!("`{name}` is given twice"), argument.value.span)
                        .with_label("second value for this parameter"),
                );
                continue;
            }
            matched[slot] = Some((ty, argument.value.span));
        }
        let missing: Vec<String> = parameters
            .iter()
            .zip(&matched)
            .take(required)
            .filter(|(_, argument)| argument.is_none())
            .map(|((name, _), _)| format!("`{name}`"))
            .collect();
        if let Some(defaults) = defaults
            && defaults.owner != DefaultsOwner::BuiltIn
            && missing.is_empty()
            && matched.iter().any(Option::is_none)
        {
            self.default_requests.push(DefaultRequest {
                span,
                defaults: (**defaults).clone(),
                given: matched.iter().map(Option::is_some).collect(),
            });
        }
        if !missing.is_empty() {
            let noun = if missing.len() == 1 {
                "argument"
            } else {
                "arguments"
            };
            self.error(
                Diagnostic::error(
                    format!("{description} is missing {noun} {}", missing.join(", ")),
                    span,
                )
                .with_label("incomplete call"),
            );
        }
        matched
    }

    /// `Class(field = value, ...)`
    fn construct(&mut self, class: ClassId, arguments: &[Argument], span: Span) -> Type {
        let info = self.types.classes[class].clone();
        if info
            .fields
            .iter()
            .any(|(name, _)| name == crate::modules::HANDLE_FIELD)
        {
            self.error(
                Diagnostic::error(format!("`{}` is a handle of a C library", info.name), span)
                    .with_label("it can't be made here")
                    .with_help("a handle comes from a foreign function that gives it"),
            );
            return Type::Class(class);
        }
        // Fields are passed like function arguments: positional ones in
        // declaration order, then named ones.
        let description = format!("`{}`", info.name);
        let defaults = match info.instance_of {
            Some((template, _)) => self.types.classes[template].defaults.clone(),
            None => info.defaults.clone(),
        };
        let matched = self.match_arguments_with_defaults(
            &info.fields,
            arguments,
            span,
            &description,
            defaults.as_ref(),
        );
        for ((name, _), argument) in info.fields.iter().zip(&matched) {
            if let Some((_, value_span)) = argument {
                self.check_private(class, name, *value_span);
            }
        }
        // A generic class: its type arguments come from the field values,
        // like a generic function's from its arguments.
        let (class, fields) = if info.type_parameters.is_empty() || info.instance_of.is_some() {
            (class, info.fields.clone())
        } else {
            let mut bindings = Vec::new();
            for ((_, expected), argument) in info.fields.iter().zip(&matched) {
                if let Some((ty, _)) = argument {
                    self.types.bind(expected, ty, &mut bindings);
                }
            }
            self.check_bounds(&info.type_parameters, &bindings, span);
            let arguments: Vec<Type> = info
                .type_parameters
                .iter()
                .map(|parameter| {
                    bindings
                        .iter()
                        .find(|(name, _)| *name == parameter.name)
                        .map_or(Type::Never, |(_, ty)| ty.clone())
                })
                .collect();
            let instance = self.types.instantiate(class, arguments);
            (instance, self.types.classes[instance].fields.clone())
        };
        for ((name, expected), argument) in fields.iter().zip(matched) {
            if let Some((ty, value_span)) = argument
                && !self.types.fits(&ty, expected)
            {
                self.mismatch(&ty, expected, value_span, &format!("field `{name}`"));
            }
        }
        Type::Class(class)
    }

    /// `first<Int>([])`: a generic function called with its type arguments
    /// written, which are used as they are instead of being worked out from
    /// the arguments.
    fn explicit_call(
        &mut self,
        index: usize,
        name: &Identifier,
        types: &[TypeExpression],
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        let declared = self.function_type_parameters[index].clone();
        if types.len() != declared.len() {
            let names: Vec<&str> = declared.iter().map(|p| p.name.as_str()).collect();
            let count = declared.len();
            let noun = if count == 1 {
                "type argument"
            } else {
                "type arguments"
            };
            self.error(
                Diagnostic::error(format!("`{}` takes {count} {noun}", name.name), name.span)
                    .with_label(format!("given {}", types.len()))
                    .with_help(format!("write `{}<{}>(...)`", name.name, names.join(", "))),
            );
            self.skip_arguments(arguments);
            return Type::Error;
        }
        let resolved: Vec<Type> = types.iter().map(|ty| self.resolve_type(ty, &[])).collect();
        if resolved.iter().any(|ty| matches!(ty, Type::Error)) {
            self.skip_arguments(arguments);
            return Type::Error;
        }
        let bindings: Vec<(String, Type)> = declared
            .iter()
            .map(|parameter| parameter.name.clone())
            .zip(resolved)
            .collect();
        self.check_bounds(&declared, &bindings, span);
        let signature = self.functions[index].clone();
        let signature = self.types.substitute_signature(&signature, &bindings);
        self.explicit_calls.insert(
            span,
            signature
                .parameters
                .iter()
                .map(|(_, ty)| ty.clone())
                .collect(),
        );
        self.call_signature(&signature, arguments, span, &format!("`{}`", name.name))
    }

    /// `print`, `read_line`, `panic`, and the functions of `files`.
    /// `parse<User>(text)`: the only built-in call that takes type arguments.
    fn type_applied_call(
        &mut self,
        name: &Identifier,
        types: &[TypeExpression],
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        if name.name != "json.parse"
            && self.lookup(&name.name).is_none()
            && let Some(Declaration::Function(index)) = self.declarations.get(&name.name).copied()
            && self
                .function_type_parameters
                .get(index)
                .is_some_and(|parameters| !parameters.is_empty())
        {
            return self.explicit_call(index, name, types, arguments, span);
        }
        if name.name != "json.parse" || self.lookup(&name.name).is_some() {
            self.error(
                Diagnostic::error(
                    format!("`{}` takes no type arguments", name.name),
                    name.span,
                )
                .with_label("type arguments given here")
                .with_help(
                    "only generic functions (`fun first<T>(...)`) and `parse` of the `json` module take them",
                ),
            );
            self.skip_arguments(arguments);
            return Type::Error;
        }
        let [type_expression] = types else {
            self.error(
                Diagnostic::error("`parse` takes one type argument", name.span)
                    .with_label("expected one type")
                    .with_help("write the type to read, as in `parse<User>(text)`"),
            );
            self.skip_arguments(arguments);
            return Type::Error;
        };
        let ty = self.resolve_type(type_expression, &[]);
        let error = match self.declarations.get("json.JsonError") {
            Some(Declaration::Class(id)) => Type::Class(*id),
            _ => Type::Error,
        };
        let signature = Signature {
            defaults: None,
            name: "parse".to_string(),
            parameters: vec![("text".to_string(), Type::String)],
            return_type: Type::Fallible(Box::new(ty.clone()), Box::new(error)),
        };
        let result = self.call_signature(&signature, arguments, span, "`parse`");
        if !ty.is_error() && self.require_json(&ty, type_expression.span, true) {
            self.json_requests.push(JsonRequest {
                span,
                ty,
                reads: true,
            });
        }
        result
    }

    /// Whether values of `ty` can be read from and written as JSON;
    /// reports why not.
    fn require_json(&mut self, ty: &Type, span: Span, reads: bool) -> bool {
        match self.json_problem(ty, &mut Vec::new(), reads) {
            None => true,
            Some(problem) => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "`{}` cannot be read from or written as JSON",
                            self.display(ty)
                        ),
                        span,
                    )
                    .with_label("not JSON")
                    .with_help(problem),
                );
                false
            }
        }
    }

    fn json_problem(&self, ty: &Type, seen: &mut Vec<ClassId>, reads: bool) -> Option<String> {
        match ty {
            Type::Int | Type::Float | Type::Bool | Type::String | Type::Error => None,
            Type::List(item) | Type::Set(item) => self.json_problem(item, seen, reads),
            Type::Optional(inner) => self.json_problem(inner, seen, reads),
            Type::Map(key, value) => {
                // The text of an `Int` reads back as the same key.
                if !matches!(**key, Type::String | Type::Int | Type::Error) {
                    return Some(format!(
                        "JSON object keys are text, so a map needs `String` or `Int` keys, not `{}`",
                        self.display(key)
                    ));
                }
                self.json_problem(value, seen, reads)
            }
            Type::Class(id) => {
                if seen.contains(id) {
                    return None;
                }
                let info = &self.types.classes[*id];
                if let Some(enumeration) = info.enumeration {
                    if reads {
                        return Some(format!(
                            "a single variant is not read from JSON: read the enum `{}`",
                            self.types.enums[enumeration].name
                        ));
                    }
                    return self.json_problem(&Type::Enum(enumeration), seen, reads);
                }
                seen.push(*id);
                let info = &self.types.classes[*id];
                let fields = info.fields.clone();
                // Generated code's own fields (`batch#`) are not JSON.
                fields
                    .iter()
                    .filter(|(name, _)| !name.contains('#'))
                    .find_map(|(name, field)| {
                        self.json_problem(field, seen, reads)
                            .map(|problem| format!("field `{name}`: {problem}"))
                    })
            }
            // A shape is written as the fields it requires (what every value
            // of it is sure to have), but cannot be read: no class to make.
            Type::Shape(shape) if !reads => shape.fields.iter().find_map(|(name, field)| {
                self.json_problem(field, seen, reads)
                    .map(|problem| format!("field `{name}`: {problem}"))
            }),
            Type::Shape(_) => Some(
                "a shape can be written as JSON but not read: read a class that fits it"
                    .to_string(),
            ),
            Type::Enum(id) if self.types.enums[*id].name == "json.Json" => None,
            // A variant without fields is its name; one with fields, an
            // object with its name under "type" (spec-questions item 86).
            Type::Enum(id) => {
                let info = &self.types.enums[*id];
                if !info.type_parameters.is_empty() || info.instance_of.is_some() {
                    return Some("generic enums are not JSON yet".to_string());
                }
                let variants = info.variants.clone();
                variants.iter().find_map(|variant| {
                    if seen.contains(variant) {
                        return None;
                    }
                    seen.push(*variant);
                    let fields = self.types.classes[*variant].fields.clone();
                    fields.iter().find_map(|(name, field)| {
                        self.json_problem(field, seen, reads)
                            .map(|problem| format!("field `{name}`: {problem}"))
                    })
                })
            }
            other => Some(format!(
                "JSON holds numbers, text, true and false, lists, maps with `String` or `Int` keys, optional values, and classes and enums made of those, not `{}`",
                self.display(other)
            )),
        }
    }

    /// The runtime functions of stores (written only by the `stores` pass):
    /// the first argument names the store, whose entry class the others
    /// take and give.
    fn store_call(&mut self, name: &str, short: &str, arguments: &[Argument], span: Span) -> Type {
        let store = arguments
            .first()
            .and_then(|argument| match &argument.value.kind {
                ExpressionKind::String(parts) => match parts.as_slice() {
                    [StringPart::Text(text)] => Some(text.clone()),
                    _ => None,
                },
                _ => None,
            });
        let entry = store.and_then(|store| {
            match self
                .declarations
                .get(&format!("{store}{}", crate::stores::ENTRY))
            {
                Some(Declaration::Class(id)) => Some(Type::Class(*id)),
                _ => None,
            }
        });
        let Some(entry) = entry else {
            self.error(
                Diagnostic::error(format!("internal error: `{name}` names no store"), span)
                    .with_label("here"),
            );
            self.skip_arguments(arguments);
            return Type::Error;
        };
        let mut parameters = vec![
            ("store".to_string(), Type::String),
            ("limit".to_string(), Type::Int),
            ("key".to_string(), Type::String),
        ];
        let return_type = match short {
            "store_get" => Type::Optional(Box::new(entry)),
            "store_put" => {
                parameters.push(("value".to_string(), entry));
                parameters.push(("nanoseconds".to_string(), Type::Int));
                Type::Unit
            }
            "store_swap" => {
                parameters.push((
                    "expected".to_string(),
                    Type::Optional(Box::new(entry.clone())),
                ));
                parameters.push(("value".to_string(), entry));
                parameters.push(("nanoseconds".to_string(), Type::Int));
                Type::Bool
            }
            _ => Type::Unit,
        };
        let signature = Signature {
            defaults: None,
            name: name.to_string(),
            parameters,
            return_type,
        };
        self.call_signature(&signature, arguments, span, &format!("`{name}`"))
    }

    /// `#sql.sql_batch_*`: the rows a query read together (see
    /// `runtime/sql.c`, "Rows read together"). Those holding an object
    /// name its class with a literal first argument.
    fn sql_batch_call(
        &mut self,
        name: &str,
        short: &str,
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        if matches!(short, "sql_batch_of" | "sql_column_of") {
            let mut parameters = vec![("value".to_string(), Type::Error)];
            if short == "sql_column_of" {
                parameters.push(("field".to_string(), Type::String));
            }
            let field = arguments
                .get(1)
                .and_then(|argument| match &argument.value.kind {
                    ExpressionKind::String(parts) => match parts.as_slice() {
                        [StringPart::Text(text)] => Some(text.clone()),
                        _ => None,
                    },
                    _ => None,
                });
            let found = arguments
                .first()
                .map(|argument| self.expression(&argument.value, true));
            for argument in arguments.iter().skip(1) {
                self.expression(&argument.value, true);
            }
            let position = match found {
                Some(Type::Class(class)) => {
                    let fields = &self.types.classes[class].fields;
                    if fields.iter().any(|(name, _)| name == "batch#") {
                        match &field {
                            Some(field) => fields.iter().position(|(name, _)| name == field),
                            None => Some(0),
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let item = matches!(found, Some(Type::Int | Type::String))
                && arguments
                    .first()
                    .is_some_and(|argument| matches!(argument.value.kind, ExpressionKind::Name(_)));
            if item {
                self.batch_items.insert(span);
            }
            let _ = parameters;
            self.batch_values.insert(span, position);
            return if short == "sql_batch_of" {
                Type::Optional(Box::new(Type::String))
            } else {
                Type::Int
            };
        }
        let mut parameters = Vec::new();
        let mut held = Type::Error;
        if matches!(short, "sql_batch_new" | "sql_batch_get" | "sql_batch_put") {
            let class = arguments
                .first()
                .and_then(|argument| match &argument.value.kind {
                    ExpressionKind::String(parts) => match parts.as_slice() {
                        [StringPart::Text(text)] => Some(text.clone()),
                        _ => None,
                    },
                    _ => None,
                });
            let found = class.and_then(|class| {
                self.types
                    .classes
                    .iter()
                    .position(|info| info.name == class)
            });
            let Some(found) = found else {
                self.error(
                    Diagnostic::error(format!("internal error: `{name}` names no class"), span)
                        .with_label("here"),
                );
                self.skip_arguments(arguments);
                return Type::Error;
            };
            held = Type::Class(found);
            parameters.push(("class".to_string(), Type::String));
        }
        let return_type = match short {
            "sql_batch_new" => {
                parameters.push(("rows".to_string(), held));
                parameters.push(("count".to_string(), Type::Int));
                Type::String
            }
            "sql_batch_get" => {
                parameters.push(("batch".to_string(), Type::String));
                parameters.push(("slot".to_string(), Type::Int));
                Type::Optional(Box::new(held))
            }
            "sql_batch_put" => {
                parameters.push(("batch".to_string(), Type::String));
                parameters.push(("slot".to_string(), Type::Int));
                parameters.push(("value".to_string(), held));
                Type::Unit
            }
            "sql_batch_claim" => {
                parameters.push(("batch".to_string(), Type::String));
                parameters.push(("slot".to_string(), Type::Int));
                Type::Bool
            }
            _ => {
                parameters.push(("batch".to_string(), Type::String));
                parameters.push(("slot".to_string(), Type::Int));
                Type::Unit
            }
        };
        let signature = Signature {
            defaults: None,
            name: name.to_string(),
            parameters,
            return_type,
        };
        self.call_signature(&signature, arguments, span, &format!("`{name}`"))
    }

    fn built_in_call(&mut self, name: &str, arguments: &[Argument], span: Span) -> Option<Type> {
        let short = crate::modules::built_in_function(name)?;
        if short == "to_json" {
            let matched = self.match_arguments(
                &[("value".to_string(), Type::Error)],
                arguments,
                span,
                "`to_json`",
            );
            if let Some(Some((ty, value_span))) = matched.first() {
                let (ty, value_span) = (ty.clone(), *value_span);
                if self.require_json(&ty, value_span, false) {
                    self.json_requests.push(JsonRequest {
                        span,
                        ty,
                        reads: false,
                    });
                }
            }
            return Some(Type::String);
        }
        if short == "asset" {
            // Read when the program is built: the path must be written out.
            let literal = match arguments {
                [Argument { name: None, value }] => match &value.kind {
                    ExpressionKind::String(parts) => match parts.as_slice() {
                        [StringPart::Text(text)] => Some(text.clone()),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            };
            match literal {
                Some(path) => self.asset_paths.push((span, path)),
                None => self.error(
                    Diagnostic::error(
                        "`asset` takes its file's path as a string literal: the file is read when the program is built",
                        span,
                    )
                    .with_label("not a string literal"),
                ),
            }
        }
        if crate::stores::FUNCTIONS.contains(&short) {
            return Some(self.store_call(name, short, arguments, span));
        }
        if crate::sql::BATCH_FUNCTIONS.contains(&short) {
            return Some(self.sql_batch_call(name, short, arguments, span));
        }
        if short == "json_decode" {
            // `json_decode(text, like)`: a list of the type `like` is,
            // holding the text's value when the runtime reads it directly.
            let matched = self.match_arguments(
                &[
                    ("text".to_string(), Type::String),
                    ("like".to_string(), Type::Error),
                ],
                arguments,
                span,
                "`json_decode`",
            );
            return Some(match matched.get(1) {
                Some(Some((ty @ Type::List(_), _))) => ty.clone(),
                _ => Type::Error,
            });
        }
        if let "work_apart" | "work_pack" | "work_unpack" | "work_give" | "work_take" = short {
            // `work` (library/device.dst): `like` is a list of the type
            // read, or of the message given.
            let any = |name: &str| (name.to_string(), Type::Error);
            let parameters = match short {
                "work_apart" => vec![any("like")],
                "work_pack" => vec![any("value")],
                "work_unpack" => vec![("bytes".to_string(), Type::Bytes), any("like")],
                "work_give" => vec![
                    ("number".to_string(), Type::Int),
                    any("away"),
                    any("back"),
                    any("here"),
                ],
                _ => vec![("number".to_string(), Type::Int), any("like")],
            };
            let what = format!("`{short}`");
            let matched = self.match_arguments(&parameters, arguments, span, &what);
            return Some(match short {
                "work_apart" => Type::Bool,
                "work_pack" => Type::Bytes,
                "work_give" => Type::Unit,
                _ => match matched.get(1) {
                    Some(Some((ty @ Type::List(_), _))) => ty.clone(),
                    _ => Type::Error,
                },
            });
        }
        if short == "ui_kept" {
            // `ui_kept(app, desk, place, like, make)`: `make()`, a list of the type
            // `like` is, or what it gave last for the same three objects.
            let any = |name: &str| (name.to_string(), Type::Error);
            let parameters = [
                any("app"),
                any("desk"),
                any("place"),
                any("like"),
                any("make"),
            ];
            let matched = self.match_arguments(&parameters, arguments, span, "`ui_kept`");
            return Some(match matched.get(3) {
                Some(Some((ty @ Type::List(_), _))) => ty.clone(),
                _ => Type::Error,
            });
        }
        if short == "trace_span" {
            // `trace_span(works, name, attributes)`: a list of the result of
            // the one function of `works`.
            let parameters = [
                ("works".to_string(), Type::Error),
                ("name".to_string(), Type::String),
                ("attributes".to_string(), Type::String),
            ];
            let matched = self.match_arguments(&parameters, arguments, span, "`trace_span`");
            return Some(match matched.first() {
                Some(Some((Type::List(work), _))) => match &**work {
                    Type::Function(function) => Type::List(Box::new(function.return_type.clone())),
                    _ => Type::Error,
                },
                _ => Type::Error,
            });
        }
        if short == "network_serve" {
            // `network_serve(works, listener)`: the one function of `works`
            // for each connection.
            let parameters = [
                ("works".to_string(), Type::Error),
                ("listener".to_string(), Type::String),
            ];
            self.match_arguments(&parameters, arguments, span, "`network_serve`");
            return Some(Type::Unit);
        }
        if short == "measured" {
            // `measured(works)`: runs the one function of `works`.
            let parameters = [("works".to_string(), Type::Error)];
            self.match_arguments(&parameters, arguments, span, "`measured`");
            return Some(Type::Unit);
        }
        if short == "first_finished" {
            // `first_finished(works, limit)`: a list of the result of the
            // first of `works` to finish, or an empty one past the limit.
            let parameters = [
                ("works".to_string(), Type::Error),
                ("limit".to_string(), Type::Int),
            ];
            let matched = self.match_arguments(&parameters, arguments, span, "`first_finished`");
            return Some(match matched.first() {
                Some(Some((Type::List(work), _))) => match &**work {
                    Type::Function(function) => Type::List(Box::new(function.return_type.clone())),
                    _ => Type::Error,
                },
                _ => Type::Error,
            });
        }
        if short == crate::expect::COMPARED {
            // `expect(a == b)` with both sides printable, as rewritten by
            // [`crate::expect`]: the check and the two sides as text.
            let parameters = vec![
                ("condition".to_string(), Type::Bool),
                ("left".to_string(), Type::Error),
                ("right".to_string(), Type::Error),
            ];
            let matched = self.match_arguments(&parameters, arguments, span, "`expect`");
            for (ty, value_span) in matched.iter().skip(1).flatten() {
                let (ty, value_span) = (ty.clone(), *value_span);
                self.require_printable(&ty, value_span, "shown");
            }
            return Some(Type::Unit);
        }
        if short == crate::equality::ORDER {
            // One field of two objects, in the body of a `compare` the
            // compiler writes.
            let parameters = [
                ("left".to_string(), Type::Error),
                ("right".to_string(), Type::Error),
            ];
            let matched = self.match_arguments(&parameters, arguments, span, "`compare`");
            if let Some(Some((ty, value_span))) = matched.first() {
                let (ty, value_span) = (ty.clone(), *value_span);
                self.require_order(&ty, value_span);
            }
            return Some(Type::Int);
        }
        let (parameters, return_type) = self.built_in_signature(short)?;
        if short == "print" || short == "eprint" {
            // Check printability with the dedicated message.
            let matched = self.match_arguments(&parameters, arguments, span, &format!("`{short}`"));
            if let Some(Some((ty, value_span))) = matched.first() {
                let (ty, value_span) = (ty.clone(), *value_span);
                self.require_printable(&ty, value_span, "printed");
            }
            return Some(Type::Unit);
        }
        let signature = Signature {
            defaults: None,
            name: name.to_string(),
            parameters,
            return_type,
        };
        Some(self.call_signature(&signature, arguments, span, &format!("`{name}`")))
    }

    /// The parameters and result of a built-in function, by its short name.
    /// `None` for `to_json`, whose parameter can be of many types.
    fn built_in_signature(&mut self, short: &str) -> Option<(Vec<(String, Type)>, Type)> {
        let file_error = self.file_error();
        let fallible =
            |success: Type| Type::Fallible(Box::new(success), Box::new(file_error.clone()));
        let path = || ("path".to_string(), Type::String);
        // Text or bytes: anything with `to_bytes()`.
        let contents = || ("contents".to_string(), Type::body());
        let (parameters, return_type) = match short {
            "append_file" => (vec![path(), contents()], fallible(Type::Unit)),
            "delete_file" | "create_folder" | "delete_folder" => {
                (vec![path()], fallible(Type::Unit))
            }
            "temporary_folder_path" => (Vec::new(), fallible(Type::String)),
            "copy_file" | "move_file" => (
                vec![path(), ("to".to_string(), Type::String)],
                fallible(Type::Unit),
            ),
            "file_facts" => (vec![path()], fallible(Type::String)),
            "file_mode" => (
                vec![path(), ("mode".to_string(), Type::Int)],
                fallible(Type::Unit),
            ),
            "input_bytes" => (vec![("count".to_string(), Type::Int)], Type::Bytes),
            "output_bytes" => (vec![("contents".to_string(), Type::Bytes)], Type::Unit),
            "system_fact" => (vec![("number".to_string(), Type::Int)], Type::String),
            "file_part" => (
                vec![
                    path(),
                    ("start".to_string(), Type::Int),
                    ("count".to_string(), Type::Int),
                ],
                fallible(Type::Bytes),
            ),
            "file_exists" => (vec![path()], Type::Bool),
            "system_seed" => (Vec::new(), Type::Int),
            "arguments" => (Vec::new(), Type::List(Box::new(Type::String))),
            "environment" => (
                vec![("name".to_string(), Type::String)],
                Type::optional(Type::String),
            ),
            "local_zone" => (Vec::new(), Type::String),
            "code_of" => (vec![("character".to_string(), Type::String)], Type::Int),
            "character_of" => (vec![("code".to_string(), Type::Int)], Type::String),
            "json_quoted" => (vec![("text".to_string(), Type::String)], Type::String),
            "json_quoted_onto" => (
                vec![
                    ("out".to_string(), Type::String),
                    ("text".to_string(), Type::String),
                ],
                Type::String,
            ),
            "json_tokens" => (
                vec![("text".to_string(), Type::String)],
                Type::List(Box::new(Type::String)),
            ),
            "json_build" => {
                let json = match self.declarations.get("json.Json") {
                    Some(Declaration::Enum(id)) => Type::Enum(*id),
                    _ => Type::Error,
                };
                let pair = self.pair_type(Type::String, json.clone());
                let list = |ty: &Type| Type::List(Box::new(ty.clone()));
                let make = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![
                        ("kind".to_string(), Type::Int),
                        ("number".to_string(), Type::Float),
                        ("text".to_string(), Type::String),
                        ("items".to_string(), list(&json)),
                        ("fields".to_string(), list(&pair)),
                    ],
                    return_type: json.clone(),
                }));
                let field = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![
                        ("key".to_string(), Type::String),
                        ("value".to_string(), json.clone()),
                    ],
                    return_type: pair,
                }));
                (
                    vec![
                        ("text".to_string(), Type::String),
                        ("make".to_string(), make),
                        ("field".to_string(), field),
                    ],
                    list(&json),
                )
            }
            "json_token_position" => (
                vec![
                    ("text".to_string(), Type::String),
                    ("index".to_string(), Type::Int),
                ],
                Type::Int,
            ),
            "pause" => (vec![("nanoseconds".to_string(), Type::Int)], Type::Unit),
            "zone_data" => (vec![path()], fallible(Type::List(Box::new(Type::Int)))),
            "server_run" => {
                let text = |name: &str| (name.to_string(), Type::String);
                let answer = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![text("request")],
                    return_type: Type::String,
                }));
                // HTTP requests: given the runtime's request (see
                // `server_request_*`), gives `server_reply`'s "".
                let request = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![("request".to_string(), Type::Int)],
                    return_type: Type::String,
                }));
                (
                    vec![
                        text("host"),
                        ("port".to_string(), Type::Int),
                        text("certificate"),
                        text("key"),
                        text("files"),
                        text("caches"),
                        text("sockets"),
                        ("body_limit".to_string(), Type::Int),
                        ("answer".to_string(), answer),
                        ("request".to_string(), request),
                    ],
                    Type::String,
                )
            }
            "update_run" => (
                vec![
                    ("operation".to_string(), Type::String),
                    ("path".to_string(), Type::String),
                ],
                Type::String,
            ),
            "process_run" | "process_start" => {
                (vec![("request".to_string(), Type::String)], Type::String)
            }
            "process_control" => (
                vec![
                    ("number".to_string(), Type::Int),
                    ("operation".to_string(), Type::String),
                    ("text".to_string(), Type::String),
                ],
                Type::String,
            ),
            "process_lines" => (
                vec![
                    ("number".to_string(), Type::Int),
                    ("which".to_string(), Type::Int),
                ],
                Type::Generator(Box::new(Type::String)),
            ),
            // The server's own fields hold any bytes (a request's body).
            "bytes_text" => (vec![("bytes".to_string(), Type::Bytes)], Type::String),
            "asset" => (vec![("path".to_string(), Type::String)], Type::Bytes),
            "graphics_pick" => (
                vec![
                    ("list".to_string(), Type::List(Box::new(Type::Float))),
                    ("files".to_string(), Type::List(Box::new(Type::Bytes))),
                    ("width".to_string(), Type::Float),
                    ("height".to_string(), Type::Float),
                    ("x".to_string(), Type::Float),
                    ("y".to_string(), Type::Float),
                ],
                Type::Int,
            ),
            "graphics_frame" => (
                vec![
                    ("list".to_string(), Type::List(Box::new(Type::Float))),
                    ("files".to_string(), Type::List(Box::new(Type::Bytes))),
                    ("width".to_string(), Type::Float),
                    ("height".to_string(), Type::Float),
                ],
                Type::Int,
            ),
            "graphics_measure" => (
                vec![
                    ("text".to_string(), Type::String),
                    ("font".to_string(), Type::Bytes),
                    ("size".to_string(), Type::Float),
                    ("width".to_string(), Type::Float),
                    ("line_height".to_string(), Type::Float),
                    ("spacing".to_string(), Type::Float),
                    ("part".to_string(), Type::Int),
                ],
                Type::Float,
            ),
            "sound_kind" | "sound_shape" => (vec![("file".to_string(), Type::Bytes)], Type::Int),
            "sound_encode_wav" => (
                vec![
                    ("file".to_string(), Type::Bytes),
                    ("format".to_string(), Type::Int),
                ],
                Type::Bytes,
            ),
            "ui_target" => (Vec::new(), Type::Int),
            "sound_ready" => (Vec::new(), Type::String),
            "sound_record" => (vec![("seconds".to_string(), Type::Float)], Type::Bytes),
            "sound_encode" => (
                vec![
                    ("samples".to_string(), Type::List(Box::new(Type::Float))),
                    ("rate".to_string(), Type::Int),
                    ("channels".to_string(), Type::Int),
                    ("format".to_string(), Type::Int),
                ],
                Type::Bytes,
            ),
            "sound_run" => (
                vec![
                    ("numbers".to_string(), Type::List(Box::new(Type::Float))),
                    ("files".to_string(), Type::List(Box::new(Type::Bytes))),
                    ("names".to_string(), Type::List(Box::new(Type::String))),
                ],
                Type::Unit,
            ),
            "sound_wait" => (vec![("channel".to_string(), Type::String)], Type::Unit),
            "graphics_requests" => (vec![("text".to_string(), Type::String)], Type::Unit),
            "graphics_images" => (
                vec![("images".to_string(), Type::List(Box::new(Type::Bytes)))],
                Type::Unit,
            ),
            "server_fields" => (
                vec![("text".to_string(), Type::String)],
                Type::List(Box::new(Type::String)),
            ),
            "trace_id" => (Vec::new(), Type::String),
            "server_route" => (vec![("path".to_string(), Type::String)], Type::Unit),
            "server_request_text" => (
                vec![
                    ("request".to_string(), Type::Int),
                    ("part".to_string(), Type::Int),
                ],
                Type::String,
            ),
            "server_request_connection" => (vec![("request".to_string(), Type::Int)], Type::Int),
            "server_request_body" => (vec![("request".to_string(), Type::Int)], Type::Bytes),
            "server_request_headers" => (
                vec![("request".to_string(), Type::Int)],
                Type::Map(Box::new(Type::String), Box::new(Type::String)),
            ),
            "server_request_attributes" => (
                vec![
                    ("request".to_string(), Type::Int),
                    ("languages".to_string(), Type::String),
                ],
                Type::Map(Box::new(Type::String), Box::new(Type::String)),
            ),
            "server_request_query" => (
                vec![("request".to_string(), Type::Int)],
                Type::Map(
                    Box::new(Type::String),
                    Box::new(Type::List(Box::new(Type::String))),
                ),
            ),
            "server_reply" => (
                vec![
                    ("request".to_string(), Type::Int),
                    ("status".to_string(), Type::Int),
                    ("reason".to_string(), Type::String),
                    (
                        "headers".to_string(),
                        Type::Map(Box::new(Type::String), Box::new(Type::String)),
                    ),
                    ("body".to_string(), Type::Bytes),
                ],
                Type::String,
            ),
            "regex_run" => (
                vec![
                    ("pattern".to_string(), Type::String),
                    ("text".to_string(), Type::String),
                    ("start".to_string(), Type::Int),
                    ("mode".to_string(), Type::Int),
                ],
                Type::List(Box::new(Type::Int)),
            ),
            "regex_error" => (vec![("pattern".to_string(), Type::String)], Type::String),
            "url_escape" | "url_unescape" => {
                (vec![("text".to_string(), Type::String)], Type::String)
            }
            "hash_run" => (
                vec![
                    ("algorithm".to_string(), Type::String),
                    ("secret".to_string(), Type::Bytes),
                    ("data".to_string(), Type::Bytes),
                ],
                Type::String,
            ),
            "image_run" => (
                vec![
                    ("request".to_string(), Type::String),
                    ("image".to_string(), Type::Bytes),
                ],
                Type::Bytes,
            ),
            "html_run" => (
                vec![
                    ("request".to_string(), Type::String),
                    ("data".to_string(), Type::Bytes),
                ],
                Type::Bytes,
            ),
            "zip_run" => (
                vec![
                    ("request".to_string(), Type::String),
                    ("data".to_string(), Type::Bytes),
                ],
                Type::Bytes,
            ),
            "regex_names" => (
                vec![("pattern".to_string(), Type::String)],
                Type::List(Box::new(Type::String)),
            ),
            "redis_run" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![
                        text("target"),
                        text("operation"),
                        text("url"),
                        ("words".to_string(), Type::List(Box::new(Type::String))),
                    ],
                    Type::List(Box::new(Type::String)),
                )
            }
            "redis_listen" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![text("target"), text("url"), text("key")],
                    Type::Generator(Box::new(Type::String)),
                )
            }
            "redis_follow" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![text("target"), text("url"), text("key"), text("after")],
                    Type::Generator(Box::new(Type::String)),
                )
            }
            "redis_subscribe" => {
                let text = |name: &str| (name.to_string(), Type::String);
                let handler = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![text("message")],
                    return_type: Type::String,
                }));
                (
                    vec![
                        text("target"),
                        text("url"),
                        text("key"),
                        ("handler".to_string(), handler),
                    ],
                    Type::Unit,
                )
            }
            "network_run" => (
                vec![
                    ("operation".to_string(), Type::String),
                    ("arguments".to_string(), Type::String),
                    ("bytes".to_string(), Type::Bytes),
                ],
                Type::Bytes,
            ),
            "network_coming" => (
                vec![
                    ("kind".to_string(), Type::String),
                    ("number".to_string(), Type::String),
                ],
                Type::Generator(Box::new(Type::Bytes)),
            ),
            "socket_messages" => (
                vec![("arguments".to_string(), Type::String)],
                Type::Generator(Box::new(Type::String)),
            ),
            "server_state" | "security_run" | "mail_run" | "metrics_run" | "log_run"
            | "socket_run" => (
                vec![
                    ("operation".to_string(), Type::String),
                    ("arguments".to_string(), Type::String),
                ],
                Type::String,
            ),
            "graphics_run" | "graphics_next" => {
                let handler = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![("event".to_string(), Type::String)],
                    return_type: Type::List(Box::new(Type::Float)),
                }));
                let mut parameters = vec![("handler".to_string(), handler)];
                if short == "graphics_run" {
                    parameters.insert(0, ("settings".to_string(), Type::String));
                }
                (parameters, Type::Unit)
            }
            "browser_next" => {
                let handler = Type::Function(Arc::new(Signature {
                    defaults: None,
                    name: "call".to_string(),
                    parameters: vec![("event".to_string(), Type::String)],
                    return_type: Type::String,
                }));
                (vec![("handler".to_string(), handler)], Type::Unit)
            }
            "server_publish" => (
                vec![
                    ("topic".to_string(), Type::String),
                    ("text".to_string(), Type::String),
                ],
                Type::Unit,
            ),
            "server_stream" => (
                vec![
                    ("connection".to_string(), Type::Int),
                    ("text".to_string(), Type::String),
                ],
                Type::Bool,
            ),
            "sql_run" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![
                        text("name"),
                        text("driver"),
                        text("address"),
                        text("schema"),
                        text("tables"),
                        text("statement"),
                        ("parameters".to_string(), Type::List(Box::new(Type::String))),
                    ],
                    fallible(Type::List(Box::new(Type::String))),
                )
            }
            "sql_version" => (
                vec![
                    ("name".to_string(), Type::String),
                    ("tables".to_string(), Type::String),
                ],
                Type::Int,
            ),
            // The text with each `?` numbered from `start` on.
            "sql_numbered" => (
                vec![
                    ("text".to_string(), Type::String),
                    ("start".to_string(), Type::Int),
                ],
                Type::String,
            ),
            // `$first, $first + 1, ...`.
            "sql_places" => (
                vec![
                    ("first".to_string(), Type::Int),
                    ("count".to_string(), Type::Int),
                ],
                Type::String,
            ),
            // A cell of a statement's result (`sql.Rows`).
            "sql_int" => (
                vec![
                    ("cells".to_string(), Type::List(Box::new(Type::String))),
                    ("index".to_string(), Type::Int),
                ],
                Type::Optional(Box::new(Type::Int)),
            ),
            "sql_float" => (
                vec![
                    ("cells".to_string(), Type::List(Box::new(Type::String))),
                    ("index".to_string(), Type::Int),
                ],
                Type::Optional(Box::new(Type::Float)),
            ),
            "sql_text" => (
                vec![
                    ("cells".to_string(), Type::List(Box::new(Type::String))),
                    ("index".to_string(), Type::Int),
                ],
                Type::Optional(Box::new(Type::String)),
            ),
            "http_open" => (Vec::new(), Type::Int),
            "http_stream" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![
                        text("method"),
                        text("url"),
                        text("headers"),
                        ("body".to_string(), Type::Bytes),
                        ("milliseconds".to_string(), Type::Int),
                    ],
                    Type::Generator(Box::new(Type::Bytes)),
                )
            }
            "http_head" => (
                vec![
                    ("url".to_string(), Type::String),
                    ("stream".to_string(), Type::Generator(Box::new(Type::Bytes))),
                ],
                fallible(Type::Bytes),
            ),
            "http_download" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![
                        text("method"),
                        text("url"),
                        text("headers"),
                        ("body".to_string(), Type::Bytes),
                        ("milliseconds".to_string(), Type::Int),
                        text("path"),
                    ],
                    fallible(Type::Bytes),
                )
            }
            "piece_lines" => (
                vec![("source".to_string(), Type::Generator(Box::new(Type::Bytes)))],
                Type::Generator(Box::new(Type::Bytes)),
            ),
            "http_close" => (vec![("client".to_string(), Type::Int)], Type::Unit),
            "client_read" | "client_write" => {
                let text = |name: &str| (name.to_string(), Type::String);
                (
                    vec![
                        ("client".to_string(), Type::Int),
                        text("method"),
                        text("url"),
                        text("headers"),
                        ("body".to_string(), Type::Bytes),
                        ("milliseconds".to_string(), Type::Int),
                    ],
                    fallible(Type::Bytes),
                )
            }
            // Bytes over the network; text from a page.
            "http_read" | "http_write" | "browser_fetch" => {
                let text = |name: &str| (name.to_string(), Type::String);
                let body = if short == "browser_fetch" {
                    Type::String
                } else {
                    Type::Bytes
                };
                (
                    vec![
                        text("method"),
                        text("url"),
                        text("headers"),
                        ("body".to_string(), body.clone()),
                        ("milliseconds".to_string(), Type::Int),
                    ],
                    fallible(body),
                )
            }
            "now" => {
                let instant = match self.declarations.get("time.Instant") {
                    Some(Declaration::Class(id)) => Type::Class(*id),
                    _ => Type::Error,
                };
                (Vec::new(), instant)
            }
            "list_folder" => (vec![path()], fallible(Type::List(Box::new(Type::String)))),
            "print" | "eprint" => (vec![("value".to_string(), Type::printable())], Type::Unit),
            "read_line" => (Vec::new(), Type::optional(Type::String)),
            "read_file" => (vec![path()], fallible(Type::String)),
            "read_bytes" => (vec![path()], fallible(Type::Bytes)),
            "write_file" => (vec![path(), contents()], fallible(Type::Unit)),
            "panic" => (vec![("message".to_string(), Type::String)], Type::Never),
            "exit" => (vec![("code".to_string(), Type::Int)], Type::Never),
            "expect" => (vec![("condition".to_string(), Type::Bool)], Type::Unit),
            _ => return None,
        };
        Some((parameters, return_type))
    }

    /// `with` on classes and the generic list methods `map`, `filter` and `fold`.
    fn built_in_method(
        &mut self,
        object_type: &Type,
        field: &Identifier,
        arguments: &[Argument],
        span: Span,
    ) -> Option<Type> {
        match (object_type, field.name.as_str()) {
            // `2.power(10)`: an exponent written as a literal cannot be
            // negative, so the power cannot fail.
            (Type::Int, "power")
                if arguments.len() == 1 && arguments[0].value.is_nonnegative_integer_literal() =>
            {
                let signature = Signature {
                    defaults: None,
                    name: "power".to_string(),
                    parameters: vec![("exponent".to_string(), Type::Int)],
                    return_type: Type::Int,
                };
                Some(self.call_signature(&signature, arguments, span, "`power`"))
            }
            (Type::Fallible(success, error), "map_failure") => {
                let [argument] = arguments else {
                    self.error(
                        Diagnostic::error("`map_failure` takes one function", span)
                            .with_label("wrong number of arguments")
                            .with_help("write `value.map_failure(change)`, where `change` takes the failure and gives the new one"),
                    );
                    self.skip_arguments(arguments);
                    return Some(Type::Error);
                };
                let awaited = self.await_function(&argument.value, &any_function(1));
                let change = self.expression(&argument.value, true);
                self.function_hint = awaited;
                if change.is_error() {
                    return Some(Type::Error);
                }
                let Some(signature) = self.callable(&change) else {
                    self.error(
                        Diagnostic::error("`map_failure` takes a function", argument.value.span)
                            .with_label(format!("this is `{}`", self.display(&change)))
                            .with_help("pass a function taking the failure and giving the new one"),
                    );
                    return Some(Type::Error);
                };
                let fits = match signature.parameters.as_slice() {
                    [(_, parameter)] => self.types.fits(error, parameter),
                    _ => false,
                };
                if !fits {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "`map_failure` needs a function taking a `{}`",
                                self.display(error)
                            ),
                            argument.value.span,
                        )
                        .with_label(format!("this is `{}`", self.display(&change))),
                    );
                    return Some(Type::Error);
                }
                self.failure_requests.push(FailureRequest::Map(span));
                Some(Type::Fallible(
                    success.clone(),
                    Box::new(signature.return_type.clone()),
                ))
            }
            (Type::Class(class), "with") => {
                let info = self.types.classes[*class].clone();
                if let Some(argument) = arguments.iter().find(|argument| argument.name.is_none()) {
                    self.error(
                        Diagnostic::error(
                            "`with` takes the fields to change by name",
                            argument.value.span,
                        )
                        .with_label("no field name")
                        .with_help("write `value.with(field = new_value)`"),
                    );
                    self.skip_arguments(arguments);
                    return Some(object_type.clone());
                }
                let mut paths: Vec<(Vec<usize>, &Identifier)> = Vec::new();
                for argument in arguments {
                    let ty = self.expression(&argument.value, true);
                    let name = argument.name.as_ref().expect("checked above");
                    match self.types.field_path(*class, &name.name) {
                        Some((path, expected)) => {
                            self.check_private(*class, &name.name, name.span);
                            if !self.types.fits(&ty, &expected) {
                                self.mismatch(
                                    &ty,
                                    &expected,
                                    argument.value.span,
                                    &format!("field `{}`", name.name),
                                );
                            }
                            // `owner = ...` and `name = ...` (through `owner`)
                            // in one copy would change the same field twice.
                            if let Some((_, other)) = paths.iter().find(|(other, _)| {
                                other.starts_with(&path) || path.starts_with(other)
                            }) {
                                self.error(
                                    Diagnostic::error(
                                        format!("`{}` is changed twice", info.fields[path[0]].0),
                                        name.span,
                                    )
                                    .with_label(format!("changes `{}`", info.fields[path[0]].0))
                                    .with_related(other.span, "also changes it")
                                    .with_help("change it once, in one argument"),
                                );
                            }
                            paths.push((path, name));
                        }
                        None if self.types.exposed_via(*class, &name.name).is_some()
                            && self
                                .types
                                .members(&Type::Class(*class))
                                .is_some_and(|members| members.field(&name.name).is_some()) =>
                        {
                            self.error(
                                Diagnostic::error(
                                    format!("`with` cannot change `{}` here", name.name),
                                    name.span,
                                )
                                .with_label("it comes through an exposed field whose type is a shape")
                                .with_help("only fields reached through fields of a class type can be changed with `with`"),
                            );
                        }
                        None => {
                            let candidates = info.fields.iter().map(|(name, _)| name.as_str());
                            let mut diagnostic = Diagnostic::error(
                                format!("`{}` has no field `{}`", info.name, name.name),
                                name.span,
                            )
                            .with_label("unknown field");
                            if let Some(suggestion) = closest(&name.name, candidates) {
                                diagnostic =
                                    diagnostic.with_help(format!("did you mean `{suggestion}`?"));
                            }
                            self.error(diagnostic);
                        }
                    }
                }
                Some(object_type.clone())
            }
            (Type::List(element) | Type::Generator(element), "map" | "filter" | "fold") => {
                // On a list these build a list; on a generator they stay lazy.
                let lazy = matches!(object_type, Type::Generator(_));
                let wrap = move |element: Type| {
                    if lazy {
                        Type::Generator(Box::new(element))
                    } else {
                        Type::List(Box::new(element))
                    }
                };
                let element = (**element).clone();
                let method = field.name.as_str();
                let parameters: Vec<(String, Type)> = match method {
                    "fold" => vec![
                        ("initial".to_string(), Type::Error),
                        ("combine".to_string(), any_function(2)),
                    ],
                    "map" => vec![("transform".to_string(), any_function(1))],
                    _ => vec![("keep".to_string(), any_function(1))],
                };
                let description = format!("`.{method}`");
                let matched = self.match_arguments(&parameters, arguments, span, &description);
                let function = matched.last().cloned().flatten();
                let Some((function_type, function_span)) = function else {
                    return Some(Type::Error);
                };
                if function_type.is_error() {
                    return Some(Type::Error);
                }
                let Some(signature) = self.callable(&function_type) else {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "{description} needs a function, but this is `{}`",
                                self.display(&function_type)
                            ),
                            function_span,
                        )
                        .with_label("not callable")
                        .with_help("pass a named function, as in `numbers.map(square)`"),
                    );
                    return Some(Type::Error);
                };
                let expected_count = if method == "fold" { 2 } else { 1 };
                let shape_help = match method {
                    "map" => format!("`fun transform(item: {}) -> T`", self.display(&element)),
                    "filter" => format!("`fun keep(item: {}) -> Bool`", self.display(&element)),
                    _ => format!(
                        "`fun combine(total: T, item: {}) -> T`",
                        self.display(&element)
                    ),
                };
                if signature.parameters.len() != expected_count {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "{description} calls its function with {expected_count} {}, but `{}` takes {}",
                                if expected_count == 1 { "argument" } else { "arguments" },
                                signature.name,
                                signature.parameters.len()
                            ),
                            function_span,
                        )
                        .with_label("wrong number of parameters")
                        .with_help(format!("the function should look like {shape_help}")),
                    );
                    return Some(Type::Error);
                }
                let item_parameter = &signature.parameters[expected_count - 1].1;
                if !self.types.fits(&element, item_parameter) {
                    self.error(
                        Diagnostic::error(
                            format!(
                                "`{}` takes `{}`, but the list holds `{}`",
                                signature.name,
                                self.display(item_parameter),
                                self.display(&element)
                            ),
                            function_span,
                        )
                        .with_label("incompatible function")
                        .with_help(format!("the function should look like {shape_help}")),
                    );
                    return Some(Type::Error);
                }
                match method {
                    "map" => Some(wrap(signature.return_type.clone())),
                    "filter" => {
                        if signature.return_type != Type::Bool {
                            self.error(
                                Diagnostic::error(
                                    format!(
                                        "`.filter` needs a function returning `Bool`, but `{}` returns `{}`",
                                        signature.name,
                                        self.display(&signature.return_type)
                                    ),
                                    function_span,
                                )
                                .with_label("not a test"),
                            );
                        }
                        Some(wrap(element))
                    }
                    _ => {
                        let total = signature.parameters[0].1.clone();
                        if let Some(Some((initial, initial_span))) = matched.first()
                            && !self.types.fits(initial, &total)
                        {
                            let (initial, initial_span) = (initial.clone(), *initial_span);
                            self.mismatch(&initial, &total, initial_span, "the starting value");
                        }
                        if !self.types.fits(&signature.return_type, &total) {
                            self.error(
                                Diagnostic::error(
                                    format!(
                                        "`{}` returns `{}`, but `.fold` passes that back as its first argument, `{}`",
                                        signature.name,
                                        self.display(&signature.return_type),
                                        self.display(&total)
                                    ),
                                    function_span,
                                )
                                .with_label("incompatible function")
                                .with_help(format!("the function should look like {shape_help}")),
                            );
                        }
                        Some(signature.return_type.clone())
                    }
                }
            }
            (Type::Generator(element), "find" | "any" | "all" | "count") => {
                Some(self.list_test_method(element, field, arguments, span))
            }
            (Type::List(element), "flat_map") => Some(self.flat_map(element, arguments, span)),
            (Type::List(element), "flatten") => {
                let signature = Signature {
                    defaults: None,
                    name: "flatten".to_string(),
                    parameters: Vec::new(),
                    return_type: Type::Error,
                };
                self.call_signature(&signature, arguments, span, "`.flatten`");
                match &**element {
                    Type::List(_) | Type::Never | Type::Error => Some((**element).clone()),
                    other => {
                        self.error(
                            Diagnostic::error(
                                format!(
                                    "`.flatten` needs a list of lists, but the list holds `{}`",
                                    self.display(other)
                                ),
                                field.span,
                            )
                            .with_label("not lists")
                            .with_help("use the list as it is, or `.flat_map(transform)` to turn each item into a list"),
                        );
                        Some(Type::Error)
                    }
                }
            }
            (
                Type::List(element),
                "find"
                | "any"
                | "all"
                | "count"
                | "sorted_by"
                | "sorted_by_descending"
                | "minimum_by"
                | "maximum_by"
                | "group_by",
            ) => Some(self.list_test_method(element, field, arguments, span)),
            (Type::List(element) | Type::Generator(element), "zip") => {
                Some(self.zip(element, arguments, span))
            }
            (Type::List(element), "with_index") => {
                let signature = Signature {
                    defaults: None,
                    name: "with_index".to_string(),
                    parameters: Vec::new(),
                    return_type: Type::Error,
                };
                self.call_signature(&signature, arguments, span, "`.with_index`");
                let pair = self.pair_type(Type::Int, (**element).clone());
                Some(Type::List(Box::new(pair)))
            }
            (Type::List(element), "all_or_failure") => {
                let signature = Signature {
                    defaults: None,
                    name: "all_or_failure".to_string(),
                    parameters: Vec::new(),
                    return_type: Type::Error,
                };
                self.call_signature(&signature, arguments, span, "`.all_or_failure`");
                match &**element {
                    Type::Fallible(success, error) => Some(Type::Fallible(
                        Box::new(Type::List(success.clone())),
                        error.clone(),
                    )),
                    Type::Never | Type::Error => Some(Type::List(element.clone())),
                    other => {
                        self.error(
                            Diagnostic::error(
                                format!(
                                    "`.all_or_failure` needs a list of items that may fail, but the list holds `{}`",
                                    self.display(other)
                                ),
                                field.span,
                            )
                            .with_label("never fails")
                            .with_help("no item can fail: use the list as it is"),
                        );
                        Some(Type::Error)
                    }
                }
            }
            (Type::List(element), "present") => {
                let signature = Signature {
                    defaults: None,
                    name: "present".to_string(),
                    parameters: Vec::new(),
                    return_type: Type::Error,
                };
                self.call_signature(&signature, arguments, span, "`.present`");
                match &**element {
                    Type::Optional(inner) => Some(Type::List(inner.clone())),
                    Type::Never | Type::Error => Some(Type::List(element.clone())),
                    other => {
                        self.error(
                            Diagnostic::error(
                                format!(
                                    "`.present` needs a list of items that may be absent, but the list holds `{}`",
                                    self.display(other)
                                ),
                                field.span,
                            )
                            .with_label("always present")
                            .with_help("every item is already there: use the list as it is"),
                        );
                        Some(Type::Error)
                    }
                }
            }
            (
                Type::List(element),
                "contains" | "index_of" | "sorted" | "minimum" | "maximum" | "join" | "sum"
                | "to_set",
            )
            | (Type::Generator(element), "to_set") => {
                Some(self.list_item_method(object_type, element, field, arguments, span))
            }
            (Type::List(element) | Type::Generator(element), "to_map") => {
                let element = (**element).clone();
                let signature = Signature {
                    defaults: None,
                    name: "to_map".to_string(),
                    parameters: Vec::new(),
                    return_type: Type::Error,
                };
                self.call_signature(&signature, arguments, span, "`.to_map`");
                let parts = self.pair_parts(&element);
                match parts {
                    Some((key, value)) => {
                        self.require_key(&key, field.span, "map keys");
                        let key = self.types.key_of(&key);
                        Some(Type::Map(Box::new(key), Box::new(value)))
                    }
                    None if matches!(element, Type::Never | Type::Error) => {
                        Some(Type::Map(Box::new(Type::Never), Box::new(Type::Never)))
                    }
                    None => {
                        let kind = sequence_kind(object_type);
                        self.error(
                            Diagnostic::error(
                                format!(
                                    "`.to_map` needs a {kind} of pairs, but the {kind} holds `{}`",
                                    self.display(&element)
                                ),
                                field.span,
                            )
                            .with_label("not pairs")
                            .with_help("make pairs first, as in `users.map(entry).to_map()` with `fun entry(user: User) -> Pair<String, User> { user.name -> user }`"),
                        );
                        Some(Type::Error)
                    }
                }
            }
            (Type::Map(key, value), "entries") => {
                let signature = Signature {
                    defaults: None,
                    name: "entries".to_string(),
                    parameters: Vec::new(),
                    return_type: Type::Error,
                };
                self.call_signature(&signature, arguments, span, "`.entries`");
                let pair = self.pair_type((**key).clone(), (**value).clone());
                Some(Type::List(Box::new(pair)))
            }
            _ => None,
        }
    }

    /// Whether `==` works on two values of this type: basic types, values
    /// with a fitting `equals` method, and enums whose fields all compare
    /// (recorded, for their `equals` to be generated).
    fn supports_equality(&mut self, ty: &Type) -> bool {
        if matches!(
            ty,
            Type::Int
                | Type::Float
                | Type::Bool
                | Type::String
                | Type::Bytes
                | Type::Unit
                | Type::Error
                | Type::Never
                | Type::Set(_)
        ) {
            return true;
        }
        match ty {
            Type::List(item) | Type::Optional(item) => return self.supports_equality(item),
            Type::Map(_, value) => return self.supports_equality(value),
            _ => {}
        }
        if let Some((first, second)) = self.pair_parts(ty) {
            return self.supports_equality(&first) && self.supports_equality(&second);
        }
        let equals = self
            .types
            .members(ty)
            .and_then(|members| members.method("equals").cloned());
        if let Some(equals) = equals {
            return equals.parameters.len() == 1
                && equals.return_type == Type::Bool
                && self.types.fits(ty, &equals.parameters[0].1);
        }
        let Some(enumeration) = self.types.enum_of(ty) else {
            return false;
        };
        let mut enums = Vec::new();
        if self.enum_comparable(enumeration, &mut enums).is_err() {
            return false;
        }
        for enumeration in enums {
            if !self.equality_requests.contains(&enumeration) {
                self.equality_requests.push(enumeration);
            }
        }
        true
    }

    /// Whether `==` compares two pairs: at one type, which one of the sides
    /// may have to be converted to (recorded).
    fn pairs_comparable(&mut self, left: &Type, right: &Type, span: Span) -> bool {
        let common = if left == right || self.types.fits(right, left) {
            left.clone()
        } else if self.types.fits(left, right) {
            right.clone()
        } else {
            return false;
        };
        if !self.supports_equality(&common) {
            return false;
        }
        if left != right {
            self.comparison_types.insert(span, common == *left);
        }
        true
    }

    /// The signature of a list or map method that only exists for some
    /// items (`contains`, `sorted`, `join`...), when it is taken as a
    /// function instead of called: `words.filter(known.contains)`.
    fn item_method_value(
        &mut self,
        object_type: &Type,
        field: &Identifier,
        span: Span,
    ) -> Option<Signature> {
        let (parameters, return_type) = match (object_type, field.name.as_str()) {
            (Type::List(element), "contains" | "index_of" | "join") => {
                let signature = self.list_item_signature(object_type, element, field);
                (signature.parameters, signature.return_type)
            }
            (
                Type::List(_),
                "sorted" | "minimum" | "maximum" | "sum" | "to_set" | "to_map" | "present"
                | "all_or_failure" | "with_index" | "flatten",
            )
            | (Type::Map(..), "entries") => (
                Vec::new(),
                self.built_in_method(object_type, field, &[], span)?,
            ),
            _ => return None,
        };
        Some(Signature {
            defaults: None,
            name: field.name.clone(),
            parameters,
            return_type,
        })
    }

    /// List methods that need something of the items: `contains` and
    /// `index_of` compare them with `==`, `sorted`, `minimum` and `maximum`
    /// order them, `join` needs strings and `sum` numbers.
    fn list_item_method(
        &mut self,
        sequence: &Type,
        element: &Type,
        field: &Identifier,
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        let signature = self.list_item_signature(sequence, element, field);
        self.call_signature(&signature, arguments, span, &format!("`.{}`", field.name))
    }

    fn list_item_signature(
        &mut self,
        sequence: &Type,
        element: &Type,
        field: &Identifier,
    ) -> Signature {
        let method = field.name.as_str();
        let item = element.clone();
        let list = Type::List(Box::new(item.clone()));
        let (parameters, return_type, fits, need, help): (Vec<(String, Type)>, Type, bool, &str, String) =
            match method {
                "contains" | "index_of" => (
                    vec![("item".to_string(), item.clone())],
                    if method == "contains" {
                        Type::Bool
                    } else {
                        Type::optional(Type::Int)
                    },
                    self.supports_equality(&item),
                    "items that can be compared with `==`",
                    if self.pair_parts(&item).is_some() {
                        "two pairs compare when both of their parts do".to_string()
                    } else {
                        format!(
                            "give `{}` a method `fun equals(other: {}) -> Bool`",
                            self.display(&item),
                            self.display(&item)
                        )
                    },
                ),
                "sorted" | "minimum" | "maximum" => (
                    Vec::new(),
                    if method == "sorted" {
                        list
                    } else {
                        Type::optional(item.clone())
                    },
                    self.is_ordered_type(&item),
                    "`Int`, `Float` or `String` items, enums, classes with `equals` and `compare`, or pairs or lists of these",
                    "give the class `equals` and `compare` methods, or use `.sorted_by(key)` with a function giving each item's `Int`, `Float` or `String` key".to_string(),
                ),
                "to_set" => (
                    Vec::new(),
                    Type::Set(Box::new(self.types.key_of(&item))),
                    self.is_key_type(&item),
                    "`Int`, `Float`, `String` or `Bool` items, enums, classes with `equals` and `compare`, or pairs or lists of these",
                    "give the class `equals` and `compare` methods, or use a field of each item, as in `users.map(name_of).to_set()`".to_string(),
                ),
                "join" => (
                    vec![("separator".to_string(), Type::String)],
                    Type::String,
                    matches!(item, Type::String | Type::Never | Type::Error),
                    "`String` items",
                    "turn the items into strings first, as in `items.map(describe).join(\", \")`".to_string(),
                ),
                _ => (
                    Vec::new(),
                    match item {
                        Type::Float => Type::Float,
                        _ => Type::Int,
                    },
                    matches!(item, Type::Int | Type::Float | Type::Never | Type::Error),
                    "`Int` or `Float` items",
                    "add other values with `.fold`".to_string(),
                ),
            };
        if !fits {
            self.error(
                Diagnostic::error(
                    format!(
                        "`.{method}` needs {need}, but the {} holds `{}`",
                        sequence_kind(sequence),
                        self.display(&item)
                    ),
                    field.span,
                )
                .with_label("unsupported items")
                .with_help(help),
            );
        }
        Signature {
            defaults: None,
            name: method.to_string(),
            parameters,
            return_type,
        }
    }

    /// `items.flat_map(transform)`: the lists `transform` gives, joined.
    fn flat_map(&mut self, element: &Type, arguments: &[Argument], span: Span) -> Type {
        let parameters = vec![("transform".to_string(), any_function(1))];
        let matched = self.match_arguments(&parameters, arguments, span, "`.flat_map`");
        let Some(Some((function_type, function_span))) = matched.first().cloned() else {
            return Type::Error;
        };
        if function_type.is_error() {
            return Type::Error;
        }
        if let Some(signature) = self.callable(&function_type)
            && signature.parameters.len() == 1
            && self.types.fits(element, &signature.parameters[0].1)
            && matches!(signature.return_type, Type::List(_) | Type::Error)
        {
            return signature.return_type.clone();
        }
        self.error(
            Diagnostic::error(
                format!(
                    "`.flat_map` cannot use `{}` here",
                    self.display(&function_type)
                ),
                function_span,
            )
            .with_label("incompatible function")
            .with_help(format!(
                "the function should look like `fun transform(item: {}) -> List<T>`",
                self.display(element)
            )),
        );
        Type::Error
    }

    /// `first.zip(second)`: a list of pairs, from a list or a generator of
    /// any items.
    fn zip(&mut self, element: &Type, arguments: &[Argument], span: Span) -> Type {
        let parameters = vec![("other".to_string(), Type::Error)];
        let matched = self.match_arguments(&parameters, arguments, span, "`.zip`");
        let Some(Some((other, other_span))) = matched.first().cloned() else {
            return Type::Error;
        };
        match other {
            Type::List(other) | Type::Generator(other) => {
                let pair = self.pair_type(element.clone(), *other);
                Type::List(Box::new(pair))
            }
            Type::Error => Type::Error,
            other => {
                self.error(
                    Diagnostic::error(
                        format!(
                            "`.zip` needs a list or a generator, but this is `{}`",
                            self.display(&other)
                        ),
                        other_span,
                    )
                    .with_label("not a list")
                    .with_help("`.zip` pairs the items at the same positions: `names.zip(ages)`"),
                );
                Type::Error
            }
        }
    }

    /// List methods that call a function on each item: `find`, `any`, `all`
    /// and `count` take a test, `sorted_by` and `sorted_by_descending` a key.
    fn list_test_method(
        &mut self,
        element: &Type,
        field: &Identifier,
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        let method = field.name.as_str();
        let item = element.clone();
        let result = match method {
            "find" | "minimum_by" | "maximum_by" => Type::optional(item.clone()),
            "any" | "all" => Type::Bool,
            "count" => Type::Int,
            // Told by what the key function gives, below.
            "group_by" => Type::Error,
            _ => Type::List(Box::new(item.clone())),
        };
        let grouping = method == "group_by";
        let sorting = method.starts_with("sorted_by") || method.ends_with("imum_by");
        let parameter = if sorting || grouping { "key" } else { "test" };
        let description = format!("`.{method}`");
        let parameters = vec![(parameter.to_string(), any_function(1))];
        let matched = self.match_arguments(&parameters, arguments, span, &description);
        let Some(Some((function_type, function_span))) = matched.first().cloned() else {
            return result;
        };
        if function_type.is_error() {
            return result;
        }
        let shape = if sorting {
            format!(
                "`fun key(item: {}) -> Int` (or `Float`, `String`, or a pair or a list of these \
                 for several keys in turn)",
                self.display(&item)
            )
        } else if grouping {
            format!(
                "`fun key(item: {}) -> K`, with a `K` that can be the key of a map",
                self.display(&item)
            )
        } else {
            format!("`fun test(item: {}) -> Bool`", self.display(&item))
        };
        let Some(signature) = self.callable(&function_type) else {
            self.error(
                Diagnostic::error(
                    format!(
                        "{description} needs a function, but this is `{}`",
                        self.display(&function_type)
                    ),
                    function_span,
                )
                .with_label("not callable")
                .with_help(format!("pass a named function like {shape}")),
            );
            return result;
        };
        let takes_item =
            signature.parameters.len() == 1 && self.types.fits(&item, &signature.parameters[0].1);
        let returns = if sorting {
            self.is_sort_key(&signature.return_type)
        } else {
            grouping || signature.return_type == Type::Bool
        };
        if !takes_item || !returns {
            self.error(
                Diagnostic::error(
                    format!(
                        "{description} cannot use `{}` here",
                        self.display(&function_type)
                    ),
                    function_span,
                )
                .with_label("incompatible function")
                .with_help(format!("the function should look like {shape}")),
            );
        } else if grouping {
            let key = signature.return_type.clone();
            if key.is_error() {
                return Type::Error;
            }
            self.require_key(&key, function_span, "the keys of `.group_by`");
            let key = self.types.key_of(&key);
            return Type::Map(Box::new(key), Box::new(Type::List(Box::new(item))));
        }
        result
    }

    // ----- Match and patterns ----------------------------------------------

    fn match_expression(&mut self, subject: &Expression, arms: &[MatchArm], used: bool) -> Type {
        let subject_type = self.outside_items(subject);
        let errors_before = self.diagnostics.len();
        let Parts {
            success,
            optional,
            error,
        } = parts(&subject_type);
        let mut covered = Cover::default();
        let mut result: Option<Type> = None;
        let mut reported_unreachable = false;
        let before = self.consumed.clone();
        let mut consumed_in_arms = HashMap::default();
        for arm in arms {
            self.next_branch(&before, &mut consumed_in_arms);
            let done = covered.success
                && (covered.none || !optional)
                && (covered.failure || error.is_none());
            if done && !reported_unreachable && !subject_type.is_error() {
                self.error(
                    Diagnostic::error("this arm can never run", arm.pattern.span)
                        .with_label("unreachable")
                        .with_help("the arms above already cover every case"),
                );
                reported_unreachable = true;
            }
            // Bindings see only the cases still possible: after a `none` arm,
            // `user` is a `User`.
            let remaining = rebuild(
                &success,
                optional && !covered.none,
                if covered.failure {
                    None
                } else {
                    error.as_ref()
                },
            );
            // Code generation narrows bindings the same way.
            self.match_covers
                .insert(arm.pattern.span, (covered.none, covered.failure));
            self.push_scope();
            let mut bindings = Vec::new();
            let cover = self.pattern(&arm.pattern, &remaining, &mut bindings);
            for (name, ty, binding_span) in bindings {
                self.bind(&name, ty, binding_span);
            }
            if let Some(guard) = &arm.guard {
                let guard_type = self.expression(guard, true);
                self.require_condition(&guard_type, guard.span);
                // The arm runs only when its guard is true.
                let mut facts = Vec::new();
                self.condition_facts(guard, true, &mut facts);
                for (name, ty) in facts {
                    self.narrow(&name, ty);
                }
            } else {
                covered.add(cover);
                self.whole_enums(&mut covered, &success, error.as_ref());
            }
            let body_type = self.expression(&arm.body, used);
            self.pop_scope();
            for (root, span) in std::mem::take(&mut self.consumed) {
                consumed_in_arms.entry(root).or_insert(span);
            }
            result = Some(match result {
                None => body_type,
                Some(previous) => self.join_branches(&previous, &body_type, arm.body.span, used),
            });
        }
        self.consumed = before;
        self.end_branches(consumed_in_arms);

        let mut missing = Vec::new();
        if optional && !covered.none {
            missing.push("`none`".to_string());
        }
        if error.is_some() && !covered.failure {
            missing.push("`Failure(_)`".to_string());
        }
        if !covered.success && !subject_type.is_error() && success != Type::Never {
            if success == Type::Bool {
                if !covered.bool_true {
                    missing.push("`true`".to_string());
                }
                if !covered.bool_false {
                    missing.push("`false`".to_string());
                }
            } else if let Type::Enum(id) = success {
                for (position, variant) in self.types.enums[id].variants.iter().enumerate() {
                    if position >= 128 || covered.variants & (1u128 << position) == 0 {
                        let template = self.types.template(*variant);
                        missing.push(format!("`{}`", self.types.classes[template].name));
                    }
                }
            } else if covered.lengths != 0 && matches!(success, Type::List(_)) {
                let length = covered.lengths.trailing_ones() as usize;
                missing.push(match length {
                    0 => "`[]`".to_string(),
                    1 => "lists of 1 item".to_string(),
                    _ if covered.lengths >> length == 0 => {
                        format!("lists of {length} items and more")
                    }
                    _ => format!("lists of {length} items"),
                });
            } else {
                missing.push(format!("other `{}` values", self.display(&success)));
            }
        }
        if !missing.is_empty() && crate::apart::is_taken(subject) {
            // `Point { x, y } = point`, for a value that may be another. An
            // error in the pattern itself says enough.
            if self.diagnostics.len() == errors_before {
                self.error(
                    Diagnostic::error(
                        "this pattern does not match every value",
                        arms[0].pattern.span,
                    )
                    .with_label(format!("missing {}", missing.join(", ")))
                    .with_help(
                        "take apart with `=` only what always has this form; use `match` to \
                         say what happens otherwise",
                    ),
                );
            }
        } else if !missing.is_empty() {
            self.error(
                Diagnostic::error("`match` does not cover every case", subject.span)
                    .with_label(format!("missing {}", missing.join(", ")))
                    .with_help("add arms for the missing cases, or end with `_ => ...`"),
            );
        }
        result.unwrap_or(Type::Unit)
    }

    /// Every variant of an enum covered: the whole enum is. The same for the
    /// enum a failure carries.
    fn whole_enums(&self, covered: &mut Cover, success: &Type, error: Option<&Type>) {
        let whole = |ty: &Type, variants: u128| {
            let Type::Enum(id) = ty else {
                return false;
            };
            let count = self.types.enums[*id].variants.len();
            count > 0 && count <= 128 && variants.count_ones() as usize == count
        };
        covered.success |= whole(success, covered.variants);
        covered.failure |= error.is_some_and(|error| whole(error, covered.failure_variants));
    }

    /// Checks a pattern against the type it matches, collecting its bindings,
    /// and returns which cases it covers unconditionally.
    fn pattern(
        &mut self,
        pattern: &Pattern,
        ty: &Type,
        bindings: &mut Vec<(String, Type, Span)>,
    ) -> Cover {
        let span = pattern.span;
        let Parts {
            success,
            optional,
            error,
        } = parts(ty);
        let unknown = ty.is_error();
        match &pattern.kind {
            PatternKind::Wildcard => Cover::everything(),
            PatternKind::Binding(name) => {
                bindings.push((name.clone(), ty.clone(), span));
                Cover::everything()
            }
            PatternKind::None => {
                if !optional && !unknown {
                    self.error(
                        Diagnostic::error("`none` can never match here", span).with_label(format!(
                            "the value is `{}`, never absent",
                            self.display(ty)
                        )),
                    );
                }
                Cover {
                    none: true,
                    ..Cover::default()
                }
            }
            PatternKind::Failure(inner) => {
                let error_type = match &error {
                    Some(error) => error.clone(),
                    None => {
                        if !unknown {
                            self.error(
                                Diagnostic::error("`Failure(...)` can never match here", span)
                                    .with_label(format!(
                                        "the value is `{}`, which cannot fail",
                                        self.display(ty)
                                    )),
                            );
                        }
                        Type::Error
                    }
                };
                let inner_cover = self.pattern(inner, &error_type, bindings);
                Cover {
                    failure: inner_cover.success,
                    failure_variants: inner_cover.variants,
                    ..Cover::default()
                }
            }
            PatternKind::AnyOf(patterns) => {
                let mut covered = Cover::default();
                let mut names = Vec::new();
                for item in patterns {
                    covered.add(self.pattern(item, ty, &mut names));
                }
                self.whole_enums(&mut covered, &success, error.as_ref());
                if let Some((name, _, name_span)) = names.first() {
                    let name = name.trim_end_matches('#').to_string();
                    self.error(
                        Diagnostic::error(
                            format!("`{name}` cannot be bound by one of several patterns"),
                            *name_span,
                        )
                        .with_label("the other patterns do not give it")
                        .with_help(
                            "patterns with `|` between them bind no names: write `_`, or an \
                             arm for each",
                        ),
                    );
                    // The arm's body is still checked, without a cascade of
                    // unknown names.
                    bindings.extend(
                        names
                            .into_iter()
                            .map(|(name, _, span)| (name, Type::Error, span)),
                    );
                }
                covered
            }
            PatternKind::Integer(_) | PatternKind::Range { .. } => {
                self.literal_pattern(&success, &Type::Int, span, unknown);
                Cover::default()
            }
            PatternKind::Float(_) => {
                self.literal_pattern(&success, &Type::Float, span, unknown);
                Cover::default()
            }
            PatternKind::String(_) => {
                self.literal_pattern(&success, &Type::String, span, unknown);
                Cover::default()
            }
            PatternKind::Bool(value) => {
                self.literal_pattern(&success, &Type::Bool, span, unknown);
                Cover {
                    bool_true: *value,
                    bool_false: !*value,
                    ..Cover::default()
                }
            }
            PatternKind::List {
                before,
                rest,
                after,
            } => {
                let element = match &success {
                    Type::List(element) => (**element).clone(),
                    Type::Error | Type::Never => Type::Error,
                    other => {
                        if !unknown {
                            let message = format!(
                                "this pattern is a list, but the value is `{}`",
                                self.display(other)
                            );
                            self.error(
                                Diagnostic::error(message, span).with_label("can never match"),
                            );
                        }
                        Type::Error
                    }
                };
                let whole = parts(&element);
                let mut always = true;
                for (position, item) in before.iter().chain(after).enumerate() {
                    if position == before.len() {
                        self.bind_rest(rest, &element, bindings);
                    }
                    let cover = self.pattern(item, &element, bindings);
                    always &= cover.success
                        && (cover.none || !whole.optional)
                        && (cover.failure || whole.error.is_none());
                }
                if after.is_empty() {
                    self.bind_rest(rest, &element, bindings);
                }
                let least = before.len() + after.len();
                let lengths = match rest {
                    _ if !always || least > LAST_LENGTH => 0,
                    Some(_) => u64::MAX << least,
                    None if least == LAST_LENGTH => 0,
                    None => 1 << least,
                };
                Cover {
                    lengths,
                    success: lengths == u64::MAX,
                    ..Cover::default()
                }
            }
            PatternKind::Destructure {
                class,
                fields,
                has_rest,
            } => self
                .destructure_pattern(class, fields, *has_rest, &success, unknown, span, bindings),
        }
    }

    /// Binds the name of `..rest` in a list pattern to the list it is.
    fn bind_rest(
        &mut self,
        rest: &Option<ListRest>,
        element: &Type,
        bindings: &mut Vec<(String, Type, Span)>,
    ) {
        if let Some(name) = rest.as_ref().and_then(|rest| rest.name.as_ref()) {
            let list = Type::List(Box::new(element.clone()));
            bindings.push((name.name.clone(), list, name.span));
        }
    }

    fn literal_pattern(&mut self, success: &Type, literal: &Type, span: Span, unknown: bool) {
        if unknown || matches!(success, Type::Error | Type::Never) || success == literal {
            return;
        }
        let message = format!(
            "this pattern is a `{}`, but the value is `{}`",
            self.display(literal),
            self.display(success)
        );
        self.error(Diagnostic::error(message, span).with_label("can never match"));
    }

    #[allow(clippy::too_many_arguments)]
    fn destructure_pattern(
        &mut self,
        class: &Identifier,
        fields: &[FieldPattern],
        has_rest: bool,
        success: &Type,
        unknown: bool,
        span: Span,
        bindings: &mut Vec<(String, Type, Span)>,
    ) -> Cover {
        let Some(Declaration::Class(id)) = self.declarations.get(&class.name).copied() else {
            // Bind the fields anyway, so the arm's body is still checked
            // without a cascade of unknown names.
            for field in fields {
                match &field.pattern {
                    None => bindings.push((field.name.name.clone(), Type::Error, field.name.span)),
                    Some(inner) => {
                        self.pattern(inner, &Type::Error, bindings);
                    }
                }
            }
            self.error(
                Diagnostic::error(format!("unknown class `{}`", class.name), class.span)
                    .with_label("unknown class")
                    .with_help("destructuring patterns name a class: `User { name, .. }`"),
            );
            return Cover::default();
        };
        // `Box { value }` on a `Box<Int>`: read the filled-in class.
        let id = match success {
            Type::Class(actual) if self.types.template(*actual) == id => *actual,
            // `Tree.Leaf { value }` on a `Tree<Int>`: its `Tree.Leaf<Int>`.
            Type::Enum(enumeration) => self.types.enums[*enumeration]
                .variants
                .iter()
                .copied()
                .find(|&variant| self.types.template(variant) == id)
                .unwrap_or(id),
            _ => id,
        };
        let class_type = Type::Class(id);
        let mut covers = false;
        match success {
            Type::Class(actual) if *actual == id => covers = true,
            Type::Class(actual) => {
                let message = format!(
                    "the value is a `{}`, so it can never be a `{}`",
                    self.types.classes[*actual].name, class.name
                );
                self.error(Diagnostic::error(message, class.span).with_label("can never match"));
            }
            Type::Error | Type::Never => {}
            _ if unknown => {}
            other => {
                if !self.types.fits(&class_type, other) {
                    let message = format!(
                        "a `{}` can never be a `{}`",
                        self.display(other),
                        class.name
                    );
                    self.error(
                        Diagnostic::error(message, class.span).with_label("can never match"),
                    );
                }
            }
        }
        let info = self.types.classes[id].clone();
        let mut all_irrefutable = true;
        for field in fields {
            let found = self.types.field_path(id, &field.name.name);
            if found.is_none()
                && self.types.exposed_via(id, &field.name.name).is_some()
                && self
                    .types
                    .members(&Type::Class(id))
                    .is_some_and(|members| members.field(&field.name.name).is_some())
            {
                self.error(
                    Diagnostic::error(
                        format!("a pattern cannot read `{}` here", field.name.name),
                        field.name.span,
                    )
                    .with_label("it comes through an exposed field whose type is a shape")
                    .with_help("match on the exposed field instead"),
                );
                if field.pattern.is_none() {
                    bindings.push((field.name.name.clone(), Type::Error, field.name.span));
                }
                continue;
            }
            self.check_private(id, &field.name.name, field.name.span);
            let Some((_, field_type)) = &found else {
                let candidates = info.fields.iter().map(|(name, _)| name.as_str());
                let mut diagnostic = Diagnostic::error(
                    format!("`{}` has no field `{}`", info.name, field.name.name),
                    field.name.span,
                )
                .with_label("unknown field");
                if let Some(suggestion) = closest(&field.name.name, candidates) {
                    diagnostic = diagnostic.with_help(format!("did you mean `{suggestion}`?"));
                }
                self.error(diagnostic);
                all_irrefutable = false;
                continue;
            };
            match &field.pattern {
                None => {
                    bindings.push((field.name.name.clone(), field_type.clone(), field.name.span))
                }
                Some(inner) => {
                    let cover = self.pattern(inner, field_type, bindings);
                    let parts = parts(field_type);
                    let full = cover.success
                        && (cover.none || !parts.optional)
                        && (cover.failure || parts.error.is_none());
                    all_irrefutable &= full;
                }
            }
        }
        if !has_rest {
            let missing: Vec<String> = info
                .fields
                .iter()
                // Generated code's own fields (`batch#` of a table's rows)
                // cannot be named in source.
                .filter(|(name, _)| {
                    !name.contains('#') && !fields.iter().any(|field| field.name.name == *name)
                })
                .map(|(name, _)| format!("`{name}`"))
                .collect();
            if !missing.is_empty() {
                self.error(
                    Diagnostic::error(
                        format!(
                            "the pattern does not mention {} of `{}`",
                            missing.join(", "),
                            info.name
                        ),
                        span,
                    )
                    .with_label("fields left out")
                    .with_help("list every field, or add `..` to ignore the rest"),
                );
            }
        }
        let variant = match success {
            Type::Enum(enumeration) => self.types.enums[*enumeration]
                .variants
                .iter()
                .position(|variant| *variant == id)
                .filter(|&position| position < 128 && all_irrefutable)
                .map_or(0, |position| 1u128 << position),
            _ => 0,
        };
        Cover {
            success: covers && all_irrefutable,
            variants: variant,
            ..Cover::default()
        }
    }

    // ----- Summary ---------------------------------------------------------

    /// `<T, U: Named>` as declared, for the summary.
    fn type_parameter_list(
        &self,
        declared: &[TypeParameterDeclaration],
        signature: &Signature,
    ) -> Option<String> {
        if declared.is_empty() {
            return None;
        }
        let mut used = Vec::new();
        self.types.parameters_in_signature(signature, &mut used);
        let parts: Vec<String> = declared
            .iter()
            .map(|declaration| {
                let bound = used
                    .iter()
                    .find(|parameter| parameter.name == declaration.name.name)
                    .and_then(|parameter| parameter.bound.as_ref());
                match bound {
                    Some(bound) => format!("{}: {}", declaration.name.name, self.display(bound)),
                    None => declaration.name.name.clone(),
                }
            })
            .collect();
        Some(format!("<{}>", parts.join(", ")))
    }

    fn summary(&self, program: &Program) -> String {
        let mut out = String::new();
        let mut class_index = 0;
        let mut function_index = 0;
        let mut type_index = 0;
        let bindings = |out: &mut String, list: &[(String, Type)], indent: &str| {
            // `expect`'s sides (see [`crate::expect`]) are not the program's.
            for (name, ty) in list.iter().filter(|(name, _)| !name.starts_with("expect#")) {
                writeln!(out, "{indent}{name}: {}", self.display(ty)).unwrap();
            }
        };
        for item in &program.items {
            match item {
                Item::TypeDeclaration(declaration) => {
                    let ty = match &self.type_resolutions[type_index] {
                        Resolution::Done(ty) => ty.clone(),
                        _ => Type::Error,
                    };
                    let shown = match &ty {
                        Type::Shape(shape) => self.types.display_shape(shape),
                        other => self.display(other),
                    };
                    let parameters: Vec<&str> = declaration
                        .type_parameters
                        .iter()
                        .map(|parameter| parameter.name.name.as_str())
                        .collect();
                    let parameters = if parameters.is_empty() {
                        String::new()
                    } else {
                        format!("<{}>", parameters.join(", "))
                    };
                    writeln!(out, "type {}{parameters} = {shown}", declaration.name.name).unwrap();
                    type_index += 1;
                }
                Item::Enum(enumeration) => {
                    let parameters: Vec<&str> = enumeration
                        .type_parameters
                        .iter()
                        .map(|parameter| parameter.name.name.as_str())
                        .collect();
                    if parameters.is_empty() {
                        writeln!(out, "enum {}", enumeration.name.name).unwrap();
                    } else {
                        writeln!(
                            out,
                            "enum {}<{}>",
                            enumeration.name.name,
                            parameters.join(", ")
                        )
                        .unwrap();
                    }
                }
                Item::Class(class)
                    if crate::modules::BUILT_IN_NAMES.contains(&class.name.name.as_str()) =>
                {
                    class_index += 1;
                }
                Item::Class(class) => {
                    let info = &self.types.classes[class_index];
                    let parameters: Vec<String> = info
                        .type_parameters
                        .iter()
                        .map(|parameter| match &parameter.bound {
                            Some(bound) => format!("{}: {}", parameter.name, self.display(bound)),
                            None => parameter.name.clone(),
                        })
                        .collect();
                    if parameters.is_empty() {
                        writeln!(out, "class {}", info.name).unwrap();
                    } else {
                        writeln!(out, "class {}<{}>", info.name, parameters.join(", ")).unwrap();
                    }
                    for (name, ty) in &info.fields {
                        writeln!(out, "  {name}: {}", self.display(ty)).unwrap();
                    }
                    for method in &class.methods {
                        if crate::defaults::is_helper(&method.name.name) {
                            continue;
                        }
                        let signature = info
                            .methods
                            .iter()
                            .chain(&info.static_methods)
                            .find(|signature| signature.name == method.name.name);
                        if let Some(signature) = signature {
                            writeln!(out, "  {}", self.types.display_signature(signature)).unwrap();
                            if let Some(list) = self
                                .function_bindings
                                .get(&(Some(class_index), method.name.name.clone()))
                            {
                                bindings(&mut out, list, "    ");
                            }
                        }
                    }
                    class_index += 1;
                }
                Item::Function(function) if crate::defaults::is_helper(&function.name.name) => {
                    function_index += 1;
                }
                Item::Function(function) => {
                    let signature = &self.functions[function_index];
                    let shown = self.types.display_signature(signature);
                    let shown = match self.type_parameter_list(&function.type_parameters, signature)
                    {
                        Some(list) => shown.replacen(
                            &format!("fun {}", signature.name),
                            &format!("fun {}{list}", signature.name),
                            1,
                        ),
                        None => shown,
                    };
                    writeln!(out, "{shown}").unwrap();
                    if let Some(list) = self
                        .function_bindings
                        .get(&(None, function.name.name.clone()))
                    {
                        bindings(&mut out, list, "  ");
                    }
                    function_index += 1;
                }
                Item::Statement(_)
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
        if !self.script_bindings.is_empty()
            || program
                .items
                .iter()
                .any(|item| matches!(item, Item::Statement(_)))
        {
            writeln!(out, "script").unwrap();
            bindings(&mut out, &self.script_bindings, "  ");
        }
        out
    }
}

/// A generic class or enum named in a type.
#[derive(Clone, Copy)]
enum Generic {
    Class(ClassId),
    Enum(EnumId),
}

enum Member {
    Field(Type),
    Method(Signature),
}

/// A generator, possibly absent or failed.
fn is_generator(ty: &Type) -> bool {
    match ty {
        Type::Generator(_) => true,
        Type::Optional(inner) | Type::Fallible(inner, _) => is_generator(inner),
        _ => false,
    }
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
        Statement::Function(function) => function.span,
    }
}

/// The candidate closest to `name`, if it is close enough to be a typo.
fn closest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = (name.chars().count() / 3).clamp(1, 3);
    candidates
        .into_iter()
        .filter(|candidate| *candidate != name)
        .map(|candidate| (edit_distance(name, candidate), candidate))
        .filter(|(distance, _)| *distance <= limit)
        .min()
        .map(|(_, candidate)| candidate)
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (i, left_char) in left.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, right_char) in right.iter().enumerate() {
            let substitution = previous + usize::from(left_char != *right_char);
            previous = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(previous + 1);
        }
    }
    row[right.len()]
}

/// Types that can be map keys and set items.
fn is_key(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int | Type::Float | Type::String | Type::Bool | Type::Never | Type::Error
    ) || matches!(ty, Type::Parameter(_))
}

/// Types `<`, `sorted` and `minimum` can order.
fn is_ordered(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int | Type::Float | Type::String | Type::Never | Type::Error
    )
}

/// Whether a value of type `ty` can hold a `resource`: it is one, or a list,
/// optional, failure, map, set or class field of `ty` holds one.
fn type_holds(types: &Types, ty: &Type, resource: &Type, seen: &mut Vec<ClassId>) -> bool {
    if ty == resource {
        return true;
    }
    match ty {
        Type::List(inner) | Type::Generator(inner) | Type::Set(inner) | Type::Optional(inner) => {
            type_holds(types, inner, resource, seen)
        }
        Type::Fallible(value, failure) => {
            type_holds(types, value, resource, seen) || type_holds(types, failure, resource, seen)
        }
        Type::Map(key, value) => {
            type_holds(types, key, resource, seen) || type_holds(types, value, resource, seen)
        }
        Type::Class(class) => {
            if seen.contains(class) {
                return false;
            }
            seen.push(*class);
            types.members(ty).is_some_and(|members| {
                members
                    .fields
                    .iter()
                    .any(|(_, field)| type_holds(types, field, resource, seen))
            })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_distance_counts_changes() {
        assert_eq!(edit_distance("name", "name"), 0);
        assert_eq!(edit_distance("nme", "name"), 1);
        assert_eq!(edit_distance("greting", "greeting"), 1);
        assert_eq!(closest("nmae", ["name", "age"]), None);
        assert_eq!(closest("nme", ["name", "age"]), Some("name"));
        assert_eq!(closest("zzz", ["name", "age"]), None);
    }
}
