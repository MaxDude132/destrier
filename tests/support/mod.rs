//! Helpers shared by the test files (each includes this as `mod support;`).

use std::process::Child;

/// Asks a running server to stop as Ctrl-C would: SIGTERM on Linux and
/// macOS; on Windows, which has no such signal, the event the server waits
/// on, `Local\destrier-stop-<process id>` (runtime/server.c).
#[cfg(unix)]
pub fn stop_gracefully(child: &Child) {
    let status = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("kill runs");
    assert!(status.success(), "kill -TERM failed");
}

#[cfg(windows)]
pub fn stop_gracefully(child: &Child) {
    unsafe extern "system" {
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
        fn SetEvent(event: isize) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    let name: Vec<u16> = format!("Local\\destrier-stop-{}", child.id())
        .encode_utf16()
        .chain([0])
        .collect();
    // The server makes the event as it starts listening.
    for _ in 0..200 {
        let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if event != 0 {
            unsafe {
                SetEvent(event);
                CloseHandle(event);
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the server's stop event never appeared");
}
