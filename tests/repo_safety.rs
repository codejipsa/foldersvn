// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests change detection right before restore, invalidation of records from another `Repo`, large file saves,
//! undo results and migration to central storage. Uses only temporary folders.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::progress::{self, Phase};
use foldersvn::repo::Repo;
use foldersvn::restore::{RestoreAction, RestoreLog};
use foldersvn::snapshot::ObjectStore;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-safety-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

/// Changes only the content, keeping size and modification time.
fn swap_content_silently(path: &Path, text: &str) {
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), text.len() as u64);
    fs::write(path, text).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
}

/// Files changed after the current state is saved are neither written nor deleted, and are left as failures.
#[test]
fn files_changed_after_autosave_are_left_alone() {
    let w = Workdir::new("toctou");
    let root = w.dir("project");
    write(&root, "a.txt", "a1");
    write(&root, "b.txt", "b1");
    write(&root, "c.txt", "c1");
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("first").unwrap();
    write(&root, "a.txt", "a2");
    write(&root, "b.txt", "b2");
    fs::remove_file(root.join("c.txt")).unwrap();
    write(&root, "extra.txt", "x");

    // When the automatic preservation finishes and backup data verification starts, a file is modified, and right
    // before writing, a deleted file is recreated.
    let verifying = Cell::new(false);
    let writing = Cell::new(false);
    let edit_root = root.clone();
    let outcome = progress::with_reporter(
        move |p| {
            if p.phase == Phase::Verify && !verifying.replace(true) {
                write(&edit_root, "a.txt", "a3 user edit");
                write(&edit_root, "extra.txt", "x changed!");
            }
            if p.phase == Phase::Restore && !writing.replace(true) {
                write(&edit_root, "c.txt", "new c by user");
            }
        },
        || repo.rollback_with_autosave(1).unwrap(),
    );

    assert_eq!(read(&root, "b.txt"), "b1", "바뀌지 않은 파일은 복원");
    assert_eq!(read(&root, "a.txt"), "a3 user edit");
    assert_eq!(read(&root, "extra.txt"), "x changed!");
    assert_eq!(read(&root, "c.txt"), "new c by user");
    let failed = outcome.failed.join("\n");
    for rel in ["a.txt", "extra.txt", "c.txt"] {
        assert!(failed.contains(&format!("{rel} (건너뜀)")), "{failed}");
    }
    assert_eq!(outcome.failed.len(), 3, "{failed}");
    assert_eq!((outcome.restored, outcome.deleted), (1, 0));
    // The automatic preservation holds the content before the change.
    let saved = repo.snapshots.load(outcome.autosave_id.unwrap()).unwrap();
    assert_eq!(
        repo.objects.load(&saved.files["a.txt"]).unwrap(),
        b"a2".to_vec()
    );
}

/// When another `Repo` discards records during a precise check, a long-lived `Repo` does not use the old records either.
#[test]
fn forgetting_the_record_reaches_other_repos() {
    let w = Workdir::new("epoch");
    let root = w.dir("project");
    write(&root, "s.txt", "ssss");
    write(&root, "t.txt", "t1");
    let watcher = Repo::init(&root).unwrap();
    watcher.create_snapshot("1").unwrap();

    swap_content_silently(&root.join("s.txt"), "SSSS");
    let gui = Repo::open(&root).unwrap();
    gui.forget_scan_cache();
    let precise = gui.create_snapshot("정밀 검사").unwrap();
    let new_hash = ObjectStore::hash_of(b"SSSS");
    assert_eq!(gui.snapshots.load(precise).unwrap().files["s.txt"], new_hash);

    write(&root, "t.txt", "t2 changed");
    let id = watcher.create_snapshot("3").unwrap();
    let snap = watcher.snapshots.load(id).unwrap();
    assert_eq!(snap.files["s.txt"], new_hash, "예전 해시로 되돌아가면 안 됨");
    assert_eq!(snap.files["t.txt"], ObjectStore::hash_of(b"t2 changed"));
    drop(gui);

    // A `Repo` opened after the discard does not reuse the old records either.
    let reopened = Repo::open(&root).unwrap();
    write(&root, "t.txt", "t3 changed");
    let id = reopened.create_snapshot("4").unwrap();
    assert_eq!(reopened.snapshots.load(id).unwrap().files["s.txt"], new_hash);
}

fn big_content(len: usize, seed: u32) -> Vec<u8> {
    (0..len as u32)
        .map(|n| (n.wrapping_mul(31).wrapping_add(seed) % 251) as u8)
        .collect()
}

