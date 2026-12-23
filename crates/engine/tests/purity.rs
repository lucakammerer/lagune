//! The engine must not reach IO, the clock, threads or randomly seeded hash maps, directly or
//! through a dependency. All of them need `std`, so building for a target without it proves this.

use std::{path::Path, process::Command};

#[test]
fn engine_builds_without_std() {
    let output = Command::new(env!("CARGO"))
        .args(["check", "--locked", "--target", "x86_64-unknown-none"])
        .arg("--manifest-path")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .arg("--target-dir")
        .arg(env!("CARGO_TARGET_TMPDIR"))
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "the engine or a dependency needs std:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
