// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Progress reporting tests. Uses temporary folders only.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use foldersvn::progress::{Phase, Progress, with_reporter};
use foldersvn::relocate::{execute_move_with, plan_move};
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-progress-{name}-{}", std::process::id()));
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

fn record<T>(work: impl FnOnce() -> T) -> (T, Vec<Progress>) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let result = with_reporter(move |p| sink.borrow_mut().push(p), work);
    let events = events.borrow().clone();
    (result, events)
}

/// Checks that the phase counted up in order to the total file count and returns the last value.
fn assert_complete(events: &[Progress], phase: Phase, files: u64) -> Progress {
    let steps: Vec<_> = events.iter().filter(|p| p.phase == phase).collect();
    for p in &steps {
        assert_eq!(p.amount.total_files, files);
        assert!(p.amount.files <= files);
        assert!(p.amount.total_bytes == 0 || p.amount.bytes <= p.amount.total_bytes);
    }
    assert!(steps.windows(2).all(|w| {
        w[0].amount.files <= w[1].amount.files && w[0].amount.bytes <= w[1].amount.bytes
    }));
    let last = (*steps.last().expect("progress events")).clone();
    assert_eq!(last.amount.files, files, "{phase:?}");
    last
}

#[test]
fn snapshot_and_restore_report_actual_file_counts() {
    let w = Workdir::new("snapshot");
    for i in 0..5 {
        fs::write(w.0.join(format!("{i}.txt")), format!("v{i}")).unwrap();
    }
    fs::create_dir_all(w.0.join(".next")).unwrap();
    fs::write(w.0.join(".next").join("cache"), "ignored").unwrap();
    let repo = Repo::init(&w.0).unwrap();

    let (id, events) = record(|| repo.create_snapshot("first").unwrap());
    let counted = events.iter().rfind(|p| p.phase == Phase::Count).unwrap();
    assert_eq!((counted.amount.files, counted.amount.bytes), (5, 10));
    assert!(events.iter().all(|p| !p.file.contains(".next")));
    assert!(events.iter().any(|p| p.phase == Phase::Scan && p.file == "3.txt"));
    let scanned = assert_complete(&events, Phase::Scan, 5);
    assert_eq!((scanned.amount.bytes, scanned.amount.total_bytes), (10, 10));
    assert_eq!(assert_complete(&events, Phase::Mirror, 5).amount.bytes, 10);

    fs::write(w.0.join("0.txt"), "changed").unwrap();
    let (_, events) = record(|| repo.rollback_with_autosave(id).unwrap());
    // Only changed files are checked and restored.
    assert_complete(&events, Phase::Verify, 1);
    assert_complete(&events, Phase::Restore, 1);

    // Work after reporting has ended does not call the earlier report callback.
    let (_, events) = record(|| ());
    repo.create_snapshot("silent").unwrap();
    assert!(events.is_empty());
}

#[test]
fn storage_move_reports_bytes() {
    for force_copy in [false, true] {
        let w = Workdir::new(if force_copy { "copy" } else { "rename" });
        let (project, old, new) = (w.dir("p"), w.dir("old"), w.dir("new"));
        fs::write(project.join("a.txt"), "content").unwrap();
        Repo::init_central(&project, &old, "p")
            .unwrap()
            .create_snapshot("first")
            .unwrap();

        let plan = plan_move(Some(&old), &new, &[project]).unwrap();
        let (result, events) = record(|| execute_move_with(&plan, &new, force_copy, || Ok(())));
        result.unwrap();
        let files = plan.projects.iter().map(|p| p.files).sum();
        let last = assert_complete(&events, Phase::Move, files);
        assert_eq!(last.amount.bytes, plan.total_bytes);
        assert_eq!(force_copy, events.iter().any(|p| !p.file.is_empty()));
    }
}
