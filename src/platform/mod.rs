//! Platform abstraction layer.
//!
//! Everything OS-specific lives behind the [`Platform`] trait so the engine,
//! discovery, and analyzer stay portable and unit-testable (see the mock in the
//! engine tests). The Windows back-end is the fully-featured implementation; a
//! portable [`fallback`] back-end (std-only) keeps the crate building and its
//! non-destructive logic testable on any OS.

use std::path::Path;

use crate::error::{Error, Result};
use crate::model::Volume;

#[cfg(windows)]
pub mod windows;

pub mod fallback;

/// A file opened on the target volume that the engine repeatedly writes to in
/// order to consume free space. Implementations may use direct/unbuffered I/O.
///
/// `write_block` must return [`Error::DiskFull`] (not a generic I/O error) when
/// the volume runs out of space, because that is the engine's normal terminal
/// condition rather than a failure.
pub trait FillFile: Send {
    /// Write exactly `buf.len()` bytes (a full block). For direct I/O the caller
    /// guarantees `buf` is sector-aligned and a whole multiple of the sector
    /// size, except possibly the final block.
    fn write_block(&mut self, buf: &[u8]) -> Result<()>;

    /// Flush OS/device buffers so bytes actually reach the medium.
    fn sync(&mut self) -> Result<()>;
}

/// OS-specific operations diskWiper needs.
pub trait Platform: Send + Sync {
    /// Short platform identifier for logs/reports (e.g. "windows").
    fn name(&self) -> &'static str;

    /// Enumerate all mounted volumes with as much metadata as available.
    fn enumerate_volumes(&self) -> Result<Vec<Volume>>;

    /// Bytes of free space currently available to the caller at `path`.
    fn free_space(&self, path: &Path) -> Result<u64>;

    /// Create/overwrite a fill file at `path`. `sector` is the alignment unit;
    /// `direct` requests unbuffered I/O (implementations fall back to buffered
    /// write-through if direct is unavailable).
    fn create_fill_file(&self, path: &Path, sector: u32, direct: bool) -> Result<Box<dyn FillFile>>;

    /// Best-effort TRIM/retrim of free space on the volume identified by
    /// `volume_id` (e.g. "C:\\"). Returns `Unsupported` where not applicable.
    fn trim(&self, volume_id: &str) -> Result<()> {
        let _ = volume_id;
        Err(Error::Unsupported("TRIM not supported on this platform".into()))
    }
}

/// Return the active platform implementation for this build.
pub fn active() -> Box<dyn Platform> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsPlatform::new())
    }
    #[cfg(not(windows))]
    {
        Box::new(fallback::FallbackPlatform::new())
    }
}

/// Fill `buf` with cryptographically-seeded random bytes from the OS CSPRNG.
///
/// Used only to *seed* the fast keystream RNG, so throughput is irrelevant here.
pub fn os_random(buf: &mut [u8]) -> Result<()> {
    #[cfg(windows)]
    {
        windows::bcrypt_gen_random(buf)
    }
    #[cfg(not(windows))]
    {
        fallback::dev_urandom(buf)
    }
}

/// Number of usable logical CPUs (for auto-tuning), never zero.
pub fn cpu_count() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}
