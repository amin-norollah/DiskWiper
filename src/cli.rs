//! Command-line interface, interactive TUI, and command orchestration.
//!
//! Hand-rolled argument parsing keeps the crate dependency-free. Commands:
//!
//! ```text
//! diskwiper list                       # enumerate volumes
//! diskwiper analyze <VOL>              # analyze a volume (no changes)
//! diskwiper wipe <VOL> [options]       # sanitize free space (destructive)
//! diskwiper shred <PATH>... [options]  # securely delete specific files
//! diskwiper version | help
//! ```

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::config::Config;
use crate::confirm;
use crate::discovery;
use crate::engine::{self, EngineParams};
use crate::fsanalyzer;
use crate::logging::{Level, Logger, Report};
use crate::model::Volume;
use crate::platform;
use crate::progress::{Progress, ProgressReporter};
use crate::shred;
use crate::strategy::Strategy;
use crate::util::human_bytes;

/// Process exit codes.
pub mod exit {
    pub const OK: i32 = 0;
    pub const ERROR: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const CANCELLED: i32 = 3;
    pub const NOT_CONFIRMED: i32 = 4;
}

/// Parsed global + command options.
struct Options {
    quiet: bool,
    log_file: Option<PathBuf>,
    no_log: bool,

    // wipe options
    strategy: Strategy,
    threads: Option<usize>,
    block_size: Option<usize>,
    headroom: Option<u64>,
    direct_io: Option<bool>,
    metadata_flood: Option<bool>,
    trim: Option<bool>,
    verify: bool,
    max_bytes: Option<u64>,
    allow_system: bool,
    assume_yes: bool,
    force: bool,
    dry_run: bool,

    // shred options
    recursive: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            quiet: false,
            log_file: None,
            no_log: false,
            strategy: Strategy::single_random(),
            threads: None,
            block_size: None,
            headroom: None,
            direct_io: None,
            metadata_flood: None,
            trim: None,
            verify: false,
            max_bytes: None,
            allow_system: false,
            assume_yes: false,
            force: false,
            dry_run: false,
            recursive: false,
        }
    }
}

/// Entry point used by `main`.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(args);
    pause_if_double_clicked();
    code
}

/// If the program was double-clicked from Explorer (its console has no parent
/// shell), keep the window open so the user can read the output instead of it
/// flashing closed. No-op when run from an existing terminal.
#[cfg(windows)]
fn pause_if_double_clicked() {
    if platform::windows::launched_standalone() {
        eprintln!(
            "\ndiskWiper is a command-line tool. Run it from PowerShell, e.g.:\n    \
             .\\diskwiper.exe list\n"
        );
        let _ = prompt_line("Press Enter to close this window...");
    }
}

#[cfg(not(windows))]
fn pause_if_double_clicked() {}

pub fn run(args: Vec<String>) -> i32 {
    if args.is_empty() {
        print_usage();
        return exit::USAGE;
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];

    match cmd {
        "list" | "ls" => cmd_list(),
        "analyze" | "info" => cmd_analyze(rest),
        "wipe" | "sanitize" => cmd_wipe(rest),
        "shred" => cmd_shred(rest),
        "version" | "--version" | "-V" => {
            println!("diskwiper {}", crate::VERSION);
            exit::OK
        }
        "help" | "--help" | "-h" => {
            print_usage();
            exit::OK
        }
        other => {
            eprintln!("Unknown command: {other}\n");
            print_usage();
            exit::USAGE
        }
    }
}

