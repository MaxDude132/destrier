//! Calling C libraries: the C side of `foreign` blocks.
//!
//! The module loader turns each function of a `foreign` block into a plain
//! function whose body is one [`ForeignCall`]. Code generation calls, for
//! each, a small C function written here ([`shim_name`]), which takes and
//! gives values as Destrier keeps them (an `Int` word, a `String` object, a
//! handle's object), turns them into C values with the runtime's help
//! (`runtime/runtime.c`, "Foreign functions") and calls the library's
//! function. The driver compiles these functions with the program and links
//! the libraries the blocks name ([`libraries`]).
//!
//! No C header is read: the declaration is the only description of the C
//! function, so each C function is reached through a pointer of the type
//! its declaration gives, which also lets one C function be declared twice
//! (as a function and as a handle's release function, say).

use crate::syntax::*;
use std::collections::BTreeSet;
use std::fmt::Write;

/// The C function code generation calls for `call`. Two declarations of
/// the same C function with the same types share it.
pub fn shim_name(call: &ForeignCall) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in signature_text(call).bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let symbol: String = call
        .symbol
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect();
    format!("destrier_foreign_{symbol}_{:08x}", hash as u32)
}

/// Everything that changes the C function written for a call. Not the
/// library, which only changes what is linked: a project's C file has a
/// path of its own on every machine, and a program compiled before (kept in
/// the cache) must still call the same names.
fn signature_text(call: &ForeignCall) -> String {
    let mut text = format!("{}|{}|", call.symbol, call.closes);
    for ty in call.parameters.iter().chain(call.result.iter()) {
        write!(text, "{},", type_key(ty)).expect("write to a String");
    }
    if call.result.is_none() {
        text.push_str("void");
    }
    text
}

fn type_key(ty: &ForeignTypeExpression) -> String {
    let release = ty
        .handle
        .as_ref()
        .map(|(_, release)| release.as_str())
        .unwrap_or("");
    format!(
        "{}{}{release}",
        ty.ty.name(),
        if ty.optional { "?" } else { "" }
    )
}

/// How a value crosses between generated code and the C function written
/// for a call: as a 64-bit word (`Int`, `Bool`, `Pointer`), a `double`, or
/// an object pointer (`String`, a handle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passed {
    Word,
    Double,
    Object,
}

/// How a value of this C type is passed.
pub fn passed(ty: ForeignType) -> Passed {
    match ty {
        ForeignType::Float32 | ForeignType::Float => Passed::Double,
        ForeignType::String | ForeignType::Handle => Passed::Object,
        _ => Passed::Word,
    }
}

fn passed_c(passed: Passed) -> &'static str {
    match passed {
        Passed::Word => "int64_t",
        Passed::Double => "double",
        Passed::Object => "void *",
    }
}

/// The runtime's number for an integer type.
fn integer_kind(ty: ForeignType) -> usize {
    match ty {
        ForeignType::Int8 => 0,
        ForeignType::Int16 => 1,
        ForeignType::Int32 => 2,
        ForeignType::Int64 => 3,
        ForeignType::UInt8 => 4,
        ForeignType::UInt16 => 5,
        ForeignType::UInt32 => 6,
        ForeignType::UInt64 => 7,
        ForeignType::Size => 8,
        _ => unreachable!("not an integer type"),
    }
}

