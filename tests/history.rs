// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for damaged snapshots, snapshot comparison, per-file and full rollback, empty folders and assembly. Uses temporary folders only.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use foldersvn::assemble::Archive;
use foldersvn::central::ProjectLink;
use foldersvn::compare::ChangeKind;
use foldersvn::guard::GuardList;
use foldersvn::metadata::{Loaded, Snapshot};
use foldersvn::progress::{self, Phase};
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-history-{name}-{}", std::process::id()));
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

/// Reads all file contents and folders (None). The storage folder is skipped.
fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if rel == ".foldersvn" || rel == ".foldersvn-link" {
                continue;
            }
            if path.is_dir() {
                out.insert(rel, None);
                visit(root, &path, out);
            } else {
                out.insert(rel, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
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

fn archive(repo: &Repo) -> Archive {
    Archive::open(repo.storage_root()).unwrap()
}

/// Creates `count` snapshots, changing a.txt each time.
fn revisions(root: &Path, count: u64) -> Repo {
    write(root, "same.txt", "same");
    let repo = Repo::init(root).unwrap();
    for n in 1..=count {
        write(root, "a.txt", &format!("a v{n}"));
        assert_eq!(repo.create_snapshot("s").unwrap(), n);
    }
    repo
}

#[test]
fn damaged_middle_snapshot_does_not_affect_others() {
    let w = Workdir::new("middle");
    let (project, dest) = (w.dir("project"), w.dir("dest"));
    let repo = revisions(&project, 3);
    damage(&repo, 2);

    assert_eq!(repo.snapshots.list().unwrap(), [1, 2, 3]);
    assert!(matches!(repo.snapshots.try_load(2).unwrap(), Loaded::Damaged(_)));
    // If the previous snapshot is damaged, compare with an older intact one.
    let compared = repo.compare_snapshots(3, None).unwrap();
    assert_eq!(compared.base_id, Some(1));
    assert_eq!(compared.changes.len(), 1);

    let store = archive(&repo);
    store.assemble(&store.plan_assembly(3).unwrap(), &dest, false, &[]).unwrap();
    assert_eq!(tree(&dest), tree(&project));
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "a v1");
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "a v3");
}

#[test]
fn damaged_latest_snapshot_does_not_stop_backup_or_restore() {
    let w = Workdir::new("latest");
    let (project, central) = (w.dir("project"), w.dir("central"));
    let repo = Repo::init_central(&project, &central, "p").unwrap();
    for n in 1..=3 {
        write(&project, "a.txt", &format!("a v{n}"));
        repo.create_snapshot("s").unwrap();
    }
    damage(&repo, 3);
    let id = ProjectLink::load(&project).unwrap().unwrap().project_id;
    let dest = w.0.join("dest");
    Repo::restore_from_central(&central, &id, &dest).unwrap();
    assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "a v2");

    // Damaged numbers are not reused and damaged files are not overwritten.
    let repo = Repo::open(&project).unwrap();
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), Some(4));
    let snap = repo.snapshots.load(4).unwrap();
    assert_eq!((snap.parent, snap.changes.modified), (Some(2), vec!["a.txt".into()]));
    assert_eq!(fs::read_to_string(&manifest(&repo, 3)[0]).unwrap(), "damaged");
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), None);

    damage(&repo, 4);
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "a v1");
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "a v3");
}

