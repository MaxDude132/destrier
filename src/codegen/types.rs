//! Concrete types: what values look like at run time.
//!
//! The type checker works with shapes; code generation works with concrete
//! types. Each function is compiled once per combination of concrete types
//! passed to it (monomorphization), so a parameter typed by a shape such as
//! `Named` becomes, in one copy, a `User`, and in another a `Dog`. Classes
//! whose fields are typed by shapes are specialized the same way.

use std::fmt;
use std::rc::Rc;

/// An index into the generator's table of class instances: a class together
/// with the concrete types of its fields.
pub type InstanceId = usize;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CType {
    Int,
    Float,
    Bool,
    String,
    /// `Bytes`, the runtime's `String` object holding any bytes.
    Bytes,
    Unit,
    List(Rc<CType>),
    Generator(Rc<CType>),
    /// `Map<K, V>`, a pointer to the runtime's map.
    Map(Rc<CType>, Rc<CType>),
    /// `Set<T>`, a runtime map without values.
    Set(Rc<CType>),
    /// `T?`. Never nested, and never around `Unit`.
    Optional(Rc<CType>),
    /// `T ! E`. The success type may be optional.
    Fallible(Rc<CType>, Rc<CType>),
    Class(InstanceId),
    /// A value of one of several classes, known only at run time, typed by
    /// a shape: an index into the generator's table of shapes. At run time
    /// `{ object, table }`, where the table holds the class's instance and
    /// a function for each field and method of the shape.
    Dynamic(usize),
    /// A function value: a closure called through its code pointer.
    Function(Rc<FunctionType>),
    /// The literal `none` before it meets an optional type.
    None,
    /// An expression that never produces a value.
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FunctionType {
    pub parameters: Vec<CType>,
    pub return_type: CType,
}

impl CType {
    /// Whether `Never` appears anywhere inside, as in the type of an empty
    /// list literal (`List<Never>`).
    pub fn holds_never(&self) -> bool {
        match self {
            CType::Never => true,
            CType::List(inner)
            | CType::Generator(inner)
            | CType::Set(inner)
            | CType::Optional(inner) => inner.holds_never(),
            CType::Map(key, value) | CType::Fallible(key, value) => {
                key.holds_never() || value.holds_never()
            }
            _ => false,
        }
    }
    pub fn optional(inner: CType) -> CType {
        match inner {
            // `M?` where `M` holds nothing (`Never`, such as the message type
            // of a piece of a page built before it is placed) can only be
            // absent: it is `none`, not a value that never comes.
            CType::Never => CType::None,
            CType::Unit | CType::None | CType::Optional(_) => inner,
            _ => CType::Optional(Rc::new(inner)),
        }
    }

    pub fn fallible(success: CType, error: CType) -> CType {
        CType::Fallible(Rc::new(success), Rc::new(error))
    }

    /// True for values that live on the heap and are reference counted.
    pub fn is_counted(&self) -> bool {
        match self {
            CType::String
            | CType::Bytes
            | CType::Int
            | CType::List(_)
            | CType::Generator(_)
            | CType::Map(_, _)
            | CType::Set(_)
            | CType::Class(_)
            | CType::Dynamic(_)
            | CType::Function(_) => true,
            CType::Optional(inner) => inner.is_counted(),
            CType::Fallible(success, error) => success.is_counted() || error.is_counted(),
            _ => false,
        }
    }

    /// True for values a borrowed parameter is worth lending (borrow.rs):
    /// counted values that live on the heap. An `Int` is counted only when
    /// it is big; checking that costs as much as counting it, so it is
    /// passed owned.
    pub fn is_lendable(&self) -> bool {
        match self {
            CType::Int => false,
            CType::Optional(inner) => inner.is_lendable(),
            CType::Fallible(success, error) => success.is_lendable() || error.is_lendable(),
            other => other.is_counted(),
        }
    }

    /// The type of the good case: `User` for `User? ! Error` once both
    /// absence and failure are ruled out.
    pub fn without(&self, none: bool, failure: bool) -> CType {
        match self {
            CType::Fallible(success, error) => {
                let success = if none {
                    success.without(true, false)
                } else {
                    (**success).clone()
                };
                if failure {
                    success
                } else {
                    CType::Fallible(Rc::new(success), error.clone())
                }
            }
            CType::Optional(inner) if none => (**inner).clone(),
            _ => self.clone(),
        }
    }

    pub fn can_be_none(&self) -> bool {
        match self {
            CType::Optional(_) | CType::None => true,
            CType::Fallible(success, _) => success.can_be_none(),
            _ => false,
        }
    }

    pub fn can_fail(&self) -> bool {
        matches!(self, CType::Fallible(..))
    }
}

impl fmt::Display for CType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CType::Int => write!(formatter, "Int"),
            CType::Float => write!(formatter, "Float"),
            CType::Bool => write!(formatter, "Bool"),
            CType::Bytes => write!(formatter, "Bytes"),
            CType::String => write!(formatter, "String"),
            CType::Unit => write!(formatter, "Unit"),
            CType::List(element) => write!(formatter, "List<{element}>"),
            CType::Map(key, value) => write!(formatter, "Map<{key}, {value}>"),
            CType::Set(element) => write!(formatter, "Set<{element}>"),
            CType::Generator(element) => write!(formatter, "Generator<{element}>"),
            CType::Optional(inner) => write!(formatter, "{inner}?"),
            CType::Fallible(success, error) => write!(formatter, "{success} ! {error}"),
            CType::Class(id) => write!(formatter, "class#{id}"),
            CType::Dynamic(id) => write!(formatter, "shape#{id}"),
            CType::Function(function) => {
                let parameters: Vec<String> = function
                    .parameters
                    .iter()
                    .map(|ty| ty.to_string())
                    .collect();
                write!(
                    formatter,
                    "({}) -> {}",
                    parameters.join(", "),
                    function.return_type
                )
            }
            CType::None => write!(formatter, "none"),
            CType::Never => write!(formatter, "Never"),
        }
    }
}
