//! `dst bundle --target ios-simulator|ios app.dst`: an iOS app, made on a
//! Mac with Xcode.
//!
//! The program is the app's executable, built with DESTRIER_IOS_APP: it
//! starts in SDL's UIKit application (runtime/apps.c), with SDL3 and wgpu-native
//! as frameworks in the app's `Frameworks` folder. The icon goes through
//! Xcode's asset compiler (`actool`), the `Info.plist` is written here.
//!
//! SDL3 for iOS (its `.xcframework`, from SDL's macOS disk image) and
//! wgpu-native for iOS are downloaded once into the cache folder (checked
//! against their SHA-256), unless DESTRIER_IOS_LIBRARIES names a folder
//! holding them.
//!
//! Signing is the developer's: a simulator app is signed ad hoc; an app
//! for iPhones and iPads with the developer's own signing identity (from
//! their keychain) and provisioning profile, named in `destrier.toml`
//! (`[bundle.ios]` `identity` and `profile`) or with `--identity` and
//! `--profile`. It is then also packed as `<name>.ipa`, ready for TestFlight
//! and the App Store (through Transporter or `xcrun altool`) or for the
//! devices the profile lists.

use crate::ios::{MINIMUM_VERSION, Platform};
use crate::phone::Orientation;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the app is made from.
pub struct Request<'a> {
    pub source: &'a Path,
    /// The folder the app is written to.
    pub folder: &'a Path,
    pub stem: &'a str,
    /// The name people see under the icon.
    pub name: &'a str,
    /// The bundle id, such as `com.example.tasks`: the profile's app id.
    pub id: &'a str,
    pub version: &'a str,
    /// A square PNG.
    pub icon: Option<&'a [u8]>,
    /// What iOS 18 and later show instead on a dark home screen, and tint
    /// with the color picked: square PNGs of 1024 pixels.
    pub icon_dark: Option<&'a [u8]>,
    pub icon_tinted: Option<&'a [u8]>,
    pub platform: Platform,
    pub signing: Option<Signing>,
    /// The orientations the app takes when the phone turns.
    pub orientation: Orientation,
    /// Why it asks for the phone's features (`location_reason`...).
    pub reasons: crate::phone::Reasons,
    /// The build number (`CFBundleVersion`), which App Store Connect wants
    /// new for each upload of a version: `build` in `[bundle.ios]` or
    /// `--build`. Default: the version.
    pub build: Option<&'a str>,
    /// `ITSAppUsesNonExemptEncryption`, so App Store Connect does not ask
    /// on every build: `uses_encryption` in `[bundle.ios]`. Not written
    /// when not given (the answer is the developer's).
    pub uses_encryption: Option<bool>,
    /// The app's own privacy manifest (`privacy_manifest` in
    /// `[bundle.ios]`), instead of the one made from what the program
    /// calls: an app that collects data declares it there.
    pub privacy_manifest: Option<&'a Path>,
}

/// One of Apple's "required reason" API groups: the names that show a
/// binary uses it (C functions, Objective-C classes, selectors and
/// constants), and the reason given for it in the privacy manifest.
struct ReasonApi {
    category: &'static str,
    reason: &'static str,
    names: &'static [&'static str],
}

/// The groups the runtime, SQLite, SDL and wgpu-native may call, each with
/// the reason that fits Destrier's use: file times of the app's own files
/// (`C617.1`), elapsed time (`35F9.1`), free space before writing
/// (`E174.1`), the app's own defaults (`CA92.1`).
const REASON_APIS: &[ReasonApi] = &[
    ReasonApi {
        category: "NSPrivacyAccessedAPICategoryFileTimestamp",
        reason: "C617.1",
        names: &[
            "stat",
            "fstat",
            "lstat",
            "fstatat",
            "getattrlist",
            "fgetattrlist",
            "getattrlistat",
            "getattrlistbulk",
            "creationDate",
            "modificationDate",
            "fileModificationDate",
            "NSURLContentModificationDateKey",
            "NSURLCreationDateKey",
        ],
    },
    ReasonApi {
        category: "NSPrivacyAccessedAPICategorySystemBootTime",
        reason: "35F9.1",
        names: &["mach_absolute_time", "systemUptime"],
    },
    ReasonApi {
        category: "NSPrivacyAccessedAPICategoryDiskSpace",
        reason: "E174.1",
        names: &[
            "statfs",
            "fstatfs",
            "statvfs",
            "fstatvfs",
            "NSFileSystemFreeSize",
            "NSFileSystemSize",
            "NSURLVolumeAvailableCapacityKey",
            "NSURLVolumeAvailableCapacityForImportantUsageKey",
            "NSURLVolumeAvailableCapacityForOpportunisticUsageKey",
            "NSURLVolumeTotalCapacityKey",
        ],
    },
    ReasonApi {
        category: "NSPrivacyAccessedAPICategoryUserDefaults",
        reason: "CA92.1",
        names: &["NSUserDefaults"],
    },
];

/// Whether the strings of a Mach-O file (its NUL-separated tables) name
/// `name`: an imported symbol (`_stat`), a class
/// (`_OBJC_CLASS_$_NSUserDefaults`) or a selector or class looked up by
/// name (`systemUptime`).
fn names(strings: &crate::stable::HashSet<&[u8]>, name: &str) -> bool {
    [
        name.to_string(),
        format!("_{name}"),
        format!("_OBJC_CLASS_$_{name}"),
    ]
    .iter()
    .any(|candidate| strings.contains(candidate.as_bytes()))
}

