// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Watcher start/stop tests. Uses temp folders only.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use foldersvn::repo::Repo;
use foldersvn::watcher::{WatchEvent, watch_with_callback, watch_with_events};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-watcher-{name}-{}", std::process::id()));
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

#[test]
fn change_after_start_creates_snapshot_and_stop_ends_watching() {
    let w = Workdir::new("change");
    let file = w.0.join("a.txt");
    fs::write(&file, "v1").unwrap();
    let repo = Repo::init(&w.0).unwrap();
    assert_eq!(repo.create_snapshot("first").unwrap(), 1);

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let (tx, rx) = mpsc::channel();
    let watcher = thread::spawn(move || {
        watch_with_callback(repo, 1, thread_stop, move |id| {
            let _ = tx.send(id);
        })
    });

    thread::sleep(Duration::from_millis(500));
    fs::write(&file, "changed").unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), 2);

    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap().unwrap();

    fs::write(&file, "after stop").unwrap();
    thread::sleep(Duration::from_secs(3));
    let repo = Repo::open(&w.0).unwrap();
    assert_eq!(repo.snapshots.list().unwrap(), vec![1, 2]);
}

/// Must respond to the stop signal without file changes, so unregistering or storage relocation does not hang.
#[test]
fn idle_watcher_stops_without_file_events() {
    let w = Workdir::new("idle");
    let repo = Repo::init(&w.0).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let watcher = thread::spawn(move || watch_with_callback(repo, 1, thread_stop, |_| {}));

    thread::sleep(Duration::from_millis(500));
    stop.store(true, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !watcher.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(watcher.is_finished());
    watcher.join().unwrap().unwrap();
}

/// A failure caused by a locked file is reported, and once the lock is released it saves even without file changes.
#[cfg(windows)]
#[test]
fn locked_file_is_reported_and_saved_after_unlock() {
    use std::os::windows::fs::OpenOptionsExt;

    let w = Workdir::new("locked");
    fs::write(w.0.join("a.txt"), "v1").unwrap();
    let repo = Repo::init(&w.0).unwrap();
    repo.create_snapshot("first").unwrap();
    fs::write(w.0.join("busy.txt"), "busy").unwrap();
    let busy = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(w.0.join("busy.txt"))
        .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let (tx, rx) = mpsc::channel();
    let watcher = thread::spawn(move || {
        let check = AtomicBool::new(true);
        watch_with_events(&repo, 1, &thread_stop, &check, move |event| {
            let _ = tx.send(event);
        })
    });

    match rx.recv_timeout(Duration::from_secs(15)).unwrap() {
        WatchEvent::Failed(message) => assert!(message.contains("busy.txt"), "{message}"),
        other => panic!("unexpected event: {other:?}"),
    }
    assert_eq!(Repo::open(&w.0).unwrap().snapshots.list().unwrap(), vec![1]);

    drop(busy);
    let deadline = Instant::now() + Duration::from_secs(30);
    let saved = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if let WatchEvent::Saved(id) = rx.recv_timeout(left).unwrap() {
            break id;
        }
    };
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
    let repo = Repo::open(&w.0).unwrap();
    assert!(repo.snapshots.load(saved).unwrap().files.contains_key("busy.txt"));
}