#[test]
fn all_snapshots_damaged() {
    let w = Workdir::new("all");
    let (project, central) = (w.dir("project"), w.dir("central"));
    write(&project, "a.txt", "a");
    let repo = Repo::init_central(&project, &central, "p").unwrap();
    repo.begin_baseline().unwrap();
    assert_eq!(repo.create_auto_snapshot("first").unwrap(), Some(1));
    write(&project, "a.txt", "changed");
    assert_eq!(repo.create_auto_snapshot("waiting").unwrap(), None);
    damage(&repo, 1);

    // Must not create an empty folder and finish as if the restore succeeded.
    let id = ProjectLink::load(&project).unwrap().unwrap().project_id;
    let dest = w.0.join("dest");
    assert!(Repo::restore_from_central(&central, &id, &dest).is_err());
    assert!(!dest.exists());
    assert!(repo.resync_latest_mirror().is_err());
    assert!(repo.storage_root().join("latest/a.txt").exists());

    // Even before confirmation, the current state is saved if no snapshot is usable.
    assert_eq!(repo.create_auto_snapshot("again").unwrap(), Some(2));
    assert_eq!(repo.create_auto_snapshot("waiting").unwrap(), None);
}

#[test]
fn bak_only_snapshot_is_listed_and_restored() {
    let w = Workdir::new("bak-only");
    let repo = revisions(&w.0, 2);
    fs::remove_file(&manifest(&repo, 2)[0]).unwrap();
    assert_eq!(repo.snapshots.list().unwrap(), [1, 2]);
    assert_eq!(repo.snapshots.latest().unwrap().unwrap().id, 2);
    assert!(manifest(&repo, 2)[0].exists());

    // Content from another snapshot is treated as damage.
    for (from, to) in manifest(&repo, 1).iter().zip(manifest(&repo, 2)) {
        fs::copy(from, to).unwrap();
    }
    assert!(matches!(repo.snapshots.try_load(2).unwrap(), Loaded::Damaged(_)));
}

/// Treating locked files as damaged would create needless snapshots.
#[cfg(windows)]
#[test]
fn locked_manifest_is_an_error_not_damage() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = Workdir::new("locked");
    let repo = revisions(&w.0, 2);
    write(&w.0, "a.txt", "new");
    let locks = manifest(&repo, 2)
        .map(|path| fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap());
    assert!(repo.snapshots.try_load(2).is_err());
    assert!(repo.create_auto_snapshot("auto").is_err());
    assert!(repo.rollback_with_autosave(1).is_err());
    assert_eq!(fs::read_to_string(w.0.join("a.txt")).unwrap(), "new");
    assert_eq!(repo.snapshots.list().unwrap(), [1, 2]);
    drop(locks);
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), Some(3));
    assert_eq!(repo.snapshots.load(3).unwrap().parent, Some(2));
}

/// Re-serializing an existing snapshot without folder records must not change its checksum.
#[test]
fn new_fields_are_not_written_when_unused() {
    let json = serde_json::to_string(&Snapshot::new(1, None, "old")).unwrap();
    assert!(!json.contains("folders") && !json.contains("excluded"), "{json}");
}

#[test]
fn comparison_matches_actual_changes() {
    let w = Workdir::new("compare");
    let root = &w.0;
    write(root, "keep.txt", "keep");
    write(root, "edit.txt", "1");
    write(root, "old/gone.txt", "12345");
    fs::create_dir_all(root.join("empty")).unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    write(root, "edit.txt", "123");
    write(root, "new/a.txt", "1234");
    write(root, "new/copy.txt", "1234");
    write(root, "new/keep.txt", "keep");
    fs::remove_dir_all(root.join("old")).unwrap();
    fs::remove_dir(root.join("empty")).unwrap();
    fs::create_dir_all(root.join("blank/deep")).unwrap();
    repo.create_snapshot("2").unwrap();
    write(root, "edit.txt", "1");
    repo.create_snapshot("3").unwrap();

    use ChangeKind::*;
    let rows = |id, base| -> Vec<_> {
        let found = repo.compare_snapshots(id, base).unwrap();
        found
            .changes
            .into_iter()
            .map(|c| (c.path, c.kind, c.is_folder, c.before_size, c.after_size))
            .collect()
    };
    let row = |path: &str, kind, folder, before, after| (path.to_string(), kind, folder, before, after);
    let mut expected = vec![
        row("blank", Created, true, None, None),
        row("blank/deep", Created, true, None, None),
        row("edit.txt", Modified, false, Some(1), Some(3)),
        row("empty", Deleted, true, None, None),
        row("new", Created, true, None, None),
        row("new/a.txt", Created, false, None, Some(4)),
        row("new/copy.txt", Created, false, None, Some(4)),
        row("new/keep.txt", Created, false, None, Some(4)),
        row("old", Deleted, true, None, None),
        row("old/gone.txt", Deleted, false, Some(5), None),
    ];
    assert_eq!(rows(2, None), expected);
    // Identical content is counted once, and content already present (keep) is not counted.
    assert_eq!(repo.compare_snapshots(2, None).unwrap().new_bytes, 3 + 4);

    assert_eq!(rows(3, None), [row("edit.txt", Modified, false, Some(3), Some(1))]);
    expected.retain(|r| r.0 != "edit.txt");
    assert_eq!(rows(3, Some(1)), expected);
    assert_eq!(repo.compare_snapshots(1, None).unwrap().base_id, None);
    assert!(repo.compare_snapshots(2, Some(2)).is_err());
    assert!(repo.compare_snapshots(1, Some(2)).is_err());
}

