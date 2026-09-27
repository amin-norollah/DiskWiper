//! # diskWiper
//!
//! A safe, high-performance secure free-space sanitizer.
//!
//! diskWiper makes **previously deleted** files practically unrecoverable by
//! overwriting the **free space** of a selected volume. It never opens the raw
//! block device for writing in its default mode; it only creates temporary
//! files inside a directory on the target and overwrites them, which makes
//! "erase existing user files" *structurally impossible* rather than merely a
//! policy.
//!
//! ## Module map
//!
//! | Module        | Responsibility                                             |
//! |---------------|------------------------------------------------------------|
//! | [`model`]     | Platform-independent domain types (`Volume`, `FsType`, …)   |
//! | [`error`]     | Crate error type and `Result` alias                        |
//! | [`util`]      | Formatting helpers                                          |
//! | [`rng`]       | Fast incompressible keystream (ChaCha8) + CSPRNG seeding    |
//! | [`strategy`]  | Overwrite strategies (single-random default, legacy modes) |
//! | [`config`]    | Engine configuration + auto-tuning                         |
//! | [`progress`]  | Thread-safe progress accounting + ETA/throughput           |
//! | [`logging`]   | Structured, redacted JSON-lines logging + final report     |
//! | [`platform`]  | OS abstraction trait + Windows FFI + portable fallback     |
//! | [`discovery`] | Volume enumeration                                         |
//! | [`fsanalyzer`]| Filesystem/medium analysis + risk assessment               |
//! | [`engine`]    | The sanitization engine (fill / metadata-flood / verify)   |
//! | [`shred`]     | Secure deletion of user-named files and folders            |
//! | [`confirm`]   | Multi-step confirmation workflow state machine             |
//! | [`cli`]       | Argument parsing, TUI, and command orchestration           |
//!
//! See `docs/` for the full technical design, architecture, and risk analysis.

pub mod cli;
pub mod config;
pub mod confirm;
pub mod discovery;
pub mod engine;
pub mod error;
pub mod fsanalyzer;
pub mod logging;
pub mod model;
pub mod platform;
pub mod progress;
pub mod rng;
pub mod shred;
pub mod strategy;
pub mod util;

pub use error::{Error, Result};

/// Crate version string (from Cargo).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Name used for the temporary directory diskWiper creates on the target volume.
/// A recognizable, non-hidden name so that if the process is killed the user (or
/// a recovery scan) can find and remove leftovers.
pub const TEMP_DIR_NAME: &str = ".diskwiper_scratch";
