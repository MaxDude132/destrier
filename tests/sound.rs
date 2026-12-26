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

/// Builds and runs `source` in `folder`; the left channel of what it played
/// (also kept in `heard.wav`).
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
        .as_chunks::<8>()
        .0
        .iter()
        .map(|frame| f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
        .collect()
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0, |most, sample| most.max(sample.abs()))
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
    assert!(
        (piece(at, at + 0.1) - 0.5).abs() < 0.01,
        "the beep replaced the tune"
    );
    at += 0.1 + step;
    assert!((piece(at, at + 0.1) - 0.25).abs() < 0.01, "half the volume");
    at += 0.1 + step;
    assert!((piece(at, at + 0.1) - 0.1).abs() < 0.01, "a silent channel");
}

/// Both channels of what a program played.
fn heard_stereo(folder: &Path, source: &str) -> (Vec<f32>, Vec<f32>) {
    heard(folder, source);
    let bytes = std::fs::read(folder.join("heard.wav")).unwrap();
    let samples: Vec<f32> = bytes[44..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|sample| f32::from_le_bytes(*sample))
        .collect();
    (
        samples.iter().step_by(2).copied().collect(),
        samples.iter().skip(1).step_by(2).copied().collect(),
    )
}

#[test]
fn pitch_pan_and_fades_change_how_sounds_play() {
    let work = work("shaped");
    let (left, right) = heard_stereo(
        &work,
        r#"from graphics import asset
from sound import play, stop, perform, wait

beep = asset("sounds/beep.wav")
// An octave up: half as long, twice the sign changes.
perform([play(beep, pitch = 2.0)])
wait()
// Panned to the right: nothing on the left.
perform([play(beep, pan = 1.0)])
wait()
// Faded in over the whole beep.
perform([play(beep, fade = 0.1)])
wait()
// A loop faded out over 0.1 s: `wait` sees it end.
perform([play(beep, channel = "music", loop = true), stop("music", fade = 0.1)])
wait("music")
"#,
    );
    let step = seconds(1.0 / 60.0);
    // Each `wait` ends within a 60th of a second after its sound.
    let octave = &left[..seconds(0.05)];
    assert!((peak(octave) - 0.5).abs() < 0.01);
    assert!(
        (86..=90).contains(&crossings(octave)),
        "{}",
        crossings(octave)
    );
    let mut at = seconds(0.05);
    assert!(
        peak(&left[at..at + step]) < 0.01,
        "an octave up ends sooner"
    );
    at += step;
    assert!(peak(&left[at..at + seconds(0.1)]) < 0.001, "panned right");
    assert!((peak(&right[at..at + seconds(0.1)]) - 0.5).abs() < 0.01);
    at += seconds(0.1) + step;
    let faded_in = &left[at..at + seconds(0.1)];
    assert!(peak(&faded_in[..seconds(0.02)]) < 0.11, "quiet at first");
    assert!(peak(&faded_in[seconds(0.08)..]) > 0.38, "louder at the end");
    at += seconds(0.1) + step;
    let faded_out = &left[at..];
    assert!(peak(&faded_out[..seconds(0.02)]) > 0.38, "loud at first");
    assert!(peak(&faded_out[seconds(0.08)..]) < 0.11, "quiet at the end");
    assert!(
        faded_out.len() <= seconds(0.1) + step,
        "{}",
        faded_out.len()
    );
}

