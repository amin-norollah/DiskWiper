//! Structured, redacted logging and the final run report.
//!
//! Logs are emitted as JSON-lines (one JSON object per line) to a file and/or
//! stderr. We deliberately implement a tiny JSON serializer here rather than
//! pulling in `serde`; the schema is small and fixed.
//!
//! ## Redaction policy
//!
//! Logs MUST NOT contain user data. Specifically we never log:
//! - file contents or any bytes of the overwrite payload,
//! - volume labels (user-assigned, may be sensitive),
//! - full temp file paths beyond the target root.
//!
//! We DO log: timestamps, volume id, filesystem, medium, byte counts,
//! throughput, elapsed time, phase transitions, errors, and cleanup status.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Log severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// A JSON field value (minimal set needed for our log schema).
pub enum Val {
    Str(String),
    Int(i64),
    UInt(u64),
    Float(f64),
    Bool(bool),
}

impl From<&str> for Val {
    fn from(s: &str) -> Self {
        Val::Str(s.to_string())
    }
}
impl From<String> for Val {
    fn from(s: String) -> Self {
        Val::Str(s)
    }
}
impl From<u64> for Val {
    fn from(v: u64) -> Self {
        Val::UInt(v)
    }
}
impl From<i64> for Val {
    fn from(v: i64) -> Self {
        Val::Int(v)
    }
}
impl From<f64> for Val {
    fn from(v: f64) -> Self {
        Val::Float(v)
    }
}
impl From<bool> for Val {
    fn from(v: bool) -> Self {
        Val::Bool(v)
    }
}

/// The logger. Cheaply cloneable via `Arc` at call sites if needed.
pub struct Logger {
    file: Option<Mutex<File>>,
    to_stderr: bool,
    min_level: Level,
}

impl Logger {
    /// Create a logger writing JSON-lines to `path` (appended) and optionally to
    /// stderr for warnings and errors.
    pub fn to_file(path: &std::path::Path, to_stderr: bool, min_level: Level) -> crate::Result<Logger> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Logger { file: Some(Mutex::new(file)), to_stderr, min_level })
    }

    /// A logger that writes nowhere (for tests / `--no-log`).
    pub fn null() -> Logger {
        Logger { file: None, to_stderr: false, min_level: Level::Error }
    }

    /// Emit a structured event.
    pub fn event(&self, level: Level, event: &str, fields: &[(&str, Val)]) {
        if level < self.min_level && self.file.is_none() {
            return;
        }
        let mut s = String::with_capacity(128);
        s.push('{');
        write_kv_str(&mut s, "ts", &now_iso8601(), true);
        write_kv_str(&mut s, "level", level.as_str(), false);
        write_kv_str(&mut s, "event", event, false);
        for (k, v) in fields {
            s.push(',');
            write_key(&mut s, k);
            write_val(&mut s, v);
        }
        s.push('}');

        if let Some(f) = &self.file {
            if let Ok(mut f) = f.lock() {
                let _ = writeln!(f, "{s}");
            }
        }
        if self.to_stderr && level >= Level::Warn {
            eprintln!("[{}] {}", level.as_str(), event);
        }
    }

    pub fn info(&self, event: &str, fields: &[(&str, Val)]) {
        self.event(Level::Info, event, fields);
    }
    pub fn warn(&self, event: &str, fields: &[(&str, Val)]) {
        self.event(Level::Warn, event, fields);
    }
    pub fn error(&self, event: &str, fields: &[(&str, Val)]) {
        self.event(Level::Error, event, fields);
    }
}

fn write_key(s: &mut String, k: &str) {
    s.push('"');
    escape_into(s, k);
    s.push_str("\":");
}

fn write_kv_str(s: &mut String, k: &str, v: &str, first: bool) {
    if !first {
        s.push(',');
    }
    write_key(s, k);
    s.push('"');
    escape_into(s, v);
    s.push('"');
}

fn write_val(s: &mut String, v: &Val) {
    match v {
        Val::Str(x) => {
            s.push('"');
            escape_into(s, x);
            s.push('"');
        }
        Val::Int(x) => s.push_str(&x.to_string()),
        Val::UInt(x) => s.push_str(&x.to_string()),
        Val::Float(x) => {
            if x.is_finite() {
                s.push_str(&format!("{x}"));
            } else {
                s.push_str("null");
            }
        }
        Val::Bool(x) => s.push_str(if *x { "true" } else { "false" }),
    }
}

/// Escape a string for embedding in JSON.
pub fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
}

/// Format the current UTC time as `YYYY-MM-DDTHH:MM:SSZ` without external crates.
pub fn now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    unix_to_iso8601(secs)
}

/// Convert Unix seconds to an ISO-8601 UTC string. Uses Howard Hinnant's
/// days-from-civil algorithm in reverse.
pub fn unix_to_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);

    // civil_from_days (Hinnant): days since 1970-01-01.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as i64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// The final run report. Serializable to JSON and printable as text.