/// A privacy manifest (`PrivacyInfo.xcprivacy`) for `binary`: no tracking,
/// no data collected, and a reason for each required-reason API group it
/// calls, which App Store Connect requires since 2024-05-01 (ITMS-91053).
pub fn privacy_manifest(binary: &[u8]) -> String {
    let strings: crate::stable::HashSet<&[u8]> = binary.split(|byte| *byte == 0).collect();
    let used: String = REASON_APIS
        .iter()
        .filter(|api| api.names.iter().any(|name| names(&strings, name)))
        .map(|api| {
            format!(
                "        <dict>
            <key>NSPrivacyAccessedAPIType</key>
            <string>{}</string>
            <key>NSPrivacyAccessedAPITypeReasons</key>
            <array><string>{}</string></array>
        </dict>
",
                api.category, api.reason
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>NSPrivacyTracking</key><false/>
    <key>NSPrivacyTrackingDomains</key><array/>
    <key>NSPrivacyCollectedDataTypes</key><array/>
    <key>NSPrivacyAccessedAPITypes</key>
    <array>
{used}    </array>
</dict>
</plist>
"#
    )
}

/// Writes `folder/PrivacyInfo.xcprivacy` for the binary `binary`, unless
/// the folder (a framework as it comes) has one.
fn write_privacy_manifest(folder: &Path, binary: &Path) -> Result<(), String> {
    let manifest = folder.join("PrivacyInfo.xcprivacy");
    if manifest.exists() {
        return Ok(());
    }
    let bytes = std::fs::read(binary)
        .map_err(|error| format!("cannot read {}: {error}", binary.display()))?;
    std::fs::write(&manifest, privacy_manifest(&bytes)).map_err(|error| error.to_string())
}

/// The Xcode and SDK the app is made with, written into its `Info.plist`
/// as Xcode does (`DTPlatformName`, `DTSDKName`, `DTXcode`, ...): App Store
/// Connect refuses an app without them (ITMS-90507, ITMS-90534) and reads
/// the SDK's version from them.
#[derive(Clone, Debug, PartialEq)]
pub struct Toolchain {
    /// `iphoneos` or `iphonesimulator`.
    pub platform: String,
    /// The SDK's version, such as `26.2`.
    pub sdk_version: String,
    /// The SDK's build, such as `23C53`.
    pub sdk_build: String,
    /// Xcode's version, such as `26.2`.
    pub xcode_version: String,
    /// Xcode's build, such as `17C52`.
    pub xcode_build: String,
    /// The Mac's system build, such as `25C56`.
    pub machine_build: String,
}

impl Toolchain {
    /// Asks Xcode (`xcrun`, `xcodebuild`) and the Mac (`sw_vers`).
    fn find(platform: Platform) -> Result<Toolchain, String> {
        let sdk = platform.sdk();
        let output = |program: &str, arguments: &[&str]| -> Result<String, String> {
            let output = Command::new(program)
                .args(arguments)
                .output()
                .map_err(|error| format!("cannot run {program}: {error}"))?;
            if !output.status.success() {
                return Err(format!(
                    "`{program} {}` failed: {}",
                    arguments.join(" "),
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        };
        let (xcode_version, xcode_build) = xcode_versions(&output("xcodebuild", &["-version"])?)
            .ok_or("`xcodebuild -version` names no Xcode version and build")?;
        Ok(Toolchain {
            platform: sdk.to_string(),
            sdk_version: output("xcrun", &["--sdk", sdk, "--show-sdk-version"])?,
            sdk_build: output("xcrun", &["--sdk", sdk, "--show-sdk-build-version"])?,
            xcode_version,
            xcode_build,
            machine_build: output("sw_vers", &["-buildVersion"])?,
        })
    }

    /// The keys Xcode writes.
    fn plist_keys(&self) -> String {
        let key = |name: &str, value: &str| {
            format!("    <key>{name}</key><string>{}</string>\n", escape(value))
        };
        [
            key("BuildMachineOSBuild", &self.machine_build),
            key("DTCompiler", "com.apple.compilers.llvm.clang.1_0"),
            key("DTPlatformBuild", &self.sdk_build),
            key("DTPlatformName", &self.platform),
            key("DTPlatformVersion", &self.sdk_version),
            key("DTSDKBuild", &self.sdk_build),
            key(
                "DTSDKName",
                &format!("{}{}", self.platform, self.sdk_version),
            ),
            key("DTXcode", &xcode_number(&self.xcode_version)),
            key("DTXcodeBuild", &self.xcode_build),
        ]
        .concat()
    }
}

/// Xcode's version and build from `xcodebuild -version` (`Xcode 26.2`,
/// `Build version 17C52`).
pub fn xcode_versions(text: &str) -> Option<(String, String)> {
    let mut version = None;
    let mut build = None;
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("Xcode ") {
            version = Some(rest.trim().to_string());
        } else if let Some(rest) = line.trim().strip_prefix("Build version ") {
            build = Some(rest.trim().to_string());
        }
    }
    Some((version?, build?))
}

/// `DTXcode`: Xcode's version as four digits, `26.2` as `2620` and
/// `16.4.1` as `1641`.
pub fn xcode_number(version: &str) -> String {
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0).min(9);
    let patch = parts.next().unwrap_or(0).min(9);
    format!("{:04}", major * 100 + minor * 10 + patch)
}

/// Whether `build` can be a build number: one to three whole numbers
/// separated by dots (`42`, `1.4.2`), as `CFBundleVersion` must be.
pub fn is_build_number(build: &str) -> bool {
    let parts: Vec<&str> = build.split('.').collect();
    parts.len() <= 3
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 9 && part.chars().all(|c| c.is_ascii_digit())
        })
}

/// The developer's signing: an identity of their keychain (`Apple
/// Development: …` or `Apple Distribution: …`, or its SHA-1) and the
/// provisioning profile made for the app's id in their Apple account.
#[derive(Clone, Debug)]
pub struct Signing {
    pub identity: String,
    pub profile: PathBuf,
}

/// SDL3's macOS disk image, which holds `SDL3.xcframework` with the iOS
/// device and simulator frameworks. SDL 3.4 or later: it starts the app
/// with UIKit's scene life cycle, which apps built with the iOS 27 SDK
/// must use (3.2 used the app delegate's alone, and such an app quits at
/// launch).
const SDL_VERSION: &str = "3.4.22";
const SDL_URL: &str =
    "https://github.com/libsdl-org/SDL/releases/download/release-3.4.22/SDL3-3.4.22.dmg";
const SDL_SHA256: &str = "9f5e89a9280b25ed82fc74f647d56fc75e5aac10da3e79851db43c9725365231";

const WGPU_VERSION: &str = "29.0.1.1";
fn wgpu_download(platform: Platform) -> (&'static str, &'static str) {
    match platform {
        Platform::Device => (
            "https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/\
             wgpu-ios-aarch64-release.zip",
            "e36c9913b9e5095a530fa9121c50b16a4e3dd020e1eebf601f2f47ce24d56941",
        ),
        Platform::Simulator => (
            "https://github.com/gfx-rs/wgpu-native/releases/download/v29.0.1.1/\
             wgpu-ios-aarch64-simulator-release.zip",
            "750e706765bef3744313745194774d095c916fc21d2a0e7d4d7b0bc4d0c92789",
        ),
    }
}

/// Makes the app: `<Name>.app` in the request's folder, and for devices
/// `<Name>.ipa` too. Returns what was made.
pub fn bundle(request: &Request) -> Result<Vec<PathBuf>, String> {
    if !cfg!(target_os = "macos") {
        return Err("iOS apps are made on a Mac with Xcode".to_string());
    }
    if request.platform == Platform::Device && request.signing.is_none() {
        return Err(
            "an app for iPhones and iPads is signed with your own Apple identity and \
             provisioning profile: name them in destrier.toml (`[bundle.ios]` identity and \
             profile) or with --identity and --profile (`--target ios-simulator` needs none)"
                .to_string(),
        );
    }
    let work = std::env::temp_dir().join(format!("destrier-ios-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|error| format!("cannot write {error}"))?;
    let result = bundle_in(request, &work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn bundle_in(request: &Request, work: &Path) -> Result<Vec<PathBuf>, String> {
    let libraries = Libraries::find()?;
    let app = request.folder.join(format!("{}.app", request.name));
    let _ = std::fs::remove_dir_all(&app);
    let frameworks = app.join("Frameworks");
    std::fs::create_dir_all(&frameworks).map_err(|error| format!("cannot write {error}"))?;
    // The simulator reads an app's entitlements from its executable's
    // `__entitlements` section, not from its signature (Xcode links them
    // there too): without an application identifier, the Keychain refuses
    // the app's secrets (errSecMissingEntitlement).
    let simulated = match request.platform {
        Platform::Simulator => {
            let file = work.join("simulated.entitlements");
            std::fs::write(&file, simulated_entitlements(request.id))
                .map_err(|error| format!("cannot write {}: {error}", file.display()))?;
            Some(file)
        }
        Platform::Device => None,
    };
    build_program(
        request.source,
        request.platform,
        &app.join(request.stem),
        simulated.as_deref(),
    )?;
    // SDL3 as it comes; wgpu-native's library made a framework.
    copy_tree(
        &libraries.sdl(request.platform)?,
        &frameworks.join("SDL3.framework"),
    )?;
    let wgpu = frameworks.join("wgpu_native.framework");
    std::fs::create_dir_all(&wgpu).map_err(|error| format!("cannot write {error}"))?;
    std::fs::copy(libraries.wgpu(request.platform)?, wgpu.join("wgpu_native"))
        .map_err(|error| format!("cannot copy wgpu-native: {error}"))?;
    run(
        Command::new("xcrun")
            .args(["install_name_tool", "-id"])
            .arg("@rpath/wgpu_native.framework/wgpu_native")
            .arg(wgpu.join("wgpu_native")),
        "install_name_tool",
    )?;
    std::fs::write(
        wgpu.join("Info.plist"),
        framework_plist("wgpu_native", "org.destrier.wgpu-native", request.platform),
    )
    .map_err(|error| error.to_string())?;
    let toolchain = match Toolchain::find(request.platform) {
        Ok(toolchain) => Some(toolchain),
        // App Store Connect needs them; a simulator app does without.
        Err(error) if request.platform == Platform::Device => return Err(error),
        Err(_) => None,
    };
    std::fs::write(
        app.join("Info.plist"),
        info_plist(request, toolchain.as_ref()),
    )
    .map_err(|error| error.to_string())?;
    if let Some(icon) = request.icon {
        compile_icon(icon, request, &app, work)?;
    }
    // Privacy manifests: the app's own, or one made from what the program
    // calls; each framework's from what it calls, unless it has one.
    match request.privacy_manifest {
        Some(own) => {
            std::fs::copy(own, app.join("PrivacyInfo.xcprivacy")).map_err(|error| {
                format!(
                    "cannot read the privacy manifest {}: {error}",
                    own.display()
                )
            })?;
        }
        None => write_privacy_manifest(&app, &app.join(request.stem))?,
    }
    write_privacy_manifest(
        &frameworks.join("SDL3.framework"),
        &frameworks.join("SDL3.framework").join("SDL3"),
    )?;
    write_privacy_manifest(&wgpu, &wgpu.join("wgpu_native"))?;
    let mut made = vec![app.clone()];
    match &request.signing {
        None => {
            for framework in ["SDL3.framework", "wgpu_native.framework"] {
                codesign(&frameworks.join(framework), "-", None)?;
            }
            codesign(&app, "-", None)?;
        }
        Some(signing) => {
            std::fs::copy(&signing.profile, app.join("embedded.mobileprovision")).map_err(
                |error| {
                    format!(
                        "cannot read the profile {}: {error}",
                        signing.profile.display()
                    )
                },
            )?;
            let entitlements = entitlements(&signing.profile, request.id, work)?;
            allow_push(&entitlements, &app.join("Info.plist"))?;
            for framework in ["SDL3.framework", "wgpu_native.framework"] {
                codesign(&frameworks.join(framework), &signing.identity, None)?;
            }
            codesign(&app, &signing.identity, Some(&entitlements))?;
            let ipa = request.folder.join(format!("{}.ipa", request.name));
            pack_ipa(&app, &ipa, work)?;
            made.push(ipa);
        }
    }
    Ok(made)
}

/// Builds the program as the app's executable at `output`.
fn build_program(
    source: &Path,
    platform: Platform,
    output: &Path,
    entitlements: Option<&Path>,
) -> Result<(), String> {
    let dst = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dst"));
    let mut command = Command::new(dst);
    command
        .args(["build", "--target", platform.target()])
        .arg(source)
        .env("DESTRIER_DEV_OUTPUT", output)
        .env("DESTRIER_IOS_APP", "1");
    if let Some(entitlements) = entitlements {
        command.env("DESTRIER_IOS_ENTITLEMENTS", entitlements);
    }
    let built = command
        .status()
        .map_err(|error| format!("cannot run dst: {error}"))?;
    if built.success() {
        Ok(())
    } else {
        Err(format!(
            "`{}` does not build for {}",
            source.display(),
            platform.target()
        ))
    }
}

/// The entitlements a simulator app is linked with: its application
/// identifier, which is also its Keychain group.
fn simulated_entitlements(id: &str) -> String {
    let id = escape(id);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>application-identifier</key>\n\t<string>{id}</string>\n\
         \t<key>keychain-access-groups</key>\n\t<array>\n\t\t<string>{id}</string>\n\t</array>\n\
         </dict>\n</plist>\n"
    )
}

/// Text for a plist's `<string>`.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn supported_platform(platform: Platform) -> &'static str {
    match platform {
        Platform::Device => "iPhoneOS",
        Platform::Simulator => "iPhoneSimulator",
    }
}

/// The app's `Info.plist`: name, id, version and build, the program,
/// iPhones and iPads in every orientation, one window scene (SDL's scene
/// delegate gives its configuration), full screen (a launch screen), iOS
/// 15, the Xcode it is made with, the answer about encryption.
pub fn info_plist(request: &Request, toolchain: Option<&Toolchain>) -> String {
    let mut more = String::new();
    if let Some(toolchain) = toolchain {
        more += &toolchain.plist_keys();
    }
    if let Some(uses) = request.uses_encryption {
        more += &format!("    <key>ITSAppUsesNonExemptEncryption</key><{uses}/>\n");
    }
    // The sentences iOS shows as it asks the person (`position`,
    // `take_photo`): without one, the runtime refuses to ask.
    if let Some(reason) = &request.reasons.location {
        more += &format!(
            "    <key>NSLocationWhenInUseUsageDescription</key><string>{}</string>\n",
            escape(reason)
        );
    }
    if let Some(reason) = &request.reasons.microphone {
        more += &format!(
            "    <key>NSMicrophoneUsageDescription</key><string>{}</string>\n",
            escape(reason)
        );
    }
    // SDL3's framework names the camera and Bluetooth (for Steam Controllers,
    // off unless asked for), so App Store Connect wants a sentence for both
    // from every app (ITMS-90683), those that never ask included.
    // DestrierUsesCamera tells the runtime which kind of app this is.
    if request.reasons.camera.is_some() {
        more += "    <key>DestrierUsesCamera</key><true/>\n";
    }
    more += &format!(
        "    <key>NSCameraUsageDescription</key><string>{}</string>\n",
        escape(
            request
                .reasons
                .camera
                .as_deref()
                .unwrap_or("This app does not use the camera.")
        )
    );
    more += "    <key>NSBluetoothAlwaysUsageDescription</key>\
             <string>This app does not use Bluetooth.</string>\n";
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleDisplayName</key><string>{name}</string>
    <key>CFBundleExecutable</key><string>{stem}</string>
    <key>CFBundleIdentifier</key><string>{id}</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>{name}</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{build}</string>
    <key>CFBundleSupportedPlatforms</key><array><string>{platform}</string></array>
    <key>LSRequiresIPhoneOS</key><true/>
    <key>MinimumOSVersion</key><string>{minimum}</string>
    <key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
    <key>UIApplicationSceneManifest</key>
    <dict>
        <key>UIApplicationSupportsMultipleScenes</key><false/>
    </dict>
    <key>UILaunchScreen</key><dict/>
    <key>UIRequiredDeviceCapabilities</key><array><string>arm64</string><string>metal</string></array>
    <key>UIStatusBarHidden</key><false/>
{orientations}{more}</dict>
</plist>
"#,
        name = escape(request.name),
        stem = escape(request.stem),
        id = escape(request.id),
        version = escape(request.version),
        build = escape(request.build.unwrap_or(request.version)),
        platform = supported_platform(request.platform),
        minimum = MINIMUM_VERSION,
        orientations = orientations(request.orientation),
    )
}

/// The orientations the app takes, on iPhones and on iPads. An iPad app
/// limited to some must also ask for the whole screen (iPads otherwise
/// require every orientation, for split view). `UIRequiresFullScreen` is
/// deprecated since iPadOS 26 and ignored by apps built with the iOS 27
/// SDK, whose windows iPads resize anyway (TN3192): the app then gets
/// `on_resize` with the new size.
fn orientations(orientation: Orientation) -> String {
    let list = |key: &str, names: &[&str]| -> String {
        let items: String = names
            .iter()
            .map(|name| format!("        <string>UIInterfaceOrientation{name}</string>\n"))
            .collect();
        format!("    <key>{key}</key>\n    <array>\n{items}    </array>\n")
    };
    match orientation {
        Orientation::Any => {
            list(
                "UISupportedInterfaceOrientations",
                &["Portrait", "LandscapeLeft", "LandscapeRight"],
            ) + &list(
                "UISupportedInterfaceOrientations~ipad",
                &[
                    "Portrait",
                    "PortraitUpsideDown",
                    "LandscapeLeft",
                    "LandscapeRight",
                ],
            )
        }
        Orientation::Portrait => {
            list("UISupportedInterfaceOrientations", &["Portrait"])
                + &list(
                    "UISupportedInterfaceOrientations~ipad",
                    &["Portrait", "PortraitUpsideDown"],
                )
                + "    <key>UIRequiresFullScreen</key><true/>\n"
        }
        Orientation::Landscape => {
            let sides = ["LandscapeLeft", "LandscapeRight"];
            list("UISupportedInterfaceOrientations", &sides)
                + &list("UISupportedInterfaceOrientations~ipad", &sides)
                + "    <key>UIRequiresFullScreen</key><true/>\n"
        }
    }
}

/// The version of a framework as App Store Connect takes it: at most three
/// numbers (ITMS-90060), so wgpu-native's `29.0.1.1` is `29.0.1`.
fn framework_version(version: &str) -> String {
    version.split('.').take(3).collect::<Vec<_>>().join(".")
}

/// A framework's `Info.plist`.
fn framework_plist(executable: &str, id: &str, platform: Platform) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>{executable}</string>
    <key>CFBundleIdentifier</key><string>{id}</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>{executable}</string>
    <key>CFBundlePackageType</key><string>FMWK</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{version}</string>
    <key>CFBundleSupportedPlatforms</key><array><string>{platform}</string></array>
    <key>MinimumOSVersion</key><string>{MINIMUM_VERSION}</string>
</dict>
</plist>
"#,
        version = framework_version(WGPU_VERSION),
        platform = supported_platform(platform),
    )
}

