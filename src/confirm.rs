//! Multi-step confirmation workflow.
//!
//! Safety is layered:
//!
//! 1. **Prechecks** are hard gates that no confirmation can override (read-only
//!    volume, system/boot volume without `--allow-system`, nothing to wipe).
//! 2. **Confirmations** are prompts the user must satisfy. Their strength scales
//!    with the volume's [`RiskLevel`]: a normal volume needs a yes/no; an
//!    elevated or critical volume additionally requires the user to *type an
//!    exact token*, which cannot be answered by reflex.
//!
//! This module is pure logic (no I/O) so it is fully unit-testable. The CLI
//! supplies the actual prompt/answer plumbing.

use crate::error::{Error, Result};
use crate::fsanalyzer::Analysis;
use crate::model::RiskLevel;

/// What a confirmation expects as a valid answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    /// A yes/no acknowledgement (accepts "y"/"yes", case-insensitive).
    YesNo,
    /// The user must type this exact string (case-sensitive, trimmed).
    Token(String),
}

/// A single confirmation prompt.
#[derive(Debug, Clone)]
pub struct Confirmation {
    pub prompt: String,
    pub expected: Expected,
    /// If true, `--yes` may satisfy this automatically. Token prompts on risky
    /// targets set this to false so automation cannot silently blow away a
    /// system volume without `--force`.
    pub bypassable_by_yes: bool,
}

impl Confirmation {
    /// Whether `answer` satisfies this confirmation.
    pub fn is_satisfied(&self, answer: &str) -> bool {
        match &self.expected {
            Expected::YesNo => {
                let a = answer.trim().to_ascii_lowercase();
                a == "y" || a == "yes"
            }
            Expected::Token(tok) => answer.trim() == tok,
        }
    }
}

/// Hard safety gate. Returns `Err` if the target must not be wiped regardless of
/// any confirmation.
pub fn precheck(analysis: &Analysis, allow_system: bool) -> Result<()> {
    let v = &analysis.volume;

    if v.is_readonly {
        return Err(Error::UnsafeTarget(format!(
            "{} is read-only and cannot be sanitized",
            v.id
        )));
    }
    if !v.is_wipeable() {
        return Err(Error::UnsafeTarget(format!(
            "{} is not a wipeable target (removable media not ready, CD-ROM, RAM disk, or no free \
             space)",
            v.id
        )));
    }
    if analysis.risk == RiskLevel::Critical && !allow_system {
        return Err(Error::UnsafeTarget(format!(
            "{} is a SYSTEM/BOOT volume. Refusing by default. Re-run with --allow-system if you \
             are absolutely certain.",
            v.id
        )));
    }
    Ok(())
}

/// Build the ordered list of confirmations required for this target.
pub fn build_confirmations(analysis: &Analysis) -> Vec<Confirmation> {
    let v = &analysis.volume;
    let mut list = Vec::new();

    // Every run requires a basic acknowledgement.
    list.push(Confirmation {
        prompt: format!(
            "Overwrite ~{} of FREE SPACE on {} ({} / {})? Existing files are NOT touched. [y/N]",
            crate::util::human_bytes(analysis.writable_bytes),
            v.id,
            v.fs,
            v.media
        ),
        expected: Expected::YesNo,
        bypassable_by_yes: true,
    });

    match analysis.risk {
        RiskLevel::Normal => {}
        RiskLevel::Elevated => {
            list.push(Confirmation {
                prompt: format!(
                    "This target is ELEVATED risk. Type the volume id exactly to proceed: {}",
                    v.id
                ),
                expected: Expected::Token(v.id.clone()),
                bypassable_by_yes: false,
            });
        }
        RiskLevel::Critical => {
            // Only reachable when --allow-system was passed (precheck enforces).
            let token = format!("ERASE FREE SPACE ON {}", v.id);
            list.push(Confirmation {
                prompt: format!(
                    "This is a SYSTEM/BOOT volume (CRITICAL). Type EXACTLY: {token}"
                ),
                expected: Expected::Token(token),
                bypassable_by_yes: false,
            });
        }
    }

    list
}

/// Confirmations for `shred`. Unlike a free-space wipe this destroys files the
/// user can still see, so shredding whole folders also asks for a typed token
/// that `--yes` alone cannot answer.
pub fn build_shred_confirmations(files: usize, bytes: u64, dirs: usize) -> Vec<Confirmation> {
    let mut list = vec![Confirmation {
        prompt: format!(
            "Permanently destroy {files} file(s) ({})? This cannot be undone. [y/N]",
            crate::util::human_bytes(bytes)
        ),
        expected: Expected::YesNo,
        bypassable_by_yes: true,
    }];

    if dirs > 0 {
        list.push(Confirmation {
            prompt: format!(
                "This includes {dirs} folder(s) and everything in them. Type SHRED to proceed:"
            ),
            expected: Expected::Token("SHRED".into()),
            bypassable_by_yes: false,
        });
    }
    list
}

