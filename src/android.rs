//! Android: programs cross-built for phones (`dst build --target android`),
//! with the Android NDK's Clang, which compiles the runtime against
//! Android's C library (Bionic) and links programs there.
//!
//! The NDK is found from DESTRIER_ANDROID_NDK, ANDROID_NDK_HOME,
//! ANDROID_NDK_ROOT, ANDROID_NDK_LATEST_HOME or ANDROID_NDK, else as the
//! newest `ndk/<version>` folder of the Android SDK (ANDROID_HOME,
//! ANDROID_SDK_ROOT, or the folder Android Studio installs it in).

use std::path::{Path, PathBuf};

/// The oldest Android a program runs on: 10 (API level 29), the first
/// whose C library has thread-local variables of its own (older ones need
/// LLVM's emulated ones, which the runtime's split statements cannot use).
pub const API_LEVEL: u32 = 29;

/// A processor Android programs are built for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Abi {
    /// Phones and tablets: 64-bit ARM (`arm64-v8a`).
    Arm64,
    /// The emulator on a PC, and Chromebooks: 64-bit x86 (`x86_64`).
    X86_64,
}

impl Abi {
    pub const ALL: [Abi; 2] = [Abi::Arm64, Abi::X86_64];

    /// The target's name after `--target`.
    pub fn target(self) -> &'static str {
        match self {
            Abi::Arm64 => "android",
            Abi::X86_64 => "android-x86_64",
        }
    }

    pub fn from_target(target: &str) -> Option<Abi> {
        match target {
            "android" | "android-arm64" => Some(Abi::Arm64),
            "android-x86_64" => Some(Abi::X86_64),
            _ => None,
        }
    }

    /// LLVM's and the NDK's name for it, without the API level.
    pub fn triple(self) -> &'static str {
        match self {
            Abi::Arm64 => "aarch64-linux-android",
            Abi::X86_64 => "x86_64-linux-android",
        }
    }

    /// The folder of an APK's `lib/` its libraries go in.
    pub fn folder(self) -> &'static str {
        match self {
            Abi::Arm64 => "arm64-v8a",
            Abi::X86_64 => "x86_64",
        }
    }

    /// The processor LLVM compiles for: any of this kind Android runs on.
    pub fn cpu(self) -> &'static str {
        match self {
            Abi::Arm64 => "generic",
            // Android's x86_64 ABI includes SSE4.2 and POPCNT.
            Abi::X86_64 => "x86-64-v2",
        }
    }
}

/// The NDK's folder, if one is found.
pub fn ndk() -> Option<PathBuf> {
    for variable in [
        "DESTRIER_ANDROID_NDK",
        "ANDROID_NDK_HOME",
        "ANDROID_NDK_ROOT",
        "ANDROID_NDK_LATEST_HOME",
        "ANDROID_NDK",
    ] {
        if let Some(folder) = std::env::var_os(variable).filter(|folder| !folder.is_empty()) {
            let folder = PathBuf::from(folder);
            if folder.join("toolchains").is_dir() {
                return Some(folder);
            }
        }
    }
    sdk_folders()
        .into_iter()
        .find_map(|sdk| newest_ndk(&sdk.join("ndk")))
}

/// The Android SDK's folder, if one is found.
pub fn sdk() -> Option<PathBuf> {
    sdk_folders()
        .into_iter()
        .find(|folder| folder.join("build-tools").is_dir())
}

/// The folders the Android SDK may be in.
fn sdk_folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .filter_map(|variable| std::env::var_os(variable).filter(|folder| !folder.is_empty()))
        .map(PathBuf::from)
        .collect();
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            folders.push(PathBuf::from(local).join("Android").join("Sdk"));
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        folders.push(if cfg!(target_os = "macos") {
            home.join("Library/Android/sdk")
        } else {
            home.join("Android/Sdk")
        });
    }
    folders
}

/// The newest version under `ndk/` (folders named like `28.2.13676358`).
fn newest_ndk(folder: &Path) -> Option<PathBuf> {
    let version = |name: &str| -> Vec<u64> {
        name.split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("toolchains").is_dir())
        .max_by_key(|path| version(&path.file_name().unwrap_or_default().to_string_lossy()))
}

/// The NDK's Clang and tools: `toolchains/llvm/prebuilt/<host>/bin`.
pub fn tools(ndk: &Path) -> Option<PathBuf> {
    let prebuilt = ndk.join("toolchains").join("llvm").join("prebuilt");
    let hosts: &[&str] = if cfg!(windows) {
        &["windows-x86_64"]
    } else if cfg!(target_os = "macos") {
        &["darwin-x86_64", "darwin-arm64"]
    } else {
        &["linux-x86_64"]
    };
    hosts
        .iter()
        .map(|host| prebuilt.join(host).join("bin"))
        .find(|folder| folder.is_dir())
}

/// The C compiler for `abi`: DESTRIER_ANDROID_CC, else the NDK's Clang for
/// the oldest Android programs run on (a script, `.cmd`, on Windows).
pub fn compiler(abi: Abi) -> Result<String, String> {
    if let Ok(compiler) = std::env::var("DESTRIER_ANDROID_CC") {
        return Ok(compiler);
    }
    let ndk = ndk().ok_or_else(|| {
        "the Android NDK was not found: install it (Android Studio's SDK Manager, \
         `sdkmanager \"ndk;28.2.13676358\"`), and set ANDROID_NDK_HOME to its folder"
            .to_string()
    })?;
    let tools = tools(&ndk).ok_or_else(|| {
        format!(
            "the Android NDK at `{}` has no Clang for this system",
            ndk.display()
        )
    })?;
    let name = format!(
        "{}{API_LEVEL}-clang{}",
        abi.triple(),
        if cfg!(windows) { ".cmd" } else { "" }
    );
    Ok(tools.join(name).to_string_lossy().into_owned())
}
