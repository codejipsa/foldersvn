// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 중앙 저장소 시나리오 테스트.
//!
//! 주의: `CentralConfig::load/save` 는 실제 사용자의 `%APPDATA%\foldersvn\config.json`
//! 을 건드리므로 여기선 테스트하지 않는다. 테스트에서는 `central_root` 를 임시 폴더로
//! 직접 넘겨 하위 API 만 검증한다.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::central::{
    ProjectLink, ensure_central_initialized, project_dir, scan_central_projects,
};
use foldersvn::repo::Repo;

/// 임시 테스트 작업 폴더. drop 시 자동 정리. 내부 카운터로 유일 이름 보장.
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

/// 레거시 `.foldersvn/` 에서 중앙 저장소로 이전 후에도 히스토리와 롤백이 그대로 작동해야 함.
#[test]
fn migrate_legacy_to_central_preserves_history() {
    let project_wd = Workdir::new("proj");
    let central_wd = Workdir::new("hub");
    let project_root = project_wd.path().to_path_buf();
    let central_root = central_wd.path().to_path_buf();

    // 레거시 모드로 초기화 + 스냅샷 2장
    write(&project_root, "a.txt", "A v1\n");
    write(&project_root, "b.txt", "B v1\n");
    let repo = Repo::init(&project_root).expect("init");
    let s1 = repo.create_snapshot("v1").expect("snap1");
    assert_eq!(s1, 1);

    write(&project_root, "a.txt", "A v2\n");
    let s2 = repo.create_snapshot("v2").expect("snap2");
    assert_eq!(s2, 2);
    drop(repo);

    // 중앙 저장소로 이전
    let pid = Repo::migrate_to_central(&project_root, &central_root, "my project")
        .expect("migrate");
    assert!(!pid.is_empty());

    // `.foldersvn-link` 는 생기고, `.foldersvn/` 은 사라져야 함
    assert!(
        ProjectLink::path_in(&project_root).exists(),
        ".foldersvn-link 생성 안 됨"
    );
    assert!(
        !project_root.join(".foldersvn").exists(),
        ".foldersvn/ 가 그대로 남아 있음"
    );

    // 중앙 저장소 하위에 project_id 폴더가 생겨야 함
    let storage = project_dir(&central_root, &pid);
    assert!(storage.join("snapshots").exists());
    assert!(storage.join("objects").exists());
    assert!(storage.join("config.json").exists());
    assert!(storage.join("meta.json").exists());

    // 다시 열고 스냅샷 리스트 확인
    let repo = Repo::open(&project_root).expect("open after migrate");
    let ids = repo.snapshots.list().expect("list");
    assert_eq!(ids, vec![1, 2], "스냅샷 2장 모두 보존되어야 함");

    // 파일 내용은 그대로 (이전 과정에서 작업 트리는 건드리면 안 됨)
    assert_eq!(read(&project_root, "a.txt"), "A v2\n");
    assert_eq!(read(&project_root, "b.txt"), "B v1\n");

    // 스냅샷 #1 로 롤백 → 파일이 v1 상태로 돌아가야 함
    repo.rollback_with_autosave(1).expect("rollback1");
    assert_eq!(read(&project_root, "a.txt"), "A v1\n");
    assert_eq!(read(&project_root, "b.txt"), "B v1\n");

    // undo 가능하고 undo 하면 롤백 직전 상태(= v2) 로 돌아감
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "롤백 직후 undo 가능해야 함");
    let undo = repo.undo_restore().expect("undo").expect("undo some");
    let _ = undo;
    assert_eq!(read(&project_root, "a.txt"), "A v2\n");
}

/// 중앙 모드로 신규 프로젝트를 만들면 `.foldersvn-link` 가 생기고 open/snap 이 동작.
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

    // 첫 스냅샷
    let id = repo.create_snapshot("first").expect("first snap");
    assert_eq!(id, 1);

    // 다시 열어서 확인
    drop(repo);
    let repo = Repo::open(&project_root).expect("reopen");
    let latest = repo
        .snapshots
        .latest()
        .expect("latest")
        .expect("has latest");
    assert_eq!(latest.id, 1);
    assert_eq!(latest.note, "first");
    // storage_root 는 중앙 저장소 쪽을 가리켜야 함
    assert!(
        repo.storage_root().starts_with(&central_root),
        "storage_root 가 중앙 저장소를 가리켜야 함: {:?}",
        repo.storage_root()
    );
}

