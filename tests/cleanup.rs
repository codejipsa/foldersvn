// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for snapshot deletion, unused data cleanup, `latest` on/off and list compression. Uses only temporary folders.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::assemble::Archive;
use foldersvn::policy::BackupPolicy;
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-cleanup-{name}-{}", std::process::id()));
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

fn tree(root: &Path) -> Tree {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if rel == ".foldersvn" {
                continue;
            }
            if path.is_dir() {
                out.insert(format!("{rel}/"), Vec::new());
                dirs.push(path);
            } else {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    out
}

fn manifest(repo: &Repo, id: u64) -> [PathBuf; 2] {
    let dir = repo.storage_root().join("snapshots");
    [
        dir.join(format!("{id:08}.json")),
        dir.join(format!("{id:08}.json.bak")),
    ]
}

fn damage(repo: &Repo, id: u64) {
    for path in manifest(repo, id) {
        fs::write(path, "damaged").unwrap();
    }
}

fn blob(repo: &Repo, id: u64, rel: &str) -> PathBuf {
    let hash = repo.snapshots.load(id).unwrap().files[rel].clone();
    repo.storage_root().join("objects").join(&hash[..2]).join(&hash[2..])
}

/// Checks that stored data exactly matches the data used by the remaining snapshots.
fn assert_no_garbage(repo: &Repo) {
    let mut used = BTreeSet::new();
    for id in repo.snapshots.list().unwrap() {
        used.extend(repo.snapshots.load(id).unwrap().files.into_values());
    }
    let stored: BTreeSet<_> = tree(&repo.storage_root().join("objects"))
        .into_keys()
        .filter(|name| !name.ends_with('/'))
        .map(|name| name.replace('/', ""))
        .collect();
    assert_eq!(stored, used);
}

fn assert_restorable(repo: &Repo, w: &Workdir, label: &str, states: &BTreeMap<u64, Tree>) {
    let store = Archive::open(repo.storage_root()).unwrap();
    for id in repo.snapshots.list().unwrap() {
        let dest = w.0.join(format!("{label}-{id}"));
        let plan = store.plan_assembly(id).unwrap();
        store.assemble(&plan, &dest, false, &[]).unwrap();
        assert_eq!(tree(&dest), states[&id], "{label} #{id}");
        fs::remove_dir_all(dest).unwrap();
    }
}

/// Changes one file per snapshot, plus a file that reverts to earlier content and one that disappears.
fn history(project: &Path, count: u64) -> (Repo, BTreeMap<u64, Tree>) {
    write(project, "same.txt", "same");
    let repo = Repo::init(project).unwrap();
    let mut states = BTreeMap::new();
    for n in 1..=count {
        write(project, "each.txt", &format!("v{n}"));
        write(project, "repeat.txt", &format!("r{}", n % 3));
        write(project, &format!("dir{n}/once.txt"), &format!("once {n}"));
        if n > 2 {
            fs::remove_dir_all(project.join(format!("dir{}", n - 2))).unwrap();
        }
        assert_eq!(repo.create_snapshot("s").unwrap(), n);
        states.insert(n, tree(project));
    }
    (repo, states)
}

fn delete(repo: &Repo, ids: &[u64]) -> foldersvn::cleanup::DeleteOutcome {
    let plan = repo.plan_delete(ids).unwrap();
    let outcome = repo.delete_snapshots(&plan, true).unwrap();
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(outcome.deleted, ids);
    assert_eq!(outcome.freed_bytes, plan.freed_bytes);
    outcome
}

#[test]
fn remaining_snapshots_stay_restorable_after_deleting_first_and_middle() {
    let w = Workdir::new("restorable");
    let project = w.dir("project");
    let (repo, states) = history(&project, 12);
    let before = tree(&project);
    let usage = repo.storage_usage().unwrap();

    let plan = repo.plan_delete(&[1]).unwrap();
    assert_eq!((plan.base_id, plan.latest_id), (2, 12));
    assert_eq!(repo.storage_usage().unwrap(), usage);
    let mut freed = delete(&repo, &[1]).freed_bytes;
    assert_eq!(repo.compare_snapshots(2, None).unwrap().base_id, None);
    assert_restorable(&repo, &w, "first", &states);
    assert_no_garbage(&repo);

    for ids in [&[5][..], &[2, 3, 7, 11], &[4, 6, 8, 9, 10]] {
        freed += delete(&repo, ids).freed_bytes;
        assert_restorable(&repo, &w, "middle", &states);
        assert_no_garbage(&repo);
    }
    assert_eq!(repo.snapshots.list().unwrap(), [12]);
    assert_eq!(tree(&project), before);
    let after = repo.storage_usage().unwrap();
    assert_eq!(usage.objects + usage.snapshots - freed, after.objects + after.snapshots);
    assert_eq!(repo.create_auto_snapshot("same").unwrap(), None);
}

#[test]
fn deleted_numbers_are_never_reused() {
    let w = Workdir::new("numbers");
    let (repo, _) = history(&w.0, 4);
    delete(&repo, &[1, 2]);
    write(&w.0, "each.txt", "v5");
    assert_eq!(repo.create_snapshot("s").unwrap(), 5);

    // If the recorded number is larger than what the remaining list implies, the next number after it is used.
    for id in [4, 5] {
        for path in manifest(&repo, id) {
            fs::remove_file(path).unwrap();
        }
    }
    let mut policy = repo.policy().unwrap();
    assert_eq!(policy.last_snapshot_id, 4);
    policy.last_snapshot_id = 9;
    policy.save(repo.storage_root()).unwrap();
    assert_eq!(Repo::open(&w.0).unwrap().create_snapshot("s").unwrap(), 10);
    // A new storage folder starts at 1.
    assert_eq!(Repo::carried_policy(&w.0).last_snapshot_id, 0);
}

#[test]
fn latest_and_unconfirmed_snapshots_cannot_be_deleted() {
    let w = Workdir::new("protected");
    let (repo, _) = history(&w.0, 3);
    let before = tree(repo.storage_root());
    for ids in [&[3][..], &[1, 2, 3], &[99]] {
        assert!(repo.plan_delete(ids).is_err(), "{ids:?}");
    }
    let plan = repo.plan_delete(&[1]).unwrap();
    let mut policy = repo.policy().unwrap();
    policy.awaiting_baseline = true;
    policy.save(repo.storage_root()).unwrap();
    assert!(repo.plan_delete(&[1]).is_err());
    assert!(repo.delete_snapshots(&plan, true).is_err());
    BackupPolicy::default().save(repo.storage_root()).unwrap();

    // The latest snapshot cannot be deleted even if the plan from the UI is altered.
    let mut forged = plan.clone();
    forged.ids = BTreeSet::from([3]);
    assert!(repo.delete_snapshots(&forged, true).is_err());
    let after = tree(repo.storage_root());
    let data = |t: &Tree| -> Tree {
        t.clone().into_iter().filter(|(k, _)| k.starts_with("objects") || k.starts_with("snap")).collect()
    };
    assert_eq!(data(&after), data(&before));

    // If the latest snapshot is corrupted, the previous intact snapshot is protected.
    damage(&repo, 3);
    for ids in [&[2][..], &[3], &[1, 2]] {
        assert!(repo.plan_delete(ids).is_err(), "{ids:?}");
    }
    write(&w.0, "each.txt", "new");
    assert_eq!(repo.create_auto_snapshot("s").unwrap(), Some(4));
    delete(&repo, &[1, 2, 3]);
    assert_no_garbage(&repo);
}

#[test]
fn data_is_kept_while_a_damaged_snapshot_remains() {
    let w = Workdir::new("blocked");
    let (repo, _) = history(&w.0, 4);
    damage(&repo, 2);
    let objects = repo.storage_root().join("objects");
    let before = tree(&objects);

    let plan = repo.plan_delete(&[1]).unwrap();
    assert_eq!((plan.blocked_by.clone(), plan.base_id), (vec![2], 3));
    let outcome = repo.delete_snapshots(&plan, true).unwrap();
    assert_eq!((outcome.deleted, outcome.warnings.len()), (vec![1], 1));
    assert_eq!(outcome.freed_bytes, plan.freed_bytes);
    assert_eq!(tree(&objects), before);

    // Deleting the corrupted snapshot too also cleans up data kept earlier.
    delete(&repo, &[2]);
    assert!(tree(&objects).len() < before.len());
    assert_no_garbage(&repo);
}

/// If the list cannot be read, the data in use is unknown, so nothing is deleted.
#[cfg(windows)]
#[test]
fn locked_manifests_never_cause_data_loss() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = Workdir::new("locked");
    let project = w.dir("project");
    let (repo, states) = history(&project, 4);
    let plan = repo.plan_delete(&[1]).unwrap();
    let objects = repo.storage_root().join("objects");
    let before = tree(&objects);
    let lock = |path: &PathBuf, share| {
        fs::OpenOptions::new().read(true).share_mode(share).open(path).unwrap()
    };

    let locks = manifest(&repo, 3).map(|path| lock(&path, 0));
    assert!(repo.plan_delete(&[1]).is_err());
    assert!(repo.delete_snapshots(&plan, true).is_err());
    assert_eq!(repo.snapshots.list().unwrap(), [1, 2, 3, 4]);
    drop(locks);

    // If only the main file is deleted and the copy is not, the snapshot remains, and so does its data.
    let read_only = lock(&manifest(&repo, 1)[1], 1);
    let outcome = repo.delete_snapshots(&plan, true).unwrap();
    assert_eq!((outcome.deleted.len(), outcome.warnings.len()), (0, 1));
    drop(read_only);
    assert_eq!(tree(&objects), before);
    assert_restorable(&repo, &w, "partial", &states);

    delete(&repo, &[1]);
    assert_restorable(&repo, &w, "retried", &states);
    assert_no_garbage(&repo);
}

