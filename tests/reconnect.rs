// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for a storage folder that is missing or has moved. Global settings and the registry are not touched;
//! only temporary folders are used.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::anyhow;
use foldersvn::assemble::Archive;
use foldersvn::central::{ProjectLink, is_central_root, project_dir};
use foldersvn::guard::GuardList;
use foldersvn::relocate::{execute_reconnect, missing_projects, plan_reconnect};
use foldersvn::repo::Repo;
use foldersvn::restore::RestoreLog;
use foldersvn::watcher::{WatchEvent, watch_with_events};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-reconnect-{name}-{}", std::process::id()));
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

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Creates `count` snapshots, changing `a.txt` each time.
fn project(path: &Path, central: &Path, count: u64) -> Repo {
    fs::write(path.join("same.txt"), path.to_string_lossy().as_bytes()).unwrap();
    let repo = Repo::init_central(path, central, "p").unwrap();
    for n in 1..=count {
        fs::write(path.join("a.txt"), format!("v{n}")).unwrap();
        assert_eq!(repo.create_snapshot("s").unwrap(), n);
    }
    repo
}

fn link(project: &Path) -> ProjectLink {
    ProjectLink::load(project).unwrap().unwrap()
}

fn assert_complete(repo: &Repo, id: u64) {
    let plan = Archive::open(repo.storage_root()).unwrap().plan_assembly(id).unwrap();
    assert!(plan.damaged.is_empty(), "#{id}: {:?}", plan.damaged);
}

/// After an open storage folder is moved, no operation creates a folder at the old location.
#[test]
fn moved_store_is_never_recreated() {
    let w = Workdir::new("recreate");
    let (path, old, new) = (w.dir("project"), w.dir("old"), w.0.join("new"));
    let repo = project(&path, &old, 2);
    let mut policy = repo.policy().unwrap();
    let snap = repo.snapshots.load(2).unwrap();
    fs::rename(&old, &new).unwrap();
    fs::write(path.join("a.txt"), "v3").unwrap();

    let storage = repo.storage_root();
    let error = repo.create_auto_snapshot("s").unwrap_err().to_string();
    assert!(error.contains("보관소를 찾을 수 없습니다"), "{error}");
    assert!(repo.create_snapshot("s").is_err());
    assert!(repo.rollback_with_autosave(1).is_err());
    assert!(repo.rollback(1).is_err());
    assert!(repo.undo_restore().is_ok_and(|undone| undone.is_none()));
    assert!(repo.snapshots.save(&snap).is_err());
    assert!(repo.snapshots.list().is_err());
    assert!(repo.objects.save(b"new data").is_err());
    assert!(repo.sync_latest_mirror(&snap).is_err());
    assert!(repo.resync_latest_mirror().is_err());
    assert!(repo.set_mirror_enabled(false).is_err());
    assert!(repo.set_mirror_enabled(true).is_err());
    assert!(repo.begin_baseline().is_err());
    assert!(repo.plan_delete(&[1]).is_err());
    assert!(repo.save_config().is_err());
    assert!(GuardList::default().save(storage).is_err());
    assert!(RestoreLog::default().save(storage).is_err());
    policy.awaiting_baseline = true;
    assert!(policy.save(storage).is_err());
    assert!(!old.exists());
    assert_eq!(fs::read_to_string(path.join("a.txt")).unwrap(), "v3");

    // Moving it back to the original location continues with the same storage folder.
    fs::rename(&new, &old).unwrap();
    assert_eq!(repo.create_auto_snapshot("s").unwrap(), Some(3));
    assert_complete(&repo, 3);
}

/// If only part of the storage folder remains, numbering does not restart from the first snapshot.
#[test]
fn partial_store_is_an_error() {
    for part in ["config.json", "snapshots", "objects"] {
        let w = Workdir::new(&format!("partial-{}", part.len()));
        let (path, central) = (w.dir("project"), w.dir("central"));
        let repo = project(&path, &central, 2);
        let target = repo.storage_root().join(part);
        fs::rename(&target, w.0.join("moved")).unwrap();
        fs::write(path.join("a.txt"), "v3").unwrap();
        assert!(repo.create_auto_snapshot("s").is_err(), "{part}");
        assert!(!target.exists(), "{part}");
        fs::rename(w.0.join("moved"), &target).unwrap();
        assert_eq!(repo.create_auto_snapshot("s").unwrap(), Some(3), "{part}");
        assert_complete(&repo, 3);
    }
}

