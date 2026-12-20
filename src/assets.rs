//! Files read at build time with `asset("images/hero.png")` (the `graphics`
//! module): the path is a string literal, relative to the file that names
//! it, and the file's bytes are put into the program.

use crate::checker::Checked;
use crate::diagnostic::Diagnostic;
use crate::source::SourceMap;
use std::path::{Path, PathBuf};

/// Where `literal`, written in the file named `file`, points.
pub fn resolve(file: &str, literal: &str) -> PathBuf {
    let path = Path::new(literal);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match Path::new(file).parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder.join(path),
        _ => path.to_path_buf(),
    }
}

/// The bytes of every asset the program reads, in the order of its calls,
/// for the build cache's key: an asset that changes rebuilds the program.
pub fn contents(checked: &Checked) -> Vec<&[u8]> {
    checked
        .asset_paths
        .iter()
        .filter_map(|(span, _)| checked.assets.get(span))
        .map(Vec::as_slice)
        .collect()
}

/// Reads the assets the program's `asset` calls name, into
/// `checked.assets`; a file that cannot be read is an error.
pub fn read(checked: &mut Checked, sources: &SourceMap) -> Vec<Diagnostic> {
    let mut problems = Vec::new();
    for (span, literal) in &checked.asset_paths {
        let path = resolve(&sources.file(span.start).name, literal);
        match std::fs::read(&path) {
            Ok(bytes) => {
                checked.assets.insert(*span, bytes);
            }
            Err(error) => problems.push(
                Diagnostic::error(
                    format!(
                        "cannot read the asset `{}`: {}",
                        crate::source::shown_path(&path),
                        crate::source::read_problem(&error)
                    ),
                    *span,
                )
                .with_label("read when the program is built"),
            ),
        }
    }
    problems
}
