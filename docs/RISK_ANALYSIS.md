# diskWiper; Risk Analysis

Risk = Likelihood × Impact. Mitigations are what the code actually does.

## R1; Overwriting the wrong volume / existing user data

- **Impact:** Critical. **Likelihood (mitigated):** Very low.
- **Mitigations:**
  - Default mode writes **only new files in a scratch dir**; it never opens the
    raw device for writing → overwriting live files is structurally impossible.
  - Volume id normalized and matched exactly during discovery.
  - Full plan printed before any write; risk-scaled confirmations (typed token
    for elevated/critical).
  - System/boot volumes blocked unless `--allow-system`.

## R2; Disk becomes full → system instability / other apps failing

- **Impact:** Medium. **Likelihood:** Medium without care.
- **Mitigations:** configurable **headroom** (default 64 MiB) never consumed;
  `Error::DiskFull` handled as normal termination; periodic live free-space
  re-poll on shared volumes; primary stop is a byte target below free space.

## R3; Unexpected shutdown / crash mid-run leaves leftovers

- **Impact:** Low (space recoverable). **Likelihood:** Low.
- **Mitigations:** recognizable scratch dir name; RAII cleanup guard runs on
  panic/early return; `cleanup_stale()` removes leftovers on next launch.

## R4; User cancellation leaves inconsistent state

- **Impact:** Low. **Likelihood:** Medium (expected user action).
- **Mitigations:** cancel checked between blocks; cancellation returns a normal
  outcome (not an error); cleanup always runs; only free space was ever touched,
  so the FS is inherently consistent.

## R5; Insufficient privileges

- **Impact:** Low (degraded capability). **Likelihood:** Medium.
- **Mitigations:** direct I/O falls back to buffered write-through; SSD detection
  degrades to "Unknown" (worst-case warnings); TRIM failure is non-fatal and
  logged; `ERROR_ACCESS_DENIED` surfaces a clear `PermissionDenied` error.

## R6; SSD sanitization is incomplete (false sense of security)

- **Impact:** High if user is misled. **Likelihood:** High (physics of flash).
- **Mitigations:** explicit SSD caveat in analysis, warnings, and README;
  recommend hardware Secure Erase / crypto-erase; issue best-effort TRIM;
  default to a single pass to avoid pointless wear.

## R7; Low memory

- **Impact:** Medium. **Likelihood:** Low.
- **Mitigations:** bounded memory = `threads × block_size` (default ≤ ~16 MiB);
  aligned buffer allocation checked for null → clean error, no panic.

## R8; Antivirus interference

- **Impact:** Low–Medium (slowdown / blocked writes). **Likelihood:** Medium.
- **Mitigations:** recognizable non-hidden scratch dir; write errors surface as
  errors, not silent corruption; document adding an exclusion for throughput.

## R9; Network / removable drives

- **Impact:** Medium (no sanitization guarantee / disconnect). **Likelihood:** Medium.
- **Mitigations:** classified as **Elevated** risk → typed-token confirmation;
  explicit warnings that guarantees don't apply to network volumes and not to
  disconnect removable media mid-run.

## R10; Encrypted drives

- **Impact:** Low. **Likelihood:** Medium.
- **Mitigations:** works at plaintext layer; warns that crypto-erase is faster/
  more complete for whole-volume erasure; flags conversion-remnant caveat.

## R11; Compression/dedup/sparse defeats the overwrite

- **Impact:** High (data not actually written). **Likelihood:** High if zeros used.
- **Mitigations:** **default writes incompressible random data**; never sets the
  sparse flag; each block re-randomized to defeat dedup.

## R12; Multi-pass on reallocating filesystems doesn't hit the same blocks

- **Impact:** Low (default is single pass). **Likelihood:** N/A for default.
- **Mitigations:** default is single pass; multi-pass modes documented as legacy
  with the caveat that the FS may not reuse identical blocks between passes.

## R13; RNG is the throughput bottleneck

- **Impact:** Low (perf only). **Likelihood:** Low.
- **Mitigations:** ChaCha8 (not a full CSPRNG per byte) at multi-GB/s per core;
  per-worker generators; benchmark reports the RNG ceiling separately.

## Residual risks (accepted / documented)

- File slack in live files, journals, and CoW snapshot-pinned data are not fully
  reachable without touching live data; documented, not silently ignored.
- SSD over-provisioned cells are unreachable by any file-level method; the tool
  says so and points to hardware erase.
