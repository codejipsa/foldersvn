// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Central storage relocation tests. Uses temp folders only; global settings and the registry are not touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::anyhow;
use foldersvn::central::{ProjectLink, ensure_central_initialized, project_dir};
use foldersvn::relocate::{
    execute_move, execute_move_with, free_bytes, needs_restart, plan_move,
    validate_central_location,
};
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("foldersvn-relocate-{}-{n}", std::process::id()));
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

/// Creates a project with two snapshots (v1, v2) and returns its ID.
fn project_with_history(project: &Path, central: &Path) -> String {
    fs::write(project.join("a.txt"), "v1").unwrap();
    let repo = Repo::init_central(project, central, "p").unwrap();
    repo.create_snapshot("v1").unwrap();
    fs::write(project.join("a.txt"), "v2").unwrap();
    repo.create_snapshot("v2").unwrap();
    link(project).project_id
}

fn link(project: &Path) -> ProjectLink {
    ProjectLink::load(project).unwrap().unwrap()
}

fn assert_history_works(project: &Path) {
    let repo = Repo::open(project).unwrap();
    assert_eq!(repo.snapshots.list().unwrap().len(), 2);
    repo.rollback(1).unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "v1");
}

#[test]
fn rename_move_keeps_history_and_unrelated_files() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    let id = project_with_history(&project, &old);
    let unrelated = old.join("projects").join("my-work");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("keep.txt"), "keep").unwrap();

    let plan = plan_move(Some(&old), &new, &[project.clone()]).unwrap();
    assert_eq!(plan.projects.len(), 1);
    assert!(plan.total_bytes > 0);
    assert_eq!(plan.required_bytes, 0);
    assert_eq!(execute_move(&plan, &new, || Ok(())).unwrap().moved, 1);

    assert_eq!(link(&project).central_root, new);
    assert!(!project_dir(&old, &id).exists());
    assert!(unrelated.join("keep.txt").exists());
    assert_history_works(&project);
}

#[test]
fn copy_move_removes_source_only_after_commit() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    let id = project_with_history(&project, &old);
    let src = project_dir(&old, &id);

    let plan = plan_move(Some(&old), &new, &[project.clone()]).unwrap();
    let outcome = execute_move_with(&plan, &new, true, || {
        assert!(src.exists());
        Ok(())
    })
    .unwrap();

    assert!(outcome.leftovers.is_empty());
    assert!(!src.exists());
    assert_history_works(&project);
}

#[test]
fn failed_commit_restores_everything() {
    for force_copy in [false, true] {
        let w = Workdir::new();
        let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
        let id = project_with_history(&project, &old);

        let plan = plan_move(Some(&old), &new, &[project.clone()]).unwrap();
        let result = execute_move_with(&plan, &new, force_copy, || Err(anyhow!("save failed")));

        assert!(result.is_err());
        assert!(same(&link(&project).central_root, &old));
        assert!(project_dir(&old, &id).exists());
        assert!(!project_dir(&new, &id).exists());
        assert_history_works(&project);
    }
}

#[test]
fn insufficient_space_changes_nothing() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    let id = project_with_history(&project, &old);

    let mut plan = plan_move(Some(&old), &new, &[project.clone()]).unwrap();
    plan.required_bytes = u64::MAX;
    assert!(execute_move(&plan, &new, || Ok(())).is_err());

    assert!(project_dir(&old, &id).exists());
    assert!(!new.join("central.json").exists());
    assert_history_works(&project);
    assert!(free_bytes(&new).unwrap() > 0);
}

#[test]
fn move_includes_unregistered_projects_and_updates_their_links() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    project_with_history(&project, &old);

    let plan = plan_move(Some(&old), &new, &[]).unwrap();
    execute_move(&plan, &new, || Ok(())).unwrap();
    assert_history_works(&project);
}

#[test]
fn existing_destination_blocks_move() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    let id = project_with_history(&project, &old);
    fs::create_dir_all(project_dir(&new, &id)).unwrap();

    assert!(plan_move(Some(&old), &new, &[project.clone()]).is_err());
    assert_history_works(&project);
}

#[test]
fn unsafe_project_id_is_never_moved() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    ensure_central_initialized(&old).unwrap();
    ProjectLink {
        project_id: "../../victim".into(),
        central_root: old.clone(),
    }
    .save(&project)
    .unwrap();

    let plan = plan_move(Some(&old), &new, &[project.clone()]).unwrap();
    assert!(plan.projects.is_empty());
    assert_eq!(plan.broken, vec![project]);
}

#[test]
fn fresh_start_creates_first_snapshot_and_keeps_old_data() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    let id = project_with_history(&project, &old);
    assert!(needs_restart(&project, &new));

    Repo::restart_in_central(&project, &new, "p", "첫 스냅샷").unwrap();

    assert_ne!(link(&project).project_id, id);
    assert!(!needs_restart(&project, &new));
    let repo = Repo::open(&project).unwrap();
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);
    assert!(project_dir(&old, &id).join("snapshots").exists());
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "v2");
}

#[test]
fn fresh_start_works_when_old_storage_is_gone() {
    let w = Workdir::new();
    let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
    project_with_history(&project, &old);
    fs::remove_dir_all(&old).unwrap();

    let plan = plan_move(Some(&old), &new, &[project.clone()]).unwrap();
    assert!(plan.projects.is_empty());
    assert_eq!(plan.broken.len(), 1);

    Repo::restart_in_central(&project, &new, "p", "첫 스냅샷").unwrap();
    assert_eq!(Repo::open(&project).unwrap().snapshots.list().unwrap(), vec![1]);
}

#[test]
fn location_rules_allow_recovery_from_wrong_choice() {
    let w = Workdir::new();
    let (wrong, project) = (w.dir("drive"), w.dir("p"));
    ensure_central_initialized(&wrong).unwrap();
    let sibling = w.dir("drive/backup");
    let nested = w.dir("drive/projects/x");
    let inside_project = w.dir("p/backup");
    let registered = [project.clone()];

    assert!(validate_central_location(&sibling, &registered).is_ok());
    assert!(validate_central_location(&nested, &registered).is_err());
    assert!(validate_central_location(&project, &registered).is_err());
    assert!(validate_central_location(&inside_project, &registered).is_err());
}

fn same(a: &Path, b: &Path) -> bool {
    fs::canonicalize(a).unwrap() == fs::canonicalize(b).unwrap()
}