#[test]
fn watcher_reports_failure_and_resumes_when_store_returns() {
    let w = Workdir::new("watcher");
    let (path, old, away) = (w.dir("project"), w.dir("old"), w.0.join("away"));
    let repo = project(&path, &old, 1);
    let stop = Arc::new(AtomicBool::new(false));
    let (sender, events) = mpsc::channel();
    let (thread_stop, root) = (stop.clone(), path.clone());
    let thread = std::thread::spawn(move || {
        let repo = Repo::open(root).unwrap();
        watch_with_events(&repo, 1, &thread_stop, &AtomicBool::new(false), |event| {
            let _ = sender.send(event);
        })
        .unwrap();
    });
    std::thread::sleep(Duration::from_millis(500));

    // Save once first to fill the watcher thread's hash cache.
    fs::write(path.join("a.txt"), "v2").unwrap();
    assert_eq!(events.recv_timeout(Duration::from_secs(10)).unwrap(), WatchEvent::Saved(2));
    fs::rename(&old, &away).unwrap();
    fs::write(path.join("a.txt"), "v3").unwrap();
    let failed = events.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(matches!(&failed, WatchEvent::Failed(_)), "{failed:?}");
    assert!(!old.exists());

    fs::rename(&away, &old).unwrap();
    let saved = loop {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            WatchEvent::Failed(_) => {}
            event => break event,
        }
    };
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap();
    assert_eq!(saved, WatchEvent::Saved(3));
    assert_complete(&repo, 3);
}

/// Even if the storage folder at the same location is replaced by an older copy, new snapshots miss no data.
#[test]
fn replaced_store_gets_all_data_for_new_snapshot() {
    let w = Workdir::new("replaced");
    let (path, central) = (w.dir("project"), w.dir("central"));
    let repo = project(&path, &central, 1);
    copy_dir(&central, &w.0.join("copy"));
    fs::write(path.join("later.txt"), "saved only in the newer store").unwrap();
    assert_eq!(repo.create_snapshot("s").unwrap(), 2);

    fs::rename(&central, w.0.join("newer")).unwrap();
    fs::rename(w.0.join("copy"), &central).unwrap();
    assert_eq!(repo.create_auto_snapshot("s").unwrap(), Some(2));
    assert!(repo.snapshots.load(2).unwrap().files.contains_key("later.txt"));
    assert_complete(&repo, 2);
}

#[test]
fn reconnect_continues_existing_history() {
    let w = Workdir::new("continue");
    let (a, b, gone, other) = (w.dir("a"), w.dir("b"), w.dir("gone"), w.dir("other"));
    let (old, second, new) = (w.dir("old"), w.dir("second"), w.0.join("moved/here"));
    let repo = project(&a, &old, 3);
    repo.set_excluded(&["skip".into()]).unwrap();
    project(&b, &old, 1);
    project(&gone, &w.dir("lost"), 1);
    project(&other, &second, 1);
    let registered = [a.clone(), gone.clone(), other.clone()];
    let id = link(&a).project_id;
    assert!(missing_projects(&registered).is_empty());

    fs::create_dir_all(w.0.join("moved")).unwrap();
    fs::rename(&old, &new).unwrap();
    fs::remove_dir_all(w.0.join("lost")).unwrap();
    fs::write(a.join("a.txt"), "changed while disconnected").unwrap();
    assert_eq!(missing_projects(&registered), [a.clone(), gone.clone()]);

    let plan = plan_reconnect(&new, &registered).unwrap();
    // Unregistered b still has its link, so it is relinked too; the connected other is not touched.
    let found: Vec<_> = plan.projects.iter().map(|p| (&p.project, p.snapshots)).collect();
    assert_eq!(found, [(&a, 3), (&b, 1)]);
    assert_eq!(plan.projects[0].latest.as_ref().unwrap().0, 3);
    assert_eq!((plan.projects[0].missing_data, &plan.unresolved), (0, &vec![gone.clone()]));
    let untouched = [link(&gone).central_root, link(&other).central_root];
    execute_reconnect(&plan, &registered, false, || Ok(())).unwrap();

    assert!(!old.exists());
    assert_eq!([link(&gone).central_root, link(&other).central_root], untouched);
    assert_eq!((link(&a).project_id, link(&a).central_root), (id, fs::canonicalize(&new).unwrap()));
    assert_eq!(missing_projects(&registered), [gone]);
    let repo = Repo::open(&a).unwrap();
    assert!(repo.policy().unwrap().excluded.contains("skip"));
    assert_eq!(repo.create_auto_snapshot("s").unwrap(), Some(4));
    assert_complete(&repo, 4);
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(fs::read_to_string(a.join("a.txt")).unwrap(), "v1");
}

