//! Packages: libraries shared between projects (spec item 151).
//!
//! A project lists the packages it uses in `destrier.toml`, beside its entry
//! script (or in a folder above it):
//!
//! ```toml
//! [package]
//! name = "blog"
//!
//! [dependencies]
//! markdown = "github.com/someone/markdown@1.2.0"
//! feeds = { git = "github.com/someone/feeds", version = "0.3.1", allow = ["network"] }
//! shared = { path = "../shared" }
//! ```
//!
//! A package is a git repository whose version tags (`v1.2.0`) are its
//! versions, or a local folder. `from markdown import render` reads the
//! package's `lib.dst`, and `from markdown.tables import Table` its
//! `tables.dst`.
//!
//! Versions are chosen the way Go chooses them (minimal version selection):
//! `1.2.0` means that version or a newer `1.x`, and when several packages need
//! the same one, the highest version any of them asks for is used, never a
//! newer one. `destrier.lock` records the commit and checksum of every
//! version read, and a download that does not match is refused.
//!
//! A package may only reach the console, files, the network, databases, mail
//! or the environment when the project allows it (`allow = ["network"]`):
//! every effect of Destrier goes through a library module, so the loader
//! checks what each package file imports from them. A `foreign` block, which
//! calls C code that can do anything, needs `allow = ["foreign"]`.

use crate::built_ins;
use crate::diagnostic::Diagnostic;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The manifest's file name.
pub const MANIFEST: &str = "destrier.toml";
/// The lockfile's file name, beside the manifest.
pub const LOCKFILE: &str = "destrier.lock";
/// The file a package's top module is read from.
pub const TOP_FILE: &str = "lib";
/// Written in each downloaded package's folder: its commit and checksum.
const MARKER: &str = ".destrier-package";

static FETCH: AtomicBool = AtomicBool::new(false);

/// Lets loading download missing packages and write `destrier.lock`. The
/// command line turns it on; the language server leaves it off, and then a
/// package not downloaded yet is an error asking to run `dst check`.
pub fn allow_downloads(allowed: bool) {
    FETCH.store(allowed, Ordering::Relaxed);
}

fn downloads_allowed() -> bool {
    FETCH.load(Ordering::Relaxed)
}

/// What a package may do besides computing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Effect {
    Console,
    Files,
    Network,
    Database,
    Mail,
    Environment,
    /// Other programs of the machine, which can do anything.
    Programs,
    /// What the person's device has: where it is, its camera and microphone,
    /// its notifications and clipboard.
    Device,
    /// `foreign` blocks: C code, which can do anything.
    Foreign,
}

impl Effect {
    pub const ALL: [Effect; 9] = [
        Effect::Console,
        Effect::Files,
        Effect::Network,
        Effect::Database,
        Effect::Mail,
        Effect::Environment,
        Effect::Programs,
        Effect::Device,
        Effect::Foreign,
    ];

    /// The word written in `allow = [...]`.
    pub fn word(self) -> &'static str {
        match self {
            Effect::Console => "console",
            Effect::Files => "files",
            Effect::Network => "network",
            Effect::Database => "database",
            Effect::Mail => "mail",
            Effect::Environment => "environment",
            Effect::Programs => "programs",
            Effect::Device => "device",
            Effect::Foreign => "foreign",
        }
    }

    fn from_word(word: &str) -> Option<Effect> {
        Effect::ALL.into_iter().find(|effect| effect.word() == word)
    }

    fn description(self) -> &'static str {
        match self {
            Effect::Console => "the console",
            Effect::Files => "files",
            Effect::Network => "the network",
            Effect::Database => "databases",
            Effect::Mail => "mail",
            Effect::Environment => "the environment (variables and arguments)",
            Effect::Programs => "other programs, which can do anything",
            Effect::Device => "the person's device (place, camera, microphone, notifications)",
            Effect::Foreign => "C code (`foreign` blocks), which can do anything",
        }
    }
}

