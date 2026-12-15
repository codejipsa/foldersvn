// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::central::durable;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreAction {
    pub ts: DateTime<Local>,
    pub target_id: u64,
    /// Snapshot created to keep the state right before the rollback. None if skipped because nothing changed.
    #[serde(default)]
    pub autosave_id: Option<u64>,
    /// Snapshot id actually restored on undo. The autosave id if one was created,
    /// otherwise the latest snapshot id before the rollback. None if neither exists.
    #[serde(default)]
    pub pre_rollback_ref: Option<u64>,
    #[serde(default)]
    pub target_note: Option<String>,
    /// File paths when only selected files were restored. None for a full rollback.
    /// Undo/redo apply to the same scope.
    #[serde(default)]
    pub selected_paths: Option<Vec<String>>,
}

/// Bidirectional chain of restore actions (rollback/undo/redo).
///
/// cursor is the index of the most recently performed restore action.
///  - cursor = -1 → every action undone. Only redo is possible
///  - cursor = actions.len()-1 → at the end. Only undo is possible
///  - in between → both are possible
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreLog {
    #[serde(default = "default_cursor")]
    pub cursor: i64,
    #[serde(default)]
    pub actions: Vec<RestoreAction>,
}

fn default_cursor() -> i64 {
    -1
}

impl Default for RestoreLog {
    fn default() -> Self {
        Self {
            cursor: -1,
            actions: vec![],
        }
    }
}

impl RestoreLog {
    pub fn path_in(foldersvn_dir: &Path) -> PathBuf {
        foldersvn_dir.join("restore_log.json")
    }

    /// Reading a damaged record as empty would silently lose undo history, so the copy is read or an error is returned.
    pub fn load(foldersvn_dir: &Path) -> Result<Self> {
        let p = Self::path_in(foldersvn_dir);
        Ok(durable::load_json_with_backup(&p, crate::lang::pick("롤백 되돌리기 기록", "rollback undo history"))?.unwrap_or_default())
    }

    pub fn save(&self, foldersvn_dir: &Path) -> Result<()> {
        // The parent folder is not created, so a moved storage folder is not recreated at its old location.
        durable::save_json_with_backup(&Self::path_in(foldersvn_dir), self)
    }

    pub fn can_undo(&self) -> bool {
        self.cursor >= 0 && (self.cursor as usize) < self.actions.len()
    }

    pub fn can_redo(&self) -> bool {
        (self.cursor + 1) < self.actions.len() as i64
    }

    pub fn undo_target(&self) -> Option<&RestoreAction> {
        if !self.can_undo() {
            return None;
        }
        self.actions.get(self.cursor as usize)
    }

    pub fn redo_target(&self) -> Option<&RestoreAction> {
        if !self.can_redo() {
            return None;
        }
        self.actions.get((self.cursor + 1) as usize)
    }

    /// Called when a new rollback action occurs.
    /// The redo chain after the current cursor is discarded.
    pub fn push_rollback(
        &mut self,
        target_id: u64,
        autosave_id: Option<u64>,
        pre_rollback_ref: Option<u64>,
        target_note: Option<String>,
        selected_paths: Option<Vec<String>>,
    ) {
        // Remove actions after cursor (a new branch invalidates the old redo chain)
        let keep = (self.cursor + 1).max(0) as usize;
        self.actions.truncate(keep);
        self.actions.push(RestoreAction {
            ts: Local::now(),
            target_id,
            autosave_id,
            pre_rollback_ref,
            target_note,
            selected_paths,
        });
        self.cursor = self.actions.len() as i64 - 1;
    }

    /// Removes records that need a snapshot being deleted and returns how many were removed. Records can only
    /// run in order, so records that would have to pass through them from the current position are removed too.
    pub fn forget_snapshots(&mut self, ids: &BTreeSet<u64>) -> usize {
        let is_usable = |action: &RestoreAction| {
            let needed = [Some(action.target_id), action.autosave_id, action.pre_rollback_ref];
            !needed.iter().flatten().any(|id| ids.contains(id))
        };
        let before = self.actions.len();
        let split = usize::try_from(self.cursor + 1).unwrap_or(0).min(before);
        let redo = self.actions.split_off(split);
        let unusable = self.actions.iter().rposition(|action| !is_usable(action));
        self.actions.drain(..unusable.map_or(0, |i| i + 1));
        self.cursor = self.actions.len() as i64 - 1;
        self.actions.extend(redo.into_iter().take_while(is_usable));
        before - self.actions.len()
    }

    /// Undo step: move the cursor back one.
    pub fn step_back(&mut self) {
        if self.can_undo() {
            self.cursor -= 1;
        }
    }

    /// Redo step: move the cursor forward one.
    pub fn step_forward(&mut self) {
        if self.can_redo() {
            self.cursor += 1;
        }
    }
}

/// Kind of rollback in progress. On resume, the undo history is updated the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RestoreKind {
    Rollback,
    Undo,
    Redo,
}

/// Rollback that has started modifying original files. Deleted on completion, so if present it stopped midway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRestore {
    pub kind: RestoreKind,
    pub target_id: u64,
    #[serde(default)]
    pub selected: Option<Vec<String>>,
    /// Snapshot holding the state right before the original was modified. `Back to before rollback` restores to it.
    pub saved_id: u64,
    pub started: DateTime<Local>,
}

impl PendingRestore {
    pub fn path_in(storage_root: &Path) -> PathBuf {
        storage_root.join("restore_pending.json")
    }

    /// Treating a damaged record as absent would miss a stalled rollback, so an error is returned.
    pub fn load(storage_root: &Path) -> Result<Option<Self>> {
        let path = Self::path_in(storage_root);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| crate::tr!("롤백 진행 기록을 읽을 수 없습니다: {path:?}", "Cannot read the rollback progress record: {path:?}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {path:?}")),
        }
    }

    /// Must be on disk before the original is modified to survive a power loss.
    pub fn save(&self, storage_root: &Path) -> Result<()> {
        durable::write_file(&Self::path_in(storage_root), &serde_json::to_vec_pretty(self)?)
    }

    pub fn clear(storage_root: &Path) -> Result<()> {
        match fs::remove_file(Self::path_in(storage_root)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreStatus {
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_hint: Option<String>,
    pub redo_hint: Option<String>,
    /// Rollback stopped midway. While present, it must be resumed or reverted before another rollback.
    #[serde(default)]
    pub pending: Option<PendingRestore>,
}
