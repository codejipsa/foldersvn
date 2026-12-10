// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 파일 단위 작업을 여러 스레드로 나눠 실행한다.
//!
//! 작은 파일을 하나씩 만들면 파일 시스템과 백신 검사를 기다리는 시간이 대부분이므로, 여러 파일을
//! 동시에 처리하면 디스크를 더 효율적으로 쓴다. 진행 상황 보고는 스레드별로 등록되므로 결과는
//! 호출한 스레드에서 받는다.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;

/// 동시에 처리할 최대 파일 수. 많으면 하드디스크에서 오히려 느려진다.
const MAX_THREADS: usize = 8;
/// 이보다 적으면 스레드를 만드는 비용이 더 크다.
const MIN_ITEMS: usize = 32;
/// 동시에 메모리에 올릴 수 있는 파일 크기의 합. 더 큰 파일은 혼자 처리한다.
const MEMORY_BUDGET: u64 = 256 * 1024 * 1024;
/// 이보다 큰 파일은 메모리에 모두 올리지 않고 작은 버퍼로 나눠 읽는다.
pub(crate) const STREAM_THRESHOLD: u64 = 8 * 1024 * 1024;
/// 나눠 읽는 파일 하나의 몫. 버퍼는 작지만, 큰 파일을 동시에 많이 읽으면 디스크 헤드가 오가며
/// 오히려 느려지므로 동시에 4개까지만 읽게 한다.
const STREAMED_SHARE: u64 = MEMORY_BUDGET / 4;

/// 크기가 `size` 인 파일을 처리할 때 `for_each` 의 `size` 로 넘길 값.
pub(crate) fn file_weight(size: u64) -> u64 {
    if size > STREAM_THRESHOLD {
        STREAMED_SHARE
    } else {
        size
    }
}

/// `items` 마다 `work` 를 실행하고, 끝나는 순서대로 호출한 스레드에서 `done` 에 넘긴다.
/// `size` 는 작업이 메모리에 올릴 크기이며, 동시에 처리하는 합이 `MEMORY_BUDGET` 을 넘지 않는다.
pub(crate) fn for_each<T, R>(
    items: &[T],
    size: impl Fn(&T) -> u64 + Sync,
    work: impl Fn(&T) -> R + Sync,
    mut done: impl FnMut(usize, R),
) where
    T: Sync,
    R: Send,
{
    let threads = thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_THREADS)
        .min(items.len() / MIN_ITEMS + 1);
    if threads <= 1 {
        for (i, item) in items.iter().enumerate() {
            done(i, work(item));
        }
        return;
    }

    let automatic = is_automatic_thread();
    let next = AtomicUsize::new(0);
    let budget = Budget::default();
    let (sender, results) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..threads {
            let (sender, next, budget) = (sender.clone(), &next, &budget);
            let (size, work) = (&size, &work);
            scope.spawn(move || {
                if automatic {
                    mark_automatic_thread();
                }
                let _background = background();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let reserved = budget.acquire(size(item));
                    // 작업이 패닉해도 몫을 돌려줘야 다른 스레드가 끝없이 기다리지 않는다.
                    let release = Release(budget, reserved);
                    let result = work(item);
                    drop(release);
                    if sender.send((i, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        for (i, result) in results {
            done(i, result);
        }
    });
}

struct Release<'a>(&'a Budget, u64);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

thread_local! {
    static AUTOMATIC: Cell<bool> = const { Cell::new(false) };
}

/// 현재 스레드가 감시·일정처럼 사용자가 기다리지 않는 작업을 한다고 표시한다. 이런 스레드에서만
/// 무거운 작업을 백그라운드 모드로 낮춘다. 사용자가 직접 시작한 롤백 같은 작업은 낮추지 않는다.
pub fn mark_automatic_thread() {
    AUTOMATIC.with(|automatic| automatic.set(true));
}

fn is_automatic_thread() -> bool {
    AUTOMATIC.with(|automatic| automatic.get())
}

#[derive(Default)]
struct Budget {
    used: Mutex<u64>,
    freed: Condvar,
}

impl Budget {
    fn acquire(&self, size: u64) -> u64 {
        let size = size.min(MEMORY_BUDGET);
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        while *used + size > MEMORY_BUDGET {
            used = self.freed.wait(used).unwrap_or_else(|e| e.into_inner());
        }
        *used += size;
        size
    }

    fn release(&self, size: u64) {
        *self.used.lock().unwrap_or_else(|e| e.into_inner()) -= size;
        self.freed.notify_all();
    }
}

/// 무거운 작업을 하는 동안 현재 스레드를 백그라운드 모드로 낮춘다. 사용자가 쓰는 다른 프로그램의
/// CPU 와 디스크 입출력을 먼저 처리하게 한다. 반환값을 놓으면 원래대로 돌아간다. 이미 낮춘
/// 스레드에서 다시 호출하면 아무것도 하지 않고, 원래대로 돌리는 것도 바깥 호출이 한다.
pub(crate) fn background() -> Background {
    if !is_automatic_thread() {
        return Background(false);
    }
    Background(sys::begin_background())
}

pub(crate) struct Background(bool);

impl Drop for Background {
    fn drop(&mut self) {
        if self.0 {
            sys::end_background();
        }
    }
}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        THREAD_MODE_BACKGROUND_END,
    };

    /// 이미 백그라운드 모드이면 실패하므로 false 를 반환한다.
    pub(super) fn begin_background() -> bool {
        // SAFETY: GetCurrentThread 는 닫을 필요 없는 의사 핸들을 반환한다.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) != 0 }
    }

    pub(super) fn end_background() {
        // SAFETY: begin_background 가 성공한 같은 스레드에서만 호출된다.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
        }
    }
}

#[cfg(not(windows))]
mod sys {
    pub(super) fn begin_background() -> bool {
        false
    }

    pub(super) fn end_background() {}
}