/// `scan_central_projects` 는 중앙 저장소에 올라온 모든 프로젝트를 반환.
#[test]
fn scan_central_projects_lists_both() {
    let central_wd = Workdir::new("hub-scan");
    let central_root = central_wd.path().to_path_buf();
    ensure_central_initialized(&central_root).expect("init hub");

    // 1) 하나는 레거시 → 이전
    let p1 = Workdir::new("p1");
    write(p1.path(), "a.txt", "A\n");
    let _ = Repo::init(p1.path()).expect("init p1");
    let pid1 =
        Repo::migrate_to_central(p1.path(), &central_root, "proj one").expect("migrate p1");

    // 2) 하나는 새 중앙 프로젝트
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

/// 재해 복구: 프로젝트 폴더를 통째로 날려도 중앙 저장소만 있으면 새 폴더로 복원 가능.
#[test]
fn restore_from_central_rebuilds_working_copy() {
    let project_wd = Workdir::new("doomed");
    let central_wd = Workdir::new("doomed-hub");
    let project_root = project_wd.path().to_path_buf();
    let central_root = central_wd.path().to_path_buf();

    // 중앙 모드로 시작하고 스냅샷 2장 쌓기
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

    // 재해: 프로젝트 폴더를 통째로 삭제 (Workdir drop 이 아니라 지금 직접)
    fs::remove_dir_all(&project_root).expect("simulate disaster");
    assert!(!project_root.exists());

    // 완전히 새로운 경로로 복원
    let restore_wd = Workdir::new("restored");
    let dest = restore_wd.path().to_path_buf();

    let repo = Repo::restore_from_central(&central_root, &pid, &dest).expect("restore");

    // 최신 스냅샷(v2) 상태가 복원됐는지
    assert_eq!(read(&dest, "keep.txt"), "KEEP v2\n");
    assert_eq!(read(&dest, "newfile.txt"), "NEW\n");
    assert!(!dest.join("dropme.txt").exists(), "v2 에서 삭제된 파일");

    // `.foldersvn-link` 도 생겼어야 함 + 다시 open 가능
    assert!(ProjectLink::path_in(&dest).exists());
    let ids = repo.snapshots.list().expect("list");
    assert_eq!(ids, vec![1, 2], "두 스냅샷 모두 접근 가능해야 함");

    drop(repo);
    let repo2 = Repo::open(&dest).expect("reopen restored");
    assert_eq!(repo2.snapshots.list().expect("list2"), vec![1, 2]);
}

/// 2026-12-10: 숨김·시스템 속성이 걸린 연결 파일도 다시 쓰고 지울 수 있어야 한다.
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

/// 2026-12-10: 속성 없이 남아 있던 연결 파일은 열 때 숨긴다.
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

/// 2026-12-10: 연결 파일이 없어진 등록 폴더는 원본 경로가 같은 이력 하나에 다시 연결한다.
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

    // 다른 등록 폴더가 같은 이력을 쓰고 있으면 고르지 않는다.
    fs::remove_file(ProjectLink::path_in(&root)).unwrap();
    ProjectLink { project_id: original.project_id.clone(), central_root: central.clone() }
        .save(&other)
        .unwrap();
    assert!(find_lost_link(&root, &central, &registered).unwrap().is_none());
}

/// 2026-12-10: 원본 경로가 같은 이력이 둘이면 자동으로 고르지 않는다.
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

/// 2026-12-10: 다시 등록할 때 고를 수 있는 이력은 원본 경로가 같고 다른 등록 폴더가 쓰지 않는 것만이다.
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

    // 다른 등록 폴더가 쓰는 이력은 빠진다.
    ProjectLink { project_id: first.project_id.clone(), central_root: central.clone() }
        .save(&other)
        .unwrap();
    let found = previous_histories(&root, &central, &[other.clone()]).unwrap();
    assert_eq!(found.len(), 1);
    assert_ne!(found[0].id, first.project_id);
}
