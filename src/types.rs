//! Types as the type checker sees them, and the structural "fits" relation.
//!
//! Every type is a shape: a set of fields and methods. A value fits a type when
//! it has at least those members with compatible types. Classes are kept as
//! handles ([`Type::Class`]) so that recursive classes such as
//! `class Node { next: Node? }` can be described, but a class name used as a
//! type still means "anything with this class's shape".

use crate::stable::HashMap;
use crate::syntax::PrivateMember;
use std::cell::{Cell, RefCell};
use std::fmt::Write;
use std::sync::{Arc, OnceLock};

pub type ClassId = usize;
pub type EnumId = usize;

#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Int,
    Float,
    Bool,
    String,
    /// `Bytes`: an immutable sequence of bytes (0 to 255), for data that is
    /// not text: pictures, archives, hashes.
    Bytes,
    Unit,
    List(Box<Type>),
    /// A lazy sequence: ranges and `for` expressions. Nothing runs until it
    /// is consumed by a `for` statement, `fold`, or `.to_list()`.
    Generator(Box<Type>),
    /// `Map<K, V>`: an immutable map from keys to values, ordered by key.
    Map(Box<Type>, Box<Type>),
    /// `Set<T>`: an immutable set, ordered.
    Set(Box<Type>),
    /// `T?`
    Optional(Box<Type>),
    /// `T ! E`
    Fallible(Box<Type>, Box<Type>),
    /// An instance of a class.
    Class(ClassId),
    /// A value of one of an enum's variants. Its members are those every
    /// variant has, plus the enum's own methods.
    Enum(EnumId),
    /// A structural type: `{ name: String }`, `Named & Printable`.
    Shape(Arc<Shape>),
    /// A named function used as a value, as in `numbers.map(square)`. It has
    /// one method, `call`, with the function's signature.
    Function(Arc<Signature>),
    /// A type parameter, such as the `T` of `fun first<T>(items: List<T>)
    /// -> T?`. Each call fills it in.
    Parameter(Arc<TypeParameter>),
    /// The literal `none` before it meets an optional type.
    None,
    /// The type of an expression that never produces a value: `return`,
    /// `fail`, `panic(...)`. It fits every type.
    Never,
    /// Stands in for a type that could not be worked out because of an error
    /// already reported. It fits everything, so one mistake gives one error.
    Error,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Shape {
    /// The name of the `type` declaration that introduced it, for messages.
    pub name: Option<String>,
    pub fields: Vec<(String, Type)>,
    pub methods: Vec<Signature>,
}

/// A declared type parameter: `T`, or `T: Named` with a bound that every
/// type filling it in must fit.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeParameter {
    pub name: String,
    pub bound: Option<Type>,
}

/// A function or method signature. For methods, `self` is not listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub name: String,
    pub parameters: Vec<(String, Type)>,
    pub return_type: Type,
    /// Set when some parameters have default values, which a call may
    /// leave out.
    pub defaults: Option<Arc<Defaults>>,
}

/// Which declaration's default values a call that leaves arguments out
/// uses, and how many arguments it must give. The compiler writes a helper
/// function for each set of arguments left out (see [`crate::defaults`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Defaults {
    pub owner: DefaultsOwner,
    /// The parameters (or fields) before the first one with a default.
    pub required: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DefaultsOwner {
    /// A top-level function, by its full name.
    Function(String),
    /// A function written in a class body, called on a value.
    Method { class: String, method: String },
    /// A function written in a class body, called on the class
    /// (`Counter.zero()`).
    ClassFunction { class: String, method: String },
    /// A function written in an enum body: the item `Enum.method`.
    EnumFunction { enumeration: String, method: String },
    /// A class's constructor, for its fields' default values.
    Constructor(String),
    /// A function declared inside a body, by its name and where the name
    /// starts in the source.
    Local { name: String, at: usize },
    /// A library method built into the compiler, which fills in the values
    /// itself (`pad_start`'s `fill`): no helper is written.
    BuiltIn,
}

#[derive(Clone, Debug, Default)]
pub struct ClassInfo {
    pub name: String,
    pub fields: Vec<(String, Type)>,
    /// Set when some fields have default values, which a constructor may
    /// leave out. Only on the class as declared, not on its instances.
    pub defaults: Option<Arc<Defaults>>,
    /// Methods with `self`.
    pub methods: Vec<Signature>,
    /// Methods without `self`, called as `Class.method()`.
    pub static_methods: Vec<Signature>,
    /// Indices into `fields` of the fields declared with `expose`, in order.
    pub exposed: Vec<usize>,
    /// The enum this class is a variant of.
    pub enumeration: Option<EnumId>,
    /// The declared type parameters of a generic class: the `T` of
    /// `class Box<T>`. Inside the class, `Box` means `Box<T>`.
    pub type_parameters: Vec<Arc<TypeParameter>>,
    /// For a generic class filled in, such as `Box<Int>`: the class it comes
    /// from and its type arguments. Its fields and methods are the template's
    /// with the arguments put in.
    pub instance_of: Option<(ClassId, Vec<Type>)>,
    /// Its members, once asked for (see [`Types::members`]).
    pub(crate) members: OnceLock<Arc<Members>>,
}

#[derive(Clone, Debug, Default)]
pub struct EnumInfo {
    pub name: String,
    /// The variants' classes, in declaration order.
    pub variants: Vec<ClassId>,
    /// The methods written in the enum body, without `self`. Each is the
    /// function named `Enum.method`.
    pub methods: Vec<Signature>,
    /// Functions written in the enum body without `self`: `Enum.make()`.
    pub static_methods: Vec<Signature>,
    /// The declared type parameters of a generic enum: the `T` of
    /// `enum Tree<T>`. Its variants take the same parameters.
    pub type_parameters: Vec<Arc<TypeParameter>>,
    /// For a generic enum filled in, such as `Tree<Int>`: the enum it comes
    /// from and its type arguments.
    pub instance_of: Option<(EnumId, Vec<Type>)>,
    /// Its members, once asked for (see [`Types::members`]).
    pub(crate) members: OnceLock<Arc<Members>>,
}

/// `Self` in a shape (`type Equatable = { fun equals(other: Self) -> Bool
/// }`): the type of the value the shape describes. Kept in the shape as a
/// type parameter of this name, and replaced by the value's own type
/// wherever its members are read or a type is checked against the shape.
pub const SELF_TYPE: &str = "Self";

pub fn self_type() -> Type {
    Type::Parameter(Arc::new(TypeParameter {
        name: SELF_TYPE.to_string(),
        bound: None,
    }))
}

pub fn is_self_type(ty: &Type) -> bool {
    matches!(ty, Type::Parameter(parameter) if parameter.name == SELF_TYPE && parameter.bound.is_none())
}

/// `ty` with `Self` replaced by `with`. A shape nested inside keeps its own
/// `Self`.
pub fn replace_self(ty: &Type, with: &Type) -> Type {
    match ty {
        _ if is_self_type(ty) => with.clone(),
        Type::List(inner) => Type::List(Box::new(replace_self(inner, with))),
        Type::Generator(inner) => Type::Generator(Box::new(replace_self(inner, with))),
        Type::Set(inner) => Type::Set(Box::new(replace_self(inner, with))),
        Type::Optional(inner) => Type::Optional(Box::new(replace_self(inner, with))),
        Type::Map(key, value) => Type::Map(
            Box::new(replace_self(key, with)),
            Box::new(replace_self(value, with)),
        ),
        Type::Fallible(success, error) => Type::Fallible(
            Box::new(replace_self(success, with)),
            Box::new(replace_self(error, with)),
        ),
        Type::Function(signature) => {
            Type::Function(Arc::new(replace_self_signature(signature, with)))
        }
        _ => ty.clone(),
    }
}

fn replace_self_signature(signature: &Signature, with: &Type) -> Signature {
    Signature {
        defaults: signature.defaults.clone(),
        name: signature.name.clone(),
        parameters: signature
            .parameters
            .iter()
            .map(|(name, ty)| (name.clone(), replace_self(ty, with)))
            .collect(),
        return_type: replace_self(&signature.return_type, with),
    }
}

/// Whether a shape mentions `Self` in one of its own members.
pub fn mentions_self(shape: &Shape) -> bool {
    fn mentions(ty: &Type) -> bool {
        match ty {
            _ if is_self_type(ty) => true,
            Type::List(inner)
            | Type::Generator(inner)
            | Type::Set(inner)
            | Type::Optional(inner) => mentions(inner),
            Type::Map(key, value) | Type::Fallible(key, value) => mentions(key) || mentions(value),
            Type::Function(signature) => {
                signature.parameters.iter().any(|(_, ty)| mentions(ty))
                    || mentions(&signature.return_type)
            }
            _ => false,
        }
    }
    shape.fields.iter().any(|(_, ty)| mentions(ty))
        || shape.methods.iter().any(|method| {
            method.parameters.iter().any(|(_, ty)| mentions(ty)) || mentions(&method.return_type)
        })
}

/// The members a type offers: what a shape can ask of it.
#[derive(Clone, Debug, Default)]
pub struct Members {
    pub fields: Vec<(String, Type)>,
    pub methods: Vec<Signature>,
}

impl Members {
    pub fn field(&self, name: &str) -> Option<&Type> {
        self.fields
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, ty)| ty)
    }

    pub fn method(&self, name: &str) -> Option<&Signature> {
        self.methods.iter().find(|method| method.name == name)
    }

    pub fn has(&self, name: &str) -> bool {
        self.field(name).is_some() || self.method(name).is_some()
    }
}

