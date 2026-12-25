//! Completion: the members of a value after `.`, the names in scope, the
//! keywords, the modules and names of an import, and the tables a
//! database can list.
//!
//! The text being typed rarely checks as it is: `user.` has no member yet.
//! The document is checked with a made-up name put where the member will
//! be, and if it still does not load, with the rest of the line left out
//! and its brackets closed. Names in scope fall back to the document as
//! written when nothing checks.

use super::*;
use crate::types::Members;
use std::sync::Arc;

/// Stands for the name being typed, so that the text parses.
const PLACEHOLDER: &str = "destrier_completion_";

/// The words that start a construct, offered with the names in scope.
const KEYWORDS: [&str; 24] = [
    "fun", "class", "enum", "type", "if", "else", "match", "for", "in", "return", "fail", "true",
    "false", "none", "is", "self", "from", "import", "private", "expose", "atomic", "with",
    "database", "table",
];

/// What a table's class can do, besides its columns (see the sql module).
const TABLE_FUNCTIONS: [&str; 11] = [
    "create", "get", "filter", "exclude", "order_by", "limit", "skip", "all", "first", "count",
    "exists",
];

/// Whether a table has a `Translated<T>` column.
fn translated(table: &Table) -> bool {
    table.columns.iter().any(|column| {
        matches!(&column.field.type_expression.kind, TypeKind::Named { name, .. } if name.name == "Translated")
    })
}

/// The functions every file can call.
const BUILT_IN_FUNCTIONS: [&str; 4] = ["print", "eprint", "read_line", "panic"];

// The kinds the protocol gives completion items.
const METHOD: u32 = 2;
const FUNCTION: u32 = 3;
const FIELD: u32 = 5;
const VARIABLE: u32 = 6;
const CLASS: u32 = 7;
const INTERFACE: u32 = 8;
const MODULE: u32 = 9;
const KEYWORD: u32 = 14;
const FOLDER: u32 = 19;
const ENUM: u32 = 13;
const ENUM_MEMBER: u32 = 20;
const STRUCT: u32 = 22;

fn item(label: &str, kind: u32, detail: Option<String>) -> Value {
    match detail {
        Some(detail) => json!({ "label": label, "kind": kind, "detail": detail }),
        None => json!({ "label": label, "kind": kind }),
    }
}

impl Server {
    pub(super) fn completion(&self, uri: &str, position: (usize, usize)) -> Value {
        let Some(text) = self.text(uri) else {
            return Value::Null;
        };
        let offset = offset_of(&text, position);
        if in_comment_or_string(&text, offset) {
            return json!({ "isIncomplete": false, "items": [] });
        }
        let line_start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
        let line = &text[line_start..offset];
        let items = if let Some(items) = self.import_completion(uri, line) {
            items
        } else {
            let typed = word_before(&text, offset);
            let before = offset - typed.len();
            if text[..before].ends_with('.') {
                self.member_completion(uri, &text, before)
            } else if line.trim_start().starts_with("table ")
                && line.trim_start()["table ".len()..].trim() == typed
                && in_database(&text, line_start)
            {
                self.table_completion(uri, &text)
            } else {
                self.name_completion(uri, &text, before)
            }
        };
        json!({ "isIncomplete": false, "items": items })
    }

    /// The document checked with `text` in its place: first as it is with
    /// the placeholder at `at`, then with the rest of the line left out.
    fn analyze_typed(&self, uri: &str, text: &str, at: usize, name: bool) -> Option<Analysis> {
        let with_placeholder = |rest: &str| {
            let mut patched = text[..at].to_string();
            if name {
                patched.push_str(PLACEHOLDER);
            }
            patched.push_str(rest);
            patched
        };
        let after = &text[at..];
        let line_end = after.find('\n').unwrap_or(after.len());
        let typed_end = after
            .char_indices()
            .find(|(_, character)| !(character.is_alphanumeric() || *character == '_'))
            .map_or(after.len(), |(index, _)| index);
        let closing = closers(&text[text[..at].rfind('\n').map_or(0, |index| index + 1)..at]);
        let attempts = [
            with_placeholder(after),
            with_placeholder(&format!(
                "{}{closing}{}",
                &after[..typed_end],
                &after[line_end..]
            )),
        ];
        for attempt in attempts {
            if let Some(analysis) = self.analyze_text(uri, attempt)
                && analysis.checked.is_some()
            {
                return Some(analysis);
            }
        }
        None
    }

