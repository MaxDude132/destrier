//! The Murmur compiler.
//!
//! [`lexer`] turns text into tokens, [`parser`] turns tokens into the syntax
//! tree defined in [`syntax`], and [`checker`] checks its types, using the
//! type representation in [`types`]. [`codegen`] turns the checked program
//! into LLVM IR, and [`driver`] compiles that and links it with the runtime
//! into a native program. [`graph`] infers each function's effects and builds
//! the dependency graph the parallel runtime will run (see the README).

pub mod checker;
pub mod codegen;
pub mod diagnostic;
pub mod driver;
pub mod enums;
pub mod graph;
pub mod lexer;
pub mod parser;
pub mod source;
pub mod syntax;
pub mod tree;
pub mod types;
