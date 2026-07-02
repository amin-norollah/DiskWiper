//! Shared test scaffolding: an in-memory mock [`Platform`] that lets the engine
//! run its real code paths without writing gigabytes to a physical disk.
//!
//! Included via `mod common;` in several integration crates; not every helper is
//! used by every crate, so silence dead-code warnings here.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use diskwiper::error::{Error, Result};
use diskwiper::model::Volume;
use diskwiper::platform::{FillFile, Platform};

/// A mock platform whose fill files are memory sinks. It simulates free space
/// and an optional hard capacity (to exercise the disk-full path), and can flip
/// a cancel flag after a threshold (to exercise cancellation).
pub struct MockPlatform {
    /// Value returned by `free_space` (constant).
    pub free_report: u64,
    /// Total bytes the sink accepts before returning `DiskFull` (None = infinite).
    pub capacity: Option<u64>,
    /// Flip `cancel` to true once this many bytes have been accepted.
    pub cancel_after: Option<u64>,
    pub cancel: Arc<AtomicBool>,
    /// Total bytes accepted across all fill files/passes.
    pub accepted: Arc<AtomicU64>,
    /// Count of fill files created.
    pub files_created: Arc<AtomicU64>,
}

impl MockPlatform {
    pub fn new(free_report: u64) -> Self {
        MockPlatform {
            free_report,
            capacity: None,
            cancel_after: None,
            cancel: Arc::new(AtomicBool::new(false)),
            accepted: Arc::new(AtomicU64::new(0)),
            files_created: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_capacity(mut self, cap: u64) -> Self {
        self.capacity = Some(cap);
        self
    }

    pub fn with_cancel_after(mut self, bytes: u64, cancel: Arc<AtomicBool>) -> Self {
        self.cancel_after = Some(bytes);
        self.cancel = cancel;
        self
    }
}

impl Platform for MockPlatform {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn enumerate_volumes(&self) -> Result<Vec<Volume>> {
        Ok(Vec::new())
    }

    fn free_space(&self, _path: &Path) -> Result<u64> {
        Ok(self.free_report)
    }

    fn create_fill_file(&self, _path: &Path, _sector: u32, _direct: bool) -> Result<Box<dyn FillFile>> {
        self.files_created.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(MockFill {
            capacity: self.capacity,
            cancel_after: self.cancel_after,
            cancel: Arc::clone(&self.cancel),
            accepted: Arc::clone(&self.accepted),
        }))
    }
}

struct MockFill {
    capacity: Option<u64>,
    cancel_after: Option<u64>,
    cancel: Arc<AtomicBool>,
    accepted: Arc<AtomicU64>,
}

impl FillFile for MockFill {
    fn write_block(&mut self, buf: &[u8]) -> Result<()> {
        let before = self.accepted.load(Ordering::Relaxed);
        if let Some(cap) = self.capacity {
            if before >= cap {
                return Err(Error::DiskFull);
            }
        }
        let after = self.accepted.fetch_add(buf.len() as u64, Ordering::Relaxed) + buf.len() as u64;
        if let Some(k) = self.cancel_after {
            if after >= k {
                self.cancel.store(true, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Create a unique temp scratch dir path for a test (not yet created).
pub fn unique_scratch(tag: &str) -> PathBuf {
    let n = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("diskwiper_test_{tag}_{pid}_{n}"))
}

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);
