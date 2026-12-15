// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Central storage scenario tests.
//!
//! Note: `CentralConfig::load/save` touches the real `%APPDATA%\foldersvn\config.json`,
//! so it is not tested here. Tests pass a temporary folder as `central_root`
//! directly and exercise only the lower-level APIs.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::central::{
    ProjectLink, ensure_central_initialized, project_dir, scan_central_projects,
};
use foldersvn::repo::Repo;

/// Temporary test working folder. Cleaned up on drop. An internal counter keeps names unique.
struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut p = std::env::temp_dir();
        p.push(format!(
            "foldersvn-central-{}-{}-{}",
            name,
            std::process::id(),
            n
        ));
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
        }
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(dir: &Path, name: &str, content: &str) {
    fs::write(dir.join(name), content).unwrap();
}
fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).unwrap_or_default()
}

/// History and rollback must keep working after migrating from legacy `.foldersvn/` to central storage.
#[test]
fn migrate_legacy_to_central_preserves_history() {
    let project_wd = Workdir::new("proj");
    let central_wd = Workdir::new("hub");
    let project_root = project_wd.path().to_path_buf();
    let central_root = central_wd.path().to_path_buf();

    // Initialize in legacy mode + 2 snapshots
    write(&project_root, "a.txt", "A v1\n");
    write(&project_root, "b.txt", "B v1\n");
    let repo = Repo::init(&project_root).expect("init");
    let s1 = repo.create_snapshot("v1").expect("snap1");
    assert_eq!(s1, 1);

    write(&project_root, "a.txt", "A v2\n");
    let s2 = repo.create_snapshot("v2").expect("snap2");
    assert_eq!(s2, 2);
    drop(repo);

    // Migrate to central storage
    let pid = Repo::migrate_to_central(&project_root, &central_root, "my project")
        .expect("migrate");
    assert!(!pid.is_empty());

    // `.foldersvn-link` must exist and `.foldersvn/` must be gone
    assert!(
        ProjectLink::path_in(&project_root).exists(),
        ".foldersvn-link 생성 안 됨"
    );
    assert!(
        !project_root.join(".foldersvn").exists(),
        ".foldersvn/ 가 그대로 남아 있음"
    );

    // A project_id folder must exist under central storage
    let storage = project_dir(&central_root, &pid);
    assert!(storage.join("snapshots").exists());
    assert!(storage.join("objects").exists());
    assert!(storage.join("config.json").exists());
    assert!(storage.join("meta.json").exists());

    // Reopen and check the snapshot list
    let repo = Repo::open(&project_root).expect("open after migrate");
    let ids = repo.snapshots.list().expect("list");
    assert_eq!(ids, vec![1, 2], "스냅샷 2장 모두 보존되어야 함");

    // File contents unchanged (migration must not touch the working tree)
    assert_eq!(read(&project_root, "a.txt"), "A v2\n");
    assert_eq!(read(&project_root, "b.txt"), "B v1\n");

    // Roll back to snapshot #1: the file must return to v1
    repo.rollback_with_autosave(1).expect("rollback1");
    assert_eq!(read(&project_root, "a.txt"), "A v1\n");
    assert_eq!(read(&project_root, "b.txt"), "B v1\n");

    // undo is available and returns to the state right before the rollback (= v2)
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "롤백 직후 undo 가능해야 함");
    let undo = repo.undo_restore().expect("undo").expect("undo some");
    let _ = undo;
    assert_eq!(read(&project_root, "a.txt"), "A v2\n");
}

/// A new project in central mode creates `.foldersvn-link`, and open/snap work.
#[test]
fn init_central_creates_fresh_project() {
    let project_wd = Workdir::new("fresh");
    let central_wd = Workdir::new("fresh-hub");
    let project_root = project_wd.path().to_path_buf();
    let central_root = central_wd.path().to_path_buf();

    write(&project_root, "hello.txt", "hi\n");
    let repo = Repo::init_central(&project_root, &central_root, "fresh proj")
        .expect("init_central");

    assert!(
        ProjectLink::path_in(&project_root).exists(),
        ".foldersvn-link 생성 안 됨"
    );
    assert!(
        !project_root.join(".foldersvn").exists(),
        "init_central 은 .foldersvn/ 를 만들지 말아야 함"
    );

    // First snapshot
    let id = repo.create_snapshot("first").expect("first snap");
    assert_eq!(id, 1);

    // Reopen and check
    drop(repo);
    let repo = Repo::open(&project_root).expect("reopen");
    let latest = repo
        .snapshots
        .latest()
        .expect("latest")
        .expect("has latest");
    assert_eq!(latest.id, 1);
    assert_eq!(latest.note, "first");
    // storage_root must point into central storage
    assert!(
        repo.storage_root().starts_with(&central_root),
        "storage_root 가 중앙 저장소를 가리켜야 함: {:?}",
        repo.storage_root()
    );
}

