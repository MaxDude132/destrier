//! The Destrier compiler.
//!
//! [`lexer`] turns text into tokens, [`parser`] turns tokens into the syntax
//! tree defined in [`syntax`], and [`checker`] checks its types, using the
//! type representation in [`types`]. [`codegen`] turns the checked program
//! into LLVM IR, and [`driver`] compiles that and links it with the runtime
//! into a native program, after [`escape`] puts objects that cannot outlive
//! their function on the stack. [`graph`] infers each function's effects and builds
//! the dependency graph the parallel runtime will run (see the README). Before
//! both, [`lift`] moves local functions to the top level.

pub mod admin_page;
pub mod android;
pub mod android_bundle;
pub mod apart;
pub mod arguments;
pub mod assets;
pub mod benchmarks;
pub mod built_ins;
pub mod checker;
pub mod codegen;
pub mod constants;
pub mod coverage;
pub mod css_styles;
pub mod debug;
pub mod debug_values;
pub mod defaults;
pub mod diagnostic;
pub mod document;
pub mod driver;
pub mod early;
pub mod enums;
pub mod equality;
pub mod escape;
pub mod expect;
pub mod failures;
pub mod fix;
pub mod foreign;
pub mod format;
pub mod frontend;
pub mod graph;
pub mod head;
pub mod ios;
pub mod ios_bundle;
pub mod items;
pub mod json;
pub mod lexer;
pub mod lift;
pub mod mail_widgets;
pub mod modules;
pub mod objects;
pub mod offline;
pub mod packages;
pub mod pages_fix;
pub mod parser;
pub mod phone;
pub mod probes;
pub mod redis;
pub mod regex;
pub mod server;
pub mod sides;
pub mod source;
pub mod sql;
pub mod stable;
pub mod stores;
pub mod syntax;
pub mod templates;
pub mod testing;
pub mod tree;
pub mod types;
pub mod values;
pub mod variants;
pub mod web;
pub mod widgets_fix;
