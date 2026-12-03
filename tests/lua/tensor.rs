//! `@jess/tensor` on the machine's GPU: the built-in package's own suites of its kernels and graphs
//! (`jpk/builtin/tests/tensor`), run here because a package's tests can't skip a machine without one.

use std::path::Path;
use std::process::Command;

/// Runs a suite of the package's that needs a GPU.
fn suite(test: &str, name: &str) {
    if crate::gpu::gpu(test).is_none() {
        return;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_jess"))
        .arg("test")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("jpk/builtin/tests/tensor")
                .join(name),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn every_kernel_matches_its_reference() {
    suite("every_kernel_matches_its_reference", "gpu.jsl");
}

#[test]
fn a_graph_matches_its_reference_at_every_position() {
    suite("a_graph_matches_its_reference_at_every_position", "graph.jsl");
}

#[test]
fn a_devices_own_matrices_match_the_reference() {
    suite("a_devices_own_matrices_match_the_reference", "matrices.jsl");
}
