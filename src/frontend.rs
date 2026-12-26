//! Pages: Destrier programs built for the browser (`dst build --target web`,
//! `dst dev`, and `Server(frontend = ...)`).
//!
//! A page program is checked like any other, except that it may not import
//! the modules that need the computer it runs on (`files`, `sql`, ...):
//! importing one is a build-time error. It is then compiled to WebAssembly
//! (see [`driver::build_web`]) into a folder with its page and script.

use crate::diagnostic::{Diagnostic, render_all};
use crate::driver::{self, BuildError, NOT_IN_BROWSER};
use crate::head::PageHead;
use crate::source::SourceMap;
use crate::{head, json, lift, modules};
use std::path::{Path, PathBuf};

/// What a page build gives.
pub struct Built {
    /// The program's name: its file's stem, which names the `.wasm` file.
    pub name: String,
    /// Every file of the program, for `dst dev` to watch.
    pub files: Vec<PathBuf>,
    /// The paths of the page's routes (`@app.route(path)`), if it has any.
    pub paths: Vec<String>,
    /// The program built natively, which renders a path's HTML ahead of
    /// the browser; none for `dst dev`, which skips it.
    pub renderer: Option<Vec<u8>>,
    /// The ready-made HTML of each of the page's `paths`.
    pub ready: Vec<ReadyPage>,
    /// The page's head, as written in the program.
    pub head: head::PageHead,
    /// Warnings and notes for the person building, one per line.
    pub notes: Vec<String>,
}

/// A path's HTML, rendered when the page was built.
pub struct ReadyPage {
    /// The path, `/` or `/about` (no `/` at the end).
    pub path: String,
    pub head: String,
    pub view: String,
    /// The status the page set (`status(404)`), or a redirect's; 0 when
    /// it set none.
    pub status: u16,
    /// Where a redirect goes (after a last `go` or `replace`).
    pub location: Option<String>,
    /// The paths (`/api/posts/hello`) its fetches asked for.
    pub fetched: Vec<String>,
    /// The `<html lang>`: the page's `language(...)` command's, or its
    /// head's, escaped.
    pub language: String,
}

/// How `dst build --target web` builds a site of static files.
#[derive(Default)]
pub struct StaticOptions {
    /// Where the pages' fetches are answered while they are rendered.
    pub source: Option<Source>,
    /// The site's address (`https://example.com`), for absolute canonical
    /// links on redirects.
    pub site: Option<String>,
    /// Copy the data folder into the built folder, so that the pages'
    /// later fetches find its files on a static host.
    pub copy_data: bool,
}

/// Where `dst build --target web` gets what the pages fetch while it
/// renders them.
pub enum Source {
    /// A server (or any API) running at this address: `/api/posts` is
    /// asked at `<url>/api/posts`.
    Api(String),
    /// A folder of files: `/api/posts/hello` is answered with
    /// `<folder>/api/posts/hello.json` (or the file named exactly so, or
    /// `<folder>/api/posts/hello/index.json`).
    Data(PathBuf),
}

/// The folder `dst build --target web app.dst` writes: `app-web` beside it.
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
    build_from(path, folder, reload, None, false, &[])
}

