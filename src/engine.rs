//! The sanitization engine: overwrites a volume's free space safely and fast.
//!
//! ## Model
//!
//! The engine NEVER writes to a raw block device in this mode. It creates a
//! scratch directory on the target volume and fills it with data until the
//! volume is (nearly) full, leaving a configurable headroom, then deletes it.
//! Because it only ever writes *new files in free space*, it is structurally
//! incapable of touching existing user files.
//!
//! ## Phases
//!
//! 1. **Fill**; N worker threads each stream data into their own fill file
//!    (direct/unbuffered I/O where available) until the free space minus
//!    headroom is consumed. Repeated once per strategy pass.
//! 2. **Metadata flood** (NTFS only, optional); create many tiny files to
//!    overwrite free MFT records that may hold resident deleted-file remnants.
//! 3. **Sync / TRIM**; flush to media; on SSDs optionally issue a retrim.
//! 4. **Verify** (optional); sample the write/read path for integrity.
//! 5. **Cleanup**; remove all scratch files, always (even on cancel/panic).
//!
//! Cancellation is checked between every block, so it is sub-second responsive,
//! and cleanup runs regardless of how the run ends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::logging::Logger;
use crate::model::{FsType, MediaType};
use crate::platform::Platform;
use crate::progress::Progress;
use crate::rng::ChaCha8Rng;
use crate::strategy::Pattern;

/// Hard cap on metadata-flood file count, so a pathological filesystem cannot
/// make the phase run unbounded.
const METADATA_FLOOD_CAP: u64 = 2_000_000;

/// Inputs to an engine run. Borrows are held only for the duration of `run`.
pub struct EngineParams<'a> {
    pub platform: &'a dyn Platform,
    /// Scratch directory to create on the target volume.
    pub target_dir: PathBuf,
    /// Volume id (e.g. "C:\\") for TRIM and logging.
    pub volume_id: String,
    pub fs: FsType,
    pub media: MediaType,
    pub sector: u32,
    pub config: Config,
    /// Free bytes to use if the platform cannot report free space live.
    pub fallback_free: u64,
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<Progress>,
    pub logger: Arc<Logger>,
}

/// Structured outcome of a run (converted to a report by the caller).
#[derive(Debug, Clone)]
pub struct EngineOutcome {
    pub bytes_written: u64,
    pub passes_completed: usize,
    pub metadata_files: u64,
    pub trim_performed: bool,
    pub verified: bool,
    pub cancelled: bool,
    pub cleanup_ok: bool,
    pub cleanup_detail: String,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

/// RAII guard that removes the scratch directory when dropped, unless disarmed.
/// This is the backstop that guarantees cleanup even on panic or early return.
struct ScratchGuard {
    dir: PathBuf,
    armed: bool,
}

impl ScratchGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if self.armed && self.dir.exists() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Remove any leftover scratch directory from a previous crashed run.
/// Returns `true` if something was removed.
pub fn cleanup_stale(target_dir: &Path) -> Result<bool> {
    if target_dir.exists() {
        std::fs::remove_dir_all(target_dir)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Run the full sanitization workflow. Returns an outcome even when cancelled
/// (with `cancelled = true`); only genuine errors return `Err`.
pub fn run(params: EngineParams<'_>) -> Result<EngineOutcome> {
    let EngineParams {
        platform,
        target_dir,
        volume_id,
        fs,
        media,
        sector,
        config,
        fallback_free,
        cancel,
        progress,
        logger,
    } = params;

    config.validate()?;

    // Create the scratch dir and arm the cleanup backstop.
    std::fs::create_dir_all(&target_dir)?;
    let mut guard = ScratchGuard { dir: target_dir.clone(), armed: true };

    logger.info(
        "run_start",
        &[
            ("volume", volume_id.as_str().into()),
            ("fs", fs.to_string().into()),
            ("media", media.to_string().into()),
            ("strategy", config.strategy.name.into()),
            ("passes", (config.strategy.pass_count() as u64).into()),
            ("threads", (config.threads as u64).into()),
            ("block_size", (config.block_size as u64).into()),
            ("direct_io", config.direct_io.into()),
        ],
    );

    // Determine how much free space to consume per pass.
    let live_free = platform.free_space(&target_dir).unwrap_or(fallback_free);
    let mut writable = live_free.saturating_sub(config.headroom_bytes);
    if config.max_bytes > 0 {
        writable = writable.min(config.max_bytes);
    }
    let passes = config.strategy.pass_count();
    progress.set_target(writable.saturating_mul(passes as u64));

    let mut outcome = EngineOutcome {
        bytes_written: 0,
        passes_completed: 0,
        metadata_files: 0,
        trim_performed: false,
        verified: false,
        cancelled: false,
        cleanup_ok: false,
        cleanup_detail: String::new(),
        errors: Vec::new(),
        notes: Vec::new(),
    };

    if writable == 0 {
        outcome.notes.push("No writable free space after headroom; nothing to do.".into());
    }

    // -- Fill passes --------------------------------------------------------
    'passes: for (idx, pattern) in config.strategy.passes.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            break;
        }
        let phase = format!(
            "pass {}/{} ({})",
            idx + 1,
            passes,
            pattern
        );
        progress.set_phase(phase.clone());
        logger.info("pass_start", &[("pass", (idx as u64 + 1).into()), ("pattern", pattern.to_string().into())]);

        let pass_written = fill_pass(
            platform,
            &target_dir,
            *pattern,
            idx,
            sector,
            &config,
            writable,
            &cancel,
            &progress,
            &logger,
            &mut outcome.errors,
        )?;
        outcome.bytes_written += pass_written;

        // Delete this pass's files so the freed blocks can be reused by the
        // next pass (and to keep the volume usable if we stop here).
        delete_pass_files(&target_dir, idx, &logger);

        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            logger.warn("cancelled", &[("phase", phase.as_str().into())]);
            break 'passes;
        }
        outcome.passes_completed += 1;
        logger.info("pass_done", &[("pass", (idx as u64 + 1).into()), ("bytes", pass_written.into())]);
    }