#[test]
fn sounds_follow_each_other_to_the_sample() {
    let work = work("timed");
    // The beep is 0.1 s of 440 Hz at 48,000 Hz: 44 whole waves, so two of
    // them joined are 88 waves with nothing to hear between them.
    let left = heard(
        &work,
        r#"from graphics import asset
from sound import play, queue, perform, wait

beep = asset("sounds/beep.wav")
perform([play(beep, channel = "a"), queue(beep, "a"), queue(beep, "a")])
wait()
// Under each other: 0.05 s after the start of the first, then of the second.
perform([play(beep, channel = "b"), play(beep, channel = "b", after = 0.05), play(beep, channel = "b", after = 0.15)])
wait()
// A loop ends with the time it plays, or as the next sound starts.
perform([play(beep, channel = "c", loop = true), queue(beep, "c", volume = 0.5)])
wait("c")
perform([play(beep, channel = "d", loop = true), play(beep, channel = "d", volume = 0.5, after = 0.25)])
wait("d")
"#,
    );
    let step = seconds(1.0 / 60.0);
    let joined = &left[..seconds(0.3)];
    assert!(
        (262..=266).contains(&crossings(joined)),
        "{}",
        crossings(joined)
    );
    for at in (0..joined.len() - 120).step_by(60) {
        assert!(peak(&joined[at..at + 120]) > 0.45, "a gap at {at}");
    }
    // Silent once all three ended.
    assert!(peak(&left[seconds(0.3) + 1..seconds(0.3) + step]) < 0.001);
    let mut at = seconds(0.3) + step;
    // The waits end on a 60th of a second.
    at = at / step * step;
    let part = |from: f64, to: f64| peak(&left[at + seconds(from) + 2..at + seconds(to) - 2]);
    assert!((part(0.0, 0.05) - 0.5).abs() < 0.01);
    assert!((part(0.05, 0.1) - 1.0).abs() < 0.02, "two at once");
    assert!((part(0.1, 0.15) - 0.5).abs() < 0.01);
    assert!(part(0.151, 0.199) < 0.001, "nothing until the third");
    assert!((part(0.2, 0.3) - 0.5).abs() < 0.01, "the third");
}

#[test]
fn many_sounds_wait_in_a_queue() {
    // Issue #489: 48 pieces of 0.1 s, each at a level of its own, then 40
    // sounds over a channel's, of which the oldest over the others give way.
    let work = work("queued");
    let left = heard(
        &work,
        r#"from sound import AudioFormat, SoundCommand, encode, perform, play, queue, wait

fun level(number: Int, count: Int) -> Bytes {
    fun same(index: Int) -> Float { number.to_float() / 128.0 }
    encode((0..count).to_list().map(same), format = AudioFormat.Wav)
}
for number in 1..49 {
    piece = level(number, 4410)
    perform([if number == 1 { play(piece, channel = "piece") } else { queue(piece, "piece") }])
}
wait()
perform([play(level(32, 4410), channel = "music"), queue(level(16, 4410), "music")])
fun over(number: Int) -> SoundCommand { play(level(1, 4410)) }
perform((0..40).to_list().map(over))
wait()
"#,
    );
    let tenth = seconds(0.1);
    for number in 1..49 {
        let part = &left[(number - 1) * tenth + 2..number * tenth - 2];
        let level = number as f32 / 128.0;
        assert!(
            part.iter().all(|sample| (sample - level).abs() < 0.0001),
            "piece {number}: {}",
            part[0]
        );
    }
    let step = seconds(1.0 / 60.0);
    let next = &left[(48 * tenth + 1).div_ceil(step) * step..];
    // The channel's sound, and 31 of the 40 others.
    assert!((next[100] - 63.0 / 128.0).abs() < 0.0001, "{}", next[100]);
    assert!((next[tenth + 100] - 16.0 / 128.0).abs() < 0.0001);
}

