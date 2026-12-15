// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Runs per-file work on several threads.
//!
//! Creating small files one at a time is dominated by waiting on the file system and antivirus scans,
//! so handling several files at once uses the disk more efficiently. Progress reporting is registered
//! per thread, so results are received on the calling thread.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;

/// Maximum number of files processed at once. More is slower on hard disks.
const MAX_THREADS: usize = 8;
/// Below this, creating threads costs more than it saves.
const MIN_ITEMS: usize = 32;
/// Total size of files that may be in memory at once. Larger files are processed alone.
const MEMORY_BUDGET: u64 = 256 * 1024 * 1024;
/// Files larger than this are read in small buffers instead of loaded fully into memory.
pub(crate) const STREAM_THRESHOLD: u64 = 8 * 1024 * 1024;
/// Share taken by one file read in chunks. The buffer is small, but reading many large files at once
/// makes the disk head seek back and forth and is slower, so at most 4 are read at once.
const STREAMED_SHARE: u64 = MEMORY_BUDGET / 4;

/// Value to pass as `size` to `for_each` when processing a file of `size` bytes.
pub(crate) fn file_weight(size: u64) -> u64 {
    if size > STREAM_THRESHOLD {
        STREAMED_SHARE
    } else {
        size
    }
}

/// Runs `work` for each of `items` and passes results to `done` on the calling thread in completion order.
/// `size` is the amount a task loads into memory; the concurrent total never exceeds `MEMORY_BUDGET`.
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
                    // The share must be returned even if a task panics, or other threads wait forever.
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

/// Marks the current thread as doing work nobody waits on, such as watching or schedules. Only on such
/// threads is heavy work lowered to background mode. Work started directly, such as a rollback, is not lowered.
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

/// Lowers the current thread to background mode during heavy work so CPU and disk I/O of other
/// programs in use are served first. Dropping the return value restores it. Calling again on an
/// already lowered thread does nothing, and the outer call does the restore.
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

    /// Returns false because the call fails if already in background mode.
    pub(super) fn begin_background() -> bool {
        // SAFETY: GetCurrentThread returns a pseudo handle that need not be closed.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) != 0 }
    }

    pub(super) fn end_background() {
        // SAFETY: called only on the same thread where begin_background succeeded.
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
