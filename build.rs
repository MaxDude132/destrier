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
    if windows {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
        for name in ["libdestrier_alloc.a", "libdestrier_bundled.a"] {
            std::fs::write(out.join(name), b"").expect("OUT_DIR is writable");
        }
    } else {
        program_libraries();
    }
    dst_libraries();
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