/// Whether `id` can be a bundle id: letters, digits, `-` and `.`.
pub fn is_bundle_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '.'
        })
}

/// The icon set's `Contents.json`: the icon, and its versions for a dark and
/// a tinted home screen, those there are.
fn icon_set(dark: bool, tinted: bool) -> String {
    let image = |file: &str, look: &str| {
        let appearances = if look.is_empty() {
            String::new()
        } else {
            format!(r#""appearances":[{{"appearance":"luminosity","value":"{look}"}}],"#)
        };
        format!(
            r#"{{{appearances}"filename":"{file}","idiom":"universal","platform":"ios","size":"1024x1024"}}"#
        )
    };
    let mut images = vec![image("icon.png", "")];
    if dark {
        images.push(image("dark.png", "dark"));
    }
    if tinted {
        images.push(image("tinted.png", "tinted"));
    }
    format!(
        r#"{{"images":[{}],"info":{{"author":"dst","version":1}}}}"#,
        images.join(",")
    )
}

/// The icon: an asset catalog with its 1024-pixel images, compiled by
/// `actool` into the app (`Assets.car` and the icon files), its keys
/// merged into the app's `Info.plist`.
fn compile_icon(icon: &[u8], request: &Request, app: &Path, work: &Path) -> Result<(), String> {
    let set = work.join("Assets.xcassets").join("AppIcon.appiconset");
    std::fs::create_dir_all(&set).map_err(|error| format!("cannot write {error}"))?;
    for (name, bytes) in [
        ("icon.png", Some(icon)),
        ("dark.png", request.icon_dark),
        ("tinted.png", request.icon_tinted),
    ] {
        if let Some(bytes) = bytes {
            std::fs::write(set.join(name), bytes).map_err(|error| error.to_string())?;
        }
    }
    std::fs::write(
        set.join("Contents.json"),
        icon_set(request.icon_dark.is_some(), request.icon_tinted.is_some()),
    )
    .map_err(|error| error.to_string())?;
    std::fs::write(
        work.join("Assets.xcassets").join("Contents.json"),
        r#"{"info":{"author":"dst","version":1}}"#,
    )
    .map_err(|error| error.to_string())?;
    let partial = work.join("icon.plist");
    run(
        Command::new("xcrun")
            .arg("actool")
            .arg(work.join("Assets.xcassets"))
            .arg("--compile")
            .arg(app)
            .args(["--platform", request.platform.sdk()])
            .args(["--minimum-deployment-target", MINIMUM_VERSION])
            .args(["--app-icon", "AppIcon"])
            .args(["--target-device", "iphone", "--target-device", "ipad"])
            .arg("--output-partial-info-plist")
            .arg(&partial)
            .arg("--output-format")
            .arg("human-readable-text"),
        "actool",
    )?;
    run(
        Command::new("/usr/libexec/PlistBuddy")
            .arg("-c")
            .arg(format!("Merge {}", partial.display()))
            .arg(app.join("Info.plist")),
        "PlistBuddy",
    )
}

/// The entitlements the profile grants (its `Entitlements` dictionary),
/// which the app is signed with.
fn entitlements(profile: &Path, id: &str, work: &Path) -> Result<PathBuf, String> {
    let decoded = work.join("profile.plist");
    let output = Command::new("security")
        .args(["cms", "-D", "-i"])
        .arg(profile)
        .output()
        .map_err(|error| format!("cannot run security: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{} is not a provisioning profile",
            profile.display()
        ));
    }
    std::fs::write(&decoded, &output.stdout).map_err(|error| error.to_string())?;
    let output = Command::new("/usr/libexec/PlistBuddy")
        .args(["-x", "-c", "Print :Entitlements"])
        .arg(&decoded)
        .output()
        .map_err(|error| format!("cannot run PlistBuddy: {error}"))?;
    if !output.status.success() {
        return Err(format!("{} has no entitlements", profile.display()));
    }
    let file = work.join("entitlements.plist");
    std::fs::write(&file, &output.stdout).map_err(|error| error.to_string())?;
    // A wildcard profile (Xcode's "iOS Team Provisioning Profile: *", the
    // one a free Personal Team gets) grants `TEAMID.*`: the app is signed
    // with its own id in its place, as Xcode does, else iOS refuses it.
    let granted = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :application-identifier"])
        .arg(&file)
        .output()
        .map_err(|error| format!("cannot run PlistBuddy: {error}"))?;
    if let Some(own) = app_identifier(String::from_utf8_lossy(&granted.stdout).trim(), id) {
        run(
            Command::new("/usr/libexec/PlistBuddy")
                .arg("-c")
                .arg(format!("Set :application-identifier {own}"))
                .arg(&file),
            "PlistBuddy",
        )?;
    }
    Ok(file)
}

