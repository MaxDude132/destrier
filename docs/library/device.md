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

There is no answer: the system does not tell apps whether something was shared.

## Secrets

`save_secret(key, value)`, `load_secret(key, done)` and `remove_secret(key)` keep text between runs as `save`, `load` and `remove` do, for what must not be read by others: a sign-in token, a key. `done` gets a `String?`, `none` when nothing is kept under `key`.

| Where | Where it is kept |
| --- | --- |
| iOS | The Keychain (a generic password of the service `destrier.secrets`), readable once the phone was unlocked after it started, on this phone only: a backup restored on another phone does not bring it |
| Android | The app's preferences, encrypted with AES-GCM by a key of the Android Keystore made for the app, which never leaves the phone (its secure hardware, where it has some). A backup restored on another phone brings the values but not the key: `load_secret` then gives `none`, and the app signs in again |
| A page | Local storage, beside what `save` keeps, not encrypted: there is nothing in a page to hide it from the page's own scripts. A page's sign-in is better kept in a cookie the server sets (`HttpOnly`), out of the page's reach (see [sessions](server.md)) |
| The desktop | A file of the app's data folder (`secrets/`), which only the user can read (mode 600), not encrypted |

In a test, `app.test(secrets = ...)` starts with secrets kept before, and the test's `secrets` field holds what is kept (a `graphics` app's `AppTest`); a `ui` app's test leaves the commands in `run`.
