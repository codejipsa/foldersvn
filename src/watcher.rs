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

/// 저장 중인 파일이 잠깐 잠기는 것은 흔하므로, 재시도까지 실패해야 알린다.
const FAILURES_BEFORE_NOTICE: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Saved(u64),
    /// 확인을 마쳤고 저장할 변경이 없다.
    Unchanged,
    /// 백업하지 못했다. 성공할 때까지 계속 다시 시도한다.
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

/// 파일 변경을 감시해 스냅샷을 만들고 결과를 알린다. 실패하면 간격을 늘려가며 다시 시도한다.
/// `check` 를 켜면 파일 변경이 없어도 한 번 확인한다.
pub fn watch_with_events(
    repo: &Repo,
    debounce_secs: u64,
    stop: &AtomicBool,
    check: &AtomicBool,
    on_event: impl FnMut(WatchEvent),
) -> Result<()> {
    watch_with_status(repo, debounce_secs, stop, check, || {}, on_event)
}

/// `watch_with_events` 와 같고, 바뀐 파일을 확인하기 시작할 때마다 `on_start` 를 호출한다.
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
        // 파일 변경이 없어도 중지 신호와 재시도 시각을 확인할 수 있도록 대기 시간을 제한한다.
        let mut note = match rx.recv_timeout(STOP_CHECK_INTERVAL) {
            Ok(Ok(events)) => {
                // 설정을 읽지 못하면 걸러내지 않는다. 이어지는 스냅샷이 실패하면서 원인을 알린다.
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
            // 감시 오류가 나면 변경 이벤트를 놓쳤을 수 있으므로 전체를 확인한다.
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