/// The effects a library declaration gives access to: `get` of `http` is
/// the network. Most library declarations give none: they compute, or act
/// on a value (a connection, a mailer) that only exists once something with
/// an effect made it.
///
/// The functions the compiler provides say it in their row (`built_ins`);
/// those written in Destrier are here. A name added to the library must be
/// looked at: the test `every_library_name_has_its_effects` keeps what each
/// needs, and what it reaches without needing it, in
/// tests/packages/library_effects.txt.
pub fn library_effects(module: &str, name: &str) -> &'static [Effect] {
    if let Some(built_in) = built_ins::of_module(module).find(|built_in| built_in.name == name) {
        return built_in.needs;
    }
    match (module, name) {
        ("files", "FileInfo") => &[],
        ("files", _) => &[Effect::Files],
        ("i18n", "read_translations") => &[Effect::Files],
        ("http", "get" | "post" | "put" | "delete" | "send" | "Client") => &[Effect::Network],
        ("http", "post_form" | "stream" | "WebSocket") => &[Effect::Network],
        ("http", "download") => &[Effect::Files, Effect::Network],
        ("network", "NetworkError") => &[],
        ("network", _) | ("push", "Pusher") => &[Effect::Network],
        ("updates", "install" | "restart") => &[Effect::Files, Effect::Network, Effect::Programs],
        ("updates", _) => &[Effect::Files, Effect::Network],
        ("mail", "Mailer" | "MailSession") => &[Effect::Mail],
        ("server", "Server" | "App") => &[Effect::Network],
        // (Made by hand, each gives the file at any path.)
        ("server", "Upload" | "Image") => &[Effect::Files],
        ("admin", "Admin") => &[Effect::Network, Effect::Database],
        ("sql", "connect" | "sqlite" | "postgres") | ("redis", "redis") => &[Effect::Database],
        ("storage", "Folder") => &[Effect::Files],
        ("storage", "Bucket") => &[Effect::Network],
        // (Each reads the app's id and secret when they are not given.)
        ("oauth", "google" | "github" | "oidc") => &[Effect::Environment, Effect::Network],
        ("oauth", "oauth" | "Provider") => &[Effect::Network],
        ("system", "read_input" | "write_output") => &[Effect::Console],
        ("system", "run" | "run_all" | "start" | "Command" | "Process") => &[Effect::Programs],
        ("system", "Output" | "RunError" | "Writable") => &[],
        ("system", _) => &[Effect::Environment],
        ("log", _) => &[Effect::Console],
        ("sound", "record") => &[Effect::Device],
        ("browser" | "graphics", name) => page_effects(name),
        _ => &[],
    }
}

/// The effects of what a page or an app asks for: the functions giving a
/// command, and the command itself written out (`Command.Fetch`), where one
/// not named here needs the most there is.
fn page_effects(name: &str) -> &'static [Effect] {
    if let Some(command) = name.strip_prefix("Command.") {
        return match command {
            "Fetch" | "Upload" | "Download" | "Open" | "OpenSocket" | "SendSocket"
            | "CloseSocket" | "Media" => &[Effect::Network],
            "Save" | "Load" | "Remove" | "Persist" | "OpenFiles" | "SaveFile" | "SaveSecret"
            | "LoadSecret" | "RemoveSecret" => &[Effect::Files],
            "Locate" | "PickPhoto" | "Record" | "StopRecording" | "Notify" | "Unnotify"
            | "Notifications" | "AskPush" | "Share" | "Copy" | "CopyText" | "Paste" => {
                &[Effect::Device]
            }
            "Quit" | "Title" | "Send" | "Sound" | "Apart" | "Clock" | "After" | "TextArea"
            | "Access" | "Icon" | "Fullscreen" | "LockPointer" | "Prefer" | "Frames" | "Feel"
            | "ShareFiles" | "MenuBar" | "Glide" | "Focus" | "Go" | "Replace" | "Back" | "Meta"
            | "Status" | "Language" | "Font" | "Rumble" | "ScrollTo" => &[],
            _ => &[Effect::Foreign],
        };
    }
    match name {
        "fetch" | "upload" | "download" | "open_socket" | "send_socket" | "close_socket"
        | "open_url" | "play_media" => &[Effect::Network],
        // (A script of the package's own, or of another site, in the page.)
        "script" | "inline_script" => &[Effect::Network],
        "save" | "load" | "remove" | "persist" | "persisted" | "open_files" | "save_file"
        | "save_secret" | "load_secret" | "remove_secret" => &[Effect::Files],
        "position"
        | "take_photo"
        | "pick_photo"
        | "record"
        | "stop_recording"
        | "notify_at"
        | "cancel_notification"
        | "ask_notifications"
        | "ask_push"
        | "share"
        | "copy"
        | "copy_text"
        | "paste" => &[Effect::Device],
        _ => &[],
    }
}

/// The effects of a built-in function used without an import.
pub fn built_in_effects(name: &str) -> &'static [Effect] {
    built_ins::find(name).map_or(&[], |built_in| built_in.needs)
}

