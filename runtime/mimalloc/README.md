# mimalloc

[mimalloc](https://github.com/microsoft/mimalloc) 2.3.2 (v2 series), MIT
license (`LICENSE`), copied unchanged: `src/` and `include/` only. `build.rs`
compiles `src/static.c` into `libdestrier_alloc.a`, which `dst` links into every
native program; the runtime allocates its objects with `mi_malloc` and
`mi_free` (see "Memory" in `runtime/runtime.c`). It does not replace `malloc`
for the rest of the program. Browser builds (WebAssembly) do not use it.