/// Builds a method signature with parameters.
fn taking(name: &str, parameters: &[(&str, Type)], return_type: Type) -> Signature {
    Signature {
        defaults: None,
        name: name.to_string(),
        parameters: parameters
            .iter()
            .map(|(name, ty)| (name.to_string(), ty.clone()))
            .collect(),
        return_type,
    }
}

/// The static functions of `Bytes`: `Bytes.from_hex(text)`, ...
pub fn bytes_static(name: &str) -> Option<Signature> {
    let bytes = Type::optional(Type::Bytes);
    Some(match name {
        "from_hex" | "from_base64" | "from_base32" => {
            taking(name, &[("text", Type::String)], bytes)
        }
        "from_list" => taking(name, &[("items", Type::List(Box::new(Type::Int)))], bytes),
        "from_int" | "from_int_little" => {
            taking(name, &[("value", Type::Int), ("size", Type::Int)], bytes)
        }
        "join" => taking(
            name,
            &[("pieces", Type::List(Box::new(Type::Bytes)))],
            Type::Bytes,
        ),
        _ => return None,
    })
}

/// The static functions of `Float`: `Float.pi()`, `Float.tau()` and
/// `Float.arc_tangent2(y, x)`.
pub fn float_static(name: &str) -> Option<Signature> {
    Some(match name {
        "pi" | "tau" => taking(name, &[], Type::Float),
        "arc_tangent2" => taking(name, &[("y", Type::Float), ("x", Type::Float)], Type::Float),
        _ => return None,
    })
}

/// `pad_start` and `pad_end`: `(width: Int, fill: String = " ")`.
fn padding(name: &str) -> Signature {
    Signature {
        defaults: Some(Arc::new(Defaults {
            owner: DefaultsOwner::BuiltIn,
            required: 1,
        })),
        ..taking(
            name,
            &[("width", Type::Int), ("fill", Type::String)],
            Type::String,
        )
    }
}

/// Builds a method signature without parameters.
fn method(name: &str, return_type: Type) -> Signature {
    Signature {
        defaults: None,
        name: name.to_string(),
        parameters: Vec::new(),
        return_type,
    }
}

impl Type {
    pub fn optional(inner: Type) -> Type {
        match inner {
            Type::Error | Type::Never | Type::Unit | Type::None => inner,
            // `T??` does not exist: an absent absent value is just absent.
            Type::Optional(_) => inner,
            _ => Type::Optional(Box::new(inner)),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Type::Error)
    }

    /// The shape `{ fun to_string(self) -> String }`.
    pub fn printable() -> Type {
        Type::Shape(Arc::new(Shape {
            name: Some("Printable".to_string()),
            fields: Vec::new(),
            methods: vec![method("to_string", Type::String)],
        }))
    }

    /// `{ fun to_bytes() -> Bytes }`: what a file or a request body takes,
    /// `String` and `Bytes` alike.
    pub fn body() -> Type {
        Type::Shape(Arc::new(Shape {
            name: Some("Body".to_string()),
            fields: Vec::new(),
            methods: vec![method("to_bytes", Type::Bytes)],
        }))
    }
}

thread_local! {
    /// Pairs of classes assumed to fit while checking them, so that recursive
    /// classes are compared without looping forever. A pair found to fit
    /// stays until the outermost comparison ends, since what it rests on is
    /// still being checked. For each thread its own: several compare the
    /// classes of one program at a time (see `graph.rs`).
    static ASSUMPTIONS: RefCell<Vec<(ClassId, ClassId)>> = const { RefCell::new(Vec::new()) };
    /// Pairs of classes found not to fit during the outermost comparison:
    /// assuming more never makes a pair fit, so they are known for its whole
    /// length. Two classes of the same shape compared member by member reach
    /// the same pairs over and over (a migration's `User` and the
    /// program's), which without this took exponential time.
    static MISFITS: RefCell<Vec<(ClassId, ClassId)>> = const { RefCell::new(Vec::new()) };
    /// Whether a comparison went by all the members of a class, or by a
    /// missing `equals`: giving a class another method may change its answer
    /// (see [`took_shape`]).
    static TOOK_SHAPE: Cell<bool> = const { Cell::new(false) };
}

/// Whether an answer given since the last call would be another one if some
/// class or enum had one more method, and starts over.
pub fn took_shape() -> bool {
    TOOK_SHAPE.replace(false)
}

/// The class table and the operations that need it.
#[derive(Clone, Default)]
pub struct Types {
    pub classes: Vec<ClassInfo>,
    pub enums: Vec<EnumInfo>,
    /// Whether every class's own fields and methods are known, so that a
    /// generic class filled in from now on can copy them at once.
    templates_ready: bool,
    /// The same for enums, whose methods are known after the classes.
    enums_ready: bool,
    /// The members of classes declared `private`, by the class's name (that
    /// of its declaration, for a generic class filled in) and theirs.
    pub private_members: HashMap<(String, String), PrivateMember>,
    /// The members of `Int`, `Float`, `Bool`, `Bytes` and `String`, in this
    /// order.
    plain_members: [OnceLock<Arc<Members>>; 5],
}

impl Types {
    /// Where `name`, a member of `class` or of a field it exposes, is
    /// declared `private`, with the name of the class declaring it.
    pub fn private_member(&self, class: ClassId, name: &str) -> Option<(&str, PrivateMember)> {
        if self.private_members.is_empty() {
            return None;
        }
        if let Some(index) = self.exposed_via(class, name) {
            return match self.classes[class].fields[index].1 {
                Type::Class(next) => self.private_member(next, name),
                _ => None,
            };
        }
        let owner = &self.classes[self.template(class)].name;
        self.private_members
            .get(&(owner.clone(), name.to_string()))
            .map(|&member| (owner.as_str(), member))
    }

    /// Whether a value of `ty` keeps its member `name` to its own file, so
    /// that it does not count for shapes.
    fn keeps(&self, ty: &Type, name: &str) -> bool {
        matches!(ty, Type::Class(class) if self.private_member(*class, name).is_some())
    }

    /// Whether a value of this type can be shown inside a list, map, set or
    /// pair that is printed: it has `to_string`, or it is an optional of
    /// such a type (an absent item shows as `none`).
    pub fn displayable(&self, ty: &Type) -> bool {
        let inner = match ty {
            Type::Optional(inner) => inner,
            other => other,
        };
        self.fits(inner, &Type::printable())
    }

    /// Whether a class is the built-in `Pair<A, B>` filled in.
    pub fn is_pair(&self, class: ClassId) -> bool {
        let class = match self.classes[class].instance_of {
            Some((template, _)) => template,
            None => class,
        };
        self.classes[class].name == "Pair"
    }

    /// `Int ! NegativeExponent`, what `Int.power(exponent)` gives unless the
    /// exponent is a literal.
    pub fn int_power_type(&self) -> Type {
        match self
            .classes
            .iter()
            .position(|class| class.name == "NegativeExponent")
        {
            Some(id) => Type::Fallible(Box::new(Type::Int), Box::new(Type::Class(id))),
            None => Type::Int,
        }
    }

    /// `Int ! FloatError`, what `Float.to_int()` gives.
    pub fn float_to_int_type(&self) -> Type {
        match self
            .classes
            .iter()
            .position(|class| class.name == "FloatError")
        {
            Some(id) => Type::Fallible(Box::new(Type::Int), Box::new(Type::Class(id))),
            None => Type::Int,
        }
    }

    /// `String ! TextError`, what `Bytes.to_text()` gives.
    pub fn to_text_type(&self) -> Type {
        match self
            .classes
            .iter()
            .position(|class| class.name == "TextError")
        {
            Some(id) => Type::Fallible(Box::new(Type::String), Box::new(Type::Class(id))),
            None => Type::String,
        }
    }

    /// The fields and methods of a type, including built-in methods. `None`
    /// for types that have no members, such as optionals. Those of classes
    /// and enums are worked out once, when the declarations are all known.
    pub fn members(&self, ty: &Type) -> Option<Arc<Members>> {
        let kept = match ty {
            _ if !self.enums_ready => None,
            Type::Class(id) => Some(&self.classes[*id].members),
            // The common members of its variants are found by comparing
            // classes, which a comparison under way may have assumed to fit.
            Type::Enum(id) if ASSUMPTIONS.with_borrow(Vec::is_empty) => {
                Some(&self.enums[*id].members)
            }
            Type::Int => Some(&self.plain_members[0]),
            Type::Float => Some(&self.plain_members[1]),
            Type::Bool => Some(&self.plain_members[2]),
            Type::Bytes => Some(&self.plain_members[3]),
            Type::String => Some(&self.plain_members[4]),
            _ => None,
        };
        let Some(kept) = kept else {
            return self.list_members(ty).map(Arc::new);
        };
        if let Some(members) = kept.get() {
            return Some(members.clone());
        }
        let took_before = TOOK_SHAPE.replace(false);
        let members = self.list_members(ty).map(Arc::new);
        let took = TOOK_SHAPE.get();
        TOOK_SHAPE.set(took || took_before);
        // Not kept when they rest on the shapes of other classes: every use
        // has to say so.
        if took {
            return members;
        }
        members.map(|members| kept.get_or_init(|| members).clone())
    }

