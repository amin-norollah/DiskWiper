//! Overwrite strategies.
//!
//! ## Modern recommendation (NIST SP 800-88 Rev. 1)
//!
//! For modern storage, a **single overwrite pass** is sufficient to prevent
//! recovery via any known laboratory technique. The historical multi-pass
//! ceremonies target obsolete media:
//!
//! - **Gutmann (35 passes)** was designed for 1990s MFM/RLL encoding. It is
//!   irrelevant to any drive made this century.
//! - **DoD 5220.22-M (3 passes)** is a legacy compliance ritual with no forensic
//!   benefit over one pass on modern drives.
//!
//! Therefore diskWiper's **default is a single pass of incompressible random
//! data**. Random (not zeros) is chosen so the payload cannot be compressed,
//! deduplicated, or turned into sparse holes by the filesystem; any of which
//! would mean the media is not actually written.
//!
//! The legacy multi-pass modes are provided for users bound by outdated policy,
//! but are clearly labeled as offering no added protection.

use std::fmt;

/// The byte pattern written during a single pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    /// Incompressible pseudo-random bytes (from the ChaCha8 keystream).
    Random,
    /// All-zero bytes. Only meaningful as a final "clean" pass; on its own it is
    /// compressible and may be optimized into sparse regions.
    Zero,
    /// A fixed byte value (used by DoD-style complement passes).
    Fixed(u8),
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pattern::Random => f.write_str("random"),
            Pattern::Zero => f.write_str("zeros"),
            Pattern::Fixed(b) => write!(f, "0x{b:02X}"),
        }
    }
}

/// A named, ordered sequence of overwrite passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strategy {
    pub name: &'static str,
    pub passes: Vec<Pattern>,
    /// Whether this strategy is recommended for modern media.
    pub recommended: bool,
    /// One-line rationale surfaced to the user.
    pub note: &'static str,
}

impl Strategy {
    /// The default and recommended strategy: one incompressible random pass.
    pub fn single_random() -> Strategy {
        Strategy {
            name: "single-random",
            passes: vec![Pattern::Random],
            recommended: true,
            note: "One pass of incompressible random data. NIST SP 800-88 sufficient for modern media.",
        }
    }

    /// Random pass followed by a zero pass. The zero pass adds no security but
    /// leaves free space reading as zeros (some users prefer this for tidiness /
    /// so subsequent images compress well).
    pub fn random_then_zero() -> Strategy {
        Strategy {
            name: "random-zero",
            passes: vec![Pattern::Random, Pattern::Zero],
            recommended: true,
            note: "Random pass then a zero pass (cosmetic; leaves free space reading as zero).",
        }
    }

    /// Single zero pass. Fastest but compressible; the filesystem may sparse it.
    pub fn zero() -> Strategy {
        Strategy {
            name: "zero",
            passes: vec![Pattern::Zero],
            recommended: false,
            note: "Single zero pass. May be optimized into sparse regions; prefer random.",
        }
    }

    /// DoD 5220.22-M (3-pass): 0x00, 0xFF, random. Legacy.
    pub fn dod_3pass() -> Strategy {
        Strategy {
            name: "dod-5220.22-m",
            passes: vec![Pattern::Fixed(0x00), Pattern::Fixed(0xFF), Pattern::Random],
            recommended: false,
            note: "Legacy 3-pass. No forensic benefit over a single pass on modern drives.",
        }
    }

    /// Gutmann 35-pass. Obsolete; included only for completeness.
    pub fn gutmann() -> Strategy {
        // The 35-pass sequence: 4 random passes, 27 specific patterns, 4 random.
        // The specific patterns targeted MFM/RLL encodings that no longer exist.
        let fixed = [
            0x55u8, 0xAA, 0x92, 0x49, 0x24, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
            0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x92, 0x49, 0x24, 0x6D, 0xB6, 0xDB,
        ];
        let mut passes = vec![Pattern::Random; 4];
        passes.extend(fixed.iter().map(|&b| Pattern::Fixed(b)));
        passes.extend(std::iter::repeat(Pattern::Random).take(4));
        Strategy {
            name: "gutmann",
            passes,
            recommended: false,
            note: "Obsolete 35-pass method for 1990s encodings. Wastes time and write endurance.",
        }
    }

    /// Look up a strategy by its CLI name.
    pub fn by_name(name: &str) -> Option<Strategy> {
        match name.to_ascii_lowercase().as_str() {
            "single-random" | "random" | "default" => Some(Self::single_random()),
            "random-zero" | "random+zero" => Some(Self::random_then_zero()),
            "zero" | "zeros" => Some(Self::zero()),
            "dod" | "dod-5220.22-m" | "dod-3pass" => Some(Self::dod_3pass()),
            "gutmann" => Some(Self::gutmann()),
            _ => None,
        }
    }

    /// All selectable strategy names, for `--help` and validation.
    pub fn all_names() -> &'static [&'static str] {
        &["single-random", "random-zero", "zero", "dod-5220.22-m", "gutmann"]
    }

    pub fn pass_count(&self) -> usize {
        self.passes.len()
    }
}

impl fmt::Display for Strategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let patterns: Vec<String> = self.passes.iter().map(|p| p.to_string()).collect();
        write!(
            f,
            "{} ({} pass{}): [{}]",
            self.name,
            self.passes.len(),
            if self.passes.len() == 1 { "" } else { "es" },
            patterns.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_single_random() {
        let s = Strategy::single_random();
        assert_eq!(s.passes, vec![Pattern::Random]);
        assert!(s.recommended);
    }

    #[test]
    fn dod_has_three_passes() {
        assert_eq!(Strategy::dod_3pass().pass_count(), 3);
    }

    #[test]
    fn gutmann_has_35_passes() {
        assert_eq!(Strategy::gutmann().pass_count(), 35);
    }

    #[test]
    fn by_name_aliases() {
        assert_eq!(Strategy::by_name("random").unwrap().name, "single-random");
        assert_eq!(Strategy::by_name("DoD").unwrap().name, "dod-5220.22-m");
        assert!(Strategy::by_name("nonsense").is_none());
    }
}
