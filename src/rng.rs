//! Fast, incompressible pseudo-random byte generation for overwrite payloads.
//!
//! ## Why not just use the OS CSPRNG for everything?
//!
//! We may write *terabytes*. Calling the OS CSPRNG (or a full ChaCha20) for
//! every byte would make the RNG; not the disk; the bottleneck. Instead we:
//!
//! 1. Seed a [`ChaCha8Rng`] keystream from the OS CSPRNG (256-bit key + nonce).
//! 2. Emit the keystream directly as the fill payload.
//!
//! ChaCha8 (8 rounds) produces output that is statistically indistinguishable
//! from random for our purpose; defeating compression, deduplication, and
//! sparse-hole optimization; at multiple GB/s per core. We deliberately do NOT
//! claim cryptographic secrecy of the payload; secrecy is irrelevant when the
//! goal is to make the underlying media unreadable. What we need is *high
//! entropy / incompressibility*, which ChaCha8 amply provides.
//!
//! Each worker thread gets its own independently seeded generator, so there is
//! no shared state and no contention.

use crate::error::{Error, Result};

const SIGMA: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

/// A ChaCha-family keystream generator with a configurable round count.
///
/// State layout (16 x u32 words):
/// - `[0..4]`  constants ("expand 32-byte k")
/// - `[4..12]` 256-bit key
/// - `[12..14]` 64-bit block counter
/// - `[14..16]` 64-bit nonce
pub struct ChaCha8Rng {
    state: [u32; 16],
    buf: [u8; 64],
    pos: usize,
    rounds: u32,
}

impl ChaCha8Rng {
    /// Construct from an explicit 32-byte key and 8-byte nonce. Round count is
    /// fixed at 8 (ChaCha8).
    pub fn from_key_nonce(key: [u8; 32], nonce: [u8; 8]) -> Self {
        let mut state = [0u32; 16];
        state[0..4].copy_from_slice(&SIGMA);
        for i in 0..8 {
            state[4 + i] = u32::from_le_bytes([
                key[4 * i],
                key[4 * i + 1],
                key[4 * i + 2],
                key[4 * i + 3],
            ]);
        }
        state[12] = 0;
        state[13] = 0;
        state[14] = u32::from_le_bytes([nonce[0], nonce[1], nonce[2], nonce[3]]);
        state[15] = u32::from_le_bytes([nonce[4], nonce[5], nonce[6], nonce[7]]);
        ChaCha8Rng { state, buf: [0u8; 64], pos: 64, rounds: 8 }
    }

    /// Seed from the operating system CSPRNG. Falls back to an entropy mix if the
    /// platform RNG is unavailable, which is acceptable because we only require
    /// incompressibility, not secrecy.
    pub fn from_os() -> Result<Self> {
        let mut seed = [0u8; 40];
        match crate::platform::os_random(&mut seed) {
            Ok(()) => {}
            Err(_) => fallback_entropy(&mut seed),
        }
        let mut key = [0u8; 32];
        let mut nonce = [0u8; 8];
        key.copy_from_slice(&seed[..32]);
        nonce.copy_from_slice(&seed[32..40]);
        Ok(Self::from_key_nonce(key, nonce))
    }

