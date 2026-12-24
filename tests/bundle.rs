//! `dst bundle`: apps made ready to hand out, as folders laid out for Linux
//! and for macOS (DESTRIER_BUNDLE_LAYOUT picks the layout whatever the
//! system), with stand-ins for the libraries they load.

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-bundle-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("libraries")).expect("a temporary directory");
    // Stand-ins for SDL3 and wgpu-native, where DESTRIER_GRAPHICS_LIBRARIES
    // points: the bundle copies them, nothing loads them.
    for name in [
        "libSDL3.so.0",
        "libwgpu_native.so",
        "libSDL3.0.dylib",
        "libwgpu_native.dylib",
    ] {
        std::fs::write(
            work.join("libraries").join(name),
            format!("not really {name}"),
        )
        .unwrap();
    }
    std::fs::copy(
        root().join("examples/spinning_cube.dst"),
        work.join("spinning_cube.dst"),
    )
    .unwrap();
    work
}

/// The start of a square PNG of `size` pixels: all `dst bundle` reads.
fn icon(size: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend_from_slice(&size.to_be_bytes());
    bytes.extend_from_slice(&size.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

fn bundle(work: &Path, layout: &str, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("bundle")
        .args(arguments)
        .current_dir(work)
        .env("DESTRIER_BUNDLE_LAYOUT", layout)
        .env("DESTRIER_GRAPHICS_LIBRARIES", work.join("libraries"))
        .output()
        .expect("dst runs")
}

fn text(path: PathBuf) -> String {
    std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("{} was written", path.display()))
}

#[test]
fn a_linux_bundle_holds_the_app_its_libraries_and_a_menu_entry() {
    let work = work("linux");
    std::fs::write(work.join("cube.png"), icon(256)).unwrap();
    let made = bundle(&work, "linux", &["--icon", "cube.png", "spinning_cube.dst"]);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let folder = work.join("spinning_cube-linux");
    for file in [
        "spinning_cube",
        "libSDL3.so.0",
        "libwgpu_native.so",
        "spinning_cube.png",
        "install.sh",
    ] {
        assert!(folder.join(file).is_file(), "{file} is in the bundle");
    }
    assert_eq!(text(folder.join("libSDL3.so.0")), "not really libSDL3.so.0");
    let entry = text(folder.join("spinning_cube.desktop"));
    assert!(entry.contains("Name=Spinning Cube\n"), "{entry}");
    assert!(entry.contains("Exec=spinning_cube\n"), "{entry}");
    assert!(entry.contains("Icon=spinning_cube\n"), "{entry}");
    // install.sh copies the folder and writes the entry with its paths.
    let data = work.join("data");
    // A path a shell keeps as it is (Windows' backslashes would not be).
    let shown = data.display().to_string().replace('\\', "/");
    let installed = Command::new("sh")
        .arg(folder.join("install.sh"))
        .env("XDG_DATA_HOME", &shown)
        .output()
        .expect("sh runs");
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let entry = text(data.join("applications/spinning_cube.desktop"));
    let program = data.join("spinning_cube/spinning_cube");
    assert!(program.is_file());
    assert!(
        entry.contains(&format!("Exec={shown}/spinning_cube/spinning_cube\n")),
        "{entry}"
    );
    assert!(
        entry.contains(&format!("Icon={shown}/spinning_cube/spinning_cube.png\n")),
        "{entry}"
    );
    // The program itself runs from the bundle: it is the app, built.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(folder.join("spinning_cube"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "the program can be run");
    }
}

