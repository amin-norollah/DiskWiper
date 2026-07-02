//! Cancellation tests: the engine must stop promptly and leave a clean state.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use common::{unique_scratch, MockPlatform};
use diskwiper::config::Config;
use diskwiper::engine::{self, EngineParams};
use diskwiper::logging::Logger;
use diskwiper::model::{FsType, MediaType};
use diskwiper::progress::Progress;

const MIB: u64 = 1024 * 1024;

#[test]
fn cancel_midway_stops_and_cleans_up() {
    let cancel = Arc::new(AtomicBool::new(false));
    // Effectively unlimited free space; the mock flips `cancel` after ~8 MiB.
    let mock = MockPlatform::new(4096 * MIB).with_cancel_after(8 * MIB, Arc::clone(&cancel));

    let mut cfg = Config::default();
    cfg.threads = 2;
    cfg.block_size = 1 * MIB as usize;
    cfg.direct_io = false;
    cfg.metadata_flood = false;
    cfg.trim_after = false;

    let target_dir = unique_scratch("cancel");
    let progress = Progress::new(0);
    let params = EngineParams {
        platform: &mock,
        target_dir: target_dir.clone(),
        volume_id: "T:\\".to_string(),
        fs: FsType::ExFat,
        media: MediaType::Unknown,
        sector: 4096,
        config: cfg,
        fallback_free: mock.free_report,
        cancel: Arc::clone(&cancel),
        progress,
        logger: Arc::new(Logger::null()),
    };

    let outcome = engine::run(params).expect("engine run");

    assert!(outcome.cancelled, "run should report cancellation");
    assert!(outcome.cleanup_ok, "cleanup must succeed after cancel");
    assert!(!target_dir.exists(), "scratch dir must be removed after cancel");
    // We should have stopped near the cancel threshold, not written everything.
    assert!(
        outcome.bytes_written < 4096 * MIB,
        "should not have written the whole volume"
    );
    assert!(cancel.load(Ordering::SeqCst));
}

#[test]
fn pre_cancelled_run_writes_nothing() {
    let cancel = Arc::new(AtomicBool::new(true)); // already cancelled
    let mock = MockPlatform::new(100 * MIB);

    let mut cfg = Config::default();
    cfg.threads = 2;
    cfg.direct_io = false;
    cfg.metadata_flood = false;
    cfg.trim_after = false;

    let target_dir = unique_scratch("precancel");
    let progress = Progress::new(0);
    let params = EngineParams {
        platform: &mock,
        target_dir: target_dir.clone(),
        volume_id: "T:\\".to_string(),
        fs: FsType::ExFat,
        media: MediaType::Unknown,
        sector: 4096,
        config: cfg,
        fallback_free: mock.free_report,
        cancel: Arc::clone(&cancel),
        progress,
        logger: Arc::new(Logger::null()),
    };

    let outcome = engine::run(params).expect("engine run");
    assert!(outcome.cancelled);
    assert_eq!(outcome.bytes_written, 0);
    assert!(outcome.cleanup_ok);
    assert!(!target_dir.exists());
}