    // -- Metadata flood (NTFS resident small-file remnants) -----------------
    if !outcome.cancelled
        && config.metadata_flood
        && fs.has_resident_small_files()
        && writable > 0
    {
        progress.set_phase("metadata flood (MFT)".to_string());
        match metadata_flood(&target_dir, &cancel, &logger) {
            Ok(count) => {
                outcome.metadata_files = count;
                logger.info("metadata_flood_done", &[("files", count.into())]);
            }
            Err(e) => {
                outcome.errors.push(format!("metadata flood: {e}"));
                logger.warn("metadata_flood_error", &[("error", e.to_string().into())]);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
        }
    }

    // -- Verify (optional write/read-path integrity sample) -----------------
    if !outcome.cancelled && config.verify_sample {
        progress.set_phase("verify".to_string());
        match verify_sample(platform, &target_dir, sector, &config) {
            Ok(true) => {
                outcome.verified = true;
                logger.info("verify_ok", &[]);
            }
            Ok(false) => {
                outcome.errors.push("verification sample mismatch".into());
                logger.error("verify_mismatch", &[]);
            }
            Err(e) => {
                outcome.errors.push(format!("verify: {e}"));
                logger.warn("verify_error", &[("error", e.to_string().into())]);
            }
        }
    }

    // -- TRIM (SSD best-effort) --------------------------------------------
    if !outcome.cancelled && config.trim_after && media == MediaType::Ssd {
        progress.set_phase("trim".to_string());
        match platform.trim(&volume_id) {
            Ok(()) => {
                outcome.trim_performed = true;
                logger.info("trim_ok", &[("volume", volume_id.as_str().into())]);
            }
            Err(e) => {
                outcome.notes.push(format!(
                    "TRIM was not performed ({e}). This is non-fatal; it usually means the tool \
                     is not running elevated. The overwrite still completed."
                ));
                logger.warn("trim_skipped", &[("error", e.to_string().into())]);
            }
        }
    }

    // -- Cleanup (explicit; guard is the backstop) --------------------------
    progress.set_phase("cleanup".to_string());
    match std::fs::remove_dir_all(&target_dir) {
        Ok(()) => {
            outcome.cleanup_ok = true;
            outcome.cleanup_detail = "scratch directory removed".into();
            guard.disarm();
            logger.info("cleanup_ok", &[]);
        }
        Err(e) => {
            outcome.cleanup_ok = false;
            outcome.cleanup_detail = format!("failed to remove scratch dir: {e}");
            logger.error("cleanup_error", &[("error", e.to_string().into())]);
            // Leave the guard armed so Drop retries removal.
        }
    }

    progress.mark_finished();
    logger.info(
        "run_end",
        &[
            ("bytes_written", outcome.bytes_written.into()),
            ("cancelled", outcome.cancelled.into()),
            ("cleanup_ok", outcome.cleanup_ok.into()),
        ],
    );

    Ok(outcome)
}

/// Fill free space once with `pattern`, using `config.threads` workers.
/// Returns total bytes written this pass.
#[allow(clippy::too_many_arguments)]
fn fill_pass(
    platform: &dyn Platform,
    target_dir: &Path,
    pattern: Pattern,
    pass_idx: usize,
    sector: u32,
    config: &Config,
    writable: u64,
    cancel: &AtomicBool,
    progress: &Progress,
    logger: &Logger,
    errors: &mut Vec<String>,
) -> Result<u64> {
    let block_size = config.aligned_block_size(sector);
    let align = (sector.max(512)).next_power_of_two() as usize;

    let stop = AtomicBool::new(false);
    let written = AtomicU64::new(0);
    let target = writable; // bytes to write this pass
    let poll_interval = config.free_space_poll_interval.max(block_size as u64);

    let error_slot: Mutex<Option<Error>> = Mutex::new(None);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(config.threads);
        for worker in 0..config.threads {
            let stop = &stop;
            let written = &written;
            let error_slot = &error_slot;
            let file_path = target_dir.join(format!("fill_p{pass_idx}_w{worker}.bin"));
            handles.push(scope.spawn(move || {
                worker_fill(
                    platform,
                    target_dir,
                    &file_path,
                    pattern,
                    block_size,
                    align,
                    sector,
                    target,
                    poll_interval,
                    config.direct_io,
                    cancel,
                    stop,
                    written,
                    progress,
                    error_slot,
                );
            }));
        }
        for h in handles {
            let _ = h.join();
        }
    });

    if let Some(e) = error_slot.into_inner().unwrap_or(None) {
        // A hard error (not disk-full) occurred in a worker.
        match e {
            Error::DiskFull => {} // normal terminal condition
            Error::Cancelled => {}
            other => {
                errors.push(other.to_string());
                logger.error("fill_error", &[("error", other.to_string().into())]);
                return Err(other);
            }
        }
    }

    Ok(written.load(Ordering::Relaxed))
}