#[test]
fn a_macos_bundle_has_an_info_plist_frameworks_and_an_icns_icon() {
    let work = work("macos");
    std::fs::write(work.join("cube.png"), icon(1024)).unwrap();
    let made = bundle(
        &work,
        "macos",
        &[
            "--name",
            "Cube & Co",
            "--id",
            "org.example.cube",
            "--version",
            "2.1.0",
            "--icon",
            "cube.png",
            "spinning_cube.dst",
        ],
    );
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let contents = work.join("Cube & Co.app/Contents");
    assert!(contents.join("MacOS/spinning_cube").is_file());
    assert!(contents.join("Frameworks/libSDL3.0.dylib").is_file());
    assert!(contents.join("Frameworks/libwgpu_native.dylib").is_file());
    let plist = text(contents.join("Info.plist"));
    for expected in [
        "<key>CFBundleName</key>\n    <string>Cube &amp; Co</string>",
        "<key>CFBundleIdentifier</key>\n    <string>org.example.cube</string>",
        "<key>CFBundleExecutable</key>\n    <string>spinning_cube</string>",
        "<key>CFBundleShortVersionString</key>\n    <string>2.1.0</string>",
        "<key>CFBundleIconFile</key>\n    <string>spinning_cube</string>",
        "<key>CFBundlePackageType</key>\n    <string>APPL</string>",
    ] {
        assert!(plist.contains(expected), "{expected} in\n{plist}");
    }
    let icns = std::fs::read(contents.join("Resources/spinning_cube.icns")).unwrap();
    assert_eq!(&icns[..4], b"icns");
    assert_eq!(
        u32::from_be_bytes(icns[4..8].try_into().unwrap()) as usize,
        icns.len()
    );
    assert_eq!(&icns[8..12], b"ic10", "a 1024 pixel icon");
    assert_eq!(&icns[16..], icon(1024).as_slice());
}

#[test]
fn a_bundle_holds_only_the_libraries_its_program_loads() {
    let work = work("sound");
    // Sound without a window: SDL3 alone. A plain program: nothing.
    std::fs::write(
        work.join("chime.dst"),
        "from sound import play, perform, wait\nperform([play(\"not a sound\".to_bytes())])\nwait()\n",
    )
    .unwrap();
    std::fs::write(work.join("hello.dst"), "print(\"hello\")\n").unwrap();
    for (file, expected) in [("chime.dst", vec!["libSDL3.so.0"]), ("hello.dst", vec![])] {
        let made = bundle(&work, "linux", &[file]);
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        let stem = file.trim_end_matches(".dst");
        let mut libraries: Vec<String> = std::fs::read_dir(work.join(format!("{stem}-linux")))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("lib"))
            .collect();
        libraries.sort();
        assert_eq!(libraries, expected, "{file}");
    }
}

#[test]
fn a_bundle_says_when_its_icon_or_libraries_are_missing() {
    let work = work("problems");
    std::fs::write(work.join("wide.png"), {
        let mut wide = icon(64);
        wide[16..20].copy_from_slice(&128u32.to_be_bytes());
        wide
    })
    .unwrap();
    let made = bundle(&work, "linux", &["--icon", "wide.png", "spinning_cube.dst"]);
    assert!(!made.status.success());
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(errors.contains("must be a square PNG"), "{errors}");
    // Libraries not found: the bundle is made, with a warning each.
    let made = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["bundle", "spinning_cube.dst"])
        .current_dir(&work)
        .env("DESTRIER_BUNDLE_LAYOUT", "macos")
        .env("DESTRIER_GRAPHICS_LIBRARIES", work.join("nowhere"))
        .output()
        .expect("dst runs");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let errors = String::from_utf8_lossy(&made.stderr);
    // On a Mac with Homebrew's wgpu-native, `dst` finds that one.
    let installed = ["/opt/homebrew/lib", "/usr/local/lib"]
        .iter()
        .any(|folder| Path::new(folder).join("libwgpu_native.dylib").is_file());
    assert_eq!(
        errors.contains("warning: wgpu-native (libwgpu_native.dylib) was not found"),
        !installed,
        "{errors}"
    );
    // The screen readers' library comes with `dst` alone.
    assert!(
        errors.contains("(libdestrier_access.dylib) was not found"),
        "{errors}"
    );
    assert!(
        work.join("Spinning Cube.app/Contents/MacOS/spinning_cube")
            .is_file()
    );
}

#[test]
fn a_bundle_ships_ffmpeg_for_an_app_that_plays_video() {
    let work = work("media");
    std::fs::write(
        work.join("clip.dst"),
        r##"from ui import App, Ui, Step, column, video

enum Msg {
    Nothing
}

fun view(state: Int) -> Ui<Msg> {
    column {
        video("https://example.com/clip.mp4", "A clip")
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, view, update).start()
"##,
    )
    .unwrap();
    // Without DESTRIER_FFMPEG: a note, and none shipped.
    let made = bundle(&work, "linux", &["clip.dst"]);
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(made.status.success(), "{errors}");
    assert!(errors.contains("DESTRIER_FFMPEG"), "{errors}");
    assert!(!work.join("clip-linux/ffmpeg").exists());
    // With it: both, beside the program.
    let tools = work.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    for name in ["ffmpeg", "ffprobe"] {
        std::fs::write(tools.join(name), format!("not really {name}")).unwrap();
    }
    let made = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["bundle", "clip.dst"])
        .current_dir(&work)
        .env("DESTRIER_BUNDLE_LAYOUT", "macos")
        .env("DESTRIER_GRAPHICS_LIBRARIES", work.join("libraries"))
        .env("DESTRIER_FFMPEG", &tools)
        .output()
        .expect("dst runs");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let beside = work.join("Clip.app/Contents/MacOS");
    assert_eq!(text(beside.join("ffmpeg")), "not really ffmpeg");
    assert_eq!(text(beside.join("ffprobe")), "not really ffprobe");
}

