//! Programs made of several files.
//!
//! `from geometry.shapes import Circle, area` brings the declarations
//! `Circle` and `area` of the file `geometry/shapes.dst` into the importing
//! file. Module paths are found from the folder of the entry script (the file
//! given to `dst`), so a file has the same module path wherever it is
//! imported from.
//!
//! The loader reads the entry script and every file it imports, directly or
//! not, each once. Imported files may only declare things. Then it merges
//! them into one [`Program`]: every declaration of an imported file is
//! renamed to its full name, `geometry.shapes.area`, and every use of an
//! imported name is rewritten to that full name, so that later phases see a
//! single program whose names never clash. Names in the entry script keep
//! their own names.
//!
//! A declaration written `private` cannot be imported. Imports may form
//! cycles: files only declare things, so their order does not matter.

use crate::diagnostic::Diagnostic;
use crate::packages::Packages;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::{HashMap, HashSet};
use crate::syntax::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Declarations every program has, written in Destrier. They keep their
/// plain names, like the entry script's.
pub const BUILT_IN: &str = "class Pair<A, B> {\n    first: A\n    second: B\n}\n\
class Pointer {\n    address: Int\n\n    fun equals(other: Pointer) -> Bool {\n        self.address == other.address\n    }\n}\n\
class ForeignError {\n    function: String\n    message: String\n    code: Int\n\n    fun to_string() -> String {\n        \"{self.function}: {self.message}\"\n    }\n}\n\
class TextError {\n    position: Int\n\n    fun to_string() -> String {\n        \"not UTF-8 text at byte {self.position}\"\n    }\n}\n";

/// The name shown for the file of built-in declarations.
pub const BUILT_IN_FILE: &str = "<built-in>";

/// The names `BUILT_IN` declares, left out of summaries and outlines.
pub const BUILT_IN_NAMES: [&str; 4] = ["Pair", "Pointer", "ForeignError", "TextError"];

/// The library modules written in Destrier, imported by name like a project's
/// own files (`from path import join`) when the project has no file of that
/// name.
const LIBRARY: [(&str, &str); 42] = [
    ("admin", include_str!("../library/admin.dst")),
    ("bignum", include_str!("../library/bignum.dst")),
    ("browser", include_str!("../library/browser.dst")),
    ("charts", include_str!("../library/charts.dst")),
    ("cli", include_str!("../library/cli.dst")),
    ("csv", include_str!("../library/csv.dst")),
    ("decimal", include_str!("../library/decimal.dst")),
    ("device", include_str!("../library/device.dst")),
    ("files", include_str!("../library/files.dst")),
    ("graphics", include_str!("../library/graphics.dst")),
    ("hashing", include_str!("../library/hashing.dst")),
    (
        "authentication",
        include_str!("../library/authentication.dst"),
    ),
    ("html", include_str!("../library/html.dst")),
    ("http", include_str!("../library/http.dst")),
    ("i18n", include_str!("../library/i18n.dst")),
    ("images", include_str!("../library/images.dst")),
    ("json", include_str!("../library/json.dst")),
    ("log", include_str!("../library/log.dst")),
    ("mail", include_str!("../library/mail.dst")),
    ("metrics", include_str!("../library/metrics.dst")),
    ("midi", include_str!("../library/midi.dst")),
    ("network", include_str!("../library/network.dst")),
    ("oauth", include_str!("../library/oauth.dst")),
    ("path", include_str!("../library/path.dst")),
    ("push", include_str!("../library/push.dst")),
    ("random", include_str!("../library/random.dst")),
    ("redis", include_str!("../library/redis.dst")),
    ("regex", include_str!("../library/regex.dst")),
    ("security", include_str!("../library/security.dst")),
    ("server", include_str!("../library/server.dst")),
    ("sound", include_str!("../library/sound.dst")),
    ("sql", include_str!("../library/sql.dst")),
    ("storage", include_str!("../library/storage.dst")),
    ("system", include_str!("../library/system.dst")),
    ("time", include_str!("../library/time.dst")),
    ("toml", include_str!("../library/toml.dst")),
    ("trace", include_str!("../library/trace.dst")),
    ("ui", include_str!("../library/ui.dst")),
    ("uuid", include_str!("../library/uuid.dst")),
    ("updates", include_str!("../library/updates.dst")),
    ("validation", include_str!("../library/validation.dst")),
    ("zip", include_str!("../library/zip.dst")),
];

/// Functions of library modules that the compiler provides itself, by
/// module, and whether they are private to the module (used by its Destrier
/// code only).
const COMPILER_FUNCTIONS: [(&str, &[&str], bool); 38] = [
    (crate::stores::MODULE, &crate::stores::FUNCTIONS, true),
    (crate::redis::MODULE, &crate::redis::FUNCTIONS, true),
    (
        "browser",
        &[
            "browser_next",
            "browser_fetch",
            "url_escape",
            "url_unescape",
        ],
        true,
    ),
    (
        "graphics",
        &[
            "graphics_run",
            "graphics_next",
            "graphics_images",
            "graphics_requests",
            "graphics_pick",
            "graphics_measure",
            "graphics_frame",
        ],
        true,
    ),
    ("graphics", &["asset"], false),
    ("ui", &["ui_target", "ui_kept"], true),
    (
        "device",
        &[
            "work_apart",
            "work_pack",
            "work_unpack",
            "work_give",
            "work_take",
        ],
        true,
    ),
    (
        "sound",
        &[
            "sound_kind",
            "sound_run",
            "sound_wait",
            "sound_ready",
            "sound_record",
            "sound_encode",
            "sound_encode_wav",
            "sound_shape",
        ],
        true,
    ),
    (
        "http",
        &[
            "http_read",
            "http_write",
            "http_open",
            "http_close",
            "client_read",
            "client_write",
            "http_stream",
            "http_head",
            "http_download",
            "piece_lines",
            "url_escape",
            "socket_run",
            "socket_messages",
        ],
        true,
    ),
    (
        "sql",
        &[
            "sql_run",
            "sql_version",
            "sql_int",
            "sql_float",
            "sql_text",
            "sql_places",
            "sql_numbered",
        ],
        true,
    ),
    ("sql", &crate::sql::BATCH_FUNCTIONS, true),
    (
        "server",
        &[
            "url_unescape",
            "server_run",
            "server_publish",
            "server_stream",
            "server_fields",
            "server_request_text",
            "server_request_connection",
            "server_request_body",
            "server_request_headers",
            "server_request_query",
            "server_request_attributes",
            "server_reply",
            "server_route",
            "server_state",
            "bytes_text",
        ],
        true,
    ),
    ("json", &["to_json"], false),
    (
        "json",
        &[
            "code_of",
            "character_of",
            "json_quoted",
            "json_quoted_onto",
            "json_tokens",
            "json_build",
            "json_decode",
            "json_token_position",
        ],
        true,
    ),
    ("files", &FILE_FUNCTIONS, false),
    (
        "files",
        &[
            "temporary_folder_path",
            "file_facts",
            "file_mode",
            "file_part",
            "piece_lines",
        ],
        true,
    ),
    ("system", &SYSTEM_FUNCTIONS, false),
    (
        "system",
        &[
            "process_run",
            "process_start",
            "process_control",
            "process_lines",
            "measured",
            "input_bytes",
            "output_bytes",
            "system_fact",
        ],
        true,
    ),
    ("updates", &["update_run", "security_run"], true),
    (
        "network",
        &["network_run", "network_coming", "network_serve"],
        true,
    ),
    ("random", &["system_seed"], true),
    ("regex", &["regex_run", "regex_error", "regex_names"], true),
    ("security", &["security_run"], true),
    ("storage", &["security_run", "bytes_text"], true),
    ("oauth", &["security_run"], true),
    ("push", &["security_run"], true),
    ("hashing", &["hash_run"], true),
    ("images", &["image_run"], true),
    ("zip", &["zip_run"], true),
    ("html", &["html_run"], true),
    ("authentication", &["url_escape"], true),
    ("uuid", &["security_run"], true),
    ("mail", &["mail_run"], true),
    ("metrics", &["metrics_run"], true),
    ("trace", &["trace_span", "trace_id"], true),
    ("log", &["log_run"], true),
    ("time", &["now"], false),
    (
        "time",
        &["local_zone", "zone_data", "pause", "first_finished"],
        true,
    ),
];

/// The names of the library modules, for completion in imports.
pub fn library_names() -> Vec<&'static str> {
    let mut names: Vec<&str> = LIBRARY.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    names
}

/// The functions a library module offers that the compiler provides
/// itself (`files.read_file`), leaving out those private to the module.
pub fn compiler_functions(module: &str) -> Vec<&'static str> {
    COMPILER_FUNCTIONS
        .iter()
        .filter(|(owner, _, private)| *owner == module && !private)
        .flat_map(|(_, functions, _)| functions.iter().copied())
        .collect()
}

