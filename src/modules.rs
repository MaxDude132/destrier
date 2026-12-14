//! Programs made of several files.
//!
//! `from geometry.shapes import Circle, area` brings the declarations
//! `Circle` and `area` of the file `geometry/shapes.mur` into the importing
//! file. Module paths are found from the folder of the entry script (the file
//! given to `mur`), so a file has the same module path wherever it is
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
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::syntax::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Declarations every program has, written in Murmur. They keep their
/// plain names, like the entry script's.
pub const BUILT_IN: &str = "class Pair<A, B> {\n    first: A\n    second: B\n}\n";

/// The name shown for the file of built-in declarations.
pub const BUILT_IN_FILE: &str = "<built-in>";

/// The names `BUILT_IN` declares, left out of summaries and outlines.
pub const BUILT_IN_NAMES: [&str; 1] = ["Pair"];

/// The library modules written in Murmur, imported by name like a project's
/// own files (`from path import join`) when the project has no file of that
/// name.
const LIBRARY: [(&str, &str); 6] = [
    ("http", include_str!("../library/http.mur")),
    ("json", include_str!("../library/json.mur")),
    ("path", include_str!("../library/path.mur")),
    ("random", include_str!("../library/random.mur")),
    ("sql", include_str!("../library/sql.mur")),
    ("time", include_str!("../library/time.mur")),
];

/// Functions of library modules that the compiler provides itself, by
/// module, and whether they are private to the module (used by its Murmur
/// code only).
const COMPILER_FUNCTIONS: [(&str, &[&str], bool); 9] = [
    ("http", &["http_read", "http_write"], true),
    ("sql", &["sql_run"], true),
    ("json", &["to_json"], false),
    ("json", &["code_of", "character_of"], true),
    ("files", &FILE_FUNCTIONS, false),
    ("system", &SYSTEM_FUNCTIONS, false),
    ("random", &["system_seed"], true),
    ("time", &["now"], false),
    ("time", &["local_zone", "zone_data", "pause"], true),
];

/// Whether a full name (`json.Json`, `time.Date.of`) belongs to a library
/// module.
pub fn is_library_name(name: &str) -> bool {
    LIBRARY.iter().any(|(module, _)| {
        name.strip_prefix(module)
            .is_some_and(|rest| rest.starts_with('.'))
    })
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
pub const FILE_FUNCTIONS: [&str; 7] = [
    "read_file",
    "write_file",
    "append_file",
    "delete_file",
    "file_exists",
    "list_folder",
    "create_folder",
];

/// The functions of the built-in `system` module: the program's
/// command-line arguments and its environment variables.
pub const SYSTEM_FUNCTIONS: [&str; 2] = ["arguments", "environment"];

/// Library modules made only of functions the compiler provides, with no
/// Murmur source.
const VIRTUAL_MODULES: [&str; 2] = ["files", "system"];

/// The built-in function a name in the merged program stands for, by its
/// short name: `print`, `read_line` and `panic` are always there; the file
/// functions come from `files`.
pub fn built_in_function(name: &str) -> Option<&'static str> {
    if let Some((module, short)) = name.rsplit_once('.') {
        return COMPILER_FUNCTIONS
            .iter()
            .filter(|(owner, _, _)| *owner == module)
            .flat_map(|(_, functions, _)| functions.iter().copied())
            .find(|function| *function == short);
    }
    ["print", "read_line", "panic"]
        .into_iter()
        .find(|function| *function == name)
}

/// The extension of Murmur files.
pub const EXTENSION: &str = "mur";

/// The entry script and every file it imports, merged into one program.
pub struct Loaded {
    pub program: Program,
    pub sources: SourceMap,
}

/// One file of the program.
struct Module {
    /// `geometry.shapes`; empty for the entry script.
    name: String,
    program: Program,
    /// Its top-level names (`area`, `Circle`, `Shape`), with where each is
    /// declared.
    declared: HashMap<String, Span>,
    private: HashSet<String>,
}