/// When the profile allows push notifications (its `aps-environment`,
/// `development` or `production`): the environment in Info.plist as
/// DestrierPushEnvironment, which the runtime puts in the app's tokens (so
/// the `push` module picks Apple's server for it), and the background mode
/// of notifications that show nothing (`remote-notification`), which wake
/// the app for `on_push`.
fn allow_push(entitlements: &Path, info: &Path) -> Result<(), String> {
    let granted = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :aps-environment"])
        .arg(entitlements)
        .output()
        .map_err(|error| format!("cannot run PlistBuddy: {error}"))?;
    let environment = String::from_utf8_lossy(&granted.stdout).trim().to_string();
    if !granted.status.success() || environment.is_empty() {
        return Ok(());
    }
    for command in [
        format!("Add :DestrierPushEnvironment string {environment}"),
        "Add :UIBackgroundModes array".to_string(),
        "Add :UIBackgroundModes:0 string remote-notification".to_string(),
    ] {
        run(
            Command::new("/usr/libexec/PlistBuddy")
                .arg("-c")
                .arg(command)
                .arg(info),
            "PlistBuddy",
        )?;
    }
    Ok(())
}

/// The app's `application-identifier` when the profile grants a wildcard
/// (`AB12CD34EF.*`, or `AB12CD34EF.com.example.*`): the team's prefix and
/// the app's id. `None` when it names one app already.
fn app_identifier(granted: &str, id: &str) -> Option<String> {
    let prefix = granted.strip_suffix('*')?;
    let (team, rest) = prefix.split_once('.')?;
    id.starts_with(rest).then(|| format!("{team}.{id}"))
}

