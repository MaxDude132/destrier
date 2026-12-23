# Apps that update themselves

`from updates import check, install, restart, current_version, Update, UpdateError`

An app you hand out yourself, for a Mac, Linux or Windows, can find its own newer versions: it asks a folder of files on your site, checks that what it gets was signed by you, and takes the new version's place. Apps from a store are updated by the store, on phones too.

## Preparing an app

Make a pair of keys, once for each app:

```destrier
from updates import update_keys

keys = update_keys()
print("public: {keys.public}")
print("private: {keys.private_key}")
```

Keep the private key with your other secrets: whoever has it can put a program on the machine of everyone who uses your app. If you lose it, the apps already installed take no more updates. The public key goes in `destrier.toml`, with the address of the folder that will hold the updates:

```toml
[bundle]
name = "Paint"
version = "1.0.0"

[update]
url = "https://example.com/paint/updates"
key = "BCBOHMQroxG8f_PAkJdI6Eix36zlrQ7l8Et83qDUPEiX3bHGm3p522rSLNwIA166u869DhNkBRQXIEU6KMi4sBY"
```

[`dst bundle`](graphics.md#shipping-apps) then writes both into the app, with its version (the file `update.json`).

## In the app

`check()` gives the newer version, an `Update` with its `version` and `notes`, or `none`. `install(update)` downloads it and puts it in the app's place; the app that runs goes on as it is. `restart()` starts the app again once it has ended. Each can take a while, so an app gives them to `work`, which runs them beside it:

```destrier check
from ui import App, Ui, Step, column, text, button, work, quit
from updates import check, install, restart, Update, UpdateError

enum Msg {
    Looked { found: Update? ! UpdateError }
    Install { update: Update }
    Installed { done: Bool }
}

class Paint {
    update: Update? = none
    told: String = ""
}

fun changed(paint: Paint, message: Msg) -> Step<Paint, Msg> {
    match message {
        Msg.Looked { found } => match found {
            Failure(_) => Step(paint)
            none => Step(paint)
            update => Step(paint.with(update = update))
        }
        Msg.Install { update } => {
            fun installing() -> Bool {
                match install(update) {
                    Failure(_) => false
                    _ => match restart() {
                        Failure(_) => false
                        _ => true
                    }
                }
            }
            Step(paint.with(told = "Downloading..."), [work(installing, Msg.Installed)])
        }
        Msg.Installed { done } => if done {
            Step(paint, [quit()])
        } else {
            Step(paint.with(told = "It could not be installed."))
        }
    }
}

fun shown(paint: Paint) -> Ui<Msg> {
    column {
        match paint.update {
            none => text("Paint")
            update => button("Install {update.version}", on_click = Msg.Install(update))
        }
        text(paint.told)
    }
}

App(Paint(), shown, changed, run = [work(check, Msg.Looked)]).start()
```

`current_version()` is the version in the bundle, or `none` for a program that is not in one, as with `dst run`. After `install` it is the new version's.

`check` fails with an `UpdateError`, whose `message` says why, when:

- the program is not in a bundle made with `[update]`;
- the site does not answer, or not with what `pack` writes;
- the answer is not signed with the app's key, or is for another system.

An older version than the app's own is never offered, even signed. Versions are compared number by number: `1.10.0` comes after `1.9.0`.

`install` fails when the file is not the one that was signed, or when the app's folder cannot be written: an app in a folder of the system's, or on a Mac one that was opened from its disk image or the Downloads folder and not moved to Applications. The app then stays as it was. The files of the new version go beside the old ones first and are then swapped, so a download that stops changes nothing. On Linux and Windows, a file that the new version no longer has stays in the folder.

`restart` starts the app without the arguments it was started with.

## Publishing a version

Raise `version` in `destrier.toml`, run `dst bundle` on each system the app is for, sign the app for its system as usual, then `pack` it:

```destrier check
from updates import pack
from system import arguments, environment

pack(
    arguments().get(0) ?? "Paint.app",
    environment("UPDATE_KEY") ?? "",
    into = "updates",
    notes = "Layers, and a faster brush.",
)!
```

```text
$ UPDATE_KEY=... dst run pack.dst Paint.app
$ ls updates
macos-arm64.json  paint-1.1.0-macos-arm64.zip
```

Put both files on the site, the archive first. Each system and processor has its own `.json`, so one folder serves them all: `macos-arm64`, `macos-x86_64`, `linux-x86_64`, `linux-arm64`, `windows-x86_64`. Any server of files will do; `http://` is accepted too, since the signature is what the app trusts, but it shows others who uses the app.

`newer(one, other)` compares two versions as `check` does.
