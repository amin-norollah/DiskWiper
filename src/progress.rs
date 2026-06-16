//! Thread-safe progress accounting and live rendering.
//!
//! [`Progress`] is a lock-light shared counter that worker threads update via
//! atomics. [`ProgressReporter`] spawns a background thread that periodically
//! renders a single-line TUI (throughput, ETA, bar) to stderr, and restores the
//! terminal on drop. Rendering is decoupled from the hot write path so it never
//! slows the engine.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::util::{human_bytes, human_duration, human_rate};

/// Shared, thread-safe progress state.
pub struct Progress {
    bytes_written: AtomicU64,
    bytes_target: AtomicU64,
    /// Monotonic start instant.
    start: Instant,
    /// Current phase label (e.g. "pass 1/1 (random)").
    phase: Mutex<String>,
    /// EWMA rate sampling state: (last_instant, last_bytes, ewma_rate).
    rate: Mutex<RateState>,
    finished: AtomicBool,
}

struct RateState {
    last_at: Instant,
    last_bytes: u64,
    ewma: f64,
}

/// An immutable point-in-time view for rendering or reporting.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub bytes_written: u64,
    pub bytes_target: u64,
    pub elapsed: Duration,
    pub avg_rate: f64,
    pub inst_rate: f64,
    pub eta_secs: f64,
    pub phase: String,
    pub finished: bool,
}

impl Progress {
    pub fn new(target: u64) -> Arc<Progress> {
        let now = Instant::now();
        Arc::new(Progress {
            bytes_written: AtomicU64::new(0),
            bytes_target: AtomicU64::new(target),
            start: now,
            phase: Mutex::new(String::new()),
            rate: Mutex::new(RateState { last_at: now, last_bytes: 0, ewma: 0.0 }),
            finished: AtomicBool::new(false),
        })
    }

    /// Record `n` freshly written bytes (called on the hot path; atomic only).
    #[inline]
    pub fn add(&self, n: u64) {
        self.bytes_written.fetch_add(n, Ordering::Relaxed);
    }

    /// Update the estimate of how many bytes remain to be written in total.
    pub fn set_target(&self, target: u64) {
        self.bytes_target.store(target, Ordering::Relaxed);
    }

    pub fn set_phase(&self, phase: impl Into<String>) {
        if let Ok(mut p) = self.phase.lock() {
            *p = phase.into();
        }
    }

    pub fn mark_finished(&self) {
        self.finished.store(true, Ordering::Relaxed);
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Relaxed)
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Relaxed)
    }

    /// Take a snapshot, updating the EWMA instantaneous-rate estimate.
    pub fn snapshot(&self) -> Snapshot {
        let written = self.bytes_written.load(Ordering::Relaxed);
        let target = self.bytes_target.load(Ordering::Relaxed);
        let elapsed = self.start.elapsed();
        let avg_rate = if elapsed.as_secs_f64() > 0.0 {
            written as f64 / elapsed.as_secs_f64()
        } else {
            0.0
        };

        let inst_rate = {
            let now = Instant::now();
            match self.rate.lock() {
                Ok(mut st) => {
                    let dt = now.duration_since(st.last_at).as_secs_f64();
                    if dt >= 0.05 {
                        let db = written.saturating_sub(st.last_bytes) as f64;
                        let sample = db / dt;
                        // EWMA smoothing factor.
                        const ALPHA: f64 = 0.3;
                        st.ewma = if st.ewma == 0.0 {
                            sample
                        } else {
                            ALPHA * sample + (1.0 - ALPHA) * st.ewma
                        };
                        st.last_at = now;
                        st.last_bytes = written;
                    }
                    st.ewma
                }
                Err(_) => avg_rate,
            }
        };

        let rate_for_eta = if inst_rate > 0.0 { inst_rate } else { avg_rate };
        let remaining = target.saturating_sub(written);
        let eta_secs = if rate_for_eta > 0.0 {
            remaining as f64 / rate_for_eta
        } else {
            f64::INFINITY
        };

        Snapshot {
            bytes_written: written,
            bytes_target: target,
            elapsed,
            avg_rate,
            inst_rate,
            eta_secs,
            phase: self.phase.lock().map(|p| p.clone()).unwrap_or_default(),
            finished: self.finished.load(Ordering::Relaxed),
        }
    }
}

impl Snapshot {
    /// Fraction complete in [0.0, 1.0]. Guards against a zero/over-shot target.
    pub fn fraction(&self) -> f64 {
        if self.bytes_target == 0 {
            return if self.finished { 1.0 } else { 0.0 };
        }
        (self.bytes_written as f64 / self.bytes_target as f64).clamp(0.0, 1.0)
    }

    /// Render a single status line (without a trailing newline).
    pub fn render_line(&self, width: usize) -> String {
        let frac = self.fraction();
        let bar_w = width.max(10);
        let filled = (frac * bar_w as f64).round() as usize;
        let filled = filled.min(bar_w);
        let bar: String = std::iter::repeat('#')
            .take(filled)
            .chain(std::iter::repeat('-').take(bar_w - filled))
            .collect();
        format!(
            "[{bar}] {pct:5.1}% {done}/{total} @ {rate} ETA {eta} | {phase}",
            pct = frac * 100.0,
            done = human_bytes(self.bytes_written),
            total = human_bytes(self.bytes_target),
            rate = human_rate(self.inst_rate),
            eta = human_duration(self.eta_secs),
            phase = self.phase,
        )
    }
}

/// Background renderer that draws [`Progress`] to stderr until stopped.
pub struct ProgressReporter {
    handle: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl ProgressReporter {
    /// Spawn a reporter that refreshes every `interval`. Set `enabled` to false
    /// (e.g. non-interactive / `--quiet`) to make this a no-op.
    pub fn spawn(progress: Arc<Progress>, interval: Duration, enabled: bool) -> ProgressReporter {
        let stop = Arc::new(AtomicBool::new(false));
        if !enabled {
            return ProgressReporter { handle: None, stop };
        }
        let stop_c = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut err = std::io::stderr();
            loop {
                let snap = progress.snapshot();
                let line = snap.render_line(28);
                // \r returns to line start; pad to clear any leftover chars.
                let _ = write!(err, "\r{line:<110}");
                let _ = err.flush();
                if stop_c.load(Ordering::Relaxed) || snap.finished {
                    break;
                }
                std::thread::sleep(interval);
            }
            // Final newline so the summary starts cleanly.
            let _ = writeln!(err);
            let _ = err.flush();
        });
        ProgressReporter { handle: Some(handle), stop }
    }

    /// Stop rendering and join the reporter thread.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ProgressReporter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounting_and_fraction() {
        let p = Progress::new(1000);
        p.add(250);
        p.add(250);
        let s = p.snapshot();
        assert_eq!(s.bytes_written, 500);
        assert!((s.fraction() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn fraction_clamped() {
        let p = Progress::new(100);
        p.add(500);
        assert!((p.snapshot().fraction() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn zero_target_reports_zero_until_finished() {
        let p = Progress::new(0);
        assert_eq!(p.snapshot().fraction(), 0.0);
        p.mark_finished();
        assert_eq!(p.snapshot().fraction(), 1.0);
    }

    #[test]
    fn render_line_contains_percent() {
        let p = Progress::new(1000);
        p.add(500);
        p.set_phase("pass 1/1");
        let line = p.snapshot().render_line(20);
        assert!(line.contains('%'));
        assert!(line.contains("pass 1/1"));
    }
}
