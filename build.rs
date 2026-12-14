//! Compiles the C libraries bundled with the runtime (`runtime/sqlite`) into
//! a static archive that `mur` carries inside itself and links into the
//! programs that use the `sql` module. They take long to compile, so this
//! happens once, when `mur` is built, not for every program.

fn main() {
    println!("cargo:rerun-if-changed=runtime/sqlite");
    cc::Build::new()
        .file("runtime/sqlite/sqlite3.c")
        .opt_level(2)
        .debug(false)
        .warnings(false)
        .cargo_metadata(false)
        // Double-quoted strings are names only, as in Postgres.
        .define("SQLITE_DQS", "0")
        .define("SQLITE_THREADSAFE", "1")
        .define("SQLITE_DEFAULT_FOREIGN_KEYS", "1")
        .define("SQLITE_OMIT_LOAD_EXTENSION", None)
        .define("SQLITE_OMIT_DEPRECATED", None)
        .define("SQLITE_DEFAULT_MEMSTATUS", "0")
        .compile("murmur_sqlite");
}