#[test]
fn queued_sounds_of_another_rate_join_without_a_click() {
    // Issue #490: a wave at 44,100 Hz cut into pieces, and one that loops
    // (100 whole waves), on an output of 48,000 Hz.
    let work = work("seams");
    let left = heard(
        &work,
        r#"from sound import AudioFormat, SoundCommand, encode, perform, play, queue, stop, wait

fun wave(index: Int) -> Float {
    0.5 * (index.to_float() * 1000.0 * Float.tau() / 44100.0).sine()
}
fun piece(number: Int) -> Bytes {
    encode((number * 10000..(number + 1) * 10000).to_list().map(wave), format = AudioFormat.Wav)
}
fun queued(part: Bytes) -> SoundCommand { queue(part, "piece") }
perform([play(piece(0), channel = "piece")] + (1..8).to_list().map(piece).map(queued))
wait()
around = encode((0..4410).to_list().map(wave), format = AudioFormat.Wav)
perform([play(around, channel = "loop", loop = true), play(around, channel = "loop", after = 0.95)])
wait()
"#,
    );
    let bend = |samples: &[f32]| {
        samples
            .windows(3)
            .map(|three| (three[0] - 2.0 * three[1] + three[2]).abs())
            .fold(0.0, f32::max)
    };
    let joined = (80000.0 / 44100.0 * RATE as f64) as usize;
    assert!(bend(&left[..joined]) < 0.012, "{}", bend(&left[..joined]));
    let step = seconds(1.0 / 60.0);
    let next = &left[(joined + 1).div_ceil(step) * step..];
    let around = &next[..seconds(0.94)];
    assert!(peak(around) > 0.49, "{}", peak(around));
    assert!(bend(around) < 0.012, "{}", bend(around));
}

#[test]
fn a_sound_is_tuned_while_it_plays() {
    let work = work("tuned");
    let (left, right) = heard_stereo(
        &work,
        r#"from graphics import asset
from sound import play, stop, tune, perform, wait

beep = asset("sounds/beep.wav")
perform([
    tune("engine", pitch = 3.0),
    play(beep, channel = "engine", loop = true),
    play(beep, volume = 0.0),
])
wait()
perform([tune("engine", pitch = 2.0, pan = 1.0, glide = 0.0), play(beep, volume = 0.0)])
wait()
perform([tune("engine", volume = 0.0, glide = 0.1), play(beep, volume = 0.0)])
wait()
perform([stop("engine")])
"#,
    );
    let step = 1.0 / 60.0;
    // Tuning a silent channel did nothing: 440 Hz, 880 sign changes a second.
    let before = &left[..seconds(0.1)];
    assert!((86..=90).contains(&crossings(before)));
    // An octave up at once, on the right alone.
    let at = seconds(0.1 + step) + 10;
    let higher = &right[at..at + seconds(0.1)];
    assert!(
        (172..=180).contains(&crossings(higher)),
        "{}",
        crossings(higher)
    );
    assert!(peak(&left[at..at + seconds(0.1)]) < 0.001);
    // Then quieter and quieter, the note going on.
    let at = seconds(2.0 * (0.1 + step)) + 10;
    let fading = &right[at..at + seconds(0.09)];
    assert!(peak(&fading[..seconds(0.01)]) > 0.42);
    assert!(peak(&fading[seconds(0.08)..]) < 0.12);
    assert!(
        fading
            .windows(2)
            .all(|pair| (pair[1] - pair[0]).abs() < 0.07),
        "a click"
    );
}

#[test]
fn a_program_can_ask_whether_sound_can_be_heard() {
    let work = work("ready");
    let program = r#"from sound import ready, perform, play, tone, wait, Wave

match ready() {
    Failure(error) => print("silent: {error.message}")
    _ => print("ready")
}
perform([play(tone(Wave.Sine))])
wait()
"#;
    heard(&work, program);
    let run = |variable: &str, value: &Path| {
        let ran = Command::new(work.join("program"))
            .env(variable, value)
            .env("DESTRIER_CHECK_LEAKS", "1")
            .output()
            .expect("the program runs");
        assert!(ran.status.success());
        (
            String::from_utf8_lossy(&ran.stdout).into_owned(),
            String::from_utf8_lossy(&ran.stderr).into_owned(),
        )
    };
    let (said, _) = run("DESTRIER_SOUND_CAPTURE", &work.join("again.wav"));
    assert_eq!(said, "ready\n");
    // Nowhere to write the capture stands for speakers that are not there:
    // the program says it, and the runtime does not say it again.
    let (said, errors) = run("DESTRIER_SOUND_CAPTURE", &work.join("no/such/folder.wav"));
    assert!(said.starts_with("silent: cannot write "), "{said}");
    assert_eq!(errors, "");
}