/// Signs `path` with `identity` (`-` signs ad hoc).
fn codesign(path: &Path, identity: &str, entitlements: Option<&Path>) -> Result<(), String> {
    let mut command = Command::new("codesign");
    command.args(["--force", "--sign", identity]);
    if identity == "-" {
        command.arg("--timestamp=none");
    }
    if let Some(entitlements) = entitlements {
        command.arg("--entitlements").arg(entitlements);
    }
    run(command.arg(path), "codesign")
}

/// `Payload/<Name>.app`, zipped: what TestFlight, the App Store and
/// devices take.
fn pack_ipa(app: &Path, ipa: &Path, work: &Path) -> Result<(), String> {
    let payload = work.join("ipa").join("Payload");
    std::fs::create_dir_all(&payload).map_err(|error| format!("cannot write {error}"))?;
    let name = app.file_name().ok_or("the app has no name")?;
    copy_tree(app, &payload.join(name))?;
    let _ = std::fs::remove_file(ipa);
    let ipa = std::path::absolute(ipa).map_err(|error| error.to_string())?;
    run(
        Command::new("zip")
            .args(["-qry"])
            .arg(&ipa)
            .arg("Payload")
            .current_dir(work.join("ipa")),
        "zip",
    )
}

/// Copies a folder as it is (links and signatures kept): `ditto`.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    run(Command::new("ditto").arg(from).arg(to), "ditto")
}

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

