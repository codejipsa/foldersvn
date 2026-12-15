// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::Result;
use notify::RecursiveMode;
use notify_debouncer_mini::new_debouncer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::repo::Repo;

const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(500);
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(3);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

/// Files being saved are often locked briefly, so report only if the retry also fails.
const FAILURES_BEFORE_NOTICE: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Saved(u64),
    /// Check finished; no changes to save.
    Unchanged,
    /// Backup failed. Retries until it succeeds.
    Failed(String),
}

pub fn watch(repo: Repo, debounce_secs: u64) -> Result<()> {
    watch_with_callback(repo, debounce_secs, Arc::new(AtomicBool::new(false)), |_| {})
}

pub fn watch_with_callback<F>(
    repo: Repo,
    debounce_secs: u64,
    stop: Arc<AtomicBool>,
    mut on_snapshot: F,
) -> Result<()>
where
    F: FnMut(u64) + Send + 'static,
{
    let check = AtomicBool::new(false);
    watch_with_events(&repo, debounce_secs, &stop, &check, |event| {
        if let WatchEvent::Saved(id) = event {
            on_snapshot(id);
        }
    })
}

/// Watches for file changes, creates snapshots and reports the result. On failure, retries with increasing intervals.
/// With `check` enabled, checks once even when no files have changed.
pub fn watch_with_events(
    repo: &Repo,
    debounce_secs: u64,
    stop: &AtomicBool,
    check: &AtomicBool,
    on_event: impl FnMut(WatchEvent),
) -> Result<()> {
    watch_with_status(repo, debounce_secs, stop, check, || {}, on_event)
}

/// Same as `watch_with_events`, and calls `on_start` each time checking of changed files begins.
pub fn watch_with_status(
    repo: &Repo,
    debounce_secs: u64,
    stop: &AtomicBool,
    check: &AtomicBool,
    mut on_start: impl FnMut(),
    mut on_event: impl FnMut(WatchEvent),
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let mut debouncer = new_debouncer(Duration::from_secs(debounce_secs), tx)?;
    debouncer
        .watcher()
        .watch(&repo.root, RecursiveMode::Recursive)?;

    println!("[foldersvn] 감시 시작: {:?}", repo.root);

    let mut failures = 0;
    let mut retry_delay = FIRST_RETRY_DELAY;
    let mut retry_at: Option<Instant> = None;

    while !stop.load(Ordering::Relaxed) {
        // Bound the wait so the stop signal and retry time are checked even when no files change.
        let mut note = match rx.recv_timeout(STOP_CHECK_INTERVAL) {
            Ok(Ok(events)) => {
                // If the settings cannot be read, nothing is filtered. The following snapshot fails and reports the cause.
                let excluded = repo.policy().unwrap_or_default().filter();
                let n = events
                    .iter()
                    .filter(|e| {
                        e.path.strip_prefix(&repo.root).is_ok_and(|rel| {
                            !repo.is_ignored_path(rel)
                                && !excluded.matches(&rel.to_string_lossy().replace('\\', "/"))
                        })
                    })
                    .count();
                (n > 0).then(|| format!("자동 스냅샷 ({n}개 변경 이벤트)"))
            }
            // A watcher error may mean change events were lost, so check everything.
            Ok(Err(e)) => {
                eprintln!("[foldersvn] 감시 오류: {e:?}");
                Some("자동 스냅샷 (감시 오류 후 확인)".to_string())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let requested = check.swap(false, Ordering::Relaxed);
        if note.is_none() && (requested || retry_at.is_some_and(|at| Instant::now() >= at)) {
            note = Some("자동 스냅샷 (다시 확인)".to_string());
        }
        let Some(note) = note else {
            continue;
        };

        on_start();
        match repo.create_auto_snapshot(note) {
            Ok(saved) => {
                failures = 0;
                retry_delay = FIRST_RETRY_DELAY;
                retry_at = None;
                if let Some(id) = saved {
                    println!("[foldersvn] 스냅샷 #{id} 저장");
                }
                on_event(saved.map_or(WatchEvent::Unchanged, WatchEvent::Saved));
            }
            Err(e) => {
                eprintln!("[foldersvn] 스냅샷 실패: {e:#}");
                failures += 1;
                retry_at = Some(Instant::now() + retry_delay);
                retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
                if failures >= FAILURES_BEFORE_NOTICE {
                    on_event(WatchEvent::Failed(format!("{e:#}")));
                }
            }
        }
    }
    Ok(())
}
