//! Pages: Murmur programs built for the browser (`mur build --target web`,
//! `mur dev`, and `Server(frontend = ...)`).
//!
//! A page program is checked like any other, except that it may not import
//! the modules that need the computer it runs on (`files`, `sql`, ...):
//! importing one is a build-time error. It is then compiled to WebAssembly
//! (see [`driver::build_web`]) into a folder with its page and script.

use crate::diagnostic::{Diagnostic, render_all};
use crate::driver::{self, BuildError, NOT_IN_BROWSER};
use crate::source::SourceMap;
use crate::{head, json, lift, modules};
use std::path::{Path, PathBuf};

/// What a page build gives.
pub struct Built {
    /// The program's name: its file's stem, which names the `.wasm` file.
    pub name: String,
    /// Every file of the program, for `mur dev` to watch.
    pub files: Vec<PathBuf>,
    /// The paths of the page's routes (`@app.route(path)`), if it has any.
    pub paths: Vec<String>,
}

/// The folder `mur build --target web app.mur` writes: `app-web` beside it.
pub fn default_folder(path: &str) -> PathBuf {
    let path = Path::new(path);
    let stem = stem(path);
    path.with_file_name(format!("{stem}-web"))
}

fn stem(path: &Path) -> String {
    path.file_stem().map_or_else(
        || "app".to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// Builds the page program at `path` into `folder`. A failure comes as the
/// text to show (diagnostics rendered with their source).
pub fn build(path: &str, folder: &Path, reload: Option<u16>) -> Result<Built, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("error: cannot read `{path}`: {error}\n"))?;
    let loaded = modules::load(path, text)
        .map_err(|(diagnostics, sources)| render_all(&diagnostics, &sources))?;
    let mut program = loaded.program;
    let mut sources = loaded.sources;
    let files = program_files(&sources);
    let refused: Vec<Diagnostic> = loaded
        .library_imports
        .iter()
        .filter(|(module, _)| NOT_IN_BROWSER.contains(&module.as_str()))
        .map(|(module, span)| {
            Diagnostic::error(format!("`{module}` is not available in the browser"), *span)
                .with_label("imported by a page")
                .with_help(
                    "a page has no files, database, process or server of its own: \
                     ask a server for what it needs with `fetch`",
                )
        })
        .collect();
    if !refused.is_empty() {
        return Err(render_all(&refused, &sources));
    }
    // Read as written (checking adds default arguments), but reported once
    // the program is known to be well typed, so that a mistake in the head
    // is reported as a type error first.
    let head = head::read(&program);
    let (mut checked, diagnostics) = json::check(&mut program, &mut sources);
    if !diagnostics.is_empty() {
        return Err(render_all(&diagnostics, &sources));
    }
    let head = head.map_err(|problems| render_all(&problems, &sources))?;
    lift::lift(&mut program, &mut checked);
    let name = stem(Path::new(path));
    driver::build_web(&program, &checked, folder, &name, reload, &head).map_err(
        |error| match error {
            BuildError::Program(diagnostic) => render_all(&[diagnostic], &sources),
            BuildError::Tool(message) => format!("error: {message}\n"),
        },
    )?;
    Ok(Built {
        name,
        files,
        paths: program.page_paths.clone(),
    })
}

/// The program's own files (not the library's), as paths.
fn program_files(sources: &SourceMap) -> Vec<PathBuf> {
    sources
        .files
        .iter()
        .filter(|file| !file.name.starts_with('<'))
        .map(|file| PathBuf::from(&file.name))
        .collect()
}

/// The pages servers declare with `Server(frontend = "web/app.mur")`: each
/// path, from the entry script's folder, or a problem with how it is
/// written.
pub fn frontends(
    program: &crate::syntax::Program,
    entry: &str,
) -> Result<Vec<PathBuf>, Vec<Diagnostic>> {
    use crate::syntax::{AppKind, ExpressionKind, Item, StringPart};
    let base = Path::new(entry)
        .parent()
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let mut found = Vec::new();
    let mut problems = Vec::new();
    for item in &program.items {
        let Item::App(app) = item else { continue };
        if !matches!(app.kind, AppKind::Server) {
            continue;
        }
        for argument in &app.arguments {
            if argument
                .name
                .as_ref()
                .is_none_or(|name| name.name != "frontend")
            {
                continue;
            }
            match &argument.value.kind {
                ExpressionKind::String(parts) if parts.iter().all(|part| matches!(part, StringPart::Text(_))) => {
                    let text: String = parts
                        .iter()
                        .map(|part| match part {
                            StringPart::Text(text) => text.as_str(),
                            StringPart::Interpolation(_) => "",
                        })
                        .collect();
                    found.push(base.join(text));
                }
                _ => problems.push(
                    Diagnostic::error("a frontend is named by a plain string", argument.value.span)
                        .with_label("not a plain string")
                        .with_help("the page is built with the server, so its path must be known then: `frontend = \"web/app.mur\"`"),
                ),
            }
        }
    }
    if problems.is_empty() {
        Ok(found)
    } else {
        Err(problems)
    }
}

/// Builds each frontend and gives the files a server serves from memory:
/// `/` and `/index.html`, `/murmur.js` and `/<name>.wasm`, and, for a page
/// with routes, `#routes`: their paths, one per line, at which the server
/// serves the page too. `reload` is the
/// port of `mur dev`'s reloads, when it runs the server.
pub fn embedded_files(
    pages: &[PathBuf],
    reload: Option<u16>,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files = Vec::new();
    for page in pages {
        let work = driver::WorkDirectory::new().map_err(|error| match error {
            BuildError::Tool(message) => format!("error: {message}\n"),
            BuildError::Program(_) => "error: cannot build the frontend\n".to_string(),
        })?;
        let path = page.to_string_lossy().into_owned();
        let built = build(&path, &work.path, reload)?;
        for (served, file) in [
            ("/index.html".to_string(), "index.html".to_string()),
            ("/murmur.js".to_string(), "murmur.js".to_string()),
            (
                format!("/{}.wasm", built.name),
                format!("{}.wasm", built.name),
            ),
        ] {
            let bytes = std::fs::read(work.path.join(&file)).map_err(|error| {
                format!("error: cannot read the built frontend's `{file}`: {error}\n")
            })?;
            files.push((served, bytes));
        }
        if !built.paths.is_empty() {
            files.push(("#routes".to_string(), built.paths.join("\n").into_bytes()));
        }
    }
    Ok(files)
}