#[test]
fn losing_files_requires_consent_for_exactly_those_files() {
    let w = Workdir::new("consent");
    let root = &w.0;
    write(root, "kept.txt", "kept");
    write(root, "gone.txt", "only in #1");
    write(root, "moved.txt", "moved content");
    write(root, "edited.txt", "v1");
    write(root, "excluded.txt", "original still exists");
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::remove_file(root.join("gone.txt")).unwrap();
    fs::rename(root.join("moved.txt"), root.join("renamed.txt")).unwrap();
    write(root, "edited.txt", "v2");
    repo.set_excluded(&["excluded.txt".into()]).unwrap();
    repo.create_snapshot("2").unwrap();

    // Files remaining under another name with the same content, or present in later snapshots or the original, are not lost.
    let plan = repo.plan_delete(&[1]).unwrap();
    assert_eq!(plan.lost_files, ["gone.txt"]);
    assert!(repo.delete_snapshots(&plan, false).is_err());

    // If the original also disappears after the check, some files would newly be lost, so it is refused.
    fs::remove_file(root.join("excluded.txt")).unwrap();
    assert!(repo.delete_snapshots(&plan, true).is_err());
    assert_eq!(repo.snapshots.list().unwrap(), [1, 2]);

    // A new snapshot after the check only increases the data to keep, so it proceeds.
    let plan = repo.plan_delete(&[1]).unwrap();
    assert_eq!(plan.lost_files, ["excluded.txt", "gone.txt"]);
    write(root, "gone.txt", "only in #1");
    repo.create_snapshot("3").unwrap();
    repo.delete_snapshots(&plan, true).unwrap();
    assert!(blob(&repo, 3, "gone.txt").exists());
    assert_no_garbage(&repo);
}

