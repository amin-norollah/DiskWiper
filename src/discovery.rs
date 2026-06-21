//! Drive/volume discovery; a thin, testable wrapper over the platform layer.

use crate::error::{Error, Result};
use crate::model::Volume;
use crate::platform::Platform;

/// Enumerate all volumes visible to the OS.
pub fn list_volumes(platform: &dyn Platform) -> Result<Vec<Volume>> {
    platform.enumerate_volumes()
}

/// Find a volume by id (case-insensitive; accepts "C", "C:", or "C:\\").
pub fn find_volume(platform: &dyn Platform, id: &str) -> Result<Volume> {
    let want = normalize_id(id);
    let vols = platform.enumerate_volumes()?;
    vols.into_iter()
        .find(|v| normalize_id(&v.id) == want)
        .ok_or_else(|| Error::VolumeNotFound(id.to_string()))
}

/// Normalize a volume identifier for comparison: uppercase drive letter, always
/// ending in ":\\" on Windows-style ids.
pub fn normalize_id(id: &str) -> String {
    let trimmed = id.trim();
    if let Some(first) = trimmed.chars().next() {
        if first.is_ascii_alphabetic() {
            let letter = first.to_ascii_uppercase();
            // Accept "C", "C:", "C:\", "C:\\" and normalize to "C:\".
            let rest = &trimmed[1..];
            if rest.is_empty() || rest == ":" || rest == ":\\" || rest == ":/" {
                return format!("{letter}:\\");
            }
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_variants() {
        assert_eq!(normalize_id("c"), "C:\\");
        assert_eq!(normalize_id("C:"), "C:\\");
        assert_eq!(normalize_id("c:\\"), "C:\\");
        assert_eq!(normalize_id("D:/"), "D:\\");
    }
}
