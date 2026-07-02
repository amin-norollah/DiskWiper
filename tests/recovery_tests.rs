//! Recovery/cleanup tests: leftover scratch directories from a crashed run must
//! be detectable and removable on the next start.

mod common;

use common::unique_scratch;
use diskwiper::engine;

#[test]
fn cleanup_stale_removes_leftovers() {
    let dir = unique_scratch("stale");
    std::fs::create_dir_all(&dir).unwrap();
    // Simulate leftover fill files from a crashed run.
    std::fs::write(dir.join("fill_p0_w0.bin"), b"leftover").unwrap();
    std::fs::write(dir.join("fill_p0_w1.bin"), b"leftover").unwrap();
    assert!(dir.exists());

    let removed = engine::cleanup_stale(&dir).unwrap();
    assert!(removed, "should report that it removed something");
    assert!(!dir.exists(), "stale scratch dir must be gone");
}

#[test]
fn cleanup_stale_noop_when_absent() {
    let dir = unique_scratch("absent");
    assert!(!dir.exists());
    let removed = engine::cleanup_stale(&dir).unwrap();
    assert!(!removed);
}
