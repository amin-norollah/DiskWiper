//! Integration tests for `shred`, run against real files in the temp dir.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use common::unique_scratch;
use diskwiper::logging::Logger;
use diskwiper::progress::Progress;
use diskwiper::shred;
use diskwiper::strategy::Strategy;

fn run(plan: &shred::Plan, strategy: &Strategy) -> shred::Outcome {
    let cancel = AtomicBool::new(false);
    let progress = Progress::new(plan.total_bytes());
    shred::run(plan, strategy, &cancel, &progress, &Logger::null())
}

#[test]
fn shreds_a_single_file() {
    let dir = unique_scratch("shred_one");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("secret.txt");
    fs::write(&file, vec![b'A'; 10_000]).unwrap();

    let plan = shred::plan(&[file.clone()], false).unwrap();
    assert_eq!(plan.files.len(), 1);
    assert_eq!(plan.total_bytes(), 10_000);

    let out = run(&plan, &Strategy::single_random());
    assert!(out.failures.is_empty(), "{:?}", out.failures);
    assert_eq!(out.files_removed, 1);
    // 10_000 rounded up to the next 4 KiB boundary.
    assert_eq!(out.bytes_written, 12_288);
    assert!(!file.exists());
    // No renamed leftovers either.
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn multi_pass_writes_once_per_pass() {
    let dir = unique_scratch("shred_dod");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("tiny.bin");
    fs::write(&file, b"hello").unwrap();

    let plan = shred::plan(&[file.clone()], false).unwrap();
    let out = run(&plan, &Strategy::dod_3pass());
    assert_eq!(out.bytes_written, 5 * 3);
    assert!(!file.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn directory_needs_recursive() {
    let dir = unique_scratch("shred_norec");
    fs::create_dir_all(&dir).unwrap();

    assert!(shred::plan(&[dir.clone()], false).is_err());
    assert!(dir.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn recursive_removes_whole_tree() {
    let root = unique_scratch("shred_tree");
    let nested = root.join("a").join("b");
    fs::create_dir_all(&nested).unwrap();
    fs::write(root.join("top.txt"), b"top").unwrap();
    fs::write(root.join("a").join("mid.txt"), b"mid").unwrap();
    fs::write(nested.join("deep.txt"), vec![7u8; 5000]).unwrap();

    // Passing a folder and a file inside it must not shred that file twice.
    let paths: Vec<PathBuf> = vec![root.clone(), root.join("top.txt")];
    let plan = shred::plan(&paths, true).unwrap();
    assert_eq!(plan.files.len(), 3);
    assert_eq!(plan.dirs.len(), 3);

    let out = run(&plan, &Strategy::single_random());
    assert!(out.failures.is_empty(), "{:?}", out.failures);
    assert_eq!(out.files_removed, 3);
    assert_eq!(out.dirs_removed, 3);
    assert!(!root.exists());
}

#[test]
fn readonly_files_are_still_shredded() {
    let dir = unique_scratch("shred_ro");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("locked.txt");
    fs::write(&file, b"do not read").unwrap();
    let mut perms = fs::metadata(&file).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&file, perms).unwrap();

    let plan = shred::plan(&[file.clone()], false).unwrap();
    let out = run(&plan, &Strategy::single_random());
    assert!(out.failures.is_empty(), "{:?}", out.failures);
    assert!(!file.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_path_is_an_error() {
    let ghost = unique_scratch("shred_ghost").join("nope.txt");
    assert!(shred::plan(&[ghost], false).is_err());
}
