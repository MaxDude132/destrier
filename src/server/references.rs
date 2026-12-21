//! Find references and rename: every place a declaration's name is
//! written, in the document and in the other files of the workspace.
//!
//! The declaration under the cursor is found in the document's own
//! analysis. Its uses in other files are found by checking each file of the
//! workspace that contains the name (with what it imports) and keeping the
//! names that stand for the same declaration: the same file and position.

use super::*;

/// Where a declaration's name is: its file and its position in that file.
type Place = (PathBuf, usize);

/// What find references and rename found.
pub(super) struct Found {
    /// The declaration's name as written.
    pub name: String,
    /// The places, each with its file's URI and text, and how a rename
    /// rewrites it.
    pub places: Vec<FoundPlace>,
    /// The workspace files that contain the name but could not be checked.
    pub unchecked: Vec<PathBuf>,
    /// The declaration, when it is in a file of the program.
    pub declaration: Option<(String, Span)>,
}

pub(super) struct FoundPlace {
    pub uri: String,
    pub text: String,
    /// The name's span in the file: only the part that is the name, as in
    /// `Shape` of `Shape.Circle`, or `user` of `user_id`.
    pub span: Span,
    pub form: Form,
}

/// What is under the cursor: the declaration it stands for, and the name
/// written there.
pub(super) struct Target {
    place: Place,
    /// The declaration's name as written.
    name: String,
    /// The name as written at the cursor, which may be an `as` name.
    written: String,
    /// The span of the name at the cursor, in the document.
    pub span: Span,
    /// A local binding or parameter: its uses are all in this declaration.
    local: bool,
}

impl Server {
    /// The declaration under the cursor.
    pub(super) fn target(&self, uri: &str, position: (usize, usize)) -> Option<(Target, Analysis)> {
        let analysis = self.analyze(uri, false)?;
        let target = {
            let (program, checked) = analysis.checked.as_ref()?;
            let file = analysis.document_file()?;
            let offset = file.base + offset_of(&file.text, position);
            let index = Index::build(program);
            let occurrences = index.occurrences(checked);
            let found = occurrences
                .iter()
                .filter(|occurrence| {
                    occurrence.span.start <= offset && offset <= occurrence.span.end
                })
                .min_by_key(|occurrence| occurrence.span.end - occurrence.span.start)?;
            let place = place_of(&analysis.sources, found.target)?;
            let declared = analysis.sources.file(found.target.start);
            let name = text_of(declared, found.target).to_string();
            // The word at the cursor, within `Shape.Circle`.
            let written_span = word_at(&file.text, offset - file.base)?;
            let written = file.text[written_span.range()].to_string();
            let (written, span) = match written.strip_suffix("_id") {
                Some(column) if column == name => (
                    column.to_string(),
                    Span::new(written_span.start, written_span.start + column.len()),
                ),
                _ => (written, written_span),
            };
            let local = index
                .locals
                .iter()
                .any(|(_, definition, _)| *definition == found.target)
                && !index
                    .declarations
                    .iter()
                    .any(|(_, span, _)| *span == found.target);
            Target {
                place,
                name,
                written,
                span,
                local,
            }
        };
        Some((target, analysis))
    }

