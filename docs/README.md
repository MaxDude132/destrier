# Murmur documentation

- [A tour of Murmur](tutorial.md): install the compiler, then learn the language step by step, from bindings to automatic concurrency, atomic blocks and modules.
- [Standard library reference](library/README.md): every built-in method and every library module.
- [Deploying a web app](deployment.md): settings from the environment, health checks, the Dockerfile, HTTPS, reverse proxies, shutting down and migrations.
- [Spec questions](spec-questions.md): every design decision made while building the compiler, with the reasoning and the alternatives that were rejected.

Every Murmur example in these pages is a whole program, and `cargo test --test docs` runs each one with `mur run` and compares its output with the output shown under it (see [tests/docs.rs](../tests/docs.rs) for the conventions). Examples that make web requests only run when `MURMUR_DOCS_NETWORK` is set.
