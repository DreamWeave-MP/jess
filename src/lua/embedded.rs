//! The Luau jess embeds (`jpk/builtin` and `src/lua/stdlib`), as a run reads it.
//!
//! A release build runs the embedded copy, always. A debug build reads the file from the source
//! tree it was built from first, and falls back to the embedded copy when that tree is gone, so
//! an edit to the built-in package or the standard library takes effect in the next run of a
//! development binary without rebuilding it. Each file is read once per process.

/// The source of the embedded file at `path`, from the repository root, whose embedded copy is
/// `embedded`.
#[cfg(not(debug_assertions))]
pub fn source(_path: &str, embedded: &'static str) -> &'static str {
    embedded
}

/// The source of the embedded file at `path`, from the repository root, whose embedded copy is
/// `embedded`.
#[cfg(debug_assertions)]
pub fn source(path: &str, embedded: &'static str) -> &'static str {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, PoisonError};

    static READ: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut read = READ
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(source) = read.get(path) {
        return source;
    }
    let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    let source = match std::fs::read_to_string(tree) {
        Ok(text) if text != embedded => &*Box::leak(text.into_boxed_str()),
        _ => embedded,
    };
    read.insert(path.to_owned(), source);
    source
}