/// `scan_central_projects` returns every project in central storage.
#[test]
fn scan_central_projects_lists_both() {
    let central_wd = Workdir::new("hub-scan");
    let central_root = central_wd.path().to_path_buf();
    ensure_central_initialized(&central_root).expect("init hub");

    // 1) One legacy project, migrated
    let p1 = Workdir::new("p1");
    write(p1.path(), "a.txt", "A\n");
    let _ = Repo::init(p1.path()).expect("init p1");
    let pid1 =
        Repo::migrate_to_central(p1.path(), &central_root, "proj one").expect("migrate p1");

    // 2) One new central project
    let p2 = Workdir::new("p2");
    write(p2.path(), "b.txt", "B\n");
    let _ = Repo::init_central(p2.path(), &central_root, "proj two").expect("init p2");

    let projects = scan_central_projects(&central_root).expect("scan");
    assert_eq!(projects.len(), 2, "두 프로젝트 모두 보여야 함");

    let ids: Vec<&str> = projects.iter().map(|m| m.id.as_str()).collect();
    assert!(ids.contains(&pid1.as_str()), "p1 의 uuid 가 포함되지 않음");
    let names: Vec<&str> = projects
        .iter()
        .map(|m| m.display_name.as_str())
        .collect();
    assert!(names.contains(&"proj one"));
    assert!(names.contains(&"proj two"));
}

/// Disaster recovery: even if the project folder is wiped, central storage alone restores it into a new folder.
#[test]
fn restore_from_central_rebuilds_working_copy() {
    let project_wd = Workdir::new("doomed");
    let central_wd = Workdir::new("doomed-hub");
    let project_root = project_wd.path().to_path_buf();
    let central_root = central_wd.path().to_path_buf();

    // Start in central mode and take 2 snapshots
    write(&project_root, "keep.txt", "KEEP v1\n");
    write(&project_root, "dropme.txt", "DROP v1\n");
    let repo =
        Repo::init_central(&project_root, &central_root, "doomed proj").expect("init_central");
    repo.create_snapshot("v1").expect("snap1");

    write(&project_root, "keep.txt", "KEEP v2\n");
    fs::remove_file(project_root.join("dropme.txt")).unwrap();
    write(&project_root, "newfile.txt", "NEW\n");
    repo.create_snapshot("v2").expect("snap2");

    let pid = ProjectLink::load(&project_root)
        .expect("load link")
        .expect("has link")
        .project_id;

    drop(repo);

    // Disaster: delete the whole project folder (directly, not via Workdir drop)
    fs::remove_dir_all(&project_root).expect("simulate disaster");
    assert!(!project_root.exists());

    // Restore to an entirely new path
    let restore_wd = Workdir::new("restored");
    let dest = restore_wd.path().to_path_buf();

    let repo = Repo::restore_from_central(&central_root, &pid, &dest).expect("restore");

    // Check the latest snapshot (v2) was restored
    assert_eq!(read(&dest, "keep.txt"), "KEEP v2\n");
    assert_eq!(read(&dest, "newfile.txt"), "NEW\n");
    assert!(!dest.join("dropme.txt").exists(), "v2 에서 삭제된 파일");

    // `.foldersvn-link` must also exist, and open must work again
    assert!(ProjectLink::path_in(&dest).exists());
    let ids = repo.snapshots.list().expect("list");
    assert_eq!(ids, vec![1, 2], "두 스냅샷 모두 접근 가능해야 함");

    drop(repo);
    let repo2 = Repo::open(&dest).expect("reopen restored");
    assert_eq!(repo2.snapshots.list().expect("list2"), vec![1, 2]);
}

/// 2026-12-10: A link file with hidden and system attributes must still be rewritable and deletable.
#[cfg(windows)]
#[test]
fn hidden_link_can_be_rewritten_and_removed() {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
    let project_wd = Workdir::new("hide-proj");
    let central_wd = Workdir::new("hide-hub");
    write(project_wd.path(), "a.txt", "A\n");
    let repo = Repo::init_central(project_wd.path(), central_wd.path(), "p").expect("init");
    drop(repo);
    let root = fs::canonicalize(project_wd.path()).unwrap();
    let path = ProjectLink::path_in(&root);
    let attrs = fs::metadata(&path).unwrap().file_attributes();
    assert_eq!(attrs & HIDDEN_SYSTEM, HIDDEN_SYSTEM, "숨김·시스템 속성이 없음");

    let link = ProjectLink::load(&root).unwrap().unwrap();
    link.save(&root).expect("숨긴 파일 위에 다시 쓰기");
    let attrs = fs::metadata(&path).unwrap().file_attributes();
    assert_eq!(attrs & HIDDEN_SYSTEM, HIDDEN_SYSTEM);
    assert!(Repo::open(&root).is_ok());
    fs::remove_file(&path).expect("숨긴 파일 지우기");
}

