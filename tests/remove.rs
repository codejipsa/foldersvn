// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 등록 해제할 때 백업 데이터까지 지우는 기능. 임시 폴더만 사용한다.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::central::{ProjectLink, ensure_central_initialized, project_dir, scan_central_projects};
use foldersvn::remove::{plan_removal_with, remove_storage};
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("foldersvn-remove-{name}-{}", std::process::id()));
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

fn central_project(w: &Workdir, name: &str, central: &Path) -> (PathBuf, String) {
    let root = w.dir(name);
    fs::write(root.join("a.txt"), "hello").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    drop(repo);
    let id = Repo::migrate_to_central(&root, central, name).unwrap();
    (root, id)
}

/// 보관소의 프로젝트 폴더와 연결 파일만 지우고, 원본과 다른 프로젝트는 그대로 둔다.
#[test]
fn removes_only_this_projects_storage() {
    let w = Workdir::new("central");
    let central = w.dir("room");
    ensure_central_initialized(&central).unwrap();
    let (root, id) = central_project(&w, "one", &central);
    let (other, other_id) = central_project(&w, "two", &central);
    let repo = Repo::open(&root).unwrap();
    repo.set_mark("a.txt", false, true).unwrap();
    drop(repo);

    let plan = plan_removal_with(&root, Some(&central), &[root.clone(), other.clone()]).unwrap();
    assert_eq!(plan.storage, fs::canonicalize(project_dir(&central, &id)).unwrap());
    assert_eq!(plan.snapshots, 1);
    assert_eq!(plan.marks, vec!["a.txt".to_string()]);
    assert!(plan.bytes > 0 && plan.files > 0);

    let outcome = remove_storage(&plan).unwrap();
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(outcome.freed_bytes, plan.bytes);
    assert!(!project_dir(&central, &id).exists());
    assert!(!ProjectLink::path_in(&root).exists());
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "hello");
    assert!(project_dir(&central, &other_id).exists());
    assert!(Repo::open(&other).is_ok());
    let left: Vec<String> = scan_central_projects(&central).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(left, vec![other_id]);
    // 다시 등록하면 새로 시작할 수 있다.
    assert!(Repo::init(&root).is_ok());
}

/// 프로젝트 안에 백업 데이터가 있는 방식은 `.foldersvn` 만 지운다.
#[test]
fn removes_legacy_storage_inside_project() {
    let w = Workdir::new("legacy");
    let root = w.dir("p");
    fs::write(root.join("a.txt"), "x").unwrap();
    Repo::init(&root).unwrap().create_snapshot("1").unwrap();
    let plan = plan_removal_with(&root, None, &[root.clone()]).unwrap();
    assert!(plan.link.is_none());
    remove_storage(&plan).unwrap();
    assert!(!root.join(".foldersvn").exists());
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "x");
}

/// 연결 파일이 설정된 보관소가 아닌 곳을 가리키거나 번호가 이상하면 지우지 않는다.
#[test]
fn refuses_tampered_or_foreign_links() {
    let w = Workdir::new("tamper");
    let central = w.dir("room");
    ensure_central_initialized(&central).unwrap();
    let (root, id) = central_project(&w, "one", &central);

    let other_room = w.dir("other-room");
    let error = format!("{:#}", plan_removal_with(&root, Some(&other_room), &[]).unwrap_err());
    assert!(error.contains("연결되어 있어 지우지 않습니다"), "{error}");
    let error = format!("{:#}", plan_removal_with(&root, None, &[]).unwrap_err());
    assert!(error.contains("보관소가 설정되어 있지 않아"), "{error}");

    let victim = w.dir("victim");
    fs::write(victim.join("keep.txt"), "keep").unwrap();
    ProjectLink { project_id: "../../victim".into(), central_root: central.clone() }.save(&root).unwrap();
    let error = format!("{:#}", plan_removal_with(&root, Some(&central), &[]).unwrap_err());
    assert!(error.contains("프로젝트 번호가 올바르지 않습니다"), "{error}");
    assert!(victim.join("keep.txt").exists());
    assert!(project_dir(&central, &id).exists());
}

/// 연결 파일째 복사한 다른 등록 프로젝트가 같은 데이터를 쓰면 지우지 않는다.
#[test]
fn refuses_when_another_project_shares_storage() {
    let w = Workdir::new("shared");
    let central = w.dir("room");
    ensure_central_initialized(&central).unwrap();
    let (root, id) = central_project(&w, "one", &central);
    let copy = w.dir("copy");
    fs::copy(ProjectLink::path_in(&root), ProjectLink::path_in(&copy)).unwrap();
    let error = format!("{:#}", plan_removal_with(&root, Some(&central), &[root.clone(), copy.clone()]).unwrap_err());
    assert!(error.contains("같은 백업 데이터"), "{error}");
    assert!(project_dir(&central, &id).exists());
}

/// 확인한 뒤 연결이 바뀌면 지우지 않는다.
#[test]
fn refuses_when_link_changed_after_plan() {
    let w = Workdir::new("changed");
    let central = w.dir("room");
    ensure_central_initialized(&central).unwrap();
    let (root, id) = central_project(&w, "one", &central);
    let (_, other_id) = central_project(&w, "two", &central);
    let plan = plan_removal_with(&root, Some(&central), &[]).unwrap();
    ProjectLink { project_id: other_id.clone(), central_root: central.clone() }.save(&root).unwrap();
    assert!(remove_storage(&plan).is_err());
    assert!(project_dir(&central, &id).exists() && project_dir(&central, &other_id).exists());
}

/// 열려 있는 파일이 있으면 아무것도 지우지 않는다.
#[cfg(windows)]
#[test]
fn open_file_blocks_without_partial_delete() {
    let w = Workdir::new("open");
    let central = w.dir("room");
    ensure_central_initialized(&central).unwrap();
    let (root, id) = central_project(&w, "one", &central);
    let plan = plan_removal_with(&root, Some(&central), &[]).unwrap();
    let held = fs::File::open(project_dir(&central, &id).join("config.json")).unwrap();
    let error = format!("{:#}", remove_storage(&plan).unwrap_err());
    assert!(error.contains("쓰고 있는 프로그램"), "{error}");
    drop(held);
    assert!(project_dir(&central, &id).join("config.json").exists());
    assert!(ProjectLink::path_in(&root).exists());
    assert!(Repo::open(&root).is_ok());
}
