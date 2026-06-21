//! Filesystem & medium analysis: turns a raw [`Volume`] into an [`Analysis`]
//! with risk assessment, warnings, work estimates, and recommendations.

use crate::config::Config;
use crate::model::{FsType, MediaType, RiskLevel, Volume};
use crate::util::{human_bytes, human_duration};

/// The result of analyzing a volume prior to sanitization.
#[derive(Debug, Clone)]
pub struct Analysis {
    pub volume: Volume,
    pub risk: RiskLevel,
    pub warnings: Vec<String>,
    /// Free space we intend to actually overwrite (free minus headroom), for a
    /// single pass.
    pub writable_bytes: u64,
    /// Total bytes written across all passes of the chosen strategy.
    pub total_write_bytes: u64,
    /// Estimated seconds to complete, using `assumed_rate` bytes/sec.
    pub estimated_secs: f64,
    /// The rate (bytes/sec) used for the estimate.
    pub assumed_rate: f64,
    /// Recommendations / caveats specific to this volume+medium.
    pub recommendations: Vec<String>,
    /// Whether the metadata-flood phase will run.
    pub will_flood_metadata: bool,
    /// Whether a TRIM will be attempted.
    pub will_trim: bool,
}

/// A conservative default throughput used only for *estimation* before the run
/// (the live run reports actual throughput). Chosen per medium.
fn assumed_rate(media: MediaType) -> f64 {
    match media {
        MediaType::Ssd => 800.0 * 1024.0 * 1024.0,     // ~800 MiB/s (mixed SATA/NVMe)
        MediaType::Hdd => 120.0 * 1024.0 * 1024.0,     // ~120 MiB/s sequential
        MediaType::Unknown => 100.0 * 1024.0 * 1024.0, // conservative
    }
}

/// Analyze a volume for a given engine configuration.
pub fn analyze(volume: &Volume, config: &Config) -> Analysis {
    let risk = volume.risk();
    let mut warnings = volume.warnings();

    let headroom = config.headroom_bytes;
    let writable_bytes = volume.free_bytes.saturating_sub(headroom);
    let passes = config.strategy.pass_count() as u64;
    let total_write_bytes = writable_bytes.saturating_mul(passes);

    let rate = assumed_rate(volume.media);
    let estimated_secs = if rate > 0.0 { total_write_bytes as f64 / rate } else { f64::INFINITY };

    let mut recommendations = Vec::new();

    match volume.media {
        MediaType::Ssd => {
            recommendations.push(
                "For guaranteed sanitization on this SSD, prefer whole-device ATA Secure Erase / \
                 NVMe Format (destroys ALL data). Free-space fill here is best-effort."
                    .into(),
            );
            recommendations.push(
                "A single random pass is recommended; extra passes only add SSD wear with no \
                 forensic benefit."
                    .into(),
            );
        }
        MediaType::Hdd => {
            recommendations.push(
                "A single random pass is sufficient (NIST SP 800-88). DoD/Gutmann add time with \
                 no benefit on modern drives."
                    .into(),
            );
        }
        MediaType::Unknown => {
            recommendations.push(
                "Medium type unknown; treating as best-effort. If this is an SSD, see the SSD \
                 caveat above."
                    .into(),
            );
        }
    }

    if volume.fs == FsType::Ntfs && config.metadata_flood {
        recommendations.push(
            "NTFS: after the free-space fill, small files will be created to overwrite free MFT \
             records (reclaims resident deleted-file remnants)."
                .into(),
        );
    }

    if config.strategy.pass_count() > 1 {
        warnings.push(format!(
            "Selected multi-pass strategy '{}' ({} passes). Modern evidence shows no benefit over \
             a single random pass; this only increases time and wear.",
            config.strategy.name,
            config.strategy.pass_count()
        ));
    }

    let will_flood_metadata = config.metadata_flood && volume.fs.has_resident_small_files();
    let will_trim = config.trim_after && volume.media == MediaType::Ssd;

    Analysis {
        volume: volume.clone(),
        risk,
        warnings,
        writable_bytes,
        total_write_bytes,
        estimated_secs,
        assumed_rate: rate,
        recommendations,
        will_flood_metadata,
        will_trim,
    }
}