/// Whether a full name (`json.Json`, `time.Date.of`) belongs to a library
/// module.
pub fn is_library_name(name: &str) -> bool {
    LIBRARY.iter().any(|(module, _)| {
        name.strip_prefix(module)
            .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// The library modules that draw an interface: big, and run once per frame,
/// event or page rather than in a program's own loops. Their code is
/// compiled to be small, which builds much faster: statements are not split
/// for the thread pool (`codegen/split.rs`) and references are counted by a
/// call (`codegen/inline.rs`).
const INTERFACE: [&str; 6] = ["ui", "charts", "graphics", "browser", "device", "admin"];

/// The other library modules a program is built around rather than calls in
/// its loops: big, the same after each edit, and optimized apart from the
/// program's own code, as the interface modules are (`sides.rs`).
const SERVICES: [&str; 9] = [
    "server", "sql", "http", "storage", "mail", "oauth", "log", "redis", "push",
];

/// Whether a full name belongs to a module optimized apart from the
/// program's own code: [`INTERFACE`] or [`SERVICES`].
pub fn is_framework_name(name: &str) -> bool {
    is_interface_name(name)
        || name
            .split_once('.')
            .is_some_and(|(module, _)| SERVICES.contains(&module))
}

/// Whether a full name (`ui.lower`, `browser.Html`) belongs to a library
/// module that draws an interface ([`INTERFACE`]).
pub fn is_interface_name(name: &str) -> bool {
    INTERFACE.iter().any(|module| {
        name.strip_prefix(module)
            .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// Whether a full name belongs to a library module whose code runs once per
/// request or statement (`sql.rows`, `server.App.route`) or per widget, in
/// steps far too short for another thread.
pub fn is_short_steps_name(name: &str) -> bool {
    is_interface_name(name) || name.starts_with("sql.") || name.starts_with("server.")
}

/// The source of a library module.
pub fn library_module(name: &str) -> Option<&'static str> {
    LIBRARY
        .iter()
        .find(|(module, _)| *module == name)
        .map(|(_, text)| *text)
}

/// The functions of the built-in `files` module. They are part of the
/// compiler, which orders their effects by path; importing one gives its
/// full name, `files.read_file`.
pub const FILE_FUNCTIONS: [&str; 11] = [
    "read_file",
    "read_bytes",
    "write_file",
    "append_file",
    "delete_file",
    "file_exists",
    "list_folder",
    "create_folder",
    "delete_folder",
    "copy_file",
    "move_file",
];

/// The functions of the built-in `system` module: the program's
/// command-line arguments and its environment variables.
pub const SYSTEM_FUNCTIONS: [&str; 3] = ["arguments", "environment", "exit"];

/// The built-in function a name in the merged program stands for, by its
/// short name: `print`, `eprint`, `read_line` and `panic` are always there; the file
/// functions come from `files`.
pub fn built_in_function(name: &str) -> Option<&'static str> {
    if let Some((module, short)) = name.rsplit_once('.') {
        return COMPILER_FUNCTIONS
            .iter()
            .filter(|(owner, _, _)| *owner == module)
            .flat_map(|(_, functions, _)| functions.iter().copied())
            .find(|function| *function == short);
    }
    [
        "print",
        "eprint",
        "read_line",
        "panic",
        "expect",
        crate::expect::COMPARED,
        crate::equality::ORDER,
    ]
    .into_iter()
    .find(|function| *function == name)
}

/// The hidden field of a handle's class, holding the runtime's object for
/// its pointer. No program can write a name starting with `#`.
pub const HANDLE_FIELD: &str = "#resource";

/// Turns each function of a `foreign` block into a plain function, taking
/// and giving the Destrier types of its C types, whose body is the call of
/// the C function ([`ExpressionKind::Foreign`]), and each handle into a
/// class with a `close()` method.
fn expand_foreign(program: &mut Program) {
    if !program
        .items
        .iter()
        .any(|item| matches!(item, Item::Foreign(_)))
    {
        return;
    }
    let items = std::mem::take(&mut program.items);
    for item in items {
        let Item::Foreign(foreign) = item else {
            program.items.push(item);
            continue;
        };
        for handle in &foreign.handles {
            program
                .items
                .push(Item::Class(handle_class(&foreign.library, handle)));
        }
        for declared in &foreign.structs {
            program.items.push(Item::Class(struct_class(declared)));
        }
        for function in foreign.functions {
            program
                .items
                .push(Item::Function(foreign_function(&foreign.library, function)));
        }
    }
}

fn named_type(name: &str, span: Span) -> TypeExpression {
    TypeExpression {
        kind: TypeKind::Named {
            name: Identifier {
                name: name.to_string(),
                span,
            },
            arguments: Vec::new(),
        },
        span,
    }
}

/// Whether a foreign block's library is a file (`"./native/blur.c"`,
/// `"lib/libx.a"`) rather than a library name (`"m"`).
pub fn is_library_path(library: &str) -> bool {
    library.contains('/')
        || [".c", ".a", ".so", ".dylib", ".o", ".dll", ".lib"]
            .iter()
            .any(|extension| library.ends_with(extension))
}

/// Makes the file a foreign block names relative to the file declaring it.
fn resolve_foreign_paths(items: &mut [Item], sources: &SourceMap) {
    for item in items {
        let functions: Vec<&mut Function> = match item {
            Item::Function(function) => vec![function],
            Item::Class(class) => class.methods.iter_mut().collect(),
            _ => continue,
        };
        for function in functions {
            let [Statement::Expression(expression)] = function.body.statements.as_mut_slice()
            else {
                continue;
            };
            let span = expression.span;
            let ExpressionKind::Foreign(call) = &mut expression.kind else {
                continue;
            };
            if !is_library_path(&call.library) || Path::new(&call.library).is_absolute() {
                continue;
            }
            let file = Path::new(&sources.file(span.start).name);
            let folder = file.parent().unwrap_or(Path::new(""));
            let joined = folder.join(&call.library);
            let resolved = std::fs::canonicalize(&joined).unwrap_or(joined);
            call.library = crate::source::shown_path(&resolved);
        }
    }
}

/// `class Name { field: Type ... }` for a struct: its fields, of the
/// Destrier types of their C types.
fn struct_class(declared: &ForeignStruct) -> Class {
    Class {
        name: declared.name.clone(),
        type_parameters: Vec::new(),
        fields: declared
            .fields
            .iter()
            .map(|(name, ty)| Field {
                name: name.clone(),
                type_expression: foreign_type_expression(ty),
                exposed: false,
                default: None,
            })
            .collect(),
        methods: Vec::new(),
        span: declared.span,
    }
}

/// The Destrier type a C type is seen as.
pub fn foreign_type_expression(ty: &ForeignTypeExpression) -> TypeExpression {
    if let Some(element) = &ty.element {
        return TypeExpression {
            kind: TypeKind::Named {
                name: Identifier {
                    name: "List".to_string(),
                    span: ty.span,
                },
                arguments: vec![foreign_type_expression(element)],
            },
            span: ty.span,
        };
    }
    if let Some(structure) = &ty.structure {
        return named_type(&structure.name.name, ty.span);
    }
    if let Some(callback) = &ty.callback {
        // A function of the Destrier types of its C types.
        return TypeExpression {
            kind: TypeKind::Function {
                parameters: callback
                    .parameters
                    .iter()
                    .map(|(_, parameter)| FunctionTypeParameter {
                        name: None,
                        type_expression: foreign_type_expression(parameter),
                    })
                    .collect(),
                return_type: Box::new(match &callback.result {
                    Some(result) => foreign_type_expression(result),
                    None => TypeExpression {
                        kind: TypeKind::Unit,
                        span: ty.span,
                    },
                }),
            },
            span: ty.span,
        };
    }
    let name = match (ty.ty, &ty.handle) {
        (ForeignType::Handle, Some((name, _))) => name.as_str(),
        (ForeignType::Float32 | ForeignType::Float, _) => "Float",
        (ForeignType::Bool, _) => "Bool",
        (ForeignType::String, _) => "String",
        (ForeignType::Pointer | ForeignType::Handle, _) => "Pointer",
        _ => "Int",
    };
    let named = named_type(name, ty.span);
    if ty.optional {
        TypeExpression {
            kind: TypeKind::Optional(Box::new(named)),
            span: ty.span,
        }
    } else {
        named
    }
}

/// `class Name { #resource: String; fun close() { release } }` for a handle.
fn handle_class(library: &str, handle: &ForeignHandle) -> Class {
    let span = handle.span;
    let mut ty = ForeignTypeExpression::plain(ForeignType::Handle, span);
    ty.handle = Some((handle.name.name.clone(), handle.release.clone()));
    let call = ForeignCall {
        library: library.to_string(),
        symbol: handle.release.clone(),
        parameters: vec![ty],
        outs: Vec::new(),
        result: None,
        arguments: vec![Expression {
            kind: ExpressionKind::SelfValue,
            span,
        }],
        closes: true,
        pure: false,
    };
    let close = Function {
        name: Identifier {
            name: "close".to_string(),
            span: handle.name.span,
        },
        type_parameters: Vec::new(),
        parameters: vec![Parameter::SelfParameter(span)],
        return_type: None,
        body: Block {
            statements: vec![Statement::Expression(Expression {
                kind: ExpressionKind::Foreign(Box::new(call)),
                span,
            })],
            span,
        },
        span,
    };
    Class {
        name: handle.name.clone(),
        type_parameters: Vec::new(),
        fields: vec![Field {
            name: Identifier {
                name: HANDLE_FIELD.to_string(),
                span,
            },
            type_expression: named_type("String", span),
            exposed: false,
            default: None,
        }],
        methods: vec![close],
        span,
    }
}

/// `T ! ForeignError`: every call of a C function can fail.
fn fallible_foreign(success: Option<TypeExpression>, span: Span) -> TypeExpression {
    let success = success.unwrap_or(TypeExpression {
        kind: TypeKind::Unit,
        span,
    });
    TypeExpression {
        kind: TypeKind::Fallible {
            success: Box::new(success),
            error: Box::new(named_type("ForeignError", span)),
        },
        span,
    }
}

fn foreign_function(library: &str, function: ForeignFunction) -> Function {
    let span = function.span;
    let arguments = function
        .parameters
        .iter()
        .filter(|(_, ty)| !ty.out)
        .map(|(name, _)| Expression {
            kind: ExpressionKind::Name(name.name.clone()),
            span: name.span,
        })
        .collect();
    // Where each `out` parameter comes, and the field it is given in.
    let given = function
        .result
        .as_ref()
        .and_then(|result| result.structure.as_ref());
    let outs = function
        .parameters
        .iter()
        .enumerate()
        .filter(|(_, (_, ty))| ty.out)
        .filter_map(|(position, (name, _))| {
            let field = given?
                .fields
                .iter()
                .position(|(field, _)| field.name == name.name)?;
            Some((position, field))
        })
        .collect();
    let call = ForeignCall {
        library: library.to_string(),
        symbol: function
            .symbol
            .clone()
            .unwrap_or_else(|| function.name.name.clone()),
        parameters: function
            .parameters
            .iter()
            .filter(|(_, ty)| !ty.out)
            .map(|(_, ty)| ty.clone())
            .collect(),
        outs,
        result: function.result.clone(),
        arguments,
        closes: false,
        pure: function.pure,
    };
    let body = Block {
        statements: vec![Statement::Expression(Expression {
            kind: ExpressionKind::Foreign(Box::new(call)),
            span,
        })],
        span,
    };
    Function {
        parameters: function
            .parameters
            .iter()
            .filter(|(_, ty)| !ty.out)
            .map(|(name, ty)| Parameter::Named {
                name: name.clone(),
                type_expression: foreign_type_expression(ty),
                default: None,
            })
            .collect(),
        return_type: Some(fallible_foreign(
            function.result.as_ref().map(foreign_type_expression),
            span,
        )),
        name: function.name,
        type_parameters: Vec::new(),
        body,
        span,
    }
}

/// Turns each top-level `name = Server(...)` or `name = Router(...)` of a
/// file that imports `Server` or `Router` from the `server` module (and
/// `name = Page(...)`, with `Page` from `browser`) into an
/// [`Item::App`]: a declaration, which any file may have and import.
fn make_apps(program: &mut Program) {
    let mut imported = Vec::new();
    for item in &program.items {
        let Item::Import(import) = item else { continue };
        if import.level != 0 || import.path.len() != 1 {
            continue;
        }
        let module = import.path[0].name.as_str();
        for name in &import.names {
            let kind = match (module, name.name.as_str()) {
                ("server", "Server") => AppKind::Server,
                ("server", "Router") => AppKind::Router,
                ("browser", "Page") | ("ui", "App") => AppKind::Page,
                ("admin", "Admin") => AppKind::Admin,
                _ => continue,
            };
            imported.push((name.bound().0.to_string(), kind));
        }
    }
    if imported.is_empty() {
        return;
    }
    for item in &mut program.items {
        let Item::Statement(Statement::Binding {
            name,
            type_expression: None,
            value,
            span,
        }) = item
        else {
            continue;
        };
        let ExpressionKind::Call { callee, arguments } = &value.kind else {
            continue;
        };
        let ExpressionKind::Name(called) = &callee.kind else {
            continue;
        };
        let Some(kind) = imported
            .iter()
            .find(|(bound, _)| bound == called)
            .map(|(_, kind)| *kind)
        else {
            continue;
        };
        *item = Item::App(App {
            name: name.clone(),
            kind,
            callee: (**callee).clone(),
            arguments: arguments.clone(),
            span: *span,
        });
    }
}

thread_local! {
    /// Whether the program being loaded may import the web layer under
    /// widgets: the admin's page, which the compiler writes.
    static WEB_LAYER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `load` with the web layer under widgets importable (for a program
/// the compiler writes itself, such as the admin's page).
pub fn with_web_layer<T>(load: impl FnOnce() -> T) -> T {
    WEB_LAYER.with(|allowed| allowed.set(true));
    let result = load();
    WEB_LAYER.with(|allowed| allowed.set(false));
    result
}

/// The extension of Destrier files.
pub const EXTENSION: &str = "dst";

/// The entry script and every file it imports, merged into one program.
pub struct Loaded {
    pub program: Program,
    pub sources: SourceMap,
    /// Every import of a library module, by the module's name, with the
    /// import's span: the browser build refuses some of them.
    pub library_imports: Vec<(String, Span)>,
    /// Whether a file of the program imports the `App` of `graphics`, itself
    /// or through another file.
    pub graphics_app: bool,
}

/// What a module imports and so passes on to its users (spec item 251):
/// the module that declares the name, the name it declares, and where. A
/// module passes on every name it imports, under the name it binds it to,
/// except those of a `private from ... import`; a library module passes on
/// only what it imports from other library modules. Followed through
/// several modules; `seen` stops a cycle.
fn passed_on<'a>(
    module: &'a Module,
    name: &str,
    modules: &'a [Module],
    index_of: &HashMap<String, usize>,
    packages: &crate::packages::Packages,
    seen: &mut Vec<String>,
) -> Option<(&'a Module, String, Span)> {
    if seen.contains(&module.name) {
        return None;
    }
    seen.push(module.name.clone());
    let library = library_module(&module.name).is_some();
    module.program.items.iter().find_map(|item| {
        let Item::Import(import) = item else {
            return None;
        };
        if import.private {
            return None;
        }
        let imported = import.names.iter().find(|each| each.bound().0 == name)?;
        let target = module_name(&module.name, import, packages).ok()?;
        if library && library_module(&target).is_none() {
            return None;
        }
        let from = modules.get(*index_of.get(&target)?)?;
        if from.private.contains(&imported.name) {
            return None;
        }
        match from.declared.get(&imported.name) {
            Some(&declared) => Some((from, imported.name.clone(), declared)),
            None => passed_on(from, &imported.name, modules, index_of, packages, seen),
        }
    })
}

struct Module {
    /// `geometry.shapes`; empty for the entry script.
    name: String,
    program: Program,
    /// Its top-level names (`area`, `Circle`, `Shape`), with where each is
    /// declared.
    declared: HashMap<String, Span>,
    private: HashSet<String>,
    /// Where its `foreign` blocks are: a package needs `allow = ["foreign"]`.
    foreign: Vec<Span>,
    /// For a file whose names stay as they are, what comes before those
    /// that are also names of the language: its `read_line` is `main.read_line`
    /// in the merged program, whose library modules use the built-in one.
    stem: String,
}

/// Loads the program whose entry script is `path`, holding `text`. On
/// failure, returns the errors with the files read so far, to render them.
pub fn load(path: &str, text: String) -> Result<Loaded, (Vec<Diagnostic>, SourceMap)> {
    // `hello.dst` has an empty parent, which stands for the current folder.
    let root = Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    load_with(path, text, &root, &|file| std::fs::read_to_string(file))
}

/// Like [`load`], with module paths found from `root` instead of the
/// entry script's folder, and files read through `read`. The language
/// server uses it to check any file of a project, with the text of the
/// files open in the editor. An entry script below `root` gets its module
/// name (`geometry.shapes`), so that relative imports and imports of
/// itself work.
pub fn load_with(
    path: &str,
    text: String,
    root: &Path,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
) -> Result<Loaded, (Vec<Diagnostic>, SourceMap)> {
    load_options(path, text, root, read, false)
}

/// Loads the test program `dst test` writes (spec item 148): `text`
/// imports the `@test` functions of the project's files, private ones
/// included, and calls the one its argument names. The statements of the
/// files it imports, which may be scripts of their own, are left out.
pub fn load_tests(
    path: &str,
    text: String,
    root: &Path,
) -> Result<Loaded, (Vec<Diagnostic>, SourceMap)> {
    load_options(
        path,
        text,
        root,
        &|file| std::fs::read_to_string(file),
        true,
    )
}

fn load_options(
    path: &str,
    text: String,
    root: &Path,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
    testing: bool,
) -> Result<Loaded, (Vec<Diagnostic>, SourceMap)> {
    let text = crate::source::plain_lines(text);
    let read = &|file: &Path| read(file).map(crate::source::plain_lines);
    let root = root.to_path_buf();
    let entry_path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let entry_name = entry_module_name(&root, Path::new(path));
    let (program, mut diagnostics) = parser::parse_program_at(&text, 0);
    let mut sources = SourceMap::single(SourceFile::new(path, text));
    let packages = match crate::packages::resolve(&root, &mut sources) {
        Ok(packages) => packages,
        Err(mut problems) => {
            diagnostics.append(&mut problems);
            return Err((diagnostics, sources));
        }
    };
    let mut modules = vec![Module::new(entry_name.clone(), program)];
    modules[0].stem = entry_stem(path);
    let mut index_of: HashMap<String, usize> = HashMap::default();
    index_of.insert(entry_name, 0);

    // Read every imported file, breadth first, and the migrations of each
    // database declared along the way.
    let mut migration_files: Vec<MigrationModule> = Vec::new();
    let mut next = 0;
    loop {
        while next < modules.len() {
            let databases: Vec<Identifier> = modules[next]
                .program
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Database(database) => Some(database.name.clone()),
                    _ => None,
                })
                .collect();
            for database in databases {
                let folder = migration_folder(&packages, path, &modules[next].name, &database.name);
                let prefix = match modules[next].name.rsplit_once('.') {
                    Some((parent, _)) => format!("{parent}.migrations.{}", database.name),
                    None if modules[next].name.is_empty() => {
                        format!("migrations.{}", database.name)
                    }
                    None => format!("migrations.{}", database.name),
                };
                let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(&folder)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|file| {
                        file.extension()
                            .is_some_and(|extension| extension == EXTENSION)
                    })
                    .filter_map(|file| {
                        let stem = file.file_stem()?.to_string_lossy().into_owned();
                        (!stem.contains('.')).then_some((stem, file))
                    })
                    .collect();
                found.sort();
                let mut files = Vec::new();
                for (stem, file) in found {
                    let shown = crate::source::shown_path(&file);
                    let text = match read(&file) {
                        Ok(text) => text,
                        Err(error) => {
                            diagnostics.push(
                                Diagnostic::error(
                                    format!("cannot read the migration `{shown}`: {error}"),
                                    database.span,
                                )
                                .with_label("a migration of this database"),
                            );
                            continue;
                        }
                    };
                    let base = sources.end() + 1;
                    let (program, mut problems) = parser::parse_program_at(&text, base);
                    diagnostics.append(&mut problems);
                    sources.files.push(SourceFile::new(shown, text).at(base));
                    let name = format!("{prefix}.{stem}");
                    index_of.insert(name.clone(), modules.len());
                    files.push((stem, modules.len()));
                    modules.push(Module::new(name, program));
                }
                migration_files.push(MigrationModule {
                    module: next,
                    database: database.name.clone(),
                    folder,
                    files,
                });
            }
            let imports: Vec<Import> = modules[next]
                .program
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Import(import) => Some(import.clone()),
                    _ => None,
                })
                .collect();
            for import in imports {
                let name = match module_name(&modules[next].name, &import, &packages) {
                    Ok(name) => name,
                    Err(diagnostic) => {
                        diagnostics.push(diagnostic);
                        continue;
                    }
                };
                if index_of.contains_key(&name) {
                    continue;
                }
                let file = packages.file_of(&name);
                let shown = crate::source::shown_path(&file);
                if std::fs::canonicalize(&file).is_ok_and(|file| file == entry_path) {
                    diagnostics.push(
                    Diagnostic::error("the entry script cannot be imported", path_span(&import))
                        .with_label("this is the script being run")
                        .with_help(
                            "move what other files need into a file of its own, and import it from both",
                        ),
                );
                    continue;
                }
                let library = if import.level == 0 {
                    library_module(&name)
                } else {
                    None
                };
                let found = match (read(&file), library) {
                    (Err(error), Some(text)) if error.kind() == std::io::ErrorKind::NotFound => {
                        Ok((text.to_string(), format!("<library>/{name}.{EXTENSION}")))
                    }
                    (Ok(_), Some(_)) => {
                        diagnostics.push(
                        Diagnostic::error(
                            format!("`{name}` is both a library module and a file of this project"),
                            path_span(&import),
                        )
                        .with_label("ambiguous import")
                        .with_help(format!(
                            "rename `{shown}` so that `from {name} import ...` means the library module"
                        )),
                    );
                        index_of.insert(name, usize::MAX);
                        continue;
                    }
                    (other, _) => other.map(|text| (text, shown.clone())),
                };
                let (text, shown) = match found {
                    Ok(found) => found,
                    Err(error) => {
                        let mut diagnostic = Diagnostic::error(
                            format!("cannot find the module `{name}`"),
                            path_span(&import),
                        )
                        .with_label("no such file");
                        diagnostic = if error.kind() == std::io::ErrorKind::NotFound {
                            diagnostic.with_help(format!("looked for `{shown}`"))
                        } else {
                            diagnostic.with_help(format!("cannot read `{shown}`: {error}"))
                        };
                        diagnostics.push(diagnostic);
                        // Remember it, so that the error is reported once.
                        index_of.insert(name, usize::MAX);
                        continue;
                    }
                };
                // Leave a gap of one position, so that every file, even an
                // empty one, starts at a position of its own.
                let base = sources.end() + 1;
                let (program, mut found) = parser::parse_program_at(&text, base);
                diagnostics.append(&mut found);
                sources.files.push(SourceFile::new(shown, text).at(base));
                index_of.insert(name.clone(), modules.len());
                let mut module = Module::new(name, program);
                if import.level == 0
                    && sources
                        .files
                        .last()
                        .is_some_and(|file| file.name.starts_with("<library>"))
                {
                    // Declared by the compiler, not in Destrier.
                    for (owner, functions, private) in COMPILER_FUNCTIONS {
                        if owner != module.name {
                            continue;
                        }
                        for function in functions {
                            module.declared.insert(function.to_string(), Span::at(base));
                            if private {
                                module.private.insert(function.to_string());
                            }
                        }
                    }
                }
                modules.push(module);
            }
            next += 1;
        }
        if !diagnostics.is_empty() {
            return Err((diagnostics, sources));
        }
        // A table declared in a file of its own belongs to the database that
        // lists it: when no file loaded lists it, the file that does is loaded
        // too, as if imported.
        let (_, _, unlisted) = find_listings(&modules, &index_of, &packages);
        let owners = database_files(
            &root,
            &entry_path,
            &modules,
            &unlisted,
            &index_of,
            read,
            &packages,
        );
        if owners.is_empty() {
            break;
        }
        for (name, file, text) in owners {
            let base = sources.end() + 1;
            let (program, mut found) = parser::parse_program_at(&text, base);
            diagnostics.append(&mut found);
            sources
                .files
                .push(SourceFile::new(crate::source::shown_path(&file), text).at(base));
            index_of.insert(name.clone(), modules.len());
            modules.push(Module::new(name, program));
        }
    }

    // Imported files only declare things. The test program leaves out
    // the statements of the scripts it imports.
    if testing {
        for module in &mut modules[1..] {
            module
                .program
                .items
                .retain(|item| !matches!(item, Item::Statement(_)));
        }
    }
    for module in &modules[1..] {
        for item in &module.program.items {
            if let Item::Statement(statement) = item {
                diagnostics.push(
                    Diagnostic::error(
                        "an imported file can only declare things",
                        statement_span(statement),
                    )
                    .with_label("this statement would never run")
                    .with_help("only the entry script runs statements; move this into a function"),
                );
            }
        }
    }

    // Each `table User` line of a database names a table declared at the
    // top level of a file.
    let (listings, mut problems, unlisted) = find_listings(&modules, &index_of, &packages);
    diagnostics.append(&mut problems);
    for (module, item) in unlisted {
        let Item::Table(table) = &modules[module].program.items[item] else {
            unreachable!("found as a table");
        };
        diagnostics.push(
            Diagnostic::error(
                format!("the table `{}` is in no database", table.name.name),
                table.name.span,
            )
            .with_label("not listed")
            .with_help(format!(
                "import it in the file declaring its database, and list it there as `table {}`",
                table.name.name
            )),
        );
    }
    if !diagnostics.is_empty() {
        return Err((diagnostics, sources));
    }

    // Replay the migrations: each file's `migration` item is taken out, and
    // a file with a `data` block gets the database as it is at that point,
    // and the block as a function.
    let mut migrations = Vec::new();
    for found in &migration_files {
        let declared = assembled(&modules, &listings, found.module, &found.database);
        match replay_migrations(&mut modules, found, declared) {
            Ok(replayed) => migrations.push(replayed),
            Err(mut problems) => diagnostics.append(&mut problems),
        }
    }
    if !diagnostics.is_empty() {
        return Err((diagnostics, sources));
    }

    // What each name of each file stands for.
    let mut renames: Vec<HashMap<String, String>> = Vec::new();
    let mut library_imports = Vec::new();
    let mut graphics_app = false;
    let mut imported_names = Vec::new();
    for (module_index, module) in modules.iter().enumerate() {
        let mut names: HashMap<String, String> = module
            .declared
            .keys()
            .map(|name| (name.clone(), module.full_name(name)))
            .collect();
        for &span in &module.foreign {
            let unit = packages.unit_of(&module.name).0;
            if let Some(problem) = refused(
                &packages,
                unit,
                crate::packages::Effect::Foreign,
                span,
                || "a `foreign` block calls C code".to_string(),
            ) {
                diagnostics.push(problem);
            }
        }
        let mut imported: HashMap<String, Span> = HashMap::default();
        for item in &module.program.items {
            let Item::Import(import) = item else { continue };
            let Ok(target) = module_name(&module.name, import, &packages) else {
                continue;
            };
            let library = library_module(&target).is_some()
                || COMPILER_FUNCTIONS
                    .iter()
                    .any(|(name, _, _)| *name == target);
            if library && library_module(&module.name).is_none() {
                library_imports.push((target.clone(), import.span));
            }
            if library {
                let unit = packages.unit_of(&module.name).0;
                for name in &import.names {
                    for &effect in crate::packages::library_effects(&target, &name.name) {
                        if let Some(problem) = refused(&packages, unit, effect, name.span, || {
                            format!("`{}` comes from `{target}`", name.name)
                        }) {
                            diagnostics.push(problem);
                        }
                    }
                }
            }
            let Some(&target) = index_of.get(&target) else {
                continue;
            };
            let Some(target) = modules.get(target) else {
                continue; // not found, already reported
            };
            for name in &import.names {
                // A module passes on what it imports itself (`ui` gives
                // `browser`'s `Step` and `fetch`): its own users need not
                // know which module declares them.
                let (target, declared_name, declared) = match target.declared.get(&name.name) {
                    Some(&declared) => (target, name.name.clone(), Some(declared)),
                    None => match passed_on(
                        target,
                        &name.name,
                        &modules,
                        &index_of,
                        &packages,
                        &mut Vec::new(),
                    ) {
                        Some((from, declared_name, declared)) => {
                            // A library name reached through other files is
                            // checked as if imported here.
                            if library_module(&from.name).is_some() {
                                if library_module(&module.name).is_none() {
                                    library_imports.push((from.name.clone(), name.span));
                                }
                                let unit = packages.unit_of(&module.name).0;
                                for &effect in
                                    crate::packages::library_effects(&from.name, &declared_name)
                                {
                                    if let Some(problem) =
                                        refused(&packages, unit, effect, name.span, || {
                                            format!("`{}` comes from `{}`", name.name, from.name)
                                        })
                                    {
                                        diagnostics.push(problem);
                                    }
                                }
                            }
                            (from, declared_name, Some(declared))
                        }
                        None => (target, name.name.clone(), None),
                    },
                };
                let Some(declared) = declared else {
                    if target.name == "sql"
                        && let Some(title) = crate::sql::backend::removed(&name.name)
                    {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("Destrier no longer runs on {title}"),
                                name.span,
                            )
                            .with_label(format!("`{}` was removed", name.name))
                            .with_help(crate::sql::backend::INSTEAD),
                        );
                        continue;
                    }
                    let mut diagnostic = Diagnostic::error(
                        format!("`{}` has no `{}`", target.name, name.name),
                        name.span,
                    )
                    .with_label("not declared there");
                    let privately = target.program.items.iter().any(|item| {
                        matches!(item, Item::Import(import)
                            if import.private
                                && import.names.iter().any(|each| each.bound().0 == name.name))
                    });
                    if privately {
                        diagnostic = diagnostic.with_help(format!(
                            "`{}` imports `{}` with `private from`, which keeps it to itself",
                            target.name, name.name
                        ));
                    }
                    let mut public: Vec<&str> = target
                        .declared
                        .keys()
                        .filter(|declared| !target.private.contains(*declared))
                        .map(String::as_str)
                        .collect();
                    public.sort_unstable();
                    if !public.is_empty() {
                        diagnostic = diagnostic.with_help(format!(
                            "`{}` declares {}",
                            target.name,
                            public
                                .iter()
                                .map(|name| format!("`{name}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    diagnostics.push(diagnostic);
                    continue;
                };
                if library_module(&module.name).is_none()
                    && target.name == "graphics"
                    && declared_name == "App"
                {
                    graphics_app = true;
                }
                if target.private.contains(&declared_name) && !(testing && module_index == 0) {
                    diagnostics.push(
                        Diagnostic::error(
                            format!("`{}` is private to `{}`", name.name, target.name),
                            name.span,
                        )
                        .with_label("cannot be imported")
                        .with_related(declared, "declared `private` here"),
                    );
                    continue;
                }
                // The web layer under widgets (spec item 203): a program
                // writes widgets; library modules may still use it.
                if library_module(&module.name).is_none()
                    && crate::widgets_fix::is_web_layer(&target.name, &declared_name)
                    && !WEB_LAYER.with(std::cell::Cell::get)
                    && std::env::var_os("DESTRIER_WEB_LAYER").is_none()
                {
                    diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "`{}` of `{}` is the web layer under widgets",
                                name.name, target.name
                            ),
                            name.span,
                        )
                        .with_label("cannot be imported")
                        .with_help(
                            "write the view with the `ui` module's widgets: `dst fix` rewrites a page written with HTML elements",
                        ),
                    );
                    continue;
                }
                imported_names.push((name.span, declared));
                if let Some(alias) = &name.alias {
                    imported_names.push((alias.span, declared));
                }
                let (bound, bound_span) = name.bound();
                if let Some(&earlier) = module.declared.get(bound) {
                    diagnostics.push(
                        Diagnostic::error(
                            format!("`{bound}` is already declared in this file"),
                            bound_span,
                        )
                        .with_label("imported here")
                        .with_related(earlier, "declared here"),
                    );
                    continue;
                }
                let full = target.full_name(&declared_name);
                if let Some(&earlier) = imported.get(bound) {
                    if names.get(bound) != Some(&full) {
                        diagnostics.push(
                            Diagnostic::error(format!("`{bound}` is imported twice"), bound_span)
                                .with_label("imported again here")
                                .with_related(earlier, "first imported here"),
                        );
                    }
                    continue;
                }
                imported.insert(bound.to_string(), bound_span);
                names.insert(bound.to_string(), full);
            }
        }
        renames.push(names);
    }
    if !diagnostics.is_empty() {
        return Err((diagnostics, sources));
    }
    // A migration's `data` block sees the tables as they were, declared in
    // its own file; the other names its columns use (an enum) are those of
    // the file declaring the database and of the files declaring its tables.
    for found in &migration_files {
        let mut scopes = vec![found.module];
        scopes.extend(
            listings
                .iter()
                .filter(|listing| {
                    listing.module == found.module && listing.database == found.database
                })
                .map(|listing| listing.table.0),
        );
        for (_, migration) in &found.files {
            for &scope in &scopes {
                let visible: Vec<(String, String)> = renames[scope]
                    .iter()
                    .map(|(name, full)| (name.clone(), full.clone()))
                    .collect();
                for (name, full) in visible {
                    renames[*migration].entry(name).or_insert(full);
                }
            }
        }
    }

    // The full names the migrations' declarations get.
    for (replayed, found) in migrations.iter_mut().zip(&migration_files) {
        replayed.database = modules[found.module].full_name(&found.database);
        for (file, (_, module)) in replayed.files.iter_mut().zip(&found.files) {
            file.module = modules[*module].name.clone();
            if file.data.is_some() {
                file.data = Some(modules[*module].full_name(crate::sql::migrate::DATA_FUNCTION));
            }
        }
    }

    // Rename, and merge: the entry script first, so that its statements
    // stay the program's.
    let mut items = Vec::new();
    let mut private = Vec::new();
    let mut private_members = Vec::new();
    // The top-level functions of every file that take nothing, by their
    // full names, and the calls of them: one that is a plain value is
    // written as that value (see `constants`).
    let plain: Arc<HashSet<String>> = Arc::new(
        modules
            .iter()
            .flat_map(|module| {
                module.program.items.iter().filter_map(|item| match item {
                    Item::Function(function) if function.parameters.is_empty() => {
                        Some(module.full_name(&function.name.name))
                    }
                    _ => None,
                })
            })
            .collect(),
    );
    let plain_calls: Arc<RefCell<HashMap<Span, String>>> = Arc::default();
    for (module, names) in modules.into_iter().zip(renames) {
        let mut renamer = Renamer {
            plain: plain.clone(),
            plain_calls: plain_calls.clone(),
            names,
            locals: Vec::new(),
            type_parameters: Vec::new(),
            calls: HashMap::default(),
            replacements: HashMap::default(),
            free: Vec::new(),
            local_helpers: HashMap::default(),
        };
        for mut item in module.program.items {
            if matches!(item, Item::Import(_)) {
                continue;
            }
            renamer.item(&mut item);
            items.push(item);
        }
        private.extend(module.program.private);
        private_members.extend(module.program.private_members);
        let unit = packages.unit_of(&module.name).0;
        if unit != 0 {
            for (name, span) in std::mem::take(&mut renamer.free) {
                let effects = match name.split_once('.') {
                    Some((module, rest)) => crate::packages::library_effects(
                        module,
                        rest.split('.').next().unwrap_or(rest),
                    ),
                    None => crate::packages::built_in_effects(&name),
                };
                for &effect in effects {
                    if let Some(problem) = refused(&packages, unit, effect, span, || {
                        format!("it uses `{name}`")
                    }) {
                        diagnostics.push(problem);
                    }
                }
            }
        }
    }
    if !diagnostics.is_empty() {
        return Err((diagnostics, sources));
    }
    crate::constants::settle(&mut items, &plain_calls.borrow());
    let listed_tables = move_listed_tables(&mut items);
    // The built-in declarations written in Destrier, after the program's own.
    let sources_end = sources.end();
    let base = sources_end + 1;
    let (built_in, errors) = parser::parse_program_at(BUILT_IN, base);
    debug_assert!(errors.is_empty(), "the built-in declarations parse");
    sources
        .files
        .push(SourceFile::new(BUILT_IN_FILE, BUILT_IN.to_string()).at(base));
    items.extend(built_in.items);
    resolve_foreign_paths(&mut items, &sources);
    let mut program = Program {
        items,
        private,
        private_members,
        sources_end,
        bulk_loops: Vec::new(),
        migrations,
        openapi: Vec::new(),
        page_paths: Vec::new(),
        admin_accounts: Vec::new(),
        listed_tables,
        imported_names,
        set_aside: Vec::new(),
        entry_end: sources.entry().end(),
    };
    // `Shape.Circle` where `Shape` was imported is resolved only now.
    crate::enums::resolve(&mut program);
    Ok(Loaded {
        program,
        sources,
        library_imports,
        graphics_app,
    })
}

