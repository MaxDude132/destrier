# The phone's features

Apps reach the phone's own features with commands, like their other commands: `update` gives them in its `Step`, and what they read comes back as a message. The commands are in the [`ui`](ui.md), [`graphics`](graphics.md) and [`browser`](browser.md) modules, beside `save` and `fetch`; the values they give and take are in the `device` module (a `ui` program can import them from `ui` too).

Each works on Android and iOS apps (made with [`dst bundle`](../tools/phones.md)), in a page as far as the browser allows, and on the desktop as said for each.

```destrier check
from ui import App, Ui, Step, column, text, button, haptic, share, save_secret, load_secret
from device import Haptic, SharedFile

enum Msg {
    Liked
    Shared
    SignedIn { token: String }
    Loaded { token: String? }
}

class Post {
    title: String
    link: String
    liked: Bool = false
    token: String = ""
}

fun view(post: Post) -> Ui<Msg> {
    column {
        text(post.title)
        button(if post.liked { "Liked" } else { "Like" }, on_click = Msg.Liked)
        button("Share", on_click = Msg.Shared)
    }
}

fun update(post: Post, message: Msg) -> Step<Post, Msg> {
    match message {
        Msg.Liked => Step(post.with(liked = true), [haptic(Haptic.Light)])
        Msg.Shared => Step(post, [share(text = post.link, title = post.title)])
        Msg.SignedIn { token } => Step(post.with(token = token), [save_secret("token", token)])
        Msg.Loaded { token } => Step(post.with(token = token ?? ""))
    }
}

first = Post("A walk by the lake", "https://example.com/lake")
App(first, view, update, run = [load_secret("token", Msg.Loaded)]).start()
```

## What the person prefers

`preferences(done)` reads a `Preferences`: `touch`, whether the device is used mostly by touch (always on a phone; in a page, the browser's `pointer: coarse`; false on the desktop), and `reduced_motion`, whether the person asked the system for fewer movements (iOS's and macOS's Reduce Motion, Android's Remove animations, Windows' Animation effects, GNOME's Reduced animation; in a page, `prefers-reduced-motion`). `App(..., on_preferences = Msg.Prefers)` hears it change.

## Haptics

`haptic(feel)` makes the phone's haptic engine give a `Haptic`: `Selection` (a choice changed: a picker's wheel, a toggle), `Light`, `Medium` and `Heavy` (something touched or fell into place), and `Success`, `Warning` and `Failure` (a task ended).

| Where | What it does |
| --- | --- |
| iOS | `UISelectionFeedbackGenerator`, `UIImpactFeedbackGenerator` (light, medium, heavy) and `UINotificationFeedbackGenerator` (success, warning, error) |
| Android | The closest haptic feedback of the app's view: `CLOCK_TICK`, `VIRTUAL_KEY`, `CONTEXT_CLICK`, `LONG_PRESS`, and `CONFIRM` and `REJECT` from Android 11. They follow the phone's touch feedback setting |
| A page | A short vibration (`navigator.vibrate`) where the browser has them: Chrome on Android, not Safari |
| The desktop | Nothing |

## Sharing

`share(text = "", title = "", files = [])` opens the system's share sheet, for the person to send `text` (a link is shared as text) and `files` to another app or person. `title` is a subject, for the apps that take one (mail). Each file is a `SharedFile(name, bytes, kind)`: its name with its extension, its `Bytes`, and its MIME type (`SharedFile("score.png", picture, "image/png")`).

| Where | What it does |
| --- | --- |
| iOS | `UIActivityViewController`; the files are written to the app's temporary folder first. On an iPad the sheet points at the middle of the screen |
| Android | The system's chooser (`ACTION_SEND`, or `ACTION_SEND_MULTIPLE` for several files); the files are lent to the app chosen through the app's own content provider, read only. They are kept in the app's cache for an hour |
| A page | The browser's share sheet (`navigator.share`: Safari, Chrome on Android, Windows and ChromeOS) in answer to a click or a tap, with the files when the browser can share them; else `text` is copied to the clipboard |
| The desktop | `text` is copied to the clipboard |

Whether the person then sent it is not known, but `share(..., done = Msg.Shared)` sends what happened, a `Shared` of the `device` module, so that a page can say "Link copied":