    /// Every place the declaration under the cursor is written.
    pub(super) fn find_all(&self, uri: &str, position: (usize, usize)) -> Option<Found> {
        let (target, analysis) = self.target(uri, position)?;
        // At an `as` name, only the file that writes it uses that name.
        let alias = target.written != target.name;
        let wanted = if alias { &target.written } else { &target.name };
        let mut places: Vec<FoundPlace> = Vec::new();
        let mut seen: HashSet<(PathBuf, usize)> = HashSet::default();
        let mut unchecked = Vec::new();
        let mut declaration = None;
        let mut collect = |analysis: &Analysis, only: Option<&Path>| {
            let Some((program, checked)) = &analysis.checked else {
                return;
            };
            let index = Index::build(program);
            for occurrence in index.occurrences(checked) {
                if place_of(&analysis.sources, occurrence.target).as_ref() != Some(&target.place) {
                    continue;
                }
                let file = analysis.sources.file(occurrence.span.start);
                if is_made_up(&file.name) {
                    continue;
                }
                let path = canonical(Path::new(&file.name));
                if only.is_some_and(|only| canonical(only) != path) {
                    continue;
                }
                let Some(span) = name_within(file, occurrence.span, wanted) else {
                    continue;
                };
                if !seen.insert((path, span.start)) {
                    continue;
                }
                let uri = analysis.uri_of(file);
                if occurrence.span == occurrence.target && declaration.is_none() {
                    declaration = Some((uri.clone(), span));
                }
                places.push(FoundPlace {
                    uri,
                    text: file.text.clone(),
                    span,
                    form: occurrence.form,
                });
            }
        };
        if target.local || alias {
            collect(&analysis, Some(&analysis.document));
        } else {
            collect(&analysis, None);
            let mut done: HashSet<PathBuf> = HashSet::default();
            done.insert(canonical(&analysis.document));
            if let Some(owner) = migration_owner(&analysis.document) {
                done.insert(canonical(&owner));
            }
            for file in self.workspace_files(&analysis.document) {
                let path = canonical(&file);
                if !done.insert(path.clone()) {
                    continue;
                }
                // A migration file is checked with its database's file.
                if let Some(owner) = migration_owner(&path)
                    && !done.insert(canonical(&owner))
                {
                    continue;
                }
                let file_uri = path_to_uri(&path);
                let Some(text) = self.text(&file_uri) else {
                    continue;
                };
                if !contains_word(&text, &target.name) {
                    continue;
                }
                match self.analyze(&file_uri, false) {
                    Some(other) if other.checked.is_some() => collect(&other, None),
                    _ => unchecked.push(path),
                }
            }
        }
        places.sort_by(|a, b| (&a.uri, a.span.start).cmp(&(&b.uri, b.span.start)));
        if alias {
            // The `as` name in the import comes first.
            declaration = places.first().map(|place| (place.uri.clone(), place.span));
        }
        Some(Found {
            name: wanted.clone(),
            places,
            unchecked,
            declaration,
        })
    }

    pub(super) fn references(
        &self,
        uri: &str,
        position: (usize, usize),
        parameters: &Value,
    ) -> Value {
        let Some(found) = self.find_all(uri, position) else {
            return Value::Null;
        };
        let with_declaration = parameters["context"]["includeDeclaration"]
            .as_bool()
            .unwrap_or(true);
        let locations: Vec<Value> = found
            .places
            .iter()
            .filter(|place| {
                with_declaration
                    || found
                        .declaration
                        .as_ref()
                        .is_none_or(|(uri, span)| *uri != place.uri || *span != place.span)
            })
            .map(|place| json!({ "uri": place.uri, "range": range_json(&place.text, place.span) }))
            .collect();
        json!(locations)
    }

    /// The name a rename would change, so that the editor can show it.
    pub(super) fn prepare_rename(&self, uri: &str, position: (usize, usize)) -> Value {
        let Some((target, analysis)) = self.target(uri, position) else {
            return Value::Null;
        };
        if target.place.0.to_string_lossy().starts_with('<') {
            return Value::Null;
        }
        let Some(file) = analysis.document_file() else {
            return Value::Null;
        };
        json!({ "range": range_json(&file.text, target.span), "placeholder": target.written })
    }