    /// `value.`: the fields and methods of the value's type; `User.`: the
    /// columns and functions of the table; `Shape.`: the variants and
    /// functions of the enum; `Circle.`: the class's functions.
    fn member_completion(&self, uri: &str, text: &str, at: usize) -> Vec<Value> {
        let typed = word_after(text, at);
        let Some(analysis) = self.analyze_typed(uri, text, at, typed.is_empty()) else {
            return Vec::new();
        };
        let Some((program, checked)) = &analysis.checked else {
            return Vec::new();
        };
        let Some(file) = analysis.document_file() else {
            return Vec::new();
        };
        let index = Index::build(program);
        let at = file.base + at;
        let Some((_, _, object)) = index.fields.iter().find(|(span, _, _)| span.start == at) else {
            return Vec::new();
        };
        let types = &checked.types;
        let mut items = Vec::new();
        if let Some(name) = index.name_at(*object) {
            // A table, class or enum named: what it declares.
            if let Some(table) = index.tables.get(name) {
                for column in &table.columns {
                    let written = text_of_span(&analysis.sources, column_span(column));
                    items.push(item(&column.field.name.name, FIELD, Some(written)));
                }
                for function in TABLE_FUNCTIONS {
                    items.push(item(
                        function,
                        FUNCTION,
                        Some(format!("{}.{function}", short_name(name))),
                    ));
                }
                if translated(table) {
                    items.push(item("language", FUNCTION, None));
                }
                return items;
            }
            // `Shop.query(sql)`, `Shop.execute(sql)`.
            if program
                .items
                .iter()
                .any(|item| matches!(item, Item::Database(database) if database.name.name == *name))
            {
                return vec![
                    item("query", FUNCTION, None),
                    item("execute", FUNCTION, None),
                ];
            }
            if index.enums.contains(name) {
                if let Some(info) = types.enums.iter().find(|info| info.name == *name) {
                    for variant in &info.variants {
                        let variant = short_name(&types.classes[*variant].name).to_string();
                        items.push(item(&variant, ENUM_MEMBER, None));
                    }
                    for signature in &info.static_methods {
                        items.push(signature_item(types, signature, FUNCTION));
                    }
                    let plain = info
                        .variants
                        .iter()
                        .all(|variant| types.classes[*variant].fields.is_empty());
                    for name in ["variants", "named"] {
                        if plain && !items.iter().any(|item| item["label"] == name) {
                            items.push(item(name, FUNCTION, None));
                        }
                    }
                }
                return items;
            }
            if let Some(info) = types.classes.iter().find(|info| info.name == *name) {
                for signature in &info.static_methods {
                    items.push(signature_item(types, signature, FUNCTION));
                }
                return items;
            }
        }
        let Some(ty) = checked.expression_types.get(object) else {
            return items;
        };
        // The private members of another file's class are not offered.
        let hidden = |name: &str| {
            let Type::Class(class) = ty else {
                return false;
            };
            let private = types.private_member(*class, name);
            private.is_some_and(|(_, member)| {
                object.start < member.file.start || object.end > member.file.end
            })
        };
        if let Some(members) = types.members(ty) {
            let Members { fields, methods } = Arc::unwrap_or_clone(members);
            for (name, ty) in fields {
                if hidden(&name) {
                    continue;
                }
                items.push(item(
                    &name,
                    FIELD,
                    Some(format!("{name}: {}", types.display(&ty))),
                ));
            }
            for signature in methods.into_iter().filter(|method| !hidden(&method.name)) {
                items.push(signature_item(types, &signature, METHOD));
            }
        }
        // A row: its columns as declared, and what a row can do.
        if let Type::Class(id) = ty
            && let Some(table) = index.tables.get(&types.classes[*id].name)
        {
            for column in &table.columns {
                let name = &column.field.name.name;
                if !items.iter().any(|item| item["label"] == *name) {
                    let written = text_of_span(&analysis.sources, column_span(column));
                    items.push(item(name, FIELD, Some(written)));
                }
            }
            items.retain(|item| {
                item["label"]
                    .as_str()
                    .is_some_and(|label| !TABLE_FUNCTIONS.contains(&label))
            });
            for method in ["save", "delete"] {
                items.push(item(method, METHOD, None));
            }
            if translated(table) {
                items.push(item("translate", METHOD, None));
            }
        }
        let mut seen = HashSet::default();
        items.retain(|item| seen.insert(item["label"].as_str().unwrap_or_default().to_string()));
        items.retain(|item| {
            item["label"]
                .as_str()
                .is_some_and(|label| !label.contains('#'))
        });
        items
    }