#[test]
fn file_rollback_changes_only_selected_items() {
    let w = Workdir::new("selected");
    let root = &w.0;
    for name in ["a.txt", "b.txt", "dir/gone.txt"] {
        write(root, name, "v1");
    }
    fs::create_dir_all(root.join("empty1")).unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    write(root, "a.txt", "v2");
    write(root, "b.txt", "v2");
    write(root, "added/x.txt", "x");
    write(root, "added2/y.txt", "y");
    fs::remove_dir_all(root.join("dir")).unwrap();
    fs::remove_dir(root.join("empty1")).unwrap();
    fs::create_dir_all(root.join("empty2")).unwrap();
    fs::create_dir_all(root.join("empty3")).unwrap();
    repo.create_snapshot("2").unwrap();
    let before = tree(root);

    let mut expected = before.clone();
    expected.insert("a.txt".into(), Some(b"v1".to_vec()));
    repo.rollback_selected_with_autosave(1, vec!["a.txt".into()]).unwrap();
    assert_eq!(tree(root), expected);

    // Deleting an added file also removes folders created with it; unselected folders remain.
    for path in ["added", "added/x.txt", "empty2"] {
        expected.remove(path);
    }
    expected.insert("empty1".into(), None);
    let paths = ["added/x.txt", "empty1", "empty2"].map(String::from);
    repo.rollback_selected_with_autosave(1, paths.to_vec()).unwrap();
    assert_eq!(tree(root), expected);

    repo.undo_restore().unwrap().unwrap();
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(tree(root), before);
}

#[test]
fn full_rollback_restores_files_and_empty_folders() {
    let w = Workdir::new("folders");
    let root = &w.0;
    write(root, "a.txt", "v1");
    write(root, "will-be-empty/file.txt", "f");
    write(root, "swap/inner.txt", "folder to file");
    fs::create_dir_all(root.join("empty/deep")).unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    let first = tree(root);

    write(root, "a.txt", "v2");
    fs::remove_file(root.join("will-be-empty/file.txt")).unwrap();
    fs::remove_dir_all(root.join("swap")).unwrap();
    write(root, "swap", "now a file");
    write(root, "empty/deep/new.txt", "no longer empty");
    fs::create_dir_all(root.join("extra/deep")).unwrap();
    assert_eq!(repo.create_auto_snapshot("2").unwrap(), Some(2));
    let second = tree(root);

    let preview = repo.preview_rollback(1).unwrap();
    assert_eq!(preview.folders_to_delete, ["extra/deep"]);
    assert!(preview.folders_to_create.is_empty() && preview.damaged.is_empty());
    let outcome = repo.rollback_with_autosave(1).unwrap();
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    assert_eq!(tree(root), first);
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(tree(root), second);
    repo.redo_restore().unwrap().unwrap();
    assert_eq!(tree(root), first);
}