/// A version, `1.2.0`; tags are written `v1.2.0` or `1.2.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// `1`, `1.2`, `1.2.3`, with or without a leading `v`.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let parts: Vec<&str> = text.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let mut numbers = [0u64; 3];
        for (slot, part) in numbers.iter_mut().zip(&parts) {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            *slot = part.parse().ok()?;
        }
        Some(Version {
            major: numbers[0],
            minor: numbers[1],
            patch: numbers[2],
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Where a package comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Git {
        url: String,
        version: Version,
    },
    /// A folder, relative to the manifest's folder as written.
    Path(PathBuf),
}

/// One line of `[dependencies]`.
#[derive(Clone, Debug)]
pub struct Requirement {
    /// The name imports use: `markdown`.
    pub name: String,
    pub source: Source,
    pub allow: BTreeSet<Effect>,
    /// The line, in the source map.
    pub span: Span,
}

/// A `destrier.toml`.
#[derive(Clone, Debug, Default)]
pub struct Manifest {
    /// `[package] name`, the name `dst add` suggests for it.
    pub name: Option<String>,
    pub requirements: Vec<Requirement>,
}

/// A git URL as dst uses it: `github.com/a/b` gets `https://`, and a
/// trailing `/` or `.git` is dropped, so that one repository has one name.
pub fn normalize_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    if url.contains("://")
        || url.starts_with("git@")
        || url.starts_with('/')
        || url.starts_with('.')
        || is_drive_path(url)
    {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

/// A Windows path from its drive (`C:/repos/a` or `C:\repos\a`): a folder,
/// not a host.
fn is_drive_path(url: &str) -> bool {
    let bytes = url.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

/// `github.com/a/markdown@1.2.0` split at its last `@`.
pub fn split_versioned(text: &str) -> (&str, Option<&str>) {
    match text.rsplit_once('@') {
        Some((url, version))
            if !url.is_empty() && !version.contains('/') && !version.contains(':') =>
        {
            (url, Some(version))
        }
        _ => (text, None),
    }
}

/// Whether `name` can be imported: a Destrier identifier.
pub fn is_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && characters.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
}

/// The import name a repository suggests: `markdown` for
/// `github.com/a/markdown`, `date_tools` for `.../date-tools`.
pub fn name_from_url(url: &str) -> String {
    let last = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(url);
    let last = last.strip_suffix(".git").unwrap_or(last);
    let mut name: String = last
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.starts_with(|character: char| character.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

fn span_of(range: Option<std::ops::Range<usize>>, base: usize) -> Span {
    match range {
        Some(range) => Span::new(base + range.start, base + range.end),
        None => Span::at(base),
    }
}

/// Reads a manifest whose text starts at `base` in the source map.
pub fn parse_manifest(text: &str, base: usize) -> Result<Manifest, Vec<Diagnostic>> {
    let document = match toml_edit::Document::parse(text.to_string()) {
        Ok(document) => document,
        Err(error) => {
            return Err(vec![
                Diagnostic::error(
                    format!("`{MANIFEST}` is not valid TOML"),
                    span_of(error.span(), base),
                )
                .with_label(error.message().to_string()),
            ]);
        }
    };
    let mut manifest = Manifest::default();
    let mut problems = Vec::new();
    let table = document.as_table();
    if let Some(package) = table.get("package").and_then(|item| item.as_table_like())
        && let Some(name) = package.get("name")
    {
        match name.as_str() {
            Some(name) if is_name(name) => manifest.name = Some(name.to_string()),
            _ => problems.push(
                Diagnostic::error(
                    "a package's name must be a Destrier name",
                    span_of(name.span(), base),
                )
                .with_label("not a name")
                .with_help("lowercase letters, digits and `_`, like `markdown` or `date_tools`"),
            ),
        }
    }
    for (key, _) in table.iter() {
        // `[bundle]` is read by `dst bundle` (src/bundle.rs), `[web]` when a
        // page is built (src/offline.rs).
        if !["package", "dependencies", "bundle", "web", "update"].contains(&key) {
            let span = table
                .key(key)
                .map_or(Span::at(base), |key| span_of(key.span(), base));
            problems.push(
                Diagnostic::error(format!("`{MANIFEST}` has no section `{key}`"), span)
                    .with_label("unknown")
                    .with_help(
                        "its sections are `[package]`, `[dependencies]`, `[bundle]` and `[web]`",
                    ),
            );
        }
    }
    let Some(dependencies) = table.get("dependencies") else {
        return if problems.is_empty() {
            Ok(manifest)
        } else {
            Err(problems)
        };
    };
    let Some(dependencies) = dependencies.as_table_like() else {
        problems.push(
            Diagnostic::error(
                "`dependencies` must be a table",
                span_of(dependencies.span(), base),
            )
            .with_label("not a table"),
        );
        return Err(problems);
    };
    for (name, item) in dependencies.iter() {
        let key_span = dependencies
            .key(name)
            .map_or(Span::at(base), |key| span_of(key.span(), base));
        let span = key_span.to(span_of(item.span(), base));
        if !is_name(name) {
            problems.push(
                Diagnostic::error(format!("`{name}` cannot be imported"), key_span)
                    .with_label("not a Destrier name")
                    .with_help(format!(
                        "name it like a module, such as `{}`",
                        name_from_url(name)
                    )),
            );
            continue;
        }
        match requirement(name, item, span, base) {
            Ok(requirement) => manifest.requirements.push(requirement),
            Err(problem) => problems.push(problem),
        }
    }
    if problems.is_empty() {
        Ok(manifest)
    } else {
        Err(problems)
    }
}

fn requirement(
    name: &str,
    item: &toml_edit::Item,
    span: Span,
    base: usize,
) -> Result<Requirement, Diagnostic> {
    let needs_version = |at: Span| {
        Diagnostic::error(format!("`{name}` needs a version"), at)
            .with_label("no version")
            .with_help("write the version after `@`, like \"github.com/a/markdown@1.2.0\", or run `dst add` to pick the latest")
    };
    let bad_version = |text: &str, at: Span| {
        Diagnostic::error(format!("`{text}` is not a version"), at)
            .with_label("expected a version like 1.2.0")
    };
    if let Some(text) = item.as_str() {
        let at = span_of(item.span(), base);
        let (url, version) = split_versioned(text);
        let Some(version) = version else {
            return Err(needs_version(at));
        };
        let Some(version) = Version::parse(version) else {
            return Err(bad_version(version, at));
        };
        return Ok(Requirement {
            name: name.to_string(),
            source: Source::Git {
                url: normalize_url(url),
                version,
            },
            allow: BTreeSet::new(),
            span,
        });
    }
    let Some(table) = item.as_table_like() else {
        return Err(Diagnostic::error(
            format!("`{name}` must be a git URL with its version, or a table"),
            span,
        )
        .with_label("expected \"url@version\" or { git = ..., version = ... }"));
    };
    let mut allow = BTreeSet::new();
    if let Some(list) = table.get("allow") {
        let at = span_of(list.span(), base);
        let Some(array) = list.as_array() else {
            return Err(Diagnostic::error("`allow` must be a list", at).with_label("not a list"));
        };
        for value in array.iter() {
            let at = span_of(value.span(), base);
            let word = value.as_str().unwrap_or("");
            let Some(effect) = Effect::from_word(word) else {
                return Err(Diagnostic::error(format!("`{word}` is not an effect"), at)
                    .with_label("unknown")
                    .with_help(format!(
                        "the effects are {}",
                        Effect::ALL
                            .iter()
                            .map(|effect| format!("\"{}\"", effect.word()))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
            };
            allow.insert(effect);
        }
    }
    for (key, value) in table.iter() {
        if !matches!(key, "git" | "version" | "path" | "allow") {
            return Err(Diagnostic::error(
                format!("unknown key `{key}`"),
                span_of(value.span(), base),
            )
            .with_label("not a package setting")
            .with_help("a package takes `git` and `version`, or `path`, and `allow`"));
        }
    }
    let source = match (table.get("git"), table.get("path")) {
        (Some(_), Some(path)) => {
            return Err(Diagnostic::error(
                format!("`{name}` has both `git` and `path`"),
                span_of(path.span(), base),
            )
            .with_label("pick one"));
        }
        (Some(git), None) => {
            let at = span_of(git.span(), base);
            let Some(url) = git.as_str() else {
                return Err(Diagnostic::error("`git` must be a string", at).with_label("not a URL"));
            };
            let Some(version) = table.get("version") else {
                return Err(needs_version(span));
            };
            let at = span_of(version.span(), base);
            let text = version.as_str().unwrap_or("");
            let Some(version) = Version::parse(text) else {
                return Err(bad_version(text, at));
            };
            Source::Git {
                url: normalize_url(url),
                version,
            }
        }
        (None, Some(path)) => {
            let at = span_of(path.span(), base);
            let Some(path) = path.as_str() else {
                return Err(
                    Diagnostic::error("`path` must be a string", at).with_label("not a path")
                );
            };
            Source::Path(PathBuf::from(path))
        }
        (None, None) => {
            return Err(
                Diagnostic::error(format!("`{name}` needs `git` or `path`"), span)
                    .with_label("where does it come from?"),
            );
        }
    };
    Ok(Requirement {
        name: name.to_string(),
        source,
        allow,
        span,
    })
}

/// One project or package of the program.
#[derive(Clone, Debug)]
pub struct Unit {
    /// The start of its modules' full names: empty for the project,
    /// `markdown` for a package (its `lib.dst` is the module `markdown`, its
    /// `tables.dst` the module `markdown.tables`).
    pub prefix: String,
    /// The folder its module paths start from.
    pub root: PathBuf,
    /// Its packages, by the name its imports use.
    pub dependencies: HashMap<String, usize>,
    /// What it may do; `None` for the project, which may do anything.
    pub allow: Option<BTreeSet<Effect>>,
    /// How messages name it: `markdown (github.com/a/markdown 1.2.0)`.
    pub label: String,
    /// The manifest line of the project that brings it in, for help.
    pub line: Option<Span>,
    /// The name the project gives it, if the project lists it.
    pub project_name: Option<String>,
}

/// The project and every package it uses.
#[derive(Clone, Debug)]
pub struct Packages {
    pub units: Vec<Unit>,
    /// The folder of the project's manifest, if it has one.
    pub manifest_folder: Option<PathBuf>,
}

impl Packages {
    /// A project with no packages, whose module paths start from `root`.
    pub fn none(root: &Path) -> Packages {
        Packages {
            units: vec![Unit {
                prefix: String::new(),
                root: root.to_path_buf(),
                dependencies: HashMap::default(),
                allow: None,
                label: String::new(),
                line: None,
                project_name: None,
            }],
            manifest_folder: None,
        }
    }

    /// The unit a module belongs to, by its full name, and the module's
    /// path inside it (`["tables"]`; empty for a package's `lib.dst`).
    pub fn unit_of<'a>(&self, module: &'a str) -> (usize, Vec<&'a str>) {
        for (index, unit) in self.units.iter().enumerate().skip(1) {
            if module == unit.prefix {
                return (index, Vec::new());
            }
            if let Some(rest) = module
                .strip_prefix(unit.prefix.as_str())
                .and_then(|rest| rest.strip_prefix('.'))
            {
                return (index, rest.split('.').collect());
            }
        }
        let parts = if module.is_empty() {
            Vec::new()
        } else {
            module.split('.').collect()
        };
        (0, parts)
    }

    /// The full module name of a path inside a unit.
    pub fn full_name(&self, unit: usize, parts: &[&str]) -> String {
        let prefix = &self.units[unit].prefix;
        let parts: &[&str] = if unit != 0 && parts == [TOP_FILE] {
            &[]
        } else {
            parts
        };
        match (prefix.is_empty(), parts.is_empty()) {
            (true, _) => parts.join("."),
            (false, true) => prefix.clone(),
            (false, false) => format!("{prefix}.{}", parts.join(".")),
        }
    }

    /// The file of a module, by its full name.
    pub fn file_of(&self, module: &str) -> PathBuf {
        let (unit, parts) = self.unit_of(module);
        let mut file = self.units[unit].root.clone();
        if parts.is_empty() && unit != 0 {
            file.push(TOP_FILE);
        }
        for part in parts {
            file.push(part);
        }
        file.set_extension(crate::modules::EXTENSION);
        file
    }
}

/// The folder downloaded packages are kept in: `DESTRIER_PACKAGES`, or
/// `packages` in dst's cache folder.
pub fn packages_folder() -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os("DESTRIER_PACKAGES").filter(|folder| !folder.is_empty())
    {
        return Some(PathBuf::from(folder));
    }
    if let Some(folder) = std::env::var_os("DESTRIER_CACHE")
        && !folder.is_empty()
        && folder != "off"
    {
        return Some(PathBuf::from(folder).join("packages"));
    }
    Some(crate::driver::user_cache_folder()?.join("packages"))
}

/// The folder of the nearest `destrier.toml` at or above `folder`.
pub fn find_manifest(folder: &Path) -> Option<PathBuf> {
    let start = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let mut current = Some(start.as_path());
    while let Some(folder) = current {
        if folder.join(MANIFEST).is_file() {
            return Some(folder.to_path_buf());
        }
        current = folder.parent();
    }
    None
}

/// One version of a package, as recorded in `destrier.lock`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub commit: String,
    pub checksum: String,
}

type Lock = BTreeMap<(String, Version), Locked>;

pub fn read_lock(folder: &Path) -> Result<Lock, String> {
    let file = folder.join(LOCKFILE);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Ok(Lock::new());
    };
    let document: toml_edit::DocumentMut = text.parse().map_err(|error| {
        format!(
            "`{}` is not valid TOML: {error}",
            crate::source::shown_path(&file)
        )
    })?;
    let mut lock = Lock::new();
    if let Some(packages) = document
        .get("package")
        .and_then(|item| item.as_array_of_tables())
    {
        for package in packages.iter() {
            let field = |key: &str| {
                package
                    .get(key)
                    .and_then(|item| item.as_str())
                    .map(str::to_string)
            };
            let (Some(url), Some(version), Some(commit), Some(checksum)) = (
                field("git"),
                field("version").as_deref().and_then(Version::parse),
                field("commit"),
                field("checksum"),
            ) else {
                return Err(format!(
                    "`{}` has an incomplete [[package]]",
                    crate::source::shown_path(&file)
                ));
            };
            lock.insert((url, version), Locked { commit, checksum });
        }
    }
    Ok(lock)
}

pub fn lock_text(lock: &Lock) -> String {
    let mut text = String::from(
        "# Written by dst: the commit and checksum of every package version the\n\
         # project's packages were chosen from. Commit it; do not edit it.\n",
    );
    for ((url, version), locked) in lock {
        text.push_str(&format!(
            "\n[[package]]\ngit = \"{url}\"\nversion = \"{version}\"\ncommit = \"{}\"\nchecksum = \"{}\"\n",
            locked.commit, locked.checksum
        ));
    }
    text
}

/// The SHA-256 of a folder's files, by their paths and contents: `.git` and
/// dst's marker file left out.
pub fn folder_checksum(folder: &Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    collect_files(folder, folder, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for relative in files {
        let bytes = std::fs::read(folder.join(&relative))?;
        let name = relative.to_string_lossy().replace('\\', "/");
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("sha256-{hex}"))
}

fn collect_files(root: &Path, folder: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" || name == MARKER {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_files(root, &path, files)?;
        } else if kind.is_file() {
            files.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
        }
    }
    Ok(())
}

fn git() -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    command
}

/// The versions a repository has tags for, oldest first.
pub fn remote_versions(url: &str) -> Result<Vec<Version>, String> {
    let output = git()
        .args(["ls-remote", "--tags", "--refs", url])
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot list the versions of {url}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut versions: Vec<Version> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once("refs/tags/"))
        .filter_map(|(_, tag)| Version::parse(tag))
        .collect();
    versions.sort();
    versions.dedup();
    Ok(versions)
}

