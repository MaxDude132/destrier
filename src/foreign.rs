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
    for (position, field) in &call.outs {
        write!(text, "out{position}:{field},").expect("write to a String");
    }
    if !call.outs.is_empty() {
        write!(text, "{:?},", returned_field(call).map(|(field, _)| field))
            .expect("write to a String");
    }
    for ty in call.parameters.iter().chain(call.result.iter()) {
        write!(text, "{},", type_key(ty)).expect("write to a String");
    }
    if call.result.is_none() {
        text.push_str("void");
    }
    text
}

/// With `out` parameters: the field of the result struct for what the C
/// function returns, and its type; `None` when it returns nothing.
fn returned_field(call: &ForeignCall) -> Option<(usize, &ForeignTypeExpression)> {
    let structure = call.result.as_ref()?.structure.as_ref()?;
    structure
        .fields
        .iter()
        .enumerate()
        .find(|(_, (name, _))| name.name == "result")
        .map(|(index, (_, ty))| (index, ty))
}

fn type_key(ty: &ForeignTypeExpression) -> String {
    if let Some(element) = &ty.element {
        return format!("List<{}>", type_key(element));
    }
    if let Some(structure) = &ty.structure {
        let fields: Vec<String> = structure
            .fields
            .iter()
            .map(|(_, field)| type_key(field))
            .collect();
        return format!("struct{{{}}}", fields.join(","));
    }
    if let Some(callback) = &ty.callback {
        let parameters: Vec<String> = callback
            .parameters
            .iter()
            .map(|(_, parameter)| type_key(parameter))
            .collect();
        let result = callback.result.as_ref().map(type_key).unwrap_or_default();
        return format!("callback({})->{result}", parameters.join(","));
    }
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
        ForeignType::String
        | ForeignType::Handle
        | ForeignType::List
        | ForeignType::Callback
        | ForeignType::Struct => Passed::Object,
        _ => Passed::Word,
    }
}

/// What the C function written for a call takes for an argument of this
/// C type: one value, or for a struct one per field (in order), or for a
/// callback the function value and the function that calls it (written by
/// code generation: it takes the closure and the arguments, as passed, and
/// gives the result, as passed).
pub fn argument_passing(ty: &ForeignTypeExpression) -> Vec<Passed> {
    if let Some(structure) = &ty.structure {
        return structure
            .fields
            .iter()
            .map(|(_, field)| passed(field.ty))
            .collect();
    }
    if ty.callback.is_some() {
        return vec![Passed::Object, Passed::Object];
    }
    vec![passed(ty.ty)]
}

/// What the C function written for a call gives: nothing for a struct,
/// whose fields it writes, as passed, into 8-byte slots it is given.
pub fn result_passing(ty: &ForeignTypeExpression) -> Option<Passed> {
    if ty.structure.is_some() {
        None
    } else {
        Some(passed(ty.ty))
    }
}

/// The C spelling of a type in the written C code: a struct's own type.
fn c_type(ty: &ForeignTypeExpression) -> String {
    match &ty.structure {
        Some(structure) => struct_name(structure),
        None => ty.ty.c_name().to_string(),
    }
}

/// The C type written for a struct: named by its fields' types, so that
/// two blocks' structs of the same name never clash.
fn struct_name(structure: &ForeignStruct) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut key = structure.name.name.clone();
    for (_, field) in &structure.fields {
        key.push_str(field.ty.name());
        key.push(',');
    }
    for byte in key.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("struct destrier_struct_{:08x}", hash as u32)
}

