# Sound

```destrier check
from sound import SoundCommand, play, queue, tune, stop, volume, tone, Wave, ready, perform, wait, sound_role, SoundRole, encode, encode_wav, AudioFormat
```

The `sound` module plays short sounds and music: in [graphics](graphics.md) apps, in [pages](browser.md), and in programs of their own. Files are **WAV** or **Ogg Vorbis**, given as bytes, usually embedded in the program with `asset` (see [graphics](graphics.md#images)). The runtime decodes and mixes them itself, the same way on the desktop (through SDL3) and in a browser (through Web Audio).

## Sounds as commands

`play`, `queue`, `tune`, `stop` and `volume` give a `SoundCommand`, a plain value. An app's or a page's `update` returns them in its `Step`, like its other commands, and the runtime plays them after the update:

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
| `play(file, volume = 1.0, loop = false, channel = "", pitch = 1.0, pan = 0.0, fade = 0.0, after = none)` | Plays `file` at `volume` (0 to 1), over and over when `loop` (with no gap). On a named `channel` it replaces what plays there (music, a voice); on `""`, sounds play over each other, up to 32 at once (the oldest gives way; sounds that wait for their time are not counted). `pitch` plays it faster and higher (2.0 is an octave up) or slower and lower; `pan` places it from the left (-1) to the right (1); `fade` brings it in over that many seconds, and on a channel fades out what played there over the same time (a crossfade). |
| `play(..., channel = "music", after = 4.8)` | Starts that many seconds after the channel's last sound started, or will start ([below](#at-an-exact-time)). |
| `queue(file, channel, volume = 1.0, loop = false, pitch = 1.0, pan = 0.0)` | Plays `file` on `channel` when what plays there ends, with no gap: pieces cut from one sound join as if it were whole. Any number of sounds can wait. |
| `tune(channel, pitch = none, volume = none, pan = none, glide = 0.05)` | Changes what plays on `channel` (`""`: every sound) while it plays: each value given is reached over `glide` seconds, without a click or a new start. Nothing when the channel is silent. |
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

## At an exact time

A sound starts when the command runs, which is not exact: a timer's message comes a little late, and samples are mixed a few hundredths of a second ahead. Two commands join sounds to the sample instead, whenever they are given:

- `play(second, channel = "music", after = 4.8)` starts 4.8 seconds after the **start** of the channel's last sound. The first one goes on under it to its own end, so its last notes ring; a loop, which has no end, stops there (fading out over `fade`). Given late, it starts at once; when nothing has played on the channel, the seconds count from now.
- `queue(second, "music")` starts at the **end** of the channel's last sound; a loop ends with the time it is playing.

Both can be given again before the first ends: each counts from the one before it. `stop("music")` and a plain `play` on the channel forget the sounds that wait.

```destrier check
from graphics import Step, asset
from sound import play, queue

fun begin(game: Int) -> Step<Int, Int> {
    round = asset("sounds/tune.ogg")
    // Three rounds of two bars at 100 beats a minute, then the end.
    Step(
        game,
        [
            play(round, channel = "music"),
            play(round, channel = "music", after = 4.8),
            play(round, channel = "music", after = 4.8),
            queue(asset("sounds/ding.wav"), "music"),
        ],
    )
}
```

## Changing a sound while it plays

An engine whose note follows the speed is one loop, tuned at each step of the game:

```destrier check
from graphics import Step, asset
from sound import play, tune

fun start_engine(speed: Float) -> Step<Float, Int> {
    Step(speed, [play(asset("sounds/ding.wav"), channel = "engine", loop = true, volume = 0.3)])
}

fun drive(speed: Float) -> Step<Float, Int> {
    Step(speed, [tune("engine", pitch = 0.6 + speed / 100.0, volume = 0.3 + speed / 400.0)])
}
```

`volume` here is the sound's own, as `play` gave it; the channel's (`volume(level, channel)`) still multiplies it.

## Tones

`tone(wave, from = 440.0, to = none, seconds = 0.2, volume = 1.0, fade = none)` makes a short effect without a file: the bytes of a WAV file, for `play`. `wave` is a `Wave`: `Sine`, `Triangle`, `Square`, `Sawtooth` (each harsher than the one before) or `Noise` (a hiss, darker at a low note). The note is `from` hertz and slides to `to`; the sound fades out over its last `fade` seconds, or over its whole length.

```destrier
from sound import Wave, play, tone

jump = tone(Wave.Square, 220.0, to = 660.0, seconds = 0.15, volume = 0.4)
crash = tone(Wave.Noise, 300.0, to = 40.0, seconds = 0.6)
print(play(jump).to_string())
print(crash.length())
```

```text output
play wav 13274 bytes volume 1.0
52964
```

It is a function like another, which works out 44,100 samples for each second: make a sound once and keep it, rather than at each `play`.

## Files

WAV files hold PCM samples of 8, 16, 24 or 32 bits, or 32-bit floats; Ogg files hold Vorbis. Any rate and any number of channels play (mono in both speakers; of more than two channels, the first two). An Ogg file is decoded while it plays, a piece at a time, so a long piece of music takes little memory; WAV samples are read straight from the file. A file that is neither, or a WAV file of another kind, plays nothing and writes one line on standard error. `play` notes the file's kind (`format` is `"wav"`, `"ogg"`, or `""`).

## Samples as a file

`encode(samples, rate = 44100, channels = 1, format = AudioFormat.Flac)` makes a sound file of samples worked out by the program, to share, save or send. A sample is a `Float` from -1.0 to 1.0 (beyond, it is cut), `rate` of them a second; with several `channels` (up to 8), the samples of one moment follow each other: left, right, left.

- `AudioFormat.Flac` loses nothing and is smaller: about half the size of a WAV file for music, less for simple sounds. Browsers, phones and most chat apps play it.
- `AudioFormat.Wav` holds every sample as it is.
- `AudioFormat.Mp3` is much smaller and nearly the same to the ear: what sounds hide is left out. Everything that plays sound files plays it. It takes one or two channels, at 8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100 or 48000 samples a second; anything else is a panic.
- `AudioFormat.Ogg` (Ogg Vorbis) also leaves out what sounds hide, at any rate and up to 8 channels. Games and browsers read it, but not older versions of Safari.

WAV and FLAC files hold 16 bits a sample. `play` reads WAV and Ogg files, not FLAC or MP3.

```destrier
from sound import AudioFormat, encode

fun note(index: Int) -> Float {
    (index.to_float() * 440.0 * 2.0 * Float.pi() / 44100.0).sine() * 0.5
}

samples = (0..44100).to_list().map(note)
print(encode(samples, format = AudioFormat.Wav).length())
print(encode(samples).length() < 30000)
```

```text output
88244
true
```

`bitrate = 192` sets the size of MP3 and Ogg files: thousands of bits for each second of sound, all channels together, from 8 to 320. 192 is 1.4 MB a minute; 128 is enough for most music, and 64 for speech. An MP3 file takes the nearest bitrate that MP3 has for its rate. An Ogg file of a simple sound comes out smaller than asked, and a very short one larger, since it starts with 2 KB of tables.

```destrier
from sound import AudioFormat, encode

fun note(index: Int) -> Float {
    (index.to_float() * 440.0 * 2.0 * Float.pi() / 44100.0).sine() * 0.5
}

samples = (0..44100).to_list().map(note)
print(encode(samples, format = AudioFormat.Mp3, bitrate = 128).length() < 20000)
print(encode(samples, format = AudioFormat.Ogg, bitrate = 128).length() < 20000)
```

```text output
true
true
```

`encode_wav(wav, format = AudioFormat.Flac, bitrate = 192)` makes the same files from the bytes of a WAV file. A long sound made a piece at a time into such a file is then never a list of `Float`s, which take several times more room. The file keeps its rate and its channels. It fails with a `SoundError` when the bytes are not a WAV file of 8, 16, 24 or 32 bits a sample, or when the format does not take its rate or its channels.

```destrier
from sound import AudioFormat, encode, encode_wav

wav = encode([0.0, 0.5, -0.5, 0.0], format = AudioFormat.Wav)
fun described(wav: Bytes) -> String {
    match encode_wav(wav, AudioFormat.Mp3) {
        Failure(problem) => problem.message
        _ => "an MP3 file"
    }
}

print(described(wav))
print(described("not a sound".to_bytes()))
```

```text output
an MP3 file
not a WAV file that can be read
```

There is no AAC.

## Recording

`record(length)` hears the system's default microphone for a `Duration`, and gives a WAV file (one channel, 16 bits, 44,100 samples a second), or a `SoundError` when there is no microphone or the program may not use it:

```destrier check
from sound import record, SoundError
from files import write_file
from time import Duration

match record(Duration.of_seconds(5)) {
    Failure(error) => print(error.message)
    memo => match write_file("memo.wav", memo) {
        Failure(error) => print("not saved: {error}")
        _ => print("saved")
    }
}
```

It waits until the time has passed, so an app or a page uses the [`record` command](device.md#the-microphone) instead, which goes on until `stop_recording`.

## In a page

Browsers let a page make sound only after the person has clicked, tapped or pressed a key: sounds started before that wait for it (music started with the page starts at the first click). The mixing is done on the browser's own sound thread (an AudioWorklet, with a copy of the program made at that first click), so sounds go on without a hole however long an `update` takes. In a browser without AudioWorklet, the page mixes, 0.15 seconds ahead: a longer `update` is then heard as a silence, unless it hands its work over (see [Long work](browser.md#long-work)).

## A silent iPhone

An iPhone or an iPad whose ring switch is on silent mutes the sounds of apps and of pages, unless they say that sound is what they are for. `sound_role(SoundRole.Playback)`, among an app's first commands, says so; `SoundRole.Ambient` is the other way, the default. In a page it needs Safari 16.4 or later. Elsewhere it does nothing.

```destrier check
from ui import App, Ui, Step, text
from sound import sound_role, SoundRole

fun view(state: Int) -> Ui<Int> {
    text("A player")
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(state)
}

App(0, view, update, run = [sound_role(SoundRole.Playback)])
```

## In a program of its own

A program with no window or page does its commands with `perform`, and waits with `wait(channel = "")` until the sounds on `channel` end (on `""`, every sound that does not loop); otherwise it could end before they are heard:

```destrier check
from graphics import asset
from sound import play, perform, wait

perform([play(asset("sounds/ding.wav"))])
wait()
```

When the program has something else to do without sound (another player, a message), it asks first: `ready()` opens the speakers and gives `Unit ! SoundError`, whose `message` says what is missing.

```destrier check
from files import read_bytes
from sound import play, perform, ready, wait

match ready() {
    Failure(error) => print("open piece.wav in a player ({error.message})")
    _ => {
        perform([play(read_bytes("piece.wav")!)])
        wait()
    }
}
```

## Running

On the desktop, sound goes through SDL3, loaded when the first sound plays, as for [windows](graphics.md#running-apps): install it, or set `DESTRIER_GRAPHICS_LIBRARIES` to the folder that holds it. When it cannot be loaded, or there are no speakers, the program says so once on standard error and goes on, silent; a program that called `ready` has the reason, and nothing is written.

With `DESTRIER_SOUND_CAPTURE` set to a path, a program opens no speakers: what it plays is mixed into that file (a WAV of 32-bit floats, stereo, 48,000 Hz). An app captured with `DESTRIER_GRAPHICS_CAPTURE` moves its sound on by 1/60 s each frame, and `wait` mixes until the sounds it waits for end. Tests use it.