    /// Forgets the members worked out so far, as some class has more.
    pub fn forget_members(&mut self) {
        for class in &mut self.classes {
            class.members = OnceLock::new();
        }
        for info in &mut self.enums {
            info.members = OnceLock::new();
        }
        self.plain_members = Default::default();
    }

    fn list_members(&self, ty: &Type) -> Option<Members> {
        let methods = match ty {
            Type::Int => vec![
                method("to_string", Type::String),
                method("to_float", Type::Float),
                method("absolute", Type::Int),
                // A negative exponent has no `Int`: a `NegativeExponent`.
                taking("power", &[("exponent", Type::Int)], self.int_power_type()),
                taking("minimum", &[("other", Type::Int)], Type::Int),
                taking("maximum", &[("other", Type::Int)], Type::Int),
                method("to_short", Type::String),
                taking("to_short_with", &[("digits", Type::Int)], Type::String),
                taking("to_string_in", &[("base", Type::Int)], Type::String),
                // What `&`, `|`, `^`, `<<` and `>>` call.
                taking("bit_and", &[("other", Type::Int)], Type::Int),
                taking("bit_or", &[("other", Type::Int)], Type::Int),
                taking("bit_xor", &[("other", Type::Int)], Type::Int),
                taking("shift_left", &[("count", Type::Int)], Type::Int),
                taking("shift_right", &[("count", Type::Int)], Type::Int),
            ],
            Type::Float => vec![
                method("to_string", Type::String),
                // Infinity and NaN have no Int: a `FloatError`.
                method("to_int", self.float_to_int_type()),
                method("absolute", Type::Float),
                method("square_root", Type::Float),
                method("floor", Type::Float),
                method("ceiling", Type::Float),
                method("round", Type::Float),
                // Angles in radians.
                method("sine", Type::Float),
                method("cosine", Type::Float),
                method("tangent", Type::Float),
                method("arc_sine", Type::Float),
                method("arc_cosine", Type::Float),
                method("arc_tangent", Type::Float),
                method("exponential", Type::Float),
                method("log", Type::Float),
                method("log10", Type::Float),
                taking("power", &[("exponent", Type::Float)], Type::Float),
                taking("to_string_with", &[("decimals", Type::Int)], Type::String),
                method("to_short", Type::String),
                taking("to_short_with", &[("digits", Type::Int)], Type::String),
                taking("minimum", &[("other", Type::Float)], Type::Float),
                taking("maximum", &[("other", Type::Float)], Type::Float),
            ],
            Type::Bool => vec![method("to_string", Type::String)],
            // No `to_string`: bytes are shown on purpose, with `to_hex()`
            // or `to_text()`, never by interpolation.
            Type::Bytes => vec![
                method("length", Type::Int),
                method("is_empty", Type::Bool),
                taking("get", &[("index", Type::Int)], Type::optional(Type::Int)),
                taking(
                    "slice",
                    &[("start", Type::Int), ("end", Type::Int)],
                    Type::Bytes,
                ),
                taking("contains", &[("part", Type::Bytes)], Type::Bool),
                taking("starts_with", &[("prefix", Type::Bytes)], Type::Bool),
                taking("ends_with", &[("suffix", Type::Bytes)], Type::Bool),
                taking(
                    "index_of",
                    &[("part", Type::Bytes)],
                    Type::optional(Type::Int),
                ),
                method("to_list", Type::List(Box::new(Type::Int))),
                method("to_int", Type::Int),
                method("to_int_little", Type::Int),
                method("to_text", self.to_text_type()),
                method("to_hex", Type::String),
                method("to_base64", Type::String),
                method("to_base64url", Type::String),
                method("to_base32", Type::String),
                method("to_bytes", Type::Bytes),
            ],
            Type::String => {
                let strings = Type::List(Box::new(Type::String));
                vec![
                    method("to_string", Type::String),
                    method("to_bytes", Type::Bytes),
                    method("length", Type::Int),
                    method("is_empty", Type::Bool),
                    // `to_int()` reads decimal digits, `to_int(16)` another base.
                    Signature {
                        defaults: Some(Arc::new(Defaults {
                            owner: DefaultsOwner::BuiltIn,
                            required: 0,
                        })),
                        ..taking("to_int", &[("base", Type::Int)], Type::optional(Type::Int))
                    },
                    method("to_float", Type::optional(Type::Float)),
                    taking("contains", &[("part", Type::String)], Type::Bool),
                    taking("icontains", &[("part", Type::String)], Type::Bool),
                    taking("istarts_with", &[("prefix", Type::String)], Type::Bool),
                    taking("iends_with", &[("suffix", Type::String)], Type::Bool),
                    taking("starts_with", &[("prefix", Type::String)], Type::Bool),
                    taking("ends_with", &[("suffix", Type::String)], Type::Bool),
                    taking(
                        "index_of",
                        &[("part", Type::String)],
                        Type::optional(Type::Int),
                    ),
                    taking("split", &[("separator", Type::String)], strings.clone()),
                    method("lines", strings.clone()),
                    method("words", strings.clone()),
                    method("characters", strings),
                    method("trim", Type::String),
                    method("trim_start", Type::String),
                    method("trim_end", Type::String),
                    method("uppercase", Type::String),
                    method("lowercase", Type::String),
                    taking(
                        "replace",
                        &[("old", Type::String), ("new", Type::String)],
                        Type::String,
                    ),
                    taking("repeat", &[("times", Type::Int)], Type::String),
                    padding("pad_start"),
                    padding("pad_end"),
                    taking(
                        "slice",
                        &[("start", Type::Int), ("end", Type::Int)],
                        Type::String,
                    ),
                ]
            }
            Type::Generator(element) => vec![method("to_list", Type::List(element.clone()))],
            Type::Map(key, value) => {
                let key = (**key).clone();
                let value = (**value).clone();
                let map = ty.clone();
                let mut methods = vec![
                    method("length", Type::Int),
                    method("is_empty", Type::Bool),
                    taking(
                        "get",
                        &[("key", key.clone())],
                        Type::optional(value.clone()),
                    ),
                    taking("contains_key", &[("key", key.clone())], Type::Bool),
                    taking(
                        "with",
                        &[("key", key.clone()), ("value", value.clone())],
                        map.clone(),
                    ),
                    taking("without", &[("key", key.clone())], map.clone()),
                    taking("with_all", &[("other", map.clone())], map),
                    method("keys", Type::List(Box::new(key.clone()))),
                    method("values", Type::List(Box::new(value.clone()))),
                ];
                if self.displayable(&key) && self.displayable(&value) {
                    methods.push(method("to_string", Type::String));
                }
                methods
            }
            Type::Set(element) => {
                let item = (**element).clone();
                let set = ty.clone();
                let printable = self.displayable(&item);
                let mut methods = vec![
                    method("length", Type::Int),
                    method("is_empty", Type::Bool),
                    taking("contains", &[("item", item.clone())], Type::Bool),
                    taking("with", &[("item", item.clone())], set.clone()),
                    taking("without", &[("item", item.clone())], set.clone()),
                    taking("union", &[("other", set.clone())], set.clone()),
                    taking("intersection", &[("other", set.clone())], set.clone()),
                    taking("difference", &[("other", set.clone())], set),
                    method("to_list", Type::List(Box::new(item))),
                ];
                if printable {
                    methods.push(method("to_string", Type::String));
                }
                methods
            }
            Type::List(element) => {
                let item = (**element).clone();
                let list = Type::List(element.clone());
                let printable = self.displayable(&item);
                let mut methods = vec![
                    method("length", Type::Int),
                    method("is_empty", Type::Bool),
                    taking("get", &[("index", Type::Int)], Type::optional(item.clone())),
                    method("first", Type::optional(item.clone())),
                    method("last", Type::optional(item.clone())),
                    taking("append", &[("item", item)], list.clone()),
                    taking("append_all", &[("items", list.clone())], list.clone()),
                    method("reversed", list.clone()),
                    taking(
                        "slice",
                        &[("start", Type::Int), ("end", Type::Int)],
                        list.clone(),
                    ),
                    taking("take", &[("count", Type::Int)], list.clone()),
                    taking("skip", &[("count", Type::Int)], list),
                ];
                if printable {
                    methods.push(method("to_string", Type::String));
                }
                methods
            }
            Type::Class(id) => {
                let class = &self.classes[*id];
                let mut members = Members {
                    fields: class.fields.clone(),
                    methods: class.methods.clone(),
                };
                // A pair prints as `first -> second` when both parts can.
                if self.is_pair(*id)
                    && class
                        .fields
                        .iter()
                        .all(|(_, field)| self.displayable(field))
                {
                    members.methods.push(method("to_string", Type::String));
                }
                // Members of exposed fields, in the order the fields are
                // declared. The class's own members win; a member offered
                // by two exposed fields is an error reported where the
                // class is declared, and the first one is kept here.
                for &index in &class.exposed {
                    let Some(inner) = self.members(&class.fields[index].1) else {
                        continue;
                    };
                    for (name, ty) in &inner.fields {
                        if !members.has(name) {
                            members.fields.push((name.clone(), ty.clone()));
                        }
                    }
                    for method in &inner.methods {
                        if !members.has(&method.name) {
                            members.methods.push(method.clone());
                        }
                    }
                }
                // A variant has its enum's methods.
                if let Some(enumeration) = class.enumeration {
                    for method in &self.enums[enumeration].methods {
                        if !members.has(&method.name) {
                            members.methods.push(method.clone());
                        }
                    }
                }
                return Some(members);
            }
            Type::Enum(id) => {
                let info = &self.enums[*id];
                let mut common: Option<Type> = None;
                for &variant in &info.variants {
                    let own = self.own_members(variant);
                    common = Some(match common {
                        None => own,
                        Some(previous) => self.shared_shape(&previous, &own),
                    });
                }
                let mut members = match common {
                    Some(Type::Shape(shape)) => Members {
                        fields: shape.fields.clone(),
                        methods: shape.methods.clone(),
                    },
                    _ => Members::default(),
                };
                for method in &info.methods {
                    if !members.has(&method.name) {
                        members.methods.push(method.clone());
                    }
                }
                return Some(members);
            }
            // A shape's `Self` is the value's type: the shape itself here,
            // or the type parameter it bounds.
            Type::Shape(shape) => {
                return Some(shape_members(shape, ty));
            }
            Type::Parameter(parameter) => {
                return parameter.bound.as_ref().and_then(|bound| match bound {
                    Type::Shape(shape) => Some(shape_members(shape, ty)),
                    _ => self.members(bound).map(Arc::unwrap_or_clone),
                });
            }
            Type::Function(signature) => {
                let mut call = (**signature).clone();
                call.name = "call".to_string();
                vec![call]
            }
            _ => return None,
        };
        Some(Members {
            fields: Vec::new(),
            methods,
        })
    }