/// 2026-12-10: A link file left without attributes is hidden on open.
#[cfg(windows)]
#[test]
fn existing_link_is_hidden_on_open() {
    use std::os::windows::fs::MetadataExt;
    let project_wd = Workdir::new("hide-open-proj");
    let central_wd = Workdir::new("hide-open-hub");
    write(project_wd.path(), "a.txt", "A\n");
    drop(Repo::init_central(project_wd.path(), central_wd.path(), "p").expect("init"));
    let root = fs::canonicalize(project_wd.path()).unwrap();
    let path = ProjectLink::path_in(&root);
    foldersvn::central::set_link_hidden(&path, false).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().file_attributes() & 0x6, 0);
    drop(Repo::open(&root).expect("open"));
    assert_eq!(fs::metadata(&path).unwrap().file_attributes() & 0x6, 0x6);
}

/// 2026-12-10: A registered folder whose link file is gone is relinked to the single history with the same original path.
#[test]
fn lost_link_is_found_by_source_path() {
    use foldersvn::central::find_lost_link;
    let project_wd = Workdir::new("lost-proj");
    let other_wd = Workdir::new("lost-other");
    let central_wd = Workdir::new("lost-hub");
    write(project_wd.path(), "a.txt", "A\n");
    write(other_wd.path(), "b.txt", "B\n");
    let repo = Repo::init_central(project_wd.path(), central_wd.path(), "p").expect("init");
    repo.create_snapshot("v1").expect("snap");
    drop(repo);
    drop(Repo::init_central(other_wd.path(), central_wd.path(), "o").expect("init other"));
    let root = fs::canonicalize(project_wd.path()).unwrap();
    let other = fs::canonicalize(other_wd.path()).unwrap();
    let central = fs::canonicalize(central_wd.path()).unwrap();
    let original = ProjectLink::load(&root).unwrap().unwrap();
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();

    let registered = vec![root.clone(), other.clone()];
    let found = find_lost_link(&root, &central, &registered).unwrap().expect("찾아야 함");
    assert_eq!(found.project_id, original.project_id);
    found.save(&root).unwrap();
    let repo = Repo::open(&root).expect("다시 열림");
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);
    drop(repo);

    // A history used by another registered folder is not selected.
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();
    ProjectLink { project_id: original.project_id.clone(), central_root: central.clone() }
        .save(&other)
        .unwrap();
    assert!(find_lost_link(&root, &central, &registered).unwrap().is_none());
}

/// 2026-12-10: Two histories with the same original path are not selected automatically.
#[test]
fn lost_link_with_two_candidates_is_not_guessed() {
    use foldersvn::central::find_lost_link;
    let project_wd = Workdir::new("dup-proj");
    let central_wd = Workdir::new("dup-hub");
    write(project_wd.path(), "a.txt", "A\n");
    drop(Repo::init_central(project_wd.path(), central_wd.path(), "p").expect("init"));
    let root = fs::canonicalize(project_wd.path()).unwrap();
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();
    drop(Repo::init_central(project_wd.path(), central_wd.path(), "p2").expect("init again"));
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();
    let central = fs::canonicalize(central_wd.path()).unwrap();
    assert!(find_lost_link(&root, &central, &[root.clone()]).unwrap().is_none());
}

/// 2026-12-10: Histories selectable on re-registration have the same original path and are unused by other registered folders.
#[test]
fn previous_histories_lists_only_free_matches() {
    use foldersvn::central::previous_histories;
    let project_wd = Workdir::new("prev-proj");
    let other_wd = Workdir::new("prev-other");
    let central_wd = Workdir::new("prev-hub");
    write(project_wd.path(), "a.txt", "A\n");
    write(other_wd.path(), "b.txt", "B\n");
    let root = fs::canonicalize(project_wd.path()).unwrap();
    let other = fs::canonicalize(other_wd.path()).unwrap();
    let central = fs::canonicalize(central_wd.path()).unwrap();
    drop(Repo::init_central(&root, &central, "first").expect("init"));
    let first = ProjectLink::load(&root).unwrap().unwrap();
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();
    drop(Repo::init_central(&root, &central, "second").expect("init again"));
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();
    drop(Repo::init_central(&other, &central, "other").expect("init other"));

    let found = previous_histories(&root, &central, &[other.clone()]).unwrap();
    assert_eq!(found.len(), 2, "같은 경로의 이력 둘");
    assert!(found.iter().all(|m| m.display_name != "other"));

    // Histories used by other registered folders are left out.
    ProjectLink { project_id: first.project_id.clone(), central_root: central.clone() }
        .save(&other)
        .unwrap();
    let found = previous_histories(&root, &central, &[other.clone()]).unwrap();
    assert_eq!(found.len(), 1);
    assert_ne!(found[0].id, first.project_id);
}
