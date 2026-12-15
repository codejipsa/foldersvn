// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Restore tests with damaged backups, locked files and unsaved files. Uses temp folders only.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::central::ProjectLink;
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-safe-{name}-{}", std::process::id()));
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

fn blob(repo: &Repo, snapshot: u64, rel: &str) -> PathBuf {
    let hash = repo.snapshots.load(snapshot).unwrap().files[rel].clone();
    repo.storage_root()
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..])
}

/// #1: a, b, c / #2: a, b modified, c deleted, extra added
fn two_snapshots(root: &Path) -> Repo {
    for name in ["a.txt", "b.txt", "c.txt"] {
        write(root, name, &format!("{name} v1"));
    }
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("first").unwrap();
    write(root, "a.txt", "a.txt v2");
    write(root, "b.txt", "b.txt v2");
    write(root, "extra.txt", "extra");
    fs::remove_file(root.join("c.txt")).unwrap();
    repo.create_snapshot("second").unwrap();
    repo
}

fn assert_second_state(root: &Path) {
    assert_eq!(read(root, "a.txt"), "a.txt v2");
    assert_eq!(read(root, "b.txt"), "b.txt v2");
    assert_eq!(read(root, "extra.txt"), "extra");
    assert!(!root.join("c.txt").exists());
}

#[test]
fn damaged_or_missing_blob_changes_nothing() {
    for missing in [false, true] {
        let w = Workdir::new(if missing { "missing" } else { "damaged" });
        let repo = two_snapshots(&w.0);
        // Even if the last processed file is damaged, it must stop before changing earlier files.
        let target = blob(&repo, 1, "c.txt");
        if missing {
            fs::remove_file(&target).unwrap();
        } else {
            fs::write(&target, "c.txt vX").unwrap(); // same size, different content.
        }

        let error = repo.rollback_with_autosave(1).unwrap_err().to_string();
        assert!(error.contains("c.txt"), "{error}");
        assert_second_state(&w.0);
        assert!(repo.rollback(1).is_err());
        assert_second_state(&w.0);
        assert!(!repo.restore_status().unwrap().can_undo);

        // Selecting only files that do not use the damaged data allows restore.
        let outcome = repo
            .rollback_selected_with_autosave(1, vec!["a.txt".into()])
            .unwrap();
        assert_eq!((outcome.restored, outcome.failed.len()), (1, 0));
        assert_eq!(read(&w.0, "a.txt"), "a.txt v1");
    }
}

#[test]
fn undo_and_redo_stop_on_damaged_blob() {
    let w = Workdir::new("undo-damaged");
    let repo = two_snapshots(&w.0);
    repo.rollback_with_autosave(1).unwrap();
    let target = blob(&repo, 2, "extra.txt");
    let original = fs::read(&target).unwrap();
    fs::write(&target, "EXTRA").unwrap();
    assert!(repo.undo_restore().is_err());
    assert_eq!(read(&w.0, "a.txt"), "a.txt v1");
    assert!(repo.restore_status().unwrap().can_undo);

    fs::write(&target, original).unwrap();
    repo.undo_restore().unwrap().unwrap();
    assert_second_state(&w.0);

    fs::write(blob(&repo, 1, "c.txt"), "c.txt vX").unwrap();
    assert!(repo.redo_restore().is_err());
    assert_second_state(&w.0);
    assert!(repo.restore_status().unwrap().can_redo);
}

/// Even if damaged data with the same content already exists, the pre-restore content must be recoverable.
#[test]
fn damaged_blob_of_current_file_is_repaired_before_restore() {
    let w = Workdir::new("repair");
    let repo = two_snapshots(&w.0);
    fs::write(blob(&repo, 2, "a.txt"), "a.txt vX").unwrap();
    fs::write(blob(&repo, 2, "extra.txt"), "").unwrap();

    Repo::open(&w.0).unwrap().rollback_with_autosave(1).unwrap();
    assert_eq!(read(&w.0, "a.txt"), "a.txt v1");
    assert!(!w.0.join("extra.txt").exists());

    repo.undo_restore().unwrap().unwrap();
    assert_second_state(&w.0);
}