/// Loads the program whose entry script is `path`, holding `text`. On
/// failure, returns the errors with the files read so far, to render them.
pub fn load(path: &str, text: String) -> Result<Loaded, (Vec<Diagnostic>, SourceMap)> {
    // `hello.mur` has an empty parent, which stands for the current folder.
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
    let root = root.to_path_buf();
    let entry_path = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let entry_name = entry_module_name(&root, Path::new(path));
    let (program, mut diagnostics) = parser::parse_program_at(&text, 0);
    let mut sources = SourceMap::single(SourceFile::new(path, text));
    let mut modules = vec![Module::new(entry_name.clone(), program)];
    let mut index_of: HashMap<String, usize> = HashMap::new();
    index_of.insert(entry_name, 0);

    // Read every imported file, breadth first.
    let mut next = 0;
    while next < modules.len() {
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
            let name = match module_name(&modules[next].name, &import) {
                Ok(name) => name,
                Err(diagnostic) => {
                    diagnostics.push(diagnostic);
                    continue;
                }
            };
            if index_of.contains_key(&name) {
                continue;
            }
            let file = module_file(&root, &name);
            let shown = file.display().to_string();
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
            let library = if import.level == 0 && VIRTUAL_MODULES.contains(&name.as_str()) {
                Some("")
            } else {
                library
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
                // Declared by the compiler, not in Murmur.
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

    // Imported files only declare things.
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

    // What each name of each file stands for.
    let mut renames: Vec<HashMap<String, String>> = Vec::new();
    for module in &modules {
        let mut names: HashMap<String, String> = module
            .declared
            .keys()
            .map(|name| (name.clone(), module.full_name(name)))
            .collect();
        let mut imported: HashMap<String, Span> = HashMap::new();
        for item in &module.program.items {
            let Item::Import(import) = item else { continue };
            let Ok(target) = module_name(&module.name, import) else {
                continue;
            };
            let Some(&target) = index_of.get(&target) else {
                continue;
            };
            let Some(target) = modules.get(target) else {
                continue; // not found, already reported
            };
            for name in &import.names {
                let Some(&declared) = target.declared.get(&name.name) else {
                    let mut diagnostic = Diagnostic::error(
                        format!("`{}` has no `{}`", target.name, name.name),
                        name.span,
                    )
                    .with_label("not declared there");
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
                if target.private.contains(&name.name) {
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
                if let Some(&earlier) = module.declared.get(&name.name) {
                    diagnostics.push(
                        Diagnostic::error(
                            format!("`{}` is already declared in this file", name.name),
                            name.span,
                        )
                        .with_label("imported here")
                        .with_related(earlier, "declared here"),
                    );
                    continue;
                }
                let full = target.full_name(&name.name);
                if let Some(&earlier) = imported.get(&name.name) {
                    if names.get(&name.name) != Some(&full) {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("`{}` is imported twice", name.name),
                                name.span,
                            )
                            .with_label("imported again here")
                            .with_related(earlier, "first imported here"),
                        );
                    }
                    continue;
                }
                imported.insert(name.name.clone(), name.span);
                names.insert(name.name.clone(), full);
            }
        }
        renames.push(names);
    }
    if !diagnostics.is_empty() {
        return Err((diagnostics, sources));
    }

    // Rename, and merge: the entry script first, so that its statements
    // stay the program's.
    let mut items = Vec::new();
    let mut private = Vec::new();
    for (module, names) in modules.into_iter().zip(renames) {
        let mut renamer = Renamer {
            names,
            locals: Vec::new(),
            type_parameters: Vec::new(),
            calls: HashMap::new(),
            replacements: HashMap::new(),
        };
        for mut item in module.program.items {
            if matches!(item, Item::Import(_)) {
                continue;
            }
            renamer.item(&mut item);
            items.push(item);
        }
        private.extend(module.program.private);
    }
    // The built-in declarations written in Murmur, after the program's own.
    let base = sources.end() + 1;
    let (built_in, errors) = parser::parse_program_at(BUILT_IN, base);
    debug_assert!(errors.is_empty(), "the built-in declarations parse");
    sources
        .files
        .push(SourceFile::new(BUILT_IN_FILE, BUILT_IN.to_string()).at(base));
    items.extend(built_in.items);
    let mut program = Program { items, private };
    // `Shape.Circle` where `Shape` was imported is resolved only now.
    crate::enums::resolve(&mut program);
    Ok(Loaded { program, sources })
}

impl Module {
    fn new(name: String, program: Program) -> Self {
        let mut declared = HashMap::new();
        for item in &program.items {
            let name = match item {
                Item::Function(function) => &function.name,
                Item::Class(class) => &class.name,
                Item::Enum(enumeration) => &enumeration.name,
                Item::TypeDeclaration(declaration) => &declaration.name,
                Item::Database(database) => {
                    // The tables are declared names too.
                    for member in &database.members {
                        if let DatabaseMember::Table(table) = member {
                            declared
                                .entry(table.name.name.clone())
                                .or_insert(table.name.span);
                        }
                    }
                    &database.name
                }
                Item::Statement(_) | Item::Import(_) => continue,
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
        }
    }

    /// The name a declaration of this file has in the merged program.
    fn full_name(&self, name: &str) -> String {
        if self.name.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.name)
        }
    }
}

/// `geometry.shapes` for `root/geometry/shapes.mur`; empty for a file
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
fn module_name(importer: &str, import: &Import) -> Result<String, Diagnostic> {
    let mut parts: Vec<&str> = Vec::new();
    if import.level > 0 {
        // The importing file's folder: its name without its last part.
        parts = importer
            .split('.')
            .filter(|part| !part.is_empty())
            .collect();
        parts.pop();
        for _ in 1..import.level {
            if parts.pop().is_none() {
                return Err(Diagnostic::error(
                    "this import goes above the entry script's folder",
                    import.span,
                )
                .with_label("too many dots")
                .with_help(
                    "modules are found from the folder of the script being run; \
                     each dot after the first goes up one folder",
                ));
            }
        }
    }
    parts.extend(import.path.iter().map(|part| part.name.as_str()));
    Ok(parts.join("."))
}

/// `root/geometry/shapes.mur` for `geometry.shapes`.
fn module_file(root: &Path, name: &str) -> PathBuf {
    let mut file = root.to_path_buf();
    for part in name.split('.') {
        file.push(part);
    }
    file.set_extension(EXTENSION);
    file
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
}

/// Renames the names of generated declarations (`names`: name as written ->
/// full name) and points the calls at `calls` (by span) to new functions.
pub fn rename_items(
    items: &mut [Item],
    names: HashMap<String, String>,
    calls: HashMap<Span, String>,
) {
    let mut renamer = Renamer {
        names,
        locals: Vec::new(),
        type_parameters: Vec::new(),
        calls,
        replacements: HashMap::new(),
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
        names: HashMap::new(),
        locals: Vec::new(),
        type_parameters: Vec::new(),
        calls: HashMap::new(),
        replacements: replacements.clone(),
    };
    for item in items {
        renamer.item(item);
    }
}

impl Renamer {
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
        self.locals.push(HashSet::new());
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
                self.type_expression(&mut declaration.value);
            }
            Item::Statement(statement) => {
                // Top-level bindings of the entry script are not visible in
                // functions, so each statement is its own scope here; they
                // stay in scope for the statements after them.
                if self.locals.is_empty() {
                    self.locals.push(HashSet::new());
                }
                self.statement(statement);
            }
            Item::Database(database) => {
                self.rename(&mut database.name);
                let saved = std::mem::take(&mut self.locals);
                self.expression(&mut database.location);
                for member in &mut database.members {
                    match member {
                        DatabaseMember::Table(table) => {
                            self.rename(&mut table.name);
                            for column in &mut table.columns {
                                self.type_expression(&mut column.field.type_expression);
                                if let Some(default) = &mut column.field.default {
                                    self.expression(default);
                                }
                            }
                        }
                        DatabaseMember::Trigger(trigger) => self.rename(&mut trigger.table),
                        DatabaseMember::View(_) => {}
                    }
                }
                self.locals = saved;
            }
            Item::Import(_) => {}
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
            TypeKind::Unit => {}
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
                let first = name.split('.').next().unwrap_or(name);
                if !self.is_local(first)
                    && let Some(full) = self.full(name)
                {
                    *name = full;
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
                self.expression(callee);
                for argument in arguments {
                    self.expression(&mut argument.value);
                }
            }
            ExpressionKind::Field { object, .. } => self.expression(object),
            ExpressionKind::Index { object, index } => {
                self.expression(object);
                self.expression(index);
            }
            ExpressionKind::PassUp(inner) | ExpressionKind::Fail(inner) => self.expression(inner),
            ExpressionKind::Presence {
                subject,
                then_block,
                else_block,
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
            "main.mur",
            "from path import join\nprint(join(\"a\", \"b\"))\n",
        )])
        .unwrap_or_else(|errors| panic!("{errors:?}"));
        assert!(
            loaded
                .sources
                .files
                .iter()
                .any(|file| file.name == "<library>/path.mur")
        );
    }

    #[test]
    fn a_project_file_named_like_a_library_module_is_an_error() {
        let errors = load_with_files(&[
            ("main.mur", "from path import join\n"),
            ("path.mur", "fun join() -> Int { 1 }\n"),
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
        let errors = load_with_files(&[("main.mur", "from .path import join\n")])
            .err()
            .expect("there is no project file");
        assert!(errors[0].message.contains("cannot find the module `path`"));
    }
}
