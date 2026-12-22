# MIDI files

`from midi import MidiFile, Event, note, MidiError`

The `midi` module writes standard MIDI files from notes and reads them back. A file holds tracks, and a track is a list of events. Every event says when it happens, in ticks from the start of the track; a note also holds its length, so nothing pairs "note on" with "note off" by hand.

```destrier
from midi import MidiFile, Event, note

melody = [
    Event.Tempo(0, 96.0),
    Event.Instrument(0, 73, 0),
    note(0, 480, 60),
    note(480, 480, 64),
    note(960, 960, 67, velocity = 100),
]
bytes = MidiFile([melody]).to_bytes()
print(bytes.length())

fun pitch(event: Event) -> Int? {
    match event {
        Event.Note { at, length, pitch, velocity, channel } => pitch
        _ => none
    }
}

match MidiFile.read(bytes) {
    Failure(problem) => print(problem)
    file => print(file.tracks.map(pitches))
}

fun pitches(track: List<Event>) -> List<Int> {
    track.map(pitch).present()
}
```

```text output
63
[[60, 64, 67]]
```

Write the bytes with `write_file("song.mid", bytes)` and read them with `read_bytes("song.mid")` of [`files`](files-and-paths.md).

## `MidiFile`

| Member | Gives | |
| --- | --- | --- |
| `tracks` | `List<List<Event>>` | Each track's events; they may be in any order |
| `ticks_per_beat` | `Int` | Ticks in a quarter note, 480 unless given |
| `to_bytes()` | `Bytes` | The file: format 0 for one track, format 1 (tracks played together) for more |
| `MidiFile.read(data)` | `MidiFile ! MidiError` | The file `data` holds, each track in the order of time |

`read` takes files of format 0 and 1. It skips aftertouch, channel pressure and system exclusive messages. It refuses, with a `MidiError` whose `message` says why, files of format 2, files timed in frames per second (SMPTE), and files that are cut short. A note that never ends lasts to the end of its track.

## `Event`

| Event | |
| --- | --- |
| `Note { at, length, pitch, velocity, channel }` | A note; pitch 60 is middle C. `note(at, length, pitch, velocity = 80, channel = 0)` makes one |
| `Tempo { at, beats_per_minute }` | Quarter notes per minute from here on; 120 before any |
| `TimeSignature { at, beats, unit }` | `TimeSignature(0, 6, 8)` for 6/8 |
| `Instrument { at, program, channel }` | The channel's General MIDI program, counted from 0 (0 is the grand piano) |
| `Control { at, controller, value, channel }` | A controller: 7 is the volume, 10 the pan, 64 the sustain pedal |
| `PitchBend { at, value, channel }` | From -8192 to 8191; 0 is the middle |
| `Name { at, text }` | The name of the track |
| `Meta { at, kind, data }` | Any other meta event, by its kind: 1 is text, 5 a lyric, 6 a marker |

Channels are 0 to 15 (9 is the drums); pitches, velocities, programs and controller values are 0 to 127. `event.tick()` is the event's `at`, whatever its kind.