/// `dst build --target web`: builds the page into `folder`, its paths
/// rendered with what they fetch from `source` when one is given. A
/// fetch that fails, or a path whose page sets an error status, is then a
/// build error naming that path.
pub fn build_static(path: &str, folder: &Path, options: StaticOptions) -> Result<Built, String> {
    let StaticOptions {
        source,
        site,
        copy_data,
    } = options;
    let site = match site {
        Some(site) if !(site.starts_with("http://") || site.starts_with("https://")) => {
            return Err(format!(
                "error: `--site {site}` is not an address: write `https://example.com`\n"
            ));
        }
        site => site.map(|site| site.trim_end_matches('/').to_string()),
    };
    if copy_data && !matches!(source, Some(Source::Data(_))) {
        return Err("error: `--copy-data` copies the folder given with `--data`\n".to_string());
    }
    let base = match &source {
        None => None,
        Some(Source::Api(url)) => {
            let url = url.trim_end_matches('/');
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(format!(
                    "error: `--api {url}` is not an address: write `http://localhost:8000`\n"
                ));
            }
            Some(url.to_string())
        }
        Some(Source::Data(data)) => {
            if !data.is_dir() {
                return Err(format!(
                    "error: `--data {}` is not a folder\n",
                    crate::source::shown_path(data)
                ));
            }
            Some(serve_data(data.clone())?)
        }
    };
    let data = match &source {
        Some(Source::Data(data)) => Some(data.as_path()),
        _ => None,
    };
    let mut built = build_from(
        path,
        folder,
        None,
        base.as_deref().map(|base| (base, data)),
        true,
        &[],
    )?;
    // Redirects: a file for the hosts that read one (Netlify, Cloudflare
    // Pages), and absolute canonical links when the site's address is known.
    let redirects: Vec<&ReadyPage> = built
        .ready
        .iter()
        .filter(|page| page.location.is_some())
        .collect();
    let mut notes = Vec::new();
    if !redirects.is_empty() {
        let mut lines = String::new();
        for page in &redirects {
            let location = page.location.as_deref().unwrap_or("");
            lines.push_str(&format!("{} {location} {}\n", page.path, page.status));
            if let Some(target) = location.strip_prefix('/').map(|_| location)
                && let Some(target) = page_path(target.split(['?', '#']).next().unwrap_or(""))
                && !built.ready.iter().any(|other| other.path == target)
            {
                notes.push(format!(
                    "warning: `{}` redirects to `{target}`, which this build does not hold",
                    page.path
                ));
            }
            if let Some(site) = &site
                && location.starts_with('/')
            {
                let place = folder.join(&page.path[1..]).join("index.html");
                std::fs::write(&place, redirect_html(&format!("{site}{location}"))).map_err(
                    |error| {
                        format!(
                            "error: cannot write `{}`: {error}\n",
                            crate::source::shown_path(&place)
                        )
                    },
                )?;
            }
        }
        std::fs::write(folder.join("_redirects"), lines)
            .map_err(|error| format!("error: cannot write `_redirects`: {error}\n"))?;
    }
    match (&source, copy_data) {
        (Some(Source::Data(data)), true) => notes.extend(copy_folder(data, folder)?),
        (Some(Source::Data(data)), false) => {
            if let Some(asked) = built.ready.iter().flat_map(|page| &page.fetched).next() {
                notes.push(format!(
                    "note: the pages fetched `{asked}` from `{}`, which the built folder does \
                     not hold: in the browser, fetches after the first render go to the host. \
                     Build with `--copy-data`, or serve those files there.",
                    crate::source::shown_path(data)
                ));
            }
        }
        _ => {}
    }
    built.notes.extend(notes);
    write_packed(folder, &built)?;
    Ok(built)
}

/// Files smaller than this are not worth compressing.
const WORTH_PACKING: usize = 1024;

/// `bytes` as a gzip file.
fn gzip(bytes: &[u8]) -> Vec<u8> {
    // Its magic, deflate, no flags, no date, the best compression, no system.
    let mut packed = vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 2, 255];
    packed.extend(miniz_oxide::deflate::compress_to_vec(bytes, 9));
    packed.extend(crate::android_bundle::crc32(bytes).to_le_bytes());
    packed.extend((bytes.len() as u32).to_le_bytes());
    packed
}

