//! `dst bundle app.dst`: an app ready to hand to people, for the system
//! `dst` runs on.
//!
//! - on macOS, `<Name>.app`: the program in `Contents/MacOS`, SDL3,
//!   wgpu-native and the screen readers' library in `Contents/Frameworks`, the icon as `.icns` in
//!   `Contents/Resources`, and an `Info.plist`;
//! - on Linux, a folder `<name>-linux` holding the program with the
//!   libraries beside it, the icon, a `.desktop` entry and `install.sh`,
//!   which puts the app in the person's menu.
//!
//! The program's images, models, fonts and sounds are in it already
//! (`asset`). The libraries are the ones the program loads (graphics.c and
//! sound.c look beside the program, and in `../Frameworks` on macOS), found
//! where it would find them: the folders of DESTRIER_GRAPHICS_LIBRARIES, then
//! `dst`'s own folder, then the system's. One that is not found is left out, with a warning: the
//! app then needs it installed.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: dst bundle [--name <name>] [--icon <icon.png>] [--id <id>] \
                     [--version <1.0.0>] <app.dst>";

struct Settings {
    path: String,
    name: Option<String>,
    icon: Option<String>,
    id: Option<String>,
    version: String,
}

pub fn run(arguments: &[String]) -> ExitCode {
    let mut settings = Settings {
        path: String::new(),
        name: None,
        icon: None,
        id: None,
        version: "1.0.0".to_string(),
    };
    let mut index = 0;
    while index < arguments.len() {
        let value = arguments.get(index + 1).cloned();
        let option = arguments[index].as_str();
        match option {
            "--name" | "--icon" | "--id" | "--version" => {
                let Some(value) = value else {
                    eprintln!("error: `{option}` needs a value\n{USAGE}");
                    return ExitCode::from(2);
                };
                match option {
                    "--name" => settings.name = Some(value),
                    "--icon" => settings.icon = Some(value),
                    "--id" => settings.id = Some(value),
                    _ => settings.version = value,
                }
                index += 1;
            }
            other if settings.path.is_empty() && !other.starts_with("--") => {
                settings.path = other.to_string();
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
        index += 1;
    }
    if settings.path.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    match bundle(&settings) {
        Ok(made) => {
            println!("bundled {}", made.display());
            ExitCode::SUCCESS
        }
        Err(problem) => {
            eprintln!("error: {problem}");
            ExitCode::FAILURE
        }
    }
}

/// The kind of bundle: the system's own, or the one DESTRIER_BUNDLE_LAYOUT
/// names (`macos`, `linux`), for tests.
fn for_macos() -> bool {
    match std::env::var("DESTRIER_BUNDLE_LAYOUT").as_deref() {
        Ok("macos") => true,
        Ok("linux") => false,
        _ => cfg!(target_os = "macos"),
    }
}

fn bundle(settings: &Settings) -> Result<PathBuf, String> {
    let source = Path::new(&settings.path);
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .ok_or_else(|| format!("`{}` is not a file", settings.path))?;
    let name = settings.name.clone().unwrap_or_else(|| title_of(&stem));
    let icon = match &settings.icon {
        Some(path) => Some(read_icon(Path::new(path))?),
        None => None,
    };
    let folder = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The program, built as `dst build` builds it.
    let work = std::env::temp_dir().join(format!("destrier-bundle-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|error| format!("cannot write {error}"))?;
    let program = work.join(&stem);
    let dst = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dst"));
    let built = Command::new(dst)
        .arg("build")
        .arg(&settings.path)
        .env("DESTRIER_DEV_OUTPUT", &program)
        .status()
        .map_err(|error| format!("cannot run dst: {error}"))?;
    if !built.success() {
        let _ = std::fs::remove_dir_all(&work);
        return Err(format!("`{}` does not build", settings.path));
    }
    let executable = std::fs::read(&program).map_err(|error| error.to_string())?;
    let mut libraries = Vec::new();
    let contains = |text: &[u8]| executable.windows(text.len()).any(|window| window == text);
    let macos = for_macos();
    if contains(b"libSDL3") {
        libraries.push(if macos {
            Library::new("SDL3", &["libSDL3.0.dylib", "libSDL3.dylib"])
        } else {
            Library::new("SDL3", &["libSDL3.so.0", "libSDL3.so"])
        });
    }
    if contains(b"libwgpu_native") {
        libraries.push(if macos {
            Library::new("wgpu-native", &["libwgpu_native.dylib"])
        } else {
            Library::new("wgpu-native", &["libwgpu_native.so"])
        });
    }
    // Screen readers' library (shipped beside `dst`).
    if contains(b"libdestrier_access") {
        libraries.push(if macos {
            Library::new("screen readers", &["libdestrier_access.dylib"])
        } else {
            Library::new("screen readers", &["libdestrier_access.so"])
        });
    }
    // The players' programs (ffmpeg, ffprobe), when the app plays video or
    // sound and DESTRIER_FFMPEG names a folder holding builds of them that
    // run alone (static builds).
    let source_text = std::fs::read_to_string(source).unwrap_or_default();
    let plays = ["video(", "audio(", "play_media("]
        .iter()
        .any(|call| source_text.contains(call));
    let tools = media_tools(plays && contains(b"ffprobe"));
    let made = if macos {
        let id = settings
            .id
            .clone()
            .unwrap_or_else(|| format!("org.destrier.{}", identifier_of(&stem)));
        macos_bundle(
            folder,
            &name,
            &stem,
            &id,
            &settings.version,
            &program,
            &libraries,
            icon,
        )
    } else {
        linux_bundle(folder, &name, &stem, &program, &libraries, icon)
    };
    if let Ok(made) = &made {
        let beside = if macos {
            made.join("Contents").join("MacOS")
        } else {
            made.clone()
        };
        for tool in &tools {
            let to = beside.join(tool.file_name().unwrap_or_default());
            std::fs::copy(tool, &to)
                .map_err(|error| format!("cannot copy {}: {error}", tool.display()))?;
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    made
}

/// `spinning_cube` as a name people read: `Spinning Cube`.
fn title_of(stem: &str) -> String {
    stem.split(['_', '-'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut letters = word.chars();
            letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A part of a bundle identifier: letters, digits and `-`.
fn identifier_of(stem: &str) -> String {
    stem.chars()
        .map(|letter| {
            if letter.is_ascii_alphanumeric() {
                letter.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// A library the program loads, by the names it tries (the first is the
/// one the bundle holds).
struct Library {
    label: &'static str,
    names: &'static [&'static str],
}

impl Library {
    fn new(label: &'static str, names: &'static [&'static str]) -> Self {
        Library { label, names }
    }

    /// Where it is: the folders of DESTRIER_GRAPHICS_LIBRARIES, then
    /// `dst`'s own folder, then the system's usual ones.
    fn find(&self) -> Option<PathBuf> {
        let mut folders: Vec<PathBuf> = std::env::var("DESTRIER_GRAPHICS_LIBRARIES")
            .unwrap_or_default()
            .split(':')
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from)
            .collect();
        if let Some(own) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
        {
            folders.push(own);
        }
        if for_macos() {
            folders.extend(["/opt/homebrew/lib", "/usr/local/lib"].map(PathBuf::from));
        } else {
            folders.extend(
                [
                    "/usr/local/lib",
                    "/usr/lib/x86_64-linux-gnu",
                    "/usr/lib/aarch64-linux-gnu",
                    "/usr/lib64",
                    "/usr/lib",
                ]
                .map(PathBuf::from),
            );
        }
        folders.iter().find_map(|folder| {
            self.names
                .iter()
                .map(|name| folder.join(name))
                .find(|path| path.is_file())
        })
    }
}

/// The ffmpeg and ffprobe programs to ship beside an app that `plays`
/// video or sound: those of the folder DESTRIER_FFMPEG names; none (with a
/// note) without it.
fn media_tools(plays: bool) -> Vec<PathBuf> {
    if !plays {
        return Vec::new();
    }
    let Some(folder) = std::env::var_os("DESTRIER_FFMPEG").filter(|folder| !folder.is_empty())
    else {
        eprintln!(
            "note: the app plays video or sound with ffmpeg: it needs ffmpeg and ffprobe \
             installed, or set DESTRIER_FFMPEG to a folder of builds of them that run alone \
             (static builds) to ship them inside the app"
        );
        return Vec::new();
    };
    let folder = PathBuf::from(folder);
    ["ffmpeg", "ffprobe"]
        .iter()
        .map(|name| folder.join(name))
        .filter(|path| {
            let found = path.is_file();
            if !found {
                eprintln!(
                    "warning: {} was not found: the app will need it installed",
                    path.display()
                );
            }
            found
        })
        .collect()
}

/// Copies the libraries into `into`, under the names the program tries
/// first; warns about those not found.
fn copy_libraries(libraries: &[Library], into: &Path) -> Result<(), String> {
    for library in libraries {
        match library.find() {
            Some(found) => {
                std::fs::copy(&found, into.join(library.names[0]))
                    .map_err(|error| format!("cannot copy {}: {error}", found.display()))?;
            }
            None => eprintln!(
                "warning: {} ({}) was not found: the app will need it installed (set \
                 DESTRIER_GRAPHICS_LIBRARIES to the folder that holds it to bundle it)",
                library.label, library.names[0]
            ),
        }
    }
    Ok(())
}

/// An icon: a square PNG's bytes and its size.
struct Icon {
    bytes: Vec<u8>,
    size: u32,
}

const ICON_SIZES: [u32; 7] = [16, 32, 64, 128, 256, 512, 1024];

fn read_icon(path: &Path) -> Result<Icon, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let problem = || {
        format!(
            "the icon {} must be a square PNG of 16, 32, 64, 128, 256, 512 or 1024 pixels \
             (1024 is best)",
            path.display()
        )
    };
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return Err(problem());
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if width != height || !ICON_SIZES.contains(&width) {
        return Err(problem());
    }
    Ok(Icon { bytes, size: width })
}

/// An `.icns` file holding the PNG as it is: macOS scales it for the
/// smaller places it shows icons.
fn icns(icon: &Icon) -> Vec<u8> {
    let kind: &[u8; 4] = match icon.size {
        16 => b"icp4",
        32 => b"icp5",
        64 => b"icp6",
        128 => b"ic07",
        256 => b"ic08",
        512 => b"ic09",
        _ => b"ic10",
    };
    let entry = (icon.bytes.len() + 8) as u32;
    let mut file = Vec::with_capacity(icon.bytes.len() + 16);
    file.extend_from_slice(b"icns");
    file.extend_from_slice(&(entry + 8).to_be_bytes());
    file.extend_from_slice(kind);
    file.extend_from_slice(&entry.to_be_bytes());
    file.extend_from_slice(&icon.bytes);
    file
}

fn escaped_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Removes what a bundle of the same name left, and makes `path` afresh.
fn fresh(path: &Path) -> Result<(), String> {
    if path.exists() {
        std::fs::remove_dir_all(path)
            .map_err(|error| format!("cannot replace {}: {error}", path.display()))?;
    }
    std::fs::create_dir_all(path)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn executable_copy(program: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(program, to)
        .map_err(|error| format!("cannot write {}: {error}", to.display()))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn macos_bundle(
    folder: &Path,
    name: &str,
    stem: &str,
    id: &str,
    version: &str,
    program: &Path,
    libraries: &[Library],
    icon: Option<Icon>,
) -> Result<PathBuf, String> {
    let app = folder.join(format!("{name}.app"));
    fresh(&app)?;
    let contents = app.join("Contents");
    for part in ["MacOS", "Frameworks", "Resources"] {
        fresh(&contents.join(part))?;
    }
    executable_copy(program, &contents.join("MacOS").join(stem))?;
    copy_libraries(libraries, &contents.join("Frameworks"))?;
    let icon_entry = match &icon {
        Some(icon) => {
            write(
                &contents.join("Resources").join(format!("{stem}.icns")),
                icns(icon),
            )?;
            format!(
                "    <key>CFBundleIconFile</key>\n    <string>{}</string>\n",
                escaped_xml(stem)
            )
        }
        None => String::new(),
    };
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \x20   <key>CFBundleName</key>\n    <string>{name}</string>\n\
         \x20   <key>CFBundleDisplayName</key>\n    <string>{name}</string>\n\
         \x20   <key>CFBundleIdentifier</key>\n    <string>{id}</string>\n\
         \x20   <key>CFBundleExecutable</key>\n    <string>{stem}</string>\n\
         \x20   <key>CFBundlePackageType</key>\n    <string>APPL</string>\n\
         \x20   <key>CFBundleVersion</key>\n    <string>{version}</string>\n\
         \x20   <key>CFBundleShortVersionString</key>\n    <string>{version}</string>\n\
         {icon_entry}\
         \x20   <key>NSHighResolutionCapable</key>\n    <true/>\n\
         \x20   <key>LSMinimumSystemVersion</key>\n    <string>11.0</string>\n\
         </dict>\n</plist>\n",
        name = escaped_xml(name),
        id = escaped_xml(id),
        stem = escaped_xml(stem),
        version = escaped_xml(version),
    );
    write(&contents.join("Info.plist"), plist)?;
    write(&contents.join("PkgInfo"), "APPL????")?;
    Ok(app)
}

fn linux_bundle(
    folder: &Path,
    name: &str,
    stem: &str,
    program: &Path,
    libraries: &[Library],
    icon: Option<Icon>,
) -> Result<PathBuf, String> {
    let bundle = folder.join(format!("{stem}-linux"));
    fresh(&bundle)?;
    executable_copy(program, &bundle.join(stem))?;
    copy_libraries(libraries, &bundle)?;
    let icon_line = match &icon {
        Some(icon) => {
            write(&bundle.join(format!("{stem}.png")), &icon.bytes)?;
            format!("Icon={stem}\n")
        }
        None => String::new(),
    };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec={stem}\n{icon_line}\
         Categories=Game;Graphics;\nTerminal=false\n"
    );
    write(&bundle.join(format!("{stem}.desktop")), &entry)?;
    // Puts the folder in ~/.local/share/<stem> and the app in the menu, with
    // the paths filled in (a .desktop file cannot name paths relative to it).
    let install = format!(
        "#!/bin/sh\n\
         # Installs {name} for this user: the app in ~/.local/share/{stem},\n\
         # and an entry in the menu. Run it again to update it.\n\
         set -e\n\
         here=$(cd \"$(dirname \"$0\")\" && pwd)\n\
         data=\"${{XDG_DATA_HOME:-$HOME/.local/share}}\"\n\
         mkdir -p \"$data/{stem}\" \"$data/applications\"\n\
         cp -R \"$here\"/. \"$data/{stem}\"/\n\
         sed -e \"s|^Exec=.*|Exec=$data/{stem}/{stem}|\" \
         -e \"s|^Icon=.*|Icon=$data/{stem}/{stem}.png|\" \
         \"$here/{stem}.desktop\" > \"$data/applications/{stem}.desktop\"\n\
         echo \"installed {name}: $data/{stem}\"\n"
    );
    write(&bundle.join("install.sh"), install)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            bundle.join("install.sh"),
            std::fs::Permissions::from_mode(0o755),
        );
    }
    Ok(bundle)
}