impl Module {
    fn new(name: String, mut program: Program) -> Self {
        let foreign = program
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Foreign(block) => Some(block.span),
                _ => None,
            })
            .collect();
        expand_foreign(&mut program);
        make_apps(&mut program);
        // A store's `put` and `change` take a `time.Duration`: its module
        // comes along, under a name no file can write.
        if let Some(span) = program.items.iter().find_map(|item| match item {
            Item::Store(store) => Some(store.span),
            Item::Redis(block) => Some(block.span),
            Item::Database(database)
                if database
                    .members
                    .iter()
                    .any(|member| matches!(member, DatabaseMember::Key(_))) =>
            {
                Some(database.span)
            }
            _ => None,
        }) {
            program.items.push(Item::Import(Import {
                private: false,
                level: 0,
                path: vec![Identifier {
                    name: "time".to_string(),
                    span,
                }],
                names: vec![ImportName {
                    name: "Duration".to_string(),
                    span,
                    alias: Some(Identifier {
                        name: "Duration#store".to_string(),
                        span,
                    }),
                }],
                span,
            }));
        }
        // Redis keys, and stores kept in Redis, read and write their values
        // as JSON through the `redis` module: both come along the same way.
        if let Some(span) = program.items.iter().find_map(|item| match item {
            Item::Store(store) if store.location.is_some() => Some(store.span),
            Item::Redis(block) => Some(block.span),
            Item::Database(database)
                if database
                    .members
                    .iter()
                    .any(|member| matches!(member, DatabaseMember::Key(_))) =>
            {
                Some(database.span)
            }
            _ => None,
        }) {
            for (module, name) in [("json", "Json"), ("redis", "RedisError")] {
                program.items.push(Item::Import(Import {
                    private: false,
                    level: 0,
                    path: vec![Identifier {
                        name: module.to_string(),
                        span,
                    }],
                    names: vec![ImportName {
                        name: name.to_string(),
                        span,
                        alias: Some(Identifier {
                            name: format!("{name}#redis"),
                            span,
                        }),
                    }],
                    span,
                }));
            }
        }
        let mut declared = HashMap::default();
        for item in &program.items {
            let name = match item {
                Item::App(app) => &app.name,
                Item::Annotated(annotated) => match annotated.item.as_ref() {
                    Item::Function(function) => &function.name,
                    Item::Class(class) => &class.name,
                    _ => continue,
                },
                Item::Function(function) => &function.name,
                Item::Class(class) => &class.name,
                Item::Enum(enumeration) => &enumeration.name,
                Item::TypeDeclaration(declaration) => &declaration.name,
                Item::Table(table) => &table.name,
                Item::Store(store) => &store.name,
                Item::Redis(block) => {
                    // The keys are declared names too.
                    for key in &block.keys {
                        declared
                            .entry(key.name.name.clone())
                            .or_insert(key.name.span);
                    }
                    &block.name
                }
                Item::Database(database) => {
                    // The tables are declared names too.
                    for member in &database.members {
                        match member {
                            DatabaseMember::Table(table) => {
                                declared
                                    .entry(table.name.name.clone())
                                    .or_insert(table.name.span);
                            }
                            // The keys of a database on Redis too.
                            DatabaseMember::Key(key) => {
                                declared
                                    .entry(key.name.name.clone())
                                    .or_insert(key.name.span);
                            }
                            _ => {}
                        }
                    }
                    &database.name
                }
                Item::Statement(_) | Item::Import(_) | Item::Migration(_) | Item::Foreign(_) => {
                    continue;
                }
            };
            // `Shape.Circle` and `Shape.area` come with their enum.
            if !name.name.contains('.') {
                declared.entry(name.name.clone()).or_insert(name.span);
            }
        }
        let private = program
            .private
            .iter()
            .map(|name| name.name.clone())
            .collect();
        Module {
            name,
            program,
            declared,
            private,
            foreign,
            stem: ENTRY_STEM.to_string(),
        }
    }

    /// The name a declaration of this file has in the merged program.
    fn full_name(&self, name: &str) -> String {
        if self.name.is_empty() && crate::checker::is_built_in_name(name) {
            format!("{}.{name}", self.stem)
        } else if self.name.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.name)
        }
    }
}