/// Large files are read and stored in chunks, but backup data name and content match the in-memory save.
#[test]
fn streamed_objects_match_in_memory_objects() {
    let w = Workdir::new("stream");
    let root = w.dir("project");
    let big = big_content(9 * 1024 * 1024 + 123, 7);
    fs::write(root.join("big.bin"), &big).unwrap();
    write(&root, "small.txt", "small");
    let repo = Repo::init(&root).unwrap();
    let first = repo.create_snapshot("1").unwrap();

    let hash = ObjectStore::hash_of(&big);
    let snap = repo.snapshots.load(first).unwrap();
    assert_eq!(snap.files["big.bin"], hash);
    let object = repo
        .storage_root()
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..]);
    assert_eq!(fs::read(&object).unwrap(), big);
    // The in-memory save uses the same name and does not rewrite because it already exists.
    assert_eq!(repo.objects.save(&big).unwrap(), hash);
    assert_eq!(repo.objects.verify(&hash).unwrap(), big.len() as u64);

    // Byte-identical to data saved in memory in another storage folder.
    let other = ObjectStore::new(w.dir("other"));
    assert_eq!(other.save(&big).unwrap(), hash);
    let other_object = w.0.join("other").join(&hash[..2]).join(&hash[2..]);
    assert_eq!(fs::read(other_object).unwrap(), fs::read(&object).unwrap());

    // Corrupted data is repaired by the chunked save.
    let fixed = ObjectStore::new(w.dir("fixed"));
    fixed.save(&big).unwrap();
    let fixed_object = w.0.join("fixed").join(&hash[..2]).join(&hash[2..]);
    let mut broken = big.clone();
    broken[100] ^= 1;
    fs::write(&fixed_object, &broken).unwrap();
    assert_eq!(fixed.save_file_verified(&root.join("big.bin")).unwrap(), hash);
    assert_eq!(fs::read(&fixed_object).unwrap(), big);

    // Restoring after changing a large file brings back the original content.
    let changed = big_content(10 * 1024 * 1024, 99);
    fs::write(root.join("big.bin"), &changed).unwrap();
    let outcome = repo.rollback_with_autosave(first).unwrap();
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    assert_eq!(fs::read(root.join("big.bin")).unwrap(), big);
    let saved = repo.snapshots.load(outcome.autosave_id.unwrap()).unwrap();
    assert_eq!(saved.files["big.bin"], ObjectStore::hash_of(&changed));
    assert_eq!(repo.objects.load(&saved.files["big.bin"]).unwrap(), changed);
}

/// Rollback and undo report the number of files actually written and deleted, and create no nonexistent preservation number.
#[test]
fn undo_reports_true_counts() {
    let w = Workdir::new("counts");
    let root = w.dir("project");
    write(&root, "a.txt", "a1");
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    write(&root, "extra.txt", "extra");
    write(&root, "a.txt", "a2");

    let outcome = repo.rollback_with_autosave(1).unwrap();
    assert_eq!((outcome.restored, outcome.deleted), (1, 1));
    assert!(!root.join("extra.txt").exists());
    let hint = repo.restore_status().unwrap().undo_hint.unwrap();
    assert!(!hint.contains("#0"), "{hint}");

    let undo = repo.undo_restore().unwrap().unwrap();
    assert_eq!((undo.restored, undo.deleted), (2, 0));
    assert_eq!(read(&root, "extra.txt"), "extra");
    assert!(undo.notice.is_none());

    // Older record without the pre-rollback state.
    RestoreLog {
        cursor: 0,
        actions: vec![RestoreAction {
            ts: chrono::Local::now(),
            target_id: 1,
            autosave_id: None,
            pre_rollback_ref: None,
            target_note: None,
            selected_paths: None,
        }],
    }
    .save(repo.storage_root())
    .unwrap();
    let hint = repo.restore_status().unwrap().undo_hint.unwrap();
    assert_eq!(hint, "#1 롤백 취소");
    let undo = repo.undo_restore().unwrap().unwrap();
    assert_eq!((undo.autosave_id, undo.restored, undo.deleted), (None, 0, 0));
    assert!(undo.notice.is_some());
    assert_eq!(read(&root, "extra.txt"), "extra", "파일은 바꾸지 않음");
}

/// If the latest copy cannot be updated, the snapshot is saved and a warning remains. A later success clears it.
#[test]
fn mirror_failure_is_recorded() {
    let w = Workdir::new("mirror");
    let root = w.dir("project");
    write(&root, "a.txt", "a1");
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    assert_eq!(repo.mirror_warning(), None);

    // A folder with the same name inside latest cannot be replaced by a file.
    let blocker = repo.storage_root().join("latest").join("b.txt");
    fs::create_dir_all(blocker.join("inner")).unwrap();
    write(&blocker, "inner/keep.txt", "keep");
    write(&root, "b.txt", "b1");
    let id = repo.create_snapshot("2").unwrap();
    assert!(repo.snapshots.load(id).unwrap().files.contains_key("b.txt"));
    let warning = repo.mirror_warning().expect("경고가 남아야 함");
    assert!(warning.contains("b.txt"), "{warning}");

    fs::remove_dir_all(&blocker).unwrap();
    write(&root, "c.txt", "c1");
    repo.create_snapshot("3").unwrap();
    assert_eq!(repo.mirror_warning(), None);
}

