//! Packages (spec item 151): `destrier.toml`, git repositories with version
//! tags, minimal version selection, `destrier.lock`, allowed effects and the
//! `dst add`, `dst remove` and `dst update` commands. Each test makes its own
//! git repositories in a temporary folder and runs the `dst` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Place {
    folder: PathBuf,
}

impl Place {
    fn new(name: &str) -> Place {
        let folder =
            std::env::temp_dir().join(format!("destrier-packages-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("app")).unwrap();
        Place { folder }
    }

    fn app(&self) -> PathBuf {
        self.folder.join("app")
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.folder.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.folder.join(file)).unwrap_or_default()
    }

    /// A git repository at `repos/<name>` with `files`, committed and tagged
    /// `tag`. Calling it again commits the new files and adds the new tag.
    fn release(&self, name: &str, tag: &str, files: &[(&str, &str)]) -> String {
        let repository = self.folder.join("repos").join(name);
        if !repository.join(".git").exists() {
            std::fs::create_dir_all(&repository).unwrap();
            git(&repository, &["init", "-q"]);
        }
        for (file, text) in files {
            let path = repository.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(&repository, &["add", "-A"]);
        git(&repository, &["commit", "-q", "--allow-empty", "-m", tag]);
        git(&repository, &["tag", "-f", tag]);
        repository.display().to_string().replace('\\', "/")
    }

    fn dst(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dst"))
            .args(arguments)
            .current_dir(self.app())
            .env("DESTRIER_PACKAGES", self.folder.join("cache"))
            .env("DESTRIER_CACHE", self.folder.join("build-cache"))
            .output()
            .unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn git(folder: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(folder)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?}");
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn succeeds(output: Output) -> String {
    let shown = text(&output);
    assert!(output.status.success(), "expected success:\n{shown}");
    shown
}

fn fails(output: Output) -> String {
    let shown = text(&output);
    assert!(!output.status.success(), "expected a failure:\n{shown}");
    shown
}

const MARKDOWN: &str = "from .inline import emphasis\n\nfun render(text: String) -> String {\n    \"<p>{emphasis(text)}</p>\"\n}\n";
const INLINE: &str = "fun emphasis(text: String) -> String {\n    \"<em>{text}</em>\"\n}\n";

#[test]
fn a_package_is_added_imported_and_locked() {
    let place = Place::new("add");
    let url = place.release(
        "markdown",
        "v1.0.0",
        &[
            ("destrier.toml", "[package]\nname = \"markdown\"\n"),
            ("lib.dst", MARKDOWN),
            ("inline.dst", INLINE),
        ],
    );
    place.release(
        "markdown",
        "v1.1.0",
        &[("inline.dst", &INLINE.replace("em>", "strong>"))],
    );
    let added = succeeds(place.dst(&["add", &format!("{url}@1.0")]));
    assert!(added.contains("added `markdown`"), "{added}");
    let manifest = place.read("app/destrier.toml");
    assert!(
        manifest.contains(&format!("markdown = \"{url}@1.0.0\"")),
        "{manifest}"
    );
    let lock = place.read("app/destrier.lock");
    assert!(lock.contains("version = \"1.0.0\""), "{lock}");
    assert!(lock.contains("checksum = \"sha256-"), "{lock}");

    place.write(
        "app/main.dst",
        "from markdown import render\nfrom markdown.inline import emphasis\n\nprint(render(\"hi\"))\nprint(emphasis(\"x\"))\n",
    );
    let output = succeeds(place.dst(&["run", "main.dst"]));
    assert!(
        output.contains("<p><em>hi</em></p>\n<em>x</em>"),
        "{output}"
    );

    // `dst update` moves to the newest 1.x.
    let updated = succeeds(place.dst(&["update"]));
    assert!(updated.contains("markdown: 1.0.0 -> 1.1.0"), "{updated}");
    let output = succeeds(place.dst(&["run", "main.dst"]));
    assert!(output.contains("<strong>x</strong>"), "{output}");
    assert!(place.read("app/destrier.lock").contains("1.1.0"));
    assert!(!place.read("app/destrier.lock").contains("1.0.0"));

    succeeds(place.dst(&["remove", "markdown"]));
    assert!(!place.read("app/destrier.toml").contains("markdown ="));
    assert!(!place.app().join("destrier.lock").exists());
}

#[test]
fn the_highest_minimum_version_wins() {
    let place = Place::new("mvs");
    let words = place.release(
        "words",
        "v1.0.0",
        &[("lib.dst", "fun word() -> String {\n    \"one\"\n}\n")],
    );
    place.release(
        "words",
        "v1.1.0",
        &[(
            "lib.dst",
            "fun word() -> String {\n    \"one point one\"\n}\n",
        )],
    );
    place.release(
        "words",
        "v1.2.0",
        &[("lib.dst", "fun word() -> String {\n    \"newest\"\n}\n")],
    );
    // `phrases` needs words 1.1.0 and calls it `w`.
    let phrases = place.release(
        "phrases",
        "v0.1.0",
        &[
            (
                "destrier.toml",
                &format!("[dependencies]\nw = \"{words}@1.1.0\"\n"),
            ),
            (
                "lib.dst",
                "from w import word\n\nfun phrase() -> String {\n    \"say {word()}\"\n}\n",
            ),
        ],
    );
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nwords = \"{words}@1.0.0\"\nphrases = \"{phrases}@0.1.0\"\n"),
    );
    place.write(
        "app/main.dst",
        "from words import word\nfrom phrases import phrase\n\nprint(word())\nprint(phrase())\n",
    );
    let output = succeeds(place.dst(&["run", "main.dst"]));
    // 1.1.0 for both, never the newer 1.2.0.
    assert!(
        output.contains("one point one\nsay one point one"),
        "{output}"
    );
    let lock = place.read("app/destrier.lock");
    assert!(
        lock.contains("version = \"1.0.0\"") && lock.contains("version = \"1.1.0\""),
        "{lock}"
    );
    assert!(!lock.contains("1.2.0"), "{lock}");

    // Another first number is not compatible.
    place.release("words", "v2.0.0", &[]);
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nwords = \"{words}@2.0.0\"\nphrases = \"{phrases}@0.1.0\"\n"),
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(
        errors.contains("is needed both at version 2.0.0 and at version 1.1.0"),
        "{errors}"
    );
}

#[test]
fn a_moved_tag_is_refused() {
    let place = Place::new("moved");
    let url = place.release(
        "tags",
        "v1.0.0",
        &[("lib.dst", "fun one() -> Int {\n    1\n}\n")],
    );
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\ntags = \"{url}@1.0.0\"\n"),
    );
    place.write("app/main.dst", "from tags import one\n\nprint(one())\n");
    succeeds(place.dst(&["check", "main.dst"]));
    // Someone moves the tag to other code; a fresh machine downloads it.
    place.release(
        "tags",
        "v1.0.0",
        &[("lib.dst", "fun one() -> Int {\n    2\n}\n")],
    );
    std::fs::remove_dir_all(place.folder.join("cache")).unwrap();
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(
        errors.contains("is not what `destrier.lock` recorded"),
        "{errors}"
    );
    assert!(errors.contains("checksum mismatch"), "{errors}");
}

