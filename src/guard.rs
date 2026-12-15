// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Restore protection (files and folders). Paths marked "protected" keep their current state no matter
//! which past snapshot is rolled back to. Intended for files where an accidental rollback is fatal,
//! such as production settings, licenses and legal deliverables, to pin them permanently.
//!
//! Stored at `{storage_root}/guard.json`.

use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GuardKind {
    File,
    Folder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardEntry {
    /// Path relative to the project root. '/' separated; folders have no trailing '/'.
    /// Entries stored in another form are normalized to the same form for comparison.
    pub path: String,
    pub kind: GuardKind,
    #[serde(default)]
    pub reason: Option<String>,
    pub created_at: DateTime<Local>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuardList {
    #[serde(default)]
    pub entries: Vec<GuardEntry>,
}

/// Converts a relative path from the UI to snapshot path form (`/` separated). `.` is skipped;
/// parent folders (`..`), absolute paths, drives and names with `:` may point outside the project and are refused.
fn normalize(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in Path::new(raw).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) if !name.to_string_lossy().contains(':') => {
                parts.push(name.to_string_lossy().into_owned());
            }
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Comparison key. On Windows names differing only in case are the same file, so it is lowercased.
fn match_key(raw: &str) -> Option<String> {
    normalize(raw).map(|p| p.to_lowercase())
}

/// If the protection list changes while a rollback is stalled, resuming or reverting it gives a different result.
pub(crate) fn ensure_no_pending_restore(storage_root: &Path) -> Result<()> {
    if crate::restore::PendingRestore::load(storage_root)?.is_some() {
        bail!("{}", crate::tr!("중간에 멈춘 롤백이 있습니다. 이어서 롤백하거나 롤백 전으로 되돌린 뒤 다시 시도하세요.", "A rollback stopped partway. Continue the rollback or return to the state before it, then try again."));
    }
    Ok(())
}

impl GuardList {
    pub fn path_in(storage_root: &Path) -> PathBuf {
        storage_root.join("guard.json")
    }

    /// Reading a corrupted file as an empty list would roll back without protection or overwrite it with an empty list,
    /// so the last saved copy is read or an error is returned. With the copy, a stalled rollback can still resume or revert.
    pub fn load(storage_root: &Path) -> Result<Self> {
        let p = Self::path_in(storage_root);
        Ok(crate::central::durable::load_json_with_backup(&p, crate::lang::pick("복원 방지 목록", "restore protection list"))?.unwrap_or_default())
    }

    /// Not saved if an entry points outside the project or a rollback is stalled.
    pub fn save(&self, storage_root: &Path) -> Result<()> {
        for e in &self.entries {
            if normalize(&e.path).is_none() {
                bail!("{}", crate::tr!("보호할 수 없는 경로입니다: {:?}", "This path cannot be protected: {:?}", e.path));
            }
        }
        ensure_no_pending_restore(storage_root)?;
        // Parent folders are not created, so a moved storage folder is not recreated at the old location.
        crate::central::durable::save_json_with_backup(&Self::path_in(storage_root), self)
    }

    /// Is the given relative path protected?
    /// A file entry matches exactly; a folder entry covers "the folder itself and everything under it".
    /// Both the registered paths and `rel_path` are normalized and compared case-insensitively.
    pub fn is_protected(&self, rel_path: &str) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let Some(rel) = match_key(rel_path) else {
            return false;
        };
        self.entries.iter().any(|e| {
            let Some(key) = match_key(&e.path) else {
                return false;
            };
            match e.kind {
                GuardKind::File => rel == key,
                GuardKind::Folder => {
                    rel == key || (rel.len() > key.len() && rel.starts_with(&key) && rel.as_bytes()[key.len()] == b'/')
                }
            }
        })
    }

    /// The path is stored as a `/` separated relative path. Invalid paths are kept as is and `save` refuses them.
    pub fn add_file(&mut self, path: String, reason: Option<String>) {
        self.add(path, GuardKind::File, reason);
    }

    pub fn add_folder(&mut self, path: String, reason: Option<String>) {
        self.add(path, GuardKind::Folder, reason);
    }

    fn add(&mut self, path: String, kind: GuardKind, reason: Option<String>) {
        let path = normalize(&path).unwrap_or(path);
        self.remove(&path);
        self.entries.push(GuardEntry {
            path,
            kind,
            reason,
            created_at: Local::now(),
        });
    }

    /// Removes every entry pointing to the same path, even if form and case differ.
    pub fn remove(&mut self, path: &str) {
        let raw = path.trim_end_matches(['/', '\\']);
        let key = match_key(path);
        self.entries.retain(|e| {
            e.path != raw && (key.is_none() || match_key(&e.path) != key)
        });
    }
}