/// One worker: stream blocks into a single fill file until stop/full/cancel.
#[allow(clippy::too_many_arguments)]
fn worker_fill(
    platform: &dyn Platform,
    target_dir: &Path,
    file_path: &Path,
    pattern: Pattern,
    block_size: usize,
    align: usize,
    sector: u32,
    target: u64,
    poll_interval: u64,
    direct_io: bool,
    cancel: &AtomicBool,
    stop: &AtomicBool,
    written: &AtomicU64,
    progress: &Progress,
    error_slot: &Mutex<Option<Error>>,
) {
    let mut file = match platform.create_fill_file(file_path, sector, direct_io) {
        Ok(f) => f,
        Err(e) => {
            record_error(error_slot, e);
            stop.store(true, Ordering::Relaxed);
            return;
        }
    };

    let mut buf = match AlignedBuf::new(block_size, align) {
        Some(b) => b,
        None => {
            record_error(error_slot, Error::Config("failed to allocate aligned buffer".into()));
            stop.store(true, Ordering::Relaxed);
            return;
        }
    };

    // Non-random patterns are constant, so fill the buffer once.
    let mut rng = ChaCha8Rng::from_os().ok();
    let needs_refill = matches!(pattern, Pattern::Random);
    if !needs_refill {
        fill_buffer(buf.as_mut_slice(), pattern, rng.as_mut());
    }

    let mut since_poll: u64 = 0;

    loop {
        if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
            break;
        }
        // Primary stop: collective byte target reached.
        if written.load(Ordering::Relaxed) >= target {
            stop.store(true, Ordering::Relaxed);
            break;
        }
        if needs_refill {
            fill_buffer(buf.as_mut_slice(), pattern, rng.as_mut());
        }

        match file.write_block(buf.as_slice()) {
            Ok(()) => {
                let n = block_size as u64;
                written.fetch_add(n, Ordering::Relaxed);
                progress.add(n);
                since_poll += n;
            }
            Err(Error::DiskFull) => {
                stop.store(true, Ordering::Relaxed);
                break;
            }
            Err(e) => {
                record_error(error_slot, e);
                stop.store(true, Ordering::Relaxed);
                break;
            }
        }

        // Periodically re-check real free space (other processes may consume it,
        // or our accounting may drift on shared volumes).
        if since_poll >= poll_interval {
            since_poll = 0;
            if let Ok(free) = platform.free_space(target_dir) {
                if free <= POLL_STOP_FLOOR {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    }

    if let Err(e) = file.sync() {
        record_error(error_slot, e);
    }
}

/// Absolute free-space floor for the periodic poll check. The primary stop is
/// the byte target (which already accounts for the configured headroom); this is
/// a secondary safety guard that prevents pathological over-fill on shared
/// volumes where another process is also consuming space.
const POLL_STOP_FLOOR: u64 = 32 * 1024 * 1024;

fn record_error(slot: &Mutex<Option<Error>>, e: Error) {
    if let Ok(mut g) = slot.lock() {
        // Prefer to report the first *hard* error; don't overwrite it with a
        // later disk-full.
        let keep_existing = matches!(g.as_ref(), Some(existing) if !matches!(existing, Error::DiskFull));
        if !keep_existing {
            *g = Some(e);
        }
    }
}

fn fill_buffer(buf: &mut [u8], pattern: Pattern, rng: Option<&mut ChaCha8Rng>) {
    match pattern {
        Pattern::Random => {
            if let Some(r) = rng {
                r.fill(buf);
            } else {
                // Extremely unlikely fallback: still avoid all-zeros.
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = (i as u8).wrapping_mul(31).wrapping_add(7);
                }
            }
        }
        Pattern::Zero => buf.fill(0),
        Pattern::Fixed(v) => buf.fill(v),
    }
}

/// Delete all fill files for a given pass index.
fn delete_pass_files(target_dir: &Path, pass_idx: usize, logger: &Logger) {
    let prefix = format!("fill_p{pass_idx}_w");
    if let Ok(rd) = std::fs::read_dir(target_dir) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with(&prefix) {
                    if let Err(e) = std::fs::remove_file(entry.path()) {
                        logger.warn("delete_fill_error", &[("error", e.to_string().into())]);
                    }
                }
            }
        }
    }
}

