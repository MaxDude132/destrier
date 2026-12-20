//! Starts the adapter with a small tree and prints what screen readers ask
//! for, for 8 seconds: `cargo run --example smoke` under a desktop session
//! (with Orca, Accerciser or another AT-SPI client).
use std::ffi::c_char;

fn main() {
    let tree = "focus 1\n1\t-\twindow\t0 0 300 200\t0\t\tSmoke\t\t\n\
                2\t1\theading\t10 10 100 20\t1\t\tHello\t\t\n\
                3\t1\tbutton\t10 40 80 30\t0\tfc\tPress me\t\t\n";
    unsafe { destrier_access::destrier_access_start(std::ptr::null_mut()) };
    destrier_access::destrier_access_focus(1);
    let mut buffer = [0 as c_char; 256];
    for _ in 0..80 {
        // Again and again, as the runtime does after each change.
        unsafe {
            destrier_access::destrier_access_update(tree.as_ptr() as *const c_char, tree.len())
        };
        let length = unsafe { destrier_access::destrier_access_take(buffer.as_mut_ptr(), 256) };
        if length > 0 {
            let line: Vec<u8> = buffer[..length].iter().map(|byte| *byte as u8).collect();
            let line = String::from_utf8_lossy(&line);
            println!("asked: {line}");
            // As the window does: the tree once a screen reader listens.
            if line == "0 on" {
                unsafe {
                    destrier_access::destrier_access_update(
                        tree.as_ptr() as *const c_char,
                        tree.len(),
                    )
                };
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