/// The runtime's number for the element type of a list.
fn array_kind(ty: ForeignType) -> usize {
    match ty {
        ForeignType::Float32 => 9,
        ForeignType::Float => 10,
        ForeignType::Pointer => 11,
        integer => integer_kind(integer),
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
    // The structs, each once.
    let mut written = BTreeSet::new();
    for call in &calls {
        for ty in call.parameters.iter().chain(call.result.iter()) {
            if let Some(structure) = &ty.structure {
                let name = struct_name(structure);
                if written.insert(name.clone()) {
                    writeln!(out, "{name} {{").expect("write to a String");
                    for (index, (_, field)) in structure.fields.iter().enumerate() {
                        writeln!(out, "    {} f{index};", field.ty.c_name())
                            .expect("write to a String");
                    }
                    out.push_str("};\n");
                }
            }
        }
    }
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
void destrier_int_release(int64_t word);
int64_t destrier_foreign_int_result(uint64_t bits, int64_t kind);
bool destrier_foreign_text(void *string, const char **out, void **failure);
void *destrier_foreign_string(const char *text);
void *destrier_foreign_handle_new(void *pointer, void (*release)(void *));
bool destrier_foreign_handle_pointer(void *handle, const char *name, void **out, void **failure);
void destrier_foreign_handle_close(void *handle);
bool destrier_foreign_array(void *list, int64_t kind, void **out, void **failure);
void destrier_foreign_array_free(void *array);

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

/// The C code turning the passed value `from` of a scalar C type into the
/// C value `to` (declared here), or failing with `fail`.
fn scalar_in(out: &mut String, ty: ForeignType, from: &str, to: &str, fail: &str) {
    let c_type = ty.c_name();
    match ty {
        ForeignType::Float32 => writeln!(out, "    float {to} = (float){from};"),
        ForeignType::Float => writeln!(out, "    double {to} = {from};"),
        ForeignType::Bool => writeln!(out, "    bool {to} = {from} != 0;"),
        // An address: the bits of an `Int`.
        ForeignType::Pointer => writeln!(
            out,
            "    uint64_t {to}_bits;\n    if (!destrier_foreign_integer({from}, 7, &{to}_bits, failure)) {{\n        {fail}\n    }}\n    void *{to} = (void *)(uintptr_t){to}_bits;"
        ),
        integer => writeln!(
            out,
            "    uint64_t {to}_bits;\n    if (!destrier_foreign_integer({from}, {}, &{to}_bits, failure)) {{\n        {fail}\n    }}\n    {c_type} {to} = ({c_type}){to}_bits;",
            integer_kind(integer)
        ),
    }
    .expect("write to a String");
}

/// The passed value (a C expression) for the C value `value` of a scalar
/// type, or a `String` (copied).
fn scalar_out(ty: ForeignType, value: &str) -> String {
    match ty {
        ForeignType::Float32 | ForeignType::Float => format!("(double){value}"),
        ForeignType::Bool => format!("({value} ? 1 : 0)"),
        ForeignType::String => {
            format!("destrier_foreign_string({value} != NULL ? {value} : \"\")")
        }
        ForeignType::Pointer => {
            format!("destrier_foreign_int_result((uint64_t)(uintptr_t){value}, 7)")
        }
        integer => {
            let kind = integer_kind(integer);
            if kind <= 3 {
                format!("destrier_foreign_int_result((uint64_t)(int64_t){value}, {kind})")
            } else {
                format!("destrier_foreign_int_result((uint64_t){value}, {kind})")
            }
        }
    }
}

/// The C function a callback parameter (number `index`) of a call is given:
/// it calls the Destrier function kept for it (in thread-local slots set
/// around the call), turning C values into Destrier's and back. After the
/// function fails to give a value C can take, it gives 0 to every later
/// call and the foreign call fails.
fn write_trampoline(out: &mut String, name: &str, index: usize, callback: &ForeignCallback) {
    let slot = format!("{name}_callback{index}");
    writeln!(
        out,
        "static _Thread_local void *{slot}_closure;\nstatic _Thread_local void *{slot}_invoker;\nstatic _Thread_local void *{slot}_failure;"
    )
    .expect("write to a String");
    let result = callback
        .result
        .as_ref()
        .map(|ty| ty.ty.c_name())
        .unwrap_or("void");
    let parameters: Vec<String> = callback
        .parameters
        .iter()
        .enumerate()
        .map(|(number, (_, ty))| format!("{} p{number}", ty.ty.c_name()))
        .collect();
    let parameters = if parameters.is_empty() {
        "void".to_string()
    } else {
        parameters.join(", ")
    };
    writeln!(out, "static {result} {slot}({parameters}) {{").expect("write to a String");
    let nothing = if callback.result.is_some() {
        format!("return ({result})0;")
    } else {
        "return;".to_string()
    };
    writeln!(
        out,
        "    if ({slot}_failure != NULL) {{\n        {nothing}\n    }}"
    )
    .expect("write to a String");
    let mut passed_types = vec!["void *".to_string()];
    let mut passed_values = vec![format!("{slot}_closure")];
    for (number, (_, ty)) in callback.parameters.iter().enumerate() {
        passed_types.push(passed_c(passed(ty.ty)).to_string());
        passed_values.push(scalar_out(ty.ty, &format!("p{number}")));
    }
    let returned = callback
        .result
        .as_ref()
        .map(|ty| passed_c(passed(ty.ty)))
        .unwrap_or("void");
    let invocation = format!(
        "(({returned} (*)({}))({slot}_invoker))({})",
        passed_types.join(", "),
        passed_values.join(", ")
    );
    let Some(ty) = &callback.result else {
        writeln!(out, "    {invocation};\n}}").expect("write to a String");
        return;
    };
    writeln!(out, "    {returned} r = {invocation};").expect("write to a String");
    match ty.ty {
        ForeignType::Float32 => writeln!(out, "    return (float)r;\n}}"),
        ForeignType::Float => writeln!(out, "    return r;\n}}"),
        ForeignType::Bool => writeln!(out, "    return r != 0;\n}}"),
        scalar => {
            let kind = if scalar == ForeignType::Pointer {
                7
            } else {
                integer_kind(scalar)
            };
            writeln!(
                out,
                "    uint64_t bits;\n    void *failure = NULL;\n    bool fits = destrier_foreign_integer(r, {kind}, &bits, &failure);\n    destrier_int_release(r);\n    if (!fits) {{\n        {slot}_failure = failure;\n        {nothing}\n    }}\n    return ({result})(uintptr_t)bits;\n}}"
            )
        }
    }
    .expect("write to a String");
}

/// The function written for a call takes the arguments as Destrier keeps
/// them ([`argument_passing`]), then, for a struct result, where to put its
/// fields, then where to put a failure's message and `errno` (for calls
/// that can fail: all but a handle's `close()`), and gives the result as
/// Destrier keeps it.
fn write_shim(out: &mut String, call: &ForeignCall) {
    let name = shim_name(call);
    for (index, ty) in call.parameters.iter().enumerate() {
        if let Some(callback) = &ty.callback {
            write_trampoline(out, &name, index, callback);
        }
    }
    let result = call
        .result
        .as_ref()
        .and_then(result_passing)
        .map(passed_c)
        .unwrap_or("void");
    let mut parameters: Vec<String> = Vec::new();
    for (index, ty) in call.parameters.iter().enumerate() {
        let passing = argument_passing(ty);
        if ty.structure.is_some() {
            for (field, passed) in passing.iter().enumerate() {
                parameters.push(format!("{} a{index}_{field}", passed_c(*passed)));
            }
        } else if ty.callback.is_some() {
            parameters.push(format!("void *a{index}_closure"));
            parameters.push(format!("void *a{index}_invoker"));
        } else {
            parameters.push(format!("{} a{index}", passed_c(passing[0])));
        }
    }
    if call.closes {
        writeln!(
            out,
            "void {name}({}) {{\n    destrier_foreign_handle_close(a0);\n}}",
            parameters.join(", ")
        )
        .expect("write to a String");
        return;
    }
    let struct_result = call.result.as_ref().and_then(|ty| ty.structure.clone());
    if struct_result.is_some() {
        parameters.push("void *fields".to_string());
    }
    parameters.push("void **failure".to_string());
    parameters.push("int64_t *code".to_string());
    writeln!(out, "{result} {name}({}) {{", parameters.join(", ")).expect("write to a String");
    let fail = match call.result.as_ref().and_then(result_passing) {
        None => "return;",
        Some(Passed::Word) => "return 0;",
        Some(Passed::Double) => "return 0.0;",
        Some(Passed::Object) => "return NULL;",
    };
    let mut arguments = Vec::new();
    // Lists are copied last, so that a failure before frees what was
    // copied (`free_lists`).
    let mut lists: Vec<usize> = Vec::new();
    for (index, ty) in call.parameters.iter().enumerate() {
        let converted = format!("c{index}");
        if let Some(structure) = &ty.structure {
            writeln!(out, "    {} {converted};", struct_name(structure))
                .expect("write to a String");
            for (field, (_, field_ty)) in structure.fields.iter().enumerate() {
                scalar_in(
                    out,
                    field_ty.ty,
                    &format!("a{index}_{field}"),
                    &format!("{converted}_{field}"),
                    fail,
                );
                writeln!(out, "    {converted}.f{field} = {converted}_{field};")
                    .expect("write to a String");
            }
        } else if ty.element.is_some() {
            lists.push(index);
        } else if ty.callback.is_some() {
            writeln!(
                out,
                "    void *{converted} = (void *){name}_callback{index};"
            )
            .expect("write to a String");
        } else {
            match ty.ty {
                ForeignType::String => writeln!(
                    out,
                    "    const char *{converted};\n    if (!destrier_foreign_text(a{index}, &{converted}, failure)) {{\n        {fail}\n    }}"
                )
                .expect("write to a String"),
                ForeignType::Handle => {
                    let handle = &ty.handle.as_ref().expect("handle resolved").0;
                    writeln!(
                        out,
                        "    void *{converted};\n    if (!destrier_foreign_handle_pointer(a{index}, {}, &{converted}, failure)) {{\n        {fail}\n    }}",
                        c_literal(handle)
                    )
                    .expect("write to a String")
                }
                scalar => scalar_in(out, scalar, &format!("a{index}"), &converted, fail),
            }
        }
        arguments.push(converted);
    }
    let free_lists = |copied: &[usize]| -> String {
        copied
            .iter()
            .map(|index| format!("destrier_foreign_array_free(c{index}); "))
            .collect()
    };
    for (position, index) in lists.iter().enumerate() {
        let element = call.parameters[*index].element.as_ref().expect("a list");
        writeln!(
            out,
            "    void *c{index};\n    if (!destrier_foreign_array(a{index}, {}, &c{index}, failure)) {{\n        {}{fail}\n    }}",
            array_kind(element.ty),
            free_lists(&lists[..position])
        )
        .expect("write to a String");
    }
    // The callbacks' Destrier functions, kept around the call (a callback
    // may call foreign functions again).
    let callbacks: Vec<usize> = call
        .parameters
        .iter()
        .enumerate()
        .filter(|(_, ty)| ty.callback.is_some())
        .map(|(index, _)| index)
        .collect();
    for index in &callbacks {
        let slot = format!("{name}_callback{index}");
        writeln!(
            out,
            "    void *saved{index}_closure = {slot}_closure;\n    void *saved{index}_invoker = {slot}_invoker;\n    void *saved{index}_failure = {slot}_failure;\n    {slot}_closure = a{index}_closure;\n    {slot}_invoker = a{index}_invoker;\n    {slot}_failure = NULL;"
        )
        .expect("write to a String");
    }
    let mut c_parameters: Vec<String> = call.parameters.iter().map(c_type).collect();
    // What C writes: each a variable here, whose address it is given.
    if let Some(structure) = struct_result.as_ref().filter(|_| !call.outs.is_empty()) {
        for (position, field) in &call.outs {
            let c_name = structure.fields[*field].1.ty.c_name();
            writeln!(out, "    {c_name} out{field} = 0;").expect("write to a String");
            c_parameters.insert(*position, format!("{c_name} *"));
            arguments.insert(*position, format!("&out{field}"));
        }
    }
    let c_parameters = if c_parameters.is_empty() {
        "void".to_string()
    } else {
        c_parameters.join(", ")
    };
    let c_result = if call.outs.is_empty() {
        call.result.as_ref()
    } else {
        returned_field(call).map(|(_, ty)| ty)
    }
    .map(c_type);
    let returns = c_result.is_some();
    let c_result = c_result.unwrap_or_else(|| "void".to_string());
    let invocation = format!(
        "(({c_result} (*)({c_parameters}))(void *)&{})({})",
        call.symbol,
        arguments.join(", ")
    );
    // `errno` is cleared first, so that one left by an earlier call is not
    // taken for this one's.
    out.push_str("    errno = 0;\n");
    if returns {
        writeln!(out, "    {c_result} result = {invocation};").expect("write to a String");
    } else {
        writeln!(out, "    {invocation};").expect("write to a String");
    }
    out.push_str("    int error = errno;\n");
    if !lists.is_empty() {
        writeln!(out, "    {}", free_lists(&lists).trim_end()).expect("write to a String");
    }
    for index in &callbacks {
        let slot = format!("{name}_callback{index}");
        writeln!(
            out,
            "    void *failed{index} = {slot}_failure;\n    {slot}_closure = saved{index}_closure;\n    {slot}_invoker = saved{index}_invoker;\n    {slot}_failure = saved{index}_failure;\n    if (failed{index} != NULL) {{\n        *failure = failed{index};\n        {fail}\n    }}"
        )
        .expect("write to a String");
    }
    let Some(ty) = &call.result else {
        writeln!(
            out,
            "    if (error != 0) {{\n        *code = error;\n        *failure = destrier_foreign_errno(error);\n    }}\n}}"
        )
        .expect("write to a String");
        return;
    };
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
    if let Some(structure) = struct_result {
        // Each field into its 8-byte slot, as passed.
        for (field, (_, field_ty)) in structure.fields.iter().enumerate() {
            let given = if call.outs.is_empty() {
                format!("result.f{field}")
            } else if call.outs.iter().any(|(_, out)| *out == field) {
                format!("out{field}")
            } else {
                "result".to_string()
            };
            let value = scalar_out(field_ty.ty, &given);
            let slot_type = passed_c(passed(field_ty.ty));
            writeln!(out, "    (({slot_type} *)fields)[{field}] = {value};")
                .expect("write to a String");
        }
        out.push_str("}\n");
        return;
    }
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
        ForeignType::String => "destrier_foreign_string(result)".to_string(),
        ForeignType::Handle => {
            let release = &ty.handle.as_ref().expect("handle resolved").1;
            format!("destrier_foreign_handle_new(result, (void (*)(void *))(void *)&{release})")
        }
        scalar => scalar_out(scalar, "result"),
    };
    writeln!(out, "    return {value};\n}}").expect("write to a String");
}