#[test]
fn undo_and_redo_save_current_work_first() {
    let w = Workdir::new("autosave");
    let repo = two_snapshots(&w.0);
    repo.rollback_with_autosave(1).unwrap();

    write(&w.0, "a.txt", "work after rollback");
    write(&w.0, "new.txt", "new work");
    let undo = repo.undo_restore().unwrap().unwrap();
    assert_second_state(&w.0);
    let saved = repo.snapshots.load(undo.autosave_id.unwrap()).unwrap();
    assert_eq!(
        repo.objects.load(&saved.files["a.txt"]).unwrap(),
        b"work after rollback"
    );
    assert_eq!(repo.objects.load(&saved.files["new.txt"]).unwrap(), b"new work");

    write(&w.0, "b.txt", "work after undo");
    let redo = repo.redo_restore().unwrap().unwrap();
    assert_eq!(read(&w.0, "b.txt"), "b.txt v1");
    let saved = repo.snapshots.load(redo.autosave_id.unwrap()).unwrap();
    assert_eq!(
        repo.objects.load(&saved.files["b.txt"]).unwrap(),
        b"work after undo"
    );
}

/// Files excluded from backup are not in the autosave, so they must not be overwritten even if an old snapshot has them.
#[test]
fn excluded_existing_file_is_not_overwritten() {
    let w = Workdir::new("excluded");
    let mut repo = two_snapshots(&w.0);
    write(&w.0, "c.txt", "excluded work");
    repo.config.ignore.push("c.txt".into());
    repo.save_config().unwrap();

    let error = Repo::open(&w.0)
        .unwrap()
        .rollback_with_autosave(1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("c.txt"), "{error}");
    assert_eq!(read(&w.0, "c.txt"), "excluded work");
    assert_eq!(read(&w.0, "a.txt"), "a.txt v2");
}

#[test]
fn unsafe_snapshot_paths_are_rejected() {
    let w = Workdir::new("paths");
    let project = w.dir("project");
    let repo = two_snapshots(&project);
    let hash = repo.objects.save(b"outside").unwrap();
    let absolute = w.0.join("absolute.txt").display().to_string();
    for (i, rel) in ["../outside.txt", absolute.as_str(), "a.txt:stream"]
        .into_iter()
        .enumerate()
    {
        let mut snap = repo.snapshots.load(1).unwrap();
        snap.id = 10 + i as u64;
        snap.files.insert(rel.into(), hash.clone());
        repo.snapshots.save(&snap).unwrap();
        assert!(repo.rollback(snap.id).is_err(), "{rel}");
        assert_second_state(&project);
    }
    assert!(!w.0.join("outside.txt").exists());
    assert!(!w.0.join("absolute.txt").exists());
}