| `Shared` | |
| --- | --- |
| `Opened` | The share sheet opened, with all of it |
| `TextOnly` | The share sheet opened with the text alone: it takes no such files |
| `Copied` | There is no share sheet: the text is on the clipboard |
| `Unavailable` | Nothing happened: there is no share sheet and no text to copy, or the browser refused, as it does without a click or a tap |

`can_share_files(done = Msg.CanShare)` asks first whether files can be shared here (`true` on phones, and in browsers whose share sheet takes them), to show a "Share" button or a "Download" one, which `save_file` answers. `copy_text(text, done)` puts text on the clipboard and sends `true`, or `false` when the browser refuses (`copy` in a `graphics` app).

```destrier check
from ui import App, Ui, Step, column, text, button, share, copy_text
from device import Shared

enum Msg {
    Share
    Copy
    Sent { what: Shared }
    Copied { done: Bool }
}

fun view(news: String) -> Ui<Msg> {
    column(gap = 8) {
        button("Share", on_click = Msg.Share)
        button("Copy the link", on_click = Msg.Copy)
        text(news)
    }
}

fun update(news: String, message: Msg) -> Step<String, Msg> {
    link = "https://example.com/song"
    match message {
        Msg.Share => Step(news, [share(text = link, done = Msg.Sent)])
        Msg.Copy => Step(news, [copy_text(link, done = Msg.Copied)])
        Msg.Sent { what } => Step(if what == Shared.Copied { "Link copied" } else { "" })
        Msg.Copied { done } => Step(if done { "Link copied" } else { "The browser did not allow it" })
    }
}

App("", view, update)
```

## Secrets

`save_secret(key, value)`, `load_secret(key, done)` and `remove_secret(key)` keep text between runs as `save`, `load` and `remove` do, for what must not be read by others: a sign-in token, a key. `done` gets a `String?`, `none` when nothing is kept under `key`.

| Where | Where it is kept |
| --- | --- |
| iOS | The Keychain (a generic password of the service `destrier.secrets`), readable once the phone was unlocked after it started, on this phone only: a backup restored on another phone does not bring it |
| Android | The app's preferences, encrypted with AES-GCM by a key of the Android Keystore made for the app, which never leaves the phone (its secure hardware, where it has some). A backup restored on another phone brings the values but not the key: `load_secret` then gives `none`, and the app signs in again |
| A page | Local storage, beside what `save` keeps, not encrypted: there is nothing in a page to hide it from the page's own scripts. A page's sign-in is better kept in a cookie the server sets (`HttpOnly`), out of the page's reach (see [sessions](server.md)) |
| The desktop | A file of the app's data folder (`secrets/`), which only the user can read (mode 600), not encrypted |

In a test, `app.test(secrets = ...)` starts with secrets kept before, and the test's `secrets` field holds what is kept (a `graphics` app's `AppTest`); a `ui` app's test leaves the commands in `run`.

## Where the phone is

`position(done, precise = true)` reads where the phone is, once, and sends `done` of a `Position ! PositionError`. A `Position` has `latitude` and `longitude` (degrees, WGS 84), `accuracy` (meters: the radius the phone is in, 68% of the time), `altitude` (meters above sea level, `none` when unknown) and `at` (when it was measured, an `Instant`). A `PositionError` has a `problem` and the system's `message`: `DeviceProblem.Denied` (the person refused, or the app gives no reason, below), `Unavailable` (location is turned off, or there is none: the desktop) or `Failed` (no position found in 30 seconds).

`precise = false` asks for the city block only: faster, and easier on the battery. The person may also allow only that (iOS's "Precise" switch, Android's "Approximate"), and then a precise ask gives a rough position: `accuracy` says how rough.

The first time, the system asks the person whether the app may know where the phone is while it is in use. The app must say why, in its project's `destrier.toml`: iOS shows that sentence when it asks.

```toml
[bundle]
location_reason = "Shows the walks that start near you."
```

Without it, the app declares no location permission (Android) and no usage text (iOS), and `position` fails with `Denied` without asking: iOS would end an app that asks without a reason, and Google Play asks apps that declare a location permission to explain it.

