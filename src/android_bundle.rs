//! `dst bundle --target android app.dst`: an Android app.
//!
//! The program is built once per processor (`arm64-v8a` for phones,
//! `x86_64` for the emulator) as the library `libmain.so`, which SDL's
//! Android activity (`org.libsdl.app.SDLActivity`) loads beside SDL3 and
//! wgpu-native and starts (runtime.c, DESTRIER_ANDROID_APP). The bundle is
//! made with the Android SDK's own tools: `aapt2` for the manifest and the
//! icon, `d8` for SDL's Java classes, `zipalign`, and `apksigner` (an APK)
//! or `jarsigner` with `bundletool` (an Android App Bundle for Google Play).
//!
//! SDL3 for Android, wgpu-native for Android and bundletool are downloaded
//! once into the cache folder (checked against their SHA-256), unless
//! DESTRIER_ANDROID_LIBRARIES names a folder holding them (see
//! docs/tools/phones.md).
//!
//! Signing is the developer's: an APK is signed with the key the project's
//! `destrier.toml` (`[bundle.android]`) or `--keystore` names, else with
//! the Android SDK's debug key (`~/.android/debug.keystore`, made if
//! missing), which installs on any phone but not on Google Play. An App
//! Bundle needs the developer's own upload key.

use crate::android::Abi;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the bundle is made from.
pub struct Request<'a> {
    /// The app's source file.
    pub source: &'a Path,
    /// The folder the bundle is written to.
    pub folder: &'a Path,
    pub stem: &'a str,
    /// The name people see under the icon.
    pub name: &'a str,
    /// The application id, such as `com.example.tasks`.
    pub id: &'a str,
    /// `1.2.0`: what people see; the version code Google Play compares is
    /// made from it unless given.
    pub version: &'a str,
    pub version_code: Option<u32>,
    /// A square PNG.
    pub icon: Option<&'a [u8]>,
    /// The processors built for: both unless narrowed (`--abi`).
    pub abis: Vec<Abi>,
    /// Also an Android App Bundle (`.aab`) for Google Play.
    pub app_bundle: bool,
    pub signing: Option<Signing>,
}

/// The developer's key: a keystore (`.jks`, `.keystore` or PKCS #12) and
/// the key's alias in it. Its passwords come from
/// DESTRIER_ANDROID_KEYSTORE_PASSWORD and DESTRIER_ANDROID_KEY_PASSWORD
/// (the key's password defaults to the keystore's), else the signing tool
/// asks for them.
#[derive(Clone, Debug)]
pub struct Signing {
    pub keystore: PathBuf,
    pub alias: String,
}

/// SDL3's Android build: its `.aar` holds `libSDL3.so` for each processor
/// and the Java classes of its activity.
const SDL_VERSION: &str = "3.2.28";
const SDL_URL: &str = "https://github.com/libsdl-org/SDL/releases/download/release-3.2.28/\
                       SDL3-devel-3.2.28-android.zip";
const SDL_SHA256: &str = "d815aec61fa62e5e633a17410af70716a84bd5a302e2c39070ee471d31045590";

/// wgpu-native's Android builds, the version the desktop uses.
const WGPU_VERSION: &str = "29.0.1.1";
fn wgpu_download(abi: Abi) -> (&'static str, &'static str) {
    match abi {
        Abi::Arm64 => (
            "https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/\
             wgpu-android-aarch64-release.zip",
            "721741f1b05a20c1738166bedf7a5efb2ba4b382da689526d3fc33de22bdd573",
        ),
        Abi::X86_64 => (
            "https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/\
             wgpu-android-x86_64-release.zip",
            "ef16fc0644bf0e308a39ac4516742da8e22d8c201d3a542cc5baf533d272c491",
        ),
    }
}

/// bundletool, which turns a module into an App Bundle.
const BUNDLETOOL_URL: &str =
    "https://github.com/google/bundletool/releases/download/1.18.1/bundletool-all-1.18.1.jar";
const BUNDLETOOL_SHA256: &str = "675786493983787ffa11550bdb7c0715679a44e1643f3ff980a529e9c822595c";