#[test]
fn packages_only_have_the_effects_they_are_allowed() {
    let place = Place::new("effects");
    let url = place.release(
        "chatty",
        "v1.0.0",
        &[
            (
                "lib.dst",
                "from http import get, Response, HttpError\n\nfun greet(name: String) {\n    print(\"hello {name}\")\n}\n\nfun ping() -> Response ! HttpError {\n    get(\"https://example.com\")!\n}\n",
            ),
            ("pure.dst", "fun double(x: Int) -> Int {\n    x * 2\n}\n"),
        ],
    );
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nchatty = \"{url}@1.0.0\"\n"),
    );
    place.write(
        "app/main.dst",
        "from chatty import greet\n\ngreet(\"Ada\")\n",
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(errors.contains("may not use the network"), "{errors}");
    assert!(errors.contains("`get` comes from `http`"), "{errors}");
    assert!(errors.contains("allow = [\"network\"]"), "{errors}");

    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nchatty = {{ git = \"{url}\", version = \"1.0.0\", allow = [\"network\"] }}\n"),
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(errors.contains("may not use the console"), "{errors}");
    assert!(errors.contains("it uses `print`"), "{errors}");

    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nchatty = {{ git = \"{url}\", version = \"1.0.0\", allow = [\"network\", \"console\"] }}\n"),
    );
    let output = succeeds(place.dst(&["run", "main.dst"]));
    assert!(output.contains("hello Ada"), "{output}");
}

#[test]
fn running_programs_and_hidden_ways_to_the_network_need_to_be_allowed() {
    let place = Place::new("programs");
    let url = place.release(
        "handy",
        "v1.0.0",
        &[
            (
                "lib.dst",
                "from system import run, environment\nfrom http import stream\nfrom browser import Command\n\nfun home() -> String {\n    environment(\"HOME\") ?? \"\"\n}\n",
            ),
        ],
    );
    let allow = |effects: &str| {
        place.write(
            "app/destrier.toml",
            &format!("[dependencies]\nhandy = {{ git = \"{url}\", version = \"1.0.0\", allow = [{effects}] }}\n"),
        );
    };
    place.write(
        "app/main.dst",
        "from handy import home\n\nprint(home().length() > 0)\n",
    );
    allow("\"environment\"");
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(errors.contains("may not use other programs"), "{errors}");
    assert!(errors.contains("`run` comes from `system`"), "{errors}");
    allow("\"environment\", \"programs\"");
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(errors.contains("may not use the network"), "{errors}");
    assert!(errors.contains("`stream` comes from `http`"), "{errors}");
    allow("\"environment\", \"programs\", \"network\"");
    succeeds(place.dst(&["run", "main.dst"]));
}

#[test]
fn a_package_gets_no_more_than_the_package_using_it() {
    let place = Place::new("transitive");
    let logger = place.release(
        "logger",
        "v1.0.0",
        &[("lib.dst", "fun log(text: String) {\n    print(text)\n}\n")],
    );
    // `service` lets `logger` print, but the project gives `service` nothing.
    let service = place.release(
        "service",
        "v1.0.0",
        &[
            (
                "destrier.toml",
                &format!("[dependencies]\nlogger = {{ git = \"{logger}\", version = \"1.0.0\", allow = [\"console\"] }}\n"),
            ),
            ("lib.dst", "from logger import log\n\nfun work() {\n    log(\"working\")\n}\n"),
        ],
    );
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nservice = \"{service}@1.0.0\"\n"),
    );
    place.write("app/main.dst", "from service import work\n\nwork()\n");
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(
        errors.contains("`logger`") && errors.contains("may not use the console"),
        "{errors}"
    );

    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nservice = {{ git = \"{service}\", version = \"1.0.0\", allow = [\"console\"] }}\n"),
    );
    let output = succeeds(place.dst(&["run", "main.dst"]));
    assert!(output.contains("working"), "{output}");
}

