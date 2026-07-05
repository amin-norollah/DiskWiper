# diskWiper; Performance & Benchmarks

## What limits throughput

Free-space fill is bounded by the **minimum** of:

1. **Device write bandwidth** (the intended bottleneck).
2. **RNG fill rate** (must exceed device bandwidth or it becomes the bottleneck).
3. **Filesystem/OS overhead** (metadata updates, page cache if not using direct
   I/O).

diskWiper is designed so #1 dominates: direct/unbuffered I/O removes the page
cache copy, per-worker ChaCha8 keeps #2 well above typical device speeds, and
medium-based auto-tuning picks concurrency that saturates the device without
thrashing it.

## Running the benchmark

```sh
cargo run --release --example throughput_bench
# custom: blockKiB threads totalMiB
cargo run --release --example throughput_bench -- 4096 4 2048
```

It reports three numbers:

1. **ChaCha8 fill**; single-core keystream rate (the random-pass ceiling/core).
2. **Write x1**; single-threaded buffered write throughput to the temp volume.
3. **Write xN**; N-threaded write throughput.

## Interpreting results

- If **Write xN ≈ Write x1**, the device is already saturated by one thread
  (typical for HDD and SATA SSD) → the HDD auto-tune (1 thread) is correct.
- If **Write xN > Write x1** substantially, parallelism helps (typical for NVMe)
  → the SSD auto-tune (multiple threads) is correct.
- If **ChaCha8 fill** is close to your write rate, raise `--block-size` (amortizes
  per-call overhead) or reduce RNG cost; if it's far above, the RNG is not your
  bottleneck (expected).

## Auto-tuning summary (`config::Config::auto_tuned`)

| Medium  | Threads             | Block size | TRIM after |
| ------- | ------------------- | ---------- | ---------- |
| HDD     | 1                   | 8 MiB      | no         |
| SSD     | clamp(cores, 2..=8) | 2 MiB      | yes        |
| Unknown | clamp(cores, 1..=2) | 4 MiB      | no         |

Override any of these with `--threads`, `--block-size`, `--no-trim`.

## Expected ballparks (indicative, hardware-dependent)

| Device       | Sequential write | Fill 100 GiB free (1 pass) |
| ------------ | ---------------- | -------------------------- |
| 7200 RPM HDD | ~120–200 MiB/s   | ~9–14 min                  |
| SATA SSD     | ~450–550 MiB/s   | ~3–4 min                   |
| NVMe Gen3    | ~1.5–3 GiB/s     | ~35–70 s                   |
| NVMe Gen4    | ~3–7 GiB/s       | ~15–35 s                   |

ChaCha8 single-core fill is typically **> 1 GiB/s**, so on all but the fastest
NVMe it is not the limiter; on very fast NVMe, multiple workers each running
their own generator keep aggregate RNG throughput above device bandwidth.

## Measurement methodology notes

- Use `--release` (the debug build is much slower and not representative).
- Close other heavy I/O; antivirus real-time scanning can dominate; add an
  exclusion for the scratch dir to measure raw device speed.
- The example uses buffered writes for portability; the real engine uses direct
  I/O on Windows, which typically **improves** sustained throughput and avoids
  polluting the page cache.