/// The error for a package file using an effect its package is not
/// allowed, if it is not.
fn refused(
    packages: &Packages,
    unit: usize,
    effect: crate::packages::Effect,
    span: Span,
    why: impl FnOnce() -> String,
) -> Option<Diagnostic> {
    let package = &packages.units[unit];
    let allowed = package
        .allow
        .as_ref()
        .is_none_or(|allow| allow.contains(&effect));
    if allowed {
        return None;
    }
    let mut problem = Diagnostic::error(
        format!(
            "the package {} may not use {}",
            package.label,
            crate::packages::describe(effect)
        ),
        span,
    )
    .with_label(why())
    .with_help(crate::packages::allow_help(package, effect));
    if let Some(line) = package.line {
        problem = problem.with_related(line, "listed here");
    }
    Some(problem)
}

/// What an entry script's file is called where its own name cannot be used.
const ENTRY_STEM: &str = "script";

/// The name of an entry script's file, for [`Module::stem`], unless it is
/// no module's name or that of a library module.
fn entry_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| crate::testing::is_identifier(stem) && library_module(stem).is_none())
        .unwrap_or_else(|| ENTRY_STEM.to_string())
}

/// `geometry.shapes` for `root/geometry/shapes.dst`; empty for a file
/// right in `root` (the usual entry script) or outside it.
fn entry_module_name(root: &Path, path: &Path) -> String {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(relative) = path
        .with_extension("")
        .strip_prefix(&root)
        .map(Path::to_path_buf)
    else {
        return String::new();
    };
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.len() <= 1 {
        String::new()
    } else {
        parts.join(".")
    }
}

