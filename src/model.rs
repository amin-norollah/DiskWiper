//! Core domain types shared across all modules.
//!
//! These types are platform-independent. Platform back-ends populate them; the
//! engine, analyzer, confirmation workflow, and UI consume them.

use std::fmt;

/// Physical storage medium behind a volume.
///
/// The distinction matters enormously: free-space overwriting is effective on
/// magnetic media (HDD) but only *best-effort* on flash (SSD) because the FTL's
/// wear-leveling and over-provisioning can retain old data in physical cells
/// that are not addressable via logical block addresses. See `docs/DESIGN.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    /// Rotational magnetic disk (incurs seek penalty).
    Hdd,
    /// Solid-state / flash (no seek penalty). Includes NVMe and SATA SSDs.
    Ssd,
    /// Could not be determined.
    Unknown,
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            MediaType::Hdd => "HDD (magnetic)",
            MediaType::Ssd => "SSD (flash)",
            MediaType::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

/// How the OS classifies the drive bus/removability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    CdRom,
    RamDisk,
    Unknown,
}

impl fmt::Display for DriveKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            DriveKind::Fixed => "fixed",
            DriveKind::Removable => "removable",
            DriveKind::Network => "network",
            DriveKind::CdRom => "cd-rom",
            DriveKind::RamDisk => "ram-disk",
            DriveKind::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

/// Filesystem family. `raw` preserves the OS-reported name for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsType {
    Ntfs,
    ExFat,
    Fat32,
    Fat,
    ReFS,
    Ext4,
    Apfs,
    /// Recognized name that we do not special-case.
    Other(String),
    Unknown,
}

impl FsType {
    /// Parse an OS-reported filesystem name (case-insensitive).
    pub fn parse(name: &str) -> FsType {
        match name.trim().to_ascii_uppercase().as_str() {
            "NTFS" => FsType::Ntfs,
            "EXFAT" => FsType::ExFat,
            "FAT32" => FsType::Fat32,
            "FAT" | "FAT16" | "FAT12" => FsType::Fat,
            "REFS" => FsType::ReFS,
            "EXT4" => FsType::Ext4,
            "APFS" => FsType::Apfs,
            "" => FsType::Unknown,
            other => FsType::Other(other.to_string()),
        }
    }

    /// Whether this filesystem stores small files "resident" in metadata records
    /// (the MFT on NTFS). Such deleted files are not reachable by overwriting
    /// free *data* clusters and require the metadata-flood phase.
    pub fn has_resident_small_files(&self) -> bool {
        matches!(self, FsType::Ntfs)
    }

    /// Maximum size of a single file, if the filesystem imposes a small cap that
    /// forces the engine to split fill files.
    pub fn max_file_size(&self) -> Option<u64> {
        match self {
            // FAT32 caps files at 4 GiB - 1 byte.
            FsType::Fat32 | FsType::Fat => Some(4 * 1024 * 1024 * 1024 - 1),
            _ => None,
        }
    }

    /// Copy-on-write filesystems where snapshots can pin old data blocks so they
    /// never become "free" and thus can never be overwritten in place.
    pub fn is_copy_on_write(&self) -> bool {
        matches!(self, FsType::ReFS | FsType::Apfs)
    }
}

impl fmt::Display for FsType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            FsType::Ntfs => "NTFS",
            FsType::ExFat => "exFAT",
            FsType::Fat32 => "FAT32",
            FsType::Fat => "FAT",
            FsType::ReFS => "ReFS",
            FsType::Ext4 => "ext4",
            FsType::Apfs => "APFS",
            FsType::Other(s) => s.as_str(),
            FsType::Unknown => "unknown",
        };
        f.write_str(s)
    }
}

/// How dangerous it is to operate on a volume. Higher levels demand stronger
/// confirmation and may be blocked entirely without explicit opt-in flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskLevel {
    /// Ordinary data volume.
    Normal,
    /// Removable/network/encrypted or CoW; proceed with caution.
    Elevated,
    /// System/boot volume; blocked unless explicitly allowed.
    Critical,
}