/// Every foreign call of the program, once per C function written.
pub fn calls(program: &Program) -> Vec<&ForeignCall> {
    let mut found = Vec::new();
    for item in &program.items {
        let functions: Vec<&Function> = match item {
            Item::Function(function) => vec![function],
            Item::Class(class) => class.methods.iter().collect(),
            Item::Annotated(annotated) => match annotated.item.as_ref() {
                Item::Function(function) => vec![function],
                Item::Class(class) => class.methods.iter().collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        for function in functions {
            if let [Statement::Expression(expression)] = function.body.statements.as_slice()
                && let ExpressionKind::Foreign(call) = &expression.kind
            {
                found.push(call.as_ref());
            }
        }
    }
    let mut seen = BTreeSet::new();
    found.retain(|call| seen.insert(shim_name(call)));
    found
}

/// The libraries to link, in the order first named.
pub fn libraries(program: &Program) -> Vec<String> {
    let mut libraries: Vec<String> = Vec::new();
    for call in calls(program) {
        if !libraries.contains(&call.library) {
            libraries.push(call.library.clone());
        }
    }
    libraries
}

/// The C source of the functions code generation calls, or `None` when
/// the program declares no foreign function.
pub fn source(program: &Program) -> Option<String> {
    let calls = calls(program);
    if calls.is_empty() {
        return None;
    }
    let mut out = String::from(PRELUDE);
    let mut declared = BTreeSet::new();
    for call in &calls {
        let mut symbols = vec![call.symbol.clone()];
        for ty in call.parameters.iter().chain(call.result.iter()) {
            if let Some((_, release)) = &ty.handle {
                symbols.push(release.clone());
            }
        }
        for symbol in symbols {
            if declared.insert(symbol.clone()) {
                // Only its address is used, through a pointer of the
                // declared type.
                writeln!(out, "extern char {symbol};").expect("write to a String");
            }
        }
    }
    for call in &calls {
        out.push('\n');
        write_shim(&mut out, call);
    }
    Some(out)
}

const PRELUDE: &str = "\
// The C side of the program's foreign functions, written by the compiler.
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

void *destrier_foreign_failure(const char *message);
void *destrier_foreign_errno(int64_t code);
bool destrier_foreign_integer(int64_t word, int64_t kind, uint64_t *out, void **failure);
int64_t destrier_foreign_int_result(uint64_t bits, int64_t kind);
bool destrier_foreign_text(void *string, const char **out, void **failure);
void *destrier_foreign_string(const char *text);
void *destrier_foreign_handle_new(void *pointer, void (*release)(void *));
bool destrier_foreign_handle_pointer(void *handle, const char *name, void **out, void **failure);
void destrier_foreign_handle_close(void *handle);

";

/// A C string literal for `text`.
fn c_literal(text: &str) -> String {
    let mut out = String::from("\"");
    for byte in text.bytes() {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            32..=126 => out.push(byte as char),
            _ => write!(out, "\\{byte:03o}").expect("write to a String"),
        }
    }
    out.push('"');
    out
}

/// The function written for a call takes the arguments as Destrier keeps
/// them, then where to put a failure's message and `errno` (for calls that
/// can fail: all but a handle's `close()`), and gives the result as
/// Destrier keeps it.
fn write_shim(out: &mut String, call: &ForeignCall) {
    let name = shim_name(call);
    let result = call
        .result
        .as_ref()
        .map(|ty| passed_c(passed(ty.ty)))
        .unwrap_or("void");
    let mut parameters: Vec<String> = call
        .parameters
        .iter()
        .enumerate()
        .map(|(index, ty)| format!("{} a{index}", passed_c(passed(ty.ty))))
        .collect();
    if call.closes {
        writeln!(
            out,
            "void {name}({}) {{\n    destrier_foreign_handle_close(a0);\n}}",
            parameters.join(", ")
        )
        .expect("write to a String");
        return;
    }
    parameters.push("void **failure".to_string());
    parameters.push("int64_t *code".to_string());
    writeln!(out, "{result} {name}({}) {{", parameters.join(", ")).expect("write to a String");
    let fail = match call.result.as_ref().map(|ty| passed(ty.ty)) {
        None => "return;",
        Some(Passed::Word) => "return 0;",
        Some(Passed::Double) => "return 0.0;",
        Some(Passed::Object) => "return NULL;",
    };
    let mut arguments = Vec::new();
    for (index, ty) in call.parameters.iter().enumerate() {
        let c_type = ty.ty.c_name();
        let converted = format!("c{index}");
        match ty.ty {
            ForeignType::Float32 => writeln!(out, "    float {converted} = (float)a{index};"),
            ForeignType::Float => writeln!(out, "    double {converted} = a{index};"),
            ForeignType::Bool => writeln!(out, "    bool {converted} = a{index} != 0;"),
            ForeignType::String => writeln!(
                out,
                "    const char *{converted};\n    if (!destrier_foreign_text(a{index}, &{converted}, failure)) {{\n        {fail}\n    }}"
            ),
            ForeignType::Handle => {
                let handle = &ty.handle.as_ref().expect("handle resolved").0;
                writeln!(
                    out,
                    "    void *{converted};\n    if (!destrier_foreign_handle_pointer(a{index}, {}, &{converted}, failure)) {{\n        {fail}\n    }}",
                    c_literal(handle)
                )
            }
            // An address: the bits of an `Int`.
            ForeignType::Pointer => writeln!(
                out,
                "    uint64_t b{index};\n    if (!destrier_foreign_integer(a{index}, 7, &b{index}, failure)) {{\n        {fail}\n    }}\n    void *{converted} = (void *)(uintptr_t)b{index};"
            ),
            integer => writeln!(
                out,
                "    uint64_t b{index};\n    if (!destrier_foreign_integer(a{index}, {}, &b{index}, failure)) {{\n        {fail}\n    }}\n    {c_type} {converted} = ({c_type})b{index};",
                integer_kind(integer)
            ),
        }
        .expect("write to a String");
        arguments.push(converted);
    }
    let c_parameters: Vec<&str> = call.parameters.iter().map(|ty| ty.ty.c_name()).collect();
    let c_parameters = if c_parameters.is_empty() {
        "void".to_string()
    } else {
        c_parameters.join(", ")
    };
    let c_result = call
        .result
        .as_ref()
        .map(|ty| ty.ty.c_name())
        .unwrap_or("void");
    let invocation = format!(
        "(({c_result} (*)({c_parameters}))(void *)&{})({})",
        call.symbol,
        arguments.join(", ")
    );
    // `errno` is cleared first, so that one left by an earlier call is not
    // taken for this one's.
    out.push_str("    errno = 0;\n");
    let Some(ty) = &call.result else {
        writeln!(
            out,
            "    {invocation};\n    int error = errno;\n    if (error != 0) {{\n        *code = error;\n        *failure = destrier_foreign_errno(error);\n    }}\n}}"
        )
        .expect("write to a String");
        return;
    };
    writeln!(
        out,
        "    {c_result} result = {invocation};\n    int error = errno;"
    )
    .expect("write to a String");
    // A handle given with `errno` set is released: the call failed.
    let release = match (&ty.handle, ty.ty) {
        (Some((_, release)), ForeignType::Handle) => format!(
            "\n        if (result != NULL) {{\n            ((void (*)(void *))(void *)&{release})(result);\n        }}"
        ),
        _ => String::new(),
    };
    writeln!(
        out,
        "    if (error != 0) {{{release}\n        *code = error;\n        *failure = destrier_foreign_errno(error);\n        {fail}\n    }}"
    )
    .expect("write to a String");
    let pointer_result = matches!(
        ty.ty,
        ForeignType::String | ForeignType::Pointer | ForeignType::Handle
    );
    if pointer_result && !ty.optional {
        writeln!(
            out,
            "    if (result == NULL) {{\n        *failure = destrier_foreign_failure(\"the result is a null pointer\");\n        {fail}\n    }}"
        )
        .expect("write to a String");
    }
    let value = match ty.ty {
        ForeignType::Float32 | ForeignType::Float => "(double)result".to_string(),
        ForeignType::Bool => "result ? 1 : 0".to_string(),
        ForeignType::String => "destrier_foreign_string(result)".to_string(),
        // The address as an `Int`: 0 for a null pointer.
        ForeignType::Pointer => {
            "destrier_foreign_int_result((uint64_t)(uintptr_t)result, 7)".to_string()
        }
        ForeignType::Handle => {
            let release = &ty.handle.as_ref().expect("handle resolved").1;
            format!("destrier_foreign_handle_new(result, (void (*)(void *))(void *)&{release})")
        }
        integer => {
            let kind = integer_kind(integer);
            if kind <= 3 {
                format!("destrier_foreign_int_result((uint64_t)(int64_t)result, {kind})")
            } else {
                format!("destrier_foreign_int_result((uint64_t)result, {kind})")
            }
        }
    };
    writeln!(out, "    return {value};\n}}").expect("write to a String");
}