    /// What `expected` asks of a value of type `actual`: its members, with a
    /// shape's `Self` read as `actual`.
    fn requirements_of(&self, actual: &Type, expected: &Type) -> Option<Arc<Members>> {
        match expected {
            Type::Shape(shape) => Some(Arc::new(shape_members(shape, actual))),
            _ => self.requirements(expected),
        }
    }

    /// Whether `actual` meets a shape's `fun equals(other: Self) -> Bool`
    /// without a method of its own: basic types compare with `==`.
    fn equals_built_in(&self, actual: &Type, required: &Signature) -> bool {
        required.name == "equals"
            && required.parameters.len() == 1
            && required.parameters[0].1 == *actual
            && required.return_type == Type::Bool
            && matches!(
                actual,
                Type::Int | Type::Float | Type::Bool | Type::String | Type::Bytes
            )
    }

    /// The members of a variant without its enum's methods, as a shape: what
    /// the variants have in common is worked out from these.
    fn own_members(&self, class: ClassId) -> Type {
        let mut members =
            Arc::unwrap_or_clone(self.members(&Type::Class(class)).unwrap_or_default());
        if let Some(enumeration) = self.classes[class].enumeration {
            let shared = &self.enums[enumeration].methods;
            members
                .methods
                .retain(|method| !shared.iter().any(|other| other.name == method.name));
        }
        Type::Shape(Arc::new(Shape {
            name: None,
            fields: members.fields,
            methods: members.methods,
        }))
    }

    /// An enum's members as a shape named after it, for values whose
    /// variant is known only at run time.
    /// The enum's own methods are left out: they are functions, called
    /// directly rather than through the value's table.
    pub fn enum_shape(&self, ty: &Type) -> Arc<Shape> {
        let mut members = Arc::unwrap_or_clone(self.members(ty).unwrap_or_default());
        if let Some(id) = self.enum_of(ty) {
            let shared = &self.enums[id].methods;
            members
                .methods
                .retain(|method| !shared.iter().any(|other| other.name == method.name));
        }
        Arc::new(Shape {
            name: Some(self.display(ty)),
            fields: members.fields,
            methods: members.methods,
        })
    }

    /// The enum of a class or enum type, if it is one.
    pub fn enum_of(&self, ty: &Type) -> Option<EnumId> {
        match ty {
            Type::Enum(id) => Some(*id),
            Type::Class(class) => self.classes.get(*class)?.enumeration,
            _ => None,
        }
    }

    /// The type of the keys of a map, or of the items of a set, made with one
    /// of type `ty`. One variant (`Map(Level.Low -> 1)`) makes a map of its
    /// enum's values: another is as good a key to look up or to add.
    pub fn key_of(&mut self, ty: &Type) -> Type {
        match ty {
            Type::Class(class) if self.is_pair(*class) => {
                let Some((template, arguments)) = self.classes[*class].instance_of.clone() else {
                    return ty.clone();
                };
                let arguments = arguments.iter().map(|part| self.key_of(part)).collect();
                Type::Class(self.instantiate(template, arguments))
            }
            Type::Class(_) => self.enum_of(ty).map_or_else(|| ty.clone(), Type::Enum),
            Type::List(item) => Type::List(Box::new(self.key_of(item))),
            Type::Optional(inner) => Type::optional(self.key_of(inner)),
            _ => ty.clone(),
        }
    }

    /// When `name` is not a member of the class itself but reaches it
    /// through an exposed field, the index of that field in `fields`.
    pub fn exposed_via(&self, class: ClassId, name: &str) -> Option<usize> {
        let info = &self.classes[class];
        if info.fields.iter().any(|(field, _)| field == name)
            || info.methods.iter().any(|method| method.name == name)
        {
            return None;
        }
        info.exposed.iter().copied().find(|&index| {
            self.members(&info.fields[index].1)
                .is_some_and(|members| members.has(name))
        })
    }

    /// How to reach field `name` of a class, through exposed fields whose
    /// types are classes: the field indices on the way, ending with the
    /// field itself, and its type. Used by `with` and by patterns.
    pub fn field_path(&self, class: ClassId, name: &str) -> Option<(Vec<usize>, Type)> {
        let info = &self.classes[class];
        if let Some(index) = info.fields.iter().position(|(field, _)| field == name) {
            return Some((vec![index], info.fields[index].1.clone()));
        }
        let index = self.exposed_via(class, name)?;
        let Type::Class(next) = info.fields[index].1 else {
            return None;
        };
        let (mut path, ty) = self.field_path(next, name)?;
        path.insert(0, index);
        Some((path, ty))
    }

    /// The members a type requires of the values that fit it.
    fn requirements(&self, ty: &Type) -> Option<Arc<Members>> {
        if matches!(ty, Type::Class(_) | Type::Enum(_)) {
            TOOK_SHAPE.set(true);
        }
        match ty {
            Type::Class(_) | Type::Shape(_) | Type::Function(_) | Type::Enum(_) => self.members(ty),
            _ => None,
        }
    }

    /// True when a value of type `actual` can be used where `expected` is wanted.
    pub fn fits(&self, actual: &Type, expected: &Type) -> bool {
        match (actual, expected) {
            (Type::Error, _) | (_, Type::Error) | (Type::Never, _) => true,
            // A shape fits itself: also what stops `Self` from going round
            // (`equals(other: Self)` read as the shape asks for the shape).
            (Type::Shape(actual_shape), Type::Shape(expected_shape))
                if Arc::ptr_eq(actual_shape, expected_shape) || actual_shape == expected_shape =>
            {
                true
            }
            (_, Type::Optional(expected_inner)) => match actual {
                Type::None => true,
                Type::Optional(actual_inner) => self.fits(actual_inner, expected_inner),
                _ => self.fits(actual, expected_inner),
            },
            (_, Type::Fallible(expected_success, expected_error)) => match actual {
                Type::Fallible(actual_success, actual_error) => {
                    self.fits(actual_success, expected_success)
                        && self.fits(actual_error, expected_error)
                }
                _ => self.fits(actual, expected_success),
            },
            (Type::Int, Type::Int)
            | (Type::Float, Type::Float)
            | (Type::Bool, Type::Bool)
            | (Type::String, Type::String)
            | (Type::Bytes, Type::Bytes)
            | (Type::Unit, Type::Unit)
            | (Type::None, Type::None) => true,
            (Type::List(actual), Type::List(expected))
            | (Type::Generator(actual), Type::Generator(expected))
            | (Type::Set(actual), Type::Set(expected)) => self.fits(actual, expected),
            (Type::Map(actual_key, actual_value), Type::Map(expected_key, expected_value)) => {
                self.fits(actual_key, expected_key) && self.fits(actual_value, expected_value)
            }
            // Enums are closed: only their variants and themselves fit.
            (Type::Class(class), Type::Enum(id)) => self.classes[*class]
                .enumeration
                .is_some_and(|enumeration| self.enum_fits(enumeration, *id)),
            (Type::Enum(actual), Type::Enum(expected)) => self.enum_fits(*actual, *expected),
            // Inside a generic function, a type parameter stands for one
            // unknown type: only itself fits it.
            (Type::Parameter(actual), Type::Parameter(expected)) => actual == expected,
            (_, Type::Parameter(_)) => false,
            // A bounded parameter can be used as its bound.
            (Type::Parameter(parameter), _) => parameter
                .bound
                .as_ref()
                .is_some_and(|bound| self.fits(bound, expected)),
            (_, Type::Enum(_)) => false,
            (Type::Class(actual_id), Type::Class(expected_id)) => {
                if actual_id == expected_id {
                    return true;
                }
                // A variant is only itself, whatever fields another has.
                if let Some(expected) = self.classes[*expected_id].enumeration
                    && self.classes[*actual_id].enumeration.is_none_or(|actual| {
                        self.enum_template(actual) != self.enum_template(expected)
                            || self.variant_name(*actual_id) != self.variant_name(*expected_id)
                    })
                {
                    return false;
                }
                let pair = (*actual_id, *expected_id);
                if ASSUMPTIONS.with_borrow(|pairs| pairs.contains(&pair)) {
                    return true;
                }
                if MISFITS.with_borrow(|pairs| pairs.contains(&pair)) {
                    return false;
                }
                let start = ASSUMPTIONS.with_borrow(Vec::len);
                ASSUMPTIONS.with_borrow_mut(|pairs| pairs.push(pair));
                let result = self.has_members(actual, expected);
                if result {
                    // Kept: it fits as long as the pairs it was assumed
                    // within do, which the comparisons above are checking.
                    if start == 0 {
                        ASSUMPTIONS.with_borrow_mut(|pairs| pairs.clear());
                        MISFITS.with_borrow_mut(|pairs| pairs.clear());
                    }
                } else {
                    // The pairs found to fit inside it may have rested on it.
                    ASSUMPTIONS.with_borrow_mut(|pairs| pairs.truncate(start));
                    if start == 0 {
                        MISFITS.with_borrow_mut(|pairs| pairs.clear());
                    } else {
                        MISFITS.with_borrow_mut(|pairs| pairs.push(pair));
                    }
                }
                result
            }
            // An enum may hold another of its variants.
            (Type::Enum(_), Type::Class(class)) if self.classes[*class].enumeration.is_some() => {
                false
            }
            (_, Type::Class(_) | Type::Shape(_) | Type::Function(_)) => {
                self.has_members(actual, expected)
            }
            _ => false,
        }
    }