fn print_usage() {
    println!(
        r#"diskWiper {ver}; secure free-space sanitizer

USAGE:
    diskwiper <COMMAND> [ARGS]

COMMANDS:
    list                     Enumerate volumes and their properties
    analyze <VOL>            Analyze a volume and print the plan (no changes)
    wipe <VOL> [OPTIONS]     Overwrite FREE SPACE on a volume (destructive to
                             previously-deleted data only; existing files kept)
    shred <PATH>... [OPTIONS]
                             Securely delete specific files: overwrite, rename,
                             then remove. Unlike wipe, this DOES destroy them.
    version                  Print version
    help                     Print this help

WIPE OPTIONS:
    --strategy <NAME>        Overwrite strategy. One of:
                             {strategies}
                             (default: single-random; recommended by NIST 800-88)
    --threads <N>            Number of writer threads (default: auto by medium)
    --block-size <SIZE>      I/O block size, e.g. 4M (default: auto)
    --headroom <SIZE>        Free space to leave untouched (default: 64M)
    --no-direct              Disable direct/unbuffered I/O (use buffered)
    --no-metadata-flood      Skip the NTFS MFT overwrite phase
    --no-trim                Do not TRIM after filling (SSD)
    --verify                 Sample-verify the write/read path
    --max-bytes <SIZE>       Cap total bytes written (partial run / testing)
    --allow-system           Permit operating on a system/boot volume
    --yes, -y                Auto-answer yes/no prompts (not typed tokens)
    --force                  Auto-answer ALL prompts (scripted; dangerous)
    --dry-run                Show the plan and stop before writing

SHRED OPTIONS:
    --recursive, -r          Allow folders (shreds everything inside them)
    --strategy, --yes, --force, --dry-run work as for wipe

GLOBAL OPTIONS:
    --quiet                  Suppress the live progress bar
    --log-file <PATH>        Write JSON-lines log here (default: temp dir)
    --no-log                 Disable file logging

SIZE SUFFIXES: K, M, G, T (binary). Example: --block-size 8M --headroom 256M
"#,
        ver = crate::VERSION,
        strategies = Strategy::all_names().join(", "),
    );
}

// ---------------------------------------------------------------------------
// list
// ---------------------------------------------------------------------------

fn cmd_list() -> i32 {
    let plat = platform::active();
    match discovery::list_volumes(plat.as_ref()) {
        Ok(vols) => {
            print_volume_table(&vols);
            exit::OK
        }
        Err(e) => {
            eprintln!("Failed to enumerate volumes: {e}");
            exit::ERROR
        }
    }
}

fn print_volume_table(vols: &[Volume]) {
    println!(
        "{:<6} {:<8} {:<10} {:<10} {:>12} {:>12}  {:<8} {}",
        "VOL", "FS", "MEDIA", "KIND", "TOTAL", "FREE", "RISK", "FLAGS"
    );
    println!("{}", "-".repeat(90));
    for v in vols {
        let mut flags = Vec::new();
        if v.is_system {
            flags.push("system");
        }
        if v.is_readonly {
            flags.push("ro");
        }
        if v.encrypted == Some(true) {
            flags.push("encrypted");
        }
        println!(
            "{:<6} {:<8} {:<10} {:<10} {:>12} {:>12}  {:<8} {}",
            v.id,
            v.fs.to_string(),
            v.media.to_string(),
            v.kind.to_string(),
            human_bytes(v.total_bytes),
            human_bytes(v.free_bytes),
            v.risk().to_string(),
            flags.join(",")
        );
    }
    if vols.is_empty() {
        println!("(no volumes reported by this platform back-end)");
    }
}

// ---------------------------------------------------------------------------
// analyze
// ---------------------------------------------------------------------------

fn cmd_analyze(args: &[String]) -> i32 {
    let (positionals, opts) = match parse_options(args) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return exit::USAGE;
        }
    };
    let Some(vol_id) = positionals.first() else {
        eprintln!("analyze: missing <VOL>");
        return exit::USAGE;
    };

    let plat = platform::active();
    let volume = match discovery::find_volume(plat.as_ref(), vol_id) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return exit::ERROR;
        }
    };
    let config = build_config(&volume, &opts);
    let analysis = fsanalyzer::analyze(&volume, &config);
    println!("{}", analysis.to_text());
    println!("Strategy      : {}", config.strategy);
    println!("Threads       : {}", config.threads);
    println!("Block size    : {}", human_bytes(config.block_size as u64));
    exit::OK
}

// ---------------------------------------------------------------------------
// wipe
// ---------------------------------------------------------------------------