#[test]
fn folders_and_name_clashes() {
    let place = Place::new("folders");
    place.write("shared/destrier.toml", "[package]\nname = \"shared\"\n");
    place.write(
        "shared/lib.dst",
        "from .tools.numbers import twice\n\nfun four() -> Int {\n    twice(2)\n}\n",
    );
    place.write(
        "shared/tools/numbers.dst",
        "fun twice(x: Int) -> Int {\n    x * 2\n}\n",
    );
    let added = succeeds(place.dst(&["add", "--path", "../shared"]));
    assert!(added.contains("added `shared`"), "{added}");
    place.write("app/main.dst", "from shared import four\n\nprint(four())\n");
    let output = succeeds(place.dst(&["run", "main.dst"]));
    assert!(output.contains('4'), "{output}");

    // A package named like a library module, or like a file of the project.
    place.write(
        "app/destrier.toml",
        "[dependencies]\njson = { path = \"../shared\" }\n",
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(
        errors.contains("`json` is both a package and a library module"),
        "{errors}"
    );
    place.write("app/shared.dst", "fun four() -> Int {\n    4\n}\n");
    place.write(
        "app/destrier.toml",
        "[dependencies]\nshared = { path = \"../shared\" }\n",
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(
        errors.contains("`shared` is both a package and the file `shared.dst`"),
        "{errors}"
    );
}

#[test]
fn manifest_mistakes_point_into_the_manifest() {
    let place = Place::new("manifest");
    place.write("app/main.dst", "print(1)\n");
    place.write(
        "app/destrier.toml",
        "[dependencies]\nnoversion = \"github.com/a/b\"\nweird = { git = \"x\", version = \"1.0\", allow = [\"rockets\"] }\n",
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(errors.contains("`noversion` needs a version"), "{errors}");
    assert!(errors.contains("`rockets` is not an effect"), "{errors}");
    assert!(errors.contains("destrier.toml:2"), "{errors}");
}

#[test]
fn the_language_server_does_not_download() {
    let place = Place::new("offline");
    let url = place.release(
        "quiet",
        "v1.0.0",
        &[("lib.dst", "fun one() -> Int {\n    1\n}\n")],
    );
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nquiet = \"{url}@1.0.0\"\n"),
    );
    let entry = place.app().join("main.dst");
    let text = "from quiet import one\n\nprint(one())\n".to_string();
    // The library leaves downloads off unless the command line turns them on.
    // SAFETY: only this test reads DESTRIER_PACKAGES in this process.
    unsafe { std::env::set_var("DESTRIER_PACKAGES", place.folder.join("cache")) };
    let shown = entry.display().to_string();
    let result = destrier::modules::load_with(&shown, text, &place.app(), &|file| {
        std::fs::read_to_string(file)
    });
    let Err((diagnostics, _)) = result else {
        panic!("expected an error before the package is downloaded");
    };
    assert!(
        diagnostics[0].message.contains("is not downloaded"),
        "{diagnostics:?}"
    );
    assert!(!place.app().join("destrier.lock").exists());
}

#[test]
fn foreign_blocks_need_to_be_allowed() {
    let place = Place::new("foreign");
    let url = place.release(
        "maths",
        "v1.0.0",
        &[(
            "lib.dst",
            "foreign \"m\" {\n    pure fun cosine(x: Float) -> Float = \"cos\"\n}\n",
        )],
    );
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nmaths = \"{url}@1.0.0\"\n"),
    );
    place.write(
        "app/main.dst",
        "from maths import cosine\n\nprint(cosine(0.0)!)\n",
    );
    let errors = fails(place.dst(&["check", "main.dst"]));
    assert!(errors.contains("may not use C code"), "{errors}");
    assert!(errors.contains("allow = [\"foreign\"]"), "{errors}");
    place.write(
        "app/destrier.toml",
        &format!("[dependencies]\nmaths = {{ git = \"{url}\", version = \"1.0.0\", allow = [\"foreign\"] }}\n"),
    );
    let output = succeeds(place.dst(&["run", "main.dst"]));
    assert!(output.contains('1'), "{output}");
}