/// The full name of the module an import names, `geometry.shapes`: its
/// path from the entry script's folder. `importer` is the importing file's
/// own full name, which relative imports start from.
fn module_name(importer: &str, import: &Import, packages: &Packages) -> Result<String, Diagnostic> {
    let (unit, mut parts) = packages.unit_of(importer);
    if import.level > 0 {
        // The importing file's folder: its path without its last part (a
        // package's `lib.dst` is right in the package's folder).
        if unit == 0 || !parts.is_empty() {
            parts.pop();
        }
        for _ in 1..import.level {
            if parts.pop().is_none() {
                let (message, help) = if unit == 0 {
                    (
                        "this import goes above the entry script's folder",
                        "modules are found from the folder of the script being run; \
                         each dot after the first goes up one folder",
                    )
                } else {
                    (
                        "this import goes above the package's folder",
                        "a package's modules are found from its own folder; \
                         each dot after the first goes up one folder",
                    )
                };
                return Err(Diagnostic::error(message, import.span)
                    .with_label("too many dots")
                    .with_help(help));
            }
        }
        parts.extend(import.path.iter().map(|part| part.name.as_str()));
        return Ok(packages.full_name(unit, &parts));
    }
    let path: Vec<&str> = import.path.iter().map(|part| part.name.as_str()).collect();
    if let Some(&package) = packages.units[unit].dependencies.get(path[0]) {
        return Ok(packages.full_name(package, &path[1..]));
    }
    let joined = path.join(".");
    if unit != 0 && library_module(&joined).is_some() {
        // A package's files reach the library by its plain names too.
        return Ok(joined);
    }
    Ok(packages.full_name(unit, &path))
}

/// A `table User` line of a database, and the top-level table it names.
struct Listing {
    /// The module declaring the database, and the database's name.
    module: usize,
    database: String,
    /// The table: its module, and its index among that module's items.
    table: (usize, usize),
}

/// The index of the top-level `table name { ... }` among a file's items.
fn top_table(module: &Module, name: &str) -> Option<usize> {
    module
        .program
        .items
        .iter()
        .position(|item| matches!(item, Item::Table(table) if table.name.name == name))
}

