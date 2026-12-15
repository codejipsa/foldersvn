// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for resuming work interrupted by power loss or forced termination. The on-disk state at the
//! moment of interruption is built directly. Uses temporary folders only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::assemble::{ASSEMBLY_MARKER, Archive};
use foldersvn::repo::Repo;
use foldersvn::restore::{PendingRestore, RestoreKind};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-resume-{name}-{}", std::process::id()));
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

type Tree = BTreeMap<String, Vec<u8>>;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Files and folders (empty content). The storage folder is skipped.
fn tree(root: &Path) -> Tree {
    let mut out = BTreeMap::new();
    for entry in walkdir::WalkDir::new(root).min_depth(1) {
        let entry = entry.unwrap();
        let rel = entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if rel.starts_with(".foldersvn") {
            continue;
        }
        let content = if entry.file_type().is_dir() { Vec::new() } else { fs::read(entry.path()).unwrap() };
        out.insert(if entry.file_type().is_dir() { format!("{rel}/") } else { rel }, content);
    }
    out
}

fn objects(repo: &Repo) -> BTreeMap<String, std::time::SystemTime> {
    walkdir::WalkDir::new(repo.storage_root().join("objects"))
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let prefix = e.path().parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
            let name = e.file_name().to_string_lossy().into_owned();
            (prefix + &name, e.metadata().unwrap().modified().unwrap())
        })
        .collect()
}

/// #1: 30 files; #2: half of them changed, one deleted and one added.
fn two_snapshots(root: &Path) -> (Repo, Tree, Tree) {
    for n in 0..30 {
        write(root, &format!("dir{}/f{n}.txt", n % 3), &format!("v1 {n}"));
    }
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    let first = tree(root);
    for n in (0..30).step_by(2) {
        write(root, &format!("dir{}/f{n}.txt", n % 3), &format!("v2 {n}"));
    }
    fs::remove_file(root.join("dir1/f1.txt")).unwrap();
    write(root, "added/new.txt", "new");
    repo.create_snapshot("2").unwrap();
    (repo, first, tree(root))
}

/// Builds a rollback to #1 interrupted midway: a progress record, half-changed files and temporary files remain.
fn interrupted_rollback(root: &Path, repo: &Repo, kind: RestoreKind) {
    PendingRestore {
        kind,
        target_id: 1,
        selected: None,
        saved_id: 2,
        started: chrono::Local::now(),
    }
    .save(repo.storage_root())
    .unwrap();
    write(root, "dir0/f0.txt", "v1 0");
    fs::remove_file(root.join("added/new.txt")).unwrap();
    write(root, "dir2/.f2.txt.123-0.foldersvn-tmp", "v1");
}

#[test]
fn snapshot_reuses_data_saved_before_interruption() {
    let w = Workdir::new("snapshot");
    let root = w.dir("project");
    for n in 0..40 {
        write(&root, &format!("f{n}.txt"), &format!("content {n}"));
    }
    let repo = Repo::init(&root).unwrap();
    // Interrupted before saving the snapshot list: only half the chunks and a partly written temporary file remain.
    for n in 0..20 {
        repo.objects.save(format!("content {n}").as_bytes()).unwrap();
    }
    let before = objects(&repo);
    let (name, _) = before.iter().next().unwrap();
    let stray = repo.storage_root().join("objects").join(&name[..2]).join(format!("{}.99-1.tmp", &name[2..]));
    fs::write(&stray, "partial").unwrap();
    assert!(repo.snapshots.list().unwrap().is_empty());

    assert_eq!(Repo::open(&root).unwrap().create_snapshot("1").unwrap(), 1);
    let after = objects(&repo);
    // Chunks already stored are not written again.
    for (name, time) in &before {
        assert_eq!(after.get(name), Some(time), "{name}");
    }
    // 20 newly stored chunks and 1 temporary file not yet deleted.
    assert_eq!(after.len() - before.len(), 20 + 1);
    let store = Archive::open(repo.storage_root()).unwrap();
    let dest = w.0.join("dest");
    store.assemble(&store.plan_assembly(1).unwrap(), &dest, false, &[]).unwrap();
    assert_eq!(tree(&dest), tree(&root));

    // Partly written temporary files are removed during cleanup.
    let plan = repo.plan_delete(&[]).unwrap();
    assert_eq!(plan.freed_bytes, 7);
    repo.delete_snapshots(&plan, false).unwrap();
    assert!(!stray.exists());
}

#[test]
fn interrupted_rollback_can_be_finished() {
    let w = Workdir::new("finish");
    let root = w.dir("project");
    let (repo, first, second) = two_snapshots(&root);
    interrupted_rollback(&root, &repo, RestoreKind::Rollback);

    let status = repo.restore_status().unwrap();
    assert!(status.pending.is_some() && !status.can_undo && !status.can_redo);
    // Until the interrupted rollback is resolved, no other rollback or deletion runs.
    assert!(repo.rollback_with_autosave(2).is_err());
    assert!(repo.plan_delete(&[1]).is_err());

    let outcome = Repo::open(&root).unwrap().resume_restore().unwrap().unwrap();
    assert!(outcome.failed.is_empty());
    assert_eq!(tree(&root), first);
    let status = repo.restore_status().unwrap();
    assert!(status.pending.is_none() && status.can_undo);
    // Undo returns to the state right before the original rollback, not the point of interruption.
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(tree(&root), second);
    assert!(repo.resume_restore().unwrap().is_none());
}

