//! The MaxLang compiler.
//!
//! The front end is in place: [`lexer`] turns text into tokens and [`parser`]
//! turns tokens into the syntax tree defined in [`syntax`]. Type checking,
//! code generation and the parallel runtime come next (see the README).

pub mod diagnostic;
pub mod lexer;
pub mod parser;
pub mod source;
pub mod syntax;
pub mod tree;