#[test]
fn damaged_latest_data_requires_consent() {
    let w = Workdir::new("latest-data");
    let (repo, _) = history(&w.0, 3);
    fs::write(blob(&repo, 3, "same.txt"), "SAME").unwrap();
    let plan = repo.plan_delete(&[1]).unwrap();
    assert_eq!(plan.damaged, ["same.txt"]);
    assert!(repo.delete_snapshots(&plan, false).is_err());
    assert_eq!(repo.snapshots.list().unwrap(), [1, 2, 3]);
}

#[test]
fn only_files_made_by_the_store_are_cleaned() {
    let w = Workdir::new("orphans");
    let (repo, _) = history(&w.0, 2);
    let objects = repo.storage_root().join("objects");
    let orphan = format!("ab/{}", "c".repeat(62));
    write(&objects, &orphan, "orphan");
    write(&objects, &format!("{orphan}.tmp"), "partial");
    let foreign = ["notes.txt", "ab/readme.txt", "backup/data.bin", "AB2/x"];
    for name in foreign {
        write(&objects, name, "mine");
    }

    let plan = repo.plan_delete(&[]).unwrap();
    assert_eq!(plan.freed_bytes, 6 + 7);
    assert!(repo.delete_snapshots(&plan, false).unwrap().warnings.is_empty());
    assert!(!objects.join(&orphan).exists());
    assert!(!objects.join(format!("{orphan}.tmp")).exists());
    for name in foreign {
        assert!(objects.join(name).exists(), "{name}");
        fs::remove_file(objects.join(name)).unwrap();
    }
    assert_no_garbage(&repo);
}