/// The Android an app needs and the one it is made for.
const TARGET_SDK: u32 = 35;

/// Makes the bundle: `<stem>.apk` (and `<stem>.aab`) in the request's
/// folder. Returns the files made.
pub fn bundle(request: &Request) -> Result<Vec<PathBuf>, String> {
    let sdk = Sdk::find()?;
    let work = std::env::temp_dir().join(format!("destrier-android-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|error| format!("cannot write {error}"))?;
    let result = bundle_in(request, &sdk, &work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn bundle_in(request: &Request, sdk: &Sdk, work: &Path) -> Result<Vec<PathBuf>, String> {
    let libraries = Libraries::find()?;
    // The program, once per processor, as `lib/<abi>/libmain.so`, with SDL3
    // and wgpu-native beside it.
    let files = work.join("files");
    for abi in &request.abis {
        let folder = files.join("lib").join(abi.folder());
        std::fs::create_dir_all(&folder).map_err(|error| format!("cannot write {error}"))?;
        build_program(request.source, *abi, &folder.join("libmain.so"))?;
        copy(&libraries.sdl(*abi), &folder.join("libSDL3.so"))?;
        copy(&libraries.wgpu(*abi)?, &folder.join("libwgpu_native.so"))?;
    }
    // SDL's activity, as Android's code (`classes.dex`).
    let dex = libraries.dex(sdk)?;
    copy(&dex, &files.join("classes.dex"))?;
    // The manifest and the icon, as Android's resources.
    let resources = work.join("resources");
    std::fs::create_dir_all(&resources).map_err(|error| format!("cannot write {error}"))?;
    let manifest = work.join("AndroidManifest.xml");
    std::fs::write(&manifest, manifest_text(request)).map_err(|error| error.to_string())?;
    let compiled = compile_resources(sdk, request.icon, work)?;
    let mut made = Vec::new();
    let apk = request.folder.join(format!("{}.apk", request.stem));
    let linked = work.join("linked");
    link_resources(sdk, &manifest, &compiled, &linked, false)?;
    let unsigned = work.join("unsigned.apk");
    write_zip(&unsigned, &apk_entries(&linked, &files)?)?;
    let aligned = work.join("aligned.apk");
    run(
        Command::new(sdk.tool("zipalign"))
            .args(["-P", "16", "-f", "4"])
            .arg(&unsigned)
            .arg(&aligned),
        "zipalign",
    )?;
    let signing = match &request.signing {
        Some(signing) => signing.clone(),
        None => debug_key()?,
    };
    sign_apk(sdk, &signing, &aligned, &apk, request.signing.is_none())?;
    made.push(apk);
    if request.app_bundle {
        let Some(signing) = &request.signing else {
            return Err(
                "an App Bundle for Google Play is signed with your own upload key: \
                 name it in destrier.toml (`[bundle.android]` keystore and key_alias) or with \
                 --keystore and --key-alias"
                    .to_string(),
            );
        };
        let linked = work.join("linked-proto");
        link_resources(sdk, &manifest, &compiled, &linked, true)?;
        let module = work.join("base.zip");
        write_zip(&module, &module_entries(&linked, &files)?)?;
        let bundletool = libraries.bundletool()?;
        let aab = request.folder.join(format!("{}.aab", request.stem));
        let _ = std::fs::remove_file(&aab);
        run(
            Command::new(java())
                .arg("-jar")
                .arg(&bundletool)
                .arg("build-bundle")
                .arg(format!("--modules={}", module.display()))
                .arg(format!("--output={}", aab.display())),
            "bundletool",
        )?;
        sign_bundle(signing, &aab)?;
        made.push(aab);
    }
    Ok(made)
}

/// Builds the program for `abi` as an app's library at `output`.
fn build_program(source: &Path, abi: Abi, output: &Path) -> Result<(), String> {
    let dst = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dst"));
    let built = Command::new(dst)
        .args(["build", "--target", abi.target()])
        .arg(source)
        .env("DESTRIER_DEV_OUTPUT", output)
        .env("DESTRIER_ANDROID_APP", "1")
        .status()
        .map_err(|error| format!("cannot run dst: {error}"))?;
    if built.success() {
        Ok(())
    } else {
        Err(format!(
            "`{}` does not build for Android ({})",
            source.display(),
            abi.folder()
        ))
    }
}

/// The manifest: the activity, the app's name, id, version and icon, the
/// network (for `fetch`), and Vulkan if the phone has it (wgpu falls back
/// to OpenGL ES otherwise).
fn manifest_text(request: &Request) -> String {
    let code = request
        .version_code
        .unwrap_or_else(|| version_code(request.version));
    let icon = if request.icon.is_some() {
        "\n        android:icon=\"@mipmap/ic_launcher\""
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{id}"
    android:versionCode="{code}"
    android:versionName="{version}">
    <uses-sdk android:minSdkVersion="{min}" android:targetSdkVersion="{TARGET_SDK}" />
    <uses-feature android:name="android.hardware.vulkan.version" android:version="0x400003"
        android:required="false" />
    <uses-feature android:name="android.hardware.touchscreen" android:required="false" />
    <uses-permission android:name="android.permission.INTERNET" />
    <application
        android:label="{name}"{icon}
        android:hasCode="true"
        android:extractNativeLibs="false"
        android:hardwareAccelerated="true"
        android:theme="@style/DestrierTheme">
        <activity
            android:name="org.libsdl.app.SDLActivity"
            android:exported="true"
            android:label="{name}"
            android:launchMode="singleInstance"
            android:windowSoftInputMode="adjustResize"
            android:configChanges="layoutDirection|locale|grammaticalGender|fontScale|fontWeightAdjustment|orientation|uiMode|screenLayout|screenSize|smallestScreenSize|keyboard|keyboardHidden|navigation">
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
    </application>
</manifest>
"#,
        id = request.id,
        version = escape(request.version),
        name = escape(request.name),
        min = crate::android::API_LEVEL,
    )
}

/// Google Play's version code from `major.minor.patch`: each part in its
/// own thousands (`1.2.3` is 1002003), so a later version has a larger one.
pub fn version_code(version: &str) -> u32 {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0).min(999));
    let major = parts.next().unwrap_or(1).min(2000);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major * 1_000_000 + minor * 1_000 + patch).max(1)
}

/// Whether `id` is an application id: two or more parts separated by `.`,
/// each a letter then letters, digits and `_`.
pub fn is_application_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            let mut letters = part.chars();
            letters
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic())
                && letters.all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
        })
}