    /// The names in scope at `at`, with the keywords and built-in
    /// functions.
    fn name_completion(&self, uri: &str, text: &str, at: usize) -> Vec<Value> {
        let mut items: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::default();
        let mut add = |items: &mut Vec<Value>, label: &str, kind: u32, detail: Option<String>| {
            if !label.is_empty() && !label.contains(['.', '#']) && seen.insert(label.to_string()) {
                items.push(item(label, kind, detail));
            }
        };
        let typed = word_after(text, at);
        let checked = self.analyze_typed(uri, text, at, typed.is_empty());
        // Locals visible here, nearest first.
        match &checked {
            Some(analysis) => {
                if let (Some((program, checked)), Some(file)) =
                    (&analysis.checked, analysis.document_file())
                {
                    let index = Index::build(program);
                    for (name, ty) in visible_locals(&index, file.base + at) {
                        let detail = ty.and_then(|value| checked.expression_types.get(&value));
                        let detail =
                            detail.map(|ty| format!("{name}: {}", checked.types.display(ty)));
                        add(&mut items, &name, VARIABLE, detail);
                    }
                }
            }
            None => {
                let mut blanked = text.to_string();
                let line_start = text[..at].rfind('\n').map_or(0, |index| index + 1);
                let line_end = text[at..].find('\n').map_or(text.len(), |index| at + index);
                blanked.replace_range(line_start..line_end, &" ".repeat(line_end - line_start));
                let (program, _) = parser::parse_as_written(&blanked);
                let index = Index::build(&program);
                for (name, _) in visible_locals(&index, at) {
                    add(&mut items, &name, VARIABLE, None);
                }
            }
        }
        // The file's declarations and imported names.
        let (written, _) = parser::parse_as_written(text);
        for (name, kind, detail) in declared_names(&written, text) {
            add(&mut items, &name, kind, detail);
        }
        for item in &written.items {
            if let Item::Import(import) = item {
                for name in &import.names {
                    let (bound, _) = name.bound();
                    let module: Vec<&str> =
                        import.path.iter().map(|part| part.name.as_str()).collect();
                    let detail = format!(
                        "from {}{} import {}",
                        ".".repeat(import.level),
                        module.join("."),
                        name.name
                    );
                    add(&mut items, bound, imported_kind(bound), Some(detail));
                }
            }
        }
        for function in BUILT_IN_FUNCTIONS {
            add(&mut items, function, FUNCTION, None);
        }
        for keyword in KEYWORDS {
            add(&mut items, keyword, KEYWORD, None);
        }
        items
    }