    /// Whether `actual` has the shape `expected`: what [`Self::missing_member`]
    /// finds nothing for, without writing out why not, as `fits` asks this
    /// very often.
    fn has_members(&self, actual: &Type, expected: &Type) -> bool {
        if let Type::Enum(_) = expected {
            return false;
        }
        let Some(required) = self.requirements_of(actual, expected) else {
            return true;
        };
        let Some(offered) = self.members(actual) else {
            // Basic types meet `equals(other: Self)` and nothing else.
            return required.fields.is_empty()
                && required
                    .methods
                    .iter()
                    .all(|method| self.equals_built_in(actual, method));
        };
        let fits = required.fields.iter().all(|(name, required_type)| {
            offered
                .field(name)
                .is_some_and(|offered_type| self.fits(offered_type, required_type))
                && !self.keeps(actual, name)
        }) && required.methods.iter().all(|required_method| {
            self.equals_built_in(actual, required_method)
                || offered
                    .method(&required_method.name)
                    .is_some_and(|offered_method| {
                        self.signature_fits(offered_method, required_method)
                    })
                    && !self.keeps(actual, &required_method.name)
                || crate::defaults::is_method_helper(&required_method.name)
        });
        if !fits && required.method("equals").is_some() {
            TOOK_SHAPE.set(true);
        }
        fits
    }