/// Text inside an XML attribute.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The app's theme: the system's, without a title bar, and with the app
/// kept out of the status and navigation bars (Android 15 would draw it
/// under them, edge to edge).
const STYLES: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<resources>
    <style name="DestrierTheme" parent="@android:style/Theme.DeviceDefault.NoActionBar">
        <item name="android:windowOptOutEdgeToEdgeEnforcement">true</item>
    </style>
</resources>
"#;

/// The resources compiled by aapt2: the theme, and the icon
/// (`mipmap/ic_launcher.png`) when there is one.
fn compile_resources(sdk: &Sdk, icon: Option<&[u8]>, work: &Path) -> Result<PathBuf, String> {
    let res = work.join("res");
    let values = res.join("values");
    std::fs::create_dir_all(&values).map_err(|error| format!("cannot write {error}"))?;
    std::fs::write(values.join("styles.xml"), STYLES).map_err(|error| error.to_string())?;
    if let Some(icon) = icon {
        let folder = res.join("mipmap-xxxhdpi");
        std::fs::create_dir_all(&folder).map_err(|error| format!("cannot write {error}"))?;
        std::fs::write(folder.join("ic_launcher.png"), icon).map_err(|error| error.to_string())?;
    }
    let compiled = work.join("resources.zip");
    run(
        Command::new(sdk.tool("aapt2"))
            .arg("compile")
            .arg("--dir")
            .arg(&res)
            .arg("-o")
            .arg(&compiled),
        "aapt2 compile",
    )?;
    Ok(compiled)
}