/// What each name of the library needs, and what the built-in functions it
/// reaches need, where that is more: a name added to the library changes this
/// list, and so is looked at.
#[test]
fn every_library_name_has_its_effects() {
    use destrier::built_ins::{self, Seen};
    use destrier::packages::{Effect, library_effects};
    use destrier::syntax::{Expression, ExpressionKind, Item};
    use destrier::web::visit::{Visitor, walk_expression, walk_item};
    use std::collections::{BTreeMap, BTreeSet};

    /// The names an item uses.
    #[derive(Default)]
    struct Names(BTreeSet<String>);
    impl Visitor for Names {
        fn expression(&mut self, expression: &mut Expression) {
            if let ExpressionKind::Name(name) = &expression.kind {
                self.0.insert(name.clone());
            }
            walk_expression(self, expression);
        }
    }

    let words = |effects: &BTreeSet<Effect>| -> String {
        let words: Vec<&str> = effects.iter().map(|effect| effect.word()).collect();
        if words.is_empty() {
            "nothing".to_string()
        } else {
            words.join(", ")
        }
    };
    let mut lines = Vec::new();
    for module in destrier::modules::library_names() {
        let source = destrier::modules::library_module(module).unwrap();
        let (mut program, _) = destrier::parser::parse_program(source);
        let mut uses: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut reaches: BTreeMap<String, BTreeSet<Effect>> = BTreeMap::new();
        let mut offered = BTreeSet::new();
        for function in built_ins::of_module(module) {
            let needs = function.needs.iter().copied().collect();
            reaches.insert(function.name.to_string(), needs);
            if function.seen == Seen::Imported {
                offered.insert(function.name.to_string());
            }
        }
        for item in &mut program.items {
            let name = match item {
                Item::Import(import) => {
                    let from: Vec<&str> =
                        import.path.iter().map(|part| part.name.as_str()).collect();
                    for name in &import.names {
                        let needs = library_effects(&from.join("."), &name.name);
                        reaches.insert(name.name.clone(), needs.iter().copied().collect());
                    }
                    continue;
                }
                Item::Function(function) => function.name.name.clone(),
                Item::Class(class) => class.name.name.clone(),
                Item::Enum(declared) => declared.name.name.clone(),
                _ => continue,
            };
            let mut names = Names::default();
            walk_item(&mut names, item);
            uses.entry(name.clone()).or_default().extend(names.0);
            offered.insert(name);
        }
        for private in &program.private {
            offered.remove(&private.name);
        }
        // What is reached through the module's other functions and classes.
        loop {
            let mut changed = false;
            for (name, used) in &uses {
                let found: BTreeSet<Effect> = used
                    .iter()
                    .filter_map(|used| reaches.get(used))
                    .flatten()
                    .copied()
                    .collect();
                let held = reaches.entry(name.clone()).or_default();
                let before = held.len();
                held.extend(found);
                changed |= held.len() > before;
            }
            if !changed {
                break;
            }
        }
        for name in offered {
            // (A method of an enum is reached through its values.)
            if name.contains('.') && !name.starts_with("Command.") {
                continue;
            }
            let needs: BTreeSet<Effect> = library_effects(module, &name).iter().copied().collect();
            let more: BTreeSet<Effect> = reaches
                .get(&name)
                .into_iter()
                .flatten()
                .filter(|effect| !needs.contains(effect))
                .copied()
                .collect();
            let mut line = format!("{module}.{name}: {}", words(&needs));
            if !more.is_empty() {
                line.push_str(&format!(" (reaches {})", words(&more)));
            }
            lines.push(line);
        }
    }
    let found = lines.join("\n") + "\n";
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/packages/library_effects.txt");
    if std::env::var_os("DESTRIER_BLESS").is_some() {
        std::fs::write(&file, &found).unwrap();
    }
    let kept = std::fs::read_to_string(&file).unwrap_or_default();
    assert_eq!(
        found, kept,
        "see `library_effects` in src/packages.rs, then run with DESTRIER_BLESS=1"
    );
}