| Where | How |
| --- | --- |
| iOS | `CLLocationManager`: when-in-use authorization, then one `requestLocation` (best accuracy, or a hundred meters when not precise) |
| Android | `ACCESS_FINE_LOCATION` and `ACCESS_COARSE_LOCATION` asked together, then the location manager's current location (GPS when precise and allowed, else the network's), or a location of the last minute |
| A page | The browser's geolocation (`navigator.geolocation`, HTTPS only), which asks the person itself |
| The desktop | `Unavailable` |

The app is told where the phone is only while it runs in the foreground: there is no tracking in the background.

## Photos

`take_photo(done)` opens the camera, and `pick_photo(done)` the system's photo picker, for the person to take or choose one photo. `done` gets a `Photo? ! PhotoError`: the `Photo` (its `bytes`, their MIME type as `kind`, such as `"image/jpeg"`, and a file `name`), `none` when the person gave up, or a `PhotoError` (`problem` and `message`, as for a position: `Unavailable` when there is no camera).

The photo picker needs no permission: the app sees only the photo chosen, not the person's library. The camera needs one on iOS, with its reason in `destrier.toml` (without it `take_photo` fails with `Denied`); Android's camera app takes the photo for the app, so it needs none.

```toml
[bundle]
camera_reason = "Takes a photo of the receipt to attach."
```

| Where | `take_photo` | `pick_photo` |
| --- | --- | --- |
| iOS | `UIImagePickerController`'s camera, saved as a JPEG | `PHPickerViewController`, the photo given as a JPEG (a HEIC photo is converted) |
| Android | The camera app (`ACTION_IMAGE_CAPTURE`), writing a JPEG into the app's cache through the app's own provider | The system's photo picker (Android 11 and later with its updates, `ACTION_PICK_IMAGES`), else the file chooser for images; the file as it was kept |
| A page | A file input for the camera (`capture`): phones open the camera, computers choose a file | A file input for images |
| The desktop | `Unavailable` | The system's file dialog, for image files |

In a page, both open only in answer to a click or a tap. Photos are given as the camera made them, often several megabytes: send them to a server with a `fetch` of their bytes, or show them with `sprite` (`graphics`) or `image` (`ui`).

In a `graphics` test, `test.locate(answer)` and `test.photograph(answer)` answer the first `position` or photo the last update asked for:

```text
fun refused() -> Position ! PositionError {
    fail PositionError(DeviceProblem.Denied, "not allowed")
}

found = asked.locate(Position(59.91, 10.75, 20.0))
nowhere = asked.locate(refused())
picked = asked.photograph(Photo(bytes, "image/jpeg", "receipt.jpg"))


## The microphone

`record(done)` hears the microphone until the command `stop_recording()`, and then sends `done` of a `Recording ! RecordingError`. A `Recording` has its `bytes`, a WAV file (one channel, 16 bits, 44,100 samples a second), and `seconds()`, how long it lasts. A `RecordingError` has a `problem` and a `message`, as a photo's, and comes as soon as there is one: `Denied` when the person or the browser refuses, `Unavailable` when there is no microphone, `Failed` when something is recorded already.

```destrier check
from ui import App, Ui, Step, column, button, text, record, stop_recording
from device import Recording, RecordingError
from sound import play

enum Msg {
    Record
    Stop
    Heard { heard: Recording ! RecordingError }
}

class Memo {
    recording: Bool = false
    news: String = ""
}

fun view(memo: Memo) -> Ui<Msg> {
    column(gap = 8) {
        if memo.recording {
            button("Stop", on_click = Msg.Stop)
        } else {
            button("Record", on_click = Msg.Record)
        }
        text(memo.news)
    }
}

fun update(memo: Memo, message: Msg) -> Step<Memo, Msg> {
    match message {
        Msg.Record => Step(Memo(recording = true), [record(Msg.Heard)])
        Msg.Stop => Step(Memo(), [stop_recording()])
        Msg.Heard { heard } => match heard {
            Failure(error) => Step(Memo(news = error.message))
            sound => Step(Memo(news = "{sound.seconds()} seconds"), [play(sound.bytes)])
        }
    }
}

App(Memo(), view, update)
```

The system asks the person the first time. A bundled app says why in `destrier.toml`; without it, `record` fails with `Denied` and nobody is asked:

```toml
[bundle]
microphone_reason = "Records the memos you speak."
```

| Where | What records |
| --- | --- |
| iOS, Android, the desktop | SDL3's audio, from the system's default microphone. When the person refused earlier, iOS and Android answer `Denied`; macOS and Windows give silence |
| A page | The browser's `MediaRecorder`, only on `https://` sites and `localhost`. The sound goes through the browser's compression before it becomes a WAV file |