/// Resolve a set of confirmations against automation flags. Returns the subset
/// that still requires interactive input. If `force` is set, token prompts are
/// also auto-satisfied (for scripted use on known-risky targets).
pub fn pending_after_flags(
    confirmations: &[Confirmation],
    assume_yes: bool,
    force: bool,
) -> Vec<Confirmation> {
    confirmations
        .iter()
        .filter(|c| {
            let auto = match c.expected {
                Expected::YesNo => assume_yes || force,
                Expected::Token(_) => force || (assume_yes && c.bypassable_by_yes),
            };
            !auto
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::{DriveKind, FsType, MediaType, Volume};

    fn vol(system: bool, readonly: bool, media: MediaType, kind: DriveKind) -> Volume {
        Volume {
            id: "T:\\".into(),
            mount_point: "T:\\".into(),
            label: "l".into(),
            fs_name: "NTFS".into(),
            fs: FsType::Ntfs,
            media,
            kind,
            total_bytes: 1000,
            free_bytes: 800,
            bytes_per_sector: 4096,
            is_system: system,
            is_boot: system,
            is_readonly: readonly,
            encrypted: None,
        }
    }

    fn analysis_for(v: Volume) -> Analysis {
        crate::fsanalyzer::analyze(&v, &Config::default())
    }

    #[test]
    fn yesno_matching() {
        let c = Confirmation {
            prompt: "".into(),
            expected: Expected::YesNo,
            bypassable_by_yes: true,
        };
        assert!(c.is_satisfied("y"));
        assert!(c.is_satisfied("YES"));
        assert!(!c.is_satisfied("n"));
        assert!(!c.is_satisfied(""));
    }

    #[test]
    fn token_is_exact() {
        let c = Confirmation {
            prompt: "".into(),
            expected: Expected::Token("ERASE X".into()),
            bypassable_by_yes: false,
        };
        assert!(c.is_satisfied("ERASE X"));
        assert!(c.is_satisfied("  ERASE X  "));
        assert!(!c.is_satisfied("erase x"));
        assert!(!c.is_satisfied("ERASE"));
    }

    #[test]
    fn readonly_blocked() {
        let a = analysis_for(vol(false, true, MediaType::Hdd, DriveKind::Fixed));
        assert!(precheck(&a, true).is_err());
    }

    #[test]
    fn system_blocked_without_flag() {
        let a = analysis_for(vol(true, false, MediaType::Ssd, DriveKind::Fixed));
        assert!(precheck(&a, false).is_err());
        assert!(precheck(&a, true).is_ok());
    }

    #[test]
    fn elevated_requires_token() {
        let a = analysis_for(vol(false, false, MediaType::Ssd, DriveKind::Removable));
        let cs = build_confirmations(&a);
        assert!(cs.iter().any(|c| matches!(c.expected, Expected::Token(_))));
    }

    #[test]
    fn normal_bypassable_by_yes() {
        let a = analysis_for(vol(false, false, MediaType::Hdd, DriveKind::Fixed));
        let cs = build_confirmations(&a);
        let pending = pending_after_flags(&cs, true, false);
        assert!(pending.is_empty(), "yes should satisfy a normal-risk volume");
    }

    #[test]
    fn elevated_token_not_bypassed_by_yes_alone() {
        let a = analysis_for(vol(false, false, MediaType::Ssd, DriveKind::Removable));
        let cs = build_confirmations(&a);
        let pending = pending_after_flags(&cs, true, false);
        assert!(pending.iter().any(|c| matches!(c.expected, Expected::Token(_))));
        // But --force clears everything.
        assert!(pending_after_flags(&cs, true, true).is_empty());
    }

    #[test]
    fn shred_folders_need_token_even_with_yes() {
        let files_only = build_shred_confirmations(3, 1024, 0);
        assert!(pending_after_flags(&files_only, true, false).is_empty());

        let with_dirs = build_shred_confirmations(3, 1024, 1);
        let pending = pending_after_flags(&with_dirs, true, false);
        assert_eq!(pending.len(), 1);
        assert!(pending[0].is_satisfied("SHRED"));
        assert!(!pending[0].is_satisfied("shred"));
    }
}