/// Writes `<file>.gz` beside the page's program, script and HTML: a server
/// (`Server(files = ...)`, nginx's `gzip_static`) sends it to the browsers
/// that take it.
fn write_packed(folder: &Path, built: &Built) -> Result<(), String> {
    let mut files = vec![
        folder.join("destrier.js"),
        folder.join(crate::offline::WORKER_FILE),
        folder.join(format!("{}.wasm", built.name)),
        folder.join("index.html"),
        folder.join("404.html"),
    ];
    for page in &built.ready {
        files.push(folder.join(&page.path[1..]).join("index.html"));
    }
    files.sort();
    files.dedup();
    for file in files {
        let mut packed = file.clone().into_os_string();
        packed.push(".gz");
        match std::fs::read(&file) {
            Ok(bytes) if bytes.len() >= WORTH_PACKING => {
                std::fs::write(&packed, gzip(&bytes)).map_err(|error| {
                    format!(
                        "error: cannot write `{}`: {error}\n",
                        crate::source::shown_path(Path::new(&packed))
                    )
                })?;
            }
            // (One of an earlier build would be served in its place.)
            _ => drop(std::fs::remove_file(&packed)),
        }
    }
    Ok(())
}

/// The hashes of the scripts in the pages a server answers with, for
/// `security_headers`: read in pages without their content, which could hold
/// a script of someone else's.
fn page_scripts(name: &str, reload: Option<u16>, head: &PageHead) -> Vec<String> {
    let room = driver::Ready {
        head: "\u{1}",
        view: "\u{2}",
        language: Some("\u{3}"),
    };
    let mut hashes = Vec::new();
    for ready in [None, Some(&room)] {
        let html = driver::page_html(name, reload, head, "/", ready);
        for hash in head::script_hashes(&html) {
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        }
    }
    hashes
}

/// The files a server keeps in the program, each followed by itself
/// compressed (`!gzip` and its path) when that is worth it.
pub fn with_packed(files: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
    let mut packed = Vec::new();
    for (path, bytes) in &files {
        if path.starts_with('/') && bytes.len() >= WORTH_PACKING {
            packed.push((format!("!gzip{path}"), gzip(bytes)));
        }
    }
    files.into_iter().chain(packed).collect()
}

/// Copies the data folder into the built folder: each file at its path,
/// and a `.json` file also without its extension, since a static host
/// answers `/api/posts/hello` only with a file of that name. Gives notes
/// for what a host cannot find.
fn copy_folder(data: &Path, folder: &Path) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    let mut waiting = vec![data.to_path_buf()];
    let failed = |place: &Path, error: std::io::Error| {
        format!(
            "error: cannot copy `{}`: {error}\n",
            crate::source::shown_path(place)
        )
    };
    while let Some(at) = waiting.pop() {
        let entries = std::fs::read_dir(&at).map_err(|error| failed(&at, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| failed(&at, error))?;
            let from = entry.path();
            if from.is_dir() {
                waiting.push(from);
                continue;
            }
            let relative = from.strip_prefix(data).unwrap_or(&from);
            let mut places = vec![folder.join(relative)];
            let name = relative
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if name == "index.json" {
                notes.push(format!(
                    "note: `{}` is copied, but static hosts do not answer its folder's path with it",
                    crate::source::shown_path(relative)
                ));
            } else if let Some(stem) = name.strip_suffix(".json") {
                let bare = folder.join(relative).with_file_name(stem);
                // A page's folder, or a file of the data folder, already there.
                if !bare.exists() && !data.join(relative).with_file_name(stem).exists() {
                    places.push(bare);
                }
            }
            for place in places {
                if place.is_dir() {
                    return Err(format!(
                        "error: `--copy-data`: `{}` is a page's folder in the build",
                        crate::source::shown_path(relative)
                    ));
                }
                if let Some(parent) = place.parent() {
                    std::fs::create_dir_all(parent).map_err(|error| failed(parent, error))?;
                }
                std::fs::copy(&from, &place).map_err(|error| failed(&place, error))?;
            }
        }
    }
    Ok(notes)
}