#[test]
fn ios_build_numbers_and_the_encryption_answer_are_checked() {
    let work = work("ios-settings");
    let made = bundle(&work, "linux", &["--build", "7", "spinning_cube.dst"]);
    assert!(!made.status.success());
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(
        errors.contains("`--build` is for `--target ios`"),
        "{errors}"
    );
    let made = bundle(
        &work,
        "linux",
        &["--target", "ios", "--build", "1.x", "spinning_cube.dst"],
    );
    assert!(!made.status.success());
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(
        errors.contains("`--build` is one to three whole numbers"),
        "{errors}"
    );
    std::fs::write(
        work.join("destrier.toml"),
        "[bundle.ios]\nbuild = \"1.2.3.4\"\n",
    )
    .unwrap();
    let made = bundle(&work, "linux", &["--target", "ios", "spinning_cube.dst"]);
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(errors.contains("`build` in `[bundle.ios]`"), "{errors}");
    std::fs::write(
        work.join("destrier.toml"),
        "[bundle.ios]\nbuild = 42\nuses_encryption = \"no\"\n",
    )
    .unwrap();
    let made = bundle(&work, "linux", &["--target", "ios", "spinning_cube.dst"]);
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(
        errors.contains("`uses_encryption` in `[bundle.ios]` is true or false"),
        "{errors}"
    );
}

#[test]
fn an_ios_app_s_own_privacy_manifest_must_exist() {
    let work = work("ios-privacy");
    std::fs::write(
        work.join("destrier.toml"),
        "[bundle.ios]\nprivacy_manifest = \"PrivacyInfo.xcprivacy\"\n",
    )
    .unwrap();
    let made = bundle(
        &work,
        "linux",
        &["--target", "ios-simulator", "spinning_cube.dst"],
    );
    assert!(!made.status.success());
    let errors = String::from_utf8_lossy(&made.stderr);
    assert!(errors.contains("the privacy manifest"), "{errors}");
    assert!(
        errors.contains("PrivacyInfo.xcprivacy does not exist"),
        "{errors}"
    );
}

#[test]
fn dark_and_tinted_ios_icons_are_checked() {
    let work = work("ios-icons");
    std::fs::write(work.join("icon.png"), icon(1024)).unwrap();
    std::fs::write(work.join("small.png"), icon(512)).unwrap();
    std::fs::write(work.join("text.png"), "not a picture").unwrap();
    let problem = |settings: &str| {
        std::fs::write(work.join("destrier.toml"), settings).unwrap();
        let made = Command::new(env!("CARGO_BIN_EXE_dst"))
            .args(["bundle", "--target", "ios-simulator", "spinning_cube.dst"])
            .current_dir(&work)
            .output()
            .expect("the dst binary runs");
        assert!(!made.status.success());
        String::from_utf8_lossy(&made.stderr).into_owned()
    };
    let icon = "[bundle]\nicon = \"icon.png\"\n[bundle.ios]\n";
    let missing = problem(&format!("{icon}icon_dark = \"none.png\"\n"));
    assert!(missing.contains("`icon_dark`: cannot read"), "{missing}");
    let small = problem(&format!("{icon}icon_tinted = \"small.png\"\n"));
    assert!(
        small.contains("must be 1024 pixels square, it is 512"),
        "{small}"
    );
    let text = problem(&format!("{icon}icon_dark = \"text.png\"\n"));
    assert!(text.contains("must be a square PNG"), "{text}");
    let alone = problem("[bundle.ios]\nicon_dark = \"icon.png\"\n");
    assert!(alone.contains("goes with an `icon`"), "{alone}");
    let _ = std::fs::remove_dir_all(&work);
}