fn cmd_wipe(args: &[String]) -> i32 {
    let (positionals, opts) = match parse_options(args) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return exit::USAGE;
        }
    };
    let Some(vol_id) = positionals.first() else {
        eprintln!("wipe: missing <VOL>");
        return exit::USAGE;
    };

    let plat = platform::active();
    let volume = match discovery::find_volume(plat.as_ref(), vol_id) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return exit::ERROR;
        }
    };

    let config = build_config(&volume, &opts);
    if let Err(e) = config.validate() {
        eprintln!("{e}");
        return exit::USAGE;
    }
    let analysis = fsanalyzer::analyze(&volume, &config);

    // Step 1-6: present the full plan.
    println!("================ diskWiper plan ================");
    println!("{}", analysis.to_text());
    println!("Strategy      : {}", config.strategy);
    println!("Threads       : {}", config.threads);
    println!("Block size    : {}", human_bytes(config.block_size as u64));
    println!("Direct I/O    : {}", config.direct_io);
    println!("===============================================\n");

    // Step 7a: hard prechecks.
    if let Err(e) = confirm::precheck(&analysis, opts.allow_system) {
        eprintln!("REFUSED: {e}");
        return exit::NOT_CONFIRMED;
    }

    if opts.dry_run {
        println!("--dry-run: stopping before any write. Nothing was changed.");
        return exit::OK;
    }

    // Step 7b: confirmations.
    let confirmations = confirm::build_confirmations(&analysis);
    let pending = confirm::pending_after_flags(&confirmations, opts.assume_yes, opts.force);
    for c in &pending {
        match prompt_line(&c.prompt) {
            Ok(answer) => {
                if !c.is_satisfied(&answer) {
                    eprintln!("Confirmation failed. Aborting; nothing was changed.");
                    return exit::NOT_CONFIRMED;
                }
            }
            Err(e) => {
                eprintln!("Could not read confirmation: {e}");
                return exit::ERROR;
            }
        }
    }

    // Prepare scratch dir and clean up any stale leftovers from a prior crash.
    let target_dir = std::path::Path::new(&volume.mount_point).join(crate::TEMP_DIR_NAME);
    match engine::cleanup_stale(&target_dir) {
        Ok(true) => println!("Removed leftover scratch directory from a previous run."),
        Ok(false) => {}
        Err(e) => {
            eprintln!("Warning: could not remove stale scratch dir: {e}");
        }
    }

    // Logging.
    let logger = build_logger(&opts);
    let started_at = crate::logging::now_iso8601();

    // Cancellation + Ctrl+C.
    let cancel = Arc::new(AtomicBool::new(false));
    install_cancel_handler(Arc::clone(&cancel));

    // Progress + live TUI.
    let progress = Progress::new(analysis.total_write_bytes);
    let reporter = ProgressReporter::spawn(
        Arc::clone(&progress),
        Duration::from_millis(200),
        !opts.quiet,
    );

    println!("Starting. Press Ctrl+C to cancel safely at any time.\n");

    let params = EngineParams {
        platform: plat.as_ref(),
        target_dir,
        volume_id: volume.id.clone(),
        fs: volume.fs.clone(),
        media: volume.media,
        sector: volume.bytes_per_sector,
        config: config.clone(),
        fallback_free: volume.free_bytes,
        cancel: Arc::clone(&cancel),
        progress: Arc::clone(&progress),
        logger: Arc::clone(&logger),
    };

    let result = engine::run(params);
    reporter.stop();

    let finished_at = crate::logging::now_iso8601();

    match result {
        Ok(outcome) => {
            let snap = progress.snapshot();
            let report = Report {
                started_at,
                finished_at,
                volume_id: volume.id.clone(),
                filesystem: volume.fs.to_string(),
                media: volume.media.to_string(),
                strategy: config.strategy.name.to_string(),
                pass_count: config.strategy.pass_count(),
                bytes_written: outcome.bytes_written,
                elapsed_secs: snap.elapsed.as_secs_f64(),
                avg_rate: snap.avg_rate,
                metadata_files_written: outcome.metadata_files,
                trim_performed: outcome.trim_performed,
                verified: outcome.verified,
                cancelled: outcome.cancelled,
                cleanup_ok: outcome.cleanup_ok,
                cleanup_detail: outcome.cleanup_detail.clone(),
                errors: outcome.errors.clone(),
                notes: outcome.notes.clone(),
            };
            println!("\n{}", report.to_text());
            logger.info("report", &[("json", report.to_json().as_str().into())]);

            if outcome.cancelled {
                exit::CANCELLED
            } else if !outcome.errors.is_empty() {
                exit::ERROR
            } else {
                exit::OK
            }
        }
        Err(e) => {
            eprintln!("\nERROR: {e}");
            logger.error("run_failed", &[("error", e.to_string().into())]);
            exit::ERROR
        }
    }
}

