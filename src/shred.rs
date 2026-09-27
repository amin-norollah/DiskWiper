//! Secure deletion of specific files and folders (`diskwiper shred`).
//!
//! This is the one place where diskWiper deliberately destroys *existing*
//! data, so it is kept separate from the free-space engine and only runs on
//! paths the user names explicitly.
//!
//! For every file we:
//!
//! 1. overwrite its contents in place, once per strategy pass, flushing to
//!    disk after each pass;
//! 2. truncate it to zero length;
//! 3. rename it to a random name, so the original file name does not linger
//!    in the directory index;
//! 4. delete it.
//!
//! Directories (with `--recursive`) are emptied this way and then removed,
//! deepest first. Symlinks and junctions are never followed; only the link
//! itself would be removed, and we skip those too, to keep things predictable.
//!
//! The same honest limits as the free-space wipe apply: on SSDs and on
//! copy-on-write filesystems an in-place overwrite may land on different
//! physical blocks. Running `wipe` on the volume afterwards covers that.

use std::cmp::Reverse;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};
use crate::logging::Logger;
use crate::progress::Progress;
use crate::rng::ChaCha8Rng;
use crate::strategy::{Pattern, Strategy};

/// Chunk size for overwrite writes. Big enough to be fast, small enough that
/// Ctrl+C is noticed quickly.
const CHUNK: usize = 1024 * 1024;

/// Files at least this big get their overwrite rounded up to this boundary,
/// which also covers the slack at the end of the last cluster on typical
/// 4 KiB-cluster volumes. Smaller files are left at their exact size so NTFS
/// does not move them out of the MFT record while we are overwriting it.
const SLACK_ALIGN: u64 = 4096;

/// What `plan` found and what `run` will destroy.
#[derive(Debug, Default)]
pub struct Plan {
    pub files: Vec<(PathBuf, u64)>,
    /// Directories to remove once empty, deepest first.
    pub dirs: Vec<PathBuf>,
    /// Things we looked at and decided not to touch (links, etc.).
    pub skipped: Vec<String>,
}

impl Plan {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|(_, len)| *len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub files_removed: usize,
    pub dirs_removed: usize,
    pub bytes_written: u64,
    pub cancelled: bool,
    pub failures: Vec<String>,
}

/// Walk the given paths and build a plan. Nothing is modified here.
///
/// Refuses outright (with an error) for missing paths, directories without
/// `recursive`, volume roots, and anything inside the Windows directory.
pub fn plan(paths: &[PathBuf], recursive: bool) -> Result<Plan> {
    let protected = protected_dirs();
    let mut plan = Plan::default();

    for p in paths {
        let meta = fs::symlink_metadata(p)
            .map_err(|e| Error::Config(format!("{}: {e}", p.display())))?;

        if meta.file_type().is_symlink() {
            plan.skipped.push(format!("{} (symlink/junction, not followed)", p.display()));
            continue;
        }

        let canon = fs::canonicalize(p)?;
        if canon.parent().is_none() {
            return Err(Error::UnsafeTarget(format!(
                "{} is a volume root. Use `diskwiper wipe` for free space instead.",
                p.display()
            )));
        }
        if let Some(dir) = protected.iter().find(|d| canon.starts_with(d)) {
            return Err(Error::UnsafeTarget(format!(
                "{} is inside {}; refusing to shred system files.",
                p.display(),
                dir.display()
            )));
        }

        if meta.is_dir() {
            if !recursive {
                return Err(Error::Config(format!(
                    "{} is a directory. Pass --recursive to shred it and everything in it.",
                    p.display()
                )));
            }
            walk_dir(p, &mut plan)?;
        } else {
            plan.files.push((p.clone(), meta.len()));
        }
    }

    // The same file named twice (or a file plus its parent folder) should
    // only be shredded once.
    plan.files.sort();
    plan.files.dedup_by(|a, b| a.0 == b.0);
    plan.dirs.sort_by(|a, b| {
        let depth = |p: &PathBuf| Reverse(p.components().count());
        depth(a).cmp(&depth(b)).then_with(|| a.cmp(b))
    });
    plan.dirs.dedup();
    Ok(plan)
}

fn walk_dir(dir: &Path, plan: &mut Plan) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        // DirEntry::file_type does not follow links, which is what we want.
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            plan.skipped.push(format!("{} (symlink/junction, not followed)", path.display()));
        } else if ft.is_dir() {
            walk_dir(&path, plan)?;
        } else {
            let len = entry.metadata()?.len();
            plan.files.push((path, len));
        }
    }
    plan.dirs.push(dir.to_path_buf());
    Ok(())
}

/// Directories we never shred into, even when asked.
fn protected_dirs() -> Vec<PathBuf> {
    ["SystemRoot", "windir"]
        .iter()
        .filter_map(|var| std::env::var_os(var))
        .filter_map(|v| fs::canonicalize(v).ok())
        .collect()
}

