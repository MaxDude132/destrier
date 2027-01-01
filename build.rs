//! Compiles the C libraries bundled with the runtime into a static archive
//! that `dst` carries inside itself and links into the programs that use the
//! `sql` module: SQLite (`runtime/sqlite`), and Mbed TLS (`runtime/mbedtls`)
//! with the runtime's TLS part (`runtime/tls.c`) for Postgres; and libwebp
//! (`runtime/webp`) for the `images` module. They take long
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
    android_libraries(&out);
    ios_libraries(&out);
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
    cross_archive(
        &archive,
        &out.join("windows-objects"),
        &compiler,
        &archiver,
        &["-DDESTRIER_WINDOWS"],
        "Windows",
    );
}

/// The bundled libraries for Android programs, one archive per processor
/// (`libdestrier_bundled_android_<abi>.a`), compiled by the NDK's Clang for
/// Android 10 (API level 29), as programs are (src/android.rs). Without the
/// NDK, the archives are empty and `dst` says so when an Android program
/// needs them.
fn android_libraries(out: &std::path::Path) {
    for variable in [
        "DESTRIER_ANDROID_NDK",
        "ANDROID_NDK_HOME",
        "ANDROID_NDK_ROOT",
        "ANDROID_NDK_LATEST_HOME",
        "ANDROID_NDK",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
    ] {
        println!("cargo:rerun-if-env-changed={variable}");
    }
    let tools = android_ndk_tools();
    for (abi, triple) in [
        ("arm64", "aarch64-linux-android"),
        ("x86_64", "x86_64-linux-android"),
    ] {
        let archive = out.join(format!("libdestrier_bundled_android_{abi}.a"));
        let allocator = out.join(format!("libdestrier_alloc_android_{abi}.a"));
        let Some(tools) = &tools else {
            std::fs::write(&archive, b"").expect("OUT_DIR is writable");
            std::fs::write(&allocator, b"").expect("OUT_DIR is writable");
            continue;
        };
        let script = if cfg!(windows) { ".cmd" } else { "" };
        let extension = if cfg!(windows) { ".exe" } else { "" };
        let compiler = tools.join(format!("{triple}29-clang{script}"));
        let archiver = tools.join(format!("llvm-ar{extension}"));
        cross_archive(
            &archive,
            &out.join(format!("android-{abi}-objects")),
            &compiler.to_string_lossy(),
            &archiver.to_string_lossy(),
            &["-DDESTRIER_ANDROID", "-fPIC"],
            "Android",
        );
        // mimalloc, as for every native program: Android's own allocator
        // maps and unmaps each large block, which made growing lists some
        // thousand times slower.
        let object = out.join(format!("android-{abi}-mimalloc.o"));
        let status = std::process::Command::new(&compiler)
            .args(["-c", "-O3", "-w", "-fPIC", "-fno-omit-frame-pointer"])
            .args(["-DMI_DEBUG=0", "-DMI_BUILD_RELEASE", "-DNDEBUG"])
            .arg("-Iruntime/mimalloc/include")
            .arg("runtime/mimalloc/src/static.c")
            .arg("-o")
            .arg(&object)
            .status()
            .expect("the NDK's Clang runs");
        assert!(status.success(), "compiling mimalloc for Android failed");
        let _ = std::fs::remove_file(&allocator);
        let status = std::process::Command::new(&archiver)
            .arg("rcs")
            .arg(&allocator)
            .arg(&object)
            .status()
            .expect("the archiver runs");
        assert!(status.success(), "archiving mimalloc for Android failed");
    }
}