/// After migration to central storage, all snapshots and data remain readable and the old storage is removed.
#[test]
fn migrate_keeps_every_snapshot() {
    let w = Workdir::new("migrate");
    let root = w.dir("project");
    let central = w.dir("central");
    write(&root, "a.txt", "a1");
    let big = big_content(9 * 1024 * 1024, 3);
    fs::write(root.join("big.bin"), &big).unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    write(&root, "a.txt", "a2");
    repo.create_snapshot("2").unwrap();
    drop(repo);

    let id = Repo::migrate_to_central(&root, &central, "proj").unwrap();
    assert!(!root.join(".foldersvn").exists());
    let repo = Repo::open(&root).unwrap();
    assert!(repo.storage_root().starts_with(&central));
    assert!(repo.storage_root().ends_with(&id));
    for snap_id in [1, 2] {
        let snap = repo.snapshots.load(snap_id).unwrap();
        for hash in snap.files.values() {
            repo.objects.verify(hash).unwrap();
        }
    }
    assert_eq!(repo.rollback(1).unwrap(), 1);
    assert_eq!(read(&root, "a.txt"), "a1");
    assert_eq!(fs::read(root.join("big.bin")).unwrap(), big);
}

/// If a file in the storage is open and cannot be renamed, it is moved by copying. Copied data matches the original.
#[test]
fn migrate_copies_when_rename_fails() {
    let w = Workdir::new("migrate-copy");
    let root = w.dir("project");
    let central = w.dir("central");
    write(&root, "a.txt", "a1");
    write(&root, "sub/b.txt", "b1");
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    write(&root, "a.txt", "a2");
    repo.create_snapshot("2").unwrap();
    drop(repo);

    // On Windows a folder cannot be renamed while a file in it is open.
    let held = fs::File::open(root.join(".foldersvn").join("config.json")).unwrap();
    let result = Repo::migrate_to_central(&root, &central, "proj");
    drop(held);
    if let Err(e) = &result {
        // The move finished; only the old folder could not be deleted.
        assert!(format!("{e:#}").contains("기존 저장소 폴더를 지우지 못했습니다"), "{e:#}");
        fs::remove_dir_all(root.join(".foldersvn")).unwrap();
    }
    let repo = Repo::open(&root).unwrap();
    assert!(repo.storage_root().starts_with(&central));
    for snap_id in [1, 2] {
        let snap = repo.snapshots.load(snap_id).unwrap();
        for hash in snap.files.values() {
            repo.objects.verify(hash).unwrap();
        }
    }
    assert_eq!(repo.rollback(1).unwrap(), 1);
    assert_eq!(read(&root, "a.txt"), "a1");
    assert_eq!(read(&root, "sub/b.txt"), "b1");
}

/// Rolling back one file rereads and preserves only that file; other files use the records.
#[test]
fn selected_rollback_rereads_only_selected_files() {
    let w = Workdir::new("selected-reread");
    let root = w.dir("project");
    write(&root, "a.txt", "a1");
    write(&root, "b.txt", "b1");
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("first").unwrap();
    write(&root, "a.txt", "a2");
    repo.create_snapshot("second").unwrap();
    // A change the records cannot detect. The selected file is reread and preserved; unselected files are not read.
    swap_content_silently(&root.join("a.txt"), "a9");
    swap_content_silently(&root.join("b.txt"), "b9");

    let outcome = repo.rollback_selected_with_autosave(1, vec!["a.txt".into()]).unwrap();

    assert_eq!(read(&root, "a.txt"), "a1");
    assert_eq!(read(&root, "b.txt"), "b9", "고르지 않은 파일은 그대로");
    let saved = repo.snapshots.load(outcome.autosave_id.unwrap()).unwrap();
    assert_eq!(repo.objects.load(&saved.files["a.txt"]).unwrap(), b"a9".to_vec());
    assert_eq!(repo.objects.load(&saved.files["b.txt"]).unwrap(), b"b1".to_vec(), "기록을 썼다");

    // A full rollback rereads every file.
    let outcome = repo.rollback_with_autosave(2).unwrap();
    let saved = repo.snapshots.load(outcome.autosave_id.unwrap()).unwrap();
    assert_eq!(repo.objects.load(&saved.files["b.txt"]).unwrap(), b"b9".to_vec());
}