// ---------------------------------------------------------------------------
// shred
// ---------------------------------------------------------------------------

fn cmd_shred(args: &[String]) -> i32 {
    let (positionals, opts) = match parse_options(args) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            return exit::USAGE;
        }
    };
    if positionals.is_empty() {
        eprintln!("shred: missing <PATH>");
        return exit::USAGE;
    }
    let paths: Vec<PathBuf> = positionals.iter().map(PathBuf::from).collect();

    let plan = match shred::plan(&paths, opts.recursive) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("REFUSED: {e}");
            return exit::NOT_CONFIRMED;
        }
    };
    for s in &plan.skipped {
        println!("Skipping {s}");
    }
    if plan.is_empty() {
        println!("Nothing to shred.");
        return exit::OK;
    }

    println!("================ diskWiper shred ================");
    println!("Files         : {}", plan.files.len());
    println!("Folders       : {}", plan.dirs.len());
    println!("Size          : {}", human_bytes(plan.total_bytes()));
    println!("Strategy      : {}", opts.strategy);
    print_shred_media_warnings(&paths);
    println!("=================================================
");

    if opts.dry_run {
        for (path, len) in &plan.files {
            println!("  {}  ({})", path.display(), human_bytes(*len));
        }
        println!("
--dry-run: stopping before any write. Nothing was changed.");
        return exit::OK;
    }

    let confirmations =
        confirm::build_shred_confirmations(plan.files.len(), plan.total_bytes(), plan.dirs.len());
    for c in confirm::pending_after_flags(&confirmations, opts.assume_yes, opts.force) {
        match prompt_line(&c.prompt) {
            Ok(answer) if c.is_satisfied(&answer) => {}
            Ok(_) => {
                eprintln!("Confirmation failed. Aborting; nothing was changed.");
                return exit::NOT_CONFIRMED;
            }
            Err(e) => {
                eprintln!("Could not read confirmation: {e}");
                return exit::ERROR;
            }
        }
    }

    let logger = build_logger(&opts);
    let cancel = Arc::new(AtomicBool::new(false));
    install_cancel_handler(Arc::clone(&cancel));

    let passes = opts.strategy.pass_count() as u64;
    let progress = Progress::new(plan.total_bytes().saturating_mul(passes));
    let reporter = ProgressReporter::spawn(
        Arc::clone(&progress),
        Duration::from_millis(200),
        !opts.quiet,
    );

    logger.info(
        "shred_start",
        &[
            ("files", (plan.files.len() as u64).into()),
            ("bytes", plan.total_bytes().into()),
            ("strategy", opts.strategy.name.into()),
        ],
    );
    let outcome = shred::run(&plan, &opts.strategy, &cancel, &progress, &logger);
    reporter.stop();

    println!(
        "
Shredded {} file(s) and {} folder(s), {} written in {}.",
        outcome.files_removed,
        outcome.dirs_removed,
        human_bytes(outcome.bytes_written),
        crate::util::human_duration(progress.snapshot().elapsed.as_secs_f64()),
    );
    if !outcome.failures.is_empty() {
        eprintln!("Could not shred:");
        for f in &outcome.failures {
            eprintln!("  - {f}");
        }
    }
    logger.info(
        "shred_end",
        &[
            ("files_removed", (outcome.files_removed as u64).into()),
            ("failures", (outcome.failures.len() as u64).into()),
            ("cancelled", outcome.cancelled.into()),
        ],
    );

    if outcome.cancelled {
        println!("Cancelled. Files not reached yet were left untouched.");
        exit::CANCELLED
    } else if !outcome.failures.is_empty() {
        exit::ERROR
    } else {
        exit::OK
    }
}

/// Tell the user when an in-place overwrite can't be fully trusted, based on
/// the volume(s) the paths live on.
fn print_shred_media_warnings(paths: &[PathBuf]) {
    let plat = platform::active();
    let mut seen = Vec::new();
    for p in paths {
        let Some(drive) = shred::drive_of(p) else { continue };
        if seen.contains(&drive) {
            continue;
        }
        let Ok(vol) = discovery::find_volume(plat.as_ref(), &drive) else { continue };
        if vol.media == crate::model::MediaType::Ssd || vol.fs.is_copy_on_write() {
            println!(
                "Note          : {} is {} / {}; old copies may survive elsewhere.",
                vol.id, vol.fs, vol.media
            );
            println!("                Run `diskwiper wipe {drive}` afterwards to clean those up.");
        }
        seen.push(drive);
    }
}

// ---------------------------------------------------------------------------
// Config assembly
// ---------------------------------------------------------------------------

fn build_config(volume: &Volume, opts: &Options) -> Config {
    let mut c = Config::auto_tuned(volume.media, platform::cpu_count());
    c.strategy = opts.strategy.clone();
    if let Some(t) = opts.threads {
        c.threads = t.max(1);
    }
    if let Some(b) = opts.block_size {
        c.block_size = b.max(volume.bytes_per_sector as usize);
    }
    if let Some(h) = opts.headroom {
        c.headroom_bytes = h;
    }
    if let Some(d) = opts.direct_io {
        c.direct_io = d;
    }
    if let Some(m) = opts.metadata_flood {
        c.metadata_flood = m;
    }
    if let Some(t) = opts.trim {
        c.trim_after = t;
    }
    c.verify_sample = opts.verify;
    if let Some(mb) = opts.max_bytes {
        c.max_bytes = mb;
    }
    c
}

fn build_logger(opts: &Options) -> Arc<Logger> {
    if opts.no_log {
        return Arc::new(Logger::null());
    }
    let path = opts
        .log_file
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("diskwiper.log"));
    match Logger::to_file(&path, true, Level::Info) {
        Ok(l) => {
            println!("Logging to {}", path.display());
            Arc::new(l)
        }
        Err(e) => {
            eprintln!("Warning: could not open log file ({e}); continuing without file logging.");
            Arc::new(Logger::null())
        }
    }
}