/// The table a `table User` line of a database in `module` names: declared
/// at the top level of the same file, or imported.
fn listed_table(
    modules: &[Module],
    index_of: &HashMap<String, usize>,
    module: usize,
    name: &Identifier,
    packages: &Packages,
) -> Result<(usize, usize), Diagnostic> {
    if let Some(item) = top_table(&modules[module], &name.name) {
        return Ok((module, item));
    }
    let not_a_table = |declared: bool| {
        Diagnostic::error(
            format!("there is no table `{}` to list", name.name),
            name.span,
        )
        .with_label(if declared {
            "declared, but not as a table outside a database"
        } else {
            "not declared or imported in this file"
        })
        .with_help(format!(
            "declare it at the top level of a file as `table {} {{ ... }}`, and import it here",
            name.name
        ))
    };
    for item in &modules[module].program.items {
        let Item::Import(import) = item else { continue };
        for imported in &import.names {
            if imported.bound().0 != name.name {
                continue;
            }
            if let Some(alias) = &imported.alias {
                return Err(Diagnostic::error(
                    "a database lists a table by its own name",
                    alias.span,
                )
                .with_label("imported under another name")
                .with_help(format!("import it as `{}`", imported.name)));
            }
            let target = module_name(&modules[module].name, import, packages)
                .ok()
                .and_then(|target| index_of.get(&target).copied())
                .filter(|&target| target < modules.len());
            let Some(target) = target else {
                return Err(not_a_table(true));
            };
            return match top_table(&modules[target], &imported.name) {
                Some(item) => Ok((target, item)),
                None => Err(not_a_table(true)),
            };
        }
    }
    Err(not_a_table(
        modules[module].declared.contains_key(&name.name),
    ))
}

/// Every `table User` line of every database, with the table it names; the
/// problems found; and the top-level tables no database lists.
fn find_listings(
    modules: &[Module],
    index_of: &HashMap<String, usize>,
    packages: &Packages,
) -> (Vec<Listing>, Vec<Diagnostic>, Vec<(usize, usize)>) {
    let mut listings = Vec::new();
    let mut problems = Vec::new();
    let mut claimed: HashMap<(usize, usize), Span> = HashMap::default();
    for (module, file) in modules.iter().enumerate() {
        for item in &file.program.items {
            let Item::Database(database) = item else {
                continue;
            };
            for member in &database.members {
                let DatabaseMember::Listed(name) = member else {
                    continue;
                };
                match listed_table(modules, index_of, module, name, packages) {
                    Ok(table) => {
                        if let Some(&earlier) = claimed.get(&table) {
                            problems.push(
                                Diagnostic::error(
                                    format!("the table `{}` is listed twice", name.name),
                                    name.span,
                                )
                                .with_label("listed again here")
                                .with_related(earlier, "first listed here")
                                .with_help("a table belongs to one database"),
                            );
                            continue;
                        }
                        claimed.insert(table, name.span);
                        listings.push(Listing {
                            module,
                            database: database.name.name.clone(),
                            table,
                        });
                    }
                    Err(problem) => problems.push(problem),
                }
            }
        }
    }
    let mut unlisted = Vec::new();
    for (module, file) in modules.iter().enumerate() {
        for (index, item) in file.program.items.iter().enumerate() {
            if matches!(item, Item::Table(_)) && !claimed.contains_key(&(module, index)) {
                unlisted.push((module, index));
            }
        }
    }
    (listings, problems, unlisted)
}

/// A database as its file declares it, with each `table User` line
/// replaced by the table it names, as written in its own file: what its
/// migrations are made from and replayed against.
fn assembled(modules: &[Module], listings: &[Listing], module: usize, name: &str) -> Database {
    let mut database = modules[module]
        .program
        .items
        .iter()
        .find_map(|item| match item {
            Item::Database(database) if database.name.name == name => Some(database.clone()),
            _ => None,
        })
        .expect("found while loading");
    let mut found = listings
        .iter()
        .filter(|listing| listing.module == module && listing.database == name);
    for member in &mut database.members {
        if matches!(member, DatabaseMember::Listed(_)) {
            let listing = found.next().expect("every line was found");
            let (table_module, item) = listing.table;
            let Item::Table(table) = &modules[table_module].program.items[item] else {
                unreachable!("found as a table");
            };
            *member = DatabaseMember::Table(table.clone());
        }
    }
    database
}

/// The files of the project, not loaded yet, that declare a database
/// listing one of the `unlisted` tables, by module name, with their text.
fn database_files(
    root: &Path,
    entry: &Path,
    modules: &[Module],
    unlisted: &[(usize, usize)],
    index_of: &HashMap<String, usize>,
    read: &dyn Fn(&Path) -> std::io::Result<String>,
    packages: &Packages,
) -> Vec<(String, PathBuf, String)> {
    if unlisted.is_empty() {
        return Vec::new();
    }
    let wanted: Vec<(&str, &str)> = unlisted
        .iter()
        .filter_map(
            |&(module, item)| match &modules[module].program.items[item] {
                Item::Table(table) => {
                    Some((modules[module].name.as_str(), table.name.name.as_str()))
                }
                _ => None,
            },
        )
        .collect();
    let mut files = Vec::new();
    project_files(root, 0, &mut files);
    files.sort();
    let mut owners = Vec::new();
    for file in files {
        if std::fs::canonicalize(&file).is_ok_and(|file| file == entry) {
            continue;
        }
        let Ok(relative) = file
            .with_extension("")
            .strip_prefix(root)
            .map(Path::to_path_buf)
        else {
            continue;
        };
        let name = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(".");
        if name.is_empty() || index_of.contains_key(&name) {
            continue;
        }
        let Ok(text) = read(&file) else { continue };
        if !text.contains("database") || !wanted.iter().any(|(_, table)| text.contains(table)) {
            continue;
        }
        let (program, _) = parser::parse_program_at(&text, 0);
        let lists = program.items.iter().any(|item| {
            let Item::Database(database) = item else {
                return false;
            };
            database.members.iter().any(|member| {
                let DatabaseMember::Listed(listed) = member else {
                    return false;
                };
                program.items.iter().any(|item| {
                    let Item::Import(import) = item else {
                        return false;
                    };
                    let Ok(target) = module_name(&name, import, packages) else {
                        return false;
                    };
                    import.names.iter().any(|imported| {
                        imported.name == listed.name
                            && wanted
                                .iter()
                                .any(|(module, table)| *module == target && *table == listed.name)
                    })
                })
            })
        });
        if lists {
            owners.push((name, file, text));
        }
    }
    owners
}

/// The Destrier files below `folder`, leaving out migrations, hidden
/// folders and build output.
pub fn project_files(folder: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !name.starts_with('.')
                && !matches!(name.as_str(), "migrations" | "target" | "node_modules")
            {
                project_files(&path, depth + 1, files);
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension == EXTENSION)
        {
            files.push(path);
        }
    }
}

/// Moves each top-level table of the merged program into its database, in
/// place of the `table User` line listing it (names are full by now).
/// Gives those lines' names, for the language server.
fn move_listed_tables(items: &mut Vec<Item>) -> Vec<Identifier> {
    let mut tables: HashMap<String, Table> = HashMap::default();
    items.retain(|item| match item {
        Item::Table(table) => {
            tables.insert(table.name.name.clone(), table.clone());
            false
        }
        _ => true,
    });
    let mut listed = Vec::new();
    if tables.is_empty() {
        return listed;
    }
    for item in items {
        let Item::Database(database) = item else {
            continue;
        };
        for member in &mut database.members {
            if let DatabaseMember::Listed(name) = member
                && let Some(table) = tables.remove(&name.name)
            {
                listed.push(name.clone());
                *member = DatabaseMember::Table(table);
            }
        }
    }
    listed
}

/// The migrations of a database found while loading.
struct MigrationModule {
    /// The module declaring the database.
    module: usize,
    database: String,
    folder: PathBuf,
    /// Each migration file's name and module, in order.
    files: Vec<(String, usize)>,
}

/// `migrations/Shop` in the folder of the file that declares `Shop`.
fn migration_folder(packages: &Packages, entry: &str, module: &str, database: &str) -> PathBuf {
    let file = if module.is_empty() {
        PathBuf::from(entry)
    } else {
        packages.file_of(module)
    };
    let folder = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    folder.join("migrations").join(database)
}

/// Replays the migration files of one database, changing their modules
/// for the merge (see [`crate::sql::migrate`]).
fn replay_migrations(
    modules: &mut [Module],
    found: &MigrationModule,
    declared: Database,
) -> Result<crate::sql::migrate::DatabaseMigrations, Vec<Diagnostic>> {
    use crate::sql::migrate;
    let mut state = migrate::empty_state(&declared);
    let mut files = Vec::new();
    let mut first = None;
    let mut errors = Vec::new();
    for (name, module) in &found.files {
        let module = &mut modules[*module];
        let mut migration = None;
        let mut index = 0;
        while index < module.program.items.len() {
            if matches!(module.program.items[index], Item::Migration(_)) {
                let Item::Migration(item) = module.program.items.remove(index) else {
                    unreachable!("just matched");
                };
                if migration.is_some() {
                    errors.push(
                        Diagnostic::error("a migration file holds one migration", item.span)
                            .with_label("a second one"),
                    );
                } else {
                    migration = Some(item);
                }
            } else {
                index += 1;
            }
        }
        let Some(migration) = migration else {
            errors.push(
                Diagnostic::error(
                    format!(
                        "`{}` is in the migrations of `{}` but holds no migration",
                        crate::source::shown_path(
                            &found.folder.join(format!("{name}.{EXTENSION}"))
                        ),
                        found.database
                    ),
                    declared.name.span,
                )
                .with_label("the database")
                .with_help(format!(
                    "the file starts with `migration {} {{`",
                    found.database
                )),
            );
            continue;
        };
        if migration.database.name != found.database {
            errors.push(
                Diagnostic::error(
                    format!(
                        "this file is a migration of `{}`, not `{}`",
                        found.database, migration.database.name
                    ),
                    migration.database.span,
                )
                .with_label("by the folder it is in"),
            );
            continue;
        }
        let replayed = match migrate::replay(&mut state, &migration) {
            Ok(replayed) => replayed,
            Err(mut problems) => {
                errors.append(&mut problems);
                break;
            }
        };
        if first.is_none() {
            first = Some(state.clone());
        }
        let data = migration.data.map(|body| {
            // The tables as they are now, under the database's own name.
            let mut historical = state.clone();
            historical.migrate_on_open = None;
            // Its statements run on the migration's own connection: where
            // it lives is never read.
            historical.location = Expression {
                kind: ExpressionKind::String(Vec::new()),
                span: historical.location.span,
            };
            module
                .declared
                .insert(migrate::DATA_FUNCTION.to_string(), body.span);
            module
                .declared
                .insert(historical.name.name.clone(), historical.name.span);
            for member in &historical.members {
                if let DatabaseMember::Table(table) = member {
                    module
                        .declared
                        .insert(table.name.name.clone(), table.name.span);
                }
            }
            module.program.items.push(Item::Database(historical));
            module
                .program
                .items
                .push(Item::Function(migrate::data_function(body)));
            String::new()
        });
        files.push(migrate::MigrationFile {
            name: name.clone(),
            statements: replayed.statements,
            data,
            module: String::new(),
        });
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let creation = |state: &Database| -> Result<String, Vec<Diagnostic>> {
        let schema = crate::sql::schema::read(state)?;
        schema.creation().map_err(|message| {
            vec![Diagnostic::error(message, declared.span).with_label("its migrations")]
        })
    };
    let first = match &first {
        Some(first) => creation(first)?,
        None => String::new(),
    };
    let last = if files.is_empty() {
        String::new()
    } else {
        creation(&state)?
    };
    Ok(migrate::DatabaseMigrations {
        database: String::new(),
        short: found.database.clone(),
        folder: found.folder.clone(),
        files,
        on_open: declared.migrate_on_open.is_some(),
        run: declared.migrate_on_open.is_some(),
        report: false,
        declared,
        state,
        first,
        last,
    })
}

fn path_span(import: &Import) -> Span {
    let first = import.path[0].span;
    let last = import.path[import.path.len() - 1].span;
    first.to(last)
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::Binding { span, .. } => *span,
        Statement::Expression(expression) => expression.span,
        Statement::Function(function) => function.span,
    }
}

