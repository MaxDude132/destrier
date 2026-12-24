//! Apps of the `graphics` module drawn for real, without a window: the
//! program is built with `dst build`, then run with
//! `DESTRIER_GRAPHICS_CAPTURE` set, so that it draws its frames off screen
//! and writes the last one to a PNG, which the tests look at.
//!
//! Drawing needs wgpu-native (libwgpu_native) and a GPU, or a software one
//! such as Mesa's lavapipe (`apt install mesa-vulkan-drivers`). Point
//! `DESTRIER_GRAPHICS_LIBRARIES` at the folder holding libwgpu_native; without
//! it, or when nothing can draw, the tests print why and pass.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/websocket.rs"]
mod websocket;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn work(name: &str) -> PathBuf {
    let work =
        std::env::temp_dir().join(format!("destrier-graphics-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a temporary directory");
    work
}

/// An image: its width, height and RGBA pixels.
struct Image {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Image {
    fn at(&self, x: usize, y: usize) -> [u8; 4] {
        let at = (y * self.width + x) * 4;
        [
            self.pixels[at],
            self.pixels[at + 1],
            self.pixels[at + 2],
            self.pixels[at + 3],
        ]
    }
}

/// Reads a PNG as the runtime writes them: RGBA, 8 bits, one IDAT chunk of
/// stored (not compressed) deflate blocks, no filters.
fn read_png(path: &Path) -> Image {
    let bytes = std::fs::read(path).expect("the capture was written");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
    let mut at = 8;
    let mut width = 0;
    let mut height = 0;
    let mut data = Vec::new();
    while at + 8 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let kind = &bytes[at + 4..at + 8];
        let body = &bytes[at + 8..at + 8 + length];
        match kind {
            b"IHDR" => {
                width = u32::from_be_bytes(body[0..4].try_into().unwrap()) as usize;
                height = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
                assert_eq!(&body[8..10], &[8, 6], "8 bit RGBA");
            }
            b"IDAT" => data.extend_from_slice(body),
            _ => {}
        }
        at += 12 + length;
    }
    // zlib: a 2 byte header, stored blocks, then the checksum.
    let mut raw = Vec::new();
    let mut at = 2;
    loop {
        let last = data[at] & 1 == 1;
        assert_eq!(data[at] & 6, 0, "a stored block");
        let length = u16::from_le_bytes([data[at + 1], data[at + 2]]) as usize;
        raw.extend_from_slice(&data[at + 5..at + 5 + length]);
        at += 5 + length;
        if last {
            break;
        }
    }
    let row = width * 4 + 1;
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        assert_eq!(raw[y * row], 0, "no filter");
        pixels.extend_from_slice(&raw[y * row + 1..(y + 1) * row]);
    }
    Image {
        width,
        height,
        pixels,
    }
}

/// Builds `file` (in `folder`) and runs it for `frames` frames off screen;
/// the last frame, or none (with why) when nothing here can draw.
fn capture(folder: &Path, file: &str, frames: u32) -> Option<Image> {
    capture_with(folder, file, frames, &[])
}

/// [`capture`], with more variables set for the program.
fn capture_with(
    folder: &Path,
    file: &str,
    frames: u32,
    variables: &[(&str, &Path)],
) -> Option<Image> {
    let Some(libraries) = std::env::var_os("DESTRIER_GRAPHICS_LIBRARIES") else {
        eprintln!("skipped: DESTRIER_GRAPHICS_LIBRARIES does not name the folder of wgpu-native");
        return None;
    };
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["build", file])
        .current_dir(folder)
        .output()
        .expect("dst runs");
    assert!(
        built.status.success(),
        "{file} does not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let program = folder.join(Path::new(file).file_stem().unwrap());
    let shot = folder.join("shot.png");
    let ran = Command::new(&program)
        .env("DESTRIER_GRAPHICS_LIBRARIES", libraries)
        .env("DESTRIER_GRAPHICS_CAPTURE", &shot)
        .env("DESTRIER_GRAPHICS_FRAMES", frames.to_string())
        .envs(variables.iter().copied())
        .output()
        .expect("the program runs");
    let errors = String::from_utf8_lossy(&ran.stderr);
    if !ran.status.success() && (errors.contains("cannot load") || errors.contains("no GPU")) {
        eprintln!("skipped: nothing here can draw:\n{errors}");
        return None;
    }
    assert!(ran.status.success(), "the app failed:\n{errors}");
    Some(read_png(&shot))
}

/// Whether `pixel` is within `slack` of `expected` in each of red, green
/// and blue.
fn near(pixel: [u8; 4], expected: [u8; 3], slack: u8) -> bool {
    (0..3).all(|index| pixel[index].abs_diff(expected[index]) <= slack)
}

