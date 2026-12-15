// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for reading and saving many files concurrently. Uses only temporary folders.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use foldersvn::assemble::Archive;
use foldersvn::progress::{self, Phase};
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-parallel-{name}-{}", std::process::id()));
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

fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.unwrap();
        let rel = entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if entry.file_type().is_file() && !rel.starts_with(".foldersvn") {
            out.insert(rel, fs::read(entry.path()).unwrap());
        }
    }
    out
}

/// With many identical files, several threads save the same backup data concurrently.
#[test]
fn identical_files_saved_at_the_same_time() {
    let w = Workdir::new("same");
    let project = w.dir("project");
    for n in 0..600 {
        let dir = project.join(format!("d{}", n % 7));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("f{n}.txt")), format!("content {}", n % 5)).unwrap();
    }
    let big: Vec<u8> = (0..3_000_000u32).map(|n| (n % 241) as u8).collect();
    fs::write(project.join("big.bin"), &big).unwrap();

    let repo = Repo::init(&project).unwrap();
    repo.create_snapshot("1").unwrap();
    let storage = repo.storage_root();
    let leftovers: Vec<_> = walkdir::WalkDir::new(storage)
        .into_iter()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let blobs = walkdir::WalkDir::new(storage.join("objects"))
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .count();
    assert_eq!(blobs, 6);

    let store = Archive::open(storage).unwrap();
    let plan = store.plan_assembly(1).unwrap();
    assert!(plan.damaged.is_empty());
    let dest = w.0.join("dest");
    store.assemble(&plan, &dest, false, &[]).unwrap();
    assert_eq!(files(&dest), files(&project));
    assert_eq!(files(&storage.join("latest")), files(&project));
}

#[test]
fn progress_counts_every_file_once() {
    let w = Workdir::new("progress");
    let project = w.dir("project");
    for n in 0..300 {
        fs::write(project.join(format!("f{n}.txt")), n.to_string()).unwrap();
    }
    let repo = Repo::init(&project).unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    let reporter = move |p: progress::Progress| log.borrow_mut().push((p.phase, p.amount));
    progress::with_reporter(reporter, || repo.create_snapshot("1").unwrap());

    for phase in [Phase::Scan, Phase::Mirror] {
        let amounts: Vec<_> = seen.borrow().iter().filter(|(p, _)| *p == phase).map(|(_, a)| a.clone()).collect();
        assert!(amounts.windows(2).all(|w| w[0].files <= w[1].files), "{phase:?}");
        let last = amounts.last().unwrap();
        assert_eq!((last.files, last.total_files), (300, 300), "{phase:?}");
    }
}

/// Locked files are mixed in: the rest are processed, only failed files are reported, and they are retried next time.
#[cfg(windows)]
#[test]
fn unreadable_file_among_many() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = Workdir::new("locked");
    let project = w.dir("project");
    for n in 0..200 {
        fs::write(project.join(format!("f{n:03}.txt")), n.to_string()).unwrap();
    }
    let repo = Repo::init(&project).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(project.join("f150.txt"))
        .unwrap();
    let error = repo.create_snapshot("1").unwrap_err().to_string();
    assert!(error.contains("f150.txt"), "{error}");
    assert!(repo.snapshots.list().unwrap().is_empty());
    drop(lock);

    assert_eq!(repo.create_snapshot("1").unwrap(), 1);
    assert_eq!(repo.snapshots.load(1).unwrap().files.len(), 200);
}
