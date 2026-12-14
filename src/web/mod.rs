//! Annotations and the `server` module's apps.
//!
//! Before the program is checked, [`annotations`] turns annotated functions
//! into plain ones and collects the routes attached to apps; then the app
//! declarations (`app = Server(...)`) and the routes become ordinary
//! Murmur functions (see [`generate`]).

pub mod annotations;
pub mod generate;
pub mod openapi;
pub mod visit;

use crate::diagnostic::Diagnostic;
use crate::source::SourceMap;
use crate::syntax::*;
use std::collections::HashSet;

/// Expands the program's annotations and apps.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    let apps: HashSet<String> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) => Some(app.name.name.clone()),
            _ => None,
        })
        .collect();
    let (collected, diagnostics) = annotations::expand(program, sources, &apps);
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    if apps.is_empty() && collected.routes.is_empty() && collected.sockets.is_empty() {
        return Vec::new();
    }
    generate::generate(program, sources, collected)
}
