// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Progress reporting for long-running operations.
//!
//! The reporter is registered per thread. Threads without one (auto watch, CLI) do nothing,
//! so callbacks need not be passed through every layer of functions.

use std::cell::RefCell;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Counting files and size. Totals are still 0.
    Count,
    /// Reading the list of saved snapshots. Counts snapshots instead of files.
    Check,
    /// Checks files and, when taking a snapshot, stores new content.
    Scan,
    /// Updates the `latest/` copy viewable in Explorer.
    Mirror,
    /// Verifies backup data before modifying the original.
    Verify,
    Restore,
    /// Assembles the selected snapshot's files into an empty folder.
    Assemble,
    /// Deletes unused backup data.
    Clean,
    /// Moving storage folder data.
    Move,
    /// Copies the storage folder to another folder.
    Backup,
    /// 2026-12-03: Moves the original source to another volume, then deletes the old folder.
    Tidy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Amount {
    pub files: u64,
    pub total_files: u64,
    pub bytes: u64,
    /// 0 in stages where the total size is not known in advance.
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub amount: Amount,
    /// File just processed or in progress. Empty at the start and end of a stage.
    pub file: String,
}

type Reporter = Rc<dyn Fn(Progress)>;

thread_local! {
    static REPORTER: RefCell<Option<Reporter>> = const { RefCell::new(None) };
}

/// Sends the current thread's progress to `reporter` while `work` runs.
pub fn with_reporter<T>(reporter: impl Fn(Progress) + 'static, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Reporter>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REPORTER.with(|r| *r.borrow_mut() = self.0.take());
        }
    }

    let previous = REPORTER.with(|r| r.borrow_mut().replace(Rc::new(reporter)));
    let _restore = Restore(previous);
    work()
}

pub(crate) fn is_active() -> bool {
    REPORTER.with(|r| r.borrow().is_some())
}

pub(crate) fn report(phase: Phase, amount: &Amount, file: &str) {
    let reporter = REPORTER.with(|r| r.borrow().clone());
    if let Some(reporter) = reporter {
        reporter(Progress {
            phase,
            amount: amount.clone(),
            file: file.to_string(),
        });
    }
}