#[test]
fn folder_only_changes_are_saved_and_can_be_undone() {
    let w = Workdir::new("folder-only");
    let root = &w.0;
    write(root, "a.txt", "a");
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::create_dir_all(root.join("new")).unwrap();
    assert_eq!(repo.pending_change_count().unwrap(), 1);

    // Unsaved empty folders are also auto-preserved before deletion, so they can be rolled back.
    assert_eq!(repo.rollback_with_autosave(1).unwrap().autosave_id, Some(2));
    assert!(!root.join("new").exists());
    repo.undo_restore().unwrap().unwrap();
    assert!(root.join("new").is_dir());
    // The state before the rollback is saved as #3, so the rolled-back state becomes a new snapshot.
    assert_eq!(repo.create_auto_snapshot("undone").unwrap(), Some(4));
    assert_eq!(repo.create_auto_snapshot("same").unwrap(), None);
}

#[test]
fn rollback_keeps_folders_it_must_not_touch() {
    let w = Workdir::new("keep-folders");
    let root = &w.0;
    write(root, "a.txt", "a");
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    for dir in ["protected/in", "excluded/in", "app/node_modules/pkg", ".next/cache", "extra"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let mut guard = GuardList::default();
    guard.add_folder("protected".into(), None);
    guard.save(repo.storage_root()).unwrap();
    repo.set_excluded(&["excluded".into()]).unwrap();

    let mut expected = tree(root);
    expected.remove("extra");
    assert_eq!(repo.preview_rollback(1).unwrap().folders_to_delete, ["extra"]);
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(tree(root), expected);
}

/// Rolling back to a snapshot without folder records does not delete empty folders.
#[test]
fn old_snapshot_without_folders_keeps_empty_folders() {
    let w = Workdir::new("old");
    let root = &w.0;
    write(root, "a.txt", "v1");
    fs::create_dir_all(root.join("empty")).unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    let mut old = repo.snapshots.load(1).unwrap();
    old.empty_folders = None;
    repo.snapshots.save(&old).unwrap();
    assert_eq!(repo.create_auto_snapshot("same").unwrap(), None);

    write(root, "a.txt", "v2");
    fs::create_dir_all(root.join("empty2")).unwrap();
    repo.create_snapshot("2").unwrap();
    let compared = repo.compare_snapshots(2, None).unwrap();
    assert!(compared.changes.iter().all(|change| !change.is_folder));

    let mut expected = tree(root);
    expected.insert("a.txt".into(), Some(b"v1".to_vec()));
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(tree(root), expected);
    assert!(!archive(&repo).plan_assembly(1).unwrap().has_folders);
}

/// A folder emptied by excluding files at initial confirmation must not show as added.
#[test]
fn baseline_keeps_folders_emptied_by_exclusion() {
    let w = Workdir::new("baseline");
    let root = &w.0;
    write(root, "a.txt", "a");
    write(root, "data/full.zip", "zip");
    write(root, "_backup/x.zip", "x");
    let repo = Repo::init(root).unwrap();
    repo.begin_baseline().unwrap();
    repo.create_auto_snapshot("1").unwrap();
    let plan = repo
        .plan_baseline(&["data/full.zip".into(), "_backup".into()])
        .unwrap();
    repo.confirm_baseline(&plan, false).unwrap();
    let folders = repo.snapshots.load(1).unwrap().folders().unwrap();
    assert_eq!(folders, BTreeSet::from(["data".to_string()]));
    assert_eq!(repo.create_auto_snapshot("same").unwrap(), None);
}

#[test]
fn preview_shows_damaged_files_and_others_can_be_restored() {
    let w = Workdir::new("preview-damaged");
    let root = &w.0;
    write(root, "a.txt", "a v1");
    write(root, "b.txt", "b v1");
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    write(root, "a.txt", "a v2");
    fs::remove_file(root.join("b.txt")).unwrap();
    repo.create_snapshot("2").unwrap();
    fs::write(blob(&repo, 1, "b.txt"), "b vX").unwrap();

    assert_eq!(repo.preview_rollback(1).unwrap().damaged, ["b.txt"]);
    let before = tree(root);
    assert!(repo.rollback_with_autosave(1).is_err());
    assert_eq!(tree(root), before);
    repo.rollback_selected_with_autosave(1, vec!["a.txt".into()]).unwrap();
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "a v1");
}