#[test]
fn failed_reconnect_restores_links() {
    let w = Workdir::new("failed");
    let (a, b, old, new) = (w.dir("a"), w.dir("b"), w.dir("old"), w.0.join("new"));
    project(&a, &old, 1);
    project(&b, &old, 1);
    let registered = [a.clone(), b.clone()];
    fs::rename(&old, &new).unwrap();
    let before = [link(&a).central_root, link(&b).central_root];

    let plan = plan_reconnect(&new, &registered).unwrap();
    let failed = execute_reconnect(&plan, &registered, false, || Err(anyhow!("config")));
    assert!(failed.is_err());
    assert_eq!([link(&a).central_root, link(&b).central_root], before);

    // If the storage folder changes after the check, do not relink.
    let storage = project_dir(&new, &link(&a).project_id).join("snapshots");
    for name in ["00000001.json", "00000001.json.bak"] {
        fs::write(storage.join(name), "damaged").unwrap();
    }
    assert!(execute_reconnect(&plan, &registered, false, || Ok(())).is_err());
    assert_eq!([link(&a).central_root, link(&b).central_root], before);
}

#[test]
fn incomplete_copy_needs_consent_and_is_repaired_by_next_snapshot() {
    let w = Workdir::new("incomplete");
    let (path, old, copy) = (w.dir("project"), w.dir("old"), w.0.join("copy"));
    let repo = project(&path, &old, 2);
    let hash = repo.snapshots.load(2).unwrap().files["same.txt"].clone();
    copy_dir(&old, &copy);
    let id = link(&path).project_id;
    let blob = project_dir(&copy, &id).join("objects").join(&hash[..2]).join(&hash[2..]);
    fs::remove_file(&blob).unwrap();
    fs::remove_dir_all(&old).unwrap();

    let registered = [path.clone()];
    let plan = plan_reconnect(&copy, &registered).unwrap();
    assert_eq!(plan.projects[0].missing_data, 1);
    assert!(execute_reconnect(&plan, &registered, false, || Ok(())).is_err());
    assert_eq!(missing_projects(&registered), registered);
    execute_reconnect(&plan, &registered, true, || Ok(())).unwrap();

    // After relinking, the storage folder is reopened and all files are read, so data with an original is saved again.
    let repo = Repo::open(&path).unwrap();
    assert_eq!(repo.create_auto_snapshot("s").unwrap(), None);
    assert!(blob.exists());
    assert_complete(&repo, 2);
}

#[test]
fn wrong_folders_are_not_connected() {
    let w = Workdir::new("wrong");
    let (path, old, unrelated) = (w.dir("project"), w.dir("old"), w.dir("unrelated"));
    let (empty, stranger) = (w.dir("empty"), w.dir("stranger"));
    project(&path, &old, 1);
    project(&stranger, &unrelated, 1);
    let new = w.0.join("new");
    fs::rename(&old, &new).unwrap();
    let registered = [path.clone()];
    let before = link(&path).central_root;

    for (root, is_store) in [(&empty, false), (&unrelated, true)] {
        let plan = plan_reconnect(root, &registered).unwrap();
        assert_eq!((plan.is_central_root, plan.projects.len()), (is_store, 0));
        assert_eq!(plan.unresolved, registered);
        assert!(execute_reconnect(&plan, &registered, true, || Ok(())).is_err());
    }
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
    for root in [path.clone(), new.join("projects"), w.0.join("missing")] {
        assert!(plan_reconnect(&root, &registered).is_err(), "{root:?}");
    }

    // Do not relink if only the ID folder exists and its content belongs to another project.
    let id = link(&path).project_id;
    copy_dir(
        &project_dir(&unrelated, &link(&stranger).project_id),
        &project_dir(&unrelated, &id),
    );
    assert!(plan_reconnect(&unrelated, &registered).unwrap().projects.is_empty());
    assert_eq!(link(&path).central_root, before);

    // With no project to relink, only the storage location can be changed.
    let plan = plan_reconnect(&new, &[]).unwrap();
    assert!(is_central_root(&new) && plan.is_central_root);
}