/// SDL3 and wgpu-native for iOS: in the folder DESTRIER_IOS_LIBRARIES
/// names, else downloaded into the cache.
struct Libraries {
    folder: PathBuf,
    given: bool,
}

impl Libraries {
    fn find() -> Result<Libraries, String> {
        if let Some(folder) = std::env::var_os("DESTRIER_IOS_LIBRARIES") {
            return Ok(Libraries {
                folder: PathBuf::from(folder),
                given: true,
            });
        }
        let folder = crate::driver::user_cache_folder()
            .ok_or("no cache folder for iOS's libraries (set DESTRIER_IOS_LIBRARIES)")?
            .join("ios");
        std::fs::create_dir_all(&folder).map_err(|error| format!("cannot write {error}"))?;
        Ok(Libraries {
            folder,
            given: false,
        })
    }

    /// `SDL3.xcframework`, copied out of SDL's disk image once.
    fn xcframework(&self) -> Result<PathBuf, String> {
        let kept = self
            .folder
            .join(format!("sdl-{SDL_VERSION}"))
            .join("SDL3.xcframework");
        if kept.is_dir() {
            return Ok(kept);
        }
        if self.given {
            return Err(format!("{} is missing", kept.display()));
        }
        let image = self.download(SDL_URL, SDL_SHA256, "SDL3 for iOS")?;
        let mount = self.folder.join(format!("mount-{}", std::process::id()));
        std::fs::create_dir_all(&mount).map_err(|error| format!("cannot write {error}"))?;
        run(
            Command::new("hdiutil")
                .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
                .arg(&mount)
                .arg(&image),
            "hdiutil attach",
        )?;
        let found = find_named(&mount, "SDL3.xcframework", 3);
        let copied = match &found {
            Some(found) => copy_tree(found, &kept),
            None => Err("SDL's disk image holds no SDL3.xcframework".to_string()),
        };
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet"])
            .arg(&mount)
            .status();
        let _ = std::fs::remove_dir(&mount);
        let _ = std::fs::remove_file(&image);
        copied?;
        Ok(kept)
    }

    /// The SDL3 framework for `platform`: the `.xcframework`'s slice for
    /// iOS devices (`ios-arm64`) or the simulator (`…-simulator`).
    fn sdl(&self, platform: Platform) -> Result<PathBuf, String> {
        let xcframework = self.xcframework()?;
        let slices = std::fs::read_dir(&xcframework).map_err(|error| error.to_string())?;
        for slice in slices.filter_map(Result::ok) {
            let name = slice.file_name().to_string_lossy().into_owned();
            let simulator = name.ends_with("-simulator");
            if name.starts_with("ios-")
                && name.contains("arm64")
                && simulator == (platform == Platform::Simulator)
            {
                let framework = slice.path().join("SDL3.framework");
                if framework.is_dir() {
                    return Ok(framework);
                }
            }
        }
        Err(format!(
            "{} has no SDL3 framework for {}",
            xcframework.display(),
            platform.target()
        ))
    }