/// The page build: `given` is the address the renderer's fetches go to
/// (with the data folder behind it, for messages), when there is one;
/// `alone` when the build is the site (`dst build --target web`), not a
/// server's frontend, which renders `paths_from`'s paths per request.
/// `owned` are the paths its server answers with routes of its own: the
/// page never gets them, so they are not rendered.
fn build_from(
    path: &str,
    folder: &Path,
    reload: Option<u16>,
    given: Option<(&str, Option<&Path>)>,
    alone: bool,
    owned: &[String],
) -> Result<Built, String> {
    let started = std::time::Instant::now();
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("error: cannot read `{path}`: {error}\n"))?;
    let loaded = modules::load(path, text)
        .map_err(|(diagnostics, sources)| render_all(&diagnostics, &sources))?;
    let mut program = loaded.program;
    let mut sources = loaded.sources;
    let files = program_files(&sources);
    // An app of the `graphics` module draws in a canvas: nothing is
    // rendered ahead, so it needs no native renderer. A page of widgets that
    // takes a `Color` from there is not one.
    let app = loaded.graphics_app;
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
    let head = head::read(&program, &sources);
    let (mut checked, diagnostics) = json::check(&mut program, &mut sources);
    if !diagnostics.is_empty() {
        return Err(render_all(&diagnostics, &sources));
    }
    let mut head = head.map_err(|problems| render_all(&problems, &sources))?;
    // (`dst dev`'s page is always the newest.)
    let offline = crate::offline::read(Path::new(path))?;
    if let Some(offline) = &offline {
        offline.check(&program.page_paths)?;
    }
    head.offline = offline.filter(|_| reload.is_none());
    driver::timed("page: loaded and checked", started);
    lift::lift(&mut program, &mut checked);
    crate::early::read_early(&mut program, &mut checked);
    let name = stem(Path::new(path));
    let shown = |error: BuildError| match error {
        BuildError::Program(diagnostic) => render_all(&[diagnostic], &sources),
        BuildError::Tool(message) => format!("error: {message}\n"),
    };
    // The page's files decide what is built: an unchanged page is taken
    // from the cache (its WebAssembly, and its native renderer).
    let mut parts: Vec<&[u8]> = Vec::new();
    for file in &sources.files {
        parts.push(file.name.as_bytes());
        parts.push(file.text.as_bytes());
    }
    parts.extend(crate::assets::contents(&checked));
    let key = driver::cache_key(&parts);
    let wasm = folder.join(format!("{name}.wasm"));
    let cached_wasm = format!("page-{key:016x}.wasm");
    let routes = !program.page_paths.is_empty();
    let from_cache = driver::cached_file(&cached_wasm).is_some_and(|found| {
        std::fs::create_dir_all(folder).is_ok()
            && std::fs::copy(&found, &wasm).is_ok()
            && driver::write_page_files(folder, &name, reload, &head, routes).is_ok()
    });
    // The native renderer (none for `dst dev`, which rebuilds on each save)
    // is built on a thread of its own while the WebAssembly is.
    let work = driver::WorkDirectory::new().map_err(shown)?;
    // MinGW names what it links `.exe`.
    let renderer = work
        .path
        .join(format!("renderer{}", std::env::consts::EXE_SUFFIX));
    let cached_renderer = format!("page-{key:016x}.renderer");
    let renderer_wanted = reload.is_none()
        && !app
        && !driver::cached_file(&cached_renderer)
            .is_some_and(|found| std::fs::copy(&found, &renderer).is_ok());
    std::thread::scope(|scope| -> Result<(), String> {
        let native = renderer_wanted.then(|| {
            scope.spawn(|| driver::build_renderer(&program, &checked, &renderer).map_err(shown))
        });
        let web = if from_cache {
            Ok(())
        } else {
            driver::build_web(&program, &checked, folder, &name, reload, &head)
                .map_err(shown)
                .map(|()| driver::keep_in_cache(&wasm, &cached_wasm))
        };
        driver::timed("page: WebAssembly", started);
        if let Some(native) = native {
            native
                .join()
                .unwrap_or_else(|_| Err("error: building the page's renderer stopped\n".into()))?;
            driver::keep_in_cache(&renderer, &cached_renderer);
        }
        web
    })?;
    write_beside(&name, folder, &head)?;
    // `dst dev` rebuilds on each save: it skips the native build.
    if reload.is_some() || app {
        return Ok(Built {
            name,
            files,
            renderer: None,
            ready: Vec::new(),
            head,
            paths: program.page_paths.clone(),
            notes: Vec::new(),
        });
    }
    driver::timed("page: native renderer", started);
    let ready = render_paths(&renderer, given, alone, owned)?;
    driver::timed("page: rendered", started);
    let notes = Vec::new();
    for page in &ready {
        if page.status >= 400 {
            return Err(format!(
                "error: the page at `{}` answers with status {} (`status({})`): \
                 a path that is built must exist; leave it out of the page's paths\n",
                page.path, page.status, page.status
            ));
        }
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
        let html = match &page.location {
            // Static files cannot answer with a redirect: the page sends
            // the browser on, and tells search engines where it went.
            Some(location) => redirect_html(location),
            None => driver::page_html(
                &name,
                None,
                &head,
                &root,
                Some(&driver::Ready {
                    head: &page.head,
                    view: &page.view,
                    language: Some(&page.language),
                }),
            ),
        };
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
        notes,
    })
}

