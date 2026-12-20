//! Compiles the C libraries bundled with the runtime into a static archive
//! that `dst` carries inside itself and links into the programs that use the
//! `sql` module: SQLite (`runtime/sqlite`), and Mbed TLS (`runtime/mbedtls`)
//! with the runtime's TLS part (`runtime/tls.c`) for Postgres. They take long
//! to compile, so this happens once, when `dst` is built, not for every
//! program. mimalloc (`runtime/mimalloc`), the allocator for the runtime's
//! objects, goes into an archive of its own that every native program links.

fn main() {
    println!("cargo:rerun-if-changed=runtime/mimalloc");
    // On Windows, programs are compiled by MinGW's GCC with its own
    // allocator, and cannot use the parts these libraries serve yet
    // (databases, servers): `dst` carries empty archives instead.
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    if windows {
        for name in ["libdestrier_alloc.a", "libdestrier_bundled.a"] {
            std::fs::write(out.join(name), b"").expect("OUT_DIR is writable");
        }
    } else {
        program_libraries();
    }
    windows_libraries(windows, &out);
    dst_libraries();
}

/// The bundled libraries for Windows programs (SQLite, Mbed TLS and the
/// runtime's TLS part), compiled by MinGW-w64's GCC as the programs are:
/// `gcc` on Windows, the cross compiler elsewhere (for `dst build --target
/// windows`). Without one, the archive is empty and `dst` says so when a
/// Windows program needs it.
fn windows_libraries(on_windows: bool, out: &std::path::Path) {
    println!("cargo:rerun-if-env-changed=DESTRIER_WINDOWS_CC");
    println!("cargo:rerun-if-changed=runtime/win32.h");
    let archive = out.join("libdestrier_bundled_windows.a");
    let (compiler, archiver) = match std::env::var("DESTRIER_WINDOWS_CC") {
        Ok(compiler) => {
            let archiver = compiler.replace("gcc-posix", "ar").replace("gcc", "ar");
            (compiler, archiver)
        }
        Err(_) if on_windows => ("gcc".to_string(), "ar".to_string()),
        Err(_) => (
            "x86_64-w64-mingw32-gcc-posix".to_string(),
            "x86_64-w64-mingw32-ar".to_string(),
        ),
    };
    let found = std::process::Command::new(&compiler)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !found {
        if on_windows {
            panic!("building dst on Windows needs MinGW-w64's gcc on PATH (see the docs)");
        }
        std::fs::write(&archive, b"").expect("OUT_DIR is writable");
        return;
    }
    let objects = out.join("windows-objects");
    std::fs::create_dir_all(&objects).expect("OUT_DIR is writable");
    let mut sources: Vec<std::path::PathBuf> = std::fs::read_dir("runtime/mbedtls/library")
        .expect("runtime/mbedtls/library is part of the repository")
        .map(|entry| entry.expect("readable folder").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "c"))
        .collect();
    sources.sort();
    // SQLite first: it takes longest.
    sources.insert(0, "runtime/sqlite/sqlite3.c".into());
    sources.push("runtime/tls.c".into());
    sources.push("runtime/argon2.c".into());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |count| count.get());
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(source) = sources.get(index) else {
                        break;
                    };
                    let object = objects.join(format!("{index}.o"));
                    let output = std::process::Command::new(&compiler)
                        .args(["-c", "-O2", "-w", "-DDESTRIER_WINDOWS", "-Iruntime"])
                        .args(["-Iruntime/mbedtls/include", "-Iruntime/mbedtls/library"])
                        .args(["-DSQLITE_DQS=0", "-DSQLITE_THREADSAFE=1"])
                        .args([
                            "-DSQLITE_DEFAULT_FOREIGN_KEYS=1",
                            "-DSQLITE_OMIT_LOAD_EXTENSION",
                        ])
                        .args(["-DSQLITE_OMIT_DEPRECATED", "-DSQLITE_DEFAULT_MEMSTATUS=0"])
                        .arg(source)
                        .arg("-o")
                        .arg(&object)
                        .output();
                    match output {
                        Ok(output) if output.status.success() => {}
                        Ok(output) => failures.lock().expect("not poisoned").push(format!(
                            "{}: {}",
                            source.display(),
                            String::from_utf8_lossy(&output.stderr)
                        )),
                        Err(error) => failures
                            .lock()
                            .expect("not poisoned")
                            .push(format!("{}: {error}", source.display())),
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().expect("not poisoned");
    if !failures.is_empty() {
        panic!(
            "compiling the Windows libraries failed:\n{}",
            failures.join("\n")
        );
    }
    let _ = std::fs::remove_file(&archive);
    let status = std::process::Command::new(&archiver)
        .arg("rcs")
        .arg(&archive)
        .args((0..sources.len()).map(|index| objects.join(format!("{index}.o"))))
        .status()
        .expect("the archiver runs");
    assert!(status.success(), "archiving the Windows libraries failed");
}

