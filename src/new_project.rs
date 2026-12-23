//! `dst new`: a folder with a first program that runs, its tests, and the
//! project's `destrier.toml`.

use std::path::Path;
use std::process::ExitCode;

/// The kinds of project: `(name, what it is, its .dst files)`.
type Template = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

const TEMPLATES: [Template; 3] = [
    (
        "program",
        "a command line program",
        &[
            ("main.dst", include_str!("templates/program.dst")),
            ("greetings.dst", include_str!("templates/greetings.dst")),
        ],
    ),
    (
        "server",
        "a web API with a database",
        &[("main.dst", include_str!("templates/server.dst"))],
    ),
    (
        "app",
        "an app with widgets, for a window, a page or a phone",
        &[("main.dst", include_str!("templates/app.dst"))],
    ),
];

/// What `dst` writes beside the programs it builds, and databases.
const IGNORED: &str = "/main\n/main.exe\n/*-web/\n/*-linux/\n/*.app/\n*.db\n*.db-*\n";

/// `dst new <folder> [--template program|server|app]`
pub fn run(arguments: &[String]) -> ExitCode {
    let mut folder = None;
    let mut wanted = "program".to_string();
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--template" => match rest.next() {
                Some(name) => wanted = name.clone(),
                None => return refuse("`--template` needs a name"),
            },
            other if folder.is_none() && !other.starts_with('-') => {
                folder = Some(other.to_string());
            }
            other => return refuse(&format!("unexpected `{other}`")),
        }
    }
    let Some(folder) = folder else {
        return refuse("write `dst new <folder>`");
    };
    let Some((_, _, files)) = TEMPLATES.iter().find(|(name, ..)| *name == wanted) else {
        let known: Vec<String> = TEMPLATES
            .iter()
            .map(|(name, about, _)| format!("  {name:8} {about}"))
            .collect();
        return refuse(&format!(
            "there is no template `{wanted}`: use one of\n{}",
            known.join("\n")
        ));
    };
    match write(Path::new(&folder), files) {
        Ok(()) => {
            println!("made {folder}/, {}\n", about(&wanted));
            println!("  cd {folder}\n  dst run main.dst\n  dst test");
            ExitCode::SUCCESS
        }
        Err(problem) => refuse(&problem),
    }
}

fn about(name: &str) -> &'static str {
    TEMPLATES
        .iter()
        .find(|(known, ..)| *known == name)
        .map_or("", |(_, about, _)| about)
}

fn refuse(problem: &str) -> ExitCode {
    eprintln!("error: {problem}");
    ExitCode::from(2)
}

/// A folder's name as a package can be called: `My shop` is `my_shop`.
fn package_name(folder: &str) -> String {
    let name: String = folder
        .to_lowercase()
        .chars()
        .map(|next| {
            if next.is_ascii_alphanumeric() {
                next
            } else {
                '_'
            }
        })
        .collect();
    if name.starts_with(|first: char| first.is_ascii_lowercase()) {
        name
    } else {
        format!("project_{name}")
    }
}

fn write(folder: &Path, files: &[(&str, &str)]) -> Result<(), String> {
    let shown = destrier::source::shown_path(folder);
    // A folder with something in it is left alone; one made for the project
    // already, holding only `.git`, will do.
    let holds = std::fs::read_dir(folder)
        .is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() != ".git"));
    if holds || folder.is_file() {
        return Err(format!("`{shown}` is already there"));
    }
    std::fs::create_dir_all(folder).map_err(|error| format!("cannot make `{shown}`: {error}"))?;
    let name = std::fs::canonicalize(folder)
        .ok()
        .and_then(|full| Some(full.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| shown.clone());
    let name = package_name(&name);
    let mut manifest = toml_edit::DocumentMut::new();
    manifest["package"] = toml_edit::table();
    manifest["package"]["name"] = toml_edit::value(name.as_str());
    let manifest = manifest.to_string();
    let written = files.iter().copied().chain([
        ("destrier.toml", manifest.as_str()),
        (".gitignore", IGNORED),
    ]);
    for (name, text) in written {
        let file = folder.join(name);
        std::fs::write(&file, text).map_err(|error| {
            format!(
                "cannot write `{}`: {error}",
                destrier::source::shown_path(&file)
            )
        })?;
    }
    Ok(())
}
