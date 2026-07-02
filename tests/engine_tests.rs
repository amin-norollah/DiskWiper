//! Integration tests for the sanitization engine using the mock platform.

mod common;

use std::sync::Arc;

use common::{unique_scratch, MockPlatform};
use diskwiper::config::Config;
use diskwiper::engine::{self, EngineParams};
use diskwiper::logging::Logger;
use diskwiper::model::{FsType, MediaType};
use diskwiper::progress::Progress;
use diskwiper::strategy::Strategy;

const MIB: u64 = 1024 * 1024;

fn base_config() -> Config {
    let mut c = Config::default();
    c.threads = 2;
    c.block_size = 4 * MIB as usize;
    c.direct_io = false;
    c.metadata_flood = false; // ExFat has no resident small files anyway
    c.trim_after = false;
    c.verify_sample = false;
    c
}

fn run_with(mock: &MockPlatform, config: Config, tag: &str) -> engine::EngineOutcome {
    let target_dir = unique_scratch(tag);
    let cancel = Arc::clone(&mock.cancel);
    let progress = Progress::new(0);
    let params = EngineParams {
        platform: mock,
        target_dir: target_dir.clone(),
        volume_id: "T:\\".to_string(),
        fs: FsType::ExFat,
        media: MediaType::Unknown,
        sector: 4096,
        config,
        fallback_free: mock.free_report,
        cancel,
        progress,
        logger: Arc::new(Logger::null()),
    };
    let outcome = engine::run(params).expect("engine run");
    // The scratch dir must always be gone after a successful run.
    assert!(!target_dir.exists(), "scratch dir should be cleaned up");
    outcome
}

#[test]
fn fill_stops_at_writable_target() {
    let mock = MockPlatform::new(100 * MIB); // free
    let cfg = base_config(); // headroom 64 MiB -> writable 36 MiB
    let outcome = run_with(&mock, cfg, "target");

    let writable = 36 * MIB;
    let slack = 3 * 4 * MIB; // up to a few extra blocks across threads
    assert!(
        outcome.bytes_written >= writable && outcome.bytes_written <= writable + slack,
        "wrote {} bytes, expected ~{}",
        outcome.bytes_written,
        writable
    );
    assert!(outcome.cleanup_ok);
    assert!(!outcome.cancelled);
    assert_eq!(outcome.passes_completed, 1);
}

#[test]
fn disk_full_is_normal_termination() {
    let mock = MockPlatform::new(1024 * MIB).with_capacity(20 * MIB);
    let mut cfg = base_config();
    cfg.headroom_bytes = 0; // force target far beyond capacity so DiskFull hits first
    let outcome = run_with(&mock, cfg, "diskfull");

    assert!(
        outcome.bytes_written >= 16 * MIB && outcome.bytes_written <= 28 * MIB,
        "wrote {} bytes, expected ~20 MiB",
        outcome.bytes_written
    );
    assert!(outcome.cleanup_ok);
    assert!(!outcome.cancelled);
    assert!(outcome.errors.is_empty(), "disk full must not be an error");
}

#[test]
fn multipass_writes_each_pass() {
    let mock = MockPlatform::new(100 * MIB);
    let mut cfg = base_config();
    cfg.strategy = Strategy::dod_3pass(); // 3 passes
    let outcome = run_with(&mock, cfg, "multipass");

    let per_pass = 36 * MIB;
    let slack = 3 * 3 * 4 * MIB;
    assert_eq!(outcome.passes_completed, 3);
    assert!(
        outcome.bytes_written >= 3 * per_pass && outcome.bytes_written <= 3 * per_pass + slack,
        "wrote {} bytes across 3 passes, expected ~{}",
        outcome.bytes_written,
        3 * per_pass
    );
    assert!(outcome.cleanup_ok);
}

#[test]
fn single_thread_also_works() {
    let mock = MockPlatform::new(100 * MIB);
    let mut cfg = base_config();
    cfg.threads = 1;
    let outcome = run_with(&mock, cfg, "single");
    assert!(outcome.bytes_written >= 36 * MIB);
    assert!(outcome.cleanup_ok);
}

#[test]
fn zero_writable_is_noop_but_clean() {
    // free below headroom => nothing to write, but still must succeed & clean up.
    let mock = MockPlatform::new(10 * MIB);
    let cfg = base_config(); // headroom 64 MiB > free
    let outcome = run_with(&mock, cfg, "noop");
    assert_eq!(outcome.bytes_written, 0);
    assert!(outcome.cleanup_ok);
    assert!(!outcome.cancelled);
}