    /// wgpu-native's library for `platform`.
    fn wgpu(&self, platform: Platform) -> Result<PathBuf, String> {
        let unpacked = self
            .folder
            .join(format!("wgpu-{WGPU_VERSION}-{}", platform.target()));
        let library = unpacked.join("lib").join("libwgpu_native.dylib");
        if library.is_file() {
            return Ok(library);
        }
        if self.given {
            return Err(format!("{} is missing", library.display()));
        }
        let (url, sha256) = wgpu_download(platform);
        let zip = self.download(url, sha256, "wgpu-native for iOS")?;
        std::fs::create_dir_all(&unpacked).map_err(|error| format!("cannot write {error}"))?;
        run(
            Command::new("unzip")
                .args(["-q", "-o"])
                .arg(&zip)
                .arg("-d")
                .arg(&unpacked),
            "unzip",
        )?;
        let _ = std::fs::remove_file(&zip);
        Ok(library)
    }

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

/// The first folder named `name` under `folder`, `depth` levels down at most.
fn find_named(folder: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let entries = std::fs::read_dir(folder).ok()?;
    let mut inner = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if entry.file_name() == name {
            return Some(path);
        }
        if path.is_dir() {
            inner.push(path);
        }
    }
    if depth == 0 {
        return None;
    }
    inner
        .iter()
        .find_map(|path| find_named(path, name, depth - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_profiles() {
        assert_eq!(
            app_identifier("AB12CD34EF.*", "com.example.tasks").as_deref(),
            Some("AB12CD34EF.com.example.tasks")
        );
        assert_eq!(
            app_identifier("AB12CD34EF.com.example.*", "com.example.tasks").as_deref(),
            Some("AB12CD34EF.com.example.tasks")
        );
        assert_eq!(
            app_identifier("AB12CD34EF.org.other.*", "com.example.tasks"),
            None
        );
        assert_eq!(
            app_identifier("AB12CD34EF.com.example.tasks", "com.example.tasks"),
            None
        );
    }

    #[test]
    fn the_icon_set_lists_the_dark_and_tinted_icons_given() {
        assert_eq!(
            icon_set(false, false),
            r#"{"images":[{"filename":"icon.png","idiom":"universal","platform":"ios","size":"1024x1024"}],"info":{"author":"dst","version":1}}"#
        );
        let both = icon_set(true, true);
        assert!(both.contains(
            r#"{"appearances":[{"appearance":"luminosity","value":"dark"}],"filename":"dark.png","#
        ));
        assert!(both.contains(r#"{"appearances":[{"appearance":"luminosity","value":"tinted"}],"filename":"tinted.png","#));
    }

    #[test]
    fn bundle_ids() {
        assert!(is_bundle_id("com.example.tasks"));
        assert!(is_bundle_id("org.destrier.spinning-cube"));
        assert!(!is_bundle_id("com.example.spinning_cube"));
        assert!(!is_bundle_id("com..example"));
        assert!(!is_bundle_id(""));
    }

    #[test]
    fn the_info_plist_names_the_program_and_the_simulator() {
        let request = Request {
            source: Path::new("cube.dst"),
            folder: Path::new("."),
            stem: "cube",
            name: "Spinning <Cube>",
            id: "org.destrier.cube",
            version: "1.2.0",
            icon: None,
            icon_dark: None,
            icon_tinted: None,
            platform: Platform::Simulator,
            signing: None,
            orientation: Orientation::Any,
            build: None,
            uses_encryption: None,
            privacy_manifest: None,
            reasons: crate::phone::Reasons::default(),
        };
        let plist = info_plist(&request, None);
        assert!(plist.contains("<key>CFBundleExecutable</key><string>cube</string>"));
        assert!(plist.contains("<string>Spinning &lt;Cube&gt;</string>"));
        assert!(plist.contains("<string>iPhoneSimulator</string>"));
        assert!(plist.contains("<key>MinimumOSVersion</key><string>15.0</string>"));
        // The scene life cycle (iOS 27 SDK) and a launch screen.
        assert!(plist.contains("<key>UIApplicationSceneManifest</key>"));
        assert!(plist.contains("<key>UIApplicationSupportsMultipleScenes</key><false/>"));
        assert!(plist.contains("<key>UILaunchScreen</key><dict/>"));
        assert!(plist.contains("UIInterfaceOrientationLandscapeLeft"));
        assert!(!plist.contains("UIRequiresFullScreen"));
        assert!(plist.contains("<key>CFBundleVersion</key><string>1.2.0</string>"));
        assert!(!plist.contains("ITSAppUsesNonExemptEncryption"));
        assert!(!plist.contains("DTXcode"));
    }

    #[test]
    fn an_app_store_upload_has_a_build_number_xcode_keys_and_an_encryption_answer() {
        let request = Request {
            source: Path::new("book.dst"),
            folder: Path::new("."),
            stem: "book",
            name: "Book",
            id: "org.destrier.book",
            version: "1.4.0",
            icon: None,
            icon_dark: None,
            icon_tinted: None,
            platform: Platform::Device,
            signing: None,
            orientation: Orientation::Any,
            build: Some("42"),
            uses_encryption: Some(false),
            privacy_manifest: None,
            reasons: crate::phone::Reasons::default(),
        };
        let toolchain = Toolchain {
            platform: "iphoneos".to_string(),
            sdk_version: "26.2".to_string(),
            sdk_build: "23C53".to_string(),
            xcode_version: "26.2".to_string(),
            xcode_build: "17C52".to_string(),
            machine_build: "25C56".to_string(),
        };
        let plist = info_plist(&request, Some(&toolchain));
        assert!(plist.contains("<key>CFBundleShortVersionString</key><string>1.4.0</string>"));
        assert!(plist.contains("<key>CFBundleVersion</key><string>42</string>"));
        assert!(plist.contains("<key>ITSAppUsesNonExemptEncryption</key><false/>"));
        assert!(plist.contains("<key>DTPlatformName</key><string>iphoneos</string>"));
        assert!(plist.contains("<key>DTPlatformVersion</key><string>26.2</string>"));
        assert!(plist.contains("<key>DTPlatformBuild</key><string>23C53</string>"));
        assert!(plist.contains("<key>DTSDKName</key><string>iphoneos26.2</string>"));
        assert!(plist.contains("<key>DTSDKBuild</key><string>23C53</string>"));
        assert!(plist.contains("<key>DTXcode</key><string>2620</string>"));
        assert!(plist.contains("<key>DTXcodeBuild</key><string>17C52</string>"));
        assert!(plist.contains("<key>BuildMachineOSBuild</key><string>25C56</string>"));
        assert!(
            plist.contains(
                "<key>DTCompiler</key><string>com.apple.compilers.llvm.clang.1_0</string>"
            )
        );
    }

    #[test]
    fn a_simulator_app_is_linked_with_its_application_identifier() {
        let plist = simulated_entitlements("org.example.a&b");
        assert!(
            plist.contains(
                "<key>application-identifier</key>\n\t<string>org.example.a&amp;b</string>"
            )
        );
        assert!(plist.contains("<key>keychain-access-groups</key>"));
    }

    #[test]
    fn the_privacy_manifest_gives_a_reason_for_each_api_the_binary_calls() {
        // What a Mach-O string table holds: imported symbols, NUL-separated.
        let binary =
            b"\xcf\xfa\xed\xfe\0_fstat\0_mach_absolute_time\0_OBJC_CLASS_$_NSUserDefaults\0";
        let manifest = privacy_manifest(binary);
        assert!(manifest.contains("<key>NSPrivacyTracking</key><false/>"));
        assert!(manifest.contains("<key>NSPrivacyCollectedDataTypes</key><array/>"));
        assert!(manifest.contains("NSPrivacyAccessedAPICategoryFileTimestamp"));
        assert!(manifest.contains("<string>C617.1</string>"));
        assert!(manifest.contains("NSPrivacyAccessedAPICategorySystemBootTime"));
        assert!(manifest.contains("<string>35F9.1</string>"));
        assert!(manifest.contains("NSPrivacyAccessedAPICategoryUserDefaults"));
        assert!(!manifest.contains("DiskSpace"));
        // A longer name holding a shorter one is not that one.
        let manifest = privacy_manifest(b"\0_fstatfs\0_my_stat\0");
        assert!(manifest.contains("NSPrivacyAccessedAPICategoryDiskSpace"));
        assert!(!manifest.contains("FileTimestamp"));
        let manifest = privacy_manifest(b"\0_open\0");
        assert!(!manifest.contains("NSPrivacyAccessedAPIType<"));
    }

    #[test]
    fn a_framework_has_a_version_of_three_numbers() {
        assert_eq!(framework_version("29.0.1.1"), "29.0.1");
        assert_eq!(framework_version("3.4"), "3.4");
        let plist = framework_plist("wgpu_native", "org.destrier.wgpu-native", Platform::Device);
        for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
            let (_, rest) = plist
                .split_once(&format!("<key>{key}</key><string>"))
                .unwrap();
            let (version, _) = rest.split_once('<').unwrap();
            assert!(is_build_number(version), "{key} is {version}");
        }
    }

    #[test]
    fn xcode_versions_and_build_numbers() {
        assert_eq!(
            xcode_versions("Xcode 26.2\nBuild version 17C52\n"),
            Some(("26.2".to_string(), "17C52".to_string()))
        );
        assert_eq!(xcode_versions("nothing"), None);
        assert_eq!(xcode_number("26.2"), "2620");
        assert_eq!(xcode_number("16.4.1"), "1641");
        assert_eq!(xcode_number("26"), "2600");
        assert_eq!(xcode_number("9.4"), "0940");
        assert!(is_build_number("42"));
        assert!(is_build_number("1.4.2"));
        assert!(!is_build_number("1.4.2.7"));
        assert!(!is_build_number("1.x"));
        assert!(!is_build_number(""));
        assert!(!is_build_number("1..2"));
    }

    #[test]
    fn a_portrait_app_stays_upright() {
        let request = Request {
            source: Path::new("book.dst"),
            folder: Path::new("."),
            stem: "book",
            name: "Book",
            id: "org.destrier.book",
            version: "1.0.0",
            icon: None,
            icon_dark: None,
            icon_tinted: None,
            platform: Platform::Device,
            signing: None,
            orientation: Orientation::Portrait,
            build: None,
            uses_encryption: None,
            privacy_manifest: None,
            reasons: crate::phone::Reasons::default(),
        };
        let plist = info_plist(&request, None);
        assert!(plist.contains("<string>UIInterfaceOrientationPortrait</string>"));
        assert!(!plist.contains("Landscape"));
        assert!(plist.contains("<key>UIRequiresFullScreen</key><true/>"));
        assert!(!plist.contains("NSLocationWhenInUseUsageDescription"));
        // SDL3 names these two, so every app says it does not use them.
        assert!(plist.contains(
            "<key>NSCameraUsageDescription</key><string>This app does not use the camera.</string>"
        ));
        assert!(plist.contains(
            "<key>NSBluetoothAlwaysUsageDescription</key><string>This app does not use Bluetooth.</string>"
        ));
        assert!(!plist.contains("DestrierUsesCamera"));
        assert!(!plist.contains("NSMicrophoneUsageDescription"));
        let asking = info_plist(
            &Request {
                reasons: crate::phone::Reasons {
                    location: Some("Shows shops near you".to_string()),
                    camera: Some("Photos of your <receipts>".to_string()),
                    microphone: Some("Records your memos".to_string()),
                },
                ..request
            },
            None,
        );
        assert!(asking.contains(
            "<key>NSLocationWhenInUseUsageDescription</key><string>Shows shops near you</string>"
        ));
        assert!(asking.contains(
            "<key>NSCameraUsageDescription</key><string>Photos of your &lt;receipts&gt;</string>"
        ));
        assert_eq!(asking.matches("NSCameraUsageDescription").count(), 1);
        assert!(asking.contains("<key>DestrierUsesCamera</key><true/>"));
    }
}
