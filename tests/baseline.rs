// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for initial confirmation and backup excludes. Uses only temporary folders.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use foldersvn::central::ProjectLink;
use foldersvn::policy::{BackupPolicy, normalize_excluded};
use foldersvn::repo::Repo;
use foldersvn::snapshot::ObjectStore;
use foldersvn::watcher::{WatchEvent, watch_with_events};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-baseline-{name}-{}", std::process::id()));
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

fn paths(list: &[&str]) -> Vec<String> {
    list.iter().map(|p| p.to_string()).collect()
}

fn blob(repo: &Repo, text: &str) -> PathBuf {
    let hash = ObjectStore::hash_of(text.as_bytes());
    repo.storage_root()
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..])
}

const BIG: &str = "big backup archive";
const SHARED: &str = "shared content";

/// Project before confirmation. `_backup` holds data used only by it and data shared with `keep.txt`.
fn awaiting_project(root: &Path) -> Repo {
    write(root, "src/main.txt", "main v1");
    write(root, "keep.txt", SHARED);
    write(root, "_backup/big.zip", BIG);
    write(root, "_backup/same.txt", SHARED);
    write(root, "_backup2/other.txt", "other");
    let repo = Repo::init(root).unwrap();
    repo.begin_baseline().unwrap();
    assert_eq!(repo.create_auto_snapshot("first").unwrap(), Some(1));
    repo
}

fn confirm(repo: &Repo, excluded: &[&str]) {
    let plan = repo.plan_baseline(&paths(excluded)).unwrap();
    let outcome = repo.confirm_baseline(&plan, false).unwrap();
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(outcome.freed_bytes, plan.freed_bytes);
}

#[test]
fn auto_snapshot_starts_only_after_confirmation() {
    let w = Workdir::new("gate");
    let repo = awaiting_project(&w.0);
    write(&w.0, "src/main.txt", "main v2");
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), None);
    // Same state as restarting the app.
    let reopened = Repo::open(&w.0).unwrap();
    assert_eq!(reopened.create_auto_snapshot("auto").unwrap(), None);
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);

    // Must also take effect immediately in a `Repo` opened before confirmation.
    confirm(&Repo::open(&w.0).unwrap(), &[]);
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), Some(2));
    assert!(repo.plan_baseline(&[]).is_err());
}

#[test]
fn running_watcher_starts_saving_after_confirmation() {
    let w = Workdir::new("watcher");
    let repo = awaiting_project(&w.0);
    let stop = Arc::new(AtomicBool::new(false));
    let check = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let watcher = {
        let (root, stop, check) = (w.0.clone(), stop.clone(), check.clone());
        thread::spawn(move || {
            let repo = Repo::open(root).unwrap();
            watch_with_events(&repo, 1, &stop, &check, move |event| {
                let _ = tx.send(event);
            })
        })
    };
    thread::sleep(Duration::from_millis(500));
    write(&w.0, "src/main.txt", "main v2");
    let event = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(event, WatchEvent::Unchanged);
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);

    confirm(&repo, &["_backup"]);
    check.store(true, Ordering::Relaxed);
    let saved = loop {
        if let WatchEvent::Saved(id) = rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            break id;
        }
    };
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
    let snap = repo.snapshots.load(saved).unwrap();
    assert_eq!(snap.changes.modified, vec!["src/main.txt"]);
    assert!(snap.changes.deleted.is_empty());
    assert!(!snap.files.contains_key("_backup/big.zip"));
}

#[test]
fn confirmation_frees_only_unused_data_and_keeps_originals() {
    let w = Workdir::new("cleanup");
    let repo = awaiting_project(&w.0);
    let latest = repo.storage_root().join("latest");

    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    assert_eq!((plan.kept_files, plan.removed_files), (3, 2));
    assert!(plan.missing_originals.is_empty());
    // Backup data: only what it alone used. `latest` copies: both are deleted.
    assert_eq!(plan.freed_bytes as usize, BIG.len() * 2 + SHARED.len());
    // Computing alone changes nothing.
    assert!(blob(&repo, BIG).exists());
    assert_eq!(repo.snapshots.load(1).unwrap().files.len(), 5);
    assert!(repo.policy().unwrap().awaiting_baseline);

    confirm(&repo, &["_backup"]);
    assert!(!blob(&repo, BIG).exists());
    assert!(blob(&repo, SHARED).exists());
    assert!(!latest.join("_backup").exists());
    assert_eq!(read(&latest, "keep.txt"), SHARED);
    assert_eq!(read(&w.0, "_backup/big.zip"), BIG);
    assert_eq!(read(&w.0, "_backup/same.txt"), SHARED);

    let first = repo.snapshots.load(1).unwrap();
    assert_eq!(
        first.files.keys().collect::<Vec<_>>(),
        vec!["_backup2/other.txt", "keep.txt", "src/main.txt"]
    );
    assert_eq!(first.changes.created.len(), 3);
    for hash in first.files.values() {
        repo.objects.verify(hash).unwrap();
    }

    // Changes to an excluded file do not go into snapshot 2.
    write(&w.0, "_backup/new.zip", "new archive");
    assert_eq!(repo.pending_change_count().unwrap(), 0);
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), None);
    write(&w.0, "src/main.txt", "main v2");
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), Some(2));
    let second = repo.snapshots.load(2).unwrap();
    assert_eq!(second.changes.total(), 1);
    assert_eq!(second.files.len(), 3);
    assert!(!latest.join("_backup").exists());
}

