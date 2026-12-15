// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for concurrent operations, build output exclusion and change counts. Uses only temporary folders.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join(format!("foldersvn-concurrency-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Concurrent saves from separately opened `Repo`s must not reuse numbers or lose snapshots.
#[test]
fn parallel_snapshots_get_unique_ids() {
    let w = Workdir::new("ids");
    fs::write(w.0.join("a.txt"), "v1").unwrap();
    Repo::init(&w.0).unwrap();

    let barrier = Arc::new(Barrier::new(6));
    let threads: Vec<_> = (0..6)
        .map(|_| {
            let (path, barrier) = (w.0.clone(), barrier.clone());
            thread::spawn(move || {
                let repo = Repo::open(path).unwrap();
                barrier.wait();
                repo.create_snapshot("parallel").unwrap()
            })
        })
        .collect();
    let ids: BTreeSet<u64> = threads.into_iter().map(|t| t.join().unwrap()).collect();

    assert_eq!(ids, (1..=6).collect());
    assert_eq!(Repo::open(&w.0).unwrap().snapshots.list().unwrap().len(), 6);
}

#[test]
fn exclusive_serializes_instances_and_allows_nested_calls() {
    let w = Workdir::new("exclusive");
    fs::write(w.0.join("a.txt"), "v1").unwrap();
    Repo::init(&w.0).unwrap();

    let running = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(3));
    let threads: Vec<_> = (0..3)
        .map(|_| {
            let (path, running, barrier) = (w.0.clone(), running.clone(), barrier.clone());
            thread::spawn(move || {
                let repo = Repo::open(path).unwrap();
                barrier.wait();
                repo.exclusive(|| {
                    assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0);
                    thread::sleep(Duration::from_millis(50));
                    repo.create_snapshot("nested").unwrap();
                    running.fetch_sub(1, Ordering::SeqCst);
                });
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn generated_dirs_are_neither_saved_nor_restored() {
    let w = Workdir::new("generated");
    let next = w.0.join("web").join(".next");
    fs::create_dir_all(&next).unwrap();
    fs::write(next.join("cache.bin"), "current").unwrap();
    fs::write(w.0.join("a.txt"), "v1").unwrap();
    let repo = Repo::init(&w.0).unwrap();
    repo.create_snapshot("first").unwrap();

    // Reproduce a snapshot created before `.next` was excluded.
    let mut old = repo.snapshots.load(1).unwrap();
    assert_eq!(old.files.keys().collect::<Vec<_>>(), vec!["a.txt"]);
    let hash = repo.objects.save(b"old build").unwrap();
    old.files.insert("web/.next/cache.bin".into(), hash);
    old.id = 2;
    repo.snapshots.save(&old).unwrap();

    assert_eq!(repo.pending_change_count().unwrap(), 0);
    assert_eq!(repo.create_snapshot_if_changed("no change").unwrap(), None);

    fs::write(w.0.join("a.txt"), "v2").unwrap();
    let preview = repo.preview_rollback(2).unwrap();
    assert_eq!(preview.to_modify, vec!["a.txt"]);
    assert!(preview.to_create.is_empty() && preview.to_delete.is_empty());

    repo.rollback_with_autosave(2).unwrap();
    assert_eq!(fs::read_to_string(w.0.join("a.txt")).unwrap(), "v1");
    assert_eq!(
        fs::read_to_string(next.join("cache.bin")).unwrap(),
        "current"
    );
}

/// Even if the change count is queried first, later snapshots must store all file contents.
#[test]
fn pending_count_does_not_affect_saved_contents() {
    let w = Workdir::new("pending");
    let file = w.0.join("a.txt");
    fs::write(&file, "v1").unwrap();
    let repo = Repo::init(&w.0).unwrap();
    repo.create_snapshot("first").unwrap();
    assert_eq!(repo.pending_change_count().unwrap(), 0);

    fs::write(&file, "version two").unwrap();
    fs::write(w.0.join("b.txt"), "new").unwrap();
    assert_eq!(repo.pending_change_count().unwrap(), 2);
    assert_eq!(Repo::open(&w.0).unwrap().pending_change_count().unwrap(), 2);

    let id = repo.create_snapshot("second").unwrap();
    assert_eq!(repo.pending_change_count().unwrap(), 0);
    let snap = repo.snapshots.load(id).unwrap();
    assert_eq!(
        repo.objects.load(&snap.files["a.txt"]).unwrap(),
        b"version two"
    );
    assert_eq!(repo.objects.load(&snap.files["b.txt"]).unwrap(), b"new");
}