/// Rewrites one file's names to their full names, leaving local bindings
/// and type parameters alone.
struct Renamer {
    /// The full names of the top-level functions that take nothing.
    plain: Arc<HashSet<String>>,
    /// The calls of those, without arguments, by their span.
    plain_calls: Arc<RefCell<HashMap<Span, String>>>,
    /// Helpers of local functions that leave arguments out (see
    /// [`crate::defaults`]), declared right after the function, by where
    /// its name starts.
    local_helpers: HashMap<usize, Vec<Function>>,
    /// Top-level name in this file -> full name.
    names: HashMap<String, String>,
    /// The local bindings in scope, innermost last.
    locals: Vec<HashSet<String>>,
    /// The type parameters in scope.
    type_parameters: Vec<HashSet<String>>,
    /// Calls, by their span, whose callee becomes this name.
    calls: HashMap<Span, String>,
    /// Built-ins used as values, by their span, and what they become.
    replacements: HashMap<Span, crate::values::Replacement>,
    /// The names used that are neither local nor declared or imported by
    /// the file (`print`), with where: a package may not use some.
    free: Vec<(String, Span)>,
}

/// Renames the names of generated declarations (`names`: name as written ->
/// full name) and points the calls at `calls` (by span) to new functions.
pub fn rename_items(
    items: &mut [Item],
    names: HashMap<String, String>,
    calls: HashMap<Span, String>,
) {
    let mut renamer = Renamer {
        plain: Arc::default(),
        plain_calls: Arc::default(),
        names,
        locals: Vec::new(),
        type_parameters: Vec::new(),
        calls,
        replacements: HashMap::default(),
        free: Vec::new(),
        local_helpers: HashMap::default(),
    };
    for item in items {
        renamer.item(item);
    }
}

/// Points the calls at `calls` (by span) to new functions, and declares the
/// helpers of local functions beside them.
pub fn rename_items_with_locals(
    items: &mut [Item],
    calls: HashMap<Span, String>,
    local_helpers: HashMap<usize, Vec<Function>>,
) {
    let mut renamer = Renamer {
        plain: Arc::default(),
        plain_calls: Arc::default(),
        names: HashMap::default(),
        locals: Vec::new(),
        type_parameters: Vec::new(),
        calls,
        replacements: HashMap::default(),
        free: Vec::new(),
        local_helpers,
    };
    for item in items {
        renamer.item(item);
    }
}

/// Points the uses of built-ins as values (by span) at their wrappers.
pub fn replace_expressions(
    items: &mut [Item],
    replacements: &HashMap<Span, crate::values::Replacement>,
) {
    let mut renamer = Renamer {
        plain: Arc::default(),
        plain_calls: Arc::default(),
        names: HashMap::default(),
        locals: Vec::new(),
        type_parameters: Vec::new(),
        calls: HashMap::default(),
        replacements: replacements.clone(),
        free: Vec::new(),
        local_helpers: HashMap::default(),
    };
    for item in items {
        renamer.item(item);
    }
}

impl Renamer {
    /// A table's name, and the types, defaults and link tables of its
    /// columns.
    /// A Redis key's name and the types it holds.
    fn redis_key(&mut self, key: &mut RedisKey) {
        self.rename(&mut key.name);
        for parameter in &mut key.parameters {
            if let Parameter::Named {
                type_expression,
                default,
                ..
            } = parameter
            {
                self.type_expression(type_expression);
                if let Some(default) = default {
                    let saved = std::mem::take(&mut self.locals);
                    self.locals.push(HashSet::default());
                    self.expression(default);
                    self.locals = saved;
                }
            }
        }
        if let Some(value_type) = &mut key.value_type {
            self.type_expression(value_type);
        }
    }

    fn table(&mut self, table: &mut Table) {
        self.rename(&mut table.name);
        for column in &mut table.columns {
            self.type_expression(&mut column.field.type_expression);
            if let Some(default) = &mut column.field.default {
                self.expression(default);
            }
            if let Some(through) = &mut column.through {
                self.rename(through);
            }
        }
    }

    /// The full name of `name` (`area`, or `Shape.Circle`), when its first
    /// part is a top-level name of the file.
    fn full(&self, name: &str) -> Option<String> {
        let (first, rest) = match name.split_once('.') {
            Some((first, rest)) => (first, Some(rest)),
            None => (name, None),
        };
        let full = self.names.get(first)?;
        Some(match rest {
            Some(rest) => format!("{full}.{rest}"),
            None => full.clone(),
        })
    }

    fn rename(&self, identifier: &mut Identifier) {
        if let Some(full) = self.full(&identifier.name) {
            identifier.name = full;
        }
    }

    fn is_local(&self, name: &str) -> bool {
        self.locals.iter().any(|scope| scope.contains(name))
    }

    fn is_type_parameter(&self, name: &str) -> bool {
        self.type_parameters
            .iter()
            .any(|scope| scope.contains(name))
    }

    fn bind(&mut self, name: &str) {
        if let Some(scope) = self.locals.last_mut() {
            scope.insert(name.to_string());
        }
    }

    fn scoped(&mut self, run: impl FnOnce(&mut Self)) {
        self.locals.push(HashSet::default());
        run(self);
        self.locals.pop();
    }

    fn with_type_parameters(
        &mut self,
        parameters: &mut [TypeParameterDeclaration],
        run: impl FnOnce(&mut Self),
    ) {
        self.type_parameters.push(
            parameters
                .iter()
                .map(|parameter| parameter.name.name.clone())
                .collect(),
        );
        for parameter in parameters.iter_mut() {
            if let Some(bound) = &mut parameter.bound {
                self.type_expression(bound);
            }
        }
        run(self);
        self.type_parameters.pop();
    }

    fn item(&mut self, item: &mut Item) {
        match item {
            Item::Function(function) => {
                self.rename(&mut function.name);
                self.function(function);
            }
            Item::Class(class) => {
                self.rename(&mut class.name);
                self.with_type_parameters(&mut class.type_parameters, |renamer| {
                    // A default value may use the fields before it.
                    renamer.scoped(|renamer| {
                        for field in &mut class.fields {
                            renamer.type_expression(&mut field.type_expression);
                            if let Some(default) = &mut field.default {
                                renamer.expression(default);
                            }
                            renamer.bind(&field.name.name);
                        }
                    });
                    for method in &mut class.methods {
                        renamer.function(method);
                    }
                });
            }
            Item::Enum(enumeration) => {
                self.rename(&mut enumeration.name);
                self.with_type_parameters(&mut enumeration.type_parameters, |_| {});
            }
            Item::TypeDeclaration(declaration) => {
                self.rename(&mut declaration.name);
                let value = &mut declaration.value;
                self.with_type_parameters(&mut declaration.type_parameters, |renamer| {
                    renamer.type_expression(value);
                });
            }
            Item::Statement(statement) => {
                // Top-level bindings of the entry script are not visible in
                // functions, so each statement is its own scope here; they
                // stay in scope for the statements after them.
                if self.locals.is_empty() {
                    self.locals.push(HashSet::default());
                }
                self.statement(statement);
            }
            Item::Database(database) => {
                self.rename(&mut database.name);
                let saved = std::mem::take(&mut self.locals);
                self.expression(&mut database.location);
                for member in &mut database.members {
                    match member {
                        DatabaseMember::Table(table) => self.table(table),
                        DatabaseMember::Listed(name) => self.rename(name),
                        DatabaseMember::Trigger(trigger) => self.rename(&mut trigger.table),
                        DatabaseMember::View(_) => {}
                        DatabaseMember::Key(key) => {
                            let saved = std::mem::take(&mut self.locals);
                            self.redis_key(key);
                            self.locals = saved;
                        }
                    }
                }
                self.locals = saved;
            }
            Item::Table(table) => {
                let saved = std::mem::take(&mut self.locals);
                self.table(table);
                self.locals = saved;
            }
            Item::Store(store) => {
                self.rename(&mut store.name);
                self.type_expression(&mut store.value_type);
                if let Some(location) = &mut store.location {
                    let saved = std::mem::take(&mut self.locals);
                    self.locals.push(HashSet::default());
                    self.expression(location);
                    self.locals = saved;
                }
            }
            Item::Redis(block) => {
                self.rename(&mut block.name);
                let saved = std::mem::take(&mut self.locals);
                self.locals.push(HashSet::default());
                self.expression(&mut block.location);
                self.locals = saved;
                for key in &mut block.keys {
                    self.redis_key(key);
                }
            }
            Item::Annotated(annotated) => {
                for annotation in &mut annotated.annotations {
                    if self.locals.is_empty() {
                        self.locals.push(HashSet::default());
                    }
                    let saved = std::mem::take(&mut self.locals);
                    self.expression(annotation);
                    self.locals = saved;
                }
                self.item(&mut annotated.item);
            }
            Item::App(app) => {
                self.rename(&mut app.name);
                let saved = std::mem::take(&mut self.locals);
                self.expression(&mut app.callee);
                for argument in &mut app.arguments {
                    self.expression(&mut argument.value);
                }
                self.locals = saved;
            }
            Item::Import(_) | Item::Migration(_) | Item::Foreign(_) => {}
        }
    }

    /// A function's parameters, return type and body. Its own name is
    /// renamed by the caller.
    fn function(&mut self, function: &mut Function) {
        let saved = std::mem::take(&mut self.locals);
        self.function_in_scope(function);
        self.locals = saved;
    }

    /// Like [`Renamer::function`], keeping the enclosing locals visible: a
    /// local function can read them.
    fn function_in_scope(&mut self, function: &mut Function) {
        self.with_type_parameters(&mut function.type_parameters, |renamer| {
            renamer.scoped(|renamer| {
                for parameter in &mut function.parameters {
                    if let Parameter::Named {
                        name,
                        type_expression,
                        default,
                    } = parameter
                    {
                        renamer.type_expression(type_expression);
                        if let Some(default) = default {
                            renamer.expression(default);
                        }
                        renamer.bind(&name.name);
                    }
                }
                if let Some(return_type) = &mut function.return_type {
                    renamer.type_expression(return_type);
                }
                renamer.block_statements(&mut function.body);
            });
        });
    }