/// If a long-open repository's cache points to deleted data, a new snapshot cannot be restored.
#[test]
fn open_repositories_save_deleted_content_again() {
    let w = Workdir::new("cache");
    let project = w.dir("project");
    write(&project, "a.txt", "old");
    let watching = Repo::init(&project).unwrap();
    watching.create_snapshot("1").unwrap();
    let mtime = fs::metadata(project.join("a.txt")).unwrap().modified().unwrap();
    let other = Repo::open(&project).unwrap();
    write(&project, "a.txt", "new");
    other.create_snapshot("2").unwrap();
    delete(&other, &[1]);

    // Revert size and modification time to match the first snapshot as well.
    write(&project, "a.txt", "old");
    let file = fs::File::options().write(true).open(project.join("a.txt")).unwrap();
    file.set_modified(mtime).unwrap();
    drop(file);
    assert_eq!(watching.create_auto_snapshot("3").unwrap(), Some(3));
    let states = BTreeMap::from([
        (2, Tree::from([("a.txt".into(), b"new".to_vec())])),
        (3, Tree::from([("a.txt".into(), b"old".to_vec())])),
    ]);
    assert_restorable(&watching, &w, "cache", &states);
}

#[test]
fn undo_history_stops_at_deleted_snapshots() {
    let w = Workdir::new("undo");
    let root = &w.0;
    let (repo, _) = history(root, 3);
    repo.rollback_with_autosave(1).unwrap(); // Undo needs #3.
    repo.create_snapshot_if_changed("rolled back").unwrap(); // #4
    repo.rollback_with_autosave(2).unwrap(); // Undo needs #4.
    repo.create_snapshot_if_changed("rolled back").unwrap(); // #5
    let each = || fs::read_to_string(root.join("each.txt")).unwrap();
    assert_eq!(each(), "v2");

    let plan = repo.plan_delete(&[1]).unwrap();
    assert_eq!(plan.lost_undo_steps, 1);
    repo.delete_snapshots(&plan, true).unwrap();
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(each(), "v1");
    assert!(!repo.restore_status().unwrap().can_undo);
    assert!(repo.undo_restore().unwrap().is_none());

    // Deleting a snapshot needed for redo makes redo impossible.
    assert!(repo.restore_status().unwrap().can_redo);
    repo.create_snapshot_if_changed("undone").unwrap();
    assert_eq!(repo.plan_delete(&[2]).unwrap().lost_undo_steps, 1);
    delete(&repo, &[2]);
    assert!(!repo.restore_status().unwrap().can_redo);
    assert!(repo.redo_restore().unwrap().is_none());
}

#[test]
fn every_snapshot_is_restorable_without_latest_copy() {
    let w = Workdir::new("mirror");
    let project = w.dir("project");
    let (repo, mut states) = history(&project, 3);
    let latest = repo.storage_root().join("latest");
    let size = repo.storage_usage().unwrap().mirror;
    assert!(size > 0);
    assert_eq!(repo.set_mirror_enabled(false).unwrap(), size);
    assert!(!latest.exists());
    assert_restorable(&repo, &w, "off", &states);

    write(&project, "each.txt", "v4");
    assert_eq!(repo.create_auto_snapshot("s").unwrap(), Some(4));
    states.insert(4, tree(&project));
    repo.rollback_with_autosave(1).unwrap();
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(tree(&project), states[&4]);
    let usage = repo.storage_usage().unwrap();
    assert_eq!((latest.exists(), usage.mirror, usage.mirror_enabled), (false, 0, false));
    assert_eq!(repo.set_mirror_enabled(false).unwrap(), 0);

    // The state right before undo is the latest snapshot, so the undone state is saved as a new snapshot.
    let newest = repo.create_auto_snapshot("undone").unwrap().unwrap();
    states.insert(newest, tree(&project));
    repo.set_mirror_enabled(true).unwrap();
    let mut expected = states[&newest].clone();
    let mut copied = tree(&latest);
    for files in [&mut expected, &mut copied] {
        files.retain(|name, _| !name.ends_with('/'));
    }
    assert_eq!(copied, expected);
}