/// Writes the page's service worker beside it, with its manifest and icon
/// when it is kept for offline (see [`crate::offline`]).
fn write_beside(name: &str, folder: &Path, head: &PageHead) -> Result<(), String> {
    let mut names = vec!["destrier.js".to_string(), format!("{name}.wasm")];
    for (index, font) in head.fonts.iter().enumerate() {
        names.push(font.file(name, index));
    }
    let mut built = Vec::new();
    for file in names {
        let bytes = std::fs::read(folder.join(&file))
            .map_err(|error| format!("error: cannot read the built page's `{file}`: {error}\n"))?;
        built.push((file, bytes));
    }
    let shell = driver::page_html(name, None, head, "\u{1}", None);
    for (file, bytes) in crate::offline::files(name, head, &built, &shell) {
        std::fs::write(folder.join(&file), bytes)
            .map_err(|error| format!("error: cannot write the page's `{file}`: {error}\n"))?;
    }
    Ok(())
}

/// Runs the page's renderer: the page's `paths`, then each one's HTML,
/// with its first fetches made against `given`'s address when there is
/// one (and none otherwise).
fn render_paths(
    renderer: &Path,
    given: Option<(&str, Option<&Path>)>,
    alone: bool,
    owned: &[String],
) -> Result<Vec<ReadyPage>, String> {
    let run = |wanted: &str| -> Result<Option<String>, String> {
        let mut command = std::process::Command::new(renderer);
        command.env("DESTRIER_PAGE_RENDER", wanted);
        match given {
            Some((base, _)) => command.env("DESTRIER_PAGE_BASE", base),
            None => command.env_remove("DESTRIER_PAGE_BASE"),
        };
        let output = command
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
        if line.trim().is_empty() {
            continue;
        }
        // A `paths_from` URL that could not be read, or that was not
        // fetched for want of a source.
        if let Some(problem) = line.strip_prefix('!') {
            return Err(format!("error: {problem}\n"));
        }
        if let Some(url) = line.strip_prefix('?') {
            if alone {
                return Err(format!(
                    "error: the page's `paths_from` lists `{url}`, which the build fetches \
                     from a source: build with `--api <url>` or `--data <folder>`\n"
                ));
            }
            continue;
        }
        let path = page_path(line).ok_or_else(|| {
            format!(
                "error: `{line}` in the page's `paths` is not a path to render: \
                 write `/` or `/about`, without `?`, `#` or `..`\n"
            )
        })?;
        if ready.iter().any(|page| page.path == path) || owned.contains(&path) {
            continue;
        }
        let answer = run(&path)?.unwrap_or_default();
        // A line with the number of the head's lines, the status the page
        // set (0 for none), its `<html lang>` and where it redirects; the
        // head, then the view.
        let (first, rest) = answer.split_once('\n').unwrap_or((&answer, ""));
        let mut parts = first.splitn(4, ' ');
        let count: usize = parts.next().unwrap_or("").trim().parse().unwrap_or(0);
        let status: u16 = parts.next().unwrap_or("").trim().parse().unwrap_or(0);
        let language = parts.next().unwrap_or("").trim().to_string();
        let location = parts
            .next()
            .map(str::trim)
            .filter(|location| !location.is_empty() && (300..400).contains(&status))
            .map(str::to_string);
        let mut head = String::new();
        let mut view = rest;
        for _ in 0..count {
            let (line, after) = view.split_once('\n').unwrap_or((view, ""));
            head.push_str(line);
            head.push('\n');
            view = after;
        }
        let fetched = match given {
            Some((_, data)) => failed_fetches(&path, view, data)?,
            None => Vec::new(),
        };
        ready.push(ReadyPage {
            path,
            head,
            view: view.to_string(),
            status,
            location,
            fetched,
            language,
        });
    }
    Ok(ready)
}

