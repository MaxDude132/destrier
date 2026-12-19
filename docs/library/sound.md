# Sound

```destrier check
from sound import SoundCommand, play, stop, volume, perform, wait
```

The `sound` module plays short sounds and music: in [graphics](graphics.md) apps, in [pages](browser.md), and in programs of their own. Files are **WAV** or **Ogg Vorbis**, given as bytes, usually embedded in the program with `asset` (see [graphics](graphics.md#images)). The runtime decodes and mixes them itself, the same way on the desktop (through SDL3) and in a browser (through Web Audio).

## Sounds as commands

`play`, `stop` and `volume` give a `SoundCommand`, a plain value. An app's or a page's `update` returns them in its `Step`, like its other commands, and the runtime plays them after the update:

```destrier
from graphics import App, Scene, Step, Color, scene, rectangle, asset
from sound import play

enum Msg {
    Hit
}

fun draw(hits: Int) -> Scene<Msg> {
    scene {
        rectangle(x = 20.0, y = 20.0, width = 120.0, height = 60.0, fill = Color.hex("#3d5a80"), on_click = Msg.Hit)
    }
}

fun update(hits: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Hit => Step(hits + 1, [play(asset("sounds/ding.wav"))])
    }
}

music = play(asset("sounds/tune.ogg"), channel = "music", loop = true, volume = 0.4)
app = App(0, draw, update, run = [music])
clicked = app.test().click(50.0, 50.0)
print("{clicked.state}: {clicked.run.length()} command")
```

```text output
1: 1 command
```

A sound command goes in a list of an app's or a page's commands as it is (`[play(...)]`): it becomes their `Sound` command. `app.test()` and `page.test()` play nothing; their `run` shows the commands, and `to_string()` on a `SoundCommand` shows what it would do.

| Call | What it does |
| --- | --- |
| `play(file, volume = 1.0, loop = false, channel = "", pitch = 1.0, pan = 0.0, fade = 0.0)` | Plays `file` at `volume` (0 to 1), over and over when `loop` (with no gap). On a named `channel` it replaces what plays there (music, a voice); on `""`, sounds play over each other, up to 32 at once (the oldest gives way). `pitch` plays it faster and higher (2.0 is an octave up) or slower and lower; `pan` places it from the left (-1) to the right (1); `fade` brings it in over that many seconds, and on a channel fades out what played there over the same time (a crossfade). |
| `stop(channel = "", fade = 0.0)` | Stops what plays on `channel`; every sound when it is `""`. With `fade`, fades it out over that many seconds. |
| `volume(level, channel = "")` | Sets the volume of `channel` (0 to 1), for what plays on it now and later; of everything when it is `""`. |

```destrier
from graphics import asset
from sound import play, stop, volume

print(play(asset("sounds/ding.wav")).to_string())
print(play(asset("sounds/tune.ogg"), channel = "music", loop = true, volume = 0.5).to_string())
print(play(asset("sounds/ding.wav"), volume = 0.6, pitch = 1.2, pan = -0.5).to_string())
print(volume(0.0, channel = "music").to_string())
print(stop("music", fade = 2.0).to_string())
print(stop().to_string())
```

```text output
play wav 17684 bytes volume 1.0
play ogg 17599 bytes on music volume 0.5 looped
play wav 17684 bytes volume 0.6 pitch 1.2 pan -0.5
volume on music 0.0
stop on music fade 2.0
stop all
```

Music for a game: one track on a channel, looping, crossfading to the next one, and turned off from a settings screen:

```destrier check
from graphics import Step, asset
from sound import play, stop, volume

fun music_on(game: Int) -> Step<Int, Int> {
    Step(game, [play(asset("sounds/tune.ogg"), channel = "music", loop = true, volume = 0.3, fade = 2.0)])
}

fun music_off(game: Int) -> Step<Int, Int> {
    Step(game, [stop("music", fade = 1.0)])
}

fun mute(game: Int) -> Step<Int, Int> {
    Step(game, [volume(0.0)])
}
```

## Files

WAV files hold PCM samples of 8, 16, 24 or 32 bits, or 32-bit floats; Ogg files hold Vorbis. Any rate and any number of channels play (mono in both speakers; of more than two channels, the first two). An Ogg file is decoded while it plays, a piece at a time, so a long piece of music takes little memory; WAV samples are read straight from the file. A file that is neither, or a WAV file of another kind, plays nothing and writes one line on standard error. `play` notes the file's kind (`format` is `"wav"`, `"ogg"`, or `""`).

## In a page

Browsers let a page make sound only after the person has clicked, tapped or pressed a key: sounds started before that wait for it (music started with the page starts at the first click). The page's script then asks the program's mixer for samples a little ahead of time, only while something plays.

## In a program of its own

A program with no window or page does its commands with `perform`, and waits with `wait(channel = "")` until the sounds on `channel` end (on `""`, every sound that does not loop); otherwise it could end before they are heard:

```destrier check
from graphics import asset
from sound import play, perform, wait

perform([play(asset("sounds/ding.wav"))])
wait()
```

## Running

On the desktop, sound goes through SDL3, loaded when the first sound plays, as for [windows](graphics.md#running-apps): install it, or set `DESTRIER_GRAPHICS_LIBRARIES` to the folder that holds it. When it cannot be loaded, or there are no speakers, the program says so once on standard error and goes on, silent.

With `DESTRIER_SOUND_CAPTURE` set to a path, a program opens no speakers: what it plays is mixed into that file (a WAV of 32-bit floats, stereo, 48,000 Hz). An app captured with `DESTRIER_GRAPHICS_CAPTURE` moves its sound on by 1/60 s each frame, and `wait` mixes until the sounds it waits for end. Tests use it.
