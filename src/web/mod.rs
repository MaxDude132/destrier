//! Annotations, the `server` module's apps and the `browser` module's
//! pages with routes (see [`pages`]).
//!
//! Before the program is checked, [`annotations`] turns annotated functions
//! into plain ones and collects the routes attached to apps; then the app
//! declarations (`app = Server(...)`) and the routes become ordinary
//! Destrier functions (see [`generate`]).

pub mod admin;
pub mod annotations;
pub mod forms;
pub mod generate;
pub mod openapi;
pub mod pages;
pub mod visit;

use crate::diagnostic::Diagnostic;
use crate::source::SourceMap;
use crate::syntax::*;
use std::collections::HashSet;

/// Expands the program's annotations and apps.
pub fn expand(program: &mut Program, sources: &mut SourceMap) -> Vec<Diagnostic> {
    // The admin first: it writes routes for the annotations to attach.
    let diagnostics = admin::expand(program, sources);
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    let apps: HashSet<String> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::App(app) => Some(app.name.name.clone()),
            _ => None,
        })
        .collect();
    let (mut collected, diagnostics) = annotations::expand(program, sources, &apps);
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    // Forms read into a class (`on_submit_form`).
    let diagnostics = forms::expand(program, sources);
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    // Pages first: their apps become plain bindings again.
    let diagnostics = pages::expand(program, sources, &mut collected);
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    let servers = program
        .items
        .iter()
        .any(|item| matches!(item, Item::App(_)));
    if !servers
        && collected.routes.is_empty()
        && collected.sockets.is_empty()
        && collected.middleware.is_empty()
        && collected.jobs.is_empty()
        && collected.schedules.is_empty()
    {
        return Vec::new();
    }
    generate::generate(program, sources, collected)
}
