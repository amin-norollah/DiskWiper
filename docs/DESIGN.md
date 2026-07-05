# diskWiper; Technical Design Document

## 1. Problem statement

Make **previously deleted** data on a volume practically unrecoverable by common
forensic tools, **without erasing existing user files**, at maximum practical
throughput, and with strong safety guarantees.

The "keep existing files" constraint is the defining requirement. It rules out
the fastest and most complete sanitization primitives (whole-device Secure
Erase, crypto-erase) as the _default_, because those destroy everything. The
design therefore centers on **file-level free-space overwriting**, augmented by
hardware-assisted steps (TRIM) where they are safe and helpful, and offers the
whole-device methods as clearly-gated, separate operations for users who want
them.

## 2. Approaches considered

| #   | Approach                                         | Selective?      | Effectiveness                                   | Speed           | Verdict                   |
| --- | ------------------------------------------------ | --------------- | ----------------------------------------------- | --------------- | ------------------------- |
| 1   | Free-space fill (write files until full, delete) | ✅              | High on HDD, **best-effort on SSD**             | Bandwidth-bound | **Default**               |
| 2   | `fstrim`/TRIM of free space                      | ✅              | High on SSDs with deterministic read-after-TRIM | Near-instant    | **Complementary** (SSD)   |
| 3   | ATA Secure Erase / NVMe Format                   | ❌ whole device | Highest (reaches over-provisioning)             | Seconds–minutes | Offer separately          |
| 4   | Crypto-erase (destroy FDE key)                   | ❌ whole volume | Highest, instant                                | Instant         | Recommend when applicable |
| 5   | Multi-pass overwrite (DoD/Gutmann)               | ✅              | No better than single pass on modern media      | Slow            | Legacy only               |

**Chosen approach:** #1 as the safe default, medium-aware; #2 issued
automatically on SSDs (best-effort); #3/#4 documented and recommended where they
are the technically-correct choice.

## 3. Storage-medium behavior (the crux)

### HDD (magnetic)

Writes land in place. A **single overwrite pass** renders the previous contents
unrecoverable by any demonstrated laboratory technique. Free-space fill is
effective and reliable here.

### SSD / flash (FTL, wear-leveling, over-provisioning)

The Flash Translation Layer remaps logical block addresses to physical NAND
pages and spreads writes for endurance. Consequences:

- Overwriting a logical block usually writes to a _different_ physical page; the
  old page is merely marked stale and erased later by garbage collection.
- 7–28% of capacity is **over-provisioned** and never addressable via LBAs, so
  free-space fill cannot reach data that GC relocated there.

**Therefore file-level overwrite is best-effort on SSDs.** The authoritative
methods are hardware **Secure Erase** (ATA) / **Format NVM** (NVMe), optionally
with cryptographic erase. diskWiper detects SSDs, prints this caveat, and issues
a best-effort TRIM after filling.

### TRIM / deterministic read-after-TRIM

On a TRIM-enabled SSD reporting **DRAT/RZAT**, deleted data is often _already_
unrecoverable within seconds of deletion (reads of trimmed LBAs return zeros).
In that case free-space fill is largely redundant and merely consumes write
endurance; another reason the default is a single pass and TRIM is preferred on
SSDs.

## 4. Filesystem limitations

- **File slack (tail slack):** unused bytes between EOF and end-of-cluster in
  _live_ files can hold old remnants; unreachable without touching live files.
- **Resident small files (NTFS MFT):** tiny deleted files lived inside MFT
  records, not data clusters. The **metadata-flood** phase creates many tiny
  files to overwrite free MFT records. (No effect on non-NTFS filesystems.)
- **Journals ($LogFile, ext4 journal, USN):** old names/metadata not reachable
  by ordinary writes.
- **Copy-on-write (ReFS/APFS/Btrfs/ZFS):** snapshots pin old blocks; those are
  not free and cannot be overwritten while the snapshot exists.
- **Compression / dedup / sparse files:** zero-fills can be compressed, deduped,
  or turned into sparse holes → **not written to media**. Mitigated by writing
  **incompressible random data** and never setting the sparse flag.
