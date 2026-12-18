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