/// The cache folder of one version of a repository.
fn version_folder(packages: &Path, url: &str, version: Version) -> PathBuf {
    let cleaned: String = url
        .replace("://", "/")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_' | '/') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let mut folder = packages.to_path_buf();
    for part in cleaned.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            continue;
        }
        folder.push(part);
    }
    folder.push(version.to_string());
    folder
}

fn read_marker(folder: &Path) -> Option<Locked> {
    let text = std::fs::read_to_string(folder.join(MARKER)).ok()?;
    let mut lines = text.lines();
    Some(Locked {
        commit: lines.next()?.to_string(),
        checksum: lines.next()?.to_string(),
    })
}

/// A downloaded version: its folder and what was found there.
pub struct Fetched {
    pub folder: PathBuf,
    pub locked: Locked,
}

/// Why a package could not be had.
pub enum FetchError {
    /// Not downloaded, and downloads are off (the language server).
    Missing,
    Failed(String),
}

/// The folder of `url` at `version`, downloaded if it is not yet.
pub fn fetch(url: &str, version: Version) -> Result<Fetched, FetchError> {
    let Some(packages) = packages_folder() else {
        return Err(FetchError::Failed(
            "no folder to keep packages in: set DESTRIER_PACKAGES or HOME".to_string(),
        ));
    };
    let folder = version_folder(&packages, url, version);
    if let Some(locked) = read_marker(&folder) {
        return Ok(Fetched { folder, locked });
    }
    if !downloads_allowed() {
        return Err(FetchError::Missing);
    }
    let parent = folder.parent().unwrap_or(&packages).to_path_buf();
    std::fs::create_dir_all(&parent).map_err(|error| {
        FetchError::Failed(format!(
            "cannot create `{}`: {error}",
            crate::source::shown_path(&parent)
        ))
    })?;
    let temporary = parent.join(format!(".download-{}-{version}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temporary);
    eprintln!("downloading {url} {version}");
    let mut last_error = String::new();
    let mut cloned = false;
    for tag in [format!("v{version}"), version.to_string()] {
        let output = git()
            .args([
                "-c",
                "advice.detachedHead=false",
                "clone",
                "--quiet",
                "--depth",
                "1",
                "--branch",
            ])
            .arg(&tag)
            .arg(url)
            .arg(&temporary)
            .output()
            .map_err(|error| FetchError::Failed(format!("cannot run git: {error}")))?;
        if output.status.success() {
            cloned = true;
            break;
        }
        last_error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let _ = std::fs::remove_dir_all(&temporary);
    }
    if !cloned {
        return Err(FetchError::Failed(format!(
            "cannot download {url} {version} (tag v{version}): {last_error}"
        )));
    }
    let commit = git()
        .arg("-C")
        .arg(&temporary)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .ok_or_else(|| FetchError::Failed(format!("cannot read the commit of {url} {version}")))?;
    let _ = std::fs::remove_dir_all(temporary.join(".git"));
    let checksum = folder_checksum(&temporary).map_err(|error| {
        FetchError::Failed(format!(
            "cannot read the download of {url} {version}: {error}"
        ))
    })?;
    std::fs::write(temporary.join(MARKER), format!("{commit}\n{checksum}\n")).map_err(|error| {
        FetchError::Failed(format!("cannot write to the package cache: {error}"))
    })?;
    if std::fs::rename(&temporary, &folder).is_err() {
        // Another dst downloaded it meanwhile.
        let _ = std::fs::remove_dir_all(&temporary);
    }
    let locked = read_marker(&folder)
        .ok_or_else(|| FetchError::Failed(format!("cannot keep {url} {version} in the cache")))?;
    Ok(Fetched { folder, locked })
}

/// A package version or folder met while choosing versions.
struct Node {
    folder: PathBuf,
    manifest: Manifest,
    /// Where its requirements' spans point: its manifest in the source map.
    label: String,
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    Git(String),
    Path(PathBuf),
}

/// Reads the project's manifest (the nearest `destrier.toml` at or above
/// `root`), chooses every package's version, downloads what is missing
/// (when allowed) and checks the downloads against `destrier.lock`. The
/// manifests read are added to `sources`, so that errors can point into
/// them. A folder with no manifest has no packages.
pub fn resolve(root: &Path, sources: &mut SourceMap) -> Result<Packages, Vec<Diagnostic>> {
    let mut packages = Packages::none(root);
    let Some(manifest_folder) = find_manifest(root) else {
        return Ok(packages);
    };
    packages.manifest_folder = Some(manifest_folder.clone());
    let project = read_manifest_file(&manifest_folder, sources)?;
    if project.requirements.is_empty() {
        let lockfile = manifest_folder.join(LOCKFILE);
        if downloads_allowed() && lockfile.is_file() {
            let _ = std::fs::remove_file(lockfile);
        }
        return Ok(packages);
    }
    let manifest_at = Span::at(sources.files.last().map_or(0, |file| file.base));
    let lock_problem = |message: String| Diagnostic::error(message, manifest_at);
    let mut lock = match read_lock(&manifest_folder) {
        Ok(lock) => lock,
        Err(message) => return Err(vec![lock_problem(message)]),
    };
    let original_lock = lock.clone();

    // Minimal version selection: visit every version any requirement names,
    // and use, for each repository, the highest version asked for.
    let mut problems = Vec::new();
    let mut nodes: HashMap<(Key, Option<Version>), Node> = HashMap::default();
    let mut selected: BTreeMap<String, (Version, Span)> = BTreeMap::new();
    let mut queue: VecDeque<(PathBuf, bool, Requirement)> = project
        .requirements
        .iter()
        .cloned()
        .map(|requirement| (manifest_folder.clone(), true, requirement))
        .collect();
    let mut visited_lock = Lock::new();
    while let Some((base_folder, from_project, requirement)) = queue.pop_front() {
        let (key, version, folder) = match &requirement.source {
            Source::Git { url, version } => {
                match selected.get(url) {
                    Some((chosen, at)) if chosen.major != version.major => {
                        problems.push(
                            Diagnostic::error(
                                format!(
                                    "{url} is needed both at version {chosen} and at version {version}"
                                ),
                                requirement.span,
                            )
                            .with_label(format!("needs {version}"))
                            .with_related(*at, format!("needs {chosen}"))
                            .with_help(
                                "a program uses one version of each package, and versions with another first number are not compatible",
                            ),
                        );
                        continue;
                    }
                    Some((chosen, _)) if *chosen >= *version => {}
                    _ => {
                        selected.insert(url.clone(), (*version, requirement.span));
                    }
                }
                let key = (Key::Git(url.clone()), Some(*version));
                if nodes.contains_key(&key) {
                    continue;
                }
                let fetched = match fetch(url, *version) {
                    Ok(fetched) => fetched,
                    Err(FetchError::Missing) => {
                        problems.push(
                            Diagnostic::error(
                                format!("the package `{}` is not downloaded", requirement.name),
                                requirement.span,
                            )
                            .with_label(format!("{url} {version}"))
                            .with_help("run `dst check` on the program once to download it"),
                        );
                        continue;
                    }
                    Err(FetchError::Failed(message)) => {
                        problems.push(
                            Diagnostic::error(
                                format!("cannot get the package `{}`", requirement.name),
                                requirement.span,
                            )
                            .with_label(format!("{url} {version}"))
                            .with_help(message),
                        );
                        continue;
                    }
                };
                let lock_key = (url.clone(), *version);
                match lock.get(&lock_key) {
                    Some(locked) if *locked != fetched.locked => {
                        problems.push(
                            Diagnostic::error(
                                format!(
                                    "{url} {version} is not what `{LOCKFILE}` recorded"
                                ),
                                requirement.span,
                            )
                            .with_label("checksum mismatch")
                            .with_help(format!(
                                "recorded commit {} ({}), found commit {} ({})",
                                locked.commit, locked.checksum, fetched.locked.commit, fetched.locked.checksum
                            ))
                            .with_help(
                                "the tag was moved or the download was changed; if you trust the new one, remove its entry from destrier.lock",
                            ),
                        );
                        continue;
                    }
                    Some(_) => {}
                    None => {
                        lock.insert(lock_key.clone(), fetched.locked.clone());
                    }
                }
                visited_lock.insert(lock_key, fetched.locked.clone());
                (Key::Git(url.clone()), Some(*version), fetched.folder)
            }
            Source::Path(path) => {
                if !from_project && !base_folder.starts_with(&manifest_folder) {
                    problems.push(
                        Diagnostic::error(
                            format!(
                                "a downloaded package cannot use the folder `{}`",
                                crate::source::shown_path(path)
                            ),
                            requirement.span,
                        )
                        .with_label("folder packages are for the project's own use")
                        .with_help(
                            "publish that package in a git repository and require it by URL",
                        ),
                    );
                    continue;
                }
                let folder = base_folder.join(path);
                let Ok(folder) = std::fs::canonicalize(&folder) else {
                    problems.push(
                        Diagnostic::error(
                            format!(
                                "cannot find the folder `{}`",
                                crate::source::shown_path(&folder)
                            ),
                            requirement.span,
                        )
                        .with_label("no such folder"),
                    );
                    continue;
                };
                (Key::Path(folder.clone()), None, folder)
            }
        };
        let node_key = (key, version);
        if nodes.contains_key(&node_key) {
            continue;
        }
        let label = match (&requirement.source, version) {
            (Source::Git { url, .. }, Some(version)) => format!("{url} {version}"),
            _ => crate::source::shown_path(&folder),
        };
        let manifest = if folder.join(MANIFEST).is_file() {
            match read_manifest_file(&folder, sources) {
                Ok(manifest) => manifest,
                Err(mut found) => {
                    problems.append(&mut found);
                    continue;
                }
            }
        } else {
            Manifest::default()
        };
        for inner in &manifest.requirements {
            queue.push_back((folder.clone(), false, inner.clone()));
        }
        nodes.insert(
            node_key,
            Node {
                folder,
                manifest,
                label,
            },
        );
    }
    if !problems.is_empty() {
        return Err(problems);
    }

    // The lockfile keeps the versions read, and only them.
    if downloads_allowed() && visited_lock != original_lock {
        lock = visited_lock;
        if let Err(error) = std::fs::write(manifest_folder.join(LOCKFILE), lock_text(&lock)) {
            return Err(vec![lock_problem(format!(
                "cannot write `{LOCKFILE}`: {error}"
            ))]);
        }
    }

    // One unit per repository (at its chosen version) and per folder.
    let chosen = |source: &Source, base: &Path| -> (Key, Option<Version>) {
        match source {
            Source::Git { url, .. } => (Key::Git(url.clone()), Some(selected[url].0)),
            Source::Path(path) => (
                Key::Path(
                    std::fs::canonicalize(base.join(path)).unwrap_or_else(|_| base.join(path)),
                ),
                None,
            ),
        }
    };
    let mut index_of: HashMap<(Key, Option<Version>), usize> = HashMap::default();
    let mut used: BTreeSet<String> = BTreeSet::new();
    // Breadth first from the project, so that its own names win.
    let mut order: VecDeque<(usize, PathBuf, Requirement)> = project
        .requirements
        .iter()
        .cloned()
        .map(|requirement| (0, manifest_folder.clone(), requirement))
        .collect();
    let mut edges: Vec<(usize, usize, BTreeSet<Effect>)> = Vec::new();
    while let Some((from, base, requirement)) = order.pop_front() {
        let key = chosen(&requirement.source, &base);
        let index = match index_of.get(&key) {
            Some(&index) => index,
            None => {
                let node = &nodes[&key];
                let prefix = if from == 0 {
                    if let Some(problem) = clash(&requirement, root) {
                        problems.push(problem);
                    }
                    requirement.name.clone()
                } else {
                    unique_prefix(&requirement.name, &used, root)
                };
                used.insert(prefix.clone());
                let index = packages.units.len();
                packages.units.push(Unit {
                    prefix,
                    root: node.folder.clone(),
                    dependencies: HashMap::default(),
                    allow: Some(BTreeSet::new()),
                    label: format!("`{}` ({})", requirement.name, node.label),
                    line: None,
                    project_name: None,
                });
                index_of.insert(key.clone(), index);
                for inner in &node.manifest.requirements {
                    order.push_back((index, node.folder.clone(), inner.clone()));
                }
                index
            }
        };
        if from == 0 {
            if packages.units[0]
                .dependencies
                .contains_key(&requirement.name)
            {
                continue;
            }
            let unit = &mut packages.units[index];
            if unit.project_name.is_none() {
                unit.project_name = Some(requirement.name.clone());
                unit.line = Some(requirement.span);
            }
        }
        packages.units[from]
            .dependencies
            .insert(requirement.name.clone(), index);
        edges.push((from, index, requirement.allow.clone()));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    // What each package may do: what a package that uses it allows it,
    // within what that package may do itself.
    loop {
        let mut changed = false;
        for (from, to, allow) in &edges {
            let granted: BTreeSet<Effect> = match &packages.units[*from].allow {
                None => allow.clone(),
                Some(own) => allow.intersection(own).copied().collect(),
            };
            let target = packages.units[*to].allow.get_or_insert_with(BTreeSet::new);
            for effect in granted {
                changed |= target.insert(effect);
            }
        }
        if !changed {
            break;
        }
    }
    Ok(packages)
}

/// An error when a name the project gives a package is already a library
/// module or a file or folder of the project.
fn clash(requirement: &Requirement, root: &Path) -> Option<Diagnostic> {
    let name = &requirement.name;
    let what = if crate::modules::library_module(name).is_some() {
        "a library module".to_string()
    } else if root
        .join(format!("{name}.{}", crate::modules::EXTENSION))
        .is_file()
    {
        format!("the file `{name}.{}`", crate::modules::EXTENSION)
    } else if root.join(name).is_dir() {
        format!("the folder `{name}`")
    } else {
        return None;
    };
    Some(
        Diagnostic::error(format!("`{name}` is both a package and {what}"), requirement.span)
            .with_label("ambiguous name")
            .with_help(format!(
                "give the package another name here (`{name}_package = ...`), and import it by that name"
            )),
    )
}

/// A module prefix for a package only other packages use: its name, made
/// unique.
fn unique_prefix(name: &str, used: &BTreeSet<String>, root: &Path) -> String {
    let taken = |candidate: &str| {
        used.contains(candidate)
            || crate::modules::library_module(candidate).is_some()
            || root
                .join(format!("{candidate}.{}", crate::modules::EXTENSION))
                .exists()
            || root.join(candidate).exists()
    };
    if !taken(name) {
        return name.to_string();
    }
    (2..)
        .map(|number| format!("{name}_{number}"))
        .find(|candidate| !taken(candidate))
        .expect("some number is free")
}

/// Reads `folder/destrier.toml` into the source map and parses it.
fn read_manifest_file(folder: &Path, sources: &mut SourceMap) -> Result<Manifest, Vec<Diagnostic>> {
    let file = folder.join(MANIFEST);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) => {
            return Err(vec![Diagnostic::error(
                format!(
                    "cannot read `{}`: {error}",
                    crate::source::shown_path(&file)
                ),
                Span::at(0),
            )]);
        }
    };
    let base = sources.end() + 1;
    sources
        .files
        .push(SourceFile::new(crate::source::shown_path(&file), text.clone()).at(base));
    parse_manifest(&text, base)
}

/// The help line telling how to allow an effect to a package.
pub fn allow_help(unit: &Unit, effect: Effect) -> String {
    match &unit.project_name {
        Some(name) => format!(
            "if you trust it, allow it in {MANIFEST}: `{name} = {{ ..., allow = [\"{}\"] }}`",
            effect.word()
        ),
        None => format!(
            "a package that uses it must allow it, and your {MANIFEST} must allow that package \"{}\" too",
            effect.word()
        ),
    }
}

/// Describes an effect for messages.
pub fn describe(effect: Effect) -> &'static str {
    effect.description()
}