// ---------------------------------------------------------------------------
// Argument parsing
// ---------------------------------------------------------------------------

fn parse_options(args: &[String]) -> Result<(Vec<String>, Options), String> {
    let mut opts = Options::default();
    let mut positionals = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--quiet" => opts.quiet = true,
            "--no-log" => opts.no_log = true,
            "--verify" => opts.verify = true,
            "--no-direct" => opts.direct_io = Some(false),
            "--no-metadata-flood" => opts.metadata_flood = Some(false),
            "--no-trim" => opts.trim = Some(false),
            "--allow-system" => opts.allow_system = true,
            "--yes" | "-y" => opts.assume_yes = true,
            "--force" => opts.force = true,
            "--dry-run" => opts.dry_run = true,
            "--recursive" | "-r" => opts.recursive = true,
            "--log-file" => {
                opts.log_file = Some(PathBuf::from(take_value(args, &mut i, a)?));
            }
            "--strategy" => {
                let name = take_value(args, &mut i, a)?;
                opts.strategy = Strategy::by_name(&name)
                    .ok_or_else(|| format!("unknown strategy '{name}'. Options: {}", Strategy::all_names().join(", ")))?;
            }
            "--threads" => {
                let v = take_value(args, &mut i, a)?;
                opts.threads = Some(v.parse().map_err(|_| format!("invalid --threads: {v}"))?);
            }
            "--block-size" => {
                let v = take_value(args, &mut i, a)?;
                opts.block_size = Some(parse_size(&v)? as usize);
            }
            "--headroom" => {
                let v = take_value(args, &mut i, a)?;
                opts.headroom = Some(parse_size(&v)?);
            }
            "--max-bytes" => {
                let v = take_value(args, &mut i, a)?;
                opts.max_bytes = Some(parse_size(&v)?);
            }
            s if s.starts_with("--") => {
                return Err(format!("unknown option: {s}"));
            }
            _ => positionals.push(a.to_string()),
        }
        i += 1;
    }
    Ok((positionals, opts))
}