/// The libraries `dst` itself links: mimalloc and the regex engine.
fn dst_libraries() {
    // mimalloc for `dst` itself: the compiler allocates a great deal (types,
    // names, LLVM's objects), and glibc's malloc took a fifth of a build.
    // On Linux it takes the place of malloc for the whole process, LLVM
    // included; elsewhere only Rust's allocations use it (src/main.rs).
    let mut own = cc::Build::new();
    own.file("runtime/mimalloc/src/static.c")
        .include("runtime/mimalloc/include")
        .opt_level(3)
        .debug(false)
        .warnings(false)
        .define("MI_DEBUG", "0")
        .define("MI_BUILD_RELEASE", None)
        .define("NDEBUG", None);
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux") {
        own.define("MI_MALLOC_OVERRIDE", None);
    }
    own.compile("dst_mimalloc");
    // The regex engine, also in `dst` itself, so that the type checker
    // reports bad literal patterns with the parser programs use.
    println!("cargo:rerun-if-changed=runtime/regex.c");
    cc::Build::new()
        .file("runtime/regex.c")
        .opt_level(2)
        .warnings(false)
        .define("DESTRIER_REGEX_ENGINE_ONLY", None)
        .compile("destrier_regex");
    // `dst --version` shows it (the release workflow sets it for nightlies).
    println!("cargo:rerun-if-env-changed=DESTRIER_BUILD");
}

/// The archives `dst` carries for programs: mimalloc, and the bundled
/// libraries.
fn program_libraries() {
    cc::Build::new()
        .file("runtime/mimalloc/src/static.c")
        .include("runtime/mimalloc/include")
        .opt_level(3)
        .debug(false)
        .force_frame_pointer(true)
        .warnings(false)
        .cargo_metadata(false)
        .define("MI_DEBUG", "0")
        .define("MI_BUILD_RELEASE", None)
        .define("NDEBUG", None)
        .compile("destrier_alloc");
    println!("cargo:rerun-if-changed=runtime/sqlite");
    println!("cargo:rerun-if-changed=runtime/mbedtls");
    println!("cargo:rerun-if-changed=runtime/tls.c");
    println!("cargo:rerun-if-changed=runtime/argon2.c");
    let mut build = cc::Build::new();
    build
        .file("runtime/sqlite/sqlite3.c")
        .file("runtime/tls.c")
        .file("runtime/argon2.c")
        .include("runtime/mbedtls/include")
        .include("runtime/mbedtls/library")
        .opt_level(2)
        .debug(false)
        // So profilers can walk the stack through SQLite and Mbed TLS (see
        // docs/profiling.md), as through the rest of the runtime.
        .force_frame_pointer(true)
        .warnings(false)
        .cargo_metadata(false)
        // Double-quoted strings are names only, as in Postgres.
        .define("SQLITE_DQS", "0")
        .define("SQLITE_THREADSAFE", "1")
        .define("SQLITE_DEFAULT_FOREIGN_KEYS", "1")
        .define("SQLITE_OMIT_LOAD_EXTENSION", None)
        .define("SQLITE_OMIT_DEPRECATED", None)
        .define("SQLITE_DEFAULT_MEMSTATUS", "0");
    let mut sources: Vec<_> = std::fs::read_dir("runtime/mbedtls/library")
        .expect("runtime/mbedtls/library is part of the repository")
        .map(|entry| entry.expect("readable folder").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "c"))
        .collect();
    sources.sort();
    build.files(sources);
    build.compile("destrier_bundled");
}