#[test]
fn interrupted_rollback_can_be_cancelled() {
    let w = Workdir::new("cancel");
    let root = w.dir("project");
    let (repo, _, second) = two_snapshots(&root);
    interrupted_rollback(&root, &repo, RestoreKind::Rollback);

    repo.cancel_restore().unwrap().unwrap();
    assert_eq!(tree(&root), second);
    let status = repo.restore_status().unwrap();
    assert!(status.pending.is_none() && !status.can_undo);
    assert!(repo.cancel_restore().unwrap().is_none());
    repo.rollback_with_autosave(1).unwrap();
}

#[test]
fn interrupted_undo_keeps_history_consistent() {
    let w = Workdir::new("undo");
    let root = w.dir("project");
    let (repo, first, second) = two_snapshots(&root);
    repo.rollback_with_autosave(1).unwrap();
    // Undo interrupted midway to #2.
    PendingRestore {
        kind: RestoreKind::Undo,
        target_id: 2,
        selected: None,
        saved_id: repo.snapshots.latest().unwrap().unwrap().id,
        started: chrono::Local::now(),
    }
    .save(repo.storage_root())
    .unwrap();
    write(&root, "added/new.txt", "new");

    repo.resume_restore().unwrap().unwrap();
    assert_eq!(tree(&root), second);
    let status = repo.restore_status().unwrap();
    assert!(!status.can_undo && status.can_redo);
    repo.redo_restore().unwrap().unwrap();
    assert_eq!(tree(&root), first);
}

/// If a file in use left a partial rollback, it can be resumed after fixing the cause.
#[cfg(windows)]
#[test]
fn partly_failed_rollback_is_resumable() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = Workdir::new("partial");
    let root = w.dir("project");
    let (repo, first, _) = two_snapshots(&root);
    // Allow reads; block only the replace.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(root.join("dir0/f6.txt"))
        .unwrap();
    let outcome = repo.rollback_with_autosave(1).unwrap();
    assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
    assert!(repo.restore_status().unwrap().pending.is_some());
    drop(lock);

    repo.resume_restore().unwrap().unwrap();
    assert_eq!(tree(&root), first);
    assert!(repo.restore_status().unwrap().pending.is_none());
}

#[test]
fn interrupted_assembly_continues_in_the_same_folder() {
    let w = Workdir::new("assemble");
    let root = w.dir("project");
    for n in 0..30 {
        write(&root, &format!("d{}/f{n}.txt", n % 3), &format!("content {n}"));
    }
    fs::create_dir_all(root.join("empty")).unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    let store = Archive::open(repo.storage_root()).unwrap();
    let plan = store.plan_assembly(1).unwrap();

    // Assembly stopped by one unreadable chunk. A progress record remains.
    let hash = repo.snapshots.load(1).unwrap().files["d2/f29.txt"].clone();
    let blob = repo.storage_root().join("objects").join(&hash[..2]).join(&hash[2..]);
    let saved = fs::read(&blob).unwrap();
    fs::remove_file(&blob).unwrap();
    let dest = w.0.join("dest");
    let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
    assert_eq!(outcome.failed.len(), 1);
    assert!(dest.join(ASSEMBLY_MARKER).exists());

    // Build a state with a different-content file under the same name created during the interruption, plus a partly written temporary file.
    write(&dest, "d0/f0.txt", "cont");
    write(&dest, "d1/.f1.txt.5-5.foldersvn-tmp", "content");
    fs::write(&blob, saved).unwrap();

    // Assembly of another snapshot or another storage folder does not resume in this folder.
    let other = Workdir::new("assemble-other");
    let other_root = other.dir("project");
    write(&other_root, "x.txt", "x");
    let other_repo = Repo::init(&other_root).unwrap();
    other_repo.create_snapshot("1").unwrap();
    let other_store = Archive::open(other_repo.storage_root()).unwrap();
    assert!(other_store.assemble(&other_store.plan_assembly(1).unwrap(), &dest, false, &[]).is_err());

    // Files with content not written by the assembly are reported as missing, not overwritten. The rest is resumed.
    let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
    assert!(outcome.resumed);
    assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
    assert!(outcome.failed[0].starts_with("d0/f0.txt: ") && outcome.failed[0].contains("덮어쓰지 않았습니다"));
    assert_eq!(fs::read_to_string(dest.join("d0/f0.txt")).unwrap(), "cont");
    assert!(dest.join("d2/f29.txt").is_file());
    assert!(dest.join(ASSEMBLY_MARKER).exists());

    // Once that file is moved away, only the missing files are created and the assembly finishes.
    fs::rename(dest.join("d0/f0.txt"), w.0.join("moved.txt")).unwrap();
    let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
    assert!(outcome.resumed && outcome.failed.is_empty());
    assert_eq!((outcome.written, outcome.reused), (30, 29));
    assert_eq!(tree(&dest), tree(&root));
    assert!(!dest.join(ASSEMBLY_MARKER).exists());

    // A finished folder is not assembled into again.
    assert!(store.assemble(&plan, &dest, false, &[]).is_err());
}