fn take_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    if *i + 1 >= args.len() {
        return Err(format!("option {flag} requires a value"));
    }
    *i += 1;
    Ok(args[*i].clone())
}

/// Parse a size like "4096", "4K", "8M", "10G", "1T" (binary units).
fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty size".into());
    }
    let (num, mult): (&str, u64) = match s.chars().last().unwrap().to_ascii_uppercase() {
        'K' => (&s[..s.len() - 1], 1024),
        'M' => (&s[..s.len() - 1], 1024 * 1024),
        'G' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        'T' => (&s[..s.len() - 1], 1024u64 * 1024 * 1024 * 1024),
        c if c.is_ascii_digit() => (s, 1),
        other => return Err(format!("invalid size suffix '{other}' in '{s}'")),
    };
    let base: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("invalid size number in '{s}'"))?;
    base.checked_mul(mult).ok_or_else(|| format!("size overflow in '{s}'"))
}

// ---------------------------------------------------------------------------
// Interaction helpers
// ---------------------------------------------------------------------------

fn prompt_line(msg: &str) -> io::Result<String> {
    print!("{msg} ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// Install a Ctrl+C / console-close handler that sets `flag`.
#[cfg(windows)]
fn install_cancel_handler(flag: Arc<AtomicBool>) {
    platform::windows::install_ctrl_c_handler(flag);
}

#[cfg(not(windows))]
fn install_cancel_handler(flag: Arc<AtomicBool>) {
    // Portable fallback: no signal handling without extra deps. The cancel flag
    // can still be set programmatically (e.g. by tests).
    let _ = flag;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sizes() {
        assert_eq!(parse_size("4096").unwrap(), 4096);
        assert_eq!(parse_size("4K").unwrap(), 4096);
        assert_eq!(parse_size("8M").unwrap(), 8 * 1024 * 1024);
        assert_eq!(parse_size("2G").unwrap(), 2 * 1024 * 1024 * 1024);
        assert!(parse_size("").is_err());
        assert!(parse_size("12X").is_err());
    }

    #[test]
    fn parse_flags() {
        let args: Vec<String> = ["wipe-not-parsed"].iter().map(|s| s.to_string()).collect();
        let _ = args; // placeholder
        let a: Vec<String> = ["C:", "--yes", "--strategy", "zero", "--threads", "4"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (pos, opts) = parse_options(&a).unwrap();
        assert_eq!(pos, vec!["C:".to_string()]);
        assert!(opts.assume_yes);
        assert_eq!(opts.strategy.name, "zero");
        assert_eq!(opts.threads, Some(4));
    }

    #[test]
    fn parse_recursive_short_flag() {
        let a: Vec<String> = ["-r", "old", "--dry-run"].iter().map(|s| s.to_string()).collect();
        let (pos, opts) = parse_options(&a).unwrap();
        assert_eq!(pos, vec!["old".to_string()]);
        assert!(opts.recursive);
        assert!(opts.dry_run);
    }

    #[test]
    fn unknown_option_errors() {
        let a: Vec<String> = ["C:", "--nope"].iter().map(|s| s.to_string()).collect();
        assert!(parse_options(&a).is_err());
    }
}