#[cfg(windows)]
#[test]
fn restore_does_not_write_through_junction() {
    let w = Workdir::new("junction");
    let (project, outside) = (w.dir("project"), w.dir("outside"));
    write(&project, "sub/a.txt", "v1");
    let repo = Repo::init(&project).unwrap();
    repo.create_snapshot("first").unwrap();
    fs::remove_dir_all(project.join("sub")).unwrap();
    write(&outside, "a.txt", "outside");

    // mklink does not support `//?/` paths.
    let plain = |p: PathBuf| p.display().to_string().replace(r"\\?\", "");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(project.join("sub")), plain(outside.clone())])
        .output()
        .unwrap()
        .status;
    assert!(status.success());

    assert!(repo.rollback_with_autosave(1).is_err());
    assert_eq!(read(&outside, "a.txt"), "outside");
    fs::remove_dir(project.join("sub")).unwrap();
}

#[cfg(windows)]
mod locked {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;

    fn lock(path: PathBuf, share: u32) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(path)
            .unwrap()
    }

    #[test]
    fn locked_files_are_reported_and_restore_can_be_retried() {
        let w = Workdir::new("locked");
        let repo = two_snapshots(&w.0);
        let extra = lock(w.0.join("extra.txt"), FILE_SHARE_READ);
        let b = lock(w.0.join("b.txt"), FILE_SHARE_READ);
        let outcome = repo.rollback_with_autosave(1).unwrap();
        assert_eq!(outcome.failed.len(), 2, "{:?}", outcome.failed);
        assert!(outcome.failed[0].starts_with("extra.txt (삭제 실패)"));
        assert!(outcome.failed[1].starts_with("b.txt (쓰기 실패)"));
        assert_eq!(read(&w.0, "a.txt"), "a.txt v1");
        assert_eq!(read(&w.0, "b.txt"), "b.txt v2");
        assert!(repo.rollback(1).is_err());
        // Do not run another rollback while partially changed; resolve the cause first, then continue.
        assert!(repo.restore_status().unwrap().pending.is_some());
        assert!(repo.rollback_with_autosave(1).is_err());

        drop((extra, b));
        let outcome = repo.resume_restore().unwrap().unwrap();
        assert!(outcome.failed.is_empty());
        assert!(repo.restore_status().unwrap().can_undo);
        assert_eq!(read(&w.0, "b.txt"), "b.txt v1");
        assert!(!w.0.join("extra.txt").exists());
    }

    #[test]
    fn failed_undo_stays_available() {
        let w = Workdir::new("locked-undo");
        let repo = two_snapshots(&w.0);
        repo.rollback_with_autosave(1).unwrap();
        let a = lock(w.0.join("a.txt"), FILE_SHARE_READ);
        assert_eq!(repo.undo_restore().unwrap().unwrap().failed.len(), 1);
        assert!(repo.restore_status().unwrap().pending.is_some());

        drop(a);
        assert!(repo.resume_restore().unwrap().unwrap().failed.is_empty());
        assert_second_state(&w.0);
        assert!(!repo.restore_status().unwrap().can_undo);
    }

    /// If the current state cannot be saved, restore, undo and redo are not run.
    #[test]
    fn restore_does_not_run_when_current_state_cannot_be_saved() {
        let w = Workdir::new("unreadable");
        let repo = two_snapshots(&w.0);
        repo.rollback_with_autosave(1).unwrap();
        repo.undo_restore().unwrap().unwrap();
        repo.rollback_selected_with_autosave(1, vec!["a.txt".into()])
            .unwrap();
        write(&w.0, "busy.txt", "busy");

        let busy = lock(w.0.join("busy.txt"), 0);
        for result in [
            repo.rollback_with_autosave(2).map(|_| ()),
            repo.undo_restore().map(|_| ()),
        ] {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("busy.txt"), "{error}");
            assert_eq!(read(&w.0, "a.txt"), "a.txt v1");
        }
        drop(busy);
        repo.undo_restore().unwrap().unwrap();

        let busy = lock(w.0.join("a.txt"), 0);
        assert!(repo.redo_restore().is_err());
        drop(busy);
        assert_eq!(read(&w.0, "a.txt"), "a.txt v2");
        assert!(repo.restore_status().unwrap().can_redo);
    }

    /// Files in `latest` that are locked and cannot be deleted must be cleaned up on the next snapshot.
    #[test]
    fn locked_mirror_file_is_cleaned_up_later() {
        let w = Workdir::new("locked-mirror");
        let repo = two_snapshots(&w.0);
        let latest = repo.storage_root().join("latest");
        let held = lock(latest.join("extra.txt"), FILE_SHARE_READ);
        fs::remove_file(w.0.join("extra.txt")).unwrap();
        repo.create_snapshot("removed").unwrap();
        assert!(latest.join("extra.txt").exists());

        drop(held);
        write(&w.0, "a.txt", "a.txt v3");
        Repo::open(&w.0).unwrap().create_snapshot("next").unwrap();
        assert!(!latest.join("extra.txt").exists());
        assert_eq!(read(&latest, "a.txt"), "a.txt v3");
    }
}