    /// Explains why `actual` does not have the shape `expected`, naming the
    /// first member that is missing or different. `None` when it fits.
    pub fn missing_member(&self, actual: &Type, expected: &Type) -> Option<String> {
        if let Type::Enum(id) = expected {
            return Some(format!(
                "only the variants of `{}` fit it",
                self.enums[*id].name
            ));
        }
        let required = self.requirements_of(actual, expected)?;
        let Some(offered) = self.members(actual) else {
            if required.fields.is_empty()
                && required
                    .methods
                    .iter()
                    .all(|method| self.equals_built_in(actual, method))
            {
                return None;
            }
            return Some(format!(
                "`{}` has no fields or methods of its own",
                self.display(actual)
            ));
        };
        let actual_name = self.display(actual);
        let names = required.fields.iter().map(|(name, _)| name);
        for name in names.chain(required.methods.iter().map(|method| &method.name)) {
            if self.keeps(actual, name) {
                return Some(format!("`{name}` of `{actual_name}` is private"));
            }
        }
        for (name, required_type) in &required.fields {
            match offered.field(name) {
                None => return Some(format!("`{actual_name}` has no field `{name}`")),
                Some(offered_type) if !self.fits(offered_type, required_type) => {
                    return Some(format!(
                        "field `{name}` of `{actual_name}` is `{}`, not `{}`",
                        self.display(offered_type),
                        self.display(required_type)
                    ));
                }
                Some(_) => {}
            }
        }
        for required_method in &required.methods {
            if self.equals_built_in(actual, required_method) {
                continue;
            }
            let name = &required_method.name;
            match offered.method(name) {
                None if crate::defaults::is_method_helper(name) => {}
                None => return Some(format!("`{actual_name}` has no method `{name}`")),
                Some(offered_method)
                    if name == "call" && !self.signature_fits(offered_method, required_method) =>
                {
                    // Function values: say what differs in function terms.
                    let parameters_fit = offered_method.parameters.len()
                        == required_method.parameters.len()
                        && offered_method
                            .parameters
                            .iter()
                            .zip(&required_method.parameters)
                            .all(|((_, offered), (_, required))| self.fits(required, offered));
                    let list = |signature: &Signature| {
                        signature
                            .parameters
                            .iter()
                            .map(|(_, ty)| self.display(ty))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    return Some(if parameters_fit {
                        format!(
                            "it returns `{}`, but `{}` is needed",
                            self.display(&offered_method.return_type),
                            self.display(&required_method.return_type)
                        )
                    } else {
                        format!(
                            "it takes `({})`, but it must accept `({})`",
                            list(offered_method),
                            list(required_method)
                        )
                    });
                }
                Some(offered_method) if !self.signature_fits(offered_method, required_method) => {
                    return Some(format!(
                        "method `{name}` of `{actual_name}` is `{}`, but `{}` is needed",
                        self.display_signature(offered_method),
                        self.display_signature(required_method)
                    ));
                }
                Some(_) => {}
            }
        }
        None
    }

    /// A method fits a required signature when it takes everything the
    /// requirement promises to pass (parameters are checked in reverse) and
    /// returns something that fits the required return type.
    pub fn signature_fits(&self, offered: &Signature, required: &Signature) -> bool {
        offered.parameters.len() == required.parameters.len()
            && offered
                .parameters
                .iter()
                .zip(&required.parameters)
                .all(|((_, offered), (_, required))| self.fits(required, offered))
            && self.fits(&offered.return_type, &required.return_type)
    }

    /// Whether a type mentions a type parameter.
    pub fn is_generic(&self, ty: &Type) -> bool {
        match ty {
            // A shape's `Self` is filled in by each value, not by a call.
            Type::Parameter(_) => !is_self_type(ty),
            Type::List(inner)
            | Type::Generator(inner)
            | Type::Optional(inner)
            | Type::Set(inner) => self.is_generic(inner),
            Type::Map(key, value) => self.is_generic(key) || self.is_generic(value),
            Type::Fallible(success, error) => self.is_generic(success) || self.is_generic(error),
            Type::Shape(shape) => {
                shape.fields.iter().any(|(_, ty)| self.is_generic(ty))
                    || shape
                        .methods
                        .iter()
                        .any(|method| self.is_generic_signature(method))
            }
            Type::Function(signature) => self.is_generic_signature(signature),
            Type::Class(id) => self
                .class_arguments(*id)
                .is_some_and(|(_, arguments)| arguments.iter().any(|ty| self.is_generic(ty))),
            Type::Enum(id) => self
                .enum_arguments(*id)
                .is_some_and(|(_, arguments)| arguments.iter().any(|ty| self.is_generic(ty))),
            _ => false,
        }
    }

    pub fn is_generic_signature(&self, signature: &Signature) -> bool {
        signature
            .parameters
            .iter()
            .any(|(_, ty)| self.is_generic(ty))
            || self.is_generic(&signature.return_type)
    }

    /// The template and type arguments of a generic class: `Box<Int>` gives
    /// `Box` and `[Int]`, the template `Box` itself gives `Box` and `[T]`.
    /// `None` for a class without type parameters.
    pub fn class_arguments(&self, class: ClassId) -> Option<(ClassId, Vec<Type>)> {
        let info = self.classes.get(class)?;
        if let Some((template, arguments)) = &info.instance_of {
            return Some((*template, arguments.clone()));
        }
        if info.type_parameters.is_empty() {
            return None;
        }
        Some((
            class,
            info.type_parameters
                .iter()
                .map(|parameter| Type::Parameter(parameter.clone()))
                .collect(),
        ))
    }

    /// The class a generic class was filled in from; the class itself
    /// otherwise.
    pub fn template(&self, class: ClassId) -> ClassId {
        match &self.classes[class].instance_of {
            Some((template, _)) => *template,
            None => class,
        }
    }

    /// The generic class `template` filled in with `arguments`, made the
    /// first time it is asked for. Its fields and methods are filled in by
    /// [`Types::fill_instance`] once the template's own are known.
    pub fn instantiate(&mut self, template: ClassId, arguments: Vec<Type>) -> ClassId {
        let own: Vec<Type> = self.classes[template]
            .type_parameters
            .iter()
            .map(|parameter| Type::Parameter(parameter.clone()))
            .collect();
        if arguments == own {
            return template;
        }
        if let Some(existing) = self.classes.iter().position(|info| {
            info.instance_of
                .as_ref()
                .is_some_and(|(other, other_arguments)| {
                    *other == template && *other_arguments == arguments
                })
        }) {
            return existing;
        }
        let shown: Vec<String> = arguments.iter().map(|ty| self.display(ty)).collect();
        let info = &self.classes[template];
        let name = format!("{}<{}>", info.name, shown.join(", "));
        let enumeration = info.enumeration;
        self.classes.push(ClassInfo {
            name,
            enumeration,
            instance_of: Some((template, arguments.clone())),
            ..ClassInfo::default()
        });
        let id = self.classes.len() - 1;
        // A variant of a generic enum belongs to the enum filled in with
        // the same arguments: `Tree.Leaf<Int>` is a `Tree<Int>`.
        if let Some(enumeration) = enumeration
            && !self.enums[enumeration].type_parameters.is_empty()
        {
            let filled = self.instantiate_enum(enumeration, arguments);
            self.classes[id].enumeration = Some(filled);
        }
        if self.templates_ready {
            self.fill_instance(id);
        }
        id
    }

    /// Puts the type arguments of a filled-in generic class into its
    /// template's fields and methods.
    pub fn fill_instance(&mut self, id: ClassId) {
        let Some((template, arguments)) = self.classes[id].instance_of.clone() else {
            return;
        };
        let bindings: Vec<(String, Type)> = self.classes[template]
            .type_parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .zip(arguments)
            .collect();
        let info = self.classes[template].clone();
        let fields = info
            .fields
            .iter()
            .map(|(name, ty)| (name.clone(), self.substitute(ty, &bindings)))
            .collect();
        let methods = info
            .methods
            .iter()
            .map(|method| self.fill_method(method, &bindings))
            .collect();
        let target = &mut self.classes[id];
        target.fields = fields;
        target.methods = methods;
        target.static_methods = info.static_methods.clone();
        target.exposed = info.exposed.clone();
    }

    /// A method of a filled-in generic class or enum. Type parameters of the
    /// method's own (`fun map<R>(...)`) stay, for each call to bind, under a
    /// name of their own (`R'`): in the `Box<R>` that `map` gives, `R` is the
    /// class's argument, not the method's. A class filled in with such a name
    /// only stands in a signature until a call replaces it, so its methods
    /// need none (and `Box<R'>` does not ask for `Box<R''>`, and so on).
    fn fill_method(&mut self, method: &Signature, bindings: &[(String, Type)]) -> Signature {
        let mut named = Vec::new();
        self.parameters_in_signature(method, &mut named);
        named.retain(|own| !bindings.iter().any(|(name, _)| *name == own.name));
        if named.is_empty() {
            return self.substitute_signature(method, bindings);
        }
        let mut given = Vec::new();
        for (_, ty) in bindings {
            self.parameters_in(ty, &mut given);
        }
        if given.iter().any(|parameter| parameter.name.ends_with('\'')) {
            return self.substitute_signature(method, bindings);
        }
        let mut bindings = bindings.to_vec();
        for own in named {
            let renamed = TypeParameter {
                name: format!("{}'", own.name),
                bound: own.bound.clone(),
            };
            bindings.push((own.name.clone(), Type::Parameter(Arc::new(renamed))));
        }
        self.substitute_signature(method, &bindings)
    }

    /// Fills in again the classes made from `template`, which has more
    /// methods.
    pub fn refill_class(&mut self, template: ClassId) {
        for id in 0..self.classes.len() {
            if matches!(self.classes[id].instance_of, Some((from, _)) if from == template) {
                self.fill_instance(id);
            }
        }
    }

    /// The same for the enums made from `template`.
    pub fn refill_enum(&mut self, template: EnumId) {
        for id in 0..self.enums.len() {
            if matches!(self.enums[id].instance_of, Some((from, _)) if from == template) {
                self.fill_enum(id);
            }
        }
    }

    /// Marks every template's fields and methods as known, and fills in
    /// the generic classes asked for so far.
    pub fn finish_templates(&mut self) {
        self.templates_ready = true;
        for id in 0..self.classes.len() {
            self.fill_instance(id);
        }
    }

    /// The template and type arguments of a generic enum, as
    /// [`Types::class_arguments`] for classes.
    pub fn enum_arguments(&self, enumeration: EnumId) -> Option<(EnumId, Vec<Type>)> {
        let info = self.enums.get(enumeration)?;
        if let Some((template, arguments)) = &info.instance_of {
            return Some((*template, arguments.clone()));
        }
        if info.type_parameters.is_empty() {
            return None;
        }
        Some((
            enumeration,
            info.type_parameters
                .iter()
                .map(|parameter| Type::Parameter(parameter.clone()))
                .collect(),
        ))
    }

    pub fn enum_template(&self, enumeration: EnumId) -> EnumId {
        match &self.enums[enumeration].instance_of {
            Some((template, _)) => *template,
            None => enumeration,
        }
    }

    /// A variant's own name, without its enum's: two instances of a generic
    /// enum's variant have the same.
    fn variant_name(&self, class: ClassId) -> &str {
        let info = &self.classes[class];
        let info = match &info.instance_of {
            Some((template, _)) => &self.classes[*template],
            None => info,
        };
        info.name.rsplit('.').next().unwrap_or(&info.name)
    }

    /// Whether a value of enum `actual` fits enum `expected`: the same enum,
    /// or the same generic enum with arguments that fit (`Tree<Never>`, made
    /// by a variant without values, fits `Tree<Int>`).
    pub fn enum_fits(&self, actual: EnumId, expected: EnumId) -> bool {
        if actual == expected {
            return true;
        }
        match (self.enum_arguments(actual), self.enum_arguments(expected)) {
            (Some((template, actuals)), Some((expected_template, expecteds))) => {
                template == expected_template
                    && actuals
                        .iter()
                        .zip(&expecteds)
                        .all(|(actual, expected)| self.fits(actual, expected))
            }
            _ => false,
        }
    }

    /// The generic enum `template` filled in with `arguments`, with its
    /// variants filled in alike. Its methods are filled in by
    /// [`Types::fill_enum`] once the template's are known.
    pub fn instantiate_enum(&mut self, template: EnumId, arguments: Vec<Type>) -> EnumId {
        let own: Vec<Type> = self.enums[template]
            .type_parameters
            .iter()
            .map(|parameter| Type::Parameter(parameter.clone()))
            .collect();
        if arguments == own {
            return template;
        }
        if let Some(existing) = self.enums.iter().position(|info| {
            info.instance_of
                .as_ref()
                .is_some_and(|(other, other_arguments)| {
                    *other == template && *other_arguments == arguments
                })
        }) {
            return existing;
        }
        let shown: Vec<String> = arguments.iter().map(|ty| self.display(ty)).collect();
        let name = format!("{}<{}>", self.enums[template].name, shown.join(", "));
        self.enums.push(EnumInfo {
            name,
            instance_of: Some((template, arguments.clone())),
            ..EnumInfo::default()
        });
        let id = self.enums.len() - 1;
        let variants = self.enums[template].variants.clone();
        let filled = variants
            .into_iter()
            .map(|variant| self.instantiate(variant, arguments.clone()))
            .collect();
        self.enums[id].variants = filled;
        if self.enums_ready {
            self.fill_enum(id);
        }
        id
    }

    /// Puts the type arguments of a filled-in generic enum into its
    /// template's methods.
    pub fn fill_enum(&mut self, id: EnumId) {
        let Some((template, arguments)) = self.enums[id].instance_of.clone() else {
            return;
        };
        let bindings: Vec<(String, Type)> = self.enums[template]
            .type_parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .zip(arguments)
            .collect();
        let info = self.enums[template].clone();
        let methods = info
            .methods
            .iter()
            .map(|method| self.fill_method(method, &bindings))
            .collect();
        self.enums[id].methods = methods;
        self.enums[id].static_methods = info.static_methods.clone();
    }

    /// Marks every enum's methods as known and fills in the generic enums
    /// asked for so far.
    pub fn finish_enums(&mut self) {
        self.enums_ready = true;
        for id in 0..self.enums.len() {
            self.fill_enum(id);
        }
    }

    /// Every type parameter named in `ty`, once each, in order of appearance.
    pub fn parameters_in(&self, ty: &Type, out: &mut Vec<Arc<TypeParameter>>) {
        match ty {
            Type::Parameter(parameter) => {
                if !out.iter().any(|known| known.name == parameter.name) {
                    out.push(parameter.clone());
                }
            }
            Type::List(inner)
            | Type::Generator(inner)
            | Type::Optional(inner)
            | Type::Set(inner) => self.parameters_in(inner, out),
            Type::Map(key, value) => {
                self.parameters_in(key, out);
                self.parameters_in(value, out);
            }
            Type::Fallible(success, error) => {
                self.parameters_in(success, out);
                self.parameters_in(error, out);
            }
            Type::Shape(shape) => {
                for (_, ty) in &shape.fields {
                    self.parameters_in(ty, out);
                }
                for method in &shape.methods {
                    self.parameters_in_signature(method, out);
                }
            }
            Type::Function(signature) => self.parameters_in_signature(signature, out),
            Type::Class(id) => {
                if let Some((_, arguments)) = self.class_arguments(*id) {
                    for argument in &arguments {
                        self.parameters_in(argument, out);
                    }
                }
            }
            Type::Enum(id) => {
                if let Some((_, arguments)) = self.enum_arguments(*id) {
                    for argument in &arguments {
                        self.parameters_in(argument, out);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn parameters_in_signature(
        &self,
        signature: &Signature,
        out: &mut Vec<Arc<TypeParameter>>,
    ) {
        for (_, ty) in &signature.parameters {
            self.parameters_in(ty, out);
        }
        self.parameters_in(&signature.return_type, out);
    }

    /// Fills in type parameters from a value of type `actual` passed where
    /// `pattern` is expected: `List<T>` and `List<Int>` give `T = Int`. A
    /// parameter met twice takes the common type of both values.
    pub fn bind(&self, pattern: &Type, actual: &Type, bindings: &mut Vec<(String, Type)>) {
        match (pattern, actual) {
            (_, Type::Error) => {}
            (Type::Parameter(parameter), _) => {
                // A variant stands for its enum: `on_click(Msg.Increment)`
                // gives an `Attribute<Msg>`, which the other messages fit.
                let actual = match actual {
                    Type::Class(_) => self.enum_of(actual).map_or(actual.clone(), Type::Enum),
                    _ => actual.clone(),
                };
                match bindings
                    .iter_mut()
                    .find(|(name, _)| *name == parameter.name)
                {
                    Some((_, previous)) => {
                        if let Some(joined) = self.join(previous, &actual) {
                            *previous = joined;
                        }
                    }
                    None => bindings.push((parameter.name.clone(), actual)),
                }
            }
            (Type::List(pattern), Type::List(actual))
            | (Type::Generator(pattern), Type::Generator(actual))
            | (Type::Set(pattern), Type::Set(actual))
            | (Type::Optional(pattern), Type::Optional(actual)) => {
                self.bind(pattern, actual, bindings)
            }
            (Type::Map(pattern_key, pattern_value), Type::Map(actual_key, actual_value)) => {
                self.bind(pattern_key, actual_key, bindings);
                self.bind(pattern_value, actual_value, bindings);
            }
            (Type::Optional(_), Type::None) => {}
            (Type::Optional(pattern), _) => self.bind(pattern, actual, bindings),
            (Type::Fallible(pattern_success, pattern_error), Type::Fallible(success, error)) => {
                self.bind(pattern_success, success, bindings);
                self.bind(pattern_error, error, bindings);
            }
            (Type::Fallible(pattern_success, _), _) => self.bind(pattern_success, actual, bindings),
            (Type::Class(pattern_class), Type::Class(actual_class)) => {
                if let (Some((template, patterns)), Some((actual_template, actuals))) = (
                    self.class_arguments(*pattern_class),
                    self.class_arguments(*actual_class),
                ) && template == actual_template
                {
                    for (pattern, actual) in patterns.iter().zip(&actuals) {
                        self.bind(pattern, actual, bindings);
                    }
                }
            }
            (Type::Enum(pattern_enum), Type::Enum(_) | Type::Class(_)) => {
                let Some(actual_enum) = self.enum_of(actual) else {
                    return;
                };
                if let (Some((template, patterns)), Some((actual_template, actuals))) = (
                    self.enum_arguments(*pattern_enum),
                    self.enum_arguments(actual_enum),
                ) && template == actual_template
                {
                    for (pattern, actual) in patterns.iter().zip(&actuals) {
                        self.bind(pattern, actual, bindings);
                    }
                }
            }
            (Type::Shape(_) | Type::Function(_), _) if self.is_generic(pattern) => {
                // Shapes and function types: by member.
                let (Some(required), Some(offered)) =
                    (self.requirements(pattern), self.members(actual))
                else {
                    return;
                };
                for (name, ty) in &required.fields {
                    if let Some(offered) = offered.field(name) {
                        self.bind(ty, offered, bindings);
                    }
                }
                for method in &required.methods {
                    if let Some(offered) = offered.method(&method.name)
                        && offered.parameters.len() == method.parameters.len()
                    {
                        for ((_, pattern), (_, actual)) in
                            method.parameters.iter().zip(&offered.parameters)
                        {
                            self.bind(pattern, actual, bindings);
                        }
                        self.bind(&method.return_type, &offered.return_type, bindings);
                    }
                }
            }
            _ => {}
        }
    }

    /// Replaces type parameters with what they are bound to; unbound ones
    /// become `Never`, which fits everything (`fun empty() -> List<T>` gives
    /// a `List<Never>`, like `[]`).
    pub fn substitute(&mut self, ty: &Type, bindings: &[(String, Type)]) -> Type {
        if !self.is_generic(ty) {
            return ty.clone();
        }
        match ty {
            Type::Parameter(parameter) => bindings
                .iter()
                .find(|(name, _)| *name == parameter.name)
                .map_or(Type::Never, |(_, ty)| ty.clone()),
            Type::List(inner) => Type::List(Box::new(self.substitute(inner, bindings))),
            Type::Generator(inner) => Type::Generator(Box::new(self.substitute(inner, bindings))),
            Type::Set(inner) => Type::Set(Box::new(self.substitute(inner, bindings))),
            Type::Map(key, value) => Type::Map(
                Box::new(self.substitute(key, bindings)),
                Box::new(self.substitute(value, bindings)),
            ),
            Type::Optional(inner) => Type::optional(self.substitute(inner, bindings)),
            Type::Fallible(success, error) => Type::Fallible(
                Box::new(self.substitute(success, bindings)),
                Box::new(self.substitute(error, bindings)),
            ),
            Type::Shape(shape) => Type::Shape(Arc::new(Shape {
                name: shape.name.clone(),
                fields: shape
                    .fields
                    .iter()
                    .map(|(name, ty)| (name.clone(), self.substitute(ty, bindings)))
                    .collect(),
                methods: shape
                    .methods
                    .iter()
                    .map(|method| self.substitute_signature(method, bindings))
                    .collect(),
            })),
            Type::Function(signature) => {
                Type::Function(Arc::new(self.substitute_signature(signature, bindings)))
            }
            Type::Class(id) => match self.class_arguments(*id) {
                Some((template, arguments)) => {
                    let arguments = arguments
                        .iter()
                        .map(|argument| self.substitute(argument, bindings))
                        .collect();
                    Type::Class(self.instantiate(template, arguments))
                }
                None => ty.clone(),
            },
            Type::Enum(id) => match self.enum_arguments(*id) {
                Some((template, arguments)) => {
                    let arguments = arguments
                        .iter()
                        .map(|argument| self.substitute(argument, bindings))
                        .collect();
                    Type::Enum(self.instantiate_enum(template, arguments))
                }
                None => ty.clone(),
            },
            other => other.clone(),
        }
    }

    pub fn substitute_signature(
        &mut self,
        signature: &Signature,
        bindings: &[(String, Type)],
    ) -> Signature {
        let parameters = signature
            .parameters
            .iter()
            .map(|(name, ty)| (name.clone(), self.substitute(ty, bindings)))
            .collect();
        Signature {
            defaults: signature.defaults.clone(),
            name: signature.name.clone(),
            parameters,
            return_type: self.substitute(&signature.return_type, bindings),
        }
    }

    /// The common type of two branches, if there is one.
    /// [`Types::join`], which may also fill in a generic class: two pairs
    /// `"a" -> Shape.Circle(...)` and `"b" -> Shape.Square(...)` join to a
    /// `Pair<String, Shape>`, argument by argument, when the arguments join
    /// to one of the enum's variants' enum (or to one of them).
    pub fn join_mut(&mut self, left: &Type, right: &Type) -> Option<Type> {
        match (left, right) {
            (Type::Class(first), Type::Class(second)) if first != second => {
                if let (Some((template, first_arguments)), Some((other, second_arguments))) = (
                    self.classes[*first].instance_of.clone(),
                    self.classes[*second].instance_of.clone(),
                ) && template == other
                    && self.classes[template].enumeration.is_none()
                {
                    let mut arguments = Vec::new();
                    for (first, second) in first_arguments.iter().zip(&second_arguments) {
                        match self.join_mut(first, second) {
                            // A shape made up for the two is not a type the
                            // class can be filled in with.
                            Some(Type::Shape(_)) | None => return self.join(left, right),
                            Some(joined) => arguments.push(joined),
                        }
                    }
                    return Some(Type::Class(self.instantiate(template, arguments)));
                }
                self.join(left, right)
            }
            (Type::List(first), Type::List(second)) if first != second => self
                .join_mut(first, second)
                .map(|item| Type::List(Box::new(item))),
            (Type::Set(first), Type::Set(second)) if first != second => self
                .join_mut(first, second)
                .map(|item| Type::Set(Box::new(item))),
            (Type::Map(first_key, first_value), Type::Map(second_key, second_value))
                if left != right =>
            {
                let key = self.join_mut(first_key, second_key)?;
                let value = self.join_mut(first_value, second_value)?;
                Some(Type::Map(Box::new(key), Box::new(value)))
            }
            (Type::Optional(first), Type::Optional(second)) if first != second => {
                self.join_mut(first, second).map(Type::optional)
            }
            _ => self.join(left, right),
        }
    }

    pub fn join(&self, left: &Type, right: &Type) -> Option<Type> {
        match (left, right) {
            (Type::Never, _) => Some(right.clone()),
            (_, Type::Never) => Some(left.clone()),
            (Type::Error, _) | (_, Type::Error) => Some(Type::Error),
            (Type::None, Type::None) => Some(Type::None),
            (Type::None, other) | (other, Type::None) => match other {
                Type::Unit => None,
                Type::Fallible(..) => None,
                _ => Some(Type::optional(other.clone())),
            },
            // Two variants of one enum make the enum.
            _ if left != right
                && let (Some(first), Some(second)) = (self.enum_of(left), self.enum_of(right))
                && self.enum_template(first) == self.enum_template(second)
                && (self.enum_fits(first, second) || self.enum_fits(second, first)) =>
            {
                Some(Type::Enum(if self.enum_fits(first, second) {
                    second
                } else {
                    first
                }))
            }
            // The same when one of them, or both, may be absent.
            (Type::Optional(inner), other) | (other, Type::Optional(inner))
                if left != right
                    && let present = (match other {
                        Type::Optional(other) => other,
                        other => other,
                    })
                    && self.enum_of(inner).is_some()
                    && self.enum_of(present).is_some() =>
            {
                self.join(inner, present).map(Type::optional)
            }
            _ if self.fits(left, right) => Some(right.clone()),
            _ if self.fits(right, left) => Some(left.clone()),
            _ => match (left, right) {
                (Type::Optional(inner), other) | (other, Type::Optional(inner)) => {
                    self.join(inner, other).map(Type::optional)
                }
                (Type::List(left), Type::List(right)) => self
                    .join(left, right)
                    .map(|element| Type::List(Box::new(element))),
                (Type::Set(left), Type::Set(right)) => self
                    .join(left, right)
                    .map(|element| Type::Set(Box::new(element))),
                (Type::Map(left_key, left_value), Type::Map(right_key, right_value)) => {
                    let key = self.join(left_key, right_key)?;
                    let value = self.join(left_value, right_value)?;
                    Some(Type::Map(Box::new(key), Box::new(value)))
                }
                (
                    Type::Class(_) | Type::Shape(_) | Type::Enum(_),
                    Type::Class(_) | Type::Shape(_) | Type::Enum(_),
                ) => Some(self.common_shape(left, right)),
                _ => None,
            },
        }
    }

    /// The members two values of different classes (or shapes) share: a
    /// field when both have it with types that fit one another, a method
    /// when both have it with the same parameters.
    pub fn common_shape(&self, left: &Type, right: &Type) -> Type {
        TOOK_SHAPE.set(true);
        self.shared_shape(left, right)
    }

    fn shared_shape(&self, left: &Type, right: &Type) -> Type {
        let (Some(left), Some(right)) = (self.members(left), self.members(right)) else {
            return Type::Shape(Arc::new(Shape::default()));
        };
        let wider = |first: &Type, second: &Type| {
            if self.fits(first, second) {
                Some(second.clone())
            } else if self.fits(second, first) {
                Some(first.clone())
            } else {
                None
            }
        };
        let fields = left
            .fields
            .iter()
            .filter_map(|(name, ty)| {
                let other = right.field(name)?;
                Some((name.clone(), wider(ty, other)?))
            })
            .collect();
        let methods = left
            .methods
            .iter()
            .filter_map(|signature| {
                let other = right.method(&signature.name)?;
                if other.parameters.len() != signature.parameters.len()
                    || other
                        .parameters
                        .iter()
                        .zip(&signature.parameters)
                        .any(|((_, first), (_, second))| first != second)
                {
                    return None;
                }
                Some(Signature {
                    defaults: None,
                    name: signature.name.clone(),
                    parameters: signature.parameters.clone(),
                    return_type: wider(&signature.return_type, &other.return_type)?,
                })
            })
            .collect();
        Type::Shape(Arc::new(Shape {
            name: None,
            fields,
            methods,
        }))
    }

    pub fn display(&self, ty: &Type) -> String {
        match ty {
            Type::Int => "Int".to_string(),
            Type::Float => "Float".to_string(),
            Type::Bool => "Bool".to_string(),
            Type::String => "String".to_string(),
            Type::Bytes => "Bytes".to_string(),
            Type::Unit => "Unit".to_string(),
            Type::List(element) => format!("List<{}>", self.display(element)),
            Type::Generator(element) => format!("Generator<{}>", self.display(element)),
            Type::Set(element) => format!("Set<{}>", self.display(element)),
            Type::Map(key, value) => {
                format!("Map<{}, {}>", self.display(key), self.display(value))
            }
            Type::Optional(inner) => match **inner {
                Type::Fallible(..) | Type::Function(_) => format!("({})?", self.display(inner)),
                _ => format!("{}?", self.display(inner)),
            },
            Type::Fallible(success, error) => match **success {
                Type::Function(_) => {
                    format!("({}) ! {}", self.display(success), self.display(error))
                }
                _ => format!("{} ! {}", self.display(success), self.display(error)),
            },
            Type::Class(id) => {
                let info = &self.classes[*id];
                if info.instance_of.is_none() && !info.type_parameters.is_empty() {
                    let names: Vec<&str> = info
                        .type_parameters
                        .iter()
                        .map(|parameter| parameter.name.as_str())
                        .collect();
                    format!("{}<{}>", info.name, names.join(", "))
                } else {
                    info.name.clone()
                }
            }
            Type::Enum(id) => {
                let info = &self.enums[*id];
                if info.instance_of.is_none() && !info.type_parameters.is_empty() {
                    let names: Vec<&str> = info
                        .type_parameters
                        .iter()
                        .map(|parameter| parameter.name.as_str())
                        .collect();
                    format!("{}<{}>", info.name, names.join(", "))
                } else {
                    info.name.clone()
                }
            }
            Type::Shape(shape) => match &shape.name {
                Some(name) => name.clone(),
                None => self.display_shape(shape),
            },
            Type::Function(signature) => {
                let parameters: Vec<String> = signature
                    .parameters
                    .iter()
                    .map(|(_, ty)| self.display(ty))
                    .collect();
                format!(
                    "({}) -> {}",
                    parameters.join(", "),
                    self.display(&signature.return_type)
                )
            }
            Type::Parameter(parameter) => parameter.name.clone(),
            Type::None => "none".to_string(),
            Type::Never => "Never".to_string(),
            Type::Error => "{unknown}".to_string(),
        }
    }

    pub fn display_shape(&self, shape: &Shape) -> String {
        // A shape with only `call` is a function type: `(Int) -> Int`.
        if let ([], [call]) = (shape.fields.as_slice(), shape.methods.as_slice())
            && call.name == "call"
        {
            let parameters: Vec<String> = call
                .parameters
                .iter()
                .map(|(_, ty)| self.display(ty))
                .collect();
            return format!(
                "({}) -> {}",
                parameters.join(", "),
                self.display(&call.return_type)
            );
        }
        let mut members: Vec<String> = shape
            .fields
            .iter()
            .map(|(name, ty)| format!("{name}: {}", self.display(ty)))
            .collect();
        members.extend(
            shape
                .methods
                .iter()
                .map(|signature| self.display_signature(signature)),
        );
        if members.is_empty() {
            "{}".to_string()
        } else {
            format!("{{ {} }}", members.join(", "))
        }
    }

    /// `fun name(self, a: Int) -> Int`, with or without `self`.
    pub fn display_signature(&self, signature: &Signature) -> String {
        let mut out = format!("fun {}(", signature.name);
        // `self` is never written as a parameter, so it is not shown either.
        let mut parameters: Vec<String> = Vec::new();
        parameters.extend(
            signature
                .parameters
                .iter()
                .map(|(name, ty)| format!("{name}: {}", self.display(ty))),
        );
        out.push_str(&parameters.join(", "));
        out.push(')');
        if signature.return_type != Type::Unit {
            write!(out, " -> {}", self.display(&signature.return_type)).unwrap();
        }
        out
    }
}

/// A shape's members with its `Self` read as `value`.
pub fn shape_members(shape: &Shape, value: &Type) -> Members {
    if !mentions_self(shape) {
        return Members {
            fields: shape.fields.clone(),
            methods: shape.methods.clone(),
        };
    }
    Members {
        fields: shape
            .fields
            .iter()
            .map(|(name, ty)| (name.clone(), replace_self(ty, value)))
            .collect(),
        methods: shape
            .methods
            .iter()
            .map(|method| replace_self_signature(method, value))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(fields: &[(&str, Type)]) -> Type {
        Type::Shape(Arc::new(Shape {
            name: None,
            fields: fields
                .iter()
                .map(|(name, ty)| (name.to_string(), ty.clone()))
                .collect(),
            methods: Vec::new(),
        }))
    }

    #[test]
    fn plain_values_fit_optional_and_fallible_types() {
        let types = Types::default();
        let optional = Type::optional(Type::Int);
        let fallible = Type::Fallible(Box::new(Type::Int), Box::new(Type::String));
        assert!(types.fits(&Type::Int, &optional));
        assert!(types.fits(&Type::None, &optional));
        assert!(types.fits(&Type::Int, &fallible));
        assert!(!types.fits(&optional, &Type::Int));
        assert!(!types.fits(&fallible, &Type::Int));
    }

    #[test]
    fn shapes_are_structural() {
        let mut types = Types::default();
        types.classes.push(ClassInfo {
            name: "User".to_string(),
            fields: vec![
                ("name".to_string(), Type::String),
                ("age".to_string(), Type::Int),
            ],
            methods: Vec::new(),
            ..ClassInfo::default()
        });
        let named = shape(&[("name", Type::String)]);
        assert!(types.fits(&Type::Class(0), &named));
        assert!(!types.fits(&Type::Int, &named));
        assert!(types.fits(&Type::Int, &Type::printable()));
        assert_eq!(
            types.missing_member(&Type::Int, &named).unwrap(),
            "`Int` has no field `name`"
        );
    }

    #[test]
    fn join_makes_optionals() {
        let types = Types::default();
        assert_eq!(
            types.join(&Type::None, &Type::Int),
            Some(Type::optional(Type::Int))
        );
        assert_eq!(types.join(&Type::Never, &Type::Int), Some(Type::Int));
        assert_eq!(types.join(&Type::String, &Type::Int), None);
    }
}
