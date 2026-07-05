# diskWiper; Architecture

## Module dependency graph

```
                         +------------------+
                         |       cli        |  arg parse, TUI, orchestration
                         +--------+---------+
                                  |
     +-------------+--------------+--------------+-------------+
     |             |              |              |             |
     v             v              v              v             v
+---------+  +-----------+  +-----------+  +-----------+  +----------+
|discovery|  |fsanalyzer |  |  confirm  |  |  engine   |  | logging  |
+----+----+  +-----+-----+  +-----+-----+  +-----+-----+  +----+-----+
     |             |              |              |              |
     |             |              |        +-----+-----+        |
     |             |              |        |           |        |
     |             |              |        v           v        |
     |             |              |   +--------+  +---------+    |
     |             |              |   |progress|  |   rng   |    |
     |             |              |   +--------+  +---------+    |
     |             |              |        |           |        |
     +------+------+------+-------+--------+-----------+--------+
            |      |      |
            v      v      v
       +---------------------+        +-----------+   +----------+
       |      platform       |<-------|  strategy |   |  config  |
       | trait + windows/    |        +-----------+   +----------+
       |        fallback     |
       +----------+----------+
                  |
                  v
          +---------------+       +-----------+   +----------+
          |    model      |<------|   error   |   |   util   |
          +---------------+       +-----------+   +----------+
```

`model`, `error`, and `util` are the leaf layer everyone depends on. `platform`
is the only module allowed to contain OS-specific / `unsafe` FFI code (plus the
CSPRNG seed and Ctrl+C handler). The `engine` never calls the OS directly; it
goes through the `Platform` trait, which is why it is fully unit-testable with a
mock.

## Key abstractions

### `Platform` trait (`platform/mod.rs`)

```rust
trait Platform: Send + Sync {
    fn enumerate_volumes(&self) -> Result<Vec<Volume>>;
    fn free_space(&self, path: &Path) -> Result<u64>;
    fn create_fill_file(&self, path: &Path, sector: u32, direct: bool)
        -> Result<Box<dyn FillFile>>;
    fn trim(&self, volume_id: &str) -> Result<()>;
}
trait FillFile: Send {
    fn write_block(&mut self, buf: &[u8]) -> Result<()>; // Err(DiskFull) at end
    fn sync(&mut self) -> Result<()>;
}
```

Implementations: `WindowsPlatform` (Win32 FFI) and `FallbackPlatform` (std-only,
for CI/other OSes). Tests inject `MockPlatform` (in-memory sink).

## Engine threading & data flow (fill phase)

```
             writable = free_space(target) - headroom        (per pass)
             progress.target = writable * passes

  for each pass (strategy.passes):
      +----------------------- std::thread::scope -----------------------+
      |  worker 0            worker 1            ...   worker N-1         |
      |  ---------           ---------                 -----------        |
      |  aligned buf         aligned buf               aligned buf        |
      |  ChaCha8 rng         ChaCha8 rng               ChaCha8 rng        |
      |     |                   |                          |             |
      |     v                   v                          v             |
      |  fill buf (random)   fill buf                   fill buf          |
      |  write_block ------> shared AtomicU64 `written` <---- write_block |
      |     |                progress.add(n)                |            |
      |     +--- stop when: cancel | written>=target | DiskFull ---+     |
      +------------------------------------------------------------------+
                 join all workers -> delete this pass's files
```

- **`written` (AtomicU64):** collective progress; the primary stop condition
  (`written >= writable`) bounds over-fill to a few blocks beyond target.
- **`stop` (AtomicBool):** set by any worker on DiskFull/cancel to fast-stop the
  others.
- **Periodic free-space re-poll:** guards shared volumes where another process
  consumes space concurrently.
- **`cancel` (AtomicBool):** shared with the Ctrl+C handler and the CLI; checked
  each iteration.

Progress rendering runs on its own thread (`ProgressReporter`) reading atomics,
so worker threads never block on I/O to the terminal.

## Phase sequence (engine::run)

1. `create_dir_all(scratch)` + arm RAII cleanup guard.
2. For each strategy pass: fill free space (above), then delete the pass's files.
3. **Metadata flood** (NTFS only): create tiny files to overwrite free MFT
   records; delete them.
4. **Verify** (optional): write/read-path integrity sample.
5. **TRIM** (SSD, best-effort).
6. **Cleanup**: remove scratch dir (guard disarmed on success; retried on Drop).
7. Emit report.

## Safety-relevant invariants

- The engine writes **only** inside `target_dir` (a subdir of the volume root).
- `Error::DiskFull` is a _terminal success_ condition, never a failure.
- Cancellation returns `Ok(EngineOutcome { cancelled: true, .. })`, not `Err`,
  so a report is always produced and cleanup always runs.
- Cleanup happens via three independent mechanisms: explicit removal, the
  `ScratchGuard` Drop (covers panics/early returns), and `cleanup_stale` on the
  next launch.

## Extensibility

- **New OS:** implement `Platform` + `FillFile`; wire in `platform::active()`.
- **New strategy:** add a constructor in `strategy.rs` and a name in `by_name`.
- **New UI (GUI):** depend on the library crate; reuse `discovery`, `fsanalyzer`,
  `confirm`, `engine`, `progress` unchanged.