#[test]
fn mirror_removes_stale_files_after_reopen() {
    let w = Workdir::new("mirror");
    for (rel, text) in [("old/a.txt", "a"), ("gone.txt", "gone"), ("keep.txt", "keep")] {
        write(&w.0, rel, text);
    }
    let repo = Repo::init(&w.0).unwrap();
    repo.create_snapshot("first").unwrap();
    let latest = repo.storage_root().join("latest");
    let state = repo.storage_root().join("latest_state.json");
    drop(repo);

    fs::create_dir_all(w.0.join("new")).unwrap();
    fs::rename(w.0.join("old/a.txt"), w.0.join("new/a.txt")).unwrap();
    fs::remove_file(w.0.join("gone.txt")).unwrap();
    Repo::open(&w.0).unwrap().create_snapshot("moved").unwrap();
    assert!(!latest.join("old").exists());
    assert!(!latest.join("gone.txt").exists());
    assert_eq!(read(&latest, "new/a.txt"), "a");

    // Without a record (storage folder from an older version, interrupted update), scan everything and clean up leftover files.
    fs::remove_file(&state).unwrap();
    write(&latest, "stale/old.txt", "stale");
    write(&latest, "keep.txt", "KEEP");
    write(&w.0, "gone.txt", "again");
    Repo::open(&w.0).unwrap().create_snapshot("full check").unwrap();
    assert!(!latest.join("stale").exists());
    assert_eq!(read(&latest, "keep.txt"), "keep");
    assert_eq!(read(&latest, "gone.txt"), "again");
    assert!(state.exists());
}

/// The watcher and the UI use separate `Repo` instances. Alternating updates must not leave stale content.
#[test]
fn mirror_stays_correct_across_instances() {
    let w = Workdir::new("instances");
    let first = two_snapshots(&w.0);
    let latest = first.storage_root().join("latest");
    Repo::open(&w.0).unwrap().rollback(1).unwrap();
    assert_eq!(read(&latest, "a.txt"), "a.txt v1");

    write(&w.0, "a.txt", "a.txt v2");
    let id = first.create_snapshot("by first").unwrap();
    for (rel, hash) in &first.snapshots.load(id).unwrap().files {
        assert_eq!(
            fs::read(latest.join(rel)).unwrap(),
            first.objects.load(hash).unwrap(),
            "{rel}"
        );
    }
    assert!(!latest.join("extra.txt").exists());
}

#[test]
fn disaster_restore_requires_empty_folder_and_valid_data() {
    let w = Workdir::new("disaster");
    let (project, central) = (w.dir("project"), w.dir("central"));
    write(&project, "a.txt", "a");
    write(&project, "b.txt", "b");
    let repo = Repo::init_central(&project, &central, "p").unwrap();
    repo.create_snapshot("first").unwrap();
    let id = ProjectLink::load(&project).unwrap().unwrap().project_id;

    let used = w.dir("used");
    write(&used, "mine.txt", "mine");
    assert!(Repo::restore_from_central(&central, &id, &used).is_err());
    assert_eq!(read(&used, "mine.txt"), "mine");
    assert_eq!(fs::read_dir(&used).unwrap().count(), 1);

    let target = blob(&repo, 1, "b.txt");
    fs::write(&target, "X").unwrap();
    let dest = w.dir("dest");
    assert!(Repo::restore_from_central(&central, &id, &dest).is_err());
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);

    // No link remains after a failure, so a restore into the same folder can run again.
    fs::write(&target, "b").unwrap();
    Repo::restore_from_central(&central, &id, &dest).unwrap();
    assert_eq!((read(&dest, "a.txt"), read(&dest, "b.txt")), ("a".into(), "b".into()));
}
