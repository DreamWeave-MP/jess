//! `@jess/tensor`'s kernels on the machine's GPU: the built-in package's own sweep
//! (`jpk/builtin/tests/tensor/gpu.jsl`), run here because a package's tests can't skip a machine
//! without one.

use std::path::Path;
use std::process::Command;

#[test]
fn every_kernel_matches_its_reference() {
    if crate::gpu::gpu("every_kernel_matches_its_reference").is_none() {
        return;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_jess"))
        .arg("test")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("jpk/builtin/tests/tensor/gpu.jsl"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
