//! `dst add`, `dst remove` and `dst update`: editing the project's
//! `destrier.toml` and bringing `destrier.lock` up to date (spec item 151).

use destrier::diagnostic::render_all;
use destrier::packages::{self, Effect, MANIFEST, Version};
use destrier::source::SourceMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use toml_edit::{DocumentMut, InlineTable, Item, Value};

const ADD_USAGE: &str = "\
Usage: dst add <git URL>[@version] [--name name] [--allow effect,...]
       dst add --path <folder> [--name name] [--allow effect,...]
Effects: console, files, network, database, mail, environment, foreign";

/// The project folder: the nearest folder with a `destrier.toml` at or
/// above the current one, or the current one.
fn project_folder() -> PathBuf {
    let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    packages::find_manifest(&here).unwrap_or(here)
}

fn read_document(folder: &Path) -> Result<(String, DocumentMut), String> {
    let file = folder.join(MANIFEST);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let name = folder
                .file_name()
                .map(|name| packages::name_from_url(&name.to_string_lossy()))
                .unwrap_or_else(|| "project".to_string());
            format!("[package]\nname = \"{name}\"\n\n[dependencies]\n")
        }
        Err(error) => {
            return Err(format!(
                "cannot read `{}`: {error}",
                destrier::source::shown_path(&file)
            ));
        }
    };
    let original = std::fs::read_to_string(&file).unwrap_or_default();
    let document = text.parse::<DocumentMut>().map_err(|error| {
        format!(
            "`{}` is not valid TOML: {error}",
            destrier::source::shown_path(&file)
        )
    })?;
    Ok((original, document))
}

/// Writes the manifest, then chooses versions, downloads and writes the
/// lockfile; on failure, puts the manifest back as it was.
fn save(folder: &Path, original: &str, document: &DocumentMut) -> ExitCode {
    let file = folder.join(MANIFEST);
    if let Err(error) = std::fs::write(&file, document.to_string()) {
        eprintln!(
            "error: cannot write `{}`: {error}",
            destrier::source::shown_path(&file)
        );
        return ExitCode::FAILURE;
    }
    let mut sources = SourceMap { files: Vec::new() };
    match packages::resolve(folder, &mut sources) {
        Ok(_) => ExitCode::SUCCESS,
        Err(problems) => {
            eprint!("{}", render_all(&problems, &sources));
            let restored = if original.is_empty() {
                std::fs::remove_file(&file)
            } else {
                std::fs::write(&file, original)
            };
            if restored.is_ok() {
                eprintln!("`{MANIFEST}` was left as it was");
            }
            ExitCode::FAILURE
        }
    }
}

fn dependencies(document: &mut DocumentMut) -> &mut toml_edit::Table {
    if !document.contains_key("dependencies") {
        document["dependencies"] = toml_edit::table();
    }
    document["dependencies"]
        .as_table_mut()
        .expect("`dependencies` is a table")
}

/// The URL as written in the manifest: without `https://`.
fn shown_url(url: &str) -> &str {
    url.strip_prefix("https://").unwrap_or(url)
}

fn entry(git: Option<(&str, Version)>, path: Option<&str>, allow: &[Effect]) -> Item {
    if allow.is_empty()
        && let Some((url, version)) = git
    {
        return toml_edit::value(format!("{}@{version}", shown_url(url)));
    }
    let mut table = InlineTable::new();
    if let Some((url, version)) = git {
        table.insert("git", Value::from(shown_url(url)));
        table.insert("version", Value::from(version.to_string()));
    }
    if let Some(path) = path {
        table.insert("path", Value::from(path));
    }
    if !allow.is_empty() {
        let mut list = toml_edit::Array::new();
        for effect in allow {
            list.push(effect.word());
        }
        table.insert("allow", Value::Array(list));
    }
    Item::Value(Value::InlineTable(table))
}