#[derive(Debug, Clone)]
pub struct Report {
    pub started_at: String,
    pub finished_at: String,
    pub volume_id: String,
    pub filesystem: String,
    pub media: String,
    pub strategy: String,
    pub pass_count: usize,
    pub bytes_written: u64,
    pub elapsed_secs: f64,
    pub avg_rate: f64,
    pub metadata_files_written: u64,
    pub trim_performed: bool,
    pub verified: bool,
    pub cancelled: bool,
    pub cleanup_ok: bool,
    pub cleanup_detail: String,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

impl Report {
    pub fn to_json(&self) -> String {
        let mut s = String::with_capacity(512);
        s.push('{');
        write_kv_str(&mut s, "started_at", &self.started_at, true);
        write_kv_str(&mut s, "finished_at", &self.finished_at, false);
        write_kv_str(&mut s, "volume_id", &self.volume_id, false);
        write_kv_str(&mut s, "filesystem", &self.filesystem, false);
        write_kv_str(&mut s, "media", &self.media, false);
        write_kv_str(&mut s, "strategy", &self.strategy, false);
        push_num(&mut s, "pass_count", self.pass_count as u64);
        push_num(&mut s, "bytes_written", self.bytes_written);
        push_float(&mut s, "elapsed_secs", self.elapsed_secs);
        push_float(&mut s, "avg_rate_bps", self.avg_rate);
        push_num(&mut s, "metadata_files_written", self.metadata_files_written);
        push_bool(&mut s, "trim_performed", self.trim_performed);
        push_bool(&mut s, "verified", self.verified);
        push_bool(&mut s, "cancelled", self.cancelled);
        push_bool(&mut s, "cleanup_ok", self.cleanup_ok);
        write_kv_str(&mut s, "cleanup_detail", &self.cleanup_detail, false);
        push_str_array(&mut s, "errors", &self.errors);
        push_str_array(&mut s, "notes", &self.notes);
        s.push('}');
        s
    }

    /// Human-readable report for the terminal.
    pub fn to_text(&self) -> String {
        use crate::util::{human_bytes, human_duration, human_rate};
        let mut out = String::new();
        out.push_str("======== diskWiper run report ========\n");
        out.push_str(&format!("Started : {}\n", self.started_at));
        out.push_str(&format!("Finished: {}\n", self.finished_at));
        out.push_str(&format!("Volume  : {}\n", self.volume_id));
        out.push_str(&format!("FS/Media: {} / {}\n", self.filesystem, self.media));
        out.push_str(&format!("Strategy: {} ({} pass(es))\n", self.strategy, self.pass_count));
        out.push_str(&format!("Written : {}\n", human_bytes(self.bytes_written)));
        out.push_str(&format!("Elapsed : {}\n", human_duration(self.elapsed_secs)));
        out.push_str(&format!("Avg rate: {}\n", human_rate(self.avg_rate)));
        if self.metadata_files_written > 0 {
            out.push_str(&format!("Metadata flood: {} files\n", self.metadata_files_written));
        }
        out.push_str(&format!("TRIM    : {}\n", if self.trim_performed { "yes" } else { "no" }));
        out.push_str(&format!("Verified: {}\n", if self.verified { "yes" } else { "no" }));
        out.push_str(&format!("Cancelled: {}\n", if self.cancelled { "YES" } else { "no" }));
        out.push_str(&format!(
            "Cleanup : {} ({})\n",
            if self.cleanup_ok { "ok" } else { "INCOMPLETE" },
            self.cleanup_detail
        ));
        if !self.errors.is_empty() {
            out.push_str("Errors:\n");
            for e in &self.errors {
                out.push_str(&format!("  - {e}\n"));
            }
        }
        if !self.notes.is_empty() {
            out.push_str("Notes:\n");
            for n in &self.notes {
                out.push_str(&format!("  - {n}\n"));
            }
        }
        out.push_str("======================================\n");
        out
    }
}

fn push_num(s: &mut String, k: &str, v: u64) {
    s.push(',');
    write_key(s, k);
    s.push_str(&v.to_string());
}
fn push_float(s: &mut String, k: &str, v: f64) {
    s.push(',');
    write_key(s, k);
    if v.is_finite() {
        s.push_str(&format!("{v}"));
    } else {
        s.push_str("null");
    }
}
fn push_bool(s: &mut String, k: &str, v: bool) {
    s.push(',');
    write_key(s, k);
    s.push_str(if v { "true" } else { "false" });
}
fn push_str_array(s: &mut String, k: &str, items: &[String]) {
    s.push(',');
    write_key(s, k);
    s.push('[');
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('"');
        escape_into(s, it);
        s.push('"');
    }
    s.push(']');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_epoch() {
        assert_eq!(unix_to_iso8601(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn iso8601_known_date() {
        // 2021-01-01T00:00:00Z == 1609459200
        assert_eq!(unix_to_iso8601(1_609_459_200), "2021-01-01T00:00:00Z");
        // 2000-02-29 (leap) 12:34:56 == 951827696
        assert_eq!(unix_to_iso8601(951_827_696), "2000-02-29T12:34:56Z");
    }

    #[test]
    fn json_escaping() {
        let mut s = String::new();
        escape_into(&mut s, "a\"b\\c\nd");
        assert_eq!(s, "a\\\"b\\\\c\\nd");
    }

    #[test]
    fn report_json_is_wellformed_ish() {
        let r = Report {
            started_at: "t0".into(),
            finished_at: "t1".into(),
            volume_id: "C:\\".into(),
            filesystem: "NTFS".into(),
            media: "SSD".into(),
            strategy: "single-random".into(),
            pass_count: 1,
            bytes_written: 123,
            elapsed_secs: 1.5,
            avg_rate: 82.0,
            metadata_files_written: 0,
            trim_performed: true,
            verified: false,
            cancelled: false,
            cleanup_ok: true,
            cleanup_detail: "removed".into(),
            errors: vec![],
            notes: vec!["n1".into()],
        };
        let j = r.to_json();
        assert!(j.starts_with('{') && j.ends_with('}'));
        assert!(j.contains("\"bytes_written\":123"));
        assert!(j.contains("\"volume_id\":\"C:\\\\\""));
    }
}