#[test]
fn turning_off_latest_never_removes_the_only_good_copy() {
    let w = Workdir::new("mirror-repair");
    let (repo, _) = history(&w.0, 2);
    let latest = repo.storage_root().join("latest");
    let target = blob(&repo, 2, "same.txt");
    fs::write(&target, "SAME").unwrap();
    repo.set_mirror_enabled(false).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"same");
    assert!(!latest.exists());

    repo.set_mirror_enabled(true).unwrap();
    damage(&repo, 2);
    let before = tree(&latest);
    assert!(repo.set_mirror_enabled(false).is_err());
    assert_eq!(tree(&latest), before);
    assert!(repo.storage_usage().unwrap().mirror_enabled);
}

#[test]
fn manifests_are_compressed_and_old_ones_still_load() {
    let w = Workdir::new("compress");
    for n in 0..300 {
        write(&w.0, &format!("src/module{}/file{n}.txt", n % 10), &n.to_string());
    }
    let repo = Repo::init(&w.0).unwrap();
    repo.create_snapshot("1").unwrap();
    let [path, bak] = manifest(&repo, 1);
    let packed = fs::read(&path).unwrap();
    assert_eq!(packed, fs::read(&bak).unwrap());

    // Older uncompressed format. Not rewritten on read.
    let mut json = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&packed[..]), &mut json)
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    assert!(packed.len() * 2 < pretty.len(), "{} / {}", packed.len(), pretty.len());
    fs::write(&path, &pretty).unwrap();
    fs::remove_file(&bak).unwrap();
    let snap = repo.snapshots.load(1).unwrap();
    assert_eq!((snap.files.len(), snap.note.as_str()), (300, "1"));
    assert_eq!(fs::read_to_string(&path).unwrap(), pretty);

    // A compressed list that is partially left or altered is treated as corruption, not a transient error.
    repo.snapshots.save(&snap).unwrap();
    for broken in [packed[..packed.len() / 2].to_vec(), packed[..2].to_vec(), {
        let mut bytes = packed.clone();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xff;
        bytes
    }] {
        fs::write(&path, &broken).unwrap();
        assert_eq!(repo.snapshots.load(1).unwrap().files.len(), 300);
        fs::write(&path, &broken).unwrap();
        fs::write(&bak, &broken).unwrap();
        let loaded = repo.snapshots.try_load(1).unwrap();
        assert!(matches!(loaded, foldersvn::metadata::Loaded::Damaged(_)));
        repo.snapshots.save(&snap).unwrap();
    }
}

/// Deletion must wait while another process is using the storage.
#[test]
fn deletion_waits_for_other_processes() {
    use std::time::Duration;
    let w = Workdir::new("process-lock");
    let (repo, _) = history(&w.0, 3);
    let plan = repo.plan_delete(&[1]).unwrap();
    // A lock on a separately opened file behaves exactly like another process's lock.
    let lock = fs::File::options()
        .write(true)
        .open(repo.storage_root().join("storage.lock"))
        .unwrap();
    lock.lock().unwrap();

    let (sender, done) = std::sync::mpsc::channel();
    let root = w.0.clone();
    let thread = std::thread::spawn(move || {
        Repo::open(&root).unwrap().delete_snapshots(&plan, true).unwrap();
        sender.send(()).unwrap();
    });
    assert!(done.recv_timeout(Duration::from_millis(500)).is_err());
    assert_eq!(repo.snapshots.list().unwrap(), [1, 2, 3]);
    lock.unlock().unwrap();
    done.recv_timeout(Duration::from_secs(10)).unwrap();
    thread.join().unwrap();
    assert_eq!(repo.snapshots.list().unwrap(), [2, 3]);
}