    /// `table |` in a database: the tables declared at the top level of
    /// the file or imported into it that the database does not list yet.
    fn table_completion(&self, uri: &str, text: &str) -> Vec<Value> {
        let (written, _) = parser::parse_as_written(text);
        let mut listed: HashSet<String> = HashSet::default();
        for item in &written.items {
            if let Item::Database(database) = item {
                for member in &database.members {
                    match member {
                        DatabaseMember::Table(table) => {
                            listed.insert(table.name.name.clone());
                        }
                        DatabaseMember::Listed(name) => {
                            listed.insert(name.name.clone());
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut items = Vec::new();
        for item in &written.items {
            if let Item::Table(table) = item
                && !listed.contains(&table.name.name)
            {
                items.push(item_of_table(&table.name.name));
            }
        }
        // Imported names that are tables in their file.
        for item in &written.items {
            if let Item::Import(import) = item {
                let module: Vec<&str> = import.path.iter().map(|part| part.name.as_str()).collect();
                let Some((text, _)) = self.module_text(uri, import.level, &module.join(".")) else {
                    continue;
                };
                let (program, _) = parser::parse_as_written(&text);
                for name in &import.names {
                    let (bound, _) = name.bound();
                    let is_table = program.items.iter().any(
                        |item| matches!(item, Item::Table(table) if table.name.name == name.name),
                    );
                    if is_table && !listed.contains(bound) {
                        items.push(item_of_table(bound));
                    }
                }
            }
        }
        items
    }

    /// The folder an import with `level` dots looks in.
    fn import_folder(&self, document: &Path, level: usize) -> Option<PathBuf> {
        if level == 0 {
            return match &self.root {
                Some(root) if document.starts_with(root) => Some(root.clone()),
                _ => Some(document.parent()?.to_path_buf()),
            };
        }
        let mut folder = document.parent()?.to_path_buf();
        for _ in 1..level {
            folder = folder.parent()?.to_path_buf();
        }
        Some(folder)
    }

    /// The text of the module an import of the document names, and
    /// whether it is a library module.
    fn module_text(&self, uri: &str, level: usize, module: &str) -> Option<(String, bool)> {
        let mut file = self.import_folder(&uri_to_path(uri)?, level)?;
        for part in module.split('.') {
            file.push(part);
        }
        file.set_extension(crate::modules::EXTENSION);
        match self.text(&path_to_uri(&file)) {
            Some(text) => Some((text, false)),
            None if level == 0 => Some((modules::library_module(module)?.to_string(), true)),
            None => None,
        }
    }

    /// In `from geometry.sh` the modules, in `from geometry.shapes import`
    /// the names the module declares. None outside an import.
    fn import_completion(&self, uri: &str, line: &str) -> Option<Vec<Value>> {
        let rest = line.trim_start().strip_prefix("from ")?;
        let rest = rest.trim_start();
        let level = rest.len() - rest.trim_start_matches('.').len();
        let rest = &rest[level..];
        let document = uri_to_path(uri)?;
        let base = self.import_folder(&document, level)?;
        match rest.split_once(char::is_whitespace) {
            // `from geometry.sh|`: the files and folders of `geometry`.
            None => {
                let parts: Vec<&str> = rest.split('.').collect();
                let mut folder = base;
                for part in &parts[..parts.len() - 1] {
                    folder.push(part);
                }
                let mut items = Vec::new();
                let mut entries: Vec<PathBuf> = std::fs::read_dir(&folder)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .collect();
                entries.sort();
                for path in entries {
                    let name = path
                        .file_stem()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if name.starts_with('.') || !is_identifier(&name) || path == document {
                        continue;
                    }
                    if path.is_dir() {
                        if path.file_name().is_some_and(|name| name != "migrations") {
                            items.push(item(&name, FOLDER, None));
                        }
                    } else if path
                        .extension()
                        .is_some_and(|extension| extension == crate::modules::EXTENSION)
                    {
                        items.push(item(&name, MODULE, None));
                    }
                }
                if level == 0 && parts.len() == 1 {
                    for name in modules::library_names() {
                        items.push(item(name, MODULE, Some("library".to_string())));
                    }
                }
                Some(items)
            }
            // `from geometry.shapes import a, |`: what it declares.
            Some((module, names)) => {
                let names = names.trim_start().strip_prefix("import")?;
                let written: HashSet<&str> = names
                    .split(',')
                    .filter_map(|name| name.split_whitespace().next())
                    .collect();
                let Some((text, library)) = self.module_text(uri, level, module) else {
                    return Some(Vec::new());
                };
                let (program, _) = parser::parse_as_written(&text);
                let private: HashSet<&str> = program
                    .private
                    .iter()
                    .map(|name| name.name.as_str())
                    .collect();
                let mut items = Vec::new();
                for (name, kind, detail) in declared_names(&program, &text) {
                    if !private.contains(name.as_str()) && !written.contains(name.as_str()) {
                        items.push(item(&name, kind, detail));
                    }
                }
                if library {
                    for function in modules::compiler_functions(module) {
                        if !written.contains(function) {
                            items.push(item(function, FUNCTION, None));
                        }
                    }
                }
                Some(items)
            }
        }
    }
}

/// The locals visible at `offset`, nearest first, with the span of the
/// value of those that are bindings.
fn visible_locals(index: &Index, offset: usize) -> Vec<(String, Option<Span>)> {
    let within = |outer: &Span| outer.start <= offset && offset <= outer.end;
    let in_declaration = index
        .declarations
        .iter()
        .any(|(_, _, declaration)| within(declaration));
    let mut visible: Vec<&(String, Span, Span)> = index
        .locals
        .iter()
        .filter(|(name, definition, scope)| {
            let in_scope = if *scope == TOP_LEVEL {
                !in_declaration
            } else {
                within(scope)
            };
            in_scope && definition.end <= offset && !name.starts_with(PLACEHOLDER)
        })
        .collect();
    visible.sort_by_key(|(_, definition, _)| std::cmp::Reverse(definition.start));
    visible
        .into_iter()
        .map(|(name, definition, _)| {
            let value = index
                .bindings
                .iter()
                .find(|(binding, _)| binding.span == *definition)
                .map(|(_, value)| *value);
            (name.clone(), value)
        })
        .collect()
}

/// The top-level names a file declares as written, with their kind and
/// how completion describes them.
fn declared_names(program: &Program, text: &str) -> Vec<(String, u32, Option<String>)> {
    let mut names = Vec::new();
    let signature = |span: Span| Some(signature_text(text, span));
    for item in &program.items {
        let item = match item {
            Item::Annotated(annotated) => annotated.item.as_ref(),
            item => item,
        };
        match item {
            Item::Function(function) if !function.name.name.contains('.') => {
                names.push((
                    function.name.name.clone(),
                    FUNCTION,
                    signature(function.span),
                ));
            }
            Item::Class(class) if !class.name.name.contains('.') => {
                names.push((class.name.name.clone(), CLASS, signature(class.span)));
            }
            Item::Enum(enumeration) => {
                names.push((
                    enumeration.name.name.clone(),
                    ENUM,
                    signature(enumeration.span),
                ));
            }
            Item::TypeDeclaration(declaration) => {
                names.push((
                    declaration.name.name.clone(),
                    INTERFACE,
                    signature(declaration.span),
                ));
            }
            Item::Table(table) => names.push((
                table.name.name.clone(),
                STRUCT,
                Some(format!("table {}", table.name.name)),
            )),
            Item::Database(database) => {
                names.push((
                    database.name.name.clone(),
                    MODULE,
                    Some(format!("database {}", database.name.name)),
                ));
                for member in &database.members {
                    if let DatabaseMember::Table(table) = member {
                        names.push((
                            table.name.name.clone(),
                            STRUCT,
                            Some(format!("table {}", table.name.name)),
                        ));
                    }
                }
            }
            Item::App(app) => names.push((app.name.name.clone(), VARIABLE, None)),
            _ => {}
        }
    }
    names
}

fn item_of_table(name: &str) -> Value {
    item(name, STRUCT, Some(format!("table {name}")))
}

/// Imported names starting with a capital are classes, tables or enums.
fn imported_kind(name: &str) -> u32 {
    if name.starts_with(char::is_uppercase) {
        CLASS
    } else {
        FUNCTION
    }
}

fn signature_item(
    types: &crate::types::Types,
    signature: &crate::types::Signature,
    kind: u32,
) -> Value {
    item(
        &signature.name,
        kind,
        Some(types.display_signature(signature)),
    )
}

fn text_of_span(sources: &SourceMap, span: Span) -> String {
    let file = sources.file(span.start);
    file.text[span.start - file.base..span.end - file.base].to_string()
}

/// The part of a name written just before `offset`.
fn word_before(text: &str, offset: usize) -> &str {
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, character)| character.is_alphanumeric() || *character == '_')
        .last()
        .map_or(offset, |(index, _)| index);
    &text[start..offset]
}

/// The name written from `offset` on.
fn word_after(text: &str, offset: usize) -> &str {
    let end = text[offset..]
        .char_indices()
        .find(|(_, character)| !(character.is_alphanumeric() || *character == '_'))
        .map_or(text.len(), |(index, _)| offset + index);
    &text[offset..end]
}

/// The brackets that close those `line` leaves open, innermost first.
fn closers(line: &str) -> String {
    let mut open = Vec::new();
    let mut in_string = false;
    for character in line.chars() {
        match character {
            '"' => in_string = !in_string,
            '(' | '[' | '{' if !in_string => open.push(character),
            ')' | ']' | '}' if !in_string => {
                open.pop();
            }
            _ => {}
        }
    }
    open.iter()
        .rev()
        .map(|bracket| match bracket {
            '(' => ')',
            '[' => ']',
            _ => '}',
        })
        .collect()
}

/// Whether the line starting at `line_start` is inside a `database` block.
fn in_database(text: &str, line_start: usize) -> bool {
    let (program, _) = parser::parse_as_written(text);
    program.items.iter().any(|item| {
        matches!(item, Item::Database(database)
            if database.span.start < line_start && line_start < database.span.end)
    }) || {
        // A database still being written: the last top-level line opening a
        // block before this one declares a database.
        text[..line_start]
            .lines()
            .rev()
            .find(|line| !line.starts_with([' ', '\t']) && !line.trim().is_empty())
            .is_some_and(|line| line.starts_with("database "))
    }
}

/// Whether `offset` is in a comment, or in a string outside its `{...}`
/// parts.
fn in_comment_or_string(text: &str, offset: usize) -> bool {
    if crate::lexer::comments(text)
        .iter()
        .any(|comment| comment.start < offset && offset <= comment.end)
    {
        return true;
    }
    let line_start = text[..offset].rfind('\n').map_or(0, |index| index + 1);
    let mut in_string = false;
    let mut depth = 0;
    let mut escaped = false;
    for character in text[line_start..offset].chars() {
        if in_string && depth == 0 {
            match character {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                '{' => depth = 1,
                _ => {}
            }
        } else if in_string {
            match character {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        } else if character == '"' {
            in_string = true;
        }
    }
    in_string && depth == 0
}