/// A build error for the first of the fetches made while rendering `path`
/// that failed (no answer, or a status of 400 or more), as the page's
/// replayed answers (`#destrier-replay`, at the end of `view`) record them.
/// Gives the paths those fetches asked for (`/api/posts/hello`).
fn failed_fetches(path: &str, view: &str, data: Option<&Path>) -> Result<Vec<String>, String> {
    const MARK: &str = "<script type=\"application/json\" id=\"destrier-replay\">";
    let mut fetched = Vec::new();
    let Some(start) = view.rfind(MARK) else {
        return Ok(fetched);
    };
    let json = view[start + MARK.len()..].trim_end_matches("</script>");
    let Ok(serde_json::Value::Array(entries)) = serde_json::from_str::<serde_json::Value>(json)
    else {
        return Ok(fetched);
    };
    for entry in entries {
        let text = |name: &str| entry[name].as_str().unwrap_or("").to_string();
        let status = entry["status"].as_f64().unwrap_or(0.0) as u16;
        if status != 0 && status < 400 {
            if text("url").starts_with('/') {
                fetched.push(text("url"));
            }
            continue;
        }
        let (method, url) = (text("method"), text("url"));
        let what = if status == 0 {
            format!("got no answer: {}", text("text"))
        } else {
            format!("answered {status}")
        };
        let looked = match data {
            Some(folder) if status == 404 && url.starts_with('/') => {
                let wanted = url.split(['?', '#']).next().unwrap_or("");
                format!(
                    " (no file `{}` or `{}.json` in the data folder)",
                    folder.join(&wanted[1..]).display(),
                    folder.join(&wanted[1..]).display()
                )
            }
            _ => String::new(),
        };
        return Err(format!(
            "error: while rendering `{path}`, the page's fetch `{method} {url}` {what}{looked}\n"
        ));
    }
    Ok(fetched)
}

/// The file of a path built as a redirect: it sends the browser to
/// `location` at once, and names it as the page's canonical address.
fn redirect_html(location: &str) -> String {
    let at = head::escape(location);
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n    <meta charset=\"utf-8\">\n    \
         <title>Moved</title>\n    <link rel=\"canonical\" href=\"{at}\">\n    \
         <meta http-equiv=\"refresh\" content=\"0; url={at}\">\n</head>\n<body>\n    \
         <p>This page moved to <a href=\"{at}\">{at}</a>.</p>\n</body>\n</html>\n"
    )
}

/// Serves `folder` over HTTP on a port of this computer, for the renderer's
/// fetches while the build runs (see [`Source::Data`]); gives its address.
fn serve_data(folder: PathBuf) -> Result<String, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("error: cannot serve the data folder: {error}\n"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("error: cannot serve the data folder: {error}\n"))?
        .port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let folder = folder.clone();
            std::thread::spawn(move || answer_data(stream, &folder));
        }
    });
    Ok(format!("http://127.0.0.1:{port}"))
}