- **Reserved space:** FS/root reserves and OS stability near 0 free mean the
  volume cannot be 100% filled. diskWiper leaves configurable **headroom**.

## 5. Per-filesystem notes

| FS            | Notes / handling                                                                                                     |
| ------------- | -------------------------------------------------------------------------------------------------------------------- |
| **NTFS**      | Free-cluster fill + MFT flood. Disable NTFS compression on scratch dir (we write incompressible data regardless).    |
| **exFAT**     | Simple, no journal; fill works. No resident small files.                                                             |
| **FAT32/FAT** | 4 GiB file-size cap → fill files must be split (`FsType::max_file_size`).                                            |
| **ReFS**      | Copy-on-write; snapshot-pinned data can't be overwritten. Elevated risk.                                             |
| **ext4**      | In-place; fill works well; `fstrim` for SSD; account for 5% root reserve. (future back-end)                          |
| **APFS**      | CoW + snapshots + always-on TRIM; free-space fill weak; FileVault crypto-erase is the real answer. (future back-end) |

## 6. Encryption (BitLocker / FileVault / LUKS)

Writes pass through the crypto layer transparently, so free-space fill works.
But if whole-volume erasure is acceptable, **destroying the encryption key
(crypto-erase)** is vastly faster and more complete. Caveat: if encryption was
enabled _after_ data existed and conversion did not complete, plaintext remnants
may persist in unconverted regions.

## 7. Overwrite strategy; modern evidence

**NIST SP 800-88 Rev. 1** is the governing standard and deprecates multi-pass
overwriting for modern media:

- **Gutmann (35 passes):** designed for 1990s MFM/RLL encodings. Irrelevant now.
- **DoD 5220.22-M (3 passes):** legacy compliance ritual; no benefit over one
  pass on modern drives.
- **Modern HDD:** a single overwrite pass suffices ("Clear").
- **SSD:** overwriting is the wrong primitive; use "Purge" (hardware erase).

**Default: a single pass of incompressible random data.** Random (not zeros)
defeats compression, dedup, and sparse optimization. Legacy multi-pass modes are
implemented but labeled as offering no added protection.

## 8. Performance design

- **Fast incompressible payload:** a ChaCha8 keystream seeded from the OS CSPRNG
  produces incompressible bytes at multiple GB/s per core; far cheaper than
  calling the CSPRNG for every byte. Each worker has its own generator (no
  contention).
- **Direct/unbuffered, sector-aligned I/O** (Windows
  `FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH`): bypasses the page cache,
  avoids a double copy, and sustains device bandwidth. Falls back to buffered
  write-through if unavailable.
- **Parallelism tuned by medium:** HDD → 1 writer, large blocks (sequential, no
  seek thrash); SSD → several writers, moderate blocks (keep NVMe/flash channels
  busy); Unknown → conservative.
- **Cancellation** checked between every block → sub-second response.
- **Progress** via lock-free atomic counters; a background thread renders the
  TUI so the hot path is never slowed.

See [ARCHITECTURE.md](ARCHITECTURE.md) for the data-flow and threading model and
[BENCHMARKS.md](BENCHMARKS.md) for measurement methodology.

## 9. Safety model

1. Only ever write **new files in a scratch dir** on the target; never the raw
   device (default mode). Overwriting existing files is structurally impossible.
2. **Hard prechecks** (system/boot without `--allow-system`, read-only, not
   wipeable) cannot be overridden by any confirmation.
3. **Risk-scaled confirmations** (yes/no → typed token).
4. **Headroom** keeps the FS/OS consistent; disk-full is treated as the normal
   terminal condition, not an error.
5. **Guaranteed cleanup:** explicit removal + RAII backstop (runs on panic) +
   stale-scan on next start.

## 10. Non-goals (this release)

- Raw whole-device Secure Erase execution (documented/recommended, not driven).
- Linux/macOS back-ends (abstraction is in place; implementations are future
  work).
- GUI (CLI + TUI first).