/// The manifest and resources linked by aapt2 into the folder `into`
/// (`proto`: in the App Bundle's format).
fn link_resources(
    sdk: &Sdk,
    manifest: &Path,
    compiled: &Path,
    into: &Path,
    proto: bool,
) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into).map_err(|error| format!("cannot write {error}"))?;
    let mut link = Command::new(sdk.tool("aapt2"));
    link.arg("link")
        .arg("-I")
        .arg(&sdk.platform)
        .arg("--manifest")
        .arg(manifest)
        .arg("--output-to-dir")
        .arg("-o")
        .arg(into);
    if proto {
        link.arg("--proto-format");
    }
    link.arg(compiled);
    run(&mut link, "aapt2 link")
}

/// An entry of a zip file: its name and bytes, stored or deflated.
struct Entry {
    name: String,
    bytes: Vec<u8>,
}

/// The APK's files: aapt2's (the binary manifest, resources.arsc, res/),
/// the code and the libraries.
fn apk_entries(linked: &Path, files: &Path) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    // The manifest first, as Android's tools write it.
    entries.push(entry(
        "AndroidManifest.xml",
        &linked.join("AndroidManifest.xml"),
    )?);
    for (name, path) in walk(linked)? {
        if name != "AndroidManifest.xml" {
            entries.push(entry(&name, &path)?);
        }
    }
    for (name, path) in walk(files)? {
        entries.push(entry(&name, &path)?);
    }
    Ok(entries)
}

/// The App Bundle's module: `manifest/`, `dex/`, `lib/`, `res/` and
/// `resources.pb`.
fn module_entries(linked: &Path, files: &Path) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (name, path) in walk(linked)? {
        let name = if name == "AndroidManifest.xml" {
            "manifest/AndroidManifest.xml".to_string()
        } else {
            name
        };
        entries.push(entry(&name, &path)?);
    }
    for (name, path) in walk(files)? {
        let name = if name == "classes.dex" {
            "dex/classes.dex".to_string()
        } else {
            name
        };
        entries.push(entry(&name, &path)?);
    }
    Ok(entries)
}

