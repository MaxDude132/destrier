//! Types as the type checker sees them, and the structural "fits" relation.
//!
//! Every type is a shape: a set of fields and methods. A value fits a type when
//! it has at least those members with compatible types. Classes are kept as
//! handles ([`Type::Class`]) so that recursive classes such as
//! `class Node { next: Node? }` can be described, but a class name used as a
//! type still means "anything with this class's shape".

use std::cell::RefCell;
use std::fmt::Write;
use std::rc::Rc;

pub type ClassId = usize;
pub type EnumId = usize;

#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Int,
    Float,
    Bool,
    String,
    Unit,
    List(Box<Type>),
    /// A lazy sequence: ranges and `for` expressions. Nothing runs until it
    /// is consumed by a `for` statement, `fold`, or `.to_list()`.
    Generator(Box<Type>),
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
    Shape(Rc<Shape>),
    /// A named function used as a value, as in `numbers.map(square)`. It has
    /// one method, `call`, with the function's signature.
    Function(Rc<Signature>),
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

/// A function or method signature. For methods, `self` is not listed.
#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub name: String,
    pub parameters: Vec<(String, Type)>,
    pub return_type: Type,
}

#[derive(Clone, Debug)]
pub struct ClassInfo {
    pub name: String,
    pub fields: Vec<(String, Type)>,
    /// Methods with `self`.
    pub methods: Vec<Signature>,
    /// Methods without `self`, called as `Class.method()`.
    pub static_methods: Vec<Signature>,
    /// Indices into `fields` of the fields declared with `expose`, in order.
    pub exposed: Vec<usize>,
    /// The enum this class is a variant of.
    pub enumeration: Option<EnumId>,
}