/// A model's nodes, skin and shape at a moment of its animation, and the
/// slopes of a normal map.
#[test]
fn models_move_and_have_bumps() {
    let work = work("moving");
    for file in ["wave.glb", "bumps.png"] {
        std::fs::copy(
            root().join("tests/cases/run/models").join(file),
            work.join(file),
        )
        .unwrap();
    }
    std::fs::write(
        work.join("moving.dst"),
        r##"from graphics import App, Camera, Light, Material, Scene, Step, Vector
from graphics import asset, model, plane, scene, scene3d

fun draw(state: Int) -> Scene<Int> {
    file = asset("wave.glb")
    light = Light(direction = Vector(-1.0, -1.0, -1.0))
    scene {
        scene3d(Camera(eye = Vector(0.0, 0.0, 10.0)), light) {
            model(file, at = Vector(0.0, 1.8, 0.0))
            model(file, at = Vector(0.0, -1.0, 0.0), seconds = 5.0)
            plane(
                at = Vector(0.0, -3.0, 0.0),
                rotate = Vector(1.5708, 0.0, 0.0),
                width = 4.0,
                depth = 1.5,
                material = Material(normal_map = asset("bumps.png")),
            )
        }
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(state)
}

app = App(0, draw, update)
app.start()
"##,
    )
    .unwrap();
    let Some(image) = capture(&work, "moving.dst", 2) else {
        return;
    };
    // Ten metres away, a metre is about 64 pixels, from the middle.
    let at = |x: f64, y: f64| {
        let scale = 300.0 / (10.0 * 25f64.to_radians().tan());
        image.at((400.0 + x * scale) as usize, (300.0 - y * scale) as usize)
    };
    let red = |[r, g, b, _]: [u8; 4]| r > 80 && g < 60 && b < 60;
    let green = |[r, g, b, _]: [u8; 4]| g > 80 && r < 60 && b < 90;
    let blue = |[r, g, b, _]: [u8; 4]| b > 80 && r < 80 && g < 90;
    // At rest: the strip is upright, the squares beside its foot.
    assert!(red(at(-2.0, 1.8)) && green(at(0.0, 3.6)) && blue(at(2.0, 1.8)));
    assert!(!blue(at(2.6, 1.8)) && !green(at(-0.8, 2.8)));
    // One second into the animation (of two, for the third time): the red
    // square is a metre up, the strip bent to the left, the blue square twice
    // as large.
    assert!(red(at(-2.0, 0.0)) && !red(at(-2.0, -1.0)), "the red square");
    assert!(
        green(at(-0.8, 0.0)) && !green(at(0.0, 0.9)),
        "the green strip"
    );
    assert!(blue(at(2.6, -1.0)), "the blue square");
    // The flat plane has light and dark places.
    let mut shades: Vec<u8> = (0..200)
        .map(|step| at(-1.9 + f64::from(step) * 0.019, -2.85)[0])
        .collect();
    shades.sort_unstable();
    assert!(
        shades[190] > shades[10].saturating_add(60),
        "the bumps: {} to {}",
        shades[10],
        shades[190]
    );
}

/// Emoji in their colors and Arabic letters, from the system's fonts (on
/// macOS, by CoreText).
#[test]
fn emoji_and_arabic_come_from_the_system() {
    let folder = Path::new("/usr/share/fonts/truetype");
    if cfg!(target_os = "linux")
        && !(folder.join("noto/NotoColorEmoji.ttf").exists()
            && folder.join("dejavu/DejaVuSans.ttf").exists())
    {
        eprintln!("skipped: no Noto Color Emoji and DejaVu Sans here");
        return;
    }
    let work = work("emoji");
    std::fs::write(
        work.join("emoji.dst"),
        r##"from graphics import App, scene, label, Color, Scene, Step

fun draw(state: Int) -> Scene<Int> {
    ink = Color(0.0, 0.0, 1.0)
    scene(background = Color(1.0, 1.0, 1.0)) {
        label("😀", 20.0, 20.0, size = 100.0, color = ink)
        label("سلام", 20.0, 220.0, size = 100.0, color = ink)
    }
}

fun update(state: Int, message: Int) -> Step<Int, Int> {
    Step(state)
}

app = App(0, draw, update)
app.start()
"##,
    )
    .unwrap();
    let Some(image) = capture(&work, "emoji.dst", 2) else {
        return;
    };
    let count = |top, wanted: &dyn Fn([u8; 4]) -> bool| {
        let mut found = 0;
        for y in top..top + 160 {
            for x in 0..400 {
                found += u32::from(wanted(image.at(x, y)));
            }
        }
        found
    };
    // A yellow face, not a blue shape.
    let yellow = count(10, &|[r, g, b, _]| r > 200 && g > 140 && b < 120);
    assert!(yellow > 1500, "{yellow} yellow pixels");
    // Blue letters, in one piece: more ink than a box for each would have.
    let blue = count(210, &|[r, g, b, _]| r < 60 && g < 60 && b > 200);
    assert!(blue > 1000, "{blue} blue pixels");
}

#[test]
fn the_spinning_cube_draws_2d_and_3d() {
    let work = work("cube");
    std::fs::copy(
        root().join("examples/spinning_cube.dst"),
        work.join("spinning_cube.dst"),
    )
    .unwrap();
    let Some(image) = capture(&work, "spinning_cube.dst", 3) else {
        return;
    };
    assert_eq!((image.width, image.height), (800, 600));
    // The background (#1f2130), the triangle (#33ccee), the circle (white
    // at 0.8 over the background), and the cube, lit (orange, darker).
    assert!(
        near(image.at(5, 595), [0x1f, 0x21, 0x30], 2),
        "{:?}",
        image.at(5, 595)
    );
    assert!(
        near(image.at(90, 80), [0x33, 0xcc, 0xee], 2),
        "{:?}",
        image.at(90, 80)
    );
    assert!(
        near(image.at(600, 480), [0xd2, 0xd3, 0xd6], 3),
        "{:?}",
        image.at(600, 480)
    );
    let cube = image.at(390, 340);
    assert!(
        cube[0] > 120 && cube[1] > 50 && cube[1] < cube[0] && cube[2] < 60,
        "the cube is orange: {cube:?}"
    );
    // The sphere over the cube is green.
    let sphere = image.at(400, 110);
    assert!(
        sphere[1] > sphere[0] && sphere[1] > sphere[2],
        "the sphere is green: {sphere:?}"
    );
}

#[test]
fn the_gallery_draws_outlines_lines_sprites_textures_lights_and_models() {
    let work = work("gallery");
    std::fs::copy(
        root().join("examples/gallery.dst"),
        work.join("gallery.dst"),
    )
    .unwrap();
    for (folder, file) in [
        ("images", "checker.png"),
        ("images", "blobs.png"),
        ("models", "toys.glb"),
    ] {
        std::fs::create_dir_all(work.join(folder)).unwrap();
        std::fs::copy(
            root().join("examples").join(folder).join(file),
            work.join(folder).join(file),
        )
        .unwrap();
    }
    let Some(image) = capture(&work, "gallery.dst", 3) else {
        return;
    };
    let expect = |x: usize, y: usize, color: [u8; 3], what: &str| {
        let pixel = image.at(x, y);
        assert!(near(pixel, color, 3), "{what} at ({x}, {y}): {pixel:?}");
    };
    expect(5, 595, [0x1b, 0x1e, 0x2b], "the background");
    // The rounded rectangle, its white outline, and its cut corner.
    expect(100, 65, [0x2d, 0x6c, 0xdf], "the rectangle");
    expect(100, 20, [0xff, 0xff, 0xff], "the rectangle's outline");
    expect(21, 21, [0x1b, 0x1e, 0x2b], "the rounded corner");
    // The circle and its outline.
    expect(250, 65, [0x7f, 0xd1, 0x8b], "the circle");
    expect(250, 27, [0x14, 0x53, 0x2d], "the circle's outline");
    // The concave polygon, with its notch.
    expect(330, 65, [0xe6, 0x81, 0x2f], "the polygon");
    expect(390, 65, [0x1b, 0x1e, 0x2b], "the polygon's notch");
    // The zigzag line and the closed one.
    expect(450, 65, [0xf2, 0xc1, 0x4e], "the zigzag");
    expect(620, 30, [0xff, 0xff, 0xff], "the closed line");
    expect(620, 65, [0x1b, 0x1e, 0x2b], "inside the closed line");
    // The sprite sheet's first frame (a red blob), and the tinted checker.
    expect(732, 62, [0xe6, 0x5a, 0x50], "the blob");
    expect(22, 522, [238, 139, 128], "the tinted sprite");
    // The textured box shows both of the checker's colors.
    let row: Vec<[u8; 4]> = (170..350).map(|x| image.at(x, 300)).collect();
    let blue = row
        .iter()
        .filter(|pixel| u16::from(pixel[2]) > u16::from(pixel[0]) + 40)
        .count();
    let light = row
        .iter()
        .filter(|pixel| pixel[0] > 150 && pixel[1] > 150)
        .count();
    assert!(
        blue > 20 && light > 20,
        "the box's texture: {blue} blue, {light} light"
    );
    // The shiny sphere: pink, with white highlights.
    let sphere: Vec<[u8; 4]> = (430..590)
        .step_by(2)
        .flat_map(|x| (200..350).step_by(2).map(move |y| (x, y)))
        .map(|(x, y)| image.at(x, y))
        .collect();
    let highlights = sphere
        .iter()
        .filter(|pixel| pixel[0] > 240 && pixel[1] > 150)
        .count();
    let pink = sphere
        .iter()
        .filter(|pixel| u16::from(pixel[0]) > u16::from(pixel[1]) + 80)
        .count();
    assert!(
        highlights > 50 && pink > 2000,
        "the sphere: {highlights} highlights, {pink} pink"
    );
    // The glTF model's red pyramid, lit.
    let pyramid = image.at(110, 298);
    assert!(
        pyramid[0] > 180 && pyramid[1] < 110 && pyramid[2] < 110,
        "the model's pyramid is red: {pyramid:?}"
    );
    // The lamp lights the floor under it more than far from it.
    let near_lamp = image.at(400, 500);
    let far = image.at(60, 340);
    assert!(
        near_lamp[1] > far[1] + 15,
        "the lamp's light: {near_lamp:?} near, {far:?} far"
    );
}

/// Whether some pixel of the box from (`left`, `top`) to (`right`,
/// `bottom`) is within `slack` of `expected`.
fn any_near(image: &Image, box_: [usize; 4], expected: [u8; 3], slack: u8) -> bool {
    let [left, top, right, bottom] = box_;
    (top..bottom).any(|y| (left..right).any(|x| near(image.at(x, y), expected, slack)))
}

#[test]
fn the_quiz_draws_text_in_2d_and_3d() {
    let work = work("quiz");
    copy_quiz(&work);
    let Some(image) = capture(&work, "quiz.dst", 1) else {
        return;
    };
    // The background, and a button's fill beside its label.
    assert!(
        near(image.at(5, 595), [0x1b, 0x1e, 0x2b], 2),
        "{:?}",
        image.at(5, 595)
    );
    assert!(
        near(image.at(480, 240), [0x3d, 0x5a, 0x80], 2),
        "{:?}",
        image.at(480, 240)
    );
    // The labels' glyphs, white on the button, and the score; the 3D
    // label, yellow over the cube; nothing drawn between the lines of the
    // question.
    assert!(any_near(
        &image,
        [570, 245, 650, 272],
        [0xff, 0xff, 0xff],
        8
    ));
    assert!(any_near(&image, [640, 20, 760, 42], [0x98, 0xc1, 0xd9], 8));
    assert!(any_near(
        &image,
        [110, 150, 270, 215],
        [0xf2, 0xcc, 0x8f],
        8
    ));
    assert!(!any_near(
        &image,
        [470, 70, 760, 86],
        [0xff, 0xff, 0xff],
        60
    ));
    // Smoothed edges: some pixels of a label are between white and the
    // button's blue.
    let between = (245..272).any(|y| {
        (570..650).any(|x| {
            let pixel = image.at(x, y);
            pixel[0] > 0x50 && pixel[0] < 0xe0 && pixel[2] > pixel[0]
        })
    });
    assert!(between, "the glyphs' edges are smoothed");
}

/// The quiz and its sounds, in `work`.
fn copy_quiz(work: &Path) {
    std::fs::copy(root().join("examples/quiz.dst"), work.join("quiz.dst")).unwrap();
    std::fs::create_dir_all(work.join("sounds")).unwrap();
    for file in ["ding.wav", "tune.ogg"] {
        std::fs::copy(
            root().join("examples/sounds").join(file),
            work.join("sounds").join(file),
        )
        .unwrap();
    }
}

#[test]
fn the_quiz_plays_its_tune_as_it_draws() {
    let work = work("quiz-sound");
    copy_quiz(&work);
    let heard = work.join("heard.wav");
    if capture_with(
        &work,
        "quiz.dst",
        30,
        &[("DESTRIER_SOUND_CAPTURE", heard.as_path())],
    )
    .is_none()
    {
        return;
    }
    // Half a second of the tune (30 frames of 1/60 s), at 0.4 of its volume.
    let bytes = std::fs::read(&heard).expect("the sound was captured");
    let samples: Vec<f32> = bytes[44..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|sample| f32::from_le_bytes(*sample))
        .collect();
    assert_eq!(samples.len(), 2 * 24000);
    let peak = samples
        .iter()
        .fold(0.0f32, |most, sample| most.max(sample.abs()));
    assert!(peak > 0.1 && peak < 0.25, "{peak}");
}

#[test]
fn an_app_keeps_what_it_saves_between_runs() {
    let work = work("saves");
    std::fs::write(
        work.join("count.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, save, load

enum Msg {
    Loaded { saved: String? }
    Tick { seconds: Float }
}

fun draw(count: Int) -> Scene<Msg> {
    scene(background = if count >= 1 { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Loaded { saved } => Step((saved ?? "0").to_int() ?? 0)
        Msg.Tick { seconds } => Step(count, [save("count", "{count + 1}")])
    }
}

App(0, draw, update, width = 64, height = 64, on_frame = Msg.Tick, run = [load("count", Msg.Loaded)]).start()
"##,
    )
    .unwrap();
    let data = work.join("data");
    let variables = [("DESTRIER_APP_DATA", data.as_path())];
    // The first run finds nothing (red) and saves 1; the second loads it
    // (green) and saves 2.
    let Some(first) = capture_with(&work, "count.dst", 1, &variables) else {
        return;
    };
    assert!(near(first.at(32, 32), [0xff, 0, 0], 2));
    assert_eq!(std::fs::read_to_string(data.join("count")).unwrap(), "1");
    let second = capture_with(&work, "count.dst", 1, &variables).unwrap();
    assert!(near(second.at(32, 32), [0, 0xff, 0], 2));
    assert_eq!(std::fs::read_to_string(data.join("count")).unwrap(), "2");
    // Saves are written to a new file renamed over the old one: none is
    // left behind.
    let files: Vec<_> = std::fs::read_dir(&data)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["count"]);
}

#[test]
fn an_app_feels_shares_and_keeps_secrets() {
    let work = work("phone");
    std::fs::write(
        work.join("phone.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, haptic, share, save_secret, load_secret, remove_secret
from device import Haptic, SharedFile

enum Msg {
    Loaded { secret: String? }
    Tick { seconds: Float }
}

fun draw(count: Int) -> Scene<Msg> {
    scene(background = if count >= 1 { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Loaded { secret } => Step((secret ?? "0").to_int() ?? 0)
        Msg.Tick { seconds } => {
            note = SharedFile("note.txt", "hello".to_bytes(), "text/plain")
            run = [
                haptic(Haptic.Success),
                share(text = "https://example.com/{count}", title = "A link", files = [note]),
                save_secret("token", "{count + 1}"),
                remove_secret("gone"),
            ]
            Step(count, run)
        }
    }
}

App(0, draw, update, width = 64, height = 64, on_frame = Msg.Tick, run = [load_secret("token", Msg.Loaded)]).start()
"##,
    )
    .unwrap();
    let data = work.join("data");
    let asked = work.join("asked.txt");
    let variables = [
        ("DESTRIER_APP_DATA", data.as_path()),
        ("DESTRIER_PHONE_CAPTURE", asked.as_path()),
    ];
    // The first run finds no secret (red) and keeps 1; the second reads it
    // (green).
    let Some(first) = capture_with(&work, "phone.dst", 1, &variables) else {
        return;
    };
    assert!(near(first.at(32, 32), [0xff, 0, 0], 2));
    let second = capture_with(&work, "phone.dst", 1, &variables).unwrap();
    assert!(near(second.at(32, 32), [0, 0xff, 0], 2));
    let secret = data.join("secrets").join("token");
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "2");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&secret).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(
        std::fs::read_to_string(&asked).unwrap(),
        "haptic success\nshare A link|https://example.com/0|note.txt text/plain 5\n\
         haptic success\nshare A link|https://example.com/1|note.txt text/plain 5\n"
    );
}

#[test]
fn an_app_asks_where_it_is_and_for_a_photo() {
    // On the desktop there is no position, and a photo is chosen in a file
    // dialog: DESTRIER_PHOTO_CAPTURE stands for the file chosen.
    let work = work("photo");
    write_png(&work.join("chosen.png"), 2, 2, &[0x80; 16]);
    std::fs::write(
        work.join("photo.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, position, pick_photo
from device import Position, PositionError, Photo, PhotoError, DeviceProblem

enum Msg {
    Located { found: Position ! PositionError }
    Picked { photo: Photo? ! PhotoError }
}

class Seen {
    nowhere: Bool = false
    photo: Bool = false
}

fun draw(seen: Seen) -> Scene<Msg> {
    scene(background = if seen.nowhere && seen.photo { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun update(seen: Seen, message: Msg) -> Step<Seen, Msg> {
    match message {
        Msg.Located { found } => match found {
            Failure(error) => Step(seen.with(nowhere = error.problem == DeviceProblem.Unavailable))
            _ => Step(seen)
        }
        Msg.Picked { photo } => match photo {
            Failure(_) => Step(seen)
            none => Step(seen)
            found => Step(seen.with(photo = found.kind == "image/png" && found.name == "chosen.png" && found.bytes.length() > 8))
        }
    }
}

App(Seen(), draw, update, width = 64, height = 64, run = [position(Msg.Located), pick_photo(Msg.Picked)]).start()
"##,
    )
    .unwrap();
    let asked = work.join("asked.txt");
    let chosen = work.join("chosen.png");
    let variables = [
        ("DESTRIER_PHONE_CAPTURE", asked.as_path()),
        ("DESTRIER_PHOTO_CAPTURE", chosen.as_path()),
    ];
    let Some(shot) = capture_with(&work, "photo.dst", 3, &variables) else {
        return;
    };
    assert!(near(shot.at(32, 32), [0, 0xff, 0], 2));
    assert_eq!(
        std::fs::read_to_string(&asked).unwrap(),
        "position precise\nphoto library\n"
    );
}

#[test]
fn an_app_and_a_program_record_the_microphone() {
    // DESTRIER_MICROPHONE_CAPTURE stands for what the microphone hears: half
    // a second of silence.
    let work = work("microphone");
    let mut memo = b"RIFF\xcc\xac\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    memo.extend(b"\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data\x88\xac\0\0");
    memo.resize(44 + 44100, 0);
    std::fs::write(work.join("memo.wav"), memo).unwrap();
    std::fs::write(
        work.join("talk.dst"),
        "\
from sound import record
from time import Duration

match record(Duration.of_seconds(1)) {
    Failure(error) => print(error.message)
    memo => print(memo.length())
}
",
    )
    .unwrap();
    let heard = work.join("memo.wav");
    let ran = Command::new(env!("CARGO_BIN_EXE_dst"))
        .args(["run", "talk.dst"])
        .env("DESTRIER_MICROPHONE_CAPTURE", &heard)
        .current_dir(&work)
        .output()
        .expect("dst runs");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "44144\n");

    std::fs::write(
        work.join("memo.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, after, record, stop_recording
from device import Recording, RecordingError

enum Msg {
    Stop
    Heard { heard: Recording ! RecordingError }
}

fun draw(seen: Float) -> Scene<Msg> {
    scene(background = if seen > 0.1 { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun update(seen: Float, message: Msg) -> Step<Float, Msg> {
    match message {
        Msg.Stop => Step(seen, [stop_recording()])
        Msg.Heard { heard } => match heard {
            Failure(error) => panic(error.message)
            sound => {
                Step(sound.seconds())
            }
        }
    }
}

App(0.0, draw, update, width = 64, height = 64, run = [record(Msg.Heard), after(700, Msg.Stop)]).start()
"##,
    )
    .unwrap();
    let asked = work.join("asked.txt");
    let variables = [
        ("DESTRIER_PHONE_CAPTURE", asked.as_path()),
        ("DESTRIER_MICROPHONE_CAPTURE", heard.as_path()),
    ];
    let Some(shot) = capture_with(&work, "memo.dst", 90, &variables) else {
        return;
    };
    assert!(near(shot.at(32, 32), [0, 0xff, 0], 2));
    assert_eq!(
        std::fs::read_to_string(&asked).unwrap(),
        "record\nstop_recording\n"
    );
}

#[test]
fn an_apps_menus_are_in_the_systems_menu_bar() {
    // DESTRIER_MENU_CAPTURE stands for a Mac's menu bar: it is told the
    // menus, and again when they change; the window then has no bar.
    let work = work("menus");
    std::fs::write(
        work.join("menus.dst"),
        r##"from ui import App, Ui, Step, column, menu, menu_item, divider
from ui import Key, Style, Color

enum Msg {
    New
}

fun menus(count: Int) -> List<Ui<Msg>> {
    [
        menu("File") {
            menu_item("New", Msg.New, shortcut = Key.Letter("n"), shift = true)
            divider()
            menu_item("Close", Msg.New, enabled = count > 0)
        },
    ]
}

fun view(count: Int) -> Ui<Msg> {
    background = if count == 1 { Color.hex("#00ff00") } else { Color.hex("#ff0000") }
    column(style = Style(background = background, fill_width = true, height = 100)) {}
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    Step(count + 1)
}

App(0, view, update, menus = menus).start()
"##,
    )
    .unwrap();
    let told = work.join("told.txt");
    let variables = [
        ("DESTRIER_MENU_CAPTURE", told.as_path()),
        ("DESTRIER_MENU_CHOOSES", Path::new("0/0")),
    ];
    let Some(shot) = capture_with(&work, "menus.dst", 3, &variables) else {
        return;
    };
    assert!(near(shot.at(5, 5), [0, 0xff, 0], 2));
    let menus = "0\tmenu\tFile\t\t\n0/0\titem\tNew\tn\ts\n0/1\tline\t\t\t\n0/2\titem\tClose\t\t";
    assert_eq!(
        std::fs::read_to_string(&told).unwrap(),
        format!("{menus}d\n\n{menus}\n\n")
    );
}

#[test]
fn a_widgets_app_ends_when_it_quits() {
    // It would draw for hours, and stop with a panic: `quit` ends it first.
    let work = work("quits");
    std::fs::write(
        work.join("quits.dst"),
        r##"from ui import App, Ui, Step, text, quit, after

enum Msg {
    Done
    StillHere
}

fun view(count: Int) -> Ui<Msg> {
    text("Bye")
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Done => Step(count, [quit()])
        Msg.StillHere => panic("the app did not quit")
    }
}

App(0, view, update, run = [after(50, Msg.Done), after(20000, Msg.StillHere)]).start()
print("ended")
"##,
    )
    .unwrap();
    capture_with(&work, "quits.dst", 1_000_000, &[]);
}

#[test]
fn an_app_gets_its_push_token_and_notifications() {
    // In a capture, DESTRIER_PUSH_TOKEN stands for the token the phone
    // gives, and DESTRIER_PUSH_ARRIVES for a notification that comes then.
    let work = work("push");
    std::fs::write(
        work.join("push.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, ask_push
from device import Push, PushError

enum Msg {
    Token { token: String ! PushError }
    Pushed { push: Push }
}

class Seen {
    token: Bool = false
    push: Bool = false
}

fun draw(seen: Seen) -> Scene<Msg> {
    scene(background = if seen.token && seen.push { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun update(seen: Seen, message: Msg) -> Step<Seen, Msg> {
    match message {
        Msg.Token { token } => match token {
            Failure(_) => Step(seen)
            found => Step(seen.with(token = found == "apple:development:a1b2"))
        }
        Msg.Pushed { push } => {
            room = push.data.get("room") ?? ""
            Step(seen.with(push = push.title == "Ann" && push.body == "See you at 8\n" && room == "7" && !push.opened))
        }
    }
}

App(Seen(), draw, update, width = 64, height = 64, run = [ask_push(Msg.Token)], on_push = Msg.Pushed).start()
"##,
    )
    .unwrap();
    let asked = work.join("asked.txt");
    let variables = [
        ("DESTRIER_PHONE_CAPTURE", asked.as_path()),
        ("DESTRIER_PUSH_TOKEN", Path::new("apple:development:a1b2")),
        (
            "DESTRIER_PUSH_ARRIVES",
            Path::new(r#"{"title": "Ann", "body": "See you at 8\n", "data": {"room": "7"}}"#),
        ),
    ];
    let Some(shot) = capture_with(&work, "push.dst", 3, &variables) else {
        return;
    };
    assert!(near(shot.at(32, 32), [0, 0xff, 0], 2));
    assert_eq!(std::fs::read_to_string(&asked).unwrap(), "ask_push\n");
}

#[test]
fn an_app_reads_the_clock_as_it_is_shown() {
    let work = work("clock");
    std::fs::write(
        work.join("clock.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, clock
from time import Instant

enum Msg {
    Shown
    Now { at: Instant }
}

fun draw(seconds: Int) -> Scene<Msg> {
    // Green once the clock was read (after 2020), red before.
    scene(background = if seconds > 1577836800 { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun update(seconds: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Shown => Step(seconds, [clock(Msg.Now)])
        Msg.Now { at } => Step(at.unix_seconds())
    }
}

App(0, draw, update, width = 64, height = 64, on_show = Msg.Shown).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "clock.dst", 0) else {
        return;
    };
    assert!(near(shot.at(32, 32), [0, 0xff, 0], 2));
}

#[test]
fn an_app_ticks_without_frames() {
    let work = work("ticks");
    std::fs::write(
        work.join("ticks.dst"),
        r##"from graphics import App, Scene, Step, Every, Color, scene, after

class Ticks {
    count: Int = 0
    done: Bool = false
}

enum Msg {
    Tick
    Done
}

fun draw(ticks: Ticks) -> Scene<Msg> {
    // Green after 5 ticks of 100 ms and the `after` of 250 ms.
    good = ticks.count == 5 && ticks.done
    scene(background = if good { Color.hex("#00ff00") } else { Color.hex("#ff0000") }) {}
}

fun timers(ticks: Ticks) -> List<Every<Msg>> {
    [Every(100, Msg.Tick)]
}

fun update(ticks: Ticks, message: Msg) -> Step<Ticks, Msg> {
    match message {
        Msg.Tick => Step(ticks.with(count = ticks.count + 1))
        Msg.Done => Step(ticks.with(done = true))
    }
}

App(Ticks(), draw, update, width = 64, height = 64, every = timers, run = [after(250, Msg.Done)]).start()
"##,
    )
    .unwrap();
    // 30 frames are half a second of the captured app's own time.
    let Some(shot) = capture(&work, "ticks.dst", 30) else {
        return;
    };
    assert!(near(shot.at(32, 32), [0, 0xff, 0], 2));
}

#[test]
fn widgets_draw_in_a_window_with_scrolling_areas_cut_off() {
    let work = work("widgets");
    std::fs::write(
        work.join("widgets.dst"),
        r##"from ui import App, Ui, Step, Style, Color, column, scroll, button

enum Msg {
    Go
}

fun view(state: Int) -> Ui<Msg> {
    column(padding = 20, gap = 10) {
        button("Go", on_click = Msg.Go)
        scroll(height = 50) {
            column(width = 100, style = Style(height = 300, background = Color(1.0, 0.0, 0.0))) {}
        }
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state + 1)
}

App(0, view, update).start()
"##,
    )
    .unwrap();
    let Some(image) = capture(&work, "widgets.dst", 1) else {
        return;
    };
    assert_eq!((image.width, image.height), (960, 720));
    // The button (the theme's primary, #3b5bdb), its text above it.
    assert!(
        near(image.at(24, 24), [0x3b, 0x5b, 0xdb], 3),
        "{:?}",
        image.at(24, 24)
    );
    // The red column inside the scrolling area, and cut off below it.
    let below_button = 20 + 40 + 10;
    assert!(
        near(image.at(50, below_button + 25), [0xff, 0, 0], 3),
        "{:?}",
        image.at(50, below_button + 25)
    );
    assert!(
        near(image.at(50, below_button + 80), [0xff, 0xff, 0xff], 3),
        "{:?}",
        image.at(50, below_button + 80)
    );
}

/// Answers each HTTP request on `listener` with `body`, until the test
/// ends; the request lines it got go to `asked`.
fn serve_text(
    listener: std::net::TcpListener,
    body: &'static str,
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    serve_bytes(listener, "application/json", body.as_bytes())
}

/// Answers each HTTP request on `listener` with `body` of `kind`, until the
/// test ends; the requests it got go to the list it gives.
fn serve_bytes(
    listener: std::net::TcpListener,
    kind: &'static str,
    body: &'static [u8],
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use std::io::{Read, Write};
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            // The head, then as much body as `content-length` says.
            while let Ok(read) = stream.read(&mut chunk) {
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let lower = line.to_lowercase();
                            lower
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().to_string())
                        })
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            kept.lock().unwrap().push(text);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&[head.as_bytes(), body].concat());
        }
    });
    asked
}

#[test]
fn a_window_fetches_paths_from_its_server() {
    let work = work("fetch");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = serve_text(listener, "[\"tea\", \"jam\"]");
    std::fs::write(
        work.join("shop.dst"),
        format!(
            r##"from ui import App, Ui, Step, Fetched, column, text, fetch, save

enum Msg {{
    Got {{ answer: Fetched }}
}}

fun view(shown: String) -> Ui<Msg> {{
    column {{
        text(shown)
    }}
}}

fun update(shown: String, message: Msg) -> Step<String, Msg> {{
    match message {{
        Msg.Got {{ answer }} => Step(answer.body, [save("answer", "{{answer.status}} {{answer.body}}")])
    }}
}}

asked = fetch("/api/items", Msg.Got, method = "POST", body = "\{{\"q\": 1}}")
App("", view, update, server = "http://127.0.0.1:{port}", run = [asked]).start()
"##
        ),
    )
    .unwrap();
    let data = work.join("data");
    let variables = [("DESTRIER_APP_DATA", data.as_path())];
    if capture_with(&work, "shop.dst", 1, &variables).is_none() {
        return;
    }
    assert_eq!(
        std::fs::read_to_string(data.join("answer")).unwrap(),
        "200 [\"tea\", \"jam\"]"
    );
    let requests = asked.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("POST /api/items HTTP/1.1\r\n"),
        "{}",
        requests[0]
    );
    assert!(
        requests[0]
            .to_lowercase()
            .contains("content-type: application/json")
    );
    assert!(requests[0].ends_with("{\"q\": 1}"), "{}", requests[0]);
}

/// A window's websocket (runtime/websocket.c through graphics.c): a path
/// goes to `App(server = ...)`, a text sent before the socket opened goes
/// out once it has, and every event reaches `update`. Off screen, each frame
/// waits for the sockets until none is open.
#[test]
fn a_window_talks_on_a_websocket() {
    let work = work("socket");
    let base = websocket::serve().replace("ws://", "http://");
    std::fs::write(
        work.join("talk.dst"),
        format!(
            r##"from ui import App, Ui, Step, SocketEvent, column, text, save, open_socket, send_socket, close_socket

enum Msg {{
    Heard {{ event: SocketEvent }}
}}

fun view(heard: List<String>) -> Ui<Msg> {{
    column {{
        text(heard.join(", "))
    }}
}}

fun update(heard: List<String>, message: Msg) -> Step<List<String>, Msg> {{
    match message {{
        Msg.Heard {{ event }} => match event {{
            SocketEvent.Opened {{ protocol }} => Step(heard.append("opened {{protocol}}"))
            SocketEvent.Received {{ text }} => if text == "hello" {{
                Step(heard.append(text), [close_socket("/echo")])
            }} else {{
                Step(heard.append(text))
            }}
            SocketEvent.ReceivedBytes {{ bytes }} => Step(heard)
            SocketEvent.Closed {{ code, reason }} => {{
                all = heard.append("closed {{code}}")
                Step(all, [save("heard", all.join(", "))])
            }}
        }}
    }}
}}

opening = [open_socket("/echo", Msg.Heard, protocols = ["talk"]), send_socket("/echo", "hello")]
nothing: List<String> = []
App(nothing, view, update, server = "{base}", run = opening).start()
"##
        ),
    )
    .unwrap();
    let data = work.join("data");
    let variables = [("DESTRIER_APP_DATA", data.as_path())];
    if capture_with(&work, "talk.dst", 1, &variables).is_none() {
        return;
    }
    assert_eq!(
        std::fs::read_to_string(data.join("heard")).unwrap(),
        "opened talk, auth: none, hello, closed 1000"
    );
}

/// A PNG of 40 by 20 red pixels.
const RED_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 40, 0, 0, 0, 20, 8, 6,
    0, 0, 0, 255, 70, 127, 187, 0, 0, 0, 47, 73, 68, 65, 84, 120, 156, 237, 206, 49, 13, 0, 0, 8,
    192, 176, 249, 55, 13, 42, 200, 56, 118, 244, 47, 3, 243, 25, 118, 160, 96, 65, 59, 80, 176,
    160, 29, 40, 88, 208, 14, 20, 44, 104, 7, 10, 94, 91, 137, 123, 58, 27, 68, 221, 189, 73, 0, 0,
    0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[test]
fn a_window_shows_images_from_its_server() {
    let work = work("images");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = serve_bytes(listener, "image/png", RED_PNG);
    std::fs::write(
        work.join("gallery.dst"),
        format!(
            r##"from ui import App, Ui, Step, column, image

enum Msg {{
    Nothing
}}

fun view(state: Int) -> Ui<Msg> {{
    column {{
        image("/red.png", "Red", width = 80)
    }}
}}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {{
    Step(state)
}}

App(0, view, update, server = "http://127.0.0.1:{port}").start()
"##
        ),
    )
    .unwrap();
    let Some(shot) = capture(&work, "gallery.dst", 1) else {
        return;
    };
    // 80 by 40 at the top left corner (stretched from 40 by 20), white
    // under it.
    assert!(
        near(shot.at(70, 30), [0xff, 0, 0], 8),
        "{:?}",
        shot.at(70, 30)
    );
    assert!(
        near(shot.at(70, 50), [0xff, 0xff, 0xff], 8),
        "{:?}",
        shot.at(70, 50)
    );
    let requests = asked.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("GET /red.png HTTP/1.1\r\n"),
        "{}",
        requests[0]
    );
}

#[test]
fn a_window_takes_its_icon_from_the_head() {
    let work = work("icon");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = serve_bytes(listener, "image/png", RED_PNG);
    std::fs::write(
        work.join("iconed.dst"),
        format!(
            r##"from ui import App, Ui, Step, Head, column, text, icon

enum Msg {{
    Nothing
}}

fun view(state: Int) -> Ui<Msg> {{
    column {{
        text("Hello")
    }}
}}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {{
    Step(state)
}}

head = Head(title = "Iconed", tags = [icon("/favicon.png")])
App(0, view, update, head = head, server = "http://127.0.0.1:{port}").start()
"##
        ),
    )
    .unwrap();
    let size = work.join("icon.txt");
    let variables = [("DESTRIER_ICON_CAPTURE", size.as_path())];
    if capture_with(&work, "iconed.dst", 2, &variables).is_none() {
        return;
    }
    assert_eq!(std::fs::read_to_string(&size).unwrap(), "40 20\n");
    let requests = asked.lock().unwrap();
    assert!(
        requests[0].starts_with("GET /favicon.png HTTP/1.1\r\n"),
        "{}",
        requests[0]
    );
}

#[test]
fn a_window_opens_other_sites_in_the_browser() {
    let work = work("open");
    std::fs::write(
        work.join("links.dst"),
        r##"from ui import App, Ui, Step, column, text, go

enum Msg {
    Nothing
}

fun view(state: Int) -> Ui<Msg> {
    column {
        text("Links")
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

asked = [go("https://example.com/a b"), go("file:///etc/passwd"), go("mailto:team@example.com")]
App(0, view, update, run = asked).start()
"##,
    )
    .unwrap();
    let opened = work.join("opened.txt");
    let variables = [("DESTRIER_OPEN_CAPTURE", opened.as_path())];
    if capture_with(&work, "links.dst", 1, &variables).is_none() {
        return;
    }
    assert_eq!(
        std::fs::read_to_string(&opened).unwrap(),
        "https://example.com/a b\nmailto:team@example.com\n"
    );
}

#[test]
fn a_screen_reader_reads_and_presses_a_window() {
    let work = work("access");
    std::fs::write(
        work.join("counter.dst"),
        r##"from ui import App, Ui, Step, column, heading, button

enum Msg {
    Add
}

fun view(count: Int) -> Ui<Msg> {
    column {
        heading("Count: {count}")
        button("Add one", on_click = Msg.Add)
    }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    Step(count + 1)
}

App(0, view, update).start()
"##,
    )
    .unwrap();
    // A screen reader listens, then presses "Add one" (node 3) twice.
    let told = work.join("tree.txt");
    let variables = [
        ("DESTRIER_ACCESS_CAPTURE", told.as_path()),
        ("DESTRIER_ACCESS_ASK", Path::new("3 press;3 press")),
    ];
    if capture_with(&work, "counter.dst", 5, &variables).is_none() {
        return;
    }
    let tree = std::fs::read_to_string(&told).unwrap();
    assert!(
        tree.starts_with("focus 3\nlanguage en\n1\t-\twindow\t"),
        "{tree}"
    );
    assert!(
        tree.contains("\theading\t") && tree.contains("\tCount: 2\t"),
        "{tree}"
    );
    assert!(
        tree.contains("\tbutton\t") && tree.contains("\tfc\tAdd one\t"),
        "{tree}"
    );
}

#[test]
fn a_player_draws_a_video_from_a_server() {
    let work = work("video");
    // A red video of two seconds with a tone, made by ffmpeg, which the
    // players need.
    let made = Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=320x180:d=2",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=d=2",
            "-shortest",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(work.join("red.mp4"))
        .output();
    if !made.is_ok_and(|made| made.status.success()) {
        eprintln!("skipped: no ffmpeg here");
        return;
    }
    let video: &'static [u8] = std::fs::read(work.join("red.mp4")).unwrap().leak();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    serve_bytes(listener, "video/mp4", video);
    std::fs::write(
        work.join("player.dst"),
        format!(
            r##"from graphics import App, Scene, Step, Color, MediaState, scene, sprite, play_media, media_picture, save

enum Msg {{
    News {{ state: MediaState }}
}}

fun draw(seen: String) -> Scene<Msg> {{
    scene(background = Color.hex("#000000")) {{
        sprite(media_picture("red"), width = 64.0, height = 36.0)
    }}
}}

fun update(seen: String, message: Msg) -> Step<String, Msg> {{
    match message {{
        Msg.News {{ state }} => {{
            told = "{{state.id}} {{state.playing}} {{state.duration}} {{state.problem}}"
            Step(told, [save("news", told)])
        }}
    }}
}}

asked = play_media("http://127.0.0.1:{port}/red.mp4", id = "red")
App("", draw, update, width = 64, height = 64, on_media = Msg.News, run = [asked]).start()
"##
        ),
    )
    .unwrap();
    let data = work.join("data");
    let variables = [("DESTRIER_APP_DATA", data.as_path())];
    let Some(shot) = capture_with(&work, "player.dst", 3, &variables) else {
        return;
    };
    // The picture (red) over the top 36 rows, black under it.
    assert!(
        near(shot.at(32, 18), [0xff, 0, 0], 12),
        "{:?}",
        shot.at(32, 18)
    );
    assert!(near(shot.at(32, 50), [0, 0, 0], 4), "{:?}", shot.at(32, 50));
    let news = std::fs::read_to_string(data.join("news")).unwrap();
    assert!(news.starts_with("red true 2."), "{news}");
}

#[test]
fn slanted_text_leans_to_the_right() {
    let work = work("slant");
    std::fs::write(
        work.join("lean.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, label

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    scene(background = Color.hex("#000000")) {
        label("I", x = 20.0, y = 4.0, size = 48.0, color = Color.hex("#ffffff"), slant = 0.5)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "lean.dst", 1) else {
        return;
    };
    // The leftmost lit pixel of a row.
    let left = |y: usize| (0..64).find(|&x| shot.at(x, y)[0] > 128);
    let rows: Vec<usize> = (0..64).filter(|&y| left(y).is_some()).collect();
    let (top, bottom) = (rows[2], rows[rows.len() - 3]);
    let lean = left(top).unwrap() as i64 - left(bottom).unwrap() as i64;
    // Half the height between the rows, give or take.
    let expected = (bottom - top) as i64 / 2;
    assert!(
        (lean - expected).abs() <= 3,
        "top {top} at {:?}, bottom {bottom} at {:?}",
        left(top),
        left(bottom)
    );
}

#[test]
fn gradients_blend_and_letters_space_out() {
    // Issue #224: a gradient from red at the top to blue at the bottom over
    // the left half, and the same two letters close and spaced out.
    let work = work("gradient");
    std::fs::write(
        work.join("blend.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, gradient, label

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    scene(background = Color.hex("#000000")) {
        gradient(width = 32.0, height = 64.0, colors = [Color.hex("#ff0000"), Color.hex("#0000ff")], angle = Float.pi() / 2.0)
        label("II", x = 34.0, y = 0.0, size = 20.0, color = Color.hex("#ffffff"))
        label("II", x = 34.0, y = 32.0, size = 20.0, color = Color.hex("#ffffff"), spacing = 12.0)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "blend.dst", 1) else {
        return;
    };
    assert!(
        near(shot.at(16, 1), [250, 0, 5], 12),
        "{:?}",
        shot.at(16, 1)
    );
    assert!(
        near(shot.at(16, 62), [5, 0, 250], 12),
        "{:?}",
        shot.at(16, 62)
    );
    assert!(
        near(shot.at(16, 32), [127, 0, 128], 16),
        "{:?}",
        shot.at(16, 32)
    );
    // How far the lit pixels of a band of rows reach to the right.
    let reach = |from: usize, to: usize| {
        (34..64)
            .filter(|&x| (from..to).any(|y| shot.at(x, y)[1] > 128))
            .max()
            .unwrap_or(0)
    };
    let (close, spaced) = (reach(0, 28), reach(32, 60));
    assert!(spaced >= close + 10, "close to {close}, spaced to {spaced}");
}

#[test]
fn gradient_stops_make_hard_lines_and_radial_ones_spread_out() {
    // Issue #231: on the left, red down to the middle and blue from it, a
    // hard line between (two colors at 0.5); on the right, white in the
    // middle fading to black half way out, in circles.
    let work = work("gradient-stops");
    std::fs::write(
        work.join("stops.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, gradient

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    red = Color.hex("#ff0000")
    blue = Color.hex("#0000ff")
    scene(background = Color.hex("#000000")) {
        gradient(width = 32.0, height = 64.0, colors = [red, red, blue, blue], stops = [0.0, 0.5, 0.5, 1.0], angle = Float.pi() / 2.0)
        gradient(x = 32.0, width = 32.0, height = 64.0, colors = [Color.hex("#ffffff"), Color.hex("#000000")], stops = [0.0, 0.5], radial = true)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "stops.dst", 1) else {
        return;
    };
    // Plain red then plain blue, with nothing blended between.
    for (y, expected) in [
        (2, [255, 0, 0]),
        (30, [255, 0, 0]),
        (33, [0, 0, 255]),
        (61, [0, 0, 255]),
    ] {
        assert!(
            near(shot.at(16, y), expected, 12),
            "row {y}: {:?}",
            shot.at(16, y)
        );
    }
    // White in the middle, grey a quarter of the way out (the farthest
    // corner is about 35.8 pixels away; black from 17.9), black beyond.
    let middle = shot.at(48, 32);
    assert!(middle[0] > 230, "middle {middle:?}");
    let quarter = shot.at(48, 41);
    assert!(
        quarter[0] > 60 && quarter[0] < 190,
        "quarter way {quarter:?}"
    );
    // 14 pixels to the side: 0.78 of the way to black.
    let side = shot.at(34, 32);
    assert!(side[0] > 36 && side[0] < 80, "side {side:?}");
    for (x, y) in [(48, 54), (48, 10), (62, 62), (34, 2)] {
        assert!(shot.at(x, y)[0] < 12, "({x}, {y}): {:?}", shot.at(x, y));
    }
}

#[test]
fn a_clip_with_round_corners_cuts_them() {
    let work = work("round-clip");
    std::fs::write(
        work.join("round.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, clip, rectangle

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    scene(background = Color.hex("#000000")) {
        clip(8.0, 8.0, 48.0, 48.0, corner_radius = 16.0) {
            rectangle(width = 64.0, height = 64.0, fill = Color.hex("#ffffff"))
        }
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "round.dst", 1) else {
        return;
    };
    // Inside, outside the box, and in the box's corner past its curve.
    assert!(
        near(shot.at(32, 32), [255, 255, 255], 8),
        "{:?}",
        shot.at(32, 32)
    );
    assert!(near(shot.at(4, 32), [0, 0, 0], 8), "{:?}", shot.at(4, 32));
    assert!(near(shot.at(10, 10), [0, 0, 0], 8), "{:?}", shot.at(10, 10));
    assert!(near(shot.at(53, 53), [0, 0, 0], 8), "{:?}", shot.at(53, 53));
    assert!(
        near(shot.at(32, 9), [255, 255, 255], 8),
        "{:?}",
        shot.at(32, 9)
    );
}

#[test]
fn dashed_and_dotted_lines_leave_gaps() {
    // Issue #245: a line of 8-pixel dashes with 8-pixel gaps across the
    // top, a dotted line (round dots 4 wide, 12 apart) across the bottom,
    // and a dashed outline around a rectangle in the middle.
    let work = work("dashes");
    std::fs::write(
        work.join("dashes.dst"),
        r##"from graphics import App, Scene, Step, Color, Point, scene, line, rectangle

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    white = Color.hex("#ffffff")
    scene(background = Color.hex("#000000")) {
        line([Point(0.0, 8.0), Point(64.0, 8.0)], width = 4.0, color = white, dash = [8.0, 8.0])
        line([Point(4.0, 56.0), Point(64.0, 56.0)], width = 4.0, color = white, dash = [0.0, 12.0])
        rectangle(16.0, 20.0, 32.0, 24.0, fill = Color(0.0, 0.0, 0.0, 0.0), stroke = white, stroke_width = 2.0, stroke_dash = [4.0, 4.0])
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "dashes.dst", 1) else {
        return;
    };
    // Dashes: drawn from 0 to 8 (round caps reach 2 further), left out
    // from 10 to 14, drawn again from 16.
    assert!(
        near(shot.at(4, 8), [255, 255, 255], 30),
        "dash {:?}",
        shot.at(4, 8)
    );
    assert!(shot.at(12, 8)[0] < 40, "gap {:?}", shot.at(12, 8));
    assert!(
        near(shot.at(20, 8), [255, 255, 255], 30),
        "dash {:?}",
        shot.at(20, 8)
    );
    assert!(shot.at(28, 8)[0] < 40, "gap {:?}", shot.at(28, 8));
    // Dots at 4, 16, 28: round, nothing between.
    for x in [4, 16, 28, 40] {
        assert!(shot.at(x, 56)[0] > 180, "dot at {x}: {:?}", shot.at(x, 56));
    }
    for x in [10, 22, 34] {
        assert!(
            shot.at(x, 56)[0] < 40,
            "between dots at {x}: {:?}",
            shot.at(x, 56)
        );
    }
    // A dot is round: its corner stays dark.
    assert!(shot.at(6, 58)[0] < 200, "dot corner {:?}", shot.at(6, 58));
    // The outline along the top of the rectangle has both dashes and gaps.
    let top: Vec<u8> = (17..47).map(|x| shot.at(x, 20)[0]).collect();
    assert!(top.iter().any(|v| *v > 180), "no dash on top {top:?}");
    assert!(top.iter().any(|v| *v < 40), "no gap on top {top:?}");
}

#[test]
fn curved_paths_fill_round_and_hollow_shapes() {
    // Issue #246: a bowl, half a circle below a line with a curve dipping
    // into it from above, so the shape is hollow at the top.
    let work = work("curves");
    std::fs::write(
        work.join("curves.dst"),
        r##"from graphics import App, Scene, Step, Color, Point, Segment, scene, path

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    bowl = [
        Segment.ArcTo(Point(32.0, 24.0), 28.0, 0.0, Float.pi()),
        Segment.QuadTo(Point(32.0, 56.0), Point(60.0, 24.0)),
    ]
    scene(background = Color.hex("#000000")) {
        path(Point(60.0, 24.0), bowl, fill = Color.hex("#ffffff"))
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "curves.dst", 1) else {
        return;
    };
    // The quadratic curve dips to y = 40 in the middle: above it is empty,
    // below it (down to the arc at 52) is filled.
    assert!(shot.at(32, 30)[0] < 40, "hollow {:?}", shot.at(32, 30));
    assert!(
        near(shot.at(32, 46), [255, 255, 255], 30),
        "bowl {:?}",
        shot.at(32, 46)
    );
    assert!(
        near(shot.at(8, 33), [255, 255, 255], 30),
        "left side {:?}",
        shot.at(8, 33)
    );
    // Round outside: the corners of the box around it stay empty.
    assert!(shot.at(7, 47)[0] < 40, "corner {:?}", shot.at(7, 47));
    assert!(shot.at(32, 56)[0] < 40, "below {:?}", shot.at(32, 56));
}

#[test]
fn soft_shadows_fade_smoothly_under_shapes_and_text() {
    // Issue #247: a white card with a shadow 8 pixels down, blurred over
    // 12, on a light background; a dark text with a shadow under it.
    let work = work("shadows");
    std::fs::write(
        work.join("shadows.dst"),
        r##"from graphics import App, Scene, Step, Color, DropShadow, scene, rectangle, label

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    shadow = DropShadow(Color(0.0, 0.0, 0.0, 0.6), 0.0, 8.0, 12.0)
    scene(background = Color.hex("#ffffff")) {
        rectangle(16.0, 8.0, 96.0, 40.0, fill = Color.hex("#ffffff"), shadow = shadow)
        label("H", 40.0, 70.0, size = 40.0, color = Color.hex("#ffffff"), shadow = DropShadow(Color(0.0, 0.0, 0.0, 1.0), 6.0, 6.0, 2.0))
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 128, height = 128).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "shadows.dst", 1) else {
        return;
    };
    // Inside the card: its own white over the shadow.
    assert!(shot.at(64, 28)[0] > 245, "card {:?}", shot.at(64, 28));
    // Below the card the shadow darkens the background, most near the
    // card, fading to nothing; with no step bigger than a few levels from
    // pixel to pixel (stacked shapes would show bands).
    let column: Vec<i32> = (48..80).map(|y| shot.at(64, y)[0] as i32).collect();
    assert!(column[0] < 200, "next to the card {column:?}");
    assert!(*column.last().unwrap() > 250, "far below {column:?}");
    for pair in column.windows(2) {
        assert!(pair[1] >= pair[0] - 2, "darker going down {column:?}");
        assert!(pair[1] - pair[0] <= 16, "a band {column:?}");
    }
    // Above the card the shadow (moved down) shows less than below it.
    assert!(
        shot.at(64, 6)[0] > column[2] as u8,
        "above {:?}",
        shot.at(64, 6)
    );
    // The letter's shadow: dark to its lower right, beyond the white letter.
    let dark = (70..118)
        .flat_map(|y| (40..80).map(move |x| (x, y)))
        .filter(|(x, y)| shot.at(*x, *y)[0] < 80)
        .count();
    assert!(dark > 40, "no shadow under the letter ({dark} dark pixels)");
}

#[test]
fn a_scroll_area_draws_what_it_holds_where_it_is_scrolled() {
    // Issue #248: rows of 16 pixels, red then blue in turn, in an area 32
    // pixels tall at y = 16, scrolled to 8 as the app starts.
    let work = work("scroll-area");
    std::fs::write(
        work.join("scroll.dst"),
        r##"from graphics import App, Scene, Step, Color, Drawing, scene, scroll_area, rectangle, scroll_to

enum Msg {
    Nothing
}

fun row(index: Int) -> Drawing<Msg> {
    color = if index % 2 == 0 { Color.hex("#ff0000") } else { Color.hex("#0000ff") }
    rectangle(0.0, index.to_float() * 16.0, 64.0, 16.0, fill = color)
}

fun draw(state: Int) -> Scene<Msg> {
    scene(background = Color.hex("#000000")) {
        scroll_area("rows", 0.0, 16.0, 64.0, 32.0, content_height = 160.0, items = (0..10).to_list().map(row))
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64, run = [scroll_to("rows", y = 8.0)]).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "scroll.dst", 2) else {
        return;
    };
    // Outside the area: nothing.
    assert!(
        shot.at(32, 8)[0] < 20 && shot.at(32, 8)[2] < 20,
        "above {:?}",
        shot.at(32, 8)
    );
    assert!(
        shot.at(32, 56)[0] < 20 && shot.at(32, 56)[2] < 20,
        "below {:?}",
        shot.at(32, 56)
    );
    // Scrolled by 8: the first row's last half (red) from 16 to 24, then
    // the second (blue) to 40, then red again.
    assert!(
        near(shot.at(32, 20), [255, 0, 0], 20),
        "first row {:?}",
        shot.at(32, 20)
    );
    assert!(
        near(shot.at(32, 30), [0, 0, 255], 20),
        "second row {:?}",
        shot.at(32, 30)
    );
    assert!(
        near(shot.at(32, 44), [255, 0, 0], 20),
        "third row {:?}",
        shot.at(32, 44)
    );
}

/// Writes `pixels` (RGBA, `width` by `height`) as a PNG: one IDAT chunk of
/// stored deflate blocks, no filters (what the tests' pixel art is drawn
/// from).
fn write_png(path: &Path, width: u32, height: u32, pixels: &[u8]) {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    0xEDB8_8320 ^ (crc >> 1)
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let mut typed = kind.to_vec();
        typed.extend_from_slice(body);
        out.extend_from_slice(&typed);
        out.extend_from_slice(&crc(&typed).to_be_bytes());
    }
    let mut raw = Vec::new();
    for row in pixels.chunks(width as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut data = vec![0x78, 0x01];
    let pieces: Vec<&[u8]> = raw.chunks(65535).collect();
    for (index, piece) in pieces.iter().enumerate() {
        data.push(u8::from(index + 1 == pieces.len()));
        data.extend_from_slice(&(piece.len() as u16).to_le_bytes());
        data.extend_from_slice(&(!(piece.len() as u16)).to_le_bytes());
        data.extend_from_slice(piece);
    }
    data.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    std::fs::write(path, out).unwrap();
}

/// A sprite sheet of two frames of 2 by 1 pixels: red and green, then blue
/// and white.
fn write_sheet(work: &Path) {
    let pixels = [
        255, 0, 0, 255, 0, 255, 0, 255, // frame 1
        0, 0, 255, 255, 255, 255, 255, 255, // frame 2
    ];
    write_png(&work.join("sheet.png"), 4, 1, &pixels);
}

#[test]
fn pixelated_sprites_show_sharp_blocks_and_keep_to_their_frame() {
    // Issue #265: the first frame of a sheet (red, green) scaled 32 times,
    // pixelated on the top half and smooth on the bottom half; and a
    // pixelated textured cube.
    let work = work("pixelated");
    write_sheet(&work);
    std::fs::write(
        work.join("pixels.dst"),
        r##"from graphics import App, Scene, Step, Color, Area, scene, sprite, asset

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    sheet = asset("sheet.png")
    frame = Area(0.0, 0.0, 2.0, 1.0)
    scene(background = Color.hex("#000000")) {
        sprite(sheet, 0.3, 0.0, width = 64.0, height = 32.0, part = frame, smooth = false)
        sprite(sheet, 0.0, 32.0, width = 64.0, height = 32.0, part = frame)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "pixels.dst", 1) else {
        return;
    };
    // Pixelated, moved to whole pixels: red up to 32, green from there to
    // the edge, with no blue from the next frame.
    for x in [0, 16, 31] {
        assert!(
            near(shot.at(x, 16), [255, 0, 0], 2),
            "red at {x}: {:?}",
            shot.at(x, 16)
        );
    }
    for x in [32, 48, 63] {
        assert!(
            near(shot.at(x, 16), [0, 255, 0], 2),
            "green at {x}: {:?}",
            shot.at(x, 16)
        );
    }
    // Smooth: the two colors blend in the middle.
    let middle = shot.at(32, 48);
    assert!(
        middle[0] > 60 && middle[1] > 60,
        "a smooth sprite blends its pixels {middle:?}"
    );
}

#[test]
fn sprites_flip_and_swap_their_colors() {
    // Issue #268: the first frame (red, green) as is on the top row,
    // flipped left to right on the second, its red swapped for yellow on
    // the third, and flipped top to bottom with both colors swapped on the
    // last.
    let work = work("flip-swap");
    write_sheet(&work);
    std::fs::write(
        work.join("flips.dst"),
        r##"from graphics import App, Scene, Step, Color, ColorSwap, Area, scene, sprite, asset

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    sheet = asset("sheet.png")
    frame = Area(0.0, 0.0, 2.0, 1.0)
    red = Color.hex("#ff0000")
    green = Color.hex("#00ff00")
    yellow = Color.hex("#ffff00")
    purple = Color.hex("#800080")
    scene(background = Color.hex("#000000")) {
        sprite(sheet, 0.0, 0.0, width = 64.0, height = 16.0, part = frame, smooth = false)
        sprite(sheet, 0.0, 16.0, width = 64.0, height = 16.0, part = frame, smooth = false, flip_x = true)
        sprite(sheet, 0.0, 32.0, width = 64.0, height = 16.0, part = frame, smooth = false, swap = [ColorSwap(red, yellow)])
        sprite(sheet, 0.0, 48.0, width = 64.0, height = 16.0, part = frame, smooth = false, flip_y = true, swap = [ColorSwap(red, purple), ColorSwap(green, red)])
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "flips.dst", 1) else {
        return;
    };
    let rows: [(usize, [u8; 3], [u8; 3]); 4] = [
        (8, [255, 0, 0], [0, 255, 0]),
        (24, [0, 255, 0], [255, 0, 0]),
        (40, [255, 255, 0], [0, 255, 0]),
        (56, [128, 0, 128], [255, 0, 0]),
    ];
    for (y, left, right) in rows {
        assert!(
            near(shot.at(16, y), left, 2),
            "left of row {y}: {:?}",
            shot.at(16, y)
        );
        assert!(
            near(shot.at(48, y), right, 2),
            "right of row {y}: {:?}",
            shot.at(48, y)
        );
    }
}

#[test]
fn crisp_text_has_no_soft_edges() {
    // Issue #267: white text on black, crisp on the top half (at a size and
    // place between whole pixels) and smooth on the bottom half.
    let work = work("crisp-text");
    std::fs::write(
        work.join("crisp.dst"),
        r##"from graphics import App, Scene, Step, Color, scene, label

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    white = Color.hex("#ffffff")
    scene(background = Color.hex("#000000")) {
        label("Scriptorium", 2.4, 3.7, size = 11.6, color = white, crisp = true)
        label("Scriptorium", 2.4, 35.7, size = 11.6, color = white)
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 96, height = 64).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "crisp.dst", 1) else {
        return;
    };
    let count = |top: usize, bottom: usize| {
        let mut lit = 0;
        let mut between = 0;
        for y in top..bottom {
            for x in 0..96 {
                let red = shot.at(x, y)[0];
                if red >= 250 {
                    lit += 1;
                } else if red > 5 {
                    between += 1;
                }
            }
        }
        (lit, between)
    };
    let (lit, between) = count(0, 32);
    assert!(lit > 60, "crisp text drew {lit} white pixels");
    assert_eq!(between, 0, "crisp text has {between} soft pixels");
    let (_, soft) = count(32, 64);
    assert!(soft > 20, "smooth text has soft edges ({soft})");
}

#[test]
fn crisp_3d_labels_have_no_soft_edges() {
    // A 3D label drawn crisp (top) and smooth (bottom), white on black, at
    // a size in metres that covers no whole number of pixels.
    let work = work("crisp-label3d");
    std::fs::write(
        work.join("label.dst"),
        r##"from graphics import App, Scene, Step, Color, Vector, scene, scene3d, label3d

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    white = Color.hex("#ffffff")
    scene(background = Color.hex("#000000")) {
        scene3d {
            label3d("Scriptorium", at = Vector(0.0, 0.8, 0.0), size = 0.37, color = white, crisp = true)
            label3d("Scriptorium", at = Vector(0.0, -0.8, 0.0), size = 0.37, color = white)
        }
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 160, height = 120).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "label.dst", 1) else {
        return;
    };
    let count = |top: usize, bottom: usize| {
        let mut lit = 0;
        let mut between = 0;
        for y in top..bottom {
            for x in 0..160 {
                let red = shot.at(x, y)[0];
                if red >= 250 {
                    lit += 1;
                } else if red > 5 {
                    between += 1;
                }
            }
        }
        (lit, between)
    };
    let (lit, between) = count(0, 60);
    assert!(lit > 80, "the crisp label drew {lit} white pixels");
    assert_eq!(between, 0, "the crisp label has {between} soft pixels");
    let (_, soft) = count(60, 120);
    assert!(soft > 20, "the smooth label has soft edges ({soft})");
}

#[test]
fn widgets_on_a_canvas_are_scaled_by_whole_numbers() {
    // A ui app on a canvas of 40 by 30 art pixels opens its window at 24
    // times that (960 by 720), its text crisp: every block of 24 by 24
    // pixels is one color.
    let work = work("ui-canvas");
    std::fs::write(
        work.join("art.dst"),
        r##"from ui import App, Step, Ui, Style, Size, Color, column, text

enum Msg {
    Go
}

fun view(count: Int) -> Ui<Msg> {
    column(style = Style(padding = 4, background = Color.hex("#ff0000"), fill_width = true, height = 30)) {
        text("Hi", style = Style(size = 8, color = Color.hex("#ffffff")))
    }
}

fun update(count: Int, message: Msg) -> Step<Int, Msg> {
    Step(count + 1)
}

App(0, view, update, canvas = Size(40.0, 30.0)).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "art.dst", 2) else {
        return;
    };
    assert_eq!((shot.width, shot.height), (960, 720));
    let mut white = 0;
    for art_y in 0..30 {
        for art_x in 0..40 {
            let first = shot.at(art_x * 24, art_y * 24);
            assert!(
                near(first, [255, 0, 0], 2) || near(first, [255, 255, 255], 2),
                "art pixel {art_x},{art_y} is {first:?}"
            );
            white += usize::from(near(first, [255, 255, 255], 2));
            for (dx, dy) in [(23, 0), (0, 23), (23, 23), (11, 13)] {
                let pixel = shot.at(art_x * 24 + dx, art_y * 24 + dy);
                assert!(
                    near(pixel, [first[0], first[1], first[2]], 2),
                    "block {art_x},{art_y}"
                );
            }
        }
    }
    assert!(white > 10, "the text drew {white} art pixels");
}

#[test]
fn a_canvas_of_fixed_size_is_scaled_by_whole_numbers() {
    // Issue #266: a canvas of 40 by 30 art pixels in a window of 200 by 100:
    // scaled 3 times (120 by 90), in the middle, the rest blue. A white
    // circle on red, drawn without smoothing; a green square in the corner
    // the app was told is its size's.
    let work = work("canvas-fixed");
    std::fs::write(
        work.join("art.dst"),
        r##"from graphics import App, Scene, Step, Color, Size, scene, circle, rectangle

class Art {
    size: Size = Size(0.0, 0.0)
}

enum Msg {
    Sized { size: Size }
}

fun draw(art: Art) -> Scene<Msg> {
    scene(background = Color.hex("#ff0000")) {
        circle(20.0, 15.0, 10.0, fill = Color.hex("#ffffff"))
        rectangle(art.size.width - 2.0, art.size.height - 2.0, 2.0, 2.0, fill = Color.hex("#00ff00"))
    }
}

fun update(art: Art, message: Msg) -> Step<Art, Msg> {
    match message {
        Msg.Sized { size } => Step(Art(size))
    }
}

fun sized(size: Size) -> Msg {
    Msg.Sized(size)
}

App(Art(), draw, update, width = 200, height = 100, canvas = Size(40.0, 30.0), canvas_border = Color.hex("#0000ff"), on_resize = sized).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "art.dst", 1) else {
        return;
    };
    for (x, y) in [
        (10, 50),
        (39, 50),
        (160, 50),
        (199, 50),
        (100, 2),
        (100, 4),
        (100, 95),
        (100, 99),
    ] {
        assert!(
            near(shot.at(x, y), [0, 0, 255], 2),
            "border at {x},{y}: {:?}",
            shot.at(x, y)
        );
    }
    // Every pixel of the canvas is red, white or green, the same in each
    // block of 3 by 3.
    for art_y in 0..30 {
        for art_x in 0..40 {
            let first = shot.at(40 + art_x * 3, 5 + art_y * 3);
            assert!(
                [[255, 0, 0], [255, 255, 255], [0, 255, 0]]
                    .iter()
                    .any(|color| near(first, *color, 2)),
                "art pixel {art_x},{art_y} is {first:?}"
            );
            for dy in 0..3 {
                for dx in 0..3 {
                    let pixel = shot.at(40 + art_x * 3 + dx, 5 + art_y * 3 + dy);
                    assert!(
                        near(pixel, [first[0], first[1], first[2]], 2),
                        "block {art_x},{art_y}"
                    );
                }
            }
        }
    }
    // The circle, and the square in the corner of a canvas of 40 by 30.
    assert!(near(
        shot.at(40 + 20 * 3 + 1, 5 + 15 * 3 + 1),
        [255, 255, 255],
        2
    ));
    assert!(near(
        shot.at(40 + 39 * 3 + 1, 5 + 29 * 3 + 1),
        [0, 255, 0],
        2
    ));
    assert!(near(
        shot.at(40 + 37 * 3 + 1, 5 + 27 * 3 + 1),
        [255, 0, 0],
        2
    ));
}

#[test]
fn a_canvas_that_grows_fills_the_window_at_its_scale() {
    // Issue #271: a canvas of at least 40 by 30 art pixels that grows, in a
    // window of 200 by 100: scaled 3 times, it grows to 66 by 33 (198 by 99
    // pixels, at 1,0), which the app is told: a green square in the corner
    // of the size it was told, red elsewhere, a border of one pixel.
    let work = work("canvas-grow");
    std::fs::write(
        work.join("art.dst"),
        r##"from graphics import App, Scene, Step, Color, Size, scene, rectangle

class Art {
    size: Size = Size(0.0, 0.0)
}

enum Msg {
    Sized { size: Size }
}

fun draw(art: Art) -> Scene<Msg> {
    scene(background = Color.hex("#ff0000")) {
        rectangle(art.size.width - 2.0, art.size.height - 2.0, 2.0, 2.0, fill = Color.hex("#00ff00"))
    }
}

fun update(art: Art, message: Msg) -> Step<Art, Msg> {
    match message {
        Msg.Sized { size } => Step(Art(size))
    }
}

fun sized(size: Size) -> Msg {
    Msg.Sized(size)
}

App(Art(), draw, update, width = 200, height = 100, canvas = Size(40.0, 30.0), canvas_grow = true, canvas_border = Color.hex("#0000ff"), on_resize = sized).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "art.dst", 1) else {
        return;
    };
    for (x, y) in [(0, 50), (199, 50), (100, 99)] {
        assert!(
            near(shot.at(x, y), [0, 0, 255], 2),
            "border at {x},{y}: {:?}",
            shot.at(x, y)
        );
    }
    for (x, y) in [
        (1, 0),
        (198, 0),
        (1, 98),
        (100, 50),
        (1 + 63 * 3 + 1, 30 * 3 + 1),
    ] {
        assert!(
            near(shot.at(x, y), [255, 0, 0], 2),
            "canvas at {x},{y}: {:?}",
            shot.at(x, y)
        );
    }
    // The square in the corner of 66 by 33.
    for (x, y) in [(1 + 64 * 3, 31 * 3), (1 + 65 * 3 + 2, 32 * 3 + 2)] {
        assert!(
            near(shot.at(x, y), [0, 255, 0], 2),
            "corner at {x},{y}: {:?}",
            shot.at(x, y)
        );
    }
}

#[test]
fn other_windows_are_drawn_apart_from_the_main_one() {
    let work = work("windows");
    std::fs::write(
        work.join("windows.dst"),
        r##"from graphics import App, Scene, Step, Window, Color, scene, rectangle

enum Msg {
    Closed
}

fun draw(state: Int) -> Scene<Msg> {
    scene(background = Color.hex("#000080"))
}

fun windows(state: Int) -> List<Window<Msg>> {
    tools = scene(background = Color.hex("#ffffff")) {
        rectangle(10.0, 10.0, 20.0, 20.0, fill = Color.hex("#ff0000"))
    }
    [Window("tools", "Tools", tools, Msg.Closed, width = 80.0, height = 60.0)]
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 64, height = 64, windows = windows).start()
"##,
    )
    .unwrap();
    let Some(shot) = capture(&work, "windows.dst", 1) else {
        return;
    };
    // The main window has none of the other's drawings (no panel either).
    assert!(
        near(shot.at(20, 20), [0, 0, 128], 8),
        "{:?}",
        shot.at(20, 20)
    );
    assert!(
        near(shot.at(40, 40), [0, 0, 128], 8),
        "{:?}",
        shot.at(40, 40)
    );
    let tools = read_png(&work.join("shot-tools.png"));
    assert_eq!((tools.width, tools.height), (80, 60));
    assert!(
        near(tools.at(20, 20), [255, 0, 0], 8),
        "{:?}",
        tools.at(20, 20)
    );
    assert!(
        near(tools.at(50, 40), [255, 255, 255], 8),
        "{:?}",
        tools.at(50, 40)
    );
}

#[test]
fn a_3d_drawing_among_widgets_keeps_to_its_box() {
    let work = work("drawing_3d");
    std::fs::write(
        work.join("board.dst"),
        r##"from ui import App, Ui, Step, column, row, drawing
from graphics import Color, Camera, Vector, scene, scene3d, box

enum Msg {
    Frame { seconds: Float }
}

fun view(state: Int) -> Ui<Msg> {
    column(padding = 20) {
        row(gap = 100) {
            for index in 0..2 {
                drawing(scene(background = Color.hex("#dddddd")) {
                    scene3d(camera = Camera(eye = Vector(0.0, 0.0, 5.0))) {
                        box(color = Color.hex("#0000ff"))
                        box(at = Vector(9.0, 0.0, 0.0), width = 8.0, height = 0.4, depth = 0.4, color = Color.hex("#ff0000"))
                    }
                }, width = 200.0, height = 100.0, on_frame = Msg.Frame)
            }
        }
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state + 1)
}

App(0, view, update).start()
"##,
    )
    .unwrap();
    let Some(image) = capture(&work, "board.dst", 2) else {
        return;
    };
    let blue = |x, y| {
        let [r, g, b, _] = image.at(x, y);
        assert!(b > 100 && r < 60 && g < 60, "{x},{y}: {r} {g} {b}");
    };
    // A box in the middle of each drawing.
    blue(120, 70);
    blue(420, 70);
    for (x, y) in [(30, 30), (30, 110), (330, 30)] {
        assert!(near(image.at(x, y), [0xdd, 0xdd, 0xdd], 3), "{x},{y}");
    }
    // What goes past a drawing's side is cut off there.
    for x in [230, 270, 310, 530, 600] {
        assert!(
            near(image.at(x, 70), [0xff, 0xff, 0xff], 3),
            "{x}: {:?}",
            image.at(x, 70)
        );
    }
}

#[test]
fn a_3d_scene_has_shadows_glass_fog_and_glow() {
    // Seen from straight above, 100 pixels to the metre: a floor, a box
    // casting its shadow to the right, glass listed before what is under it,
    // a glowing square, a line, and copies of a solid. The second drawing is
    // far away, in the fog.
    let work = work("lit_3d");
    std::fs::write(
        work.join("lit.dst"),
        r##"from graphics import App, Camera, Color, Drawing, Fog, Light, Material, Place, Pose, Scene, Step, Vector
from graphics import box, cylinder, instances, line3d, mesh, plane, scene3d

enum Msg {
    Nothing
}

fun draw(state: Int) -> Scene<Msg> {
    above = Camera(eye = Vector(0.0, 10.0, 0.0), target = Vector(0.0, 0.0, 0.0), up = Vector(0.0, 0.0, -1.0), field_of_view = 33.4)
    glow = Material(emissive = true, glow = true)
    under = [Vector(-0.4, 0.0, -0.4), Vector(0.4, 0.0, -0.4), Vector(0.0, 0.0, 0.4)]
    both = Material(double_sided = true, emissive = true)
    Scene(
        Color.hex("#ffffff"),
        [
            scene3d(
                above,
                Light(direction = Vector(1.0, -1.0, 0.0), ambient = 0.2, intensity = 1.0, shadows = true, shadow_size = 10.0),
                [
                    plane(width = 7.0, depth = 5.0, color = Color.hex("#808080"), material = Material(specular = 0.0)),
                    box(at = Vector(-2.0, 0.5, -1.5), color = Color.hex("#0000ff")),
                    box(at = Vector(0.5, 1.5, -1.5), height = 0.1, color = Color(0.0, 1.0, 0.0, 0.5), material = Material(emissive = true, casts_shadow = false)),
                    cylinder(at = Vector(0.5, 0.3, -1.5), radius = 0.3, height = 0.6, color = Color.hex("#ff0000"), material = Material(emissive = true)),
                    box(at = Vector(2.5, 0.1, -1.5), height = 0.2, color = Color(0.4, 0.0, 0.0), material = glow),
                    mesh(under, [0, 1, 2], at = Vector(-2.0, 0.5, 1.0), color = Color.hex("#ff00ff"), material = both),
                    line3d([Vector(-1.0, 0.5, 1.0), Vector(1.0, 0.5, 1.0)], width = 6.0, color = Color.hex("#ffff00")),
                    instances(
                        box(width = 0.5, depth = 0.5, height = 0.1, material = Material(emissive = true)),
                        [Pose(at = Vector(2.0, 0.1, 1.0)), Pose(at = Vector(3.0, 0.1, 1.0))],
                        [Color.hex("#ff0000"), Color.hex("#00ffff")],
                    ),
                    plane(at = Vector(0.0, -40.0, 0.0), width = 60.0, depth = 60.0, color = Color.hex("#000000")),
                ],
                fog = Fog(Color.hex("#ffffff"), 12.0, 50.0),
            ),
        ],
    )
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 800, height = 600).start()
"##,
    )
    .unwrap();
    let Some(image) = capture(&work, "lit.dst", 2) else {
        return;
    };
    // A place in the picture, given in metres on the floor.
    let at = |x: f64, z: f64| image.at((400.0 + x * 100.0) as usize, (300.0 + z * 100.0) as usize);
    let [red, green, blue, _] = at(-3.0, 0.0);
    let floor = [red, green, blue];
    // Lit at 45 degrees: 0.2 + 0.71 of its gray.
    assert!(near(at(-3.0, 0.0), [116, 116, 116], 6), "{floor:?}");
    // The box's shadow, a metre long on its right; none on its left.
    let shadow = at(-1.2, -1.5);
    assert!(near(shadow, [26, 26, 26], 6), "{shadow:?}");
    assert!(near(at(-3.0, -1.5), floor, 3));
    assert!(near(at(-0.2, -1.5), floor, 3));
    // The glass, listed first, shows the red cylinder through it, and casts
    // no shadow.
    let glass = at(0.5, -1.5);
    assert!(near(glass, [128, 128, 0], 6), "{glass:?}");
    // Glow adds to the floor.
    let glow = at(2.5, -1.5);
    assert!(
        near(glow, [floor[0] + 102, floor[1], floor[2]], 6),
        "{glow:?}"
    );
    // A triangle seen from behind.
    assert!(near(at(-2.0, 0.9), [0xff, 0, 0xff], 3));
    // The line is six pixels wide, whatever its distance.
    assert!(
        near(at(0.0, 1.05), [0xff, 0xff, 0], 40),
        "{:?}",
        at(0.0, 1.05)
    );
    assert!(near(at(0.0, 1.2), floor, 3));
    // Copies, each its color.
    assert!(near(at(2.0, 1.0), [0xff, 0, 0], 3));
    assert!(near(at(3.0, 1.0), [0, 0xff, 0xff], 3));
    // Black, almost lost in the fog, 50 metres away.
    let far = at(-3.8, 2.7);
    assert!(near(far, [0xff, 0xff, 0xff], 12), "{far:?}");
}

#[test]
fn shapes_look_the_same_once_the_gpu_keeps_them() {
    // The first frame gives every triangle as vertices; from the second on,
    // the shapes are kept on the GPU and the frame says where their copies
    // are (issue #435). The scene stands still, so both must look the same.
    let work = work("kept_shapes");
    std::fs::create_dir_all(work.join("images")).unwrap();
    std::fs::create_dir_all(work.join("models")).unwrap();
    for file in ["images/checker.png", "models/toys.glb"] {
        std::fs::copy(root().join("examples").join(file), work.join(file)).unwrap();
    }
    std::fs::write(
        work.join("kept.dst"),
        r##"from graphics import App, Camera, Color, Fog, Light, Material, Pose, Scene, Solid, Step, Tone, Vector, asset
from graphics import box, capsule, cone, cylinder, group3d, instances, label3d, lamp, mesh, model, plane, ring, scene, scene3d, sphere, torus, tube

enum Msg {
    Nothing
}

fun toys(at: Vector, turn: Float) -> Solid<Msg> {
    checker = asset("images/checker.png")
    group3d(at = at, rotate = Vector(0.0, turn, 0.2), scale = 0.8) {
        box(at = Vector(-2.0, 0.0, 0.0), width = 0.6, height = 1.2, depth = 0.4, material = Material(texture = checker))
        box(at = Vector(-1.0, 0.0, 0.0), corner_radius = 0.2, color = Color.hex("#d94f70"))
        sphere(material = Material(texture = checker, normal_map = checker))
        cylinder(at = Vector(1.0, 0.0, 0.0), top_radius = 0.2, sides = 7, color = Color.hex("#4f7cd9"))
        cone(at = Vector(2.0, 0.0, 0.0), material = Material(metalness = 1.0, roughness = 0.4))
        torus(at = Vector(-1.5, 1.0, 0.0), rotate = Vector(1.0, 0.0, 0.0), sides = 20, color = Color(0.9, 0.8, 0.2, 0.5))
        capsule(at = Vector(0.0, 1.2, 0.0), radius = 0.2, sides = 12, material = Material(glow = true, emissive = true), color = Color(0.3, 0.1, 0.0))
        ring(at = Vector(1.5, 1.0, 0.0), rotate = Vector(2.0, 0.0, 0.0), material = Material(double_sided = true))
        tube([Vector(-2.0, -0.8, 0.0), Vector(0.0, -0.5, 0.5), Vector(2.0, -0.8, 0.0)], sides = 6)
        mesh(
            [Vector(0.0, 0.0, 0.0), Vector(0.5, 0.0, 0.0), Vector(0.0, 0.5, 0.0), Vector(0.0, 0.0, 0.5)],
            [0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3],
            at = Vector(0.0, -0.9, 0.8),
            smooth = true,
        )
        model(asset("models/toys.glb"), at = Vector(0.0, -1.2, 0.0), scale = 0.4)
    }
}

fun draw(state: Int) -> Scene<Msg> {
    fun ball(index: Int) -> Pose {
        Pose(at = Vector(index.to_float() * 0.5 - 5.0, 0.2, 3.0), scale = 0.4)
    }
    light = Light(shadows = true, ground = Color.hex("#806040"))
    scene {
        scene3d(Camera(eye = Vector(1000.0, 4.0, 1008.0), target = Vector(1000.0, 0.5, 1000.0)), light, fog = Fog(Color.hex("#99aabb"), 8.0, 40.0), tone = Tone.Filmic) {
            group3d(at = Vector(1000.0, 0.0, 1000.0)) {
                plane(width = 30.0, depth = 30.0, color = Color.hex("#7c9a5e"))
                toys(Vector(-2.2, 1.0, 0.0), 0.4)
                toys(Vector(2.2, 1.2, 0.5), 2.6)
                instances(sphere(sides = 10), (0..20).to_list().map(ball))
                label3d("Toys", at = Vector(0.0, 2.6, 0.0))
                lamp(at = Vector(0.0, 2.0, 2.0), range = 6.0)
            }
        }
    }
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    Step(state)
}

App(0, draw, update, width = 800, height = 600).start()
"##,
    )
    .unwrap();
    let Some(before) = capture(&work, "kept.dst", 0) else {
        return;
    };
    let after = capture(&work, "kept.dst", 3).unwrap();
    let mut shades = std::collections::HashSet::new();
    let mut differ = 0;
    for y in 0..before.height {
        for x in 0..before.width {
            let [red, green, blue, _] = before.at(x, y);
            shades.insert([red, green, blue]);
            if !near(after.at(x, y), [red, green, blue], 6) {
                differ += 1;
            }
        }
    }
    assert!(shades.len() > 1000, "only {} colors", shades.len());
    // (A few pixels on edges may fall on the other side.)
    assert!(differ < 200, "{differ} pixels differ");
}

#[test]
fn files_dropped_on_a_window_are_read() {
    let work = work("drop");
    std::fs::write(work.join("notes.txt"), "first notes").unwrap();
    // Windows allows no tab in a name: the tab case is left to the others.
    let tabs = !cfg!(windows);
    if tabs {
        std::fs::write(work.join("tab\tname.txt"), "x").unwrap();
    }
    std::fs::write(
        work.join("dropped.dst"),
        r##"from graphics import App, Scene, Step, Command, Dropped, scene, save
from browser import PickedFile

enum Msg {
    Drop { dropped: Dropped }
}

fun draw(state: Int) -> Scene<Msg> {
    scene()
}

fun shown(file: PickedFile) -> String {
    "{file.name}|{file.path}|{file.bytes.length()}"
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Drop { dropped } => {
            listed = dropped.files.map(shown).join("\n")
            Step(state + 1, [save("dropped", "{dropped.at.x} {dropped.at.y}\n{listed}")])
        }
    }
}

fun dropped(given: Dropped) -> Msg {
    Msg.Drop(given)
}

App(0, draw, update, width = 20, height = 20, on_drop = dropped).start()
"##,
    )
    .unwrap();
    let data = work.join("data");
    let notes = work.join("notes.txt");
    let tabbed = work.join("tab\tname.txt");
    // A folder and a missing file are left out.
    let mut dropping = format!(
        "12;7;{};{};{}",
        notes.display(),
        work.display(),
        work.join("missing").display()
    );
    if tabs {
        dropping.push_str(&format!(";{}", tabbed.display()));
    }
    let variables = [
        ("DESTRIER_APP_DATA", data.as_path()),
        ("DESTRIER_DROP_CAPTURE", Path::new(&dropping)),
    ];
    if capture_with(&work, "dropped.dst", 1, &variables).is_none() {
        return;
    }
    let mut expected = format!("12.0 7.0\nnotes.txt|{}|11", notes.display());
    if tabs {
        // A tab in a name or path comes as a space (one line per file).
        expected.push_str(&format!(
            "\ntab name.txt|{}|1",
            work.join("tab name.txt").display()
        ));
    }
    assert_eq!(
        std::fs::read_to_string(data.join("dropped")).unwrap(),
        expected
    );
}

#[test]
fn files_dropped_on_a_widgets_window_are_read() {
    let work = work("drop-ui");
    std::fs::write(work.join("notes.txt"), "first notes").unwrap();
    std::fs::write(
        work.join("dropped.dst"),
        r##"from ui import App, Ui, Step, PickedFile, column, text, save

enum Msg {
    Dropped { files: List<PickedFile> }
}

fun view(state: Int) -> Ui<Msg> {
    column {
        text("Drop here")
    }
}

fun named(file: PickedFile) -> String {
    "{file.name} {file.bytes.length()}"
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Dropped { files } => Step(state + 1, [save("dropped", files.map(named).join(","))])
    }
}

fun dropped(files: List<PickedFile>) -> Msg {
    Msg.Dropped(files)
}

App(0, view, update, on_drop = dropped).start()
"##,
    )
    .unwrap();
    let data = work.join("data");
    let dropping = format!("5;5;{}", work.join("notes.txt").display());
    let variables = [
        ("DESTRIER_APP_DATA", data.as_path()),
        ("DESTRIER_DROP_CAPTURE", Path::new(&dropping)),
    ];
    if capture_with(&work, "dropped.dst", 1, &variables).is_none() {
        return;
    }
    assert_eq!(
        std::fs::read_to_string(data.join("dropped")).unwrap(),
        "notes.txt 11"
    );
}

#[test]
fn a_window_opens_and_saves_files_through_dialogs() {
    let work = work("dialogs");
    std::fs::write(work.join("in.txt"), "hello").unwrap();
    std::fs::write(
        work.join("dialogs.dst"),
        r##"from graphics import App, Scene, Step, scene, open_files, save_file, save
from browser import PickedFile

enum Msg {
    Opened { files: List<PickedFile> }
    Saved { done: Bool }
}

fun draw(state: Int) -> Scene<Msg> {
    scene()
}

fun named(file: PickedFile) -> String {
    "{file.name} {file.bytes.length()}"
}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {
    match message {
        Msg.Opened { files } => {
            kept = save("opened", files.map(named).join(","))
            Step(state + 1, [kept, save_file("out.txt", "saved text".to_bytes(), Msg.Saved)])
        }
        Msg.Saved { done } => Step(state + 1, [save("saved", if done { "yes" } else { "no" })])
    }
}

fun opened(files: List<PickedFile>) -> Msg {
    Msg.Opened(files)
}

App(0, draw, update, width = 20, height = 20, run = [open_files(opened, kinds = ["txt"], many = true)]).start()
"##,
    )
    .unwrap();
    let data = work.join("data");
    let chosen = format!(
        "{};{}",
        work.join("in.txt").display(),
        work.join("dialogs.dst").display()
    );
    let target = work.join("out.txt");
    let variables = [
        ("DESTRIER_APP_DATA", data.as_path()),
        ("DESTRIER_OPEN_DIALOG", Path::new(&chosen)),
        ("DESTRIER_SAVE_DIALOG", target.as_path()),
    ];
    if capture_with(&work, "dialogs.dst", 1, &variables).is_none() {
        return;
    }
    let source = std::fs::read(work.join("dialogs.dst")).unwrap().len();
    assert_eq!(
        std::fs::read_to_string(data.join("opened")).unwrap(),
        format!("in.txt 5,dialogs.dst {source}")
    );
    assert_eq!(std::fs::read_to_string(data.join("saved")).unwrap(), "yes");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "saved text");
    // Cancelled: nothing chosen, nothing saved.
    std::fs::remove_dir_all(&data).unwrap();
    let empty = Path::new("");
    let variables = [
        ("DESTRIER_APP_DATA", data.as_path()),
        ("DESTRIER_OPEN_DIALOG", empty),
    ];
    capture_with(&work, "dialogs.dst", 1, &variables).unwrap();
    assert_eq!(std::fs::read_to_string(data.join("opened")).unwrap(), "");
    assert_eq!(std::fs::read_to_string(data.join("saved")).unwrap(), "no");
}

#[test]
fn a_window_shows_notifications_when_due() {
    let work = work("notify");
    std::fs::write(
        work.join("notices.dst"),
        r##"from graphics import App, Scene, Step, Command, scene, notify_at, cancel_notification, notifications_allowed
from time import Instant

class State {
    allowed: Bool = false
}

enum Msg {
    Allowed { yes: Bool }
}

fun draw(state: State) -> Scene<Msg> {
    scene()
}

fun update(state: State, message: Msg) -> Step<State, Msg> {
    match message {
        Msg.Allowed { yes } => {
            asked: List<Command<Msg>> = if yes {
                [
                    notify_at("due", Instant(0), "Harvest", "The wheat is ready"),
                    notify_at("later", Instant(4102444800000000000), "Year 2100", "Not yet"),
                    notify_at("gone", Instant(0), "Gone", "Taken back"),
                    cancel_notification("gone"),
                    notify_at("twice", Instant(0), "First", "Replaced"),
                    notify_at("twice", Instant(0), "Second", "Kept"),
                ]
            } else {
                []
            }
            Step(State(yes), asked)
        }
    }
}

fun allowed(yes: Bool) -> Msg {
    Msg.Allowed(yes)
}

App(State(), draw, update, width = 20, height = 20, run = [notifications_allowed(allowed)]).start()
"##,
    )
    .unwrap();
    let shown = work.join("shown.txt");
    let variables = [("DESTRIER_NOTIFY_CAPTURE", shown.as_path())];
    if capture_with(&work, "notices.dst", 3, &variables).is_none() {
        return;
    }
    let mut lines: Vec<String> = std::fs::read_to_string(&shown)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            "shown due\tHarvest\tThe wheat is ready",
            "shown twice\tSecond\tKept",
        ]
    );
}

#[test]
fn a_window_hears_its_gamepads() {
    let work = work("pads");
    std::fs::write(
        work.join("pads.dst"),
        r##"from graphics import App, Scene, Step, Gamepad, PadButton, scene, title, save, rumble

enum Msg {
    Pad { news: Gamepad }
}

fun draw(log: List<String>) -> Scene<Msg> {
    scene()
}

fun told(news: Gamepad) -> String {
    match news {
        Gamepad.Connected { pad, name } => "{pad} on {name}"
        Gamepad.Disconnected { pad } => "{pad} off"
        Gamepad.Pressed { pad, button } => "{pad} down {button == PadButton.East}"
        Gamepad.Released { pad, button } => "{pad} up"
        Gamepad.Moved { pad, axis, value } => "{pad} axis {value}"
    }
}

fun update(log: List<String>, message: Msg) -> Step<List<String>, Msg> {
    match message {
        Msg.Pad { news } => {
            next = log.append(told(news))
            Step(next, [title(told(news)), save("pads", next.join(";")), rumble(0, 1.0, 50)])
        }
    }
}

none_yet: List<String> = []
App(none_yet, draw, update, width = 20, height = 20, on_gamepad = Msg.Pad).start()
"##,
    )
    .unwrap();
    let data = work.join("data");
    let news = "connected 0 Xbox Controller;button 0 1 1;axis 0 0 -0.5;button 0 1 0;disconnected 0";
    let variables = [
        ("DESTRIER_APP_DATA", data.as_path()),
        ("DESTRIER_PAD_CAPTURE", Path::new(news)),
    ];
    if capture_with(&work, "pads.dst", 1, &variables).is_none() {
        return;
    }
    assert_eq!(
        std::fs::read_to_string(data.join("pads")).unwrap(),
        "0 on Xbox Controller;0 down true;0 axis -0.5;0 up;0 off"
    );
}

/// An app that shows `items` (in a scene's block) and nothing else, given
/// `options` too.
fn still_app(items: &str, options: &str) -> String {
    format!(
        r##"from graphics import App, Camera, Color, Light, Scene, Step, Vector, asset, box, plane, rectangle, scene, scene3d, sprite

enum Msg {{
    Nothing
}}

fun draw(state: Int) -> Scene<Msg> {{
    scene(background = Color(0.0, 0.0, 0.0)) {{
{items}
    }}
}}

fun update(state: Int, message: Msg) -> Step<Int, Msg> {{
    Step(state)
}}

App(0, draw, update, width = 64, height = 64{options}).start()
"##
    )
}

#[test]
fn more_images_than_one_atlas_holds_keep_their_own_pixels() {
    // Four images of 1200 by 1200 pixels: one fits in each layer of the
    // atlas. (Drawn from one layer alone, they took each other's place.)
    let work = work("layers");
    let colors: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
    let mut items = String::new();
    for (index, [red, green, blue]) in colors.into_iter().enumerate() {
        write_png(
            &work.join(format!("{index}.png")),
            1200,
            1200,
            &[red, green, blue, 255].repeat(1200 * 1200),
        );
        let (x, y) = (index % 2 * 32, index / 2 * 32);
        items += &format!(
            "        sprite(asset(\"{index}.png\"), {x}.0, {y}.0, width = 32.0, height = 32.0)\n"
        );
    }
    std::fs::write(work.join("layers.dst"), still_app(&items, "")).unwrap();
    for frames in [1, 3] {
        let Some(shot) = capture(&work, "layers.dst", frames) else {
            return;
        };
        for (index, color) in colors.into_iter().enumerate() {
            let pixel = shot.at(index % 2 * 32 + 16, index / 2 * 32 + 16);
            assert!(near(pixel, color, 2), "image {index}: {pixel:?}");
        }
    }
}

#[test]
fn a_solid_out_of_view_still_casts_its_shadow() {
    // The eye looks down at a floor; the box is above it on the left, out of
    // the picture, and the light carries its shadow to the middle.
    let work = work("unseen");
    std::fs::write(
        work.join("unseen.dst"),
        still_app(
            r##"        scene3d(Camera(eye = Vector(0.0, 6.0, 0.1)), Light(direction = Vector(1.0, -1.0, 0.0), shadows = true)) {
            plane(width = 40.0, depth = 40.0)
            box(at = Vector(-4.0, 4.0, 0.0))
        }"##,
            "",
        ),
    )
    .unwrap();
    // (Not kept on the GPU in the first frame, kept in the third.)
    for frames in [0, 3] {
        let Some(shot) = capture(&work, "unseen.dst", frames) else {
            return;
        };
        let [middle, corner] = [shot.at(32, 32)[0], shot.at(4, 4)[0]];
        assert!(
            u32::from(middle) + 40 < u32::from(corner),
            "{middle} in the shadow, {corner} out of it"
        );
    }
}

#[test]
fn an_app_can_limit_its_resolution_and_show_its_frame_times() {
    // A line one pixel wide on the right half, drawn at a quarter of the
    // window's pixels: wider and fainter.
    let work = work("limited");
    let line = "        rectangle(41.0, 0.0, 1.0, 64.0, fill = Color(1.0, 1.0, 1.0))";
    let brightest = |options: &str| {
        std::fs::write(work.join("line.dst"), still_app(line, options)).unwrap();
        let shot = capture(&work, "line.dst", 1)?;
        assert_eq!((shot.width, shot.height), (64, 64));
        (32..64).map(|x| shot.at(x, 50)[0]).max()
    };
    let Some(sharp) = brightest("") else {
        return;
    };
    let limited = brightest(", max_pixel_ratio = 0.25").unwrap();
    assert!(sharp > 250, "{sharp}");
    assert!((20..150).contains(&limited), "{limited}");
    // The times are in a dark box in the corner, over what is drawn.
    let white = "        rectangle(0.0, 0.0, 64.0, 64.0, fill = Color(1.0, 1.0, 1.0))";
    std::fs::write(
        work.join("times.dst"),
        still_app(white, ", frame_times = true"),
    )
    .unwrap();
    let shot = capture(&work, "times.dst", 2).unwrap();
    assert!(shot.at(12, 10)[0] < 120, "{:?}", shot.at(12, 10));
    assert!(shot.at(60, 60)[0] > 250, "{:?}", shot.at(60, 60));
}