/// Execute a plan. Keeps going after per-file failures and reports them in
/// the outcome; only stops early when `cancel` is set.
pub fn run(
    plan: &Plan,
    strategy: &Strategy,
    cancel: &AtomicBool,
    progress: &Progress,
    logger: &Logger,
) -> Outcome {
    let mut out = Outcome::default();
    let mut rng = ChaCha8Rng::from_os().ok();
    let total = plan.files.len();

    for (i, (path, len)) in plan.files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }
        progress.set_phase(format!("file {}/{}", i + 1, total));

        match shred_file(path, *len, strategy, rng.as_mut(), cancel, progress) {
            Ok(written) => {
                out.bytes_written += written;
                out.files_removed += 1;
                logger.info("shred_file_ok", &[("bytes", written.into())]);
            }
            Err(e) => {
                logger.warn("shred_file_error", &[("error", e.to_string().into())]);
                out.failures.push(format!("{}: {e}", path.display()));
            }
        }
    }

    if !out.cancelled {
        progress.set_phase("removing folders");
        for dir in &plan.dirs {
            match remove_dir_anonymously(dir, rng.as_mut()) {
                Ok(()) => out.dirs_removed += 1,
                Err(e) => out.failures.push(format!("{}: {e}", dir.display())),
            }
        }
    }

    progress.mark_finished();
    out
}

/// Overwrite, truncate, rename and delete a single file. Returns the number
/// of bytes written.
///
/// If cancelled halfway through, the file is still removed: its contents are
/// already partly destroyed, and the user confirmed it should go.
pub fn shred_file(
    path: &Path,
    len: u64,
    strategy: &Strategy,
    mut rng: Option<&mut ChaCha8Rng>,
    cancel: &AtomicBool,
    progress: &Progress,
) -> Result<u64> {
    clear_readonly(path)?;

    let span = if len >= SLACK_ALIGN {
        crate::util::align_up(len, SLACK_ALIGN)
    } else {
        len
    };

    let mut written = 0u64;
    {
        let mut f = OpenOptions::new().write(true).open(path)?;
        let mut buf = vec![0u8; CHUNK];

        'passes: for pattern in &strategy.passes {
            f.seek(SeekFrom::Start(0))?;
            if !matches!(pattern, Pattern::Random) {
                fill(&mut buf, *pattern, None);
            }

            let mut left = span;
            while left > 0 {
                if cancel.load(Ordering::Relaxed) {
                    break 'passes;
                }
                let n = left.min(CHUNK as u64) as usize;
                if matches!(pattern, Pattern::Random) {
                    fill(&mut buf[..n], *pattern, rng.as_deref_mut());
                }
                f.write_all(&buf[..n])?;
                left -= n as u64;
                written += n as u64;
                progress.add(n as u64);
            }
            // Make sure this pass actually hit the disk before the next one
            // (or the truncate) replaces it in the cache.
            f.sync_all()?;
        }

        f.set_len(0)?;
        f.sync_all()?;
    }

    let renamed = rename_randomly(path, rng);
    fs::remove_file(&renamed)?;
    Ok(written)
}

fn fill(buf: &mut [u8], pattern: Pattern, rng: Option<&mut ChaCha8Rng>) {
    match (pattern, rng) {
        (Pattern::Random, Some(r)) => r.fill(buf),
        // No OS RNG (very unlikely): anything non-constant is still better
        // than leaving the original bytes.
        (Pattern::Random, None) => {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(167).wrapping_add(13);
            }
        }
        (Pattern::Zero, _) => buf.fill(0),
        (Pattern::Fixed(v), _) => buf.fill(v),
    }
}

fn clear_readonly(path: &Path) -> Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    if perms.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(path, perms)?;
    }
    Ok(())
}

/// Rename `path` to a random name in the same directory and return whatever
/// path it ends up under. If renaming doesn't work out (name collision,
/// Explorer holding a folder open, ...) we just return the original path:
/// deleting under the old name is still better than not deleting at all.
fn rename_randomly(path: &Path, mut rng: Option<&mut ChaCha8Rng>) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for _ in 0..5 {
        let candidate = parent.join(random_name(rng.as_deref_mut()));
        if candidate.exists() {
            continue;
        }
        if fs::rename(path, &candidate).is_ok() {
            return candidate;
        }
        break;
    }
    path.to_path_buf()
}

fn remove_dir_anonymously(dir: &Path, rng: Option<&mut ChaCha8Rng>) -> Result<()> {
    fs::remove_dir(rename_randomly(dir, rng))?;
    Ok(())
}

fn random_name(rng: Option<&mut ChaCha8Rng>) -> String {
    let mut bytes = [0u8; 8];
    match rng {
        Some(r) => r.fill(&mut bytes),
        None => {
            let t = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            bytes = t.to_le_bytes();
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Best-effort drive letter of a path ("C:"), used to look up the volume so
/// we can warn about SSD / copy-on-write limits.
pub fn drive_of(path: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    let abs = fs::canonicalize(path).ok()?;
    match abs.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(format!("{}:", d as char)),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_names_are_hex_and_fixed_length() {
        let mut rng = ChaCha8Rng::from_key_nonce([7; 32], [1; 8]);
        let a = random_name(Some(&mut rng));
        let b = random_name(Some(&mut rng));
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn fill_patterns() {
        let mut buf = [9u8; 32];
        fill(&mut buf, Pattern::Fixed(0xFF), None);
        assert!(buf.iter().all(|&b| b == 0xFF));
        fill(&mut buf, Pattern::Random, None);
        assert!(buf.iter().any(|&b| b != buf[0]));
    }
}
