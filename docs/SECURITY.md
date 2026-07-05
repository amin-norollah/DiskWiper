# diskWiper; Security Considerations

## Threat model

- **Adversary:** a party with later physical/logical access running common
  forensic recovery tools (file carvers, undelete utilities, `photorec`-class
  tools, and; for higher tiers; chip-off / lab analysis).
- **Asset:** the contents of _previously deleted_ files that still reside in free
  space (or free metadata records) on the target volume.
- **Goal:** reduce recoverability of those remnants to "practically
  unrecoverable" for the common tiers, and be **honest** about the tiers where
  file-level methods cannot guarantee that.

## What diskWiper guarantees

- On **HDD**: after a completed single random pass over free space, deleted-file
  data blocks that were free are overwritten in place → not recoverable by
  file-carving or lab techniques demonstrated against modern drives.
- On **NTFS**: free MFT records are additionally overwritten (metadata flood),
  removing resident small-file remnants and stale names in free records.
- Free space is filled with **incompressible random data**, so compression,
  deduplication, and sparse-file optimization cannot silently skip the write.

## What diskWiper does NOT guarantee (by design / physics)

- **SSD/flash completeness:** wear-leveling and over-provisioning can retain old
  data in cells not addressable by LBAs. Use hardware **ATA Secure Erase / NVMe
  Format** or **crypto-erase** for guarantees. diskWiper detects SSDs and says so.
- **File slack** in live files and **journal/USN remnants** are not fully
  reachable without touching live data.
- **CoW snapshots** (ReFS/APFS/Btrfs) pin old blocks that are not "free".

## Data-handling / privacy

- **Logs are redacted.** They contain timestamps, volume id, filesystem, medium,
  byte counts, throughput, elapsed time, phase transitions, errors, and cleanup
  status. They **never** contain file contents, overwrite payload bytes, volume
  labels, or full temp paths beyond the target root.
- The overwrite payload is generated on the fly and never persisted or logged.

## Cryptographic notes

- The fill payload uses a **ChaCha8 keystream seeded from the OS CSPRNG**
  (`BCryptGenRandom` on Windows, `/dev/urandom` on the fallback). We require
  _incompressibility / high entropy_, not secrecy of the payload; the payload's
  confidentiality is irrelevant to the goal of making media unreadable. ChaCha8
  is more than sufficient for indistinguishability from random for this purpose,
  and is chosen for throughput. If a CSPRNG-grade payload is ever required, the
  round count in `rng.rs` can be raised to 20 (ChaCha20) at a throughput cost.

## Supply chain

- **Zero external dependencies.** Nothing is downloaded at build time. The entire
  attack surface is this repository plus the OS-provided Win32/BCrypt libraries.
  This is a deliberate choice for a destructive, security-sensitive tool.

## Privilege / abuse considerations

- Destructive actions require explicit, risk-scaled confirmation; system/boot
  volumes require `--allow-system` _and_ a typed token.
- `--force` exists for automation but is documented as dangerous and bypasses all
  prompts; operators must gate it appropriately.
- The tool refuses read-only, CD-ROM, RAM-disk, and not-ready removable targets.

## Reporting

Security issues should be reported privately to the maintainers before public
disclosure.
