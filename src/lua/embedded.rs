//! The Luau jess embeds (`jpk/builtin` and `src/lua/stdlib`), as a run reads it.
//!
//! A release build runs the embedded copy, always. A debug build reads the file from the source
//! tree it was built from first, and falls back to the embedded copy when that tree is gone, so
//! an edit to the built-in package or the standard library takes effect in the next run of a
//! development binary without rebuilding it. Each file is read once per process.

/// A release needs neither the checkout nor a path allocation.
#[cfg(not(debug_assertions))]
pub fn source(_directory: &'static str, _name: &'static str, embedded: &'static str) -> &'static str {
    embedded
}

/// Join the checkout path only on a cache miss. Both parts come from the embedded file list.
#[cfg(debug_assertions)]
pub fn source(directory: &'static str, name: &'static str, embedded: &'static str) -> &'static str {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, PoisonError};

    type Sources = HashMap<(&'static str, &'static str), &'static str>;
    static READ: OnceLock<Mutex<Sources>> = OnceLock::new();
    let mut read = READ
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(source) = read.get(&(directory, name)) {
        return source;
    }
    let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(directory).join(name);
    let source = match std::fs::read_to_string(tree) {
        Ok(text) if text != embedded => &*Box::leak(text.into_boxed_str()),
        _ => embedded,
    };
    read.insert((directory, name), source);
    source
}
