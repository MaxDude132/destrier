//! iOS: programs cross-built for iPhones and iPads (`dst build --target
//! ios`) and for the iOS simulator (`--target ios-simulator`), on a Mac
//! with Xcode, whose Clang compiles the runtime against the iOS SDK and
//! links programs there.
//!
//! Xcode is found through `xcrun` (`xcode-select` chooses which one);
//! DESTRIER_IOS_CC names another compiler instead, given the target's
//! `-target` flag by the caller.

use std::path::PathBuf;

/// The oldest iOS a program runs on.
pub const MINIMUM_VERSION: &str = "15.0";

/// Where iOS programs run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    /// iPhones and iPads (64-bit ARM).
    Device,
    /// The simulator on an Apple silicon Mac (64-bit ARM).
    Simulator,
}

impl Platform {
    pub const ALL: [Platform; 2] = [Platform::Device, Platform::Simulator];

    /// The target's name after `--target`.
    pub fn target(self) -> &'static str {
        match self {
            Platform::Device => "ios",
            Platform::Simulator => "ios-simulator",
        }
    }

    pub fn from_target(target: &str) -> Option<Platform> {
        match target {
            "ios" => Some(Platform::Device),
            "ios-simulator" => Some(Platform::Simulator),
            _ => None,
        }
    }

    /// LLVM's and Clang's name for it, with the oldest iOS.
    pub fn triple(self) -> String {
        match self {
            Platform::Device => format!("arm64-apple-ios{MINIMUM_VERSION}"),
            Platform::Simulator => format!("arm64-apple-ios{MINIMUM_VERSION}-simulator"),
        }
    }

    /// The SDK's name for `xcrun --sdk`.
    pub fn sdk(self) -> &'static str {
        match self {
            Platform::Device => "iphoneos",
            Platform::Simulator => "iphonesimulator",
        }
    }

    /// The processor LLVM compiles for: the A9 (iPhone 6s, the oldest iOS
    /// 15 runs on) and later, and Apple silicon Macs for the simulator.
    pub fn cpu(self) -> &'static str {
        match self {
            Platform::Device => "apple-a9",
            Platform::Simulator => "apple-m1",
        }
    }
}

/// The C compiler for `platform`: DESTRIER_IOS_CC, else a small script in
/// dst's cache running Xcode's Clang for the platform's SDK (`xcrun`), so
/// that the runtime, foreign blocks and the link all take the same flags.
pub fn compiler(platform: Platform) -> Result<String, String> {
    if let Ok(compiler) = std::env::var("DESTRIER_IOS_CC") {
        return Ok(compiler);
    }
    if !cfg!(target_os = "macos") {
        return Err("iOS programs are built on a Mac with Xcode".to_string());
    }
    let found = std::process::Command::new("xcrun")
        .args(["--sdk", platform.sdk(), "--show-sdk-path"])
        .output()
        .ok()
        .filter(|found| found.status.success())
        .ok_or_else(|| {
            format!(
                "Xcode's {} SDK was not found: install Xcode, and choose it with \
                 `sudo xcode-select -s /Applications/Xcode.app`",
                platform.sdk()
            )
        })?;
    let sdk = String::from_utf8_lossy(&found.stdout).trim().to_string();
    let folder = crate::driver::user_cache_folder()
        .unwrap_or_else(std::env::temp_dir)
        .join("ios");
    let script = folder.join(format!("clang-{}", platform.target()));
    let text = format!(
        "#!/bin/sh\nexec xcrun --sdk {} clang -target {} -isysroot '{}' \"$@\"\n",
        platform.sdk(),
        platform.triple(),
        sdk
    );
    if std::fs::read_to_string(&script).ok().as_deref() != Some(text.as_str()) {
        write_script(&folder, &script, &text)
            .map_err(|error| format!("cannot write `{}`: {error}", script.display()))?;
    }
    Ok(script.to_string_lossy().into_owned())
}

fn write_script(folder: &std::path::Path, script: &PathBuf, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    // Written beside and renamed, so that builds running at once never see
    // half a script.
    let partial = folder.join(format!(".clang-{}", std::process::id()));
    std::fs::write(&partial, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&partial, script)
}

/// The simulator device programs run on (`xcrun simctl spawn`):
/// DESTRIER_IOS_SIMULATOR (a device's name or id), else the one booted.
pub fn simulator() -> String {
    std::env::var("DESTRIER_IOS_SIMULATOR")
        .ok()
        .filter(|device| !device.is_empty())
        .unwrap_or_else(|| "booted".to_string())
}