#[derive(Clone, Debug)]
pub struct EnumInfo {
    pub name: String,
    /// The variants' classes, in declaration order.
    pub variants: Vec<ClassId>,
    /// The methods written in the enum body, without `self`. Each is the
    /// function named `Enum.method`.
    pub methods: Vec<Signature>,
    /// Functions written in the enum body without `self`: `Enum.make()`.
    pub static_methods: Vec<Signature>,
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

/// Builds a method signature without parameters.
fn method(name: &str, return_type: Type) -> Signature {
    Signature {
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
        Type::Shape(Rc::new(Shape {
            name: Some("Printable".to_string()),
            fields: Vec::new(),
            methods: vec![method("to_string", Type::String)],
        }))
    }
}

/// The class table and the operations that need it.
#[derive(Default)]
pub struct Types {
    pub classes: Vec<ClassInfo>,
    pub enums: Vec<EnumInfo>,
    /// Pairs of classes assumed to fit while checking them, so that recursive
    /// classes are compared without looping forever.
    assumptions: RefCell<Vec<(ClassId, ClassId)>>,
}

impl Types {
    /// The fields and methods of a type, including built-in methods. `None`
    /// for types that have no members, such as optionals.
    pub fn members(&self, ty: &Type) -> Option<Members> {
        let methods = match ty {
            Type::Int => vec![
                method("to_string", Type::String),
                method("to_float", Type::Float),
            ],
            Type::Float => vec![
                method("to_string", Type::String),
                method("to_int", Type::Int),
            ],
            Type::Bool => vec![method("to_string", Type::String)],
            Type::String => vec![
                method("to_string", Type::String),
                method("length", Type::Int),
                method("is_empty", Type::Bool),
                method("to_int", Type::optional(Type::Int)),
                method("to_float", Type::optional(Type::Float)),
            ],
            Type::Generator(element) => vec![method("to_list", Type::List(element.clone()))],
            Type::List(element) => vec![
                method("length", Type::Int),
                method("is_empty", Type::Bool),
                Signature {
                    name: "get".to_string(),
                    parameters: vec![("index".to_string(), Type::Int)],
                    return_type: Type::optional((**element).clone()),
                },
            ],
            Type::Class(id) => {
                let class = &self.classes[*id];
                let mut members = Members {
                    fields: class.fields.clone(),
                    methods: class.methods.clone(),
                };
                // Members of exposed fields, in the order the fields are
                // declared. The class's own members win; a member offered
                // by two exposed fields is an error reported where the
                // class is declared, and the first one is kept here.
                for &index in &class.exposed {
                    let Some(inner) = self.members(&class.fields[index].1) else {
                        continue;
                    };
                    for (name, ty) in inner.fields {
                        if !members.has(&name) {
                            members.fields.push((name, ty));
                        }
                    }
                    for method in inner.methods {
                        if !members.has(&method.name) {
                            members.methods.push(method);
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
                        Some(previous) => self.common_shape(&previous, &own),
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
            Type::Shape(shape) => {
                return Some(Members {
                    fields: shape.fields.clone(),
                    methods: shape.methods.clone(),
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

    /// The members of a variant without its enum's methods, as a shape: what
    /// the variants have in common is worked out from these.
    fn own_members(&self, class: ClassId) -> Type {
        let mut members = self.members(&Type::Class(class)).unwrap_or_default();
        if let Some(enumeration) = self.classes[class].enumeration {
            let shared = &self.enums[enumeration].methods;
            members
                .methods
                .retain(|method| !shared.iter().any(|other| other.name == method.name));
        }
        Type::Shape(Rc::new(Shape {
            name: None,
            fields: members.fields,
            methods: members.methods,
        }))
    }

    /// An enum's members as a shape named after it, for values whose
    /// variant is known only at run time.
    /// The enum's own methods are left out: they are functions, called
    /// directly rather than through the value's table.
    pub fn enum_shape(&self, ty: &Type) -> Rc<Shape> {
        let mut members = self.members(ty).unwrap_or_default();
        if let Some(id) = self.enum_of(ty) {
            let shared = &self.enums[id].methods;
            members
                .methods
                .retain(|method| !shared.iter().any(|other| other.name == method.name));
        }
        Rc::new(Shape {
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
    fn requirements(&self, ty: &Type) -> Option<Members> {
        match ty {
            Type::Class(_) | Type::Shape(_) | Type::Function(_) | Type::Enum(_) => self.members(ty),
            _ => None,
        }
    }

    /// True when a value of type `actual` can be used where `expected` is wanted.
    pub fn fits(&self, actual: &Type, expected: &Type) -> bool {
        match (actual, expected) {
            (Type::Error, _) | (_, Type::Error) | (Type::Never, _) => true,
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
            | (Type::Unit, Type::Unit)
            | (Type::None, Type::None) => true,
            (Type::List(actual), Type::List(expected))
            | (Type::Generator(actual), Type::Generator(expected)) => self.fits(actual, expected),
            // Enums are closed: only their variants and themselves fit.
            (Type::Class(class), Type::Enum(id)) => self.classes[*class].enumeration == Some(*id),
            (Type::Enum(actual), Type::Enum(expected)) => actual == expected,
            (_, Type::Enum(_)) => false,
            (Type::Class(actual_id), Type::Class(expected_id)) => {
                if actual_id == expected_id {
                    return true;
                }
                let pair = (*actual_id, *expected_id);
                if self.assumptions.borrow().contains(&pair) {
                    return true;
                }
                self.assumptions.borrow_mut().push(pair);
                let result = self.has_members(actual, expected);
                self.assumptions.borrow_mut().retain(|other| *other != pair);
                result
            }
            (_, Type::Class(_) | Type::Shape(_) | Type::Function(_)) => {
                self.has_members(actual, expected)
            }
            _ => false,
        }
    }

    fn has_members(&self, actual: &Type, expected: &Type) -> bool {
        self.missing_member(actual, expected).is_none()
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
        let required = self.requirements(expected)?;
        let Some(offered) = self.members(actual) else {
            return Some(format!(
                "`{}` has no fields or methods of its own",
                self.display(actual)
            ));
        };
        let actual_name = self.display(actual);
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
            let name = &required_method.name;
            match offered.method(name) {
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
                        self.display_signature(offered_method, true),
                        self.display_signature(required_method, true)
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

    /// The common type of two branches, if there is one.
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
                && self.enum_of(left).is_some()
                && self.enum_of(left) == self.enum_of(right) =>
            {
                self.enum_of(left).map(Type::Enum)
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
        let (Some(left), Some(right)) = (self.members(left), self.members(right)) else {
            return Type::Shape(Rc::new(Shape::default()));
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
                    name: signature.name.clone(),
                    parameters: signature.parameters.clone(),
                    return_type: wider(&signature.return_type, &other.return_type)?,
                })
            })
            .collect();
        Type::Shape(Rc::new(Shape {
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
            Type::Unit => "Unit".to_string(),
            Type::List(element) => format!("List<{}>", self.display(element)),
            Type::Generator(element) => format!("Generator<{}>", self.display(element)),
            Type::Optional(inner) => match **inner {
                Type::Fallible(..) => format!("({})?", self.display(inner)),
                _ => format!("{}?", self.display(inner)),
            },
            Type::Fallible(success, error) => {
                format!("{} ! {}", self.display(success), self.display(error))
            }
            Type::Class(id) => self.classes[*id].name.clone(),
            Type::Enum(id) => self.enums[*id].name.clone(),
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
                .map(|signature| self.display_signature(signature, true)),
        );
        if members.is_empty() {
            "{}".to_string()
        } else {
            format!("{{ {} }}", members.join(", "))
        }
    }

    /// `fun name(self, a: Int) -> Int`, with or without `self`.
    pub fn display_signature(&self, signature: &Signature, with_self: bool) -> String {
        let mut out = format!("fun {}(", signature.name);
        let mut parameters: Vec<String> = Vec::new();
        if with_self {
            parameters.push("self".to_string());
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(fields: &[(&str, Type)]) -> Type {
        Type::Shape(Rc::new(Shape {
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
            static_methods: Vec::new(),
            exposed: Vec::new(),
            enumeration: None,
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
