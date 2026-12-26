# Phones: Android and iOS

`dst` builds programs and apps for Android phones and tablets from Linux, macOS or Windows. The compiler stays on your computer: it cross-builds for the phone, as it does for [Windows](commands.md#running-and-building). Programs need Android 10 (API level 29) or later, on 64-bit ARM (phones) or 64-bit x86 (the emulator, Chromebooks).

## What you need

- The **Android NDK**, which compiles the runtime against Android's C library and links programs. `dst` finds it from `ANDROID_NDK_HOME` (or `ANDROID_NDK_ROOT`, `ANDROID_NDK_LATEST_HOME`, `DESTRIER_ANDROID_NDK`), else as the newest `ndk/<version>` of the Android SDK.
- For apps, the **Android SDK** with its build tools and a platform (`build-tools;36.0.0` and `platforms;android-36`, from Android Studio's SDK Manager or `sdkmanager`), found from `ANDROID_HOME` (or `ANDROID_SDK_ROOT`, or where Android Studio puts it), and a **JDK** (17 or later: `javac` compiles the app's activity, `d8` and `apksigner` are Java programs, and `keytool` makes the debug key).

```text
sdkmanager "ndk;28.2.13676358" "build-tools;36.0.0" "platforms;android-36" "platform-tools"
export ANDROID_HOME=~/Android/Sdk
```

Apps target Android 16 (API level 36), which Google Play asks of new apps and updates ([Play's target API level requirements](https://developer.android.com/google/play/requirements/target-sdk)); they still run from Android 10.

A program using databases, servers, `security` or `mail` links SQLite and Mbed TLS built for Android. `dst` carries them when it was built with the NDK installed, as the release builds are.

## Programs

```text
dst build --target android tool.dst          # for phones (arm64)
dst build --target android-x86_64 tool.dst   # for the emulator
adb push tool /data/local/tmp/ && adb shell /data/local/tmp/tool
```

A program runs as it does on Linux: its standard output, files, threads, network and processes work the same.

## Apps

An app of the [`ui`](../library/ui.md) or [`graphics`](../library/graphics.md) module becomes an Android app with `dst bundle --target android`:

```text
dst bundle --target android --name "Tasks" --id com.example.tasks --icon icon.png tasks.dst
adb install tasks.apk
```

It writes `tasks.apk`, with the app built for both processors, its activity (Destrier's, over SDL3's), SDL3 and wgpu-native for Android, the icon and the version. SDL3 and wgpu-native are downloaded once into the cache folder (`~/.cache/destrier/android`), checked against their SHA-256; set `DESTRIER_ANDROID_LIBRARIES` to a folder holding them to build offline. `--abi arm64` or `--abi x86_64` builds for one processor only (a smaller APK, made faster).

On the phone, the app fills the screen. Taps are clicks, a finger dragged in a scroll area scrolls it, and the on-screen keyboard shows while a text field has the focus. What the app prints goes to Android's log (`adb logcat -s destrier`). `save` and `load` keep their data in the app's own folder, which Android removes with the app. Links open in the phone's browser.

The window draws with Vulkan where the phone has it, else OpenGL ES.

Sizes are in logical pixels, which are Android's dp: a phone 1080 pixels wide with a density of 420 is 411 wide for the app, as it is for a page in its browser. A phone that takes new colors from its wallpaper leaves the app open.

### The screen's safe area

From Android 15 the app draws edge to edge, under the status bar and the navigation bar (or gesture bar); a notch or camera hole covers part of the screen too, as on iPhones. `Size.safe` (given to `on_resize`, and again when it changes, such as when the phone turns) says how far in from each side the system draws over the app, so that a `graphics` app keeps its buttons and text inside while its background fills the screen. A [`ui`](../library/ui.md) app's widgets stay inside the safe area on their own.

### Turning the phone

`orientation = "portrait"` (or `"landscape"`) in `[bundle]`, or `--orientation portrait`, keeps the app upright (or on its side) when the phone turns; the default, `"any"`, turns with the phone. On iOS it also keeps iPads to those orientations (the app then takes the whole screen, without split view). Android 16 ignores it on tablets and foldables (screens 600 dp wide and more): an app there still gets a wide window, and should lay itself out for it.

iPads limited to some orientations used to give the app the whole screen (`UIRequiresFullScreen`). That key is deprecated since iPadOS 26, and an app built with the iOS 27 SDK can be resized on iPads and iPhones anyway: when the person finishes resizing its window, the app gets `on_resize` with the new size, which may be any size, not one it planned for ([TN3192](https://developer.apple.com/documentation/technotes/tn3192-migrating-your-app-from-the-deprecated-uirequiresfullscreen-key)). Lay the app out from the size `on_resize` gives (as a [`ui`](../library/ui.md) app does on its own), or show a fixed `canvas` scaled into the window (`graphics`).

### Going to the background

When the app is sent to the background, it gets `on_hide`, and `on_show` when it comes back. The system may end an app in the background without warning, so `on_hide` is the last moment to `save`: the app keeps running until `on_hide`'s update and its commands (`save`, `remove`) are done, for up to two seconds on Android (before the activity pauses) and some seconds on iOS (a background task). `save` writes a new file and renames it over the old one, so a save cut short leaves the last whole one.

### The back button

On Android the back button (or the back gesture) leaves the app, unless the app has `on_back`: then it sends that message instead (closing a card or going back a page), and the app leaves with `quit()` from its main screen. It works with predictive back (Android 13 and later), and is never sent on iOS.

### Notifications

`notify_at(id, at, title, body)` shows a notification at `at` (an `Instant`), while the app is not running too: a local one, with no server. Asking again with the same id replaces it, and `cancel_notification(id)` forgets it (and takes it away if it shows). It shows only once the person allowed notifications: `ask_notifications(done)` asks them (Android 13 and later, and iOS, ask once; later asks give the first answer), and `notifications_allowed(done)` reads the answer without asking. A typical idle game schedules one in `on_hide`, for when its stores are full, and cancels it in `on_show`.

On Android the notification comes from an alarm, which Android may bring a few minutes late to save the battery, and which is set again when the phone restarts. On the desktop the system's notifications show too: from a Mac app bundle as on iOS, on Linux, Windows and from `dst run` on a Mac when due while the app runs (see [graphics](../library/graphics.md)); in a page it shows while the page is open, through the browser's notifications.

### The phone's features

`haptic`, `share`, `save_secret`, `position`, `take_photo`, `pick_photo`, `record` and `ask_push` reach the phone's haptic engine, its share sheet, its Keychain (iOS) or Keystore (Android), where it is, its camera, its microphone and push notifications from the app's server: see [The phone's features](../library/device.md). For push notifications, an iOS app's provisioning profile allows them, and an Android app names its Firebase file in `[bundle.android]` (`google_services = "google-services.json"`), which puts Firebase Cloud Messaging's libraries in it. Where the phone is, the microphone and the camera (on iOS) need the person's leave, and the app says why in `[bundle]`: `location_reason`, `microphone_reason` and `camera_reason`, the sentences iOS shows as it asks. Without one, the app does not declare that permission, and asking fails without bothering the person.

## Signing

Android installs only signed apps. Without a key of yours, `dst bundle` signs the APK with the Android SDK's debug key (`~/.android/debug.keystore`, made the first time, as Android Studio makes it). It installs on any phone and emulator, but Google Play refuses it.

For Google Play, sign with your own **upload key**: a keystore you make once with the JDK's `keytool` and keep safe (Google Play holds the app's signing key, and accepts updates signed with your upload key).

```text
keytool -genkeypair -keystore upload.jks -alias upload -keyalg RSA -keysize 2048 -validity 10000
```

Name it in the project's `destrier.toml`, with the app's name, id and version, so every bundle uses them:

```toml
[bundle]
name = "Tasks"
id = "com.example.tasks"
version = "1.4.0"
icon = "icon.png"

[bundle.android]
keystore = "~/keys/upload.jks"
key_alias = "upload"
```

Then `dst bundle --target android --aab tasks.dst` writes `tasks.apk` and `tasks.aab`, the Android App Bundle to upload to the Play Console, both signed with your key. The passwords are never in a file: `dst` takes them from `DESTRIER_ANDROID_KEYSTORE_PASSWORD` and `DESTRIER_ANDROID_KEY_PASSWORD` (the key's defaults to the keystore's), and without them the signing tools ask. `--keystore` and `--key-alias` give the key on the command line instead.

Google Play tells versions apart by their version code, a number that must grow with each upload. `dst bundle` makes it from the version (`1.4.0` is 1004000); `version_code = 42` under `[bundle.android]` sets it instead.

| `[bundle]` | Meaning |
| --- | --- |
| `name` | The name under the icon. Default: the file's name in words. |
| `id` | The application id (`com.example.tasks`), which Google Play knows the app by. Default: `org.destrier.` and the file's name. |
| `version` | The version people see. Default `1.0.0`. |
| `icon` | A square PNG (512 pixels or more is best), from the folder of `destrier.toml`. |
| `orientation` | `"any"` (the default), `"portrait"` or `"landscape"`: how the app turns with the phone (Android and iOS). |

| `[bundle.android]` | Meaning |
| --- | --- |
| `keystore` | Your keystore (`~/` is your home folder). |
| `key_alias` | Your key's alias in it. |
| `version_code` | Google Play's version code, instead of the one made from the version. |
| `icon_background` | The adaptive icon's back layer: a color (`"#1E88E5"`) or a PNG. |
| `icon_foreground` | Its front layer: a PNG of 432 pixels or more whose middle 66% stays visible; launchers cut the rest to their own shape and move it. |
| `icon_monochrome` | A one-color PNG for Android 13's themed icons (optional). |

Android 8 and later show launcher icons as adaptive icons: two layers the launcher cuts to a circle, a squircle or a rounded square and moves a little under the finger. With `icon_background` and `icon_foreground`, `dst bundle` writes that icon, and the square `icon` stays for older phones. Without them, it makes one from `icon`: the square shrunk into the safe middle, on the color of its top left pixel (white when that pixel is see-through), so no part of it is cut away.

## Testing on Android

The test suites run with every program built for Android: on the emulator, or on a Linux machine given Android's own system files.

- `scripts/android-system.sh` unpacks Android 14's `/system` and runtime (Bionic, its dynamic linker) from the emulator's image, so this Linux runs Android programs directly: Android's kernel is Linux. Then `DESTRIER_RUN_ON_ANDROID=x86_64` makes `dst run` and `dst test` build every program for Android and run it, and `DESTRIER_CASES_ANDROID=1 cargo test --test cases` does the same for the language's cases.
- `scripts/android-emulator-tests.sh` runs the cases on the emulator or phone `adb` reaches, then installs a test app, taps it and presses back.

CI runs both on every push.

## iOS

iOS programs are built on a Mac with Xcode (its iOS SDKs; `xcode-select`
chooses which Xcode). `dst` itself runs on the Mac.

```sh
dst build --target ios-simulator tool.dst   # for the iOS simulator
dst build --target ios tool.dst             # for iPhones and iPads
```

Programs run on iOS 15 and later. They use the same runtime as on macOS,
with Apple's own allocator and the runtime's own HTTP client (iOS has no
libcurl for programs).

iOS has no certificate file a program can read, so HTTPS, mail, database
and Redis connections hand the server's certificates to the system, which
checks them as Safari does: Apple's trusted authorities, the ones the user
or a device profile added, and revoked or expired certificates. A database
address naming its own certificate file (`sslrootcert`, `ssl-ca`, `ca`)
still uses that file.

A simulator program runs with `xcrun simctl spawn booted ./tool`; it sees
the Mac's files, and starts in the folder `DESTRIER_IOS_FOLDER` names
(pass it as `SIMCTL_CHILD_DESTRIER_IOS_FOLDER=$PWD`).

### iOS apps

```sh
dst bundle --target ios-simulator cube.dst   # Cube.app, for the simulator
dst bundle --target ios cube.dst             # Cube.app and Cube.ipa, for devices
```

The app starts in SDL's UIKit application, which then runs the program
on the main thread (as on macOS, the window belongs to the main thread;
the rest of the program runs on its own thread). SDL3 and wgpu-native go
in the app's `Frameworks` folder; they are downloaded once into dst's
cache (`DESTRIER_IOS_LIBRARIES` names a folder holding them instead). The
program's files, `save` and `load` included, go in the app's Documents
folder. `--icon` (or `icon` in `[bundle]`) is compiled by Xcode's `actool`.

The app uses UIKit's scene life cycle (SDL 3.4's scene delegate, with
`UIApplicationSceneManifest` in its `Info.plist`), which apps built with
the iOS 27 SDK must use, and has a launch screen (`UILaunchScreen`, the
app's background color), which App Store Connect requires of them.

Try a simulator app with:

```sh
xcrun simctl install booted Cube.app
xcrun simctl launch --console booted org.destrier.cube
```

### Signing for iPhones and iPads

An app for devices is signed with **your own** Apple account: nothing of
it is in Destrier. Make the app's id and a provisioning profile in your
Apple Developer account (or let Xcode make them), have the signing
identity in your keychain, and name both in `destrier.toml`:

```toml
[bundle]
name = "Cube"
id = "com.example.cube"
version = "1.0.0"

[bundle.ios]
identity = "Apple Distribution: Example Ltd (AB12CD34EF)"
profile = "~/profiles/Cube_App_Store.mobileprovision"
```

or give them with `--identity` and `--profile`. The app is signed with the
entitlements of the profile, and packed as `Cube.ipa`: with an App Store
profile, upload it with Apple's Transporter app (or `xcrun altool`); with a
development or ad hoc profile, install it on the devices the profile lists.
A simulator app needs no signing (it is signed ad hoc).

A free Apple account works for your own devices: add it in Xcode (Settings,
Accounts), and run any app on your iPhone once with its Personal Team.
Xcode then makes the identity (`Apple Development: …`) and a wildcard
profile, "iOS Team Provisioning Profile: *", in
`~/Library/Developer/Xcode/UserData/Provisioning Profiles`. Such a profile
grants `TEAMID.*`, and the app is signed with its own id in place of the
`*`, as Xcode does. A free profile lasts 7 days.

### Uploading to App Store Connect

App Store Connect checks a few more things on each upload, which
`[bundle.ios]` sets:

```toml
[bundle.ios]
build = 42
uses_encryption = false
```

| `[bundle.ios]` | Meaning |
| --- | --- |
| `identity` | Your signing identity, from your keychain. |
| `profile` | Your provisioning profile (`~/` is your home folder). |
| `build` | The build number (`CFBundleVersion`): a whole number, or up to three separated by dots (`"1.4.2"`). Each upload of a version needs a new one, so a fixed TestFlight build keeps its version. `--build 43` gives it on the command line. Default: the version. |
| `uses_encryption` | The answer to App Store Connect's encryption question (`ITSAppUsesNonExemptEncryption`), so it is not asked on every build. An app whose only encryption is HTTPS can usually answer `false` under Apple's exemption, but the answer is yours: without the key, nothing is written and App Store Connect asks. |
| `icon_dark` | The icon on a dark home screen (iOS 18 and later): a PNG of 1024 pixels square, see-through where the system's dark background should show. Without it, iOS darkens `icon` itself. |
| `icon_tinted` | The icon on a tinted home screen: a greyscale PNG of 1024 pixels square, which iOS colors with the tint picked. Without it, iOS makes one from `icon`. |
| `privacy_manifest` | Your own privacy manifest (`PrivacyInfo.xcprivacy`), instead of the one `dst bundle` makes. An app that collects data, or tracks, declares it there. |

`dst bundle` also writes the keys Xcode puts in every app, naming the
Xcode and iOS SDK it was made with (`DTPlatformName`, `DTSDKName`,
`DTXcode`, `BuildMachineOSBuild` and the others), which App Store Connect
requires (ITMS-90507, ITMS-90534) and reads to check that the app is
built with a recent enough SDK. They come from `xcrun`, `xcodebuild` and
`sw_vers`, so the Xcode `xcode-select` chooses is the one named.

Each app also carries a privacy manifest (`PrivacyInfo.xcprivacy`), which
App Store Connect requires of apps that call Apple's "required reason"
APIs (ITMS-91053). `dst bundle` writes one for the program, and one for
SDL3 and wgpu-native (which come without), saying that the app tracks no
one and collects no data, and giving a reason for each group of those APIs
the binary calls, found from the names it imports: file times of the
app's own files (`C617.1`, as `stat` reads them), elapsed time (`35F9.1`,
`mach_absolute_time`), free space before writing (`E174.1`, `statfs`,
which SQLite calls) and the app's own defaults (`CA92.1`). An app that
collects data, such as an account's email, gives its own manifest with
`privacy_manifest`; check what App Store Connect's privacy report shows
before submitting.

SDL3 holds code for the camera and for Bluetooth controllers, so App
Store Connect asks every app why it uses them (ITMS-90683), even one that
never does. `dst bundle` answers in `Info.plist` that the app uses neither
(`camera_reason` gives the camera's sentence instead). iOS shows these
sentences only when an app asks for access.

### Testing on iOS

`scripts/test-mac.sh ios`, on a Mac, starts a simulator and runs all of the
following (CI does not test iOS):

- `DESTRIER_CASES_IOS=1 cargo test --test cases` runs the `run/` cases in the
  booted simulator (`DESTRIER_IOS_SIMULATOR` names another device).
- `scripts/ios-simulator-app.sh` installs and starts an app there.
- `scripts/ios-simulator-https.sh` checks that HTTPS trusts a real site and
  refuses bad certificates.
