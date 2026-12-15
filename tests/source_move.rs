// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: Original source move tests. Uses temp folders only; global settings and the registry are untouched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::anyhow;
use foldersvn::central::ProjectLink;
use foldersvn::repo::Repo;
use foldersvn::source_move::{HOLD_SUFFIX, execute, plan, recover};

struct Workdir(PathBuf);

impl Workdir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("foldersvn-srcmove-{}-{n}", std::process::id()));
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

/// 2026-12-03: Project with two snapshots and a read-only file.
fn project_with_history(project: &Path, central: &Path) {
    fs::write(project.join("a.txt"), "v1").unwrap();
    fs::create_dir_all(project.join("sub")).unwrap();
    let readonly = project.join("sub").join("ro.txt");
    fs::write(&readonly, "ro").unwrap();
    let mut perms = fs::metadata(&readonly).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&readonly, perms).unwrap();
    let repo = Repo::init_central(project, central, "p").unwrap();
    repo.create_snapshot("v1").unwrap();
    fs::write(project.join("a.txt"), "v2").unwrap();
    repo.create_snapshot("v2").unwrap();
}

fn assert_history_works(project: &Path) {
    let repo = Repo::open(project).unwrap();
    assert_eq!(repo.snapshots.list().unwrap().len(), 2);
    repo.rollback(1).unwrap();
    assert_eq!(fs::read_to_string(project.join("a.txt")).unwrap(), "v1");
}

#[test]
fn rename_move_keeps_history() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let journal = w.0.join("journal.json");

    let plan = plan(&src, &target, std::slice::from_ref(&src), Some(&central)).unwrap();
    assert_eq!(plan.dest, target.join("p"));
    assert!(!plan.copy);
    let mut committed = None;
    let outcome = execute(&plan, &journal, false, |dest| {
        committed = Some(dest.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert!(outcome.leftover.is_none());
    assert_eq!(committed.as_deref(), Some(plan.dest.as_path()));
    assert!(!src.exists());
    assert!(!journal.exists());
    assert_history_works(&plan.dest);
}

#[test]
fn copy_move_removes_old_folder_only_after_commit() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let journal = w.0.join("journal.json");
    let plan = plan(&src, &target, std::slice::from_ref(&src), Some(&central)).unwrap();

    let hold = src.with_file_name(format!("p{HOLD_SUFFIX}"));
    let outcome = execute(&plan, &journal, true, |dest| {
        // 2026-12-03: At commit time the copy is done and the old folder remains under the lock name.
        assert!(dest.join("sub").join("ro.txt").exists());
        assert!(hold.exists());
        assert!(!src.exists());
        Ok(())
    })
    .unwrap();
    assert!(outcome.leftover.is_none());
    assert!(!hold.exists());
    assert!(!src.exists());
    assert!(!journal.exists());
    assert_eq!(fs::read_to_string(plan.dest.join("sub").join("ro.txt")).unwrap(), "ro");
    assert_history_works(&plan.dest);
}

#[test]
fn failed_commit_restores_original() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let journal = w.0.join("journal.json");
    let plan = plan(&src, &target, std::slice::from_ref(&src), Some(&central)).unwrap();

    for force_copy in [false, true] {
        let err = execute(&plan, &journal, force_copy, |_| Err(anyhow!("registry"))).unwrap_err();
        assert!(format!("{err:#}").contains("registry"));
        assert!(src.join("a.txt").exists(), "force_copy={force_copy}");
        assert!(!plan.dest.exists(), "force_copy={force_copy}");
        assert!(!src.with_file_name(format!("p{HOLD_SUFFIX}")).exists());
        assert!(!journal.exists());
    }
    assert_history_works(&src);
}

#[test]
fn plan_refuses_unsafe_targets() {
    let w = Workdir::new();
    let (central, src, other) = (w.dir("central"), w.dir("p"), w.dir("other"));
    project_with_history(&src, &central);
    let registered = vec![src.clone(), other.clone()];
    let refuse = |parent: &Path| plan(&src, parent, &registered, Some(&central)).unwrap_err().to_string();

    assert!(refuse(&w.0).contains("같습니다"));
    assert!(refuse(&w.dir("p/inner")).contains("안으로는"));
    assert!(refuse(&other).contains("다른 등록 프로젝트"));
    assert!(refuse(&central).contains("보관소"));
    let taken = w.dir("taken");
    fs::create_dir_all(taken.join("p")).unwrap();
    assert!(refuse(&taken).contains("이미 있습니다"));
    // 2026-12-03: Unregistered folders are not moved.
    let free = w.dir("free");
    assert!(plan(&src, &free, std::slice::from_ref(&other), Some(&central)).is_err());
}

#[test]
fn plan_refuses_nested_registered_project() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let inner = w.dir("p/inner");
    let err = plan(&src, &target, &[src.clone(), inner], Some(&central)).unwrap_err();
    assert!(err.to_string().contains("안에 다른 등록 프로젝트"));
}

/// 2026-12-03: Simulates a crash during copy and checks that recovery restores the original and deletes the copy.
#[test]
fn recover_rolls_back_interrupted_copy() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let journal = w.0.join("journal.json");
    let plan = plan(&src, &target, std::slice::from_ref(&src), Some(&central)).unwrap();

    // 2026-12-03: Exits by panic as if stopped right before commit. The record, lock name and copy remain.
    let hold = src.with_file_name(format!("p{HOLD_SUFFIX}"));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = execute(&plan, &journal, true, |_| panic!("power loss"));
    }));
    assert!(result.is_err());
    assert!(hold.exists() && plan.dest.exists() && journal.exists());

    let message = recover(&journal, |_| false).unwrap().unwrap();
    assert!(message.contains("되돌렸습니다"));
    assert!(src.join("a.txt").exists());
    assert!(!hold.exists());
    assert!(!plan.dest.exists());
    assert!(!journal.exists());
    assert_history_works(&src);
}

#[test]
fn recover_finishes_committed_copy() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let journal = w.0.join("journal.json");
    let plan = plan(&src, &target, std::slice::from_ref(&src), Some(&central)).unwrap();

    let hold = src.with_file_name(format!("p{HOLD_SUFFIX}"));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = execute(&plan, &journal, true, |_| panic!("power loss"));
    }));
    assert!(result.is_err());

    let dest = plan.dest.clone();
    let message = recover(&journal, |p| p == dest).unwrap().unwrap();
    assert!(message.contains("정리했습니다"));
    assert!(!hold.exists());
    assert!(!src.exists());
    assert!(!journal.exists());
    assert_history_works(&plan.dest);
}

#[test]
fn recover_rolls_back_interrupted_rename() {
    let w = Workdir::new();
    let (central, src, target) = (w.dir("central"), w.dir("p"), w.dir("target"));
    project_with_history(&src, &central);
    let journal = w.0.join("journal.json");
    let plan = plan(&src, &target, std::slice::from_ref(&src), Some(&central)).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = execute(&plan, &journal, false, |_| panic!("power loss"));
    }));
    assert!(result.is_err());
    assert!(plan.dest.exists() && !src.exists());

    recover(&journal, |_| false).unwrap();
    assert!(src.join("a.txt").exists());
    assert!(!plan.dest.exists());
    assert_eq!(ProjectLink::load(&src).unwrap().is_some(), true);
    assert!(recover(&journal, |_| false).unwrap().is_none());
}
