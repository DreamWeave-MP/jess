//! Every integration test, in one binary: the verified toolchain links each test binary with a
//! whole-program LTO over jess and l3i, so one link is the difference between a suite that builds
//! in minutes and one that builds in an hour. Run one area with a filter:
//! `cargo test --test integration cli::`, `... lua::package::`, `... lua::luau_style::`.

// Pull in the library's own module declarations so every private #[test] is registered
// automatically. Both paths to the kernel must see the same Rust types and process statics.
extern crate self as jess;
#[path = "../src/lib.rs"]
mod unit;
pub use unit::*;

// Exercise the command tree and guide renderer here. The executable alone runs main.
#[path = "../src/main.rs"]
#[expect(dead_code, reason = "command metadata tests do not dispatch the CLI")]
mod program;

#[cfg(windows)]
mod crash;

mod cli;
#[path = ""]
mod integration {
    #[cfg(feature = "gpu")]
    pub mod gpu;
    mod host;
    mod input;
    mod lua;
    mod render;
    mod runtime;
    mod shader;
}
