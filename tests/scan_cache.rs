// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Checks that only changed files are read after the app restarts. Uses temporary folders only.
//!
//! A file whose content changes with size and mtime unchanged is not read when the record is used, so
//! whether that file shows as changed tells whether the record was used.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::repo::Repo;
use foldersvn::scan_cache;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("foldersvn-scancache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Changes only the content, keeping size and modification time.
fn swap_content_silently(path: &Path, text: &str) {
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), text.len() as u64);
    fs::write(path, text).unwrap();
    fs::File::options().write(true).open(path).unwrap().set_modified(before.modified().unwrap()).unwrap();
}

fn changed_paths(repo: &Repo, id: u64) -> Vec<String> {
    repo.compare_snapshots(id, None).unwrap().changes.into_iter().map(|c| c.path).collect()
}

#[test]
fn restart_reads_only_changed_files() {
    let w = Workdir::new("restart");
    let root = w.0.join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    fs::write(root.join("src/b.txt"), "bbbb").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    let storage = repo.storage_root().to_path_buf();
    assert!(scan_cache::path_in(&storage).exists());
    drop(repo);

    // Same as a restart: a newly opened Repo has an empty in-memory record.
    swap_content_silently(&root.join("src/b.txt"), "BBBB");
    fs::write(root.join("a.txt"), "changed a").unwrap();
    let repo = Repo::open(&root).unwrap();
    assert_eq!(repo.pending_change_count().unwrap(), 1);
    let id = repo.create_auto_snapshot("2").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["a.txt"]);
    drop(repo);

    // A corrupt record means every file is read again.
    fs::write(scan_cache::path_in(&storage), "broken").unwrap();
    let repo = Repo::open(&root).unwrap();
    let id = repo.create_auto_snapshot("3").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["src/b.txt"]);
}

#[test]
fn deleting_snapshots_invalidates_the_record() {
    let w = Workdir::new("generation");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    fs::write(root.join("b.txt"), "b1").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("b.txt"), "b2").unwrap();
    repo.create_snapshot("2").unwrap();
    let plan = repo.plan_delete(&[1]).unwrap();
    repo.delete_snapshots(&plan, false).unwrap();
    drop(repo);

    swap_content_silently(&root.join("a.txt"), "AAAA");
    let repo = Repo::open(&root).unwrap();
    let id = repo.create_auto_snapshot("3").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["a.txt"]);
}

#[test]
fn rollback_autosave_still_reads_everything() {
    let w = Workdir::new("rollback");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("a.txt"), "a222").unwrap();
    repo.create_snapshot("2").unwrap();
    drop(repo);

    // Preservation before rollback reads everything without trusting the record, keeping silently changed content too.
    swap_content_silently(&root.join("a.txt"), "a333");
    let repo = Repo::open(&root).unwrap();
    let out = repo.rollback_with_autosave(1).unwrap();
    let saved = out.autosave_id.expect("조용히 바뀐 내용도 보존");
    assert_eq!(changed_paths(&repo, saved), ["a.txt"]);
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "aaaa");
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "a333");
}

#[test]
fn precise_check_and_startup_setting() {
    let w = Workdir::new("precise");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    assert!(!repo.policy().unwrap().skip_startup_check);
    repo.set_startup_check(false).unwrap();
    assert!(repo.policy().unwrap().skip_startup_check);
    repo.set_startup_check(true).unwrap();
    assert!(!repo.policy().unwrap().skip_startup_check);

    // A thorough scan catches changes the record would miss.
    swap_content_silently(&root.join("a.txt"), "AAAA");
    assert_eq!(repo.create_auto_snapshot("x").unwrap(), None);
    repo.forget_scan_cache();
    assert!(!scan_cache::path_in(repo.storage_root()).exists());
    let id = repo.create_auto_snapshot("정밀").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["a.txt"]);
    assert!(scan_cache::path_in(repo.storage_root()).exists());
}