impl Analysis {
    /// Render a human-readable analysis summary (used by the confirmation step).
    pub fn to_text(&self) -> String {
        let v = &self.volume;
        let mut s = String::new();
        s.push_str(&format!("Volume        : {}\n", v.id));
        s.push_str(&format!("Filesystem    : {} ({})\n", v.fs, v.fs_name));
        s.push_str(&format!("Medium        : {}\n", v.media));
        s.push_str(&format!("Drive kind    : {}\n", v.kind));
        s.push_str(&format!(
            "Capacity      : {} total, {} free\n",
            human_bytes(v.total_bytes),
            human_bytes(v.free_bytes)
        ));
        s.push_str(&format!(
            "Will overwrite: {} of free space (leaving {} headroom)\n",
            human_bytes(self.writable_bytes),
            human_bytes(v.free_bytes.saturating_sub(self.writable_bytes))
        ));
        s.push_str(&format!(
            "Total to write: {} across all passes\n",
            human_bytes(self.total_write_bytes)
        ));
        s.push_str(&format!(
            "Est. duration : ~{} (assuming {}/s)\n",
            human_duration(self.estimated_secs),
            human_bytes(self.assumed_rate as u64)
        ));
        s.push_str(&format!("Risk level    : {}\n", self.risk));
        s.push_str(&format!("Metadata flood: {}\n", if self.will_flood_metadata { "yes" } else { "no" }));
        s.push_str(&format!("TRIM after    : {}\n", if self.will_trim { "yes" } else { "no" }));

        if !self.warnings.is_empty() {
            s.push_str("\nWARNINGS:\n");
            for w in &self.warnings {
                s.push_str(&format!("  ! {w}\n"));
            }
        }
        if !self.recommendations.is_empty() {
            s.push_str("\nRECOMMENDATIONS:\n");
            for r in &self.recommendations {
                s.push_str(&format!("  * {r}\n"));
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DriveKind, FsType};

    fn sample_volume(media: MediaType, fs: FsType, free: u64) -> Volume {
        Volume {
            id: "T:\\".into(),
            mount_point: "T:\\".into(),
            label: "test".into(),
            fs_name: fs.to_string(),
            fs,
            media,
            kind: DriveKind::Fixed,
            total_bytes: free * 2,
            free_bytes: free,
            bytes_per_sector: 4096,
            is_system: false,
            is_boot: false,
            is_readonly: false,
            encrypted: None,
        }
    }

    #[test]
    fn writable_subtracts_headroom() {
        let v = sample_volume(MediaType::Hdd, FsType::Ntfs, 10 * 1024 * 1024 * 1024);
        let mut cfg = Config::default();
        cfg.headroom_bytes = 64 * 1024 * 1024;
        let a = analyze(&v, &cfg);
        assert_eq!(a.writable_bytes, v.free_bytes - 64 * 1024 * 1024);
    }

    #[test]
    fn ssd_gets_secure_erase_recommendation() {
        let v = sample_volume(MediaType::Ssd, FsType::Ntfs, 1024 * 1024 * 1024);
        let a = analyze(&v, &Config::default());
        assert!(a.recommendations.iter().any(|r| r.contains("Secure Erase")));
    }

    #[test]
    fn ntfs_triggers_metadata_flood() {
        let v = sample_volume(MediaType::Hdd, FsType::Ntfs, 1024 * 1024 * 1024);
        let a = analyze(&v, &Config::default());
        assert!(a.will_flood_metadata);
    }

    #[test]
    fn exfat_no_metadata_flood() {
        let v = sample_volume(MediaType::Hdd, FsType::ExFat, 1024 * 1024 * 1024);
        let a = analyze(&v, &Config::default());
        assert!(!a.will_flood_metadata);
    }

    #[test]
    fn multipass_warns() {
        let v = sample_volume(MediaType::Hdd, FsType::Ntfs, 1024 * 1024 * 1024);
        let mut cfg = Config::default();
        cfg.strategy = crate::strategy::Strategy::gutmann();
        let a = analyze(&v, &cfg);
        assert!(a.warnings.iter().any(|w| w.contains("no benefit")));
    }
}
