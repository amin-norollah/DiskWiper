# diskWiper; Implementation Plan

## Phase status

| Phase | Scope                                                  | Status                        |
| ----- | ------------------------------------------------------ | ----------------------------- |
| 0     | Technical analysis & design                            | ✅ Done (this repo's `docs/`) |
| 1     | Core types, error model, utilities                     | ✅ Done                       |
| 2     | Primitives: RNG, strategy, config, progress, logging   | ✅ Done                       |
| 3     | Platform abstraction + Windows FFI + fallback          | ✅ Done                       |
| 4     | Discovery + filesystem analyzer                        | ✅ Done                       |
| 5     | Sanitization engine (fill/flood/verify/trim/cleanup)   | ✅ Done                       |
| 6     | Confirmation workflow                                  | ✅ Done                       |
| 7     | CLI + TUI                                              | ✅ Done                       |
| 8     | Tests (unit/integration/cancellation/recovery) + bench | ✅ Done                       |
| 9     | Linux back-end (`io_uring`, `statvfs`, `fstrim`)       | ⏳ Future                     |
| 10    | macOS back-end (APFS/DiskArbitration/FileVault)        | ⏳ Future                     |
| 11    | Whole-device Secure Erase driver (ATA/NVMe)            | ⏳ Future                     |
| 12    | GUI front-end                                          | ⏳ Future                     |

## Build order & rationale

The crate was built leaf-first so each layer compiles against a stable API
below it:

1. `model` / `error` / `util`; no internal deps.
2. `rng` / `strategy` / `config` / `progress` / `logging`; depend only on leaves.
3. `platform` (trait + windows + fallback); depends on `model`/`error`.
4. `discovery` / `fsanalyzer`; depend on `platform` + `model`.
5. `engine`; depends on `platform`, `config`, `progress`, `rng`, `strategy`,
   `logging`.
6. `confirm`; depends on `fsanalyzer`.
7. `cli`; wires everything.

## Verification steps (run on a machine with a Rust toolchain)

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings     # optional strictness
cargo test                                    # all unit + integration tests
cargo build --release
cargo run --release -- list                   # smoke test discovery
cargo run --release -- analyze <VOL>          # smoke test analysis (read-only)
cargo run --release --example throughput_bench
```

> This environment is offline with no Rust toolchain installed, so the author
> could not execute `cargo` here. The code is written to compile with a stock
> stable toolchain (1.70+) and has no external dependencies to fetch.

## Future back-end checklist (Linux example)

- `enumerate_volumes`: parse `/proc/mounts`; `statvfs` for space; `/sys/block/*/queue/rotational` for HDD/SSD.
- `create_fill_file`: `open(2)` with `O_DIRECT | O_SYNC`; `posix_memalign` buffers.
- `trim`: `FITRIM` ioctl (equivalent to `fstrim`).
- Use `io_uring` for high queue depth on NVMe (optional optimization).

## Definition of done (per back-end)

- All `Platform`/`FillFile` methods implemented and returning correct
  `Error::DiskFull` on ENOSPC.
- SSD/HDD detection working.
- Manual test: `wipe` a spare volume, confirm free space filled to headroom and
  cleaned up, verify with a recovery tool that previously-deleted files are gone.
