//! `dst bundle --target android app.dst`: an Android app.
//!
//! The program is built once per processor (`arm64-v8a` for phones,
//! `x86_64` for the emulator) as the library `libmain.so`, which SDL's
//! Android activity loads beside SDL3 and wgpu-native and starts (runtime.c,
//! DESTRIER_ANDROID_APP): Destrier's own (runtime/android, which adds the
//! back button, the last save before the app pauses, and notifications)
//! over SDL's (`org.libsdl.app.SDLActivity`). The bundle is made with the
//! JDK's `javac` and the Android SDK's own tools: `aapt2` for the manifest
//! and the icon, `d8` for the Java classes, `zipalign`, and `apksigner` (an
//! APK) or `jarsigner` with `bundletool` (an Android App Bundle for Google
//! Play).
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
use crate::phone::Orientation;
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
    /// The layers of an adaptive launcher icon (`[bundle.android]`'s
    /// `icon_background`, `icon_foreground`, `icon_monochrome`); without
    /// them, one is made from `icon`.
    pub adaptive: Option<AdaptiveIcon>,
    /// The processors built for: both unless narrowed (`--abi`).
    pub abis: Vec<Abi>,
    /// Also an Android App Bundle (`.aab`) for Google Play.
    pub app_bundle: bool,
    pub signing: Option<Signing>,
    /// The orientations the app takes when the phone turns.
    pub orientation: Orientation,
    /// Why it asks for the phone's features (`location_reason`...).
    pub reasons: crate::phone::Reasons,
    /// The app's Firebase project (`google_services` in
    /// `[bundle.android]`): with it, the app gets push notifications through
    /// Firebase Cloud Messaging, and Firebase's libraries are in it.
    pub firebase: Option<Firebase>,
}

/// What the app's Firebase library reads to start: the values of its
/// `google-services.json` for the app's id, which Google's Gradle plugin
/// gives Android apps as string resources.
#[derive(Clone, Debug, PartialEq)]
pub struct Firebase {
    /// `mobilesdk_app_id`: `1:<number>:android:<hex>`.
    pub app_id: String,
    /// `project_number`, the sender of the app's messages.
    pub sender: String,
    pub api_key: String,
    pub project_id: String,
    pub storage_bucket: Option<String>,
}

/// The Firebase settings of `google-services.json` (its text) for the app
/// whose id is `id`.
pub fn firebase_of(json: &str, id: &str) -> Result<Firebase, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|error| format!("not JSON: {error}"))?;
    let info = &value["project_info"];
    let text = |value: &serde_json::Value| value.as_str().map(str::to_string);
    let clients = value["client"].as_array().cloned().unwrap_or_default();
    let client = clients
        .iter()
        .find(|client| client["client_info"]["android_client_info"]["package_name"] == id)
        .ok_or_else(|| {
            format!(
                "it has no Android app `{id}`: add the app to the Firebase project with this                  package name, and download the file again"
            )
        })?;
    let missing = |what: &str| format!("it has no {what}");
    Ok(Firebase {
        app_id: text(&client["client_info"]["mobilesdk_app_id"])
            .ok_or_else(|| missing("mobilesdk_app_id"))?,
        sender: text(&info["project_number"]).ok_or_else(|| missing("project_number"))?,
        api_key: client["api_key"]
            .as_array()
            .and_then(|keys| keys.first())
            .and_then(|key| text(&key["current_key"]))
            .ok_or_else(|| missing("api_key"))?,
        project_id: text(&info["project_id"]).ok_or_else(|| missing("project_id"))?,
        storage_bucket: text(&info["storage_bucket"]),
    })
}