    pub(super) fn rename(
        &self,
        uri: &str,
        position: (usize, usize),
        new_name: &str,
    ) -> Result<Value, String> {
        if !is_identifier(new_name) {
            return Err(format!("`{new_name}` is not a name"));
        }
        if crate::lexer::is_keyword(new_name) {
            return Err(format!("`{new_name}` is a keyword"));
        }
        let found = self
            .find_all(uri, position)
            .ok_or("there is nothing to rename here")?;
        if found.declaration.is_none() {
            return Err(format!(
                "`{}` is declared by the compiler or the library, not in this project",
                found.name
            ));
        }
        if let Some(file) = found.unchecked.first() {
            return Err(format!(
                "`{}` has errors: fix them before renaming, so that no use of `{}` is missed",
                crate::source::shown_path(file),
                found.name
            ));
        }
        let mut changes: serde_json::Map<String, Value> = serde_json::Map::new();
        for place in &found.places {
            // The span of `user_id` covers `user` only.
            let new_text = match place.form {
                Form::PatternField => format!("{new_name}: {}", found.name),
                Form::PatternLocal => format!("{}: {new_name}", found.name),
                Form::Plain => new_name.to_string(),
            };
            let edits = changes
                .entry(place.uri.clone())
                .or_insert_with(|| json!([]));
            edits
                .as_array_mut()
                .expect("a list of edits")
                .push(json!({ "range": range_json(&place.text, place.span), "newText": new_text }));
        }
        Ok(json!({ "changes": changes }))
    }

    /// The source files of the workspace, for the uses of a name in files
    /// the document does not import.
    pub(super) fn workspace_files(&self, document: &Path) -> Vec<PathBuf> {
        let root = match &self.root {
            Some(root) if document.starts_with(root) => root.clone(),
            _ => document.parent().map(Path::to_path_buf).unwrap_or_default(),
        };
        let mut files = Vec::new();
        source_files(&root, 0, &mut files);
        // Open documents outside the workspace too.
        for uri in self.documents.keys() {
            if let Some(path) = uri_to_path(uri) {
                files.push(path);
            }
        }
        files
    }
}

/// The `.dst` files under `folder`, leaving out hidden folders and build
/// output.
fn source_files(folder: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    if depth > 12 || files.len() > 5000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            if !name.starts_with('.')
                && !["target", "node_modules", "build", "dist"].contains(&name.as_str())
            {
                source_files(&path, depth + 1, files);
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension == crate::modules::EXTENSION)
        {
            files.push(path);
        }
    }
}

/// The file and position of a declaration's name.
fn place_of(sources: &SourceMap, span: Span) -> Option<Place> {
    let file = sources.file(span.start);
    let path = if is_made_up(&file.name) {
        PathBuf::from(&file.name)
    } else {
        canonical(Path::new(&file.name))
    };
    Some((path, span.start - file.base))
}

fn text_of(file: &crate::source::SourceFile, span: Span) -> &str {
    &file.text[span.start - file.base..span.end - file.base]
}

/// Within the text written at `span` (`name`, `Shape.Circle`, `user_id`),
/// the part that is `name`, in the file's own positions.
fn name_within(file: &crate::source::SourceFile, span: Span, name: &str) -> Option<Span> {
    let written = text_of(file, span);
    let start = span.start - file.base;
    let mut offset = 0;
    for part in written.split('.') {
        let trimmed = part.trim();
        let lead = part.len() - part.trim_start().len();
        let begin = start + offset + lead;
        if trimmed == name || trimmed.strip_suffix("_id") == Some(name) {
            return Some(Span::new(begin, begin + name.len()));
        }
        offset += part.len() + 1;
    }
    None
}

/// The span of the name the offset is in or just after.
pub(super) fn word_at(text: &str, offset: usize) -> Option<Span> {
    let is_word = |character: char| character.is_alphanumeric() || character == '_';
    let offset = offset.min(text.len());
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_word(*character))
        .last()
        .map_or(offset, |(index, _)| index);
    let end = offset
        + text[offset..]
            .char_indices()
            .find(|(_, character)| !is_word(*character))
            .map_or(text.len() - offset, |(index, _)| index);
    (start < end).then(|| Span::new(start, end))
}

/// Whether `text` has `name` as a whole word.
fn contains_word(text: &str, name: &str) -> bool {
    let is_word = |character: char| character.is_alphanumeric() || character == '_';
    text.match_indices(name).any(|(index, _)| {
        let before = text[..index].chars().next_back();
        let after = text[index + name.len()..].chars().next();
        before.is_none_or(|character| !is_word(character))
            && after.is_none_or(|character| !is_word(character))
    }) || text.contains(&format!("{name}_id"))
}

pub(super) fn is_identifier(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|character| character.is_alphanumeric() || character == '_')
}