/// Answers one request for a file of the data folder.
fn answer_data(mut stream: std::net::TcpStream, folder: &Path) {
    use std::io::{BufRead, BufReader, Write};
    let Ok(copy) = stream.try_clone() else { return };
    let mut reader = BufReader::new(copy);
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    // The rest of the request's head.
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            Ok(_) => {}
        }
    }
    let mut words = first.split_whitespace();
    let method = words.next().unwrap_or("");
    let target = words.next().unwrap_or("/");
    let (status, kind, body) = if method != "GET" && method != "HEAD" {
        (
            405,
            "text/plain",
            b"a data folder answers GET only\n".to_vec(),
        )
    } else {
        match data_file(folder, target)
            .and_then(|file| std::fs::read(&file).ok().map(|bytes| (file, bytes)))
        {
            Some((file, bytes)) => {
                let kind = match file.extension().and_then(|extension| extension.to_str()) {
                    Some("json") => "application/json",
                    Some("html") => "text/html; charset=utf-8",
                    Some("md" | "txt") => "text/plain; charset=utf-8",
                    _ => "application/octet-stream",
                };
                (200, kind, bytes)
            }
            None => (404, "text/plain", b"not in the data folder\n".to_vec()),
        }
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Method Not Allowed",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if method != "HEAD" {
        let _ = stream.write_all(&body);
    }
}

