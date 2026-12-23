//! `dst bundle app.dst`: an app ready to hand to people, for the system
//! `dst` runs on.
//!
//! - on macOS, `<Name>.app`: the program in `Contents/MacOS`, SDL3,
//!   wgpu-native and the screen readers' library in `Contents/Frameworks`, the icon as `.icns` in
//!   `Contents/Resources`, and an `Info.plist`;
//! - on Linux, a folder `<name>-linux` holding the program with the
//!   libraries beside it, the icon, a `.desktop` entry and `install.sh`,
//!   which puts the app in the person's menu;
//! - on Windows (or from Linux or macOS with `--target windows`), a folder
//!   `<name>-windows` holding `<name>.exe`, its icon and version inside it,
//!   with the DLLs beside it;
//! - with `--target android`, `<name>.apk` (and with `--aab` an App Bundle
//!   for Google Play): see src/android_bundle.rs;
//! - with `--target ios-simulator` or `ios`, on a Mac with Xcode,
//!   `<Name>.app` (and for devices `<Name>.ipa`): see src/ios_bundle.rs.
//!
//! The name, id, version and icon may also be written in the project's
//! `destrier.toml`, under `[bundle]`, and the developer's signing key under
//! `[bundle.android]` (`keystore`, `key_alias`, `version_code`, and
//! `google_services`, the Firebase file that gives the app push
//! notifications) and
//! `[bundle.ios]` (`identity`, `profile`, `build`, `uses_encryption`,
//! `privacy_manifest`); phone apps also take an
//! `orientation` (`any`, `portrait`, `landscape`) in `[bundle]`, and the
//! reasons for the features the person must allow (`location_reason`,
//! `camera_reason`, `microphone_reason`); options given to `dst bundle` win.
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
                     [--version <1.0.0>] [--target windows|android|ios|ios-simulator] \
                     [--orientation any|portrait|landscape] \
                     [--abi arm64|x86_64] [--aab] [--keystore <file> --key-alias <alias>] \
                     [--identity <identity> --profile <file.mobileprovision>] \
                     [--build <42>] <app.dst>";

struct Settings {
    path: String,
    name: Option<String>,
    icon: Option<String>,
    id: Option<String>,
    version: String,
    /// Cross-built for Windows (`--target windows`).
    windows: bool,
    /// For Android phones (`--target android`).
    android: bool,
    /// Only this processor (`--abi`), else both.
    abi: Option<destrier::android::Abi>,
    /// Also an App Bundle for Google Play (`--aab`).
    app_bundle: bool,
    keystore: Option<String>,
    key_alias: Option<String>,
    /// `[bundle.android]`'s `version_code`.
    version_code: Option<u32>,
    /// `[bundle.android]`'s adaptive icon: `icon_background` (a PNG's path
    /// or a `#RRGGBB` color), `icon_foreground` and `icon_monochrome`.
    icon_background: Option<String>,
    icon_foreground: Option<String>,
    icon_monochrome: Option<String>,
    /// `[bundle.android]`'s `google_services`: Firebase's
    /// `google-services.json`, for push notifications.
    google_services: Option<String>,
    /// For iOS (`--target ios` or `ios-simulator`).
    ios: Option<destrier::ios::Platform>,
    /// The developer's Apple signing identity and provisioning profile.
    identity: Option<String>,
    profile: Option<String>,
    /// The iOS build number (`--build`, `build` in `[bundle.ios]`).
    build: Option<String>,
    /// `uses_encryption` in `[bundle.ios]`.
    uses_encryption: Option<bool>,
    /// The icon's versions for a dark and a tinted home screen (iOS 18):
    /// `icon_dark` and `icon_tinted` in `[bundle.ios]`.
    icon_dark: Option<String>,
    icon_tinted: Option<String>,
    /// `privacy_manifest` in `[bundle.ios]`: the app's own.
    privacy_manifest: Option<String>,
    /// The orientations a phone app takes (`--orientation`, `orientation`
    /// in `[bundle]`).
    orientation: Option<destrier::phone::Orientation>,
    /// `location_reason`, `camera_reason` and `microphone_reason` in `[bundle]`.
    reasons: destrier::phone::Reasons,
    /// `[update]`: where the app finds its updates, and the key they are
    /// signed for (`updates` in the library).
    update: Option<Update>,
}