    fn type_expression(&mut self, type_expression: &mut TypeExpression) {
        match &mut type_expression.kind {
            TypeKind::Named { name, arguments } => {
                if !self.is_type_parameter(&name.name) {
                    self.rename(name);
                }
                for argument in arguments {
                    self.type_expression(argument);
                }
            }
            TypeKind::Unit | TypeKind::Pack(_) => {}
            TypeKind::Shape(members) => {
                for member in members {
                    match member {
                        ShapeMember::Field(field) => {
                            self.type_expression(&mut field.type_expression)
                        }
                        ShapeMember::Method(method) => {
                            for parameter in &mut method.parameters {
                                if let Parameter::Named {
                                    type_expression, ..
                                } = parameter
                                {
                                    self.type_expression(type_expression);
                                }
                            }
                            if let Some(return_type) = &mut method.return_type {
                                self.type_expression(return_type);
                            }
                        }
                    }
                }
            }
            TypeKind::Intersection(left, right) => {
                self.type_expression(left);
                self.type_expression(right);
            }
            TypeKind::Optional(inner) => self.type_expression(inner),
            TypeKind::Fallible { success, error } => {
                self.type_expression(success);
                self.type_expression(error);
            }
            TypeKind::Function {
                parameters,
                return_type,
            } => {
                for parameter in parameters {
                    self.type_expression(&mut parameter.type_expression);
                }
                self.type_expression(return_type);
            }
        }
    }

    /// A block in a scope of its own.
    fn block(&mut self, block: &mut Block) {
        self.scoped(|renamer| renamer.block_statements(block));
    }

    fn block_statements(&mut self, block: &mut Block) {
        if !self.local_helpers.is_empty() {
            let mut statements = Vec::with_capacity(block.statements.len());
            for statement in std::mem::take(&mut block.statements) {
                let helpers = match &statement {
                    Statement::Function(function) => {
                        self.local_helpers.remove(&function.name.span.start)
                    }
                    _ => None,
                };
                statements.push(statement);
                if let Some(helpers) = helpers {
                    statements.extend(
                        helpers
                            .into_iter()
                            .map(|helper| Statement::Function(Box::new(helper))),
                    );
                }
            }
            block.statements = statements;
        }
        for statement in &mut block.statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &mut Statement) {
        match statement {
            Statement::Binding {
                name,
                type_expression,
                value,
                ..
            } => {
                if let Some(type_expression) = type_expression {
                    self.type_expression(type_expression);
                }
                self.expression(value);
                self.bind(&name.name);
            }
            Statement::Expression(expression) => self.expression(expression),
            Statement::Function(function) => {
                // Bound first: a local function may call itself.
                self.bind(&function.name.name);
                self.function_in_scope(function);
            }
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        match &mut pattern.kind {
            PatternKind::Binding(name) => {
                let name = name.clone();
                self.bind(&name);
            }
            PatternKind::Failure(inner) => self.pattern(inner),
            PatternKind::AnyOf(patterns) => {
                patterns.iter_mut().for_each(|item| self.pattern(item));
            }
            PatternKind::List {
                before,
                rest,
                after,
            } => {
                before.iter_mut().for_each(|item| self.pattern(item));
                if let Some(name) = rest.as_ref().and_then(|rest| rest.name.as_ref()) {
                    self.bind(&name.name);
                }
                after.iter_mut().for_each(|item| self.pattern(item));
            }
            PatternKind::Destructure { class, fields, .. } => {
                self.rename(class);
                for field in fields {
                    match &mut field.pattern {
                        Some(pattern) => self.pattern(pattern),
                        None => self.bind(&field.name.name),
                    }
                }
            }
            PatternKind::Wildcard
            | PatternKind::Integer(_)
            | PatternKind::Float(_)
            | PatternKind::String(_)
            | PatternKind::Bool(_)
            | PatternKind::None
            | PatternKind::Range { .. } => {}
        }
    }

    fn expression(&mut self, expression: &mut Expression) {
        if let Some(replacement) = self.replacements.get(&expression.span)
            && let Some(kind) = crate::values::replaced(&expression.kind, replacement)
        {
            expression.kind = kind;
        }
        match &mut expression.kind {
            ExpressionKind::Name(name) => {
                // A function passed without its last parameters.
                if let Some(helper) = self.calls.get(&expression.span) {
                    *name = helper.clone();
                }
                let first = name.split('.').next().unwrap_or(name);
                if !self.is_local(first) {
                    match self.full(name) {
                        Some(full) => *name = full,
                        None => self.free.push((name.clone(), expression.span)),
                    }
                }
            }
            ExpressionKind::TypeApplied { name, types } => {
                if !self.is_local(&name.name) {
                    self.rename(name);
                }
                for type_expression in types {
                    self.type_expression(type_expression);
                }
            }
            ExpressionKind::Integer(_)
            | ExpressionKind::BigInteger(_)
            | ExpressionKind::Float(_)
            | ExpressionKind::Bool(_)
            | ExpressionKind::None
            | ExpressionKind::Unit
            | ExpressionKind::SelfValue => {}
            ExpressionKind::Foreign(call) => {
                for value in &mut call.arguments {
                    self.expression(value);
                }
            }
            ExpressionKind::Partial { captured, .. } => {
                for value in captured {
                    self.expression(value);
                }
            }
            ExpressionKind::String(parts) => {
                for part in parts {
                    if let StringPart::Interpolation(inner) = part {
                        self.expression(inner);
                    }
                }
            }
            ExpressionKind::List(items) => {
                for item in items {
                    self.expression(item);
                }
            }
            ExpressionKind::Unary { operand, .. } => self.expression(operand),
            ExpressionKind::Binary { left, right, .. } => {
                self.expression(left);
                self.expression(right);
            }
            ExpressionKind::Call { callee, arguments } => {
                if let Some(name) = self.calls.get(&expression.span) {
                    // `.name` renames the member called, keeping the value
                    // it is called on; a plain name replaces the callee.
                    match (name.strip_prefix('.'), &mut callee.kind) {
                        (Some(member), ExpressionKind::Field { field, .. }) => {
                            field.name = member.to_string();
                        }
                        _ => callee.kind = ExpressionKind::Name(name.clone()),
                    }
                }
                // `steps_per_bar()`: a call of a top-level function that
                // takes nothing, which may be a plain value.
                if arguments.is_empty()
                    && let ExpressionKind::Name(name) = &callee.kind
                    && !self.is_local(name)
                    && let Some(full) = self.full(name)
                    && self.plain.contains(&full)
                {
                    self.plain_calls.borrow_mut().insert(expression.span, full);
                }
                self.expression(callee);
                for argument in arguments {
                    self.expression(&mut argument.value);
                }
            }
            ExpressionKind::Field { object, field } => {
                // A method passed as a function without its last parameters.
                if let Some(name) = self.calls.get(&expression.span)
                    && let Some(member) = name.strip_prefix('.')
                {
                    field.name = member.to_string();
                }
                self.expression(object);
            }
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::PassUp(inner, _)
            | ExpressionKind::Fail(inner)
            | ExpressionKind::Spread(inner) => self.expression(inner),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
                ..
            } => {
                self.expression(subject);
                self.block(then_block);
                if let Some(block) = else_block {
                    self.block(block);
                }
            }
            ExpressionKind::Choose {
                subject,
                when_present,
                when_absent,
                ..
            } => {
                self.expression(subject);
                self.expression(when_present);
                self.expression(when_absent);
            }
            ExpressionKind::Is { value, pattern } => {
                self.expression(value);
                // Names an `is` pattern binds stay in scope to the end of
                // the enclosing block.
                self.pattern(pattern);
            }
            ExpressionKind::If {
                condition,
                then_block,
                else_branch,
            } => {
                self.expression(condition);
                self.block(then_block);
                if let Some(branch) = else_branch {
                    self.expression(branch);
                }
            }
            ExpressionKind::Match { subject, arms } => {
                self.expression(subject);
                for arm in arms {
                    self.scoped(|renamer| {
                        renamer.pattern(&mut arm.pattern);
                        if let Some(guard) = &mut arm.guard {
                            renamer.expression(guard);
                        }
                        renamer.expression(&mut arm.body);
                    });
                }
            }
            ExpressionKind::For {
                variable,
                iterable,
                body,
            } => {
                self.expression(iterable);
                let variable = variable.name.clone();
                self.scoped(|renamer| {
                    renamer.bind(&variable);
                    renamer.block_statements(body);
                });
            }
            ExpressionKind::Block(block) | ExpressionKind::Atomic(block) => self.block(block),
            ExpressionKind::With { bindings, body } => {
                self.scoped(|renamer| {
                    for binding in bindings.iter_mut() {
                        renamer.expression(&mut binding.value);
                        renamer.bind(&binding.name.name);
                        renamer.expression(&mut binding.close);
                    }
                    renamer.block_statements(body);
                });
            }
            ExpressionKind::Return(value) => {
                if let Some(value) = value {
                    self.expression(value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_with_files(files: &[(&str, &str)]) -> Result<Loaded, Vec<Diagnostic>> {
        let (entry, text) = files[0];
        let files: Vec<(PathBuf, String)> = files
            .iter()
            .map(|(name, text)| (Path::new("/project").join(name), text.to_string()))
            .collect();
        let read = move |path: &Path| {
            files
                .iter()
                .find(|(name, _)| name == path)
                .map(|(_, text)| text.clone())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        load_with(
            &format!("/project/{entry}"),
            text.to_string(),
            Path::new("/project"),
            &read,
        )
        .map_err(|(diagnostics, _)| diagnostics)
    }

    #[test]
    fn library_modules_are_found_by_name() {
        let loaded = load_with_files(&[(
            "main.dst",
            "from path import join\nprint(join(\"a\", \"b\"))\n",
        )])
        .unwrap_or_else(|errors| panic!("{errors:?}"));
        assert!(
            loaded
                .sources
                .files
                .iter()
                .any(|file| file.name == "<library>/path.dst")
        );
    }

    #[test]
    fn a_project_file_named_like_a_library_module_is_an_error() {
        let errors = load_with_files(&[
            ("main.dst", "from path import join\n"),
            ("path.dst", "fun join() -> Int { 1 }\n"),
        ])
        .err()
        .expect("the import is ambiguous");
        assert!(
            errors[0]
                .message
                .contains("both a library module and a file of this project")
        );
    }

    #[test]
    fn relative_imports_never_reach_the_library() {
        let errors = load_with_files(&[("main.dst", "from .path import join\n")])
            .err()
            .expect("there is no project file");
        assert!(errors[0].message.contains("cannot find the module `path`"));
    }
}
