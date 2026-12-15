// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Initial confirmation state and backup exclude list.
//!
//! Stored in `{storage_root}/backup_policy.json`. A missing file means already confirmed with no
//! excludes. Re-read on every operation so a `Repo` held open by the watcher thread sees changes at once.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPolicy {
    /// Before initial confirmation, no automatic snapshots are made after the first snapshot.
    #[serde(default)]
    pub awaiting_baseline: bool,
    /// Paths relative to the project root. A folder excludes everything below it.
    #[serde(default)]
    pub excluded: BTreeSet<String>,
    /// Incremented each time backup data is deleted. When it changes, the hash cache, which may
    /// point at deleted data, must be discarded.
    #[serde(default)]
    pub objects_generation: u64,
    /// Highest snapshot number recorded at deletion. Used so deleted numbers are never reused.
    #[serde(default)]
    pub last_snapshot_id: u64,
    /// If true, the `latest` copy for Explorer is not created.
    #[serde(default)]
    pub mirror_disabled: bool,
    /// If true, changes made while the app was off are not checked at startup. Live watching continues.
    #[serde(default)]
    pub skip_startup_check: bool,
}

impl BackupPolicy {
    pub fn path_in(storage_root: &Path) -> PathBuf {
        storage_root.join("backup_policy.json")
    }

    /// Treating a corrupt file as default would save excluded files again, so an error is returned.
    pub fn load(storage_root: &Path) -> Result<Self> {
        let path = Self::path_in(storage_root);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| crate::tr!("백업 설정을 읽을 수 없습니다: {path:?}", "Cannot read the backup settings: {path:?}")),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("read {path:?}")),
        }
    }

    pub fn save(&self, storage_root: &Path) -> Result<()> {
        let path = Self::path_in(storage_root);
        let tmp = path.with_extension("tmp");
        let mut file = fs::File::create(&tmp).with_context(|| format!("create {tmp:?}"))?;
        file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path).with_context(|| format!("rename {tmp:?}"))
    }

    pub fn filter(&self) -> PathFilter {
        PathFilter::new(&self.excluded)
    }
}

/// Prefixed to an exclude entry, it marks an exception: "back up this path inside an excluded folder".
/// The character is invalid in Windows file names, so it cannot be confused with a real name.
pub const INCLUDE_PREFIX: char = '|';

/// Exclude matching. Case-insensitive, since names differing only in case are the same file on Windows.
///
/// The deepest rule on the path itself or a parent applies. An exception inside an excluded folder
/// (`|path`) is backed up again, and can itself contain further excludes.
#[derive(Default)]
pub struct PathFilter {
    excluded: HashSet<String>,
    included: HashSet<String>,
}

impl PathFilter {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a String>) -> Self {
        let mut filter = Self::default();
        for path in paths {
            filter.insert(path);
        }
        filter
    }

    fn insert(&mut self, path: &str) {
        match path.strip_prefix(INCLUDE_PREFIX) {
            Some(rest) => self.included.insert(rest.to_lowercase()),
            None => self.excluded.insert(path.to_lowercase()),
        };
    }

    pub fn is_empty(&self) -> bool {
        self.excluded.is_empty()
    }

    /// Checks whether a path is excluded. An excluded folder that contains exceptions is not itself
    /// excluded: it is walked so the exceptions are backed up, and the rest is excluded per entry.
    pub fn matches(&self, rel: &str) -> bool {
        if self.excluded.is_empty() {
            return false;
        }
        let rel = rel.to_lowercase();
        if !self.rule_excludes(&rel) {
            return false;
        }
        let prefix = format!("{rel}/");
        !self.included.iter().any(|inc| inc.starts_with(&prefix))
    }

    /// Whether the deepest rule on the path itself or its parents is an exclude.
    fn rule_excludes(&self, rel: &str) -> bool {
        let ends = rel.match_indices('/').map(|(end, _)| end).chain([rel.len()]);
        let mut excluded = false;
        for end in ends {
            let part = &rel[..end];
            if self.excluded.contains(part) {
                excluded = true;
            }
            if self.included.contains(part) {
                excluded = false;
            }
        }
        excluded
    }
}

/// Normalizes paths from the UI and drops entries that change nothing (excludes inside an already
/// excluded folder, exceptions outside one). If a path has both an exclude and an exception, exclude wins.
/// Paths pointing at the whole project root or outside it are rejected.
pub fn normalize_excluded(paths: &[String]) -> Result<BTreeSet<String>> {
    let mut normalized = Vec::new();
    for raw in paths {
        let (include, body) = match raw.strip_prefix(INCLUDE_PREFIX) {
            Some(rest) => (true, rest),
            None => (false, raw.as_str()),
        };
        let mut parts = Vec::new();
        for part in Path::new(body).components() {
            match part {
                Component::Normal(name)
                    if !name.to_string_lossy().contains([':', INCLUDE_PREFIX]) =>
                {
                    parts.push(name.to_string_lossy());
                }
                _ => bail!("{}", crate::tr!("제외할 수 없는 경로입니다: {raw:?}", "This path cannot be excluded: {raw:?}")),
            }
        }
        if parts.is_empty() {
            bail!("{}", crate::tr!("제외할 수 없는 경로입니다: {raw:?}", "This path cannot be excluded: {raw:?}"));
        }
        // At the same depth, excludes go before exceptions.
        normalized.push((parts.len(), include, parts.join("/")));
    }

    // Parents must go first so it is known whether a child path already has the same state.
    normalized.sort();
    let mut result = BTreeSet::new();
    let mut filter = PathFilter::default();
    for (_, include, path) in normalized {
        let key = path.to_lowercase();
        let excluded_now = filter.rule_excludes(&key);
        if include {
            if excluded_now && !filter.excluded.contains(&key) {
                filter.included.insert(key);
                result.insert(format!("{INCLUDE_PREFIX}{path}"));
            }
        } else if !excluded_now {
            filter.excluded.insert(key);
            result.insert(path);
        }
    }
    Ok(result)
}