/// `dst add`.
pub fn add(arguments: &[String]) -> ExitCode {
    let mut name = None;
    let mut allow: Vec<Effect> = Vec::new();
    let mut path = None;
    let mut target = None;
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--name" => name = rest.next().cloned(),
            "--path" => path = rest.next().cloned(),
            "--allow" => {
                let Some(list) = rest.next() else {
                    eprintln!("{ADD_USAGE}");
                    return ExitCode::from(2);
                };
                for word in list
                    .split(',')
                    .map(str::trim)
                    .filter(|word| !word.is_empty())
                {
                    match Effect::ALL.into_iter().find(|effect| effect.word() == word) {
                        Some(effect) => {
                            if !allow.contains(&effect) {
                                allow.push(effect);
                            }
                        }
                        None => {
                            eprintln!("error: `{word}` is not an effect\n{ADD_USAGE}");
                            return ExitCode::from(2);
                        }
                    }
                }
            }
            other if target.is_none() && !other.starts_with("--") => {
                target = Some(other.to_string())
            }
            _ => {
                eprintln!("{ADD_USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    allow.sort();
    if path.is_some() == target.is_some() {
        eprintln!("{ADD_USAGE}");
        return ExitCode::from(2);
    }
    packages::allow_downloads(true);
    let folder = project_folder();
    let (original, mut document) = match read_document(&folder) {
        Ok(found) => found,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let (item, suggested, what) = if let Some(path) = &path {
        let manifest = Path::new(path).join(MANIFEST);
        let suggested = std::fs::read_to_string(&manifest)
            .ok()
            .and_then(|text| packages::parse_manifest(&text, 0).ok())
            .and_then(|manifest| manifest.name)
            .unwrap_or_else(|| {
                let folder = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
                packages::name_from_url(&folder.file_name().unwrap_or_default().to_string_lossy())
            });
        (
            entry(None, Some(path), &allow),
            suggested,
            format!("the folder {path}"),
        )
    } else {
        let target = target.expect("checked above");
        let (url, asked) = packages::split_versioned(&target);
        let url = packages::normalize_url(url);
        let asked = match asked.map(|text| (text, Version::parse(text))) {
            Some((text, None)) => {
                eprintln!("error: `{text}` is not a version");
                return ExitCode::from(2);
            }
            Some((_, Some(version))) => Some(version),
            None => None,
        };
        let versions = match packages::remote_versions(&url) {
            Ok(versions) => versions,
            Err(message) => {
                eprintln!("error: {message}");
                return ExitCode::FAILURE;
            }
        };
        let version = match asked {
            // The oldest version that is at least the one asked for, with
            // the same first number: the minimum the project needs.
            Some(asked) => versions
                .iter()
                .copied()
                .find(|version| *version >= asked && version.major == asked.major),
            None => versions.last().copied(),
        };
        let Some(version) = version else {
            let tags: Vec<String> = versions
                .iter()
                .map(|version| format!("v{version}"))
                .collect();
            if tags.is_empty() {
                eprintln!(
                    "error: {url} has no version tags; a package's versions are tags like v1.0.0"
                );
            } else {
                eprintln!(
                    "error: {url} has no version matching {}; its tags are {}",
                    asked.map(|version| version.to_string()).unwrap_or_default(),
                    tags.join(", ")
                );
            }
            return ExitCode::FAILURE;
        };
        let fetched = match packages::fetch(&url, version) {
            Ok(fetched) => fetched,
            Err(packages::FetchError::Failed(message)) => {
                eprintln!("error: {message}");
                return ExitCode::FAILURE;
            }
            Err(packages::FetchError::Missing) => unreachable!("downloads are on"),
        };
        let suggested = std::fs::read_to_string(fetched.folder.join(MANIFEST))
            .ok()
            .and_then(|text| packages::parse_manifest(&text, 0).ok())
            .and_then(|manifest| manifest.name)
            .unwrap_or_else(|| packages::name_from_url(&url));
        (
            entry(Some((&url, version)), None, &allow),
            suggested,
            format!("{} {version}", shown_url(&url)),
        )
    };
    let name = name.unwrap_or(suggested);
    if !packages::is_name(&name) {
        eprintln!("error: `{name}` cannot be imported; give a name like `markdown` with --name");
        return ExitCode::from(2);
    }
    let replaced = dependencies(&mut document).contains_key(&name);
    dependencies(&mut document).insert(&name, item);
    let code = save(&folder, &original, &document);
    if code == ExitCode::SUCCESS {
        let verb = if replaced { "changed" } else { "added" };
        println!("{verb} `{name}`: {what}");
        println!("import it with `from {name} import ...`");
    }
    code
}

/// `dst remove name...`.
pub fn remove(names: &[String]) -> ExitCode {
    if names.is_empty() {
        eprintln!("Usage: dst remove <name>...");
        return ExitCode::from(2);
    }
    packages::allow_downloads(true);
    let folder = project_folder();
    let (original, mut document) = match read_document(&folder) {
        Ok(found) => found,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::FAILURE;
        }
    };
    for name in names {
        if dependencies(&mut document).remove(name).is_none() {
            eprintln!("error: `{MANIFEST}` has no package `{name}`");
            return ExitCode::FAILURE;
        }
    }
    let code = save(&folder, &original, &document);
    if code == ExitCode::SUCCESS {
        for name in names {
            println!("removed `{name}`");
        }
    }
    code
}

/// `dst update [name...]`: each package (or those named) to its newest
/// version with the same first number.
pub fn update(names: &[String]) -> ExitCode {
    packages::allow_downloads(true);
    let folder = project_folder();
    let (original, mut document) = match read_document(&folder) {
        Ok(found) => found,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let manifest = match packages::parse_manifest(&document.to_string(), 0) {
        Ok(manifest) => manifest,
        Err(_) => {
            eprintln!("error: `{MANIFEST}` has errors; run `dst check` on the program to see them");
            return ExitCode::FAILURE;
        }
    };
    for name in names {
        if !manifest
            .requirements
            .iter()
            .any(|requirement| requirement.name == *name)
        {
            eprintln!("error: `{MANIFEST}` has no package `{name}`");
            return ExitCode::FAILURE;
        }
    }
    let mut changes = Vec::new();
    for requirement in &manifest.requirements {
        if !names.is_empty() && !names.contains(&requirement.name) {
            continue;
        }
        let packages::Source::Git { url, version } = &requirement.source else {
            continue;
        };
        let newest = match packages::remote_versions(url) {
            Ok(versions) => versions
                .into_iter()
                .filter(|found| found.major == version.major)
                .max(),
            Err(message) => {
                eprintln!("error: {message}");
                return ExitCode::FAILURE;
            }
        };
        let Some(newest) = newest.filter(|newest| newest > version) else {
            continue;
        };
        let item = &mut dependencies(&mut document)[requirement.name.as_str()];
        match item.as_value_mut() {
            Some(Value::InlineTable(table)) => {
                table.insert("version", Value::from(newest.to_string()));
            }
            _ => {
                let allow: Vec<Effect> = requirement.allow.iter().copied().collect();
                *item = entry(Some((url, newest)), None, &allow);
            }
        }
        changes.push(format!("{}: {version} -> {newest}", requirement.name));
    }
    let code = save(&folder, &original, &document);
    if code == ExitCode::SUCCESS {
        if changes.is_empty() {
            println!("every package is at its newest compatible version");
        }
        for change in changes {
            println!("updated {change}");
        }
    }
    code
}
