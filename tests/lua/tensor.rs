//! `@jess/tensor` on the machine's GPU: the built-in package's own suites of its kernels and graphs
//! (`jpk/builtin/tests/tensor`), run here because a package's tests can't skip a machine without one.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

/// Far past what a suite takes anywhere: only one that never ends reaches it.
const LONGEST: Duration = Duration::from_mins(20);

/// Runs a suite of the package's that needs a GPU.
fn suite(test: &str, name: &str) {
    if crate::gpu::gpu(test).is_none() {
        return;
    }
    let said = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.txt"));
    let out = File::create(&said).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_jess"))
        .arg("test")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("jpk/builtin/tests/tensor")
                .join(name),
        )
        .stdout(out.try_clone().unwrap())
        .stderr(out)
        .spawn()
        .unwrap();
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if began.elapsed() > LONGEST {
            break None;
        }
        thread::sleep(Duration::from_millis(50));
    };
    if status.is_none() {
        // Past the harness, which shows nothing of a test that doesn't end: what follows may not.
        io::stderr().write_all(&fs::read(&said).unwrap()).unwrap();
    }
    // Where one that never ends is stuck, which a Mac can say of a process.
    let stuck = if status.is_none() && cfg!(target_os = "macos") {
        let sampled = Command::new("sample").arg(child.id().to_string()).arg("3").output();
        sampled.map_or_else(
            |problem| problem.to_string(),
            |sampled| String::from_utf8_lossy(&sampled.stdout).into_owned(),
        )
    } else {
        String::new()
    };
    if status.is_none() {
        child.kill().unwrap();
    }
    let output = fs::read(&said).unwrap();
    assert!(
        status.is_some_and(|status| status.success()),
        "{status:?} after {:?}\n{}{stuck}",
        began.elapsed(),
        String::from_utf8_lossy(&output)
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