fn entry(name: &str, path: &Path) -> Result<Entry, String> {
    Ok(Entry {
        name: name.to_string(),
        bytes: std::fs::read(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?,
    })
}

/// The files under `folder`, by their path in it with `/`, sorted.
fn walk(folder: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        let entries = std::fs::read_dir(&next)
            .map_err(|error| format!("cannot read {}: {error}", next.display()))?;
        for each in entries {
            let path = each.map_err(|error| error.to_string())?.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path
                    .strip_prefix(folder)
                    .map_err(|error| error.to_string())?
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                found.push((name, path));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Writes a zip of `entries`, stored as they are (no compression): Android
/// maps an app's libraries straight from the APK, so they must be stored;
/// zipalign then aligns them.
fn write_zip(path: &Path, entries: &[Entry]) -> Result<(), String> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for entry in entries {
        let offset = out.len() as u32;
        let crc = crc32(&entry.bytes);
        let size = entry.bytes.len() as u32;
        let name = entry.name.as_bytes();
        // Local header: stored, no data descriptor, a fixed date (1980-01-01).
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&10u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x21u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&entry.bytes);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&10u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 8]);
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    if out.len() > u32::MAX as usize {
        return Err("the app is over 4 GB".to_string());
    }
    let start = out.len() as u32;
    let length = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(path, out).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// The zip format's CRC-32.
fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    });
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc = table[((crc ^ *byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Signs the APK with apksigner. The passwords come from the environment
/// when set there, else apksigner asks; the debug key's are `android`.
fn sign_apk(
    sdk: &Sdk,
    signing: &Signing,
    input: &Path,
    output: &Path,
    debug: bool,
) -> Result<(), String> {
    let mut sign = Command::new(sdk.tool("apksigner"));
    sign.arg("sign")
        .arg("--ks")
        .arg(&signing.keystore)
        .arg("--ks-key-alias")
        .arg(&signing.alias);
    if debug {
        sign.args(["--ks-pass", "pass:android", "--key-pass", "pass:android"]);
    } else {
        if std::env::var_os("DESTRIER_ANDROID_KEYSTORE_PASSWORD").is_some() {
            sign.args(["--ks-pass", "env:DESTRIER_ANDROID_KEYSTORE_PASSWORD"]);
        }
        if std::env::var_os("DESTRIER_ANDROID_KEY_PASSWORD").is_some() {
            sign.args(["--key-pass", "env:DESTRIER_ANDROID_KEY_PASSWORD"]);
        } else if std::env::var_os("DESTRIER_ANDROID_KEYSTORE_PASSWORD").is_some() {
            sign.args(["--key-pass", "env:DESTRIER_ANDROID_KEYSTORE_PASSWORD"]);
        }
    }
    // No `.idsig` file beside it (incremental installs only).
    sign.args(["--v4-signing-enabled", "false"]);
    sign.arg("--out").arg(output).arg(input);
    run(&mut sign, "apksigner")
}

/// Signs the App Bundle with jarsigner (the JDK's), as Google Play wants.
fn sign_bundle(signing: &Signing, bundle: &Path) -> Result<(), String> {
    let mut sign = Command::new(java_tool("jarsigner"));
    sign.args(["-sigalg", "SHA256withRSA", "-digestalg", "SHA-256"])
        .arg("-keystore")
        .arg(&signing.keystore);
    if std::env::var_os("DESTRIER_ANDROID_KEYSTORE_PASSWORD").is_some() {
        sign.args(["-storepass:env", "DESTRIER_ANDROID_KEYSTORE_PASSWORD"]);
    }
    if std::env::var_os("DESTRIER_ANDROID_KEY_PASSWORD").is_some() {
        sign.args(["-keypass:env", "DESTRIER_ANDROID_KEY_PASSWORD"]);
    } else if std::env::var_os("DESTRIER_ANDROID_KEYSTORE_PASSWORD").is_some() {
        sign.args(["-keypass:env", "DESTRIER_ANDROID_KEYSTORE_PASSWORD"]);
    }
    sign.arg(bundle).arg(&signing.alias);
    run(&mut sign, "jarsigner")
}

/// The Android SDK's debug key, `~/.android/debug.keystore`, made with the
/// JDK's keytool if it is not there yet (as Android Studio makes it).
fn debug_key() -> Result<Signing, String> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .ok_or("no home folder for the debug key")?;
    let folder = std::env::var_os("ANDROID_USER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".android"));
    let keystore = folder.join("debug.keystore");
    if !keystore.is_file() {
        std::fs::create_dir_all(&folder).map_err(|error| format!("cannot write {error}"))?;
        run(
            Command::new(java_tool("keytool"))
                .args(["-genkeypair", "-keystore"])
                .arg(&keystore)
                .args(["-storepass", "android", "-keypass", "android"])
                .args([
                    "-alias",
                    "androiddebugkey",
                    "-keyalg",
                    "RSA",
                    "-keysize",
                    "2048",
                ])
                .args([
                    "-validity",
                    "10000",
                    "-dname",
                    "CN=Android Debug,O=Android,C=US",
                ]),
            "keytool",
        )?;
    }
    Ok(Signing {
        keystore,
        alias: "androiddebugkey".to_string(),
    })
}

/// `java`, from JAVA_HOME when set.
fn java() -> PathBuf {
    java_tool("java")
}

fn java_tool(name: &str) -> PathBuf {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    std::env::var_os("JAVA_HOME")
        .map(|home| PathBuf::from(home).join("bin").join(&file))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(file))
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|error| format!("cannot copy {}: {error}", from.display()))
}

/// Runs a tool; its output is shown when it fails.
fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("cannot run {what}: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{what} failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// The Android SDK: its newest build tools and platform.
struct Sdk {
    build_tools: PathBuf,
    /// `platforms/android-<n>/android.jar`.
    platform: PathBuf,
}

impl Sdk {
    fn find() -> Result<Sdk, String> {
        let missing = "the Android SDK was not found: install Android Studio, or its \
                       command-line tools and `sdkmanager \"build-tools;35.0.1\" \
                       \"platforms;android-35\"`, and set ANDROID_HOME to its folder";
        let sdk = crate::android::sdk().ok_or(missing)?;
        let build_tools = newest(&sdk.join("build-tools"), |folder| {
            folder
                .join(if cfg!(windows) { "aapt2.exe" } else { "aapt2" })
                .is_file()
        })
        .ok_or_else(|| format!("the Android SDK at {} has no build tools", sdk.display()))?;
        let platform = newest(&sdk.join("platforms"), |folder| {
            folder.join("android.jar").is_file()
        })
        .map(|folder| folder.join("android.jar"))
        .ok_or_else(|| format!("the Android SDK at {} has no platform", sdk.display()))?;
        Ok(Sdk {
            build_tools,
            platform,
        })
    }

    /// A build tool: a program, or a `.bat` script on Windows (d8,
    /// apksigner).
    fn tool(&self, name: &str) -> PathBuf {
        if cfg!(windows) {
            let program = self.build_tools.join(format!("{name}.exe"));
            if program.is_file() {
                return program;
            }
            return self.build_tools.join(format!("{name}.bat"));
        }
        self.build_tools.join(name)
    }
}

/// The folder under `folder` with the highest version in its name
/// (`35.0.1`, `android-35`) that `fits`.
fn newest(folder: &Path, fits: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let version = |path: &Path| -> Vec<u64> {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .split(|letter: char| !letter.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| fits(path))
        .max_by_key(|path| version(path))
}

/// SDL3, wgpu-native and bundletool for Android: in the folder
/// DESTRIER_ANDROID_LIBRARIES names, else downloaded into the cache.
struct Libraries {
    folder: PathBuf,
    /// Given by the developer: nothing is downloaded into it.
    given: bool,
}

impl Libraries {
    fn find() -> Result<Libraries, String> {
        if let Some(folder) = std::env::var_os("DESTRIER_ANDROID_LIBRARIES") {
            return Ok(Libraries {
                folder: PathBuf::from(folder),
                given: true,
            });
        }
        let folder = crate::driver::user_cache_folder()
            .ok_or("no cache folder for Android's libraries (set DESTRIER_ANDROID_LIBRARIES)")?
            .join("android");
        std::fs::create_dir_all(&folder).map_err(|error| format!("cannot write {error}"))?;
        let libraries = Libraries {
            folder,
            given: false,
        };
        libraries.sdl_aar()?;
        Ok(libraries)
    }

    /// SDL's `.aar`, unpacked into `sdl-<version>/`.
    fn sdl_aar(&self) -> Result<PathBuf, String> {
        let unpacked = self.folder.join(format!("sdl-{SDL_VERSION}"));
        if unpacked.join("classes.jar").is_file() {
            return Ok(unpacked);
        }
        if self.given {
            return Err(format!(
                "{} has no sdl-{SDL_VERSION}/ (SDL3's Android .aar unpacked)",
                self.folder.display()
            ));
        }
        let zip = self.download(SDL_URL, SDL_SHA256, "SDL3 for Android")?;
        let outer = self.folder.join("sdl-download");
        let _ = std::fs::remove_dir_all(&outer);
        unzip(&zip, &outer)?;
        let aar = outer.join(format!("SDL3-{SDL_VERSION}.aar"));
        unzip(&aar, &unpacked)?;
        let _ = std::fs::remove_dir_all(&outer);
        let _ = std::fs::remove_file(&zip);
        Ok(unpacked)
    }

    fn sdl(&self, abi: Abi) -> PathBuf {
        self.folder
            .join(format!("sdl-{SDL_VERSION}"))
            .join("prefab/modules/SDL3-shared/libs")
            .join(format!("android.{}", abi.folder()))
            .join("libSDL3.so")
    }

    /// wgpu-native for `abi`, unpacked into `wgpu-<version>-<abi>/`.
    fn wgpu(&self, abi: Abi) -> Result<PathBuf, String> {
        let unpacked = self
            .folder
            .join(format!("wgpu-{WGPU_VERSION}-{}", abi.folder()));
        let library = unpacked.join("lib").join("libwgpu_native.so");
        if library.is_file() {
            return Ok(library);
        }
        if self.given {
            return Err(format!("{} is missing", library.display()));
        }
        let (url, sha256) = wgpu_download(abi);
        let zip = self.download(url, sha256, "wgpu-native for Android")?;
        unzip(&zip, &unpacked)?;
        let _ = std::fs::remove_file(&zip);
        Ok(library)
    }

    /// SDL's activity as Android code, made by d8 once.
    fn dex(&self, sdk: &Sdk) -> Result<PathBuf, String> {
        let folder = self.folder.join(format!("sdl-{SDL_VERSION}-dex"));
        let dex = folder.join("classes.dex");
        if dex.is_file() {
            return Ok(dex);
        }
        // Given libraries are not written to: the code goes to a work folder.
        let folder = if self.given {
            std::env::temp_dir().join(format!("destrier-dex-{}", std::process::id()))
        } else {
            folder
        };
        std::fs::create_dir_all(&folder).map_err(|error| format!("cannot write {error}"))?;
        run(
            Command::new(sdk.tool("d8"))
                .args(["--release", "--min-api"])
                .arg(crate::android::API_LEVEL.to_string())
                .arg("--lib")
                .arg(&sdk.platform)
                .arg("--output")
                .arg(&folder)
                .arg(self.sdl_aar()?.join("classes.jar")),
            "d8",
        )?;
        Ok(folder.join("classes.dex"))
    }

    fn bundletool(&self) -> Result<PathBuf, String> {
        let jar = self.folder.join("bundletool.jar");
        if jar.is_file() {
            return Ok(jar);
        }
        if self.given {
            return Err(format!("{} is missing", jar.display()));
        }
        let downloaded = self.download(BUNDLETOOL_URL, BUNDLETOOL_SHA256, "bundletool")?;
        std::fs::rename(&downloaded, &jar).map_err(|error| error.to_string())?;
        Ok(jar)
    }

    /// Downloads `url` with curl into the folder, checked against `sha256`.
    fn download(&self, url: &str, sha256: &str, what: &str) -> Result<PathBuf, String> {
        use sha2::Digest;
        eprintln!("downloading {what} ({url})");
        let file = self.folder.join(format!("download-{}", std::process::id()));
        run(
            Command::new("curl")
                .args(["-sSfL", "--retry", "3", "-o"])
                .arg(&file)
                .arg(url),
            &format!("downloading {what}"),
        )?;
        let bytes = std::fs::read(&file).map_err(|error| error.to_string())?;
        let found: String = sha2::Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if found != sha256 {
            let _ = std::fs::remove_file(&file);
            return Err(format!(
                "{what} downloaded from {url} is not the file expected (SHA-256 {found})"
            ));
        }
        Ok(file)
    }
}

/// Unpacks a zip (`unzip`, or `tar` on Windows).
fn unzip(zip: &Path, into: &Path) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|error| format!("cannot write {error}"))?;
    if cfg!(windows) {
        run(
            Command::new("tar").arg("-xf").arg(zip).arg("-C").arg(into),
            "tar",
        )
    } else {
        run(
            Command::new("unzip")
                .args(["-q", "-o"])
                .arg(zip)
                .arg("-d")
                .arg(into),
            "unzip",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_codes_grow_with_versions() {
        assert_eq!(version_code("1.0.0"), 1_000_000);
        assert_eq!(version_code("1.2.3"), 1_002_003);
        assert!(version_code("2.0") > version_code("1.999.999"));
        assert_eq!(version_code("0.0.0"), 1);
    }

    #[test]
    fn application_ids() {
        assert!(is_application_id("com.example.tasks"));
        assert!(is_application_id("org.destrier.spinning_cube"));
        assert!(!is_application_id("tasks"));
        assert!(!is_application_id("com.example.spinning-cube"));
        assert!(!is_application_id("com.1example"));
    }

    #[test]
    fn crc32_matches_the_zip_format() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
