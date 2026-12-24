//! `value.map_failure(change)` and `!` converting a failure through the
//! target class's `from` (spec-questions item 86).
//!
//! The type checker records each such use. This module writes one generic
//! helper,
//!
//! ```text
//! fun built_in.failure.map<S, E, F>(value: S ! E, change: (E) -> F) -> S ! F
//! ```
//!
//! rewrites `value.map_failure(change)` to `built_in.failure.map(value,
//! change)` and a converting `value?` to `built_in.failure.map(value,
//! Class.from)?`, then checks the program again. The effect analysis and
//! code generation see an ordinary call.

use crate::checker::{self, Checked, FailureRequest};
use crate::diagnostic::Diagnostic;
use crate::parser;
use crate::source::{SourceFile, SourceMap, Span};
use crate::stable::HashMap;
use crate::syntax::*;
use crate::values::Replacement;

/// Where the helper is shown to come from.
pub const GENERATED_FILE: &str = "<failures>";

/// What a plain value given for a `Translated<T>` becomes a call of.
pub const TRANSLATED_HELPER: &str = "sql.translated_default";
/// The same, for a `Translated<T?>`.
pub const TRANSLATED_OPTIONAL_HELPER: &str = "sql.translated_optional";

/// The helper's full name, which no program can write.
pub const HELPER: &str = "built_in.failure.map";

const SOURCE: &str = "fun Helper<S, E, F>(value: S ! E, change: (E) -> F) -> S ! F {
    match value {
        Failure(error) => fail change(error)
        success => success
    }
}
";

/// Checks the program, rewriting its failure conversions first: `sources`
/// gains the helper's file and the positions of the code written.
pub fn check_with(
    program: &mut Program,
    sources: &mut SourceMap,
    known: Option<Checked>,
) -> (Checked, Vec<Diagnostic>) {
    let (checked, diagnostics) = crate::expect::check_with(program, sources, known);
    if !diagnostics.is_empty() || checked.failure_requests.is_empty() {
        return (checked, diagnostics);
    }
    let written = program
        .items
        .iter()
        .any(|item| matches!(item, Item::Function(function) if function.name.name == HELPER));
    let mut next = sources.end() + 1;
    if !written {
        let (mut generated, errors) = parser::parse_program_at(SOURCE, next);
        sources
            .files
            .push(SourceFile::new(GENERATED_FILE, SOURCE).at(next));
        if !errors.is_empty() {
            return (checked, errors);
        }
        let names = HashMap::from_iter([("Helper".to_string(), HELPER.to_string())]);
        crate::modules::rename_items(&mut generated.items, names, HashMap::default());
        program.items.extend(generated.items);
        next = sources.end() + 1;
    }
    let base = next;
    let mut span = || {
        next += 1;
        Span::new(next - 1, next)
    };
    let mut replacements = HashMap::default();
    for request in &checked.failure_requests {
        match request {
            FailureRequest::Map(at) => {
                replacements.insert(*at, Replacement::Lifted(HELPER.to_string(), span()));
            }
            FailureRequest::Translated(at, optional) => {
                let helper = if *optional {
                    TRANSLATED_OPTIONAL_HELPER
                } else {
                    TRANSLATED_HELPER
                };
                replacements.insert(
                    *at,
                    Replacement::Wrapped(helper.to_string(), [span(), span()]),
                );
            }
            FailureRequest::Entries(at) => {
                replacements.insert(
                    *at,
                    Replacement::Method("entries".to_string(), [span(), span()]),
                );
            }
            FailureRequest::Convert(at, class) => {
                replacements.insert(
                    *at,
                    Replacement::Converted {
                        helper: HELPER.to_string(),
                        class: class.clone(),
                        spans: [span(), span(), span(), span()],
                    },
                );
            }
        }
    }
    sources.files.push(
        SourceFile::new(
            format!("{GENERATED_FILE} calls"),
            " ".repeat(next - base + 1),
        )
        .at(base),
    );
    crate::modules::replace_expressions(&mut program.items, &replacements);
    checker::check_again(program, checked)
}