/// The bundled libraries for iOS programs, for devices
/// (`libdestrier_bundled_ios.a`) and the simulator
/// (`libdestrier_bundled_ios_simulator.a`), compiled by Xcode's Clang as
/// programs are (src/ios.rs). Only on a Mac with Xcode's iOS SDKs; else
/// the archives are empty and `dst` says so when an iOS program needs them.
fn ios_libraries(out: &std::path::Path) {
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    let mac = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos");
    let xcrun = |arguments: &[&str]| -> Option<String> {
        let output = std::process::Command::new("xcrun")
            .args(arguments)
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    for (name, sdk, triple) in [
        ("ios", "iphoneos", "arm64-apple-ios15.0"),
        (
            "ios_simulator",
            "iphonesimulator",
            "arm64-apple-ios15.0-simulator",
        ),
    ] {
        let archive = out.join(format!("libdestrier_bundled_{name}.a"));
        let found = if mac {
            xcrun(&["--sdk", sdk, "--show-sdk-path"])
                .zip(xcrun(&["--sdk", sdk, "--find", "clang"]))
                .zip(xcrun(&["--sdk", sdk, "--find", "ar"]))
        } else {
            None
        };
        let Some(((root, compiler), archiver)) = found else {
            std::fs::write(&archive, b"").expect("OUT_DIR is writable");
            continue;
        };
        cross_archive(
            &archive,
            &out.join(format!("{name}-objects")),
            &compiler,
            &archiver,
            &[
                "-target",
                triple,
                "-isysroot",
                &root,
                "-DDESTRIER_IOS",
                "-fPIC",
            ],
            "iOS",
        );
    }
}

/// The NDK's `toolchains/llvm/prebuilt/<host>/bin`, found as `dst` finds
/// it (src/android.rs): from the variables naming the NDK, else the newest
/// `ndk/<version>` of the Android SDK.
fn android_ndk_tools() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let named = [
        "DESTRIER_ANDROID_NDK",
        "ANDROID_NDK_HOME",
        "ANDROID_NDK_ROOT",
        "ANDROID_NDK_LATEST_HOME",
        "ANDROID_NDK",
    ]
    .into_iter()
    .filter_map(|variable| std::env::var_os(variable).filter(|folder| !folder.is_empty()))
    .map(PathBuf::from)
    .find(|folder| folder.join("toolchains").is_dir());
    let ndk = named.or_else(|| {
        ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
            .into_iter()
            .filter_map(|variable| std::env::var_os(variable).filter(|folder| !folder.is_empty()))
            .filter_map(|sdk| std::fs::read_dir(PathBuf::from(sdk).join("ndk")).ok())
            .flat_map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()))
            .filter(|path| path.join("toolchains").is_dir())
            .max_by_key(|path| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .split('.')
                    .map(|part| part.parse::<u64>().unwrap_or(0))
                    .collect::<Vec<_>>()
            })
    })?;
    let host = if cfg!(windows) {
        "windows-x86_64"
    } else if cfg!(target_os = "macos") {
        "darwin-x86_64"
    } else {
        "linux-x86_64"
    };
    let tools = ndk.join("toolchains/llvm/prebuilt").join(host).join("bin");
    tools.is_dir().then_some(tools)
}

/// libwebp's source files.
fn webp_sources() -> Vec<std::path::PathBuf> {
    let mut sources: Vec<std::path::PathBuf> =
        ["src/dec", "src/dsp", "src/enc", "src/utils", "sharpyuv"]
            .iter()
            .flat_map(|folder| {
                std::fs::read_dir(std::path::Path::new("runtime/webp").join(folder))
                    .expect("runtime/webp is part of the repository")
            })
            .map(|entry| entry.expect("readable folder").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "c"))
            .collect();
    sources.sort();
    sources
}

