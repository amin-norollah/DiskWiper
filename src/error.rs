//! Error type for diskWiper. Hand-rolled (no `thiserror`) to stay dependency-free.

use std::fmt;
use std::io;

/// Result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// An I/O error that is *not* the expected "disk full" end condition.
    Io(io::Error),
    /// The target volume/free space became full. For the fill engine this is the
    /// normal, successful terminal condition; not a failure.
    DiskFull,
    /// The operation was cancelled by the user (Ctrl+C or cancel flag).
    Cancelled,
    /// The requested volume was not found during discovery.
    VolumeNotFound(String),
    /// The target is not safe/eligible to wipe (system volume without opt-in,
    /// read-only, CD-ROM, etc.).
    UnsafeTarget(String),
    /// Insufficient OS privileges for the requested operation.
    PermissionDenied(String),
    /// A platform back-end call failed; carries the OS error code where known.
    Platform { context: String, code: Option<u32> },
    /// User supplied invalid arguments / configuration.
    Config(String),
    /// A confirmation step was not satisfied.
    NotConfirmed(String),
    /// Feature not implemented on this platform.
    Unsupported(String),
}

impl Error {
    pub fn platform(context: impl Into<String>, code: Option<u32>) -> Self {
        Error::Platform { context: context.into(), code }
    }

    /// Classify a raw `io::Error`, mapping OS "disk full" codes to `DiskFull`.
    pub fn from_io_write(e: io::Error) -> Self {
        // Windows ERROR_DISK_FULL (112) / ERROR_HANDLE_DISK_FULL (39).
        // POSIX ENOSPC (28) surfaces as ErrorKind::StorageFull on modern Rust,
        // but we also match raw codes for older toolchains.
        if let Some(code) = e.raw_os_error() {
            #[cfg(windows)]
            if code == 112 || code == 39 {
                return Error::DiskFull;
            }
            #[cfg(not(windows))]
            if code == 28 {
                return Error::DiskFull;
            }
        }
        // Rust 1.83+ exposes a dedicated kind; guard behind a string check to
        // remain buildable on older compilers.
        if format!("{:?}", e.kind()).contains("StorageFull") {
            return Error::DiskFull;
        }
        Error::Io(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::DiskFull => write!(f, "target free space is full"),
            Error::Cancelled => write!(f, "operation cancelled by user"),
            Error::VolumeNotFound(v) => write!(f, "volume not found: {v}"),
            Error::UnsafeTarget(m) => write!(f, "unsafe target: {m}"),
            Error::PermissionDenied(m) => write!(f, "permission denied: {m}"),
            Error::Platform { context, code } => match code {
                Some(c) => write!(f, "platform error in {context} (os code {c})"),
                None => write!(f, "platform error in {context}"),
            },
            Error::Config(m) => write!(f, "configuration error: {m}"),
            Error::NotConfirmed(m) => write!(f, "not confirmed: {m}"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}