/// Makes 100 snapshots while changing files and folders, and checks that #1, #50 and #100 match the folder at that time.
#[test]
fn assembles_exact_state_of_1st_50th_and_100th_snapshots() {
    let w = Workdir::new("hundred");
    let (project, central) = (w.dir("project"), w.dir("central"));
    for n in 0..30 {
        write(&project, &format!("src/mod{}/f{n}.txt", n % 5), &format!("seed {n}"));
    }
    fs::create_dir_all(project.join("empty/deep")).unwrap();
    let repo = Repo::init_central(&project, &central, "p").unwrap();

    let mut states = BTreeMap::new();
    for n in 1..=100u64 {
        let file = |k: u64| format!("src/mod{}/f{}.txt", k % 5, k % 30);
        match n % 5 {
            _ if n == 1 => {}
            0 => {
                // Rename to move into another folder.
                let from = project.join(file(n / 5));
                if from.exists() {
                    fs::create_dir_all(project.join("moved")).unwrap();
                    fs::rename(from, project.join(format!("moved/r{n}.txt"))).unwrap();
                }
            }
            1 => fs::create_dir_all(project.join(format!("empty/d{n}"))).unwrap(),
            2 => {
                let _ = fs::remove_dir(project.join(format!("empty/d{}", n.saturating_sub(6))));
                let _ = fs::remove_file(project.join(file(n + 1)));
            }
            3 => write(&project, &format!("new/n{n}/added.txt"), &format!("added {n}")),
            _ => {
                let _ = fs::remove_dir_all(project.join(format!("new/n{}", n.saturating_sub(11))));
            }
        }
        write(&project, "counter.txt", &n.to_string());
        write(&project, &file(n * 7), &format!("edit {n}"));
        assert_eq!(repo.create_snapshot("s").unwrap(), n);
        states.insert(n, tree(&project));
    }
    let current = tree(&project);
    let stored = tree(repo.storage_root());

    let id = ProjectLink::load(&project).unwrap().unwrap().project_id;
    let store = Archive::open_central(&central, &id).unwrap();
    for n in [1, 50, 100] {
        let dest = w.0.join(format!("restored{n}"));
        let plan = store.plan_assembly(n).unwrap();
        let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
        assert!(outcome.failed.is_empty() && outcome.skipped.is_empty());
        assert_eq!((outcome.written, outcome.bytes), (plan.files, plan.bytes));
        assert_eq!(tree(&dest), states[&n], "#{n}");
        assert!(!ProjectLink::path_in(&dest).exists());
    }
    // Snapshot #100 can be assembled even if all intermediate snapshot lists are missing.
    assert_eq!(tree(repo.storage_root()), stored);
    for n in 1..100 {
        damage(&repo, n);
    }
    let dest = w.0.join("only100");
    store.assemble(&store.plan_assembly(100).unwrap(), &dest, false, &[]).unwrap();
    assert_eq!(tree(&dest), states[&100]);
    assert_eq!(tree(&project), current);
}

