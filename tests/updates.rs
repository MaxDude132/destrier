//! `updates`: an app bundled with `[update]` finds the newer version on its
//! site, refuses one that was changed on the way, takes the right one's
//! place and starts again.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn dst(work: &Path, arguments: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(arguments)
        .current_dir(work)
        .output()
        .expect("dst runs");
    assert!(
        output.status.success(),
        "dst {arguments:?}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// Serves the files of `folder` until the test ends.
fn serve(folder: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut asked = Vec::new();
            let mut part = [0; 1024];
            while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                match stream.read(&mut part) {
                    Ok(count) if count > 0 => asked.extend_from_slice(&part[..count]),
                    _ => break,
                }
            }
            let asked = String::from_utf8_lossy(&asked).into_owned();
            let name = asked.split(' ').nth(1).unwrap_or("/").trim_matches('/');
            let (status, body) = match std::fs::read(folder.join(name)) {
                Ok(body) => ("200 OK", body),
                Err(_) => ("404 Not Found", Vec::new()),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    address
}

const KEYS: &str = r#"from updates import update_keys

keys = update_keys()
print(keys.public)
print(keys.private_key)
"#;

const PACK: &str = r#"from updates import pack
from system import arguments

pack(arguments().get(0) ?? "", arguments().get(1) ?? "", notes = "Second, and better")!
"#;

const APP: &str = r#"from updates import check, install, restart, current_version
from files import append_file
from system import environment

fun said(text: String) -> Unit ! FileError {
    append_file(environment("APP_LOG") ?? "log.txt", "{text}\n")!
}

said("EDITION {current_version() ?? "?"}")!
match check() {
    Failure(error) => said("check: {error}")!
    none => said("up to date")!
    update => {
        said("found {update.version}: {update.notes}")!
        match install(update) {
            Failure(error) => said("install: {error}")!
            _ => {
                said("installed")!
                restart()!
            }
        }
    }
}
"#;

/// The folder `dst bundle` made in `work`, and the program in it.
fn bundled(work: &Path) -> (PathBuf, PathBuf) {
    let made = std::fs::read_dir(work)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.is_dir() && {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with("app-") || name.ends_with(".app")
            }
        })
        .expect("a bundle");
    let program = [
        "app",
        "app.exe",
        "Contents/MacOS/app",
        "Contents/MacOS/app.exe",
    ]
    .iter()
    .map(|name| made.join(name))
    .find(|path| path.is_file())
    .expect("its program");
    (made, program)
}

/// The log, once its last line is `last`.
fn log_ending(path: &Path, last: &str) -> String {
    let start = Instant::now();
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.lines().last().is_some_and(|line| line.contains(last)) {
            return text;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "waited for `{last}`:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_app_takes_the_place_of_its_older_version() {
    let work = std::env::temp_dir().join(format!("destrier-updates-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let site = work.join("updates");
    std::fs::create_dir_all(&site).unwrap();
    let address = serve(site.clone());
    std::fs::write(work.join("keys.dst"), KEYS).unwrap();
    std::fs::write(work.join("pack.dst"), PACK).unwrap();
    let keys = String::from_utf8(dst(&work, &["run", "keys.dst"]).stdout).unwrap();
    let keys: Vec<&str> = keys.lines().collect();
    std::fs::write(
        work.join("destrier.toml"),
        format!(
            "[bundle]\nversion = \"1.9.0\"\n\n[update]\nurl = \"{address}\"\nkey = \"{}\"\n",
            keys[0]
        ),
    )
    .unwrap();

    // The first version, installed in a folder of its own.
    std::fs::write(work.join("app.dst"), APP.replace("EDITION", "first")).unwrap();
    dst(&work, &["bundle", "app.dst"]);
    let (made, program) = bundled(&work);
    let installed = work.join("installed").join(made.file_name().unwrap());
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    let program = installed.join(program.strip_prefix(&made).unwrap());
    std::fs::rename(&made, &installed).unwrap();
    // The second one, on the site.
    std::fs::write(work.join("app.dst"), APP.replace("EDITION", "second")).unwrap();
    dst(&work, &["bundle", "--version", "1.10.0", "app.dst"]);
    let (made, _) = bundled(&work);
    dst(&work, &["run", "pack.dst", made.to_str().unwrap(), keys[1]]);

    let log = work.join("log.txt");
    let run = || {
        let _ = std::fs::remove_file(&log);
        let ran = Command::new(&program)
            .env("APP_LOG", &log)
            .output()
            .expect("the app runs");
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        std::fs::read_to_string(&log).unwrap_or_default()
    };
    let file_with = |end: &str| {
        std::fs::read_dir(&site)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().ends_with(end))
            .expect("packed")
    };
    let (manifest, archive) = (file_with(".json"), file_with(".zip"));
    let (signed, packed) = (
        std::fs::read_to_string(&manifest).unwrap(),
        std::fs::read(&archive).unwrap(),
    );

    // Another version than the one that was signed.
    std::fs::write(&manifest, signed.replace("1.10.0", "1.11.0")).unwrap();
    let told = run();
    assert!(told.contains("is not signed with this app's key"), "{told}");
    std::fs::write(&manifest, &signed).unwrap();
    // Another archive.
    let mut changed = packed.clone();
    let middle = changed.len() / 2;
    changed[middle] ^= 1;
    std::fs::write(&archive, changed).unwrap();
    let told = run();
    assert!(told.contains("is not the file that was signed"), "{told}");
    std::fs::write(&archive, &packed).unwrap();

    // The right ones: installed, and started again as the new version.
    run();
    let told = log_ending(&log, "up to date");
    assert_eq!(
        told,
        "first 1.9.0\nfound 1.10.0: Second, and better\ninstalled\nsecond 1.10.0\nup to date\n"
    );
    // Nothing of the old version is left. On Windows the old program is
    // deleted at the first `check` after it has ended.
    assert_eq!(run(), "second 1.10.0\nup to date\n");
    let mut left = vec![installed.clone()];
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            assert!(
                !path.to_string_lossy().ends_with("update"),
                "{} is left",
                path.display()
            );
            if path.is_dir() {
                left.push(path);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn the_update_section_is_checked() {
    let work = std::env::temp_dir().join(format!("destrier-updates-toml-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("app.dst"), "print(1)\n").unwrap();
    for (section, problem) in [
        ("url = \"https://example.com\"", "`key` in `[update]`"),
        ("key = \"x\"", "`url` in `[update]`"),
        ("adress = \"x\"", "has no `adress`"),
    ] {
        std::fs::write(work.join("destrier.toml"), format!("[update]\n{section}\n")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_dst"))
            .args(["bundle", "app.dst"])
            .current_dir(&work)
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success() && told.contains(problem), "{told}");
    }
    let _ = std::fs::remove_dir_all(&work);
}
