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
    /// The program built natively, which renders a path's HTML ahead of
    /// the browser; none for `mur dev`, which skips it.
    pub renderer: Option<Vec<u8>>,
    /// The ready-made HTML of each of the page's `paths`.
    pub ready: Vec<ReadyPage>,
    /// The page's head, as written in the program.
    pub head: head::PageHead,
}

/// A path's HTML, rendered when the page was built.
pub struct ReadyPage {
    /// The path, `/` or `/about` (no `/` at the end).
    pub path: String,
    pub head: String,
    pub view: String,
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
    let shown = |error: BuildError| match error {
        BuildError::Program(diagnostic) => render_all(&[diagnostic], &sources),
        BuildError::Tool(message) => format!("error: {message}\n"),
    };
    driver::build_web(&program, &checked, folder, &name, reload, &head).map_err(shown)?;
    // `mur dev` rebuilds on each save: it skips the native build.
    if reload.is_some() {
        return Ok(Built {
            name,
            files,
            renderer: None,
            ready: Vec::new(),
            head,
            paths: program.page_paths.clone(),
        });
    }
    let work = driver::WorkDirectory::new().map_err(shown)?;
    let renderer = work.path.join("renderer");
    driver::build(&program, &checked, &renderer).map_err(shown)?;
    let ready = render_paths(&renderer)?;
    for page in &ready {
        let depth = page.path.matches('/').count() - usize::from(page.path == "/");
        let root = if depth == 0 {
            "./".to_string()
        } else {
            "../".repeat(depth)
        };
        let place = if page.path == "/" {
            folder.to_path_buf()
        } else {
            folder.join(&page.path[1..])
        };
        let html = driver::page_html(
            &name,
            None,
            &head,
            &root,
            Some(&driver::Ready {
                head: &page.head,
                view: &page.view,
            }),
        );
        std::fs::create_dir_all(&place)
            .and_then(|()| std::fs::write(place.join("index.html"), html))
            .map_err(|error| {
                format!(
                    "error: cannot write the page for `{}`: {error}\n",
                    page.path
                )
            })?;
    }
    let renderer = std::fs::read(&renderer)
        .map_err(|error| format!("error: cannot read the page's renderer: {error}\n"))?;
    Ok(Built {
        name,
        files,
        renderer: Some(renderer),
        ready,
        head,
        paths: program.page_paths.clone(),
    })
}

/// Runs the page's renderer: the page's `paths`, then each one's HTML
/// (without fetches: there is no server to ask while building).
fn render_paths(renderer: &Path) -> Result<Vec<ReadyPage>, String> {
    let run = |wanted: &str| -> Result<Option<String>, String> {
        let output = std::process::Command::new(renderer)
            .env("MURMUR_PAGE_RENDER", wanted)
            .env_remove("MURMUR_PAGE_BASE")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| format!("error: cannot run the page's renderer: {error}\n"))?;
        if !output.status.success() {
            return Err(format!(
                "error: the page failed while rendering `{wanted}` ahead of the browser:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(marked(&String::from_utf8_lossy(&output.stdout)).map(str::to_string))
    };
    let mut ready: Vec<ReadyPage> = Vec::new();
    // A program that starts no page renders nothing.
    let Some(paths) = run("?paths")? else {
        return Ok(ready);
    };
    for line in paths.lines() {
        let path = page_path(line).ok_or_else(|| {
            format!(
                "error: `{line}` in the page's `paths` is not a path to render: \
                 write `/` or `/about`, without `?`, `#` or `..`\n"
            )
        })?;
        if ready.iter().any(|page| page.path == path) {
            continue;
        }
        let answer = run(&path)?.unwrap_or_default();
        // The number of the head's lines, the head, then the view.
        let (count, rest) = answer.split_once('\n').unwrap_or((&answer, ""));
        let count: usize = count.trim().parse().unwrap_or(0);
        let mut head = String::new();
        let mut view = rest;
        for _ in 0..count {
            let (line, after) = view.split_once('\n').unwrap_or((view, ""));
            head.push_str(line);
            head.push('\n');
            view = after;
        }
        ready.push(ReadyPage {
            path,
            head,
            view: view.to_string(),
        });
    }
    Ok(ready)
}

/// What a renderer printed between its marks (see runtime.c,
/// `murmur_browser_next`); none when it rendered no page.
pub fn marked(output: &str) -> Option<&str> {
    let start = output.find("\u{1e}\u{1e}murmur-page\n")? + "\u{1e}\u{1e}murmur-page\n".len();
    let end = start + output[start..].find("\n\u{1e}\u{1e}")?;
    Some(&output[start..end])
}

/// A path of the page's `paths`, without its last `/`; none when it is not
/// one a folder of files can hold.
pub fn page_path(line: &str) -> Option<String> {
    let line = line.trim();
    if !line.starts_with('/') || line.contains(['?', '#', '\\', '\0']) {
        return None;
    }
    let trimmed = line.trim_end_matches('/');
    if trimmed.is_empty() {
        return Some("/".to_string());
    }
    let parts: Vec<&str> = trimmed[1..].split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    Some(trimmed.to_string())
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
/// `/` and `/index.html`, `/murmur.js` and `/<name>.wasm`, each of the
/// page's `paths` as rendered when built, and, for rendering a page per
/// request, its renderer (`!renderer`), the page with room for that HTML
/// (`!page`: \x01 for the head, \x02 for the view) and its default head
/// (`!title`), and the paths of its routes, one per line (`!routes`), at
/// which the server serves the page too. Names that start with `!` are
/// never served. `reload` is the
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
            files.push(("!routes".to_string(), built.paths.join("\n").into_bytes()));
        }
        let name = &built.name;
        if built.ready.is_empty() {
            files.push((
                "/index.html".to_string(),
                driver::page_html(name, reload, &built.head, "/", None).into_bytes(),
            ));
        }
        for ready in &built.ready {
            let html = driver::page_html(
                name,
                reload,
                &built.head,
                "/",
                Some(&driver::Ready {
                    head: &ready.head,
                    view: &ready.view,
                }),
            );
            let served = if ready.path == "/" {
                "/index.html".to_string()
            } else {
                ready.path.clone()
            };
            files.push((served, html.into_bytes()));
        }
        if let Some(renderer) = built.renderer {
            let room = driver::Ready {
                head: "\u{1}",
                view: "\u{2}",
            };
            files.push((
                "!page".to_string(),
                driver::page_html(name, reload, &built.head, "/", Some(&room)).into_bytes(),
            ));
            files.push((
                "!title".to_string(),
                format!(
                    "<title>{}</title>",
                    head::escape(if built.head.title.is_empty() {
                        name
                    } else {
                        &built.head.title
                    })
                )
                .into_bytes(),
            ));
            files.push(("!renderer".to_string(), renderer));
        }
    }
    Ok(files)
}
