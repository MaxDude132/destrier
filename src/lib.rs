//! The MaxLang compiler.
//!
//! [`lexer`] turns text into tokens, [`parser`] turns tokens into the syntax
//! tree defined in [`syntax`], and [`checker`] checks its types, using the
//! type representation in [`types`]. Code generation and the parallel
//! runtime come next (see the README).

pub mod checker;
pub mod diagnostic;
pub mod lexer;
pub mod parser;
pub mod source;
pub mod syntax;
pub mod tree;
pub mod types;
