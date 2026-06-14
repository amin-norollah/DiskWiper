//! Engine configuration and automatic performance tuning.

use crate::model::MediaType;
use crate::strategy::Strategy;

/// Buffer/concurrency/behavior settings for the sanitization engine.
#[derive(Debug, Clone)]
pub struct Config {
    /// Overwrite strategy (default: single random pass).
    pub strategy: Strategy,

    /// Size of each I/O buffer / write chunk, in bytes. Auto-tuned by medium.
    pub block_size: usize,

    /// Number of concurrent writer threads. Auto-tuned by medium.
    pub threads: usize,

    /// Bytes of free space to intentionally leave un-filled, so the filesystem
    /// and OS stay consistent and responsive. Never fill to absolute zero.
    pub headroom_bytes: u64,

    /// Use unbuffered/direct I/O (bypasses the OS page cache) when the platform
    /// supports it. Falls back to buffered write-through automatically.
    pub direct_io: bool,

    /// After the main free-space fill, flood filesystem metadata with tiny files
    /// to overwrite resident small-file remnants (NTFS MFT). No effect on
    /// filesystems without resident small files.
    pub metadata_flood: bool,

    /// On SSDs, issue a TRIM/retrim after filling so the device can reclaim and
    /// physically erase the blocks (best-effort, platform-dependent).
    pub trim_after: bool,

    /// Read back a sample of written data to verify the overwrite actually hit
    /// media (defeats silent write failures). Adds time.
    pub verify_sample: bool,

    /// Maximum bytes to write across the whole run (0 = unlimited / until full).
    /// Primarily used by tests and by `--max-bytes` for partial runs.
    pub max_bytes: u64,

    /// How often (in bytes written per worker) to re-query real free space.
    pub free_space_poll_interval: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            strategy: Strategy::single_random(),
            block_size: 4 * 1024 * 1024, // 4 MiB
            threads: 1,
            headroom_bytes: 64 * 1024 * 1024, // 64 MiB
            direct_io: true,
            metadata_flood: true,
            trim_after: true,
            verify_sample: false,
            max_bytes: 0,
            free_space_poll_interval: 256 * 1024 * 1024, // re-check every 256 MiB
        }
    }
}

impl Config {
    /// Produce a config auto-tuned for a given medium and core count.
    ///
    /// Tuning rationale:
    /// - **HDD**: sequential is king; concurrency causes seek thrash. Use 1
    ///   writer and a large block (8 MiB) to amortize rotational latency.
    /// - **SSD**: benefits from parallelism to keep multiple flash channels /
    ///   NVMe queues busy. Use several writers with a moderate block (1–4 MiB).
    /// - **Unknown**: assume SSD-like parallelism is unsafe for an HDD, so stay
    ///   conservative (2 writers, 4 MiB).
    pub fn auto_tuned(media: MediaType, cores: usize) -> Config {
        let cores = cores.max(1);
        let mut c = Config::default();
        match media {
            MediaType::Hdd => {
                c.threads = 1;
                c.block_size = 8 * 1024 * 1024;
                c.trim_after = false; // TRIM is meaningless on magnetic media
            }
            MediaType::Ssd => {
                c.threads = cores.clamp(2, 8);
                c.block_size = 2 * 1024 * 1024;
                c.trim_after = true;
            }
            MediaType::Unknown => {
                c.threads = cores.clamp(1, 2);
                c.block_size = 4 * 1024 * 1024;
                c.trim_after = false;
            }
        }
        c
    }

    /// Validate and normalize the config, returning an error on nonsense values.
    pub fn validate(&self) -> crate::Result<()> {
        if self.block_size == 0 {
            return Err(crate::Error::Config("block_size must be > 0".into()));
        }
        if self.threads == 0 {
            return Err(crate::Error::Config("threads must be > 0".into()));
        }
        if self.strategy.passes.is_empty() {
            return Err(crate::Error::Config("strategy has no passes".into()));
        }
        Ok(())
    }

    /// The block size aligned up to the given sector size (required for direct
    /// I/O, which demands sector-aligned lengths and buffers).
    pub fn aligned_block_size(&self, sector: u32) -> usize {
        let sector = sector.max(1) as usize;
        let rem = self.block_size % sector;
        if rem == 0 {
            self.block_size
        } else {
            self.block_size + (sector - rem)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdd_is_single_threaded() {
        let c = Config::auto_tuned(MediaType::Hdd, 16);
        assert_eq!(c.threads, 1);
        assert!(!c.trim_after);
    }

    #[test]
    fn ssd_is_parallel() {
        let c = Config::auto_tuned(MediaType::Ssd, 16);
        assert!(c.threads >= 2 && c.threads <= 8);
        assert!(c.trim_after);
    }

    #[test]
    fn unknown_is_conservative() {
        let c = Config::auto_tuned(MediaType::Unknown, 16);
        assert!(c.threads <= 2);
    }

    #[test]
    fn validate_rejects_zeros() {
        let mut c = Config::default();
        c.block_size = 0;
        assert!(c.validate().is_err());
    }

    #[test]
    fn aligned_block_rounds_up() {
        let c = Config::default();
        assert_eq!(c.aligned_block_size(4096) % 4096, 0);
        let mut c2 = Config::default();
        c2.block_size = 4097;
        assert_eq!(c2.aligned_block_size(4096), 8192);
    }
}