#[test]
fn rollback_never_touches_excluded_files() {
    let w = Workdir::new("rollback");
    let repo = awaiting_project(&w.0);
    confirm(&repo, &["_BACKUP"]); // Case-insensitive, as on Windows.
    write(&w.0, "_backup/big.zip", "changed archive");
    write(&w.0, "_backup/new.zip", "new archive");
    write(&w.0, "src/main.txt", "main v2");
    repo.create_auto_snapshot("second").unwrap();

    let preview = repo.preview_rollback(1).unwrap();
    assert_eq!(preview.to_modify, vec!["src/main.txt"]);
    assert!(preview.to_create.is_empty() && preview.to_delete.is_empty());
    repo.rollback_with_autosave(1).unwrap();
    repo.undo_restore().unwrap().unwrap();
    repo.redo_restore().unwrap().unwrap();
    repo.rollback_selected_with_autosave(1, paths(&["_backup/big.zip", "_backup/new.zip"]))
        .unwrap();
    assert_eq!(read(&w.0, "src/main.txt"), "main v1");
    assert_eq!(read(&w.0, "_backup/big.zip"), "changed archive");
    assert_eq!(read(&w.0, "_backup/new.zip"), "new archive");
}

/// After confirmation, changing excludes must not alter originals because they exist or not in old snapshots.
#[test]
fn changing_exclusions_after_confirmation_is_safe() {
    let w = Workdir::new("change");
    let repo = awaiting_project(&w.0);
    assert!(repo.set_excluded(&paths(&["_backup"])).is_err());
    confirm(&repo, &["_backup"]);

    // Un-excluding saves from the next snapshot on, and a rollback to an earlier snapshot does not delete it.
    repo.set_excluded(&[]).unwrap();
    let id = repo.create_auto_snapshot("included").unwrap().unwrap();
    let snap = repo.snapshots.load(id).unwrap();
    assert_eq!(repo.objects.load(&snap.files["_backup/big.zip"]).unwrap(), BIG.as_bytes());
    assert!(repo.preview_rollback(1).unwrap().to_delete.is_empty());
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(read(&w.0, "_backup/big.zip"), BIG);

    // Newly excluding keeps backup data and does not overwrite with old content.
    repo.set_excluded(&paths(&["keep.txt"])).unwrap();
    write(&w.0, "keep.txt", "current");
    assert_eq!(repo.create_auto_snapshot("none").unwrap(), None);
    repo.rollback_with_autosave(id).unwrap();
    assert_eq!(read(&w.0, "keep.txt"), "current");
    assert!(blob(&repo, SHARED).exists());
}

/// A `Repo` that checked files before data deletion must not reference the deleted data.
#[test]
fn cached_repo_saves_removed_data_again() {
    let w = Workdir::new("cache");
    let cached = awaiting_project(&w.0); // Creating the first snapshot fills the hash cache.
    let other = Repo::open(&w.0).unwrap();
    confirm(&other, &["_backup"]);
    other.set_excluded(&[]).unwrap();

    let id = cached.create_auto_snapshot("included").unwrap().unwrap();
    for (path, hash) in &cached.snapshots.load(id).unwrap().files {
        assert!(cached.objects.verify(hash).is_ok(), "{path}");
    }
}

#[test]
fn missing_originals_need_separate_consent() {
    let w = Workdir::new("missing");
    let repo = awaiting_project(&w.0);
    fs::remove_file(w.0.join("_backup/big.zip")).unwrap();
    let listed = repo.list_backup_files().unwrap();
    let big = listed.iter().find(|f| f.path == "_backup/big.zip").unwrap();
    assert_eq!((big.missing, big.size as usize), (true, BIG.len()));

    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    assert_eq!(plan.missing_originals, vec!["_backup/big.zip"]);
    assert!(repo.confirm_baseline(&plan, false).is_err());
    assert!(blob(&repo, BIG).exists());
    assert!(repo.policy().unwrap().awaiting_baseline);

    repo.confirm_baseline(&plan, true).unwrap();
    assert!(!blob(&repo, BIG).exists());
}

