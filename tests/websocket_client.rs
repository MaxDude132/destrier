//! Tests of the `http` module's `WebSocket` (runtime/websocket.c) against a
//! small websocket server started by the test itself (tests/support/
//! websocket.rs), so that no network access is needed.

#[path = "support/websocket.rs"]
mod websocket;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn cases() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/http")
}

#[test]
fn websocket_client() {
    let base = websocket::serve();
    let work = std::env::temp_dir().join(format!("destrier-websocket-{}", std::process::id()));
    std::fs::create_dir_all(&work).expect("a temporary directory");
    let built = Command::new(env!("CARGO_BIN_EXE_dst"))
        .arg("build")
        .arg(cases().join("websocket.dst"))
        .current_dir(&work)
        .output()
        .expect("the dst binary runs");
    assert!(
        built.status.success(),
        "websocket.dst does not compile:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let expected = std::fs::read_to_string(cases().join("websocket.output"))
        .expect("websocket.output")
        .replace("BASE", &base);
    for threads in [1, 4] {
        let mut child =
            Command::new(work.join(format!("websocket{}", std::env::consts::EXE_SUFFIX)))
                .env("DESTRIER_THREADS", threads.to_string())
                .env("DESTRIER_CHECK_LEAKS", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the program runs");
        writeln!(child.stdin.take().expect("stdin"), "{base}").expect("stdin");
        let output = child.wait_with_output().expect("the program ends");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "with {threads} threads; errors:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "with {threads} threads");
    }
    let _ = std::fs::remove_dir_all(&work);
}
