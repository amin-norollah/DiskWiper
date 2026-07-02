//! Standalone throughput benchmark (dependency-free; no criterion needed).
//!
//! Run with:
//!   cargo run --release --example throughput_bench
//!   cargo run --release --example throughput_bench -- 4096 4 512
//!                                                     ^blk  ^thr ^MiB-to-write
//!
//! It measures two things:
//!   1. The ChaCha8 keystream (fill) rate; the ceiling on random-pass speed
//!      per core. If this is far below disk bandwidth, the RNG is the bottleneck.
//!   2. Buffered write throughput to a temp file, single- and multi-threaded, to
//!      approximate real fill performance on this machine.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use diskwiper::rng::ChaCha8Rng;
use diskwiper::util::{human_bytes, human_rate};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let block_kib: usize = args.first().and_then(|s| s.parse().ok()).unwrap_or(4096);
    let threads: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(4);
    let total_mib: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(512);

    let block = block_kib * 1024;
    println!(
        "Config: block={}, threads={}, total={} MiB\n",
        human_bytes(block as u64),
        threads,
        total_mib
    );

    bench_rng(block);
    bench_write(block, 1, total_mib);
    if threads > 1 {
        bench_write(block, threads, total_mib);
    }
}

/// Measure raw ChaCha8 fill throughput on a single core.
fn bench_rng(block: usize) {
    let mut rng = ChaCha8Rng::from_os().expect("rng");
    let mut buf = vec![0u8; block];
    let target: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
    let mut done: u64 = 0;
    let start = Instant::now();
    while done < target {
        rng.fill(&mut buf);
        // Touch the buffer so the optimizer cannot elide the work.
        std::hint::black_box(buf[0]);
        done += block as u64;
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "ChaCha8 fill : {} in {:.2}s => {}",
        human_bytes(done),
        secs,
        human_rate(done as f64 / secs)
    );
}

/// Measure buffered write throughput to the system temp dir with `threads`
/// concurrent writers, writing ~`total_mib` MiB in total.
fn bench_write(block: usize, threads: usize, total_mib: u64) {
    let total_bytes = total_mib * 1024 * 1024;
    let per_thread = total_bytes / threads as u64;
    let written = Arc::new(AtomicU64::new(0));
    let dir = std::env::temp_dir().join(format!("diskwiper_bench_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    let start = Instant::now();
    std::thread::scope(|scope| {
        for t in 0..threads {
            let written = Arc::clone(&written);
            let path = dir.join(format!("bench_{t}.bin"));
            scope.spawn(move || {
                let mut rng = ChaCha8Rng::from_os().expect("rng");
                let mut buf = vec![0u8; block];
                let mut file = std::fs::File::create(&path).expect("create");
                let mut done: u64 = 0;
                while done < per_thread {
                    rng.fill(&mut buf);
                    if file.write_all(&buf).is_err() {
                        break;
                    }
                    written.fetch_add(block as u64, Ordering::Relaxed);
                    done += block as u64;
                }
                let _ = file.sync_all();
            });
        }
    });
    let secs = start.elapsed().as_secs_f64();
    let total = written.load(Ordering::Relaxed);
    println!(
        "Write x{:<2}    : {} in {:.2}s => {}",
        threads,
        human_bytes(total),
        secs,
        human_rate(total as f64 / secs)
    );

    // Cleanup.
    let _ = std::fs::remove_dir_all(&dir);
}