/// If the original disappeared after the check, confirmation is required again regardless of prior consent.
#[test]
fn outdated_approval_changes_nothing() {
    let w = Workdir::new("outdated");
    let repo = awaiting_project(&w.0);
    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    fs::remove_file(w.0.join("_backup/big.zip")).unwrap();
    assert!(repo.confirm_baseline(&plan, true).is_err());
    assert!(blob(&repo, BIG).exists());
    assert_eq!(repo.snapshots.load(1).unwrap().files.len(), 5);
    assert_eq!(repo.policy().unwrap().excluded, BTreeSet::new());
    assert!(repo.policy().unwrap().awaiting_baseline);
}

#[test]
fn damaged_remaining_data_blocks_cleanup() {
    let w = Workdir::new("damaged");
    let repo = awaiting_project(&w.0);
    fs::write(blob(&repo, "main v1"), "MAIN V1").unwrap();
    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    let error = format!("{:#}", repo.confirm_baseline(&plan, true).unwrap_err());
    assert!(error.contains("src/main.txt"), "{error}");
    assert!(blob(&repo, BIG).exists());
    assert!(repo.policy().unwrap().awaiting_baseline);
}

/// Data is not deleted if snapshot 2 or later or an unidentified file exists.
#[test]
fn cleanup_runs_only_when_first_snapshot_is_alone() {
    for case in ["second", "orphan-bak"] {
        let w = Workdir::new(case);
        let repo = awaiting_project(&w.0);
        if case == "second" {
            write(&w.0, "src/main.txt", "main v2");
            repo.rollback_with_autosave(1).unwrap(); // The automatic save before restore creates snapshot 2.
            assert_eq!(repo.snapshots.list().unwrap(), vec![1, 2]);
        } else {
            let dir = repo.storage_root().join("snapshots");
            fs::copy(dir.join("00000001.json"), dir.join("00000002.json.bak")).unwrap();
        }
        let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
        assert_eq!((plan.snapshot_id, plan.removed_files, plan.freed_bytes), (None, 0, 0));
        repo.confirm_baseline(&plan, false).unwrap();
        assert!(blob(&repo, BIG).exists(), "{case}");
        assert!(repo.snapshots.load(1).unwrap().files.contains_key("_backup/big.zip"));
        assert!(!repo.policy().unwrap().awaiting_baseline);
        assert!(repo.policy().unwrap().filter().matches("_backup/big.zip"));
    }
}

#[test]
fn generated_files_in_first_snapshot_are_cleaned_up() {
    let w = Workdir::new("generated");
    let repo = awaiting_project(&w.0);
    let mut first = repo.snapshots.load(1).unwrap();
    let hash = repo.objects.save(b"old build").unwrap();
    first.files.insert("web/.next/cache.bin".into(), hash);
    repo.snapshots.save(&first).unwrap();

    let listed = repo.list_backup_files().unwrap();
    assert!(listed.iter().all(|f| !f.path.contains(".next")));
    let plan = repo.plan_baseline(&[]).unwrap();
    assert_eq!((plan.removed_files, plan.generated_files), (1, 1));
    assert_eq!(plan.generated_folders.into_iter().collect::<Vec<_>>(), vec![("web/.next".to_string(), 1)]);
    assert!(plan.missing_originals.is_empty());
    confirm(&repo, &[]);
    assert!(!blob(&repo, "old build").exists());
}

#[cfg(windows)]
#[test]
fn locked_data_is_reported_as_warning() {
    use std::os::windows::fs::OpenOptionsExt;

    let w = Workdir::new("locked");
    let repo = awaiting_project(&w.0);
    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(blob(&repo, BIG))
        .unwrap();
    let outcome = repo.confirm_baseline(&plan, false).unwrap();
    assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
    assert_eq!(outcome.freed_bytes as usize, BIG.len() + SHARED.len());
    assert!(!repo.policy().unwrap().awaiting_baseline);
    drop(held);
}

#[test]
fn excluded_paths_are_normalized_and_validated() {
    let list = paths(&["a\\b", "A", "a/b/c", "x/y", "x/y/z.txt", "xy"]);
    let expected: BTreeSet<String> = paths(&["A", "x/y", "xy"]).into_iter().collect();
    assert_eq!(normalize_excluded(&list).unwrap(), expected);
    for bad in ["", ".", "..", "a/../b", "/a", "C:\\a", "a.txt:stream"] {
        assert!(normalize_excluded(&paths(&[bad])).is_err(), "{bad:?}");
    }
}

