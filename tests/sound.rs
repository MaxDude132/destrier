//! The `sound` module's mixer, heard for real without speakers: programs
//! are built with `dst build`, then run with `DESTRIER_SOUND_CAPTURE` set, so
//! that what they play is mixed into a WAV file, which the tests read.

use std::path::{Path, PathBuf};
use std::process::Command;

const RATE: usize = 48000;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn work(name: &str) -> PathBuf {
    let work = std::env::temp_dir().join(format!("destrier-sound-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("sounds")).expect("a temporary directory");
    for file in ["beep.wav", "ding.wav", "tune.ogg"] {
        std::fs::copy(
            root().join("tests/cases/run/sounds").join(file),
            work.join("sounds").join(file),
        )
        .expect("the test sounds");
    }
    work
}

/// Builds and runs `source` in `folder`; the left channel of what it played.
fn heard(folder: &Path, source: &str) -> Vec<f32> {
    std::fs::write(folder.join("program.dst"), source).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["build", "program.dst"])
        .current_dir(folder)
        .output()
        .expect("dst runs");
    assert!(
        built.status.success(),
        "the program does not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let captured = folder.join("heard.wav");
    let ran = Command::new(folder.join("program"))
        .env("DESTRIER_SOUND_CAPTURE", &captured)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .output()
        .expect("the program runs");
    assert!(
        ran.status.success(),
        "the program failed:\n{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let bytes = std::fs::read(&captured).expect("the capture was written");
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 3, "floats");
    assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2, "stereo");
    let size = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
    assert_eq!(size, bytes.len() - 44, "the header counts the samples");
    bytes[44..]
        .chunks_exact(8)
        .map(|frame| f32::from_le_bytes(frame[..4].try_into().unwrap()))
        .collect()
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |most, sample| most.max(sample.abs()))
}

fn crossings(samples: &[f32]) -> usize {
    samples
        .windows(2)
        .filter(|pair| (pair[0] < 0.0) != (pair[1] < 0.0))
        .count()
}

fn seconds(at: f64) -> usize {
    (at * RATE as f64) as usize
}

#[test]
fn a_program_plays_wav_and_ogg_files_and_waits_for_them() {
    let work = work("files");
    let left = heard(
        &work,
        r#"from graphics import asset
from sound import play, perform, wait

beep = asset("sounds/beep.wav")
perform([play(beep)])
wait()
perform([play(asset("sounds/ding.wav"))])
wait()
perform([play(asset("sounds/tune.ogg"))])
wait()
"#,
    );
    // 0.1 s of 440 Hz (88 sign changes), then the ding (0.4 s at 22,050 Hz,
    // played at 48,000), then the tune (4 s at 44,100 Hz). Waits go by
    // 1/60 s, so each sound ends within a 60th of a second of its length.
    let frames = left.len();
    let expected = 0.1 + 0.4 + 4.0;
    assert!(
        frames >= seconds(expected) && frames <= seconds(expected + 3.0 / 60.0),
        "{frames} frames"
    );
    let beep = &left[..4800];
    assert!((peak(beep) - 0.5).abs() < 0.01, "{}", peak(beep));
    assert!((86..=90).contains(&crossings(beep)), "{}", crossings(beep));
    let ding_start = seconds(0.1);
    let ding = &left[ding_start + seconds(1.0 / 60.0)..ding_start + seconds(0.4)];
    assert!(peak(ding) > 0.3, "{}", peak(ding));
    // The ding's 1,320 Hz, resampled: about 2,640 sign changes a second.
    let tenth = &ding[..seconds(0.1)];
    assert!(
        (250..=280).contains(&crossings(tenth)),
        "{}",
        crossings(tenth)
    );
    let tune = &left[seconds(0.6)..seconds(4.4)];
    assert!(peak(tune) > 0.3, "{}", peak(tune));
    assert!(peak(&left[frames - 100..]) < 0.05);
}

#[test]
fn channels_replace_stop_and_set_volumes() {
    let work = work("channels");
    let left = heard(
        &work,
        r#"from graphics import asset
from sound import play, stop, volume, perform, wait

beep = asset("sounds/beep.wav")
tune = asset("sounds/tune.ogg")
// Two beeps at once add up.
perform([play(beep), play(beep)])
wait()
// The music loops: `wait()` waits for the beep alone.
perform([play(tune, channel = "music", loop = true), play(beep, volume = 0.0)])
wait()
// A sound on the music's channel replaces it; then it stops.
perform([play(beep, channel = "music")])
wait("music")
perform([stop("music"), volume(0.5), play(beep)])
wait()
perform([volume(1.0), volume(0.0, channel = "voice"), play(beep, channel = "voice"), play(beep, volume = 0.2)])
wait()
"#,
    );
    let piece = |from: f64, to: f64| peak(&left[seconds(from)..seconds(to).min(left.len())]);
    let step = 1.0 / 60.0;
    // Each `wait` ends within a 60th of a second after its sound.
    let mut at = 0.0;
    assert!((piece(at, at + 0.1) - 1.0).abs() < 0.01, "two beeps");
    at += 0.1 + step;
    assert!(piece(at, at + 0.1) > 0.1, "the tune, under a silent beep");
    at += 0.1 + step;
    assert!((piece(at, at + 0.1) - 0.5).abs() < 0.01, "the beep replaced the tune");
    at += 0.1 + step;
    assert!((piece(at, at + 0.1) - 0.25).abs() < 0.01, "half the volume");
    at += 0.1 + step;
    assert!((piece(at, at + 0.1) - 0.1).abs() < 0.01, "a silent channel");
}