    #[inline]
    fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(12);
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(7);
    }

    /// Produce the next 64-byte keystream block into `self.buf`.
    fn next_block(&mut self) {
        let mut w = self.state;
        // `rounds` counts single rounds; each iteration performs a column round
        // and a diagonal round (2 rounds), so iterate rounds/2 times.
        for _ in 0..(self.rounds / 2) {
            Self::quarter_round(&mut w, 0, 4, 8, 12);
            Self::quarter_round(&mut w, 1, 5, 9, 13);
            Self::quarter_round(&mut w, 2, 6, 10, 14);
            Self::quarter_round(&mut w, 3, 7, 11, 15);
            Self::quarter_round(&mut w, 0, 5, 10, 15);
            Self::quarter_round(&mut w, 1, 6, 11, 12);
            Self::quarter_round(&mut w, 2, 7, 8, 13);
            Self::quarter_round(&mut w, 3, 4, 9, 14);
        }
        for i in 0..16 {
            let v = w[i].wrapping_add(self.state[i]);
            self.buf[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        // Increment 64-bit block counter (state[12] low, state[13] high).
        let (lo, carry) = self.state[12].overflowing_add(1);
        self.state[12] = lo;
        if carry {
            self.state[13] = self.state[13].wrapping_add(1);
        }
        self.pos = 0;
    }

    /// Fill `dst` entirely with keystream bytes.
    pub fn fill(&mut self, dst: &mut [u8]) {
        let mut off = 0;
        while off < dst.len() {
            if self.pos == 64 {
                self.next_block();
            }
            let avail = 64 - self.pos;
            let take = avail.min(dst.len() - off);
            dst[off..off + take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            off += take;
        }
    }
}

/// Best-effort entropy when the OS RNG is unavailable. Mixes several process- and
/// time-derived sources. NOT cryptographically secure; only used to guarantee
/// the fill remains incompressible.
fn fallback_entropy(seed: &mut [u8]) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut acc: u64 = 0x9E37_79B9_7F4A_7C15;
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    acc ^= t;
    acc ^= std::process::id() as u64;
    // Address-space layout randomization gives us a per-process varying pointer.
    let stack_var = 0u8;
    acc ^= &stack_var as *const u8 as usize as u64;
    // SplitMix64 to expand the accumulator across the seed buffer.
    for chunk in seed.chunks_mut(8) {
        acc = acc.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = acc;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let bytes = z.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 8439 defines ChaCha20 with an all-zero key/nonce. We use 8 rounds, so
    /// we can't reuse the RFC vector directly, but we can assert determinism and
    /// statistical properties.
    #[test]
    fn deterministic_for_same_seed() {
        let mut a = ChaCha8Rng::from_key_nonce([7u8; 32], [3u8; 8]);
        let mut b = ChaCha8Rng::from_key_nonce([7u8; 32], [3u8; 8]);
        let mut x = [0u8; 1000];
        let mut y = [0u8; 1000];
        a.fill(&mut x);
        b.fill(&mut y);
        assert_eq!(x, y);
    }

    #[test]
    fn different_seeds_differ() {
        let mut a = ChaCha8Rng::from_key_nonce([1u8; 32], [0u8; 8]);
        let mut b = ChaCha8Rng::from_key_nonce([2u8; 32], [0u8; 8]);
        let mut x = [0u8; 256];
        let mut y = [0u8; 256];
        a.fill(&mut x);
        b.fill(&mut y);
        assert_ne!(x, y);
    }

    /// Fill in one shot vs. many small chunks must agree (block-boundary logic).
    #[test]
    fn chunked_fill_matches_bulk() {
        let mut a = ChaCha8Rng::from_key_nonce([9u8; 32], [1u8; 8]);
        let mut b = ChaCha8Rng::from_key_nonce([9u8; 32], [1u8; 8]);
        let mut bulk = [0u8; 300];
        a.fill(&mut bulk);
        let mut chunked = [0u8; 300];
        b.fill(&mut chunked[0..7]);
        b.fill(&mut chunked[7..70]);
        b.fill(&mut chunked[70..300]);
        assert_eq!(bulk, chunked);
    }

    /// Sanity check that output is not trivially compressible: byte histogram is
    /// roughly uniform and not dominated by any single value.
    #[test]
    fn output_looks_random() {
        let mut r = ChaCha8Rng::from_key_nonce([42u8; 32], [7u8; 8]);
        let mut data = vec![0u8; 65536];
        r.fill(&mut data);
        let mut hist = [0u32; 256];
        for &b in &data {
            hist[b as usize] += 1;
        }
        let max = *hist.iter().max().unwrap();
        // Uniform expectation is 256 per bucket; allow generous slack.
        assert!(max < 400, "byte value too frequent: {max}");
        let zeros = data.iter().filter(|&&b| b == 0).count();
        assert!(zeros < 400, "too many zero bytes: {zeros}");
    }
}