#[test]
fn damaged_policy_stops_backup_instead_of_saving_everything() {
    let w = Workdir::new("policy");
    let repo = awaiting_project(&w.0);
    confirm(&repo, &["_backup"]);
    write(&w.0, "src/main.txt", "main v2");
    fs::write(BackupPolicy::path_in(repo.storage_root()), "{").unwrap();
    assert!(repo.create_auto_snapshot("auto").is_err());
    assert!(repo.create_snapshot("manual").is_err());
    assert!(repo.rollback_with_autosave(1).is_err());
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);
    assert_eq!(read(&w.0, "src/main.txt"), "main v2");
}

#[test]
fn fresh_start_keeps_exclusions_and_disaster_restore_includes_saved_files() {
    let w = Workdir::new("central");
    let (project, old, new) = (w.dir("project"), w.dir("old"), w.dir("new"));
    write(&project, "a.txt", "a");
    write(&project, "data/big.bin", BIG);
    let repo = Repo::init_central(&project, &old, "p").unwrap();
    repo.create_snapshot("first").unwrap();
    repo.set_excluded(&paths(&["data"])).unwrap();

    // Files saved before being excluded are recovered in disaster recovery.
    let id = ProjectLink::load(&project).unwrap().unwrap().project_id;
    let dest = w.dir("dest");
    Repo::restore_from_central(&old, &id, &dest).unwrap();
    assert_eq!(read(&dest, "data/big.bin"), BIG);

    let fresh = Repo::restart_in_central(&project, &new, "p", "first").unwrap();
    let policy = fresh.policy().unwrap();
    assert!(!policy.awaiting_baseline);
    assert!(policy.filter().matches("data/big.bin"));
    assert_eq!(
        fresh.snapshots.load(1).unwrap().files.keys().collect::<Vec<_>>(),
        vec!["a.txt"]
    );
    assert_eq!(read(&project, "data/big.bin"), BIG);

    // If the existing settings cannot be read, start as unconfirmed.
    drop(fresh);
    fs::remove_dir_all(&new).unwrap();
    let newer = w.dir("newer");
    let fresh = Repo::restart_in_central(&project, &newer, "p", "first").unwrap();
    assert!(fresh.policy().unwrap().awaiting_baseline);
}

/// Exceptions inside an excluded folder: the deepest rule wins, and entries with the same result are cleaned up.
#[test]
fn exceptions_inside_excluded_folders() {
    use foldersvn::policy::PathFilter;
    let rules = paths(&["_backup", "|_backup/keys", "_backup/keys/old"]);
    let filter = PathFilter::new(&rules);
    assert!(filter.matches("_backup/big.zip"));
    assert!(filter.matches("_backup/new/x.txt"));
    assert!(!filter.matches("_BACKUP/Keys/k.pem"));
    assert!(filter.matches("_backup/keys/old/k.pem"));
    // A folder containing exceptions must be opened, so the folder itself is not excluded.
    assert!(!filter.matches("_backup"));
    assert!(!filter.matches("_backup/keys"));
    assert!(!filter.matches("src/main.txt"));

    let list = paths(&["_backup", "|_backup/keys", "|src", "|_backup/keys/a", "x", "|x", "_backup/keys/old"]);
    let expected: BTreeSet<String> =
        paths(&["_backup", "|_backup/keys", "_backup/keys/old", "x"]).into_iter().collect();
    assert_eq!(normalize_excluded(&list).unwrap(), expected);
    for bad in ["|", "|..", r"|C:\a", "a|b"] {
        assert!(normalize_excluded(&paths(&[bad])).is_err(), "{bad:?}");
    }
}

/// Only exceptions are backed up, new items in excluded folders stay excluded, and rollback changes only the same scope.
#[test]
fn exception_is_backed_up_and_rolled_back() {
    let w = Workdir::new("exception");
    write(&w.0, "_backup/keys/k.pem", "key v1");
    let repo = awaiting_project(&w.0);
    let plan = repo.plan_baseline(&paths(&["_backup", "|_backup/keys"])).unwrap();
    assert_eq!(plan.removed_files, 2);
    repo.confirm_baseline(&plan, false).unwrap();
    let first = repo.snapshots.load(1).unwrap();
    assert!(first.files.contains_key("_backup/keys/k.pem"));
    assert!(!first.files.keys().any(|p| p.starts_with("_backup/") && !p.starts_with("_backup/keys/")));

    write(&w.0, "_backup/keys/k.pem", "key v2");
    write(&w.0, "_backup/new/x.txt", "new");
    write(&w.0, "_backup/big.zip", "changed");
    let id = repo.create_auto_snapshot("second").unwrap().unwrap();
    let second = repo.snapshots.load(id).unwrap();
    assert!(second.files.contains_key("_backup/keys/k.pem"));
    assert!(!second.files.contains_key("_backup/new/x.txt"));

    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(read(&w.0, "_backup/keys/k.pem"), "key v1");
    assert_eq!(read(&w.0, "_backup/big.zip"), "changed");
    assert_eq!(read(&w.0, "_backup/new/x.txt"), "new");
}