/// The file of `folder` that answers `target` (`/api/posts/hello?x=1`):
/// `api/posts/hello` itself, else `api/posts/hello.json`, else
/// `api/posts/hello/index.json`; none when there is none, or when the path
/// would leave the folder. The query is not part of the file's name.
pub fn data_file(folder: &Path, target: &str) -> Option<PathBuf> {
    let path = target.split(['?', '#']).next().unwrap_or("");
    let mut file = folder.to_path_buf();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        let part = percent_decoded(part)?;
        if part == "." || part == ".." || part.contains(['/', '\\', '\0']) {
            return None;
        }
        file.push(part);
    }
    let json = PathBuf::from(format!("{}.json", crate::source::shown_path(&file)));
    [file.clone(), json, file.join("index.json")]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn percent_decoded(part: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// What a renderer printed between its marks (see runtime.c,
/// `destrier_browser_next`); none when it rendered no page.
pub fn marked(output: &str) -> Option<&str> {
    let start = output.find("\u{1e}\u{1e}destrier-page\n")? + "\u{1e}\u{1e}destrier-page\n".len();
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

/// A page a server builds in.
#[derive(Clone, Debug, PartialEq)]
pub struct Frontend {
    /// The page's file, from the entry script's folder.
    pub path: PathBuf,
    /// The paths without `{name}` parts that its server's own `GET` routes
    /// answer (`@app.get("/")`): the page never gets them, so they are not
    /// rendered ahead.
    pub owned: Vec<String>,
}

/// The pages servers declare with `Server(frontend = "web/app.dst")`, or
/// a problem with how one is written.
pub fn frontends(
    program: &crate::syntax::Program,
    entry: &str,
) -> Result<Vec<Frontend>, Vec<Diagnostic>> {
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
                    found.push(Frontend {
                        path: base.join(text),
                        owned: server_paths(program, &app.name.name),
                    });
                }
                _ => problems.push(
                    Diagnostic::error("a frontend is named by a plain string", argument.value.span)
                        .with_label("not a plain string")
                        .with_help("the page is built with the server, so its path must be known then: `frontend = \"web/app.dst\"`"),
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

/// The paths without `{name}` parts that `app`'s `@app.get(path)` routes
/// answer, as the page reads them (no final `/`).
fn server_paths(program: &crate::syntax::Program, app: &str) -> Vec<String> {
    use crate::syntax::{ExpressionKind, Item, StringPart};
    let mut paths = Vec::new();
    for item in &program.items {
        let Item::Annotated(annotated) = item else {
            continue;
        };
        for annotation in &annotated.annotations {
            let ExpressionKind::Call { callee, arguments } = &annotation.kind else {
                continue;
            };
            let ExpressionKind::Field { object, field } = &callee.kind else {
                continue;
            };
            if field.name != "get"
                || !matches!(&object.kind, ExpressionKind::Name(name) if name == app)
            {
                continue;
            }
            let Some(ExpressionKind::String(parts)) = arguments
                .iter()
                .find(|argument| argument.name.is_none())
                .map(|argument| &argument.value.kind)
            else {
                continue;
            };
            let mut text = String::new();
            for part in parts {
                match part {
                    StringPart::Text(part) => text.push_str(part),
                    StringPart::Interpolation(_) => text.push('{'),
                }
            }
            if text.contains('{') {
                continue;
            }
            if let Some(path) = page_path(&text)
                && !paths.contains(&path)
            {
                paths.push(path);
            }
        }
    }
    paths
}

/// Builds each frontend and gives the files a server serves from memory:
/// `/` and `/index.html`, `/destrier.js`, `/<name>.wasm` and its fonts, each
/// of the page's `paths` as rendered when built, and, for rendering a page per
/// request, its renderer (`!renderer`), the page with room for that HTML
/// (`!page`: \x01 for the head, \x02 for the view) and its default head
/// (`!title`), and the paths of its routes, one per line (`!routes`), at
/// which the server serves the page too. Names that start with `!` are
/// never served. `reload` is the
/// port of `dst dev`'s reloads, when it runs the server.
pub fn embedded_files(
    pages: &[Frontend],
    reload: Option<u16>,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut files = Vec::new();
    for page in pages {
        let work = driver::WorkDirectory::new().map_err(|error| match error {
            BuildError::Tool(message) => format!("error: {message}\n"),
            BuildError::Program(_) => "error: cannot build the frontend\n".to_string(),
        })?;
        let path = page.path.to_string_lossy().into_owned();
        let built = build_from(&path, &work.path, reload, None, false, &page.owned)?;
        for (served, file) in [
            ("/destrier.js".to_string(), "destrier.js".to_string()),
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
        for file in [
            crate::offline::WORKER_FILE,
            crate::offline::MANIFEST_FILE,
            crate::offline::ICON_FILE,
        ] {
            if let Ok(bytes) = std::fs::read(work.path.join(file)) {
                files.push((format!("/{file}"), bytes));
            }
        }
        for (index, font) in built.head.fonts.iter().enumerate() {
            files.push((
                format!("/{}", font.file(&built.name, index)),
                font.bytes.clone(),
            ));
        }
        if !built.paths.is_empty() {
            files.push(("!routes".to_string(), built.paths.join("\n").into_bytes()));
        }
        let name = &built.name;
        files.push((
            "!scripts".to_string(),
            page_scripts(name, reload, &built.head)
                .join(" ")
                .into_bytes(),
        ));
        // The page without content, for the paths not rendered ahead (`/`
        // too when it is not: deep links are served this page).
        if !built.ready.iter().any(|ready| ready.path == "/") {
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
                    language: Some(&ready.language),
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
                language: Some("\u{3}"),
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

#[cfg(test)]
mod tests {
    use super::data_file;

    #[test]
    fn a_data_folder_answers_by_path_and_stays_inside() {
        let folder = std::env::temp_dir().join(format!("destrier-data-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("api/posts/list")).unwrap();
        std::fs::write(folder.join("api/posts/hello.json"), "1").unwrap();
        std::fs::write(folder.join("api/posts/plain"), "2").unwrap();
        std::fs::write(folder.join("api/posts/list/index.json"), "3").unwrap();
        std::fs::write(folder.join("api/posts/a b.json"), "4").unwrap();
        let found = |target: &str| {
            data_file(&folder, target).map(|file| std::fs::read_to_string(file).unwrap())
        };
        assert_eq!(found("/api/posts/hello").as_deref(), Some("1"));
        assert_eq!(found("/api/posts/hello?x=1").as_deref(), Some("1"));
        assert_eq!(found("/api/posts/plain").as_deref(), Some("2"));
        assert_eq!(found("/api/posts/list").as_deref(), Some("3"));
        assert_eq!(found("/api/posts/a%20b").as_deref(), Some("4"));
        assert_eq!(found("/api/posts/missing"), None);
        assert_eq!(found("/api/../api/posts/hello"), None);
        assert_eq!(found("/api/posts/%2e%2e/posts/hello"), None);
        assert_eq!(found("/api/posts/..%2fposts%2fhello"), None);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
