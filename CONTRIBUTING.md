# Contributing to diskWiper

Thanks for your interest in improving diskWiper! Because this is a **destructive,
security-sensitive tool**, contributions are held to a high bar for safety and
clarity.

## Ground rules

- **Safety first.** Never change the engine so that it can write outside its
  scratch directory or to a raw device without an explicit, separately-gated
  opt-in. The "only writes new files in free space" invariant is the core safety
  property; see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
- **Zero dependencies.** This crate intentionally has no external dependencies.
  Please do not add any without opening an issue to discuss it first.
- **Be honest about limits.** Do not overstate sanitization guarantees (e.g. on
  SSDs). If a change affects effectiveness, update the docs.

## Development setup

1. Install Rust 1.70+ (`https://rustup.rs`) and, on Windows, the Visual C++ Build
   Tools.
2. Build and test:

```sh
cargo build
cargo test
cargo run --release --example throughput_bench
```

## Before you open a pull request

Please run and pass:

```sh
cargo fmt
cargo clippy --all-targets
cargo test
```

- Add or update tests for any behavior change (see `tests/` and the in-repo unit
  tests). The mock platform in `tests/common/mod.rs` lets you test engine logic
  without touching a real disk.
- Update the relevant doc in `docs/` and the `README.md` if user-facing behavior
  changes.
- Keep commits focused and write a clear description of _what_ and _why_.