#[test]
fn counts_are_remembered_and_not_run_twice_at_once() {
    let w = Workdir::new("status");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    for i in 0..50 {
        fs::write(root.join(format!("f{i}.txt")), format!("{i:04}")).unwrap();
    }
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("new.txt"), "n").unwrap();

    // Counting several times concurrently gives the same result.
    let counts: Vec<usize> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..4).map(|_| s.spawn(|| Repo::open(&root).unwrap().pending_change_count().unwrap())).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(counts, [1, 1, 1, 1]);

    // The count record stays in the storage folder, so unchanged files are not read after a restart.
    let storage = repo.storage_root().to_path_buf();
    assert!(storage.join("status_cache.gz").exists());
    swap_content_silently(&root.join("f7.txt"), "XXXX");
    assert_eq!(Repo::open(&root).unwrap().pending_change_count().unwrap(), 1);

    // A thorough scan discards both records.
    repo.forget_scan_cache();
    assert!(!storage.join("status_cache.gz").exists() && !scan_cache::path_in(&storage).exists());
    assert_eq!(repo.pending_change_count().unwrap(), 2);
}

/// The first use of a record stored in the storage folder checks that data of the previous snapshot actually exists.
#[test]
fn missing_data_behind_the_record_is_saved_again() {
    let w = Workdir::new("missing");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    fs::write(root.join("b.txt"), "b1").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    let hash = repo.snapshots.latest().unwrap().unwrap().files["a.txt"].clone();
    let storage = repo.storage_root().to_path_buf();
    drop(repo);

    // State where some data is missing from a copy of the storage folder.
    fs::remove_file(storage.join("objects").join(&hash[..2]).join(&hash[2..])).unwrap();
    fs::write(root.join("b.txt"), "b2").unwrap();
    let repo = Repo::open(&root).unwrap();
    assert!(!repo.objects.exists(&hash));
    repo.create_snapshot("2").unwrap();
    assert!(repo.objects.exists(&hash), "빠진 데이터를 다시 저장");
    assert_eq!(repo.objects.load(&hash).unwrap(), b"aaaa");
}

/// The change-count record holds only content hashes, so it is kept when snapshots are deleted.
#[test]
fn status_record_survives_snapshot_deletion() {
    let w = Workdir::new("status-generation");
    let storage = w.0.join("storage");
    fs::create_dir_all(&storage).unwrap();
    let files = std::collections::BTreeMap::from([("a.txt".to_string(), (1i64, 4u64, "h".to_string()))]);
    scan_cache::save_status(&storage, 0, &files).unwrap();
    assert_eq!(scan_cache::load_status(&storage, 3), Some(files.clone()));
    scan_cache::save(&storage, 0, &files).unwrap();
    assert_eq!(scan_cache::load(&storage, 3), None);
    assert_eq!(scan_cache::STATUS_FILE_NAME, "status_cache.gz");
}

/// Change counts use hashes read while saving the snapshot, so files are not re-read right after.
#[test]
fn count_after_snapshot_reuses_its_hashes() {
    let w = Workdir::new("feed");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    // The in-memory record is used even without the record in the storage folder.
    fs::remove_file(scan_cache::path_in(repo.storage_root())).unwrap();
    swap_content_silently(&root.join("a.txt"), "AAAA");
    assert_eq!(Repo::open(&root).unwrap().pending_change_count().unwrap(), 0);

    // The preview uses the same record, but the actual rollback reads every file again.
    fs::write(root.join("b.txt"), "b").unwrap();
    repo.create_snapshot("2").unwrap();
    let preview = repo.preview_rollback(1).unwrap();
    assert_eq!(preview.to_delete, ["b.txt"]);
    assert!(preview.to_modify.is_empty());
    let out = repo.rollback_with_autosave(1).unwrap();
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "aaaa");
    assert!(!root.join("b.txt").exists());
    assert!(out.autosave_id.is_some());
}
