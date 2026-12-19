#!/usr/bin/env python3
"""Writes the sound module's example files (public domain, like this script):

- examples/sounds/ding.wav: a bell-like ding, 0.4 s, 16-bit mono at 22,050 Hz
  (so that playing it resamples);
- examples/sounds/tune.ogg: four bars of a small tune, 4 s, stereo Ogg
  Vorbis at 44,100 Hz, made to loop (needs ffmpeg with libvorbis);
- tests/cases/run/sounds/: the same two, and beep.wav (0.1 s of 440 Hz,
  32-bit float stereo at 48,000 Hz) for the tests.

    python3 scripts/make-example-sounds.py
"""
import math
import struct
import subprocess
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parent.parent


def wav(path, frames, rate, channels, bits):
    """`frames`: a list of tuples of samples from -1 to 1."""
    if bits == 32:
        data = b"".join(struct.pack("<" + "f" * channels, *frame) for frame in frames)
        format_tag = 3
    else:
        data = b"".join(
            struct.pack("<" + "h" * channels, *(round(sample * 32767) for sample in frame))
            for frame in frames
        )
        format_tag = 1
    block = channels * bits // 8
    header = b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVEfmt "
    header += struct.pack("<IHHIIHH", 16, format_tag, channels, rate, rate * block, block, bits)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(header + b"data" + struct.pack("<I", len(data)) + data)


def ding():
    rate = 22050
    frames = []
    for index in range(int(rate * 0.4)):
        t = index / rate
        fade = math.exp(-t * 9) * min(1.0, t * 400)
        value = 0.5 * math.sin(2 * math.pi * 1320 * t) + 0.25 * math.sin(2 * math.pi * 2640 * t)
        frames.append((value * fade,))
    return frames, rate


def tune():
    rate = 44100
    notes = [523.25, 659.25, 783.99, 659.25, 587.33, 698.46, 880.0, 698.46,
             523.25, 659.25, 783.99, 1046.5, 783.99, 659.25, 587.33, 523.25]
    step = 0.25
    frames = []
    for index in range(int(rate * step * len(notes))):
        t = index / rate
        note = notes[int(t / step)]
        within = t - int(t / step) * step
        fade = min(1.0, within * 200) * math.exp(-within * 6)
        value = 0.3 * math.sin(2 * math.pi * note * t) * fade
        bass = 0.15 * math.sin(2 * math.pi * notes[int(t / 1.0) * 4] / 2 * t)
        frames.append((value + bass, value * 0.8 + bass))
    return frames, rate


def ogg(path, frames, rate):
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder) / "tune.wav"
        wav(source, frames, rate, 2, 16)
        path.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["ffmpeg", "-loglevel", "error", "-y", "-i", str(source), "-map_metadata", "-1",
             "-c:a", "libvorbis", "-q:a", "0", "-fflags", "+bitexact", str(path)],
            check=True,
        )


ding_frames, ding_rate = ding()
tune_frames, tune_rate = tune()
for folder in [root / "examples/sounds", root / "tests/cases/run/sounds"]:
    wav(folder / "ding.wav", ding_frames, ding_rate, 1, 16)
    ogg(folder / "tune.ogg", tune_frames, tune_rate)
beep = [(0.5 * math.sin(2 * math.pi * 440 * index / 48000),) * 2 for index in range(4800)]
wav(root / "tests/cases/run/sounds/beep.wav", beep, 48000, 2, 32)