/// MP3 and Ogg files made by `encode`, read back by another program's
/// decoder: they hold the same sound, as long, at each kind of rate, alone
/// and in stereo.
#[test]
fn small_files_hold_the_sound_they_were_made_of() {
    if cfg!(windows) {
        // No `cc` there; the encoder is the same C.
        return;
    }
    let work = work("small");
    let decoder = work.join("decode");
    let built = Command::new("cc")
        .args(["-O2", "-w", "-o"])
        .arg(&decoder)
        .arg(root().join("tests/mp3/decode.c"))
        .arg("-lm")
        .output()
        .expect("cc runs");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // One second: a low and a high note, and a knock at its middle.
    std::fs::write(
        work.join("program.dst"),
        r#"from sound import encode, AudioFormat
from files import write_file

fun write(rate: Int, channels: Int, bitrate: Int) -> Unit ! FileError {
    fun frame(index: Int) -> List<Float> {
        t = index.to_float() / rate.to_float()
        knock = if index == rate / 2 { 0.5 } else { 0.0 }
        notes = (t * 440.0 * 6.283185307).sine() * 0.3 + (t * 1710.0 * 6.283185307).sine() * 0.1
        [notes + knock, notes * 0.5 + knock].slice(0, channels)
    }
    samples = (0..rate).to_list().flat_map(frame)
    mp3 = encode(samples, rate, channels, AudioFormat.Mp3, bitrate)
    ogg = encode(samples, rate, channels, AudioFormat.Ogg, bitrate)
    write_file("{rate}-{channels}.mp3", mp3)!
    write_file("{rate}-{channels}.ogg", ogg)!
}

write(44100, 1, 128)!
write(48000, 2, 192)!
write(22050, 2, 96)!
write(8000, 1, 32)!
"#,
    )
    .unwrap();
    let ran = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["run", "program.dst"])
        .current_dir(&work)
        .env("DESTRIER_CHECK_LEAKS", "1")
        .output()
        .expect("dst runs");
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let sounds = [(44100, 1), (48000, 2), (22050, 2), (8000, 1)];
    // Decoders give an MP3's sound 1,057 samples late (the first frame
    // tells players, which leave them out).
    let kinds = [("mp3", 1057), ("ogg", 0)];
    for ((rate, channels), (kind, late)) in sounds
        .into_iter()
        .flat_map(|sound| kinds.map(|kind| (sound, kind)))
    {
        let name = format!("{rate}-{channels}.{kind}");
        let heard = work.join("heard.f32");
        let read = Command::new(&decoder)
            .arg(work.join(&name))
            .arg(&heard)
            .output()
            .expect("the decoder runs");
        assert_eq!(
            String::from_utf8_lossy(&read.stdout),
            format!("{rate} {channels} 0\n"),
            "{name}"
        );
        let heard: Vec<f64> = std::fs::read(&heard)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes) as f64)
            .collect();
        if kind == "ogg" {
            assert_eq!(heard.len(), rate * channels, "{name}");
        }
        let (mut sound, mut noise) = (0.0, 0.0);
        for index in 0..rate * channels {
            let t = (index / channels) as f64 / rate as f64;
            let side = if index % channels == 0 { 1.0 } else { 0.5 };
            let knock = if index / channels == rate / 2 {
                0.5
            } else {
                0.0
            };
            let turn = std::f64::consts::TAU * t;
            let sample = ((440.0 * turn).sin() * 0.3 + (1710.0 * turn).sin() * 0.1) * side + knock;
            let away = sample - heard[index + late * channels];
            sound += sample * sample;
            noise += away * away;
        }
        let decibels = 10.0 * (sound / noise).log10();
        assert!(decibels > 25.0, "{name}: {decibels:.1} dB");
    }
    let _ = std::fs::remove_dir_all(&work);
}