/// Compiles SQLite, Mbed TLS, libwebp, the runtime's TLS part and Argon2 with
/// `compiler` (and `flags`) on every core, into `archive`.
fn cross_archive(
    archive: &std::path::Path,
    objects: &std::path::Path,
    compiler: &str,
    archiver: &str,
    flags: &[&str],
    system: &str,
) {
    std::fs::create_dir_all(objects).expect("OUT_DIR is writable");
    let mut sources: Vec<std::path::PathBuf> = std::fs::read_dir("runtime/mbedtls/library")
        .expect("runtime/mbedtls/library is part of the repository")
        .map(|entry| entry.expect("readable folder").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "c"))
        .collect();
    sources.sort();
    // SQLite first: it takes longest.
    sources.insert(0, "runtime/sqlite/sqlite3.c".into());
    sources.extend(webp_sources());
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
                    let output = std::process::Command::new(compiler)
                        .args(["-c", "-O2", "-w", "-Iruntime"])
                        .args(HARDENING)
                        .args(flags)
                        .args(["-Iruntime/mbedtls/include", "-Iruntime/mbedtls/library"])
                        .args(["-Iruntime/webp", "-DWEBP_USE_THREAD"])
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
            "compiling the {system} libraries failed:\n{}",
            failures.join("\n")
        );
    }
    let _ = std::fs::remove_file(archive);
    let status = std::process::Command::new(archiver)
        .arg("rcs")
        .arg(archive)
        .args((0..sources.len()).map(|index| objects.join(format!("{index}.o"))))
        .status()
        .expect("the archiver runs");
    assert!(status.success(), "archiving the {system} libraries failed");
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
    let mut regex = cc::Build::new();
    regex
        .file("runtime/regex.c")
        .opt_level(2)
        .define("DESTRIER_REGEX_ENGINE_ONLY", None);
    warn(&mut regex);
    regex.compile("destrier_regex");
    // `dst --version` shows it (the release workflow sets it for nightlies).
    println!("cargo:rerun-if-env-changed=DESTRIER_BUILD");
}

/// What stops a program rather than let it write past a buffer: a mark on
/// the stack of functions with arrays, and the C library's checked copies.
/// As the runtime is compiled (`hardening_flags` in src/driver.rs).
const HARDENING: [&str; 3] = [
    "-fstack-protector-strong",
    "-U_FORTIFY_SOURCE",
    "-D_FORTIFY_SOURCE=2",
];

/// Adds [`HARDENING`], which MinGW's C library has only in part.
fn harden(build: &mut cc::Build) {
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os != "windows") {
        for flag in HARDENING {
            build.flag(flag);
        }
    }
}

/// The C compiler's warnings for Destrier's own files, shown by Cargo and,
/// with `DESTRIER_DENY_WARNINGS` (CI), errors: as scripts/check-runtime.sh
/// does for the rest of the runtime.
fn warn(build: &mut cc::Build) {
    println!("cargo:rerun-if-env-changed=DESTRIER_DENY_WARNINGS");
    build
        .warnings(true)
        .extra_warnings(false)
        .flag_if_supported("-Werror=implicit-function-declaration")
        .flag_if_supported("-Werror=int-conversion")
        .flag_if_supported("-Werror=incompatible-pointer-types")
        .warnings_into_errors(std::env::var_os("DESTRIER_DENY_WARNINGS").is_some());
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
    println!("cargo:rerun-if-changed=runtime/webp");
    println!("cargo:rerun-if-changed=runtime/tls.c");
    println!("cargo:rerun-if-changed=runtime/argon2.c");
    // Destrier's own files, with the compiler's warnings; the libraries
    // below are as their authors wrote them.
    let mut own = cc::Build::new();
    own.file("runtime/tls.c")
        .file("runtime/argon2.c")
        .include("runtime/mbedtls/include")
        .include("runtime/mbedtls/library")
        .opt_level(2)
        .debug(false)
        .force_frame_pointer(true)
        .cargo_metadata(false);
    harden(&mut own);
    warn(&mut own);
    let mut build = cc::Build::new();
    harden(&mut build);
    build
        .objects(own.compile_intermediates())
        .file("runtime/sqlite/sqlite3.c")
        .include("runtime/mbedtls/include")
        .include("runtime/mbedtls/library")
        .include("runtime/webp")
        .define("WEBP_USE_THREAD", None)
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
    build.files(webp_sources());
    build.compile("destrier_bundled");
}