/// Create many tiny files to overwrite free filesystem metadata records (NTFS
/// MFT). Returns the number of files created. Files are removed before return.
fn metadata_flood(target_dir: &Path, cancel: &AtomicBool, logger: &Logger) -> Result<u64> {
    let dir = target_dir.join("mft");
    std::fs::create_dir_all(&dir)?;
    let mut count: u64 = 0;
    let mut result = Ok(());

    while count < METADATA_FLOOD_CAP {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let p = dir.join(format!("m{count}"));
        match std::fs::File::create(&p) {
            Ok(_) => {
                count += 1;
            }
            Err(e) => {
                // Disk/MFT full is the normal terminal condition.
                let mapped = Error::from_io_write(e);
                if !matches!(mapped, Error::DiskFull) {
                    result = Err(mapped);
                }
                break;
            }
        }
    }

    // Clean up the flood directory.
    if let Err(e) = std::fs::remove_dir_all(&dir) {
        logger.warn("metadata_cleanup_error", &[("error", e.to_string().into())]);
    }
    result.map(|_| count)
}

/// Write a small known block, flush, reopen and read it back to confirm the
/// write/read path reaches media. Returns whether the readback matched.
fn verify_sample(
    platform: &dyn Platform,
    target_dir: &Path,
    sector: u32,
    config: &Config,
) -> Result<bool> {
    use std::io::Read;
    let block = config.aligned_block_size(sector).min(1024 * 1024);
    let align = (sector.max(512)).next_power_of_two() as usize;
    let mut buf = AlignedBuf::new(block, align)
        .ok_or_else(|| Error::Config("verify buffer alloc failed".into()))?;
    let mut rng = ChaCha8Rng::from_os()?;
    rng.fill(buf.as_mut_slice());
    let expected: Vec<u8> = buf.as_slice().to_vec();

    let path = target_dir.join("verify.bin");
    {
        let mut f = platform.create_fill_file(&path, sector, false)?;
        f.write_block(buf.as_slice())?;
        f.sync()?;
    }

    // Read back with a normal buffered handle.
    let mut readback = vec![0u8; block];
    {
        let mut f = std::fs::File::open(&path)?;
        f.read_exact(&mut readback)?;
    }
    let _ = std::fs::remove_file(&path);
    Ok(readback == expected)
}

// ---------------------------------------------------------------------------
// Aligned buffer (required for direct/unbuffered I/O)
// ---------------------------------------------------------------------------

/// A heap buffer with a specified power-of-two alignment, for direct I/O.
struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
    layout: std::alloc::Layout,
}

impl AlignedBuf {
    fn new(len: usize, align: usize) -> Option<AlignedBuf> {
        if len == 0 {
            return None;
        }
        let align = align.max(1).next_power_of_two();
        let layout = std::alloc::Layout::from_size_align(len, align).ok()?;
        // SAFETY: layout has non-zero size (len != 0).
        let ptr = unsafe { std::alloc::alloc(layout) };
        if ptr.is_null() {
            return None;
        }
        Some(AlignedBuf { ptr, len, layout })
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr is valid for len bytes for the lifetime of self.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: exclusive borrow; ptr valid for len bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: ptr came from alloc with this exact layout.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) }
    }
}

// The buffer is created and used within a single worker thread. We do not share
// it across threads, so it does not need to be Send/Sync; the raw pointer keeps
// it !Send by default, which is fine.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_buffer_alignment() {
        let b = AlignedBuf::new(4096, 4096).unwrap();
        assert_eq!(b.as_slice().len(), 4096);
        assert_eq!(b.ptr as usize % 4096, 0);
    }

    #[test]
    fn fill_buffer_patterns() {
        let mut buf = [1u8; 16];
        fill_buffer(&mut buf, Pattern::Zero, None);
        assert!(buf.iter().all(|&b| b == 0));
        fill_buffer(&mut buf, Pattern::Fixed(0xAB), None);
        assert!(buf.iter().all(|&b| b == 0xAB));
    }
}