struct Update {
    url: String,
    key: String,
}

pub fn run(arguments: &[String]) -> ExitCode {
    let mut settings = Settings {
        path: String::new(),
        name: None,
        icon: None,
        id: None,
        version: String::new(),
        // A layout named for tests is that system's, whatever this one is.
        windows: match std::env::var("DESTRIER_BUNDLE_LAYOUT").as_deref() {
            Ok("macos" | "linux") => false,
            _ => cfg!(windows),
        },
        android: false,
        abi: None,
        app_bundle: false,
        keystore: None,
        key_alias: None,
        version_code: None,
        icon_background: None,
        icon_foreground: None,
        icon_monochrome: None,
        google_services: None,
        ios: None,
        identity: None,
        profile: None,
        build: None,
        uses_encryption: None,
        icon_dark: None,
        icon_tinted: None,
        privacy_manifest: None,
        orientation: None,
        reasons: destrier::phone::Reasons::default(),
        update: None,
    };
    let mut index = 0;
    while index < arguments.len() {
        let value = arguments.get(index + 1).cloned();
        let option = arguments[index].as_str();
        match option {
            "--target" if value.as_deref() == Some("windows") => {
                settings.windows = true;
                index += 1;
            }
            "--target" if value.as_deref() == Some("android") => {
                settings.android = true;
                settings.windows = false;
                index += 1;
            }
            "--target"
                if value
                    .as_deref()
                    .and_then(destrier::ios::Platform::from_target)
                    .is_some() =>
            {
                settings.ios = value
                    .as_deref()
                    .and_then(destrier::ios::Platform::from_target);
                settings.windows = false;
                index += 1;
            }
            "--identity" | "--profile" => {
                let Some(value) = value else {
                    eprintln!("error: `{option}` needs a value\n{USAGE}");
                    return ExitCode::from(2);
                };
                if option == "--identity" {
                    settings.identity = Some(value);
                } else {
                    settings.profile = Some(value);
                }
                index += 1;
            }
            "--abi" => {
                let abi = match value.as_deref() {
                    Some("arm64") | Some("arm64-v8a") => destrier::android::Abi::Arm64,
                    Some("x86_64") => destrier::android::Abi::X86_64,
                    _ => {
                        eprintln!("error: `--abi` is `arm64` or `x86_64`\n{USAGE}");
                        return ExitCode::from(2);
                    }
                };
                settings.abi = Some(abi);
                index += 1;
            }
            "--aab" => settings.app_bundle = true,
            "--build" => {
                let Some(build) =
                    value.filter(|build| destrier::ios_bundle::is_build_number(build))
                else {
                    eprintln!(
                        "error: `--build` is one to three whole numbers (`42`, `1.4.2`)\n{USAGE}"
                    );
                    return ExitCode::from(2);
                };
                settings.build = Some(build);
                index += 1;
            }
            "--orientation" => {
                let Some(orientation) = value
                    .as_deref()
                    .and_then(destrier::phone::Orientation::named)
                else {
                    eprintln!(
                        "error: `--orientation` is `any`, `portrait` or `landscape`\n{USAGE}"
                    );
                    return ExitCode::from(2);
                };
                settings.orientation = Some(orientation);
                index += 1;
            }
            "--keystore" | "--key-alias" => {
                let Some(value) = value else {
                    eprintln!("error: `{option}` needs a value\n{USAGE}");
                    return ExitCode::from(2);
                };
                if option == "--keystore" {
                    settings.keystore = Some(value);
                } else {
                    settings.key_alias = Some(value);
                }
                index += 1;
            }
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
    if settings.orientation.is_some() && !settings.android && settings.ios.is_none() {
        eprintln!("error: `--orientation` is for `--target android` and `ios`\n{USAGE}");
        return ExitCode::from(2);
    }
    if settings.build.is_some() && settings.ios.is_none() {
        eprintln!("error: `--build` is for `--target ios`\n{USAGE}");
        return ExitCode::from(2);
    }
    if (settings.abi.is_some() || settings.app_bundle) && !settings.android {
        eprintln!("error: `--abi` and `--aab` are for `--target android`\n{USAGE}");
        return ExitCode::from(2);
    }
    if let Err(problem) = read_project(&mut settings) {
        eprintln!("error: {problem}");
        return ExitCode::FAILURE;
    }
    if settings.version.is_empty() {
        settings.version = "1.0.0".to_string();
    }
    if (settings.identity.is_some() || settings.profile.is_some()) && settings.ios.is_none() {
        eprintln!("error: `--identity` and `--profile` are for `--target ios`\n{USAGE}");
        return ExitCode::from(2);
    }
    if settings.ios.is_some() {
        return match ios_bundle(&settings) {
            Ok(made) => {
                for file in made {
                    println!("bundled {}", destrier::source::shown_path(&file));
                }
                ExitCode::SUCCESS
            }
            Err(problem) => {
                eprintln!("error: {problem}");
                ExitCode::FAILURE
            }
        };
    }
    if settings.android {
        return match android_bundle(&settings) {
            Ok(made) => {
                for file in made {
                    println!("bundled {}", destrier::source::shown_path(&file));
                }
                ExitCode::SUCCESS
            }
            Err(problem) => {
                eprintln!("error: {problem}");
                ExitCode::FAILURE
            }
        };
    }
    match bundle(&settings) {
        Ok(made) => {
            println!("bundled {}", destrier::source::shown_path(&made));
            ExitCode::SUCCESS
        }
        Err(problem) => {
            eprintln!("error: {problem}");
            ExitCode::FAILURE
        }
    }
}

/// Fills what the options left out from the `[bundle]` section of the
/// project's `destrier.toml` (the one beside the app, or above it).
fn read_project(settings: &mut Settings) -> Result<(), String> {
    let source = Path::new(&settings.path);
    let start = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Some(project) = destrier::packages::find_manifest(start) else {
        return Ok(());
    };
    let manifest = project.join(destrier::packages::MANIFEST);
    let shown = destrier::source::shown_path(&manifest);
    let text = std::fs::read_to_string(&manifest).map_err(|error| error.to_string())?;
    let document = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| format!("{shown}: {error}"))?;
    settings.update = update_of(&document).map_err(|problem| format!("{shown}: {problem}"))?;
    let Some(bundle) = document.get("bundle").and_then(|item| item.as_table_like()) else {
        return Ok(());
    };
    let folder = project;
    let text_of = |table: &dyn toml_edit::TableLike, key: &str| -> Result<Option<String>, String> {
        match table.get(key) {
            None => Ok(None),
            Some(item) => item
                .as_str()
                .map(|text| Some(text.to_string()))
                .ok_or_else(|| format!("{shown}: `{key}` in `[bundle]` must be text")),
        }
    };
    // A path in the file is from the file's folder; `~/` is the home folder.
    let path_of = |text: String| -> String {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        if let (Some(rest), Some(home)) = (text.strip_prefix("~/"), home) {
            return PathBuf::from(home)
                .join(rest)
                .to_string_lossy()
                .into_owned();
        }
        if Path::new(&text).is_absolute() {
            text
        } else {
            folder.join(text).to_string_lossy().into_owned()
        }
    };
    if settings.name.is_none() {
        settings.name = text_of(bundle, "name")?;
    }
    if settings.id.is_none() {
        settings.id = text_of(bundle, "id")?;
    }
    if settings.version.is_empty() {
        settings.version = text_of(bundle, "version")?.unwrap_or_default();
    }
    if settings.icon.is_none() {
        settings.icon = text_of(bundle, "icon")?.map(path_of);
    }
    if settings.orientation.is_none()
        && let Some(name) = text_of(bundle, "orientation")?
    {
        settings.orientation =
            Some(destrier::phone::Orientation::named(&name).ok_or_else(|| {
                format!(
                    "{shown}: `orientation` in `[bundle]` is \"any\", \"portrait\" or \"landscape\""
                )
            })?);
    }
    settings.reasons.location = text_of(bundle, "location_reason")?;
    settings.reasons.camera = text_of(bundle, "camera_reason")?;
    settings.reasons.microphone = text_of(bundle, "microphone_reason")?;
    if let Some(android) = bundle.get("android").and_then(|item| item.as_table_like()) {
        if settings.keystore.is_none() {
            settings.keystore = text_of(android, "keystore")?.map(path_of);
        }
        if settings.key_alias.is_none() {
            settings.key_alias = text_of(android, "key_alias")?;
        }
        settings.icon_background = text_of(android, "icon_background")?.map(|text| {
            if text.starts_with('#') {
                text
            } else {
                path_of(text)
            }
        });
        settings.icon_foreground = text_of(android, "icon_foreground")?.map(path_of);
        settings.icon_monochrome = text_of(android, "icon_monochrome")?.map(path_of);
        settings.google_services = text_of(android, "google_services")?.map(path_of);
        if let Some(code) = android.get("version_code") {
            let code = code
                .as_integer()
                .filter(|code| *code > 0 && *code <= 2_100_000_000)
                .ok_or_else(|| {
                    format!("{shown}: `version_code` in `[bundle.android]` must be a whole number above 0")
                })?;
            settings.version_code = Some(code as u32);
        }
    }
    if let Some(ios) = bundle.get("ios").and_then(|item| item.as_table_like()) {
        if settings.identity.is_none() {
            settings.identity = text_of(ios, "identity")?;
        }
        if settings.profile.is_none() {
            settings.profile = text_of(ios, "profile")?.map(path_of);
        }
        if settings.build.is_none()
            && let Some(build) = ios.get("build")
        {
            let build = match (build.as_integer(), build.as_str()) {
                (Some(number), _) if number > 0 => number.to_string(),
                (_, Some(text)) => text.to_string(),
                _ => String::new(),
            };
            if !destrier::ios_bundle::is_build_number(&build) {
                return Err(format!(
                    "{shown}: `build` in `[bundle.ios]` is a whole number above 0, or up to three \
                     separated by dots (\"1.4.2\")"
                ));
            }
            settings.build = Some(build);
        }
        settings.icon_dark = text_of(ios, "icon_dark")?.map(path_of);
        settings.icon_tinted = text_of(ios, "icon_tinted")?.map(path_of);
        settings.privacy_manifest = text_of(ios, "privacy_manifest")?.map(path_of);
        if let Some(uses) = ios.get("uses_encryption") {
            settings.uses_encryption = Some(uses.as_bool().ok_or_else(|| {
                format!("{shown}: `uses_encryption` in `[bundle.ios]` is true or false")
            })?);
        }
    }
    Ok(())
}

/// The `[update]` section: both its keys, or no section.
fn update_of(document: &toml_edit::DocumentMut) -> Result<Option<Update>, String> {
    let Some(item) = document.get("update") else {
        return Ok(None);
    };
    let table = item
        .as_table_like()
        .ok_or("`[update]` holds `url` and `key`")?;
    if let Some((other, _)) = table
        .iter()
        .find(|(name, _)| !["url", "key"].contains(name))
    {
        return Err(format!(
            "`[update]` has no `{other}`: it holds `url` and `key`"
        ));
    }
    let text = |name: &str| table.get(name).and_then(|item| item.as_str());
    let url = text("url")
        .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        .ok_or("`url` in `[update]` is the address of the folder that holds the updates")?;
    // A point of P-256, 65 bytes, in base64url.
    let key = text("key")
        .filter(|key| {
            key.len() == 87
                && key.starts_with('B')
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .ok_or("`key` in `[update]` is the public key `update_keys()` of `updates` gives")?;
    Ok(Some(Update {
        url: url.to_string(),
        key: key.to_string(),
    }))
}

/// What the app reads of itself to update (library/updates.dst).
fn update_file(update: &Update, stem: &str, version: &str, system: &str) -> String {
    // Cross-built for Windows, it is for the usual processor.
    let processor = if system == "windows" && !cfg!(windows) {
        "x86_64"
    } else {
        std::env::consts::ARCH
    };
    let processor = if processor == "aarch64" {
        "arm64"
    } else {
        processor
    };
    let fields = serde_json::json!({
        "name": stem,
        "version": version,
        "platform": format!("{system}-{processor}"),
        "url": update.url,
        "key": update.key,
    });
    format!("{fields}\n")
}

/// `dst bundle --target ios` or `ios-simulator`.
fn ios_bundle(settings: &Settings) -> Result<Vec<PathBuf>, String> {
    let platform = settings.ios.unwrap_or(destrier::ios::Platform::Simulator);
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
    // The dark and tinted icons go beside the one they stand for.
    let other_icon = |key: &str, path: &Option<String>| -> Result<Option<Icon>, String> {
        let Some(path) = path else {
            return Ok(None);
        };
        if icon.is_none() {
            return Err(format!(
                "`{key}` in `[bundle.ios]` goes with an `icon` in `[bundle]` (or --icon)"
            ));
        }
        let read = read_icon(Path::new(path)).map_err(|problem| format!("`{key}`: {problem}"))?;
        if read.size != 1024 {
            return Err(format!(
                "`{key}`: the icon {} must be 1024 pixels square, it is {}",
                destrier::source::shown_path(Path::new(path)),
                read.size
            ));
        }
        Ok(Some(read))
    };
    let icon_dark = other_icon("icon_dark", &settings.icon_dark)?;
    let icon_tinted = other_icon("icon_tinted", &settings.icon_tinted)?;
    let id = settings
        .id
        .clone()
        .unwrap_or_else(|| format!("org.destrier.{}", stem.replace('_', "-").to_lowercase()));
    if !destrier::ios_bundle::is_bundle_id(&id) {
        return Err(format!(
            "`{id}` is not an iOS bundle id: letters, digits, `-` and `.` (like \
             `com.example.tasks`); give one with --id or `id` in `[bundle]`"
        ));
    }
    // Signing only matters for devices: a simulator app is signed ad hoc.
    let signing = match (&settings.identity, &settings.profile) {
        _ if platform == destrier::ios::Platform::Simulator => None,
        (Some(identity), Some(profile)) => Some(destrier::ios_bundle::Signing {
            identity: identity.clone(),
            profile: PathBuf::from(profile),
        }),
        (None, None) => None,
        _ => {
            return Err(
                "signing needs both the identity and the provisioning profile (`identity` and \
                 `profile` in `[bundle.ios]`, or --identity and --profile)"
                    .to_string(),
            );
        }
    };
    if let Some(signing) = &signing
        && !signing.profile.is_file()
    {
        return Err(format!(
            "the provisioning profile {} does not exist",
            destrier::source::shown_path(&signing.profile)
        ));
    }
    if let Some(manifest) = &settings.privacy_manifest
        && !Path::new(manifest).is_file()
    {
        return Err(format!(
            "the privacy manifest {} does not exist",
            destrier::source::shown_path(Path::new(manifest))
        ));
    }
    let folder = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    destrier::ios_bundle::bundle(&destrier::ios_bundle::Request {
        source,
        folder,
        stem: &stem,
        name: &name,
        id: &id,
        version: &settings.version,
        icon: icon.as_ref().map(|icon| icon.bytes.as_slice()),
        icon_dark: icon_dark.as_ref().map(|icon| icon.bytes.as_slice()),
        icon_tinted: icon_tinted.as_ref().map(|icon| icon.bytes.as_slice()),
        platform,
        signing,
        orientation: settings.orientation.unwrap_or_default(),
        reasons: settings.reasons.clone(),
        build: settings.build.as_deref(),
        uses_encryption: settings.uses_encryption,
        privacy_manifest: settings.privacy_manifest.as_deref().map(Path::new),
    })
}

/// `dst bundle --target android`.
fn android_bundle(settings: &Settings) -> Result<Vec<PathBuf>, String> {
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
    let id = settings
        .id
        .clone()
        .unwrap_or_else(|| format!("org.destrier.{}", stem.replace('-', "_").to_lowercase()));
    if !destrier::android_bundle::is_application_id(&id) {
        return Err(format!(
            "`{id}` is not an Android application id: two or more parts separated by `.`, \
             each starting with a letter, then letters, digits and `_` (like \
             `com.example.tasks`); give one with --id or `id` in `[bundle]`"
        ));
    }
    let adaptive = adaptive_icon(settings)?;
    let signing = match (&settings.keystore, &settings.key_alias) {
        (Some(keystore), Some(alias)) => Some(destrier::android_bundle::Signing {
            keystore: PathBuf::from(keystore),
            alias: alias.clone(),
        }),
        (None, None) => None,
        _ => {
            return Err(
                "signing needs both the keystore and the key's alias (`keystore` and \
                 `key_alias` in `[bundle.android]`, or --keystore and --key-alias)"
                    .to_string(),
            );
        }
    };
    if let Some(signing) = &signing
        && !signing.keystore.is_file()
    {
        return Err(format!(
            "the keystore {} does not exist",
            destrier::source::shown_path(&signing.keystore)
        ));
    }
    let firebase = match &settings.google_services {
        Some(path) => {
            let shown = destrier::source::shown_path(Path::new(path));
            let text = std::fs::read_to_string(path)
                .map_err(|error| format!("cannot read `google_services` {shown}: {error}"))?;
            Some(
                destrier::android_bundle::firebase_of(&text, &id)
                    .map_err(|problem| format!("{shown}: {problem}"))?,
            )
        }
        None => None,
    };
    let folder = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    destrier::android_bundle::bundle(&destrier::android_bundle::Request {
        source,
        folder,
        stem: &stem,
        name: &name,
        id: &id,
        version: &settings.version,
        version_code: settings.version_code,
        icon: icon.as_ref().map(|icon| icon.bytes.as_slice()),
        adaptive,
        abis: match settings.abi {
            Some(abi) => vec![abi],
            None => destrier::android::Abi::ALL.to_vec(),
        },
        app_bundle: settings.app_bundle,
        signing,
        orientation: settings.orientation.unwrap_or_default(),
        reasons: settings.reasons.clone(),
        firebase,
    })
}

/// The adaptive icon's layers `[bundle.android]` names: none when it names
/// none (one is then made from `icon`).
fn adaptive_icon(
    settings: &Settings,
) -> Result<Option<destrier::android_bundle::AdaptiveIcon>, String> {
    let png = |path: &str, key: &str| -> Result<Vec<u8>, String> {
        let bytes = std::fs::read(path).map_err(|error| {
            format!(
                "cannot read `{key}` {}: {error}",
                destrier::source::shown_path(Path::new(path))
            )
        })?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(format!(
                "`{key}` {} must be a PNG (108 dp: 432 pixels square is best)",
                destrier::source::shown_path(Path::new(path))
            ));
        }
        Ok(bytes)
    };
    let (background, foreground) = match (&settings.icon_background, &settings.icon_foreground) {
        (None, None) => {
            if settings.icon_monochrome.is_some() {
                return Err(
                    "`icon_monochrome` goes with `icon_background` and `icon_foreground` \
                            in `[bundle.android]`"
                        .to_string(),
                );
            }
            return Ok(None);
        }
        (Some(background), Some(foreground)) => (background, foreground),
        _ => {
            return Err(
                "an adaptive icon needs both `icon_background` and `icon_foreground` \
                        in `[bundle.android]`"
                    .to_string(),
            );
        }
    };
    let background = if let Some(hex) = background.strip_prefix('#') {
        if !matches!(hex.len(), 6 | 8) || !hex.chars().all(|digit| digit.is_ascii_hexdigit()) {
            return Err(format!(
                "`icon_background` \"{background}\" is a color like \"#1F3F7A\", or a PNG's path"
            ));
        }
        destrier::android_bundle::IconLayer::Color(background.clone())
    } else {
        destrier::android_bundle::IconLayer::Image(png(background, "icon_background")?)
    };
    Ok(Some(destrier::android_bundle::AdaptiveIcon {
        background,
        foreground: png(foreground, "icon_foreground")?,
        monochrome: match &settings.icon_monochrome {
            Some(path) => Some(png(path, "icon_monochrome")?),
            None => None,
        },
    }))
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
    let windows = settings.windows;
    // Built on Windows, it is an `.exe` whatever the layout (MinGW names it so).
    let program = work.join(if windows || cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.clone()
    });
    let dst = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dst"));
    let mut build = Command::new(dst);
    build.arg("build");
    if windows {
        // No console, and the icon and version inside the program.
        if !cfg!(windows) {
            build.args(["--target", "windows"]);
        }
        build.env("DESTRIER_WINDOWS_GUI", "1");
        let resources = windows_resources(&work, &name, &settings.version, icon.as_ref())?;
        build.env("DESTRIER_WINDOWS_RESOURCES", resources);
    }
    let built = build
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
    let macos = !windows && for_macos();
    if contains(b"libSDL3") {
        libraries.push(if windows {
            Library::new("SDL3", &["SDL3.dll"])
        } else if macos {
            Library::new("SDL3", &["libSDL3.0.dylib", "libSDL3.dylib"])
        } else {
            Library::new("SDL3", &["libSDL3.so.0", "libSDL3.so"])
        });
    }
    if contains(b"libwgpu_native") {
        libraries.push(if windows {
            Library::new("wgpu-native", &["wgpu_native.dll"])
        } else if macos {
            Library::new("wgpu-native", &["libwgpu_native.dylib"])
        } else {
            Library::new("wgpu-native", &["libwgpu_native.so"])
        });
    }
    // Screen readers' library (shipped beside `dst`).
    if contains(b"libdestrier_access") {
        libraries.push(if windows {
            Library::new("screen readers", &["destrier_access.dll"])
        } else if macos {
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
    let tools = media_tools(plays && contains(b"ffprobe"), windows);
    let made = if windows {
        windows_bundle(folder, &stem, &program, &libraries)
    } else if macos {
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
            settings.reasons.microphone.as_deref(),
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
        if let Some(update) = &settings.update {
            let (system, folder) = if windows {
                ("windows", made.clone())
            } else if macos {
                ("macos", made.join("Contents").join("Resources"))
            } else {
                ("linux", made.clone())
            };
            write(
                &folder.join("update.json"),
                update_file(update, &stem, &settings.version, system),
            )?;
        }
        for tool in &tools {
            let to = beside.join(tool.file_name().unwrap_or_default());
            std::fs::copy(tool, &to).map_err(|error| {
                format!(
                    "cannot copy {}: {error}",
                    destrier::source::shown_path(tool)
                )
            })?;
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

    /// Where it is: the folders of DESTRIER_GRAPHICS_LIBRARIES (of
    /// DESTRIER_WINDOWS_LIBRARIES for a Windows DLL built elsewhere), then
    /// `dst`'s own folder, then the system's usual ones.
    fn find(&self) -> Option<PathBuf> {
        let dll = self.names[0].ends_with(".dll");
        let listed = if dll && !cfg!(windows) {
            "DESTRIER_WINDOWS_LIBRARIES"
        } else {
            "DESTRIER_GRAPHICS_LIBRARIES"
        };
        let mut folders: Vec<PathBuf> = std::env::var_os(listed)
            .map(|folders| std::env::split_paths(&folders).collect())
            .unwrap_or_default();
        if let Some(own) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
        {
            folders.push(own);
        }
        if dll {
            // On Windows, the folders of PATH.
            if cfg!(windows)
                && let Some(paths) = std::env::var_os("PATH")
            {
                folders.extend(std::env::split_paths(&paths));
            }
        } else if for_macos() {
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
fn media_tools(plays: bool, windows: bool) -> Vec<PathBuf> {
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
    let names = if windows {
        ["ffmpeg.exe", "ffprobe.exe"]
    } else {
        ["ffmpeg", "ffprobe"]
    };
    names
        .iter()
        .map(|name| folder.join(name))
        .filter(|path| {
            let found = path.is_file();
            if !found {
                eprintln!(
                    "warning: {} was not found: the app will need it installed",
                    destrier::source::shown_path(path)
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
                std::fs::copy(&found, into.join(library.names[0])).map_err(|error| {
                    format!(
                        "cannot copy {}: {error}",
                        destrier::source::shown_path(&found)
                    )
                })?;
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
    let bytes = std::fs::read(path).map_err(|error| {
        format!(
            "cannot read {}: {error}",
            destrier::source::shown_path(path)
        )
    })?;
    let problem = || {
        format!(
            "the icon {} must be a square PNG of 16, 32, 64, 128, 256, 512 or 1024 pixels \
             (1024 is best)",
            destrier::source::shown_path(path)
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
        std::fs::remove_dir_all(path).map_err(|error| {
            format!(
                "cannot replace {}: {error}",
                destrier::source::shown_path(path)
            )
        })?;
    }
    std::fs::create_dir_all(path).map_err(|error| {
        format!(
            "cannot write {}: {error}",
            destrier::source::shown_path(path)
        )
    })
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| {
        format!(
            "cannot write {}: {error}",
            destrier::source::shown_path(path)
        )
    })
}

fn executable_copy(program: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(program, to)
        .map_err(|error| format!("cannot write {}: {error}", destrier::source::shown_path(to)))?;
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
    microphone: Option<&str>,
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
    // The sentence macOS shows as the app asks for the microphone; it ends an
    // app that asks without one (the runtime then does not ask).
    let microphone_entry = microphone.map_or(String::new(), |reason| {
        format!(
            "    <key>NSMicrophoneUsageDescription</key>\n    <string>{}</string>\n",
            escaped_xml(reason)
        )
    });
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
         {icon_entry}{microphone_entry}\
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

/// `<stem>-windows`: the program (its icon and version already inside it)
/// with the DLLs it loads beside it, where Windows looks first.
fn windows_bundle(
    folder: &Path,
    stem: &str,
    program: &Path,
    libraries: &[Library],
) -> Result<PathBuf, String> {
    let bundle = folder.join(format!("{stem}-windows"));
    fresh(&bundle)?;
    executable_copy(program, &bundle.join(format!("{stem}.exe")))?;
    copy_libraries(libraries, &bundle)?;
    Ok(bundle)
}

/// An `.ico` file holding the PNG as it is (Windows reads PNG icons, and
/// scales them for the smaller places it shows them).
fn ico(icon: &Icon) -> Vec<u8> {
    // 0 is 256 pixels or more.
    let side = if icon.size >= 256 { 0 } else { icon.size as u8 };
    let mut file = Vec::with_capacity(icon.bytes.len() + 22);
    file.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    file.extend_from_slice(&[side, side, 0, 0]);
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    file.extend_from_slice(&(icon.bytes.len() as u32).to_le_bytes());
    file.extend_from_slice(&22u32.to_le_bytes());
    file.extend_from_slice(&icon.bytes);
    file
}

/// The program's resources (its icon, and its name and version as Windows
/// shows them in the file's properties), compiled by windres into an object
/// linked into it.
fn windows_resources(
    work: &Path,
    name: &str,
    version: &str,
    icon: Option<&Icon>,
) -> Result<PathBuf, String> {
    let quoted = |text: &str| text.replace('"', "\"\"");
    let mut numbers: Vec<u32> = version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    numbers.resize(4, 0);
    let numbers = numbers
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut script = String::new();
    if let Some(icon) = icon {
        write(&work.join("app.ico"), ico(icon))?;
        script.push_str("1 ICON \"app.ico\"\n");
    }
    script.push_str(&format!(
        "1 VERSIONINFO\nFILEVERSION {numbers}\nPRODUCTVERSION {numbers}\nBEGIN\n\
         BLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904B0\"\nBEGIN\n\
         VALUE \"FileDescription\", \"{name}\"\nVALUE \"ProductName\", \"{name}\"\n\
         VALUE \"FileVersion\", \"{version}\"\nVALUE \"ProductVersion\", \"{version}\"\n\
         END\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 0x409, 1200\n\
         END\nEND\n",
        name = quoted(name),
        version = quoted(version),
    ));
    write(&work.join("app.rc"), script)?;
    let object = work.join("app-resources.o");
    let windres = destrier::driver::windows_resource_compiler();
    let made = Command::new(&windres)
        .current_dir(work)
        .args(["-O", "coff", "-i", "app.rc", "-o"])
        .arg(&object)
        .output()
        .map_err(|error| format!("cannot run `{windres}` for the program's icon: {error}"))?;
    if !made.status.success() {
        return Err(format!(
            "`{windres}` failed:\n{}",
            String::from_utf8_lossy(&made.stderr)
        ));
    }
    Ok(object)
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