impl fmt::Display for RiskLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            RiskLevel::Normal => "normal",
            RiskLevel::Elevated => "elevated",
            RiskLevel::Critical => "critical",
        };
        f.write_str(s)
    }
}

/// A mounted volume that diskWiper can analyze and (optionally) sanitize.
#[derive(Debug, Clone)]
pub struct Volume {
    /// Stable identifier, e.g. `"C:\\"` on Windows or a mount path elsewhere.
    pub id: String,
    /// Filesystem root path where temporary fill files are created.
    pub mount_point: String,
    /// User-assigned label. NOTE: treated as potentially sensitive; never logged.
    pub label: String,
    /// OS-reported filesystem name (e.g. "NTFS").
    pub fs_name: String,
    /// Parsed filesystem family.
    pub fs: FsType,
    /// Detected medium (HDD/SSD/unknown).
    pub media: MediaType,
    /// Drive kind (fixed/removable/…).
    pub kind: DriveKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// Logical sector size in bytes (alignment unit for direct I/O).
    pub bytes_per_sector: u32,
    pub is_system: bool,
    pub is_boot: bool,
    pub is_readonly: bool,
    /// `Some(true/false)` if encryption status is known, else `None`.
    pub encrypted: Option<bool>,
}

impl Volume {
    /// Compute the risk level and human-readable warnings for this volume.
    pub fn risk(&self) -> RiskLevel {
        if self.is_system || self.is_boot {
            RiskLevel::Critical
        } else if self.kind == DriveKind::Network
            || self.kind == DriveKind::Removable
            || self.fs.is_copy_on_write()
            || self.encrypted == Some(true)
        {
            RiskLevel::Elevated
        } else {
            RiskLevel::Normal
        }
    }

    /// Advisory warnings the confirmation workflow must surface to the user.
    pub fn warnings(&self) -> Vec<String> {
        let mut w = Vec::new();
        if self.is_system || self.is_boot {
            w.push(
                "This is a SYSTEM/BOOT volume. Sanitizing free space here is high-risk \
                 and requires --allow-system."
                    .into(),
            );
        }
        match self.media {
            MediaType::Ssd => w.push(
                "SSD detected: free-space overwrite is BEST-EFFORT only. Wear-leveling and \
                 over-provisioning may retain old data in cells not reachable by file writes. \
                 For guaranteed sanitization use hardware Secure Erase (whole device)."
                    .into(),
            ),
            MediaType::Unknown => w.push(
                "Could not determine HDD vs SSD; assuming worst case. If this is an SSD, see the \
                 SSD caveat in the documentation."
                    .into(),
            ),
            MediaType::Hdd => {}
        }
        if self.fs.is_copy_on_write() {
            w.push(format!(
                "{} is copy-on-write: data pinned by snapshots is not 'free' and cannot be \
                 overwritten while those snapshots exist.",
                self.fs
            ));
        }
        if self.encrypted == Some(true) {
            w.push(
                "Volume appears encrypted. Overwriting works at the plaintext layer; if you want \
                 to sanitize the whole volume, destroying the encryption key (crypto-erase) is \
                 faster and more complete."
                    .into(),
            );
        }
        if self.kind == DriveKind::Network {
            w.push(
                "Network volume: free-space semantics are controlled by the remote server; \
                 sanitization guarantees do NOT apply."
                    .into(),
            );
        }
        if self.kind == DriveKind::Removable {
            w.push("Removable volume: do not disconnect during the operation.".into());
        }
        if self.is_readonly {
            w.push("Volume is read-only; sanitization is not possible.".into());
        }
        if let Some(cap) = self.fs.max_file_size() {
            w.push(format!(
                "{} caps single files at {}; fill files will be split accordingly.",
                self.fs,
                crate::util::human_bytes(cap)
            ));
        }
        w
    }

    /// Whether this volume is a plausible sanitization target at all.
    pub fn is_wipeable(&self) -> bool {
        !self.is_readonly
            && self.kind != DriveKind::CdRom
            && self.kind != DriveKind::RamDisk
            && self.free_bytes > 0
    }
}
