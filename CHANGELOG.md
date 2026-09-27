# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.0.0/) and this project adheres
to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `shred <PATH>...` command: securely delete specific files and folders.
  Overwrites in place with the selected strategy, truncates, renames to a
  random name and removes. Folders require `--recursive`/`-r` plus a typed
  `SHRED` confirmation; links are not followed; volume roots and the Windows
  directory are refused. Supports `--dry-run`, `--yes`/`--force`, Ctrl+C.

## [0.1.0] - 2026-06-22

### Added

- Initial release: Windows secure free-space sanitizer (CLI + live TUI).
- Commands: `list`, `analyze <VOL>`, `wipe <VOL>`, `version`, `help`.
- Overwrite engine: multi-threaded direct/unbuffered I/O, medium-based
  auto-tuning, incompressible ChaCha8 random fill, NTFS MFT metadata flood,
  best-effort TRIM on SSDs, optional write-path verification.
- Safety: writes only inside a scratch directory (never the raw device),
  hard prechecks, risk-scaled confirmations, headroom, Ctrl+C cancellation,
  and guaranteed cleanup (explicit + RAII + stale-scan on next launch).
- Overwrite strategies: `single-random` (default), `random-zero`, `zero`,
  `dod-5220.22-m`, `gutmann` (legacy modes labeled as such).
- Structured, redacted JSON-lines logging and a final run report.
- Zero external dependencies; statically-linked standalone Windows `.exe`.
- Tests (unit, integration, cancellation, recovery) and a throughput benchmark.
- Documentation: design, architecture, implementation plan, risk analysis,
  security, and benchmarks.

[Unreleased]: https://github.com/amin-norollah/diskwiper/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/amin-norollah/diskwiper/releases/tag/v0.1.0