A minute takes about 5 MB, kept in memory until the end. A program without a window records with `record` of the [`sound`](sound.md#recording) module, which waits for the time it is given.

In a `graphics` test, `test.hear(answer)` answers the first `record` the last update asked for.

## Push notifications

A push notification comes from the app's own server, through Apple's push service (iPhones and iPads), Firebase Cloud Messaging (Android) or the browser's own push service (pages): a new message, an order shipped. The app asks for its token with `ask_push(done)`, which sends `done` of a `String ! PushError`, and gives that text to its server (a `fetch` to the server, which keeps it with the person signed in). The server sends with the [`push`](push.md) module. Ask each time the app starts: a token can change, and a reinstalled app gets a new one.

Notifications that come then go to the app's `on_push` (in `App`, for `ui` and `graphics`), as a `Push`: its `title`, `body`, `data` (the texts by name the server gave), and `opened`, true when the person tapped it and that opened the app.

```destrier check
from ui import App, Ui, Step, column, text, fetch, ask_push, go, Fetched
from device import Push, PushError

enum Msg {
    Token { token: String ! PushError }
    Kept { answer: Fetched }
    Pushed { push: Push }
}

class Chat {
    note: String = ""
}

fun view(chat: Chat) -> Ui<Msg> {
    column {
        text(chat.note)
    }
}

fun update(chat: Chat, message: Msg) -> Step<Chat, Msg> {
    match message {
        Msg.Token { token } => match token {
            Failure(error) => Step(chat.with(note = "No notifications: {error.message}"))
            found => Step(chat, [fetch("/api/push-token", Msg.Kept, method = "PUT", body = found)])
        }
        Msg.Kept { answer } => Step(chat)
        // In front, the phone shows nothing: the app tells it its own way.
        Msg.Pushed { push } => if push.opened {
            Step(chat, [go("/rooms/{push.data.get("room") ?? ""}")])
        } else {
            Step(chat.with(note = "{push.title}: {push.body}"))
        }
    }
}

App(Chat(), view, update, run = [ask_push(Msg.Token)], on_push = Msg.Pushed).start()
```

When the app is in front, the phone shows nothing and `on_push` gets the notification (`opened` false): the app shows it as it wants. Elsewhere, the phone shows it, and a tap opens the app, which gets it (`opened` true). A notification with no title and no body shows nothing: it reaches `on_push` while the app runs (on iOS, also in the background for a few seconds).

The phone asks the person whether the app may show notifications the first time; the token comes whatever they answer.

| Where | How |
| --- | --- |
| iOS | Apple's push service. The app's provisioning profile must allow push notifications (Push Notifications in its App ID): `dst bundle` then marks the app for them, and its tokens say which of Apple's servers (development or production) reaches it. Without it (an app signed ad hoc, the simulator) `ask_push` fails with `Unavailable`. iOS answers once it reached Apple's service: with no network, the answer waits for one. |
| Android | Firebase Cloud Messaging: the app's Firebase file in `destrier.toml` (below), and Google Play services on the phone. Without the file, or without Google Play services, `ask_push` fails with `Unavailable`. |
| A page | The push service of its browser: `ask_push(done, web_key = "...")`, with the public key of the server's [`web_keys`](push.md#pages). Browsers ask the person only after a click or a tap, and only on `https://` sites and `localhost`; on an iPhone, once the page is on the home screen. Without `web_key`, `Unavailable`. |
| The desktop | `Unavailable` |

For Android, add the app to a Firebase project (with its application id), download its `google-services.json`, and name it in the project's `destrier.toml`:

```toml
[bundle.android]
google_services = "google-services.json"
```

`dst bundle --target android` then puts Firebase Cloud Messaging's libraries in the app (downloaded once into the cache, about 10 MB, checked against their SHA-256), and the app's Firebase settings.

In a `graphics` test, `test.push_token(answer)` answers the first `ask_push` the last update gave, and `test.push(push)` brings a notification to `on_push`; in a `ui` test, `test.push(push)`.