#[test]
fn assembly_skips_damaged_files_only_with_consent() {
    let w = Workdir::new("consent");
    let project = w.dir("project");
    for name in ["a.txt", "b.txt", "c.txt", "sub/d.txt"] {
        write(&project, name, name);
    }
    let repo = Repo::init(&project).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(blob(&repo, 1, "b.txt"), "X.txt").unwrap();
    fs::remove_file(blob(&repo, 1, "sub/d.txt")).unwrap();

    let store = archive(&repo);
    let plan = store.plan_assembly(1).unwrap();
    assert_eq!(plan.damaged, ["b.txt", "sub/d.txt"]);
    assert_eq!((plan.files, plan.bytes), (4, 10));
    let dest = w.0.join("dest");
    assert!(store.assemble(&plan, &dest, false, &[]).is_err());
    assert!(!dest.exists());

    // A file damaged after verification is reported as a failure, not left with wrong content.
    fs::write(blob(&repo, 1, "c.txt"), "Z.txt").unwrap();
    let outcome = store.assemble(&plan, &dest, true, &[]).unwrap();
    assert_eq!(outcome.skipped, plan.damaged);
    assert_eq!((outcome.written, outcome.failed.len()), (1, 1));
    assert!(outcome.failed[0].starts_with("c.txt"), "{:?}", outcome.failed);
    // With missing files, a progress record is kept so the same folder can be resumed.
    let mut made = tree(&dest);
    assert!(made.remove(foldersvn::assemble::ASSEMBLY_MARKER).is_some());
    assert_eq!(made, BTreeMap::from([("a.txt".into(), Some(b"a.txt".to_vec()))]));
    assert!(outcome.into_result().is_err());
}

#[test]
fn assembly_rejects_unsafe_destinations_and_paths() {
    let w = Workdir::new("dest");
    let (project, central) = (w.dir("project"), w.dir("central"));
    write(&project, "a.txt", "a");
    let repo = Repo::init_central(&project, &central, "p").unwrap();
    repo.create_snapshot("1").unwrap();
    let store = archive(&repo);
    let plan = store.plan_assembly(1).unwrap();
    let keep_out = [central.clone(), project.clone()];

    let used = w.dir("used");
    write(&used, "mine.txt", "mine");
    let before = tree(&w.0);
    for dest in [
        used.clone(),
        project.join("inside"),
        central.join("inside"),
        repo.storage_root().join("inside"),
    ] {
        assert!(store.assemble(&plan, &dest, false, &keep_out).is_err(), "{dest:?}");
    }
    assert_eq!(tree(&w.0), before);

    for id in ["..", "../..", "", "C:\\Windows", "not-a-project"] {
        assert!(Archive::open_central(&central, id).is_err(), "{id}");
    }

    let mut snap = repo.snapshots.load(1).unwrap();
    for rel in ["../outside", "C:/outside", "a.txt:stream"] {
        snap.empty_folders = Some(BTreeSet::from([rel.to_string()]));
        repo.snapshots.save(&snap).unwrap();
        let dest = w.0.join("unsafe");
        assert!(store.assemble(&plan, &dest, false, &[]).is_err(), "{rel}");
        assert!(!dest.exists() && !w.0.join("outside").exists());
        assert!(repo.rollback_with_autosave(1).is_err(), "{rel}");
    }
}

#[test]
fn assembly_reports_byte_progress_inside_large_files() {
    let w = Workdir::new("progress");
    let project = w.dir("project");
    let large: Vec<u8> = (0..3_500_000u32).map(|n| (n % 251) as u8).collect();
    fs::write(project.join("large.bin"), &large).unwrap();
    let repo = Repo::init(&project).unwrap();
    repo.create_snapshot("1").unwrap();
    let store = archive(&repo);
    let plan = store.plan_assembly(1).unwrap();

    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    let reporter = move |p: progress::Progress| {
        if p.phase == Phase::Assemble {
            log.borrow_mut().push(p.amount);
        }
    };
    let dest = w.0.join("dest");
    progress::with_reporter(reporter, || store.assemble(&plan, &dest, false, &[]).unwrap());
    let seen = seen.borrow();
    assert!(seen.len() >= 5, "{seen:?}");
    assert!(seen.windows(2).all(|pair| pair[0].bytes <= pair[1].bytes));
    let last = seen.last().unwrap();
    assert_eq!((last.files, last.bytes), (last.total_files, last.total_bytes));
    assert_eq!(fs::read(dest.join("large.bin")).unwrap(), large);
}