/// An adaptive launcher icon (Android 8 and later): a foreground over a
/// background, 108 dp square, which the launcher cuts to its own shape
/// (the inner 66 dp circle always shows), and a one-color layer for themed
/// icons (Android 13 and later).
#[derive(Clone, Debug)]
pub struct AdaptiveIcon {
    pub background: IconLayer,
    /// A PNG.
    pub foreground: Vec<u8>,
    /// A PNG, its shape in any color on transparent.
    pub monochrome: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IconLayer {
    /// `#RRGGBB`.
    Color(String),
    /// A PNG.
    Image(Vec<u8>),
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
const TARGET_SDK: u32 = 36;

/// Firebase Cloud Messaging for Android and the libraries it needs, as
/// Gradle would resolve them, with their SHA-256: downloaded into the cache
/// for apps with push notifications.
const FIREBASE_VERSION: &str = "26.0.3";
const FIREBASE_LIBRARIES: [(&str, &str); 63] = [
    (
        "https://dl.google.com/android/maven2/androidx/activity/activity/1.0.0/activity-1.0.0.aar",
        "d1bc9842455c2e534415d88c44df4d52413b478db9093a1ba36324f705f44c3d",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/annotation/annotation-experimental/1.3.0/annotation-experimental-1.3.0.aar",
        "abfd29c8556e5bd0325a9f769ab9e9d154ff4a5515c476cdd5a2a8285b1b19dc",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/annotation/annotation-jvm/1.8.1/annotation-jvm-1.8.1.jar",
        "9aab326d9492800991854360ac248f493ce7f7c3183519309b78ace9e240f6f6",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/arch/core/core-common/2.1.0/core-common-2.1.0.jar",
        "fe1237bf029d063e7f29fe39aeaf73ef74c8b0a3658486fc29d3c54326653889",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/arch/core/core-runtime/2.1.0/core-runtime-2.1.0.aar",
        "dd77615bd3dd275afb11b62df25bae46b10b4a117cd37943af45bdcbf8755852",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/collection/collection/1.1.0/collection-1.1.0.jar",
        "632a0e5407461de774409352940e292a291037724207a787820c77daf7d33b72",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/concurrent/concurrent-futures/1.1.0/concurrent-futures-1.1.0.jar",
        "0ce067c514a0d1049d1bebdf709e344ed3266fe9744275682937cdcb13334e9e",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/core/core/1.9.0/core-1.9.0.aar",
        "8bda3ee3a88887d54f6679fb6b6cd788629f73234ac91c8bbed924e721ec85b8",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/customview/customview/1.0.0/customview-1.0.0.aar",
        "20e5b8f6526a34595a604f56718da81167c0b40a7a94a57daa355663f2594df2",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-android/1.1.7/datastore-android-1.1.7.aar",
        "26c12c6417e7e4cfd36386aa8cc2b9839fe87a6792f820805827bde4d27f9e6e",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-core-android/1.1.7/datastore-core-android-1.1.7.aar",
        "adca1d7cde73406fcca2a0eeabac63459adc9d1fe201b79ba08711fa2e331984",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-core-okio-jvm/1.1.7/datastore-core-okio-jvm-1.1.7.jar",
        "291506b4fce398249793e327207635bd4df25181d9539808d7181a4abd0875f5",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-preferences-android/1.1.7/datastore-preferences-android-1.1.7.aar",
        "1b3d703abc765b60517334b04c5b520e6e25168a2f2d73d5b0cd975d20054f8d",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-preferences-core-jvm/1.1.7/datastore-preferences-core-jvm-1.1.7.jar",
        "8817e03c8856d8cb530723abaaf3a588c18e7a12af8fb7a393fceef06e026d53",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-preferences-external-protobuf/1.1.7/datastore-preferences-external-protobuf-1.1.7.jar",
        "fcb3f373cf743426c85ebb0d3cc644aefaf26f39b7fa55bb90238d41b689eca7",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/datastore/datastore-preferences-proto/1.1.7/datastore-preferences-proto-1.1.7.jar",
        "63686a612f39b8ca603bebe3376d55fb6c9ee28a4a5173efa49c89cbcca8a127",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/documentfile/documentfile/1.0.0/documentfile-1.0.0.aar",
        "865a061ef2fad16522f8433536b8d47208c46ff7c7745197dfa1eeb481869487",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/fragment/fragment/1.1.0/fragment-1.1.0.aar",
        "a14c8b8f2153f128e800fbd266a6beab1c283982a29ec570d2cc05d307d81496",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/legacy/legacy-support-core-utils/1.0.0/legacy-support-core-utils-1.0.0.aar",
        "a7edcf01d5b52b3034073027bc4775b78a4764bb6202bb91d61c829add8dd1c7",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/lifecycle/lifecycle-common/2.3.1/lifecycle-common-2.3.1.jar",
        "15848fb56db32f4c7cdc72b324003183d52a4884d6bf09be708ac7f587d139b5",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/lifecycle/lifecycle-livedata/2.0.0/lifecycle-livedata-2.0.0.aar",
        "c82609ced8c498f0a701a30fb6771bb7480860daee84d82e0a81ee86edf7ba39",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/lifecycle/lifecycle-livedata-core/2.0.0/lifecycle-livedata-core-2.0.0.aar",
        "fde334ec7e22744c0f5bfe7caf1a84c9d717327044400577bdf9bd921ec4f7bc",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/lifecycle/lifecycle-runtime/2.3.1/lifecycle-runtime-2.3.1.aar",
        "dd294f4a689c71ff877fd41f3b67a3a62f7760d44ce420e6130f1fc3569d8f00",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/lifecycle/lifecycle-viewmodel/2.1.0/lifecycle-viewmodel-2.1.0.aar",
        "ba55fb7ac1b2828d5327cda8acf7085d990b2b4c43ef336caa67686249b8523d",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/loader/loader/1.0.0/loader-1.0.0.aar",
        "11f735cb3b55c458d470bed9e25254375b518b4b1bad6926783a7026db0f5025",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/localbroadcastmanager/localbroadcastmanager/1.0.0/localbroadcastmanager-1.0.0.aar",
        "e71c328ceef5c4a7d76f2d86df1b65d65fe2acf868b1a4efd84a3f34336186d8",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/print/print/1.0.0/print-1.0.0.aar",
        "1d5c7f3135a1bba661fc373fd72e11eb0a4adbb3396787826dd8e4190d5d9edd",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/savedstate/savedstate/1.0.0/savedstate-1.0.0.aar",
        "2510a5619c37579c9ce1a04574faaf323cd0ffe2fc4e20fa8f8f01e5bb402e83",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/versionedparcelable/versionedparcelable/1.1.1/versionedparcelable-1.1.1.aar",
        "57e8d93260d18d5b9007c9eed3c64ad159de90c8609ebfc74a347cbd514535a4",
    ),
    (
        "https://dl.google.com/android/maven2/androidx/viewpager/viewpager/1.0.0/viewpager-1.0.0.aar",
        "147af4e14a1984010d8f155e5e19d781f03c1d70dfed02a8e0d18428b8fc8682",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/datatransport/transport-api/5.0.0/transport-api-5.0.0.aar",
        "a42703ad653154bbf365731b91bce5e9313d75ebdc626f1f33d5be0393cf4124",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/datatransport/transport-backend-cct/5.0.0/transport-backend-cct-5.0.0.aar",
        "0213d2ad87cc1e3b717f6502681fe9c43273a5d9bb5353a5a21c8df404e32d37",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/datatransport/transport-runtime/5.0.0/transport-runtime-5.0.0.aar",
        "88f7db549974ddb062d039c909d60955ae8f39c3b54d0fa97021274a948dad1c",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/gms/play-services-base/18.9.0/play-services-base-18.9.0.aar",
        "a071d2f2b09a81182db7b10fe62f5ce24ec8646529400ff1423f9be1178c2cb5",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/gms/play-services-basement/18.10.0/play-services-basement-18.10.0.aar",
        "859963500c141053043e6b02ff3065609184078d8c72799f4d162058be52fff8",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/gms/play-services-cloud-messaging/17.4.0/play-services-cloud-messaging-17.4.0.aar",
        "c525314ab50fb6bb915da1dab99ea71b45fdb2aeb5ea6b857e7b9562ebbb8c85",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/gms/play-services-stats/17.0.2/play-services-stats-17.0.2.aar",
        "dd4314a53f49a378ec146103d36232b96c75454d29526336ccbdf132941764d3",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/android/gms/play-services-tasks/18.4.1/play-services-tasks-18.4.1.aar",
        "e8e3a012e50209f80ce2d988ad3b31927d20fee155d0b6538859bc0d903673d2",
    ),
    (
        "https://repo1.maven.org/maven2/com/google/errorprone/error_prone_annotations/2.26.0/error_prone_annotations-2.26.0.jar",
        "53cdfc0beb2d766fe03b78f0b11d020554cd419879d20380c38fa1dcf2ba1b50",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-annotations/18.0.0/firebase-annotations-18.0.0.jar",
        "cdb20e14f4f77463f6bb6d339cf95efe132a4196eb9592bf3c4dc83856e2670d",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-common/23.0.0/firebase-common-23.0.0.aar",
        "f8595dd404aa37bb4a92824ffd7b0325428432079ce4908ea3f97af1c6b33f0f",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-components/20.0.0/firebase-components-20.0.0.aar",
        "1a39e0a88fe34ee4c911cb10da88488c487714692cbdfacac6015ddeffa0029b",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-datatransport/21.0.0/firebase-datatransport-21.0.0.aar",
        "72b3a3265676439b21331477653023274bce4f3fb94d8b32b6d1cb0ad335b2eb",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-encoders/18.0.0/firebase-encoders-18.0.0.jar",
        "2f2badbf47d46a3812084f535ad6df378392c6320376bcb846b98a8351ec0f48",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-encoders-json/19.0.0/firebase-encoders-json-19.0.0.aar",
        "f72d65dfd4a6f3850ac93cacf720433adbe932179884455fa7c5dd5db5a475c4",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-encoders-proto/17.0.0/firebase-encoders-proto-17.0.0.jar",
        "0ca5fbf8ecd57fca9bd31c652e0c308c708bfa7ed5abb5f13ea55f1a23ac426d",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-iid-interop/17.1.0/firebase-iid-interop-17.1.0.aar",
        "0b7c3721c84b62e70415307239ed4a7f998989084bf2833f90b9f5bea3095a05",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-installations/20.0.0/firebase-installations-20.0.0.aar",
        "30b9c50a81e706bbe7fcac0f112a11cb151afd74f339b522631b8fd2b485e82e",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-installations-interop/18.0.0/firebase-installations-interop-18.0.0.aar",
        "fab7f3633204dd1c889a2ea419bfc1937e0e3766aae236a4b9d3c665d59765eb",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-measurement-connector/19.0.0/firebase-measurement-connector-19.0.0.aar",
        "dba74d6bf94647ee397bf7afb2ab07f6fe8d13157e56785fa540a2a13ed82c99",
    ),
    (
        "https://dl.google.com/android/maven2/com/google/firebase/firebase-messaging/26.0.3/firebase-messaging-26.0.3.aar",
        "ba602eaf3086ec20423470d32936899e00ce18ef981bf64c658c7a6c0869a886",
    ),
    (
        "https://repo1.maven.org/maven2/com/google/guava/listenablefuture/1.0/listenablefuture-1.0.jar",
        "e4ad7607e5c0477c6f890ef26a49cb8d1bb4dffb650bab4502afee64644e3069",
    ),
    (
        "https://repo1.maven.org/maven2/com/squareup/okio/okio-jvm/3.4.0/okio-jvm-3.4.0.jar",
        "0139ec7a506dbbd54cad62291b019cb850534be097c8c66c1000d5fbe8edef3e",
    ),
    (
        "https://repo1.maven.org/maven2/javax/inject/javax.inject/1/javax.inject-1.jar",
        "91c77044a50c481636c32d916fd89c9118a72195390452c81065080f957de7ff",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/annotations/23.0.0/annotations-23.0.0.jar",
        "7b0f19724082cbfcbc66e5abea2b9bc92cf08a1ea11e191933ed43801eb3cd05",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlin/kotlin-android-extensions-runtime/1.9.22/kotlin-android-extensions-runtime-1.9.22.jar",
        "f00537c7023e604933f6a9563b1bb3b83e61fbfd2cc3d0e9900d616bab6862a4",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlin/kotlin-parcelize-runtime/1.9.22/kotlin-parcelize-runtime-1.9.22.jar",
        "f0077f35ec828e148ac92d0c6aa141a732b5eb7a4a391679aeefa59fa9a1a5cc",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlin/kotlin-stdlib/2.1.21/kotlin-stdlib-2.1.21.jar",
        "263bdc679e1f62012db7b091796279b6d71cf36f4797a98ff1ace05835f201c8",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlinx/atomicfu-jvm/0.17.0/atomicfu-jvm-0.17.0.jar",
        "adb64a642b142157227b5f5cdb6d1e004d73216df32acba1c6836134835a4b1f",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlinx/kotlinx-coroutines-core-jvm/1.10.2/kotlinx-coroutines-core-jvm-1.10.2.jar",
        "5ca175b38df331fd64155b35cd8cae1251fa9ee369709b36d42e0a288ccce3fd",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlinx/kotlinx-coroutines-play-services/1.10.2/kotlinx-coroutines-play-services-1.10.2.jar",
        "a84469d683cffc4427270b7144c62047d2a71ece703e063a4880c8dcc42caf72",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlinx/kotlinx-serialization-core-jvm/1.6.3/kotlinx-serialization-core-jvm-1.6.3.jar",
        "29c821a8d4e25cbfe4f2ce96cdd4526f61f8f4e69a135f9612a34a81d93b65f1",
    ),
    (
        "https://repo1.maven.org/maven2/org/jetbrains/kotlinx/kotlinx-serialization-protobuf-jvm/1.6.3/kotlinx-serialization-protobuf-jvm-1.6.3.jar",
        "94c6ecb14ef5503db65807caa3cb35bbfa175d1ca83c8ffaba32219f3b992597",
    ),
];

/// Firebase's service for the app's messages (runtime/android), compiled
/// only with Firebase's libraries.
const FIREBASE_SOURCE: (&str, &str) = (
    "DestrierPush.java",
    include_str!("../runtime/android/DestrierPush.java"),
);

/// Destrier's own activity, the receiver of its notifications' alarms, the
/// provider of the files it shares and its secrets, compiled with SDL's
/// classes (runtime/android).
const JAVA_SOURCES: [(&str, &str); 4] = [
    (
        "DestrierActivity.java",
        include_str!("../runtime/android/DestrierActivity.java"),
    ),
    (
        "DestrierAlarms.java",
        include_str!("../runtime/android/DestrierAlarms.java"),
    ),
    (
        "DestrierFiles.java",
        include_str!("../runtime/android/DestrierFiles.java"),
    ),
    (
        "DestrierSecrets.java",
        include_str!("../runtime/android/DestrierSecrets.java"),
    ),
];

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
    // The manifest and the icon, as Android's resources (with Firebase's
    // libraries', whose code reads them through the `R` classes made here).
    let resources = work.join("resources");
    std::fs::create_dir_all(&resources).map_err(|error| format!("cannot write {error}"))?;
    let manifest = work.join("AndroidManifest.xml");
    std::fs::write(&manifest, manifest_text(request)).map_err(|error| error.to_string())?;
    let compiled = compile_resources(sdk, request, work)?;
    let firebase = match request.firebase {
        Some(_) => Some(libraries.firebase(sdk)?),
        None => None,
    };
    let mut made = Vec::new();
    let apk = request.folder.join(format!("{}.apk", request.stem));
    let linked = work.join("linked");
    link_resources(
        sdk,
        &manifest,
        &compiled,
        &linked,
        false,
        firebase.as_ref(),
        work,
    )?;
    // The activity, Destrier's over SDL's, as Android's code (`classes.dex`,
    // more files of it with Firebase).
    match &firebase {
        Some(parts) => libraries.dex_with_firebase(sdk, parts, work, &files)?,
        None => copy(&libraries.dex(sdk)?, &files.join("classes.dex"))?,
    }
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
        link_resources(
            sdk,
            &manifest,
            &compiled,
            &linked,
            true,
            firebase.as_ref(),
            work,
        )?;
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

/// The manifest: the activity, the app's name, id, version, icon and
/// orientation, the network (for `fetch`), Vulkan if the phone has it (wgpu
/// falls back to OpenGL ES otherwise), and the notifications' permission and
/// receiver (`notify_at`; their alarms are set again when the phone starts).
pub fn manifest_text(request: &Request) -> String {
    let code = request
        .version_code
        .unwrap_or_else(|| version_code(request.version));
    let icon = if request.icon.is_some() || request.adaptive.is_some() {
        "\n        android:icon=\"@mipmap/ic_launcher\""
    } else {
        ""
    };
    // From Android 16, phones and tablets of 600 dp and wider ignore it.
    let orientation = match request.orientation {
        Orientation::Any => "",
        Orientation::Portrait => "\n            android:screenOrientation=\"portrait\"",
        Orientation::Landscape => "\n            android:screenOrientation=\"sensorLandscape\"",
    };
    // Location only when the app says why it wants it (Google Play asks
    // apps declaring it to explain): coarse and fine, so the person may
    // allow either.
    // Firebase Cloud Messaging: the permissions, services and receivers its
    // libraries declare (as Gradle would merge their manifests), and the
    // app's own service for its messages (DestrierPush).
    let (push_permissions, push_components) = match request.firebase {
        Some(_) => (
            format!(
                r#"
    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
    <uses-permission android:name="android.permission.WAKE_LOCK" />
    <uses-permission android:name="com.google.android.c2dm.permission.RECEIVE" />
    <permission android:name="{id}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION"
        android:protectionLevel="signature" />
    <uses-permission android:name="{id}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION" />"#,
                id = request.id
            ),
            format!(
                r#"
        <service android:name="org.destrier.app.DestrierPush" android:exported="false">
            <intent-filter>
                <action android:name="com.google.firebase.MESSAGING_EVENT" />
            </intent-filter>
        </service>
        <receiver android:name="com.google.firebase.iid.FirebaseInstanceIdReceiver"
            android:exported="true" android:permission="com.google.android.c2dm.permission.SEND">
            <intent-filter>
                <action android:name="com.google.android.c2dm.intent.RECEIVE" />
            </intent-filter>
            <meta-data android:name="com.google.android.gms.cloudmessaging.FINISHED_AFTER_HANDLED"
                android:value="true" />
        </receiver>
        <service android:name="com.google.firebase.messaging.FirebaseMessagingService"
            android:directBootAware="true" android:exported="false">
            <intent-filter android:priority="-500">
                <action android:name="com.google.firebase.MESSAGING_EVENT" />
            </intent-filter>
        </service>
        <provider android:name="com.google.firebase.provider.FirebaseInitProvider"
            android:authorities="{id}.firebaseinitprovider" android:directBootAware="true"
            android:exported="false" android:initOrder="100" />
        <service android:name="com.google.firebase.components.ComponentDiscoveryService"
            android:directBootAware="true" android:exported="false">
            <meta-data
                android:name="com.google.firebase.components:com.google.firebase.messaging.FirebaseMessagingRegistrar"
                android:value="com.google.firebase.components.ComponentRegistrar" />
            <meta-data
                android:name="com.google.firebase.components:com.google.firebase.installations.FirebaseInstallationsKtxRegistrar"
                android:value="com.google.firebase.components.ComponentRegistrar" />
            <meta-data
                android:name="com.google.firebase.components:com.google.firebase.installations.FirebaseInstallationsRegistrar"
                android:value="com.google.firebase.components.ComponentRegistrar" />
            <meta-data
                android:name="com.google.firebase.components:com.google.firebase.datatransport.TransportRegistrar"
                android:value="com.google.firebase.components.ComponentRegistrar" />
            <meta-data
                android:name="com.google.firebase.components:com.google.firebase.FirebaseCommonKtxRegistrar"
                android:value="com.google.firebase.components.ComponentRegistrar" />
        </service>
        <service android:name="com.google.android.datatransport.runtime.backends.TransportBackendDiscovery"
            android:exported="false">
            <meta-data android:name="backend:com.google.android.datatransport.cct.CctBackendFactory"
                android:value="cct" />
        </service>
        <service
            android:name="com.google.android.datatransport.runtime.scheduling.jobscheduling.JobInfoSchedulerService"
            android:exported="false" android:permission="android.permission.BIND_JOB_SERVICE" />
        <receiver
            android:name="com.google.android.datatransport.runtime.scheduling.jobscheduling.AlarmManagerSchedulerBroadcastReceiver"
            android:exported="false" />
        <activity android:name="com.google.android.gms.common.api.GoogleApiActivity"
            android:theme="@android:style/Theme.Translucent.NoTitleBar" android:exported="false" />
        <meta-data android:name="com.google.android.gms.version"
            android:value="@integer/google_play_services_version" />"#,
                id = request.id
            ),
        ),
        None => (String::new(), String::new()),
    };
    let location = if request.reasons.location.is_some() {
        "\n    <uses-permission android:name=\"android.permission.ACCESS_COARSE_LOCATION\" />\n    \
         <uses-permission android:name=\"android.permission.ACCESS_FINE_LOCATION\" />"
    } else {
        ""
    };
    let microphone = if request.reasons.microphone.is_some() {
        "\n    <uses-permission android:name=\"android.permission.RECORD_AUDIO\" />\n    \
         <uses-feature android:name=\"android.hardware.microphone\" android:required=\"false\" />"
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
    <uses-permission android:name="android.permission.POST_NOTIFICATIONS" />
    <uses-permission android:name="android.permission.RECEIVE_BOOT_COMPLETED" />{location}{microphone}{push_permissions}
    <queries>
        <intent>
            <action android:name="android.media.action.IMAGE_CAPTURE" />
        </intent>
    </queries>
    <application
        android:label="{name}"{icon}
        android:hasCode="true"
        android:extractNativeLibs="false"
        android:hardwareAccelerated="true"
        android:enableOnBackInvokedCallback="true"
        android:theme="@style/DestrierTheme">
        <activity
            android:name="org.destrier.app.DestrierActivity"
            android:exported="true"
            android:label="{name}"
            android:launchMode="singleInstance"
            android:windowSoftInputMode="adjustResize"{orientation}
            android:configChanges="layoutDirection|locale|grammaticalGender|fontScale|fontWeightAdjustment|orientation|uiMode|screenLayout|screenSize|smallestScreenSize|keyboard|keyboardHidden|navigation|assetsPaths">
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
        <receiver android:name="org.destrier.app.DestrierAlarms" android:exported="false">
            <intent-filter>
                <action android:name="android.intent.action.BOOT_COMPLETED" />
                <action android:name="android.intent.action.MY_PACKAGE_REPLACED" />
            </intent-filter>
        </receiver>
        <provider
            android:name="org.destrier.app.DestrierFiles"
            android:authorities="{id}.files"
            android:exported="false"
            android:grantUriPermissions="true" />{push_components}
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

/// The app's theme: the system's, without a title bar. From Android 15
/// the app fills the screen, edge to edge, under the status and navigation
/// bars (Android 16 no longer lets apps of API level 36 opt out): it is told
/// the safe area (`Size.safe`).
const STYLES: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<resources>
    <style name="DestrierTheme" parent="@android:style/Theme.DeviceDefault.NoActionBar" />
</resources>
"#;

/// The resources compiled by aapt2: the theme, and the icon when there is
/// one (see `icon_files`).
fn compile_resources(sdk: &Sdk, request: &Request, work: &Path) -> Result<PathBuf, String> {
    let res = work.join("res");
    let values = res.join("values");
    std::fs::create_dir_all(&values).map_err(|error| format!("cannot write {error}"))?;
    std::fs::write(values.join("styles.xml"), STYLES).map_err(|error| error.to_string())?;
    if let Some(firebase) = &request.firebase {
        std::fs::write(
            values.join("google_services.xml"),
            firebase_values(firebase),
        )
        .map_err(|error| error.to_string())?;
    }
    for (name, bytes) in icon_files(request.icon, request.adaptive.as_ref()) {
        let file = res.join(name);
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(|error| format!("cannot write {error}"))?;
        }
        std::fs::write(file, bytes).map_err(|error| error.to_string())?;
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

/// The string resources Firebase starts from (FirebaseOptions.fromResource).
pub fn firebase_values(firebase: &Firebase) -> String {
    let mut values = vec![
        ("google_app_id", &firebase.app_id),
        ("gcm_defaultSenderId", &firebase.sender),
        ("google_api_key", &firebase.api_key),
        ("google_crash_reporting_api_key", &firebase.api_key),
        ("project_id", &firebase.project_id),
    ];
    if let Some(bucket) = &firebase.storage_bucket {
        values.push(("google_storage_bucket", bucket));
    }
    let lines: String = values
        .iter()
        .map(|(name, value)| {
            format!(
                "    <string name=\"{name}\" translatable=\"false\">{}</string>\n",
                escape(value)
            )
        })
        .collect();
    format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n{lines}</resources>\n")
}

/// The icon's resources, by their path under `res/`: the square icon as the
/// legacy one (`mipmap-xxxhdpi/ic_launcher.png`, for launchers before
/// Android 8), and an adaptive icon (`mipmap-anydpi-v26/ic_launcher.xml`)
/// from its layers. Without layers, the square icon becomes the foreground,
/// scaled into the safe zone, on the color of its top left corner: so
/// launchers do not shrink it into a white circle.
pub fn icon_files(icon: Option<&[u8]>, adaptive: Option<&AdaptiveIcon>) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let legacy = icon.or(adaptive.map(|layers| layers.foreground.as_slice()));
    let Some(legacy) = legacy else {
        return files;
    };
    files.push((
        "mipmap-xxxhdpi/ic_launcher.png".to_string(),
        legacy.to_vec(),
    ));
    let made;
    let layers = match adaptive {
        Some(layers) => layers,
        None => {
            made = AdaptiveIcon {
                background: IconLayer::Color(corner_color(legacy).unwrap_or("#FFFFFF".to_string())),
                foreground: Vec::new(),
                monochrome: None,
            };
            &made
        }
    };
    let background = match &layers.background {
        IconLayer::Color(color) => {
            files.push((
                "values/ic_launcher_colors.xml".to_string(),
                format!(
                    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<resources>\n    \
                     <color name=\"ic_launcher_background\">{color}</color>\n</resources>\n"
                )
                .into_bytes(),
            ));
            "@color/ic_launcher_background"
        }
        IconLayer::Image(bytes) => {
            files.push((
                "mipmap-xxxhdpi/ic_launcher_background.png".to_string(),
                bytes.clone(),
            ));
            "@mipmap/ic_launcher_background"
        }
    };
    let foreground = if adaptive.is_some() {
        files.push((
            "mipmap-xxxhdpi/ic_launcher_foreground.png".to_string(),
            layers.foreground.clone(),
        ));
        "@mipmap/ic_launcher_foreground"
    } else {
        // The square icon inside the 66 dp safe zone of 108 dp: 19.4% in
        // from each side. It has its own name: from Android 8,
        // @mipmap/ic_launcher is this adaptive icon itself.
        files.push((
            "mipmap-xxxhdpi/ic_launcher_square.png".to_string(),
            legacy.to_vec(),
        ));
        files.push((
            "drawable/ic_launcher_foreground.xml".to_string(),
            b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<inset \
              xmlns:android=\"http://schemas.android.com/apk/res/android\"\n    \
              android:drawable=\"@mipmap/ic_launcher_square\"\n    android:inset=\"19.4%\" />\n"
                .to_vec(),
        ));
        "@drawable/ic_launcher_foreground"
    };
    let monochrome = match &layers.monochrome {
        Some(bytes) => {
            files.push((
                "mipmap-xxxhdpi/ic_launcher_monochrome.png".to_string(),
                bytes.clone(),
            ));
            "\n    <monochrome android:drawable=\"@mipmap/ic_launcher_monochrome\" />"
        }
        None => "",
    };
    files.push((
        "mipmap-anydpi-v26/ic_launcher.xml".to_string(),
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<adaptive-icon \
             xmlns:android=\"http://schemas.android.com/apk/res/android\">\n    \
             <background android:drawable=\"{background}\" />\n    \
             <foreground android:drawable=\"{foreground}\" />{monochrome}\n</adaptive-icon>\n"
        )
        .into_bytes(),
    ));
    files
}

/// The color of a PNG's top left pixel, `#RRGGBB` (none when it cannot be
/// read, or is mostly transparent).
pub fn corner_color(png: &[u8]) -> Option<String> {
    if png.len() < 33 || &png[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut at = 8;
    let mut header = None;
    let mut palette: &[u8] = &[];
    let mut data = Vec::new();
    while at + 8 <= png.len() {
        let length = u32::from_be_bytes(png[at..at + 4].try_into().ok()?) as usize;
        let kind = &png[at + 4..at + 8];
        let body = png.get(at + 8..at + 8 + length)?;
        match kind {
            b"IHDR" => header = Some((body[8], body[9])),
            b"PLTE" => palette = body,
            b"IDAT" => data.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        at += 12 + length;
    }
    let (depth, color_type) = header?;
    // The first row's first pixel is the same whatever its row's filter.
    let pixels = miniz_oxide::inflate::decompress_to_vec_zlib(&data).ok()?;
    let step = if depth == 16 { 2 } else { 1 };
    let sample = |index: usize| -> Option<u8> { pixels.get(1 + index * step).copied() };
    let (red, green, blue, alpha) = match (color_type, depth) {
        (2, 8 | 16) => (sample(0)?, sample(1)?, sample(2)?, 255),
        (6, 8 | 16) => (sample(0)?, sample(1)?, sample(2)?, sample(3)?),
        (0, 8 | 16) => (sample(0)?, sample(0)?, sample(0)?, 255),
        (4, 8 | 16) => (sample(0)?, sample(0)?, sample(0)?, sample(1)?),
        (3, 8) => {
            let index = *pixels.get(1)? as usize * 3;
            let entry = palette.get(index..index + 3)?;
            (entry[0], entry[1], entry[2], 255)
        }
        _ => return None,
    };
    (alpha >= 128).then(|| format!("#{red:02X}{green:02X}{blue:02X}"))
}

/// The manifest and resources linked by aapt2 into the folder `into`
/// (`proto`: in the App Bundle's format).
fn link_resources(
    sdk: &Sdk,
    manifest: &Path,
    compiled: &Path,
    into: &Path,
    proto: bool,
    firebase: Option<&FirebaseParts>,
    work: &Path,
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
    if let Some(parts) = firebase {
        // The libraries' resources, under the app's, and an `R` class for
        // each library's package (in `r-java/`), which its code reads; the
        // App Bundle's link keeps the same ids (`ids.txt`).
        link.arg("--auto-add-overlay");
        for resources in &parts.resources {
            link.arg("-R").arg(resources);
        }
        let ids = work.join("ids.txt");
        if proto {
            link.arg("--stable-ids").arg(&ids);
        } else {
            let java = work.join("r-java");
            let _ = std::fs::remove_dir_all(&java);
            std::fs::create_dir_all(&java).map_err(|error| format!("cannot write {error}"))?;
            link.arg("--emit-ids")
                .arg(&ids)
                .arg("--java")
                .arg(&java)
                .arg("--extra-packages")
                .arg(parts.packages.join(":"));
        }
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
        let name = if name.starts_with("classes") && name.ends_with(".dex") {
            format!("dex/{name}")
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
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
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
                       command-line tools and `sdkmanager \"build-tools;36.0.0\" \
                       \"platforms;android-36\"`, and set ANDROID_HOME to its folder";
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

/// Firebase's libraries, ready to build an app with (see
/// `Libraries::firebase`).
struct FirebaseParts {
    /// Their Java code, to compile against.
    jars: Vec<PathBuf>,
    /// Their resources, compiled by aapt2.
    resources: Vec<PathBuf>,
    /// Their Java packages, which get an `R` class each.
    packages: Vec<String>,
    /// Their code made by d8 (intermediate).
    dex: PathBuf,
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

    /// The activity as Android code: Destrier's classes, compiled by javac
    /// against SDL's, and SDL's, made by d8 once for these sources.
    fn dex(&self, sdk: &Sdk) -> Result<PathBuf, String> {
        use sha2::Digest;
        let mut hash = sha2::Sha256::new();
        for (name, text) in JAVA_SOURCES {
            hash.update(name.as_bytes());
            hash.update(text.as_bytes());
        }
        let hash: String = hash.finalize()[..6]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let folder = self.folder.join(format!("sdl-{SDL_VERSION}-dex-{hash}"));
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
        let _ = std::fs::remove_dir_all(&folder);
        let sources = folder.join("java");
        let classes = folder.join("classes");
        std::fs::create_dir_all(&sources).map_err(|error| format!("cannot write {error}"))?;
        std::fs::create_dir_all(&classes).map_err(|error| format!("cannot write {error}"))?;
        let sdl_classes = self.sdl_aar()?.join("classes.jar");
        let mut javac = Command::new(java_tool("javac"));
        javac
            .args([
                "-source",
                "11",
                "-target",
                "11",
                "-Xlint:-options",
                "-encoding",
                "UTF-8",
            ])
            .arg("-classpath")
            .arg(
                std::env::join_paths([&sdk.platform, &sdl_classes])
                    .map_err(|error| error.to_string())?,
            )
            .arg("-d")
            .arg(&classes);
        for (name, text) in JAVA_SOURCES {
            let file = sources.join(name);
            std::fs::write(&file, text).map_err(|error| error.to_string())?;
            javac.arg(file);
        }
        run(&mut javac, "javac (the JDK's; set JAVA_HOME to it)")?;
        let mut d8 = Command::new(sdk.tool("d8"));
        d8.args(["--release", "--min-api"])
            .arg(crate::android::API_LEVEL.to_string())
            .arg("--lib")
            .arg(&sdk.platform)
            .arg("--output")
            .arg(&folder)
            .arg(&sdl_classes);
        for class in walk(&classes)? {
            d8.arg(class.1);
        }
        run(&mut d8, "d8")?;
        Ok(folder.join("classes.dex"))
    }

    /// Firebase's libraries, downloaded once into `firebase-<version>/`:
    /// each unpacked, their resources compiled by aapt2, and their code
    /// made by d8 into one archive, which each bundle's d8 merges with the
    /// app's own.
    fn firebase(&self, sdk: &Sdk) -> Result<FirebaseParts, String> {
        let folder = self.folder.join(format!("firebase-{FIREBASE_VERSION}"));
        let ready = folder.join("ready.txt");
        if !ready.is_file() {
            if self.given {
                return Err(format!(
                    "{} has no firebase-{FIREBASE_VERSION}/ (made by `dst bundle` for an app with \
                     `google_services`, without DESTRIER_ANDROID_LIBRARIES)",
                    self.folder.display()
                ));
            }
            self.download_firebase(sdk, &folder)?;
        }
        let text = std::fs::read_to_string(&ready).map_err(|error| error.to_string())?;
        let mut parts = FirebaseParts {
            jars: Vec::new(),
            resources: Vec::new(),
            packages: Vec::new(),
            dex: folder.join("libraries-dex.zip"),
        };
        // A line per library: what it gives ("jar", "resources", "package")
        // and its path or name.
        for line in text.lines() {
            match line.split_once(' ') {
                Some(("jar", path)) => parts.jars.push(folder.join(path)),
                Some(("resources", path)) => parts.resources.push(folder.join(path)),
                Some(("package", name)) => parts.packages.push(name.to_string()),
                _ => {}
            }
        }
        Ok(parts)
    }

    fn download_firebase(&self, sdk: &Sdk, folder: &Path) -> Result<(), String> {
        let _ = std::fs::remove_dir_all(folder);
        std::fs::create_dir_all(folder).map_err(|error| format!("cannot write {error}"))?;
        let mut ready = String::new();
        eprintln!(
            "downloading Firebase Cloud Messaging {FIREBASE_VERSION} for Android ({} libraries, \
             from Google's Maven repository and Maven Central)",
            FIREBASE_LIBRARIES.len()
        );
        for (index, (url, sha256)) in FIREBASE_LIBRARIES.iter().enumerate() {
            let file_name = url.rsplit('/').next().unwrap_or("library");
            let downloaded = self.download_quietly(url, sha256, file_name)?;
            let name = format!("{index:02}-{file_name}");
            if let Some(stem) = name.strip_suffix(".jar") {
                let jar = format!("{stem}.jar");
                std::fs::rename(&downloaded, folder.join(&jar))
                    .map_err(|error| error.to_string())?;
                ready.push_str(&format!("jar {jar}\n"));
                continue;
            }
            let unpacked_name = name.trim_end_matches(".aar").to_string();
            let unpacked = folder.join(&unpacked_name);
            unzip(&downloaded, &unpacked)?;
            let _ = std::fs::remove_file(&downloaded);
            if unpacked.join("classes.jar").is_file() {
                ready.push_str(&format!("jar {unpacked_name}/classes.jar\n"));
            }
            if let Ok(entries) = std::fs::read_dir(unpacked.join("libs")) {
                let mut jars: Vec<String> = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|file| file.ends_with(".jar"))
                    .collect();
                jars.sort();
                for jar in jars {
                    ready.push_str(&format!("jar {unpacked_name}/libs/{jar}\n"));
                }
            }
            let manifest =
                std::fs::read_to_string(unpacked.join("AndroidManifest.xml")).unwrap_or_default();
            if let Some(package) = manifest
                .split("package=\"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
            {
                ready.push_str(&format!("package {package}\n"));
            }
            let res = unpacked.join("res");
            let has_resources = std::fs::read_dir(&res)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false);
            if has_resources {
                let compiled = format!("{unpacked_name}-res.zip");
                run(
                    Command::new(sdk.tool("aapt2"))
                        .arg("compile")
                        .arg("--dir")
                        .arg(&res)
                        .arg("-o")
                        .arg(folder.join(&compiled)),
                    "aapt2 compile",
                )?;
                ready.push_str(&format!("resources {compiled}\n"));
            }
        }
        // The libraries' code, once: d8's intermediate form, merged into
        // each app's.
        let mut d8 = Command::new(sdk.tool("d8"));
        d8.args(["--intermediate", "--min-api"])
            .arg(crate::android::API_LEVEL.to_string())
            .arg("--lib")
            .arg(&sdk.platform)
            .arg("--output")
            .arg(folder.join("libraries-dex.zip"));
        for line in ready.lines() {
            if let Some(path) = line.strip_prefix("jar ") {
                d8.arg(folder.join(path));
            }
        }
        run(&mut d8, "d8 (Firebase's libraries)")?;
        std::fs::write(folder.join("ready.txt"), ready).map_err(|error| error.to_string())
    }

    /// The app's code with Firebase: Destrier's classes and its Firebase
    /// service, and the `R` classes of the libraries' packages (made by
    /// aapt2 for this app, in `work/r-java`), compiled against SDL's and
    /// Firebase's, then merged by d8 with SDL's and Firebase's into
    /// `classes.dex` (and more, if it grows past one file's limit) in
    /// `files`.
    fn dex_with_firebase(
        &self,
        sdk: &Sdk,
        parts: &FirebaseParts,
        work: &Path,
        files: &Path,
    ) -> Result<(), String> {
        let sources = work.join("java");
        let classes = work.join("classes");
        std::fs::create_dir_all(&sources).map_err(|error| format!("cannot write {error}"))?;
        std::fs::create_dir_all(&classes).map_err(|error| format!("cannot write {error}"))?;
        let sdl_classes = self.sdl_aar()?.join("classes.jar");
        let mut path = vec![sdk.platform.clone(), sdl_classes.clone()];
        path.extend(parts.jars.iter().cloned());
        let mut javac = Command::new(java_tool("javac"));
        javac
            .args([
                "-source",
                "11",
                "-target",
                "11",
                "-Xlint:-options",
                "-nowarn",
                "-encoding",
                "UTF-8",
            ])
            .arg("-classpath")
            .arg(std::env::join_paths(&path).map_err(|error| error.to_string())?)
            .arg("-d")
            .arg(&classes);
        for (name, text) in JAVA_SOURCES.iter().chain([&FIREBASE_SOURCE]) {
            let file = sources.join(name);
            std::fs::write(&file, text).map_err(|error| error.to_string())?;
            javac.arg(file);
        }
        for (name, file) in walk(&work.join("r-java"))? {
            if name.ends_with(".java") {
                javac.arg(file);
            }
        }
        run(&mut javac, "javac (the JDK's; set JAVA_HOME to it)")?;
        let mut d8 = Command::new(sdk.tool("d8"));
        d8.args(["--release", "--min-api"])
            .arg(crate::android::API_LEVEL.to_string())
            .arg("--lib")
            .arg(&sdk.platform)
            .arg("--output")
            .arg(files)
            .arg(&sdl_classes)
            .arg(&parts.dex);
        for class in walk(&classes)? {
            d8.arg(class.1);
        }
        run(&mut d8, "d8")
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
        eprintln!("downloading {what} ({url})");
        self.download_quietly(url, sha256, what)
    }

    /// [`Libraries::download`], without telling.
    fn download_quietly(&self, url: &str, sha256: &str, what: &str) -> Result<PathBuf, String> {
        use sha2::Digest;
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
    fn the_manifest_targets_android_16_with_its_orientation() {
        let request = Request {
            source: Path::new("book.dst"),
            folder: Path::new("."),
            stem: "book",
            name: "Book",
            id: "org.destrier.book",
            version: "1.0.0",
            version_code: None,
            icon: None,
            adaptive: None,
            abis: Vec::new(),
            app_bundle: false,
            signing: None,
            orientation: Orientation::Portrait,
            reasons: crate::phone::Reasons::default(),
            firebase: None,
        };
        let manifest = manifest_text(&request);
        assert!(manifest.contains("android:targetSdkVersion=\"36\""));
        assert!(manifest.contains("android:screenOrientation=\"portrait\""));
        // New colors from the wallpaper do not close the app.
        assert!(manifest.contains("|assetsPaths\""));
        assert!(manifest.contains("org.destrier.app.DestrierActivity"));
        assert!(manifest.contains("android.permission.POST_NOTIFICATIONS"));
        assert!(manifest.contains("android:authorities=\"org.destrier.book.files\""));
        let any = Request {
            orientation: Orientation::Any,
            ..request
        };
        let free = manifest_text(&any);
        assert!(!free.contains("screenOrientation"));
        assert!(!free.contains("LOCATION"));
        assert!(!free.contains("RECORD_AUDIO"));
        assert!(free.contains("android.media.action.IMAGE_CAPTURE"));
        let located_request = Request {
            reasons: crate::phone::Reasons {
                location: Some("Shows shops near you".to_string()),
                camera: None,
                microphone: Some("Records your memos".to_string()),
            },
            ..any
        };
        let located = manifest_text(&located_request);
        assert!(located.contains("android.permission.ACCESS_COARSE_LOCATION"));
        assert!(located.contains("android.permission.ACCESS_FINE_LOCATION"));
        assert!(!located.contains("android.permission.CAMERA"));
        assert!(located.contains("android.permission.RECORD_AUDIO"));
        assert!(!located.contains("firebase"));
        let firebase = Firebase {
            app_id: "1:42:android:ab".to_string(),
            sender: "42".to_string(),
            api_key: "key".to_string(),
            project_id: "p-1".to_string(),
            storage_bucket: None,
        };
        let pushed = manifest_text(&Request {
            firebase: Some(firebase.clone()),
            ..located_request
        });
        assert!(pushed.contains("org.destrier.app.DestrierPush"));
        assert!(pushed.contains("android:authorities=\"org.destrier.book.firebaseinitprovider\""));
        assert!(pushed.contains("org.destrier.book.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION"));
        assert!(pushed.contains("@integer/google_play_services_version"));
        let values = firebase_values(&firebase);
        assert!(values.contains(
            "<string name=\"google_app_id\" translatable=\"false\">1:42:android:ab</string>"
        ));
        assert!(
            values.contains(
                "<string name=\"gcm_defaultSenderId\" translatable=\"false\">42</string>"
            )
        );
        assert!(!values.contains("google_storage_bucket"));
    }

    #[test]
    fn firebase_settings_are_read_for_the_app() {
        let json = r#"{
            "project_info": {"project_number": "42", "project_id": "p-1", "storage_bucket": "p-1.appspot.com"},
            "client": [
                {"client_info": {"mobilesdk_app_id": "1:42:android:aa", "android_client_info": {"package_name": "org.example.other"}},
                 "api_key": [{"current_key": "other"}]},
                {"client_info": {"mobilesdk_app_id": "1:42:android:bb", "android_client_info": {"package_name": "org.example.app"}},
                 "api_key": [{"current_key": "mine"}]}
            ]
        }"#;
        assert_eq!(
            firebase_of(json, "org.example.app"),
            Ok(Firebase {
                app_id: "1:42:android:bb".to_string(),
                sender: "42".to_string(),
                api_key: "mine".to_string(),
                project_id: "p-1".to_string(),
                storage_bucket: Some("p-1.appspot.com".to_string()),
            })
        );
        let missing = firebase_of(json, "org.example.third").unwrap_err();
        assert!(
            missing.contains("no Android app `org.example.third`"),
            "{missing}"
        );
        assert!(firebase_of("{", "org.example.app").is_err());
    }

    #[test]
    fn an_adaptive_icon_is_made_from_the_square_one() {
        // A 1x1 RGB PNG, colored #1F3F7A.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let chunk = |png: &mut Vec<u8>, kind: &[u8], body: &[u8]| {
            png.extend_from_slice(&(body.len() as u32).to_be_bytes());
            png.extend_from_slice(kind);
            png.extend_from_slice(body);
            png.extend_from_slice(&[0, 0, 0, 0]);
        };
        chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        let pixels = miniz_oxide::deflate::compress_to_vec_zlib(&[0, 0x1F, 0x3F, 0x7A], 6);
        chunk(&mut png, b"IDAT", &pixels);
        chunk(&mut png, b"IEND", &[]);
        assert_eq!(corner_color(&png).as_deref(), Some("#1F3F7A"));
        let files = icon_files(Some(&png), None);
        let names: Vec<&str> = files.iter().map(|file| file.0.as_str()).collect();
        assert!(names.contains(&"mipmap-xxxhdpi/ic_launcher.png"));
        assert!(names.contains(&"drawable/ic_launcher_foreground.xml"));
        assert!(names.contains(&"mipmap-xxxhdpi/ic_launcher_square.png"));
        let colors = &files
            .iter()
            .find(|file| file.0.ends_with("colors.xml"))
            .unwrap()
            .1;
        assert!(String::from_utf8_lossy(colors).contains("#1F3F7A"));
        let given = AdaptiveIcon {
            background: IconLayer::Color("#000000".to_string()),
            foreground: png.clone(),
            monochrome: Some(png.clone()),
        };
        let files = icon_files(None, Some(&given));
        let xml = &files
            .iter()
            .find(|file| file.0.ends_with("ic_launcher.xml"))
            .unwrap()
            .1;
        let xml = String::from_utf8_lossy(xml);
        assert!(xml.contains("@mipmap/ic_launcher_foreground"));
        assert!(xml.contains("<monochrome"));
        assert!(icon_files(None, None).is_empty());
    }

    #[test]
    fn crc32_matches_the_zip_format() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
