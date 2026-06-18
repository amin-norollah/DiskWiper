//! Portable, std-only platform back-end.
//!
//! This keeps the crate compiling and its non-destructive logic testable on any
//! OS (e.g. Linux CI). It uses buffered `std::fs` I/O and does not attempt the
//! platform-specific optimizations (direct I/O, SSD detection, TRIM) that the
//! Windows back-end provides.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use crate::error::{Error, Result};
use crate::model::Volume;
use crate::platform::{FillFile, Platform};

pub struct FallbackPlatform;

impl FallbackPlatform {
    pub fn new() -> Self {
        FallbackPlatform
    }
}

impl Default for FallbackPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl Platform for FallbackPlatform {
    fn name(&self) -> &'static str {
        "portable-fallback"
    }

    fn enumerate_volumes(&self) -> Result<Vec<Volume>> {
        // Enumeration on non-Windows is out of scope for this first release; the
        // engine and analyzer are exercised via the mock platform in tests.
        Ok(Vec::new())
    }

    fn free_space(&self, _path: &Path) -> Result<u64> {
        Err(Error::Unsupported(
            "free-space query not implemented in the portable fallback".into(),
        ))
    }

    fn create_fill_file(&self, path: &Path, _sector: u32, _direct: bool) -> Result<Box<dyn FillFile>> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        Ok(Box::new(FallbackFillFile { file }))
    }
}

struct FallbackFillFile {
    file: std::fs::File,
}

impl FillFile for FallbackFillFile {
    fn write_block(&mut self, buf: &[u8]) -> Result<()> {
        match self.file.write_all(buf) {
            Ok(()) => Ok(()),
            Err(e) => Err(Error::from_io_write(e)),
        }
    }

    fn sync(&mut self) -> Result<()> {
        self.file.sync_data().map_err(Error::from)
    }
}

/// Read cryptographic randomness from `/dev/urandom` (used only for seeding).
pub fn dev_urandom(buf: &mut [u8]) -> Result<()> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(buf)?;
    Ok(())
}
