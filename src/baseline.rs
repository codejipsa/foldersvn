// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Initial confirmation: drop unneeded files from the first snapshot and start automatic backup.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::metadata::{Snapshot, empty_folders};
use crate::policy::{PathFilter, normalize_excluded};
use crate::progress::{self, Amount, Phase};
use crate::repo::{Repo, is_generated};

/// File shown on the cleanup screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupFile {
    pub path: String,
    pub size: u64,
    /// Files present in the latest snapshot but missing from the original.
    pub missing: bool,
}

/// What confirming changes. If the value differs from the one the user reviewed, nothing is confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselinePlan {
    pub excluded: BTreeSet<String>,
    /// First snapshot to clean up. None unless the first snapshot is the only one.
    pub snapshot_id: Option<u64>,
    pub kept_files: u64,
    pub removed_files: u64,
    /// Build outputs in `removed_files` that are always excluded.
    pub generated_files: u64,
    /// File count per folder that held build outputs. Shows why files absent from the list are dropped.
    #[serde(default)]
    pub generated_folders: BTreeMap<String, u64>,
    /// Size of the backup data and the `latest` copy to be deleted.
    pub freed_bytes: u64,
    /// Files with no original that cannot be recovered once their backup data is deleted.
    pub missing_originals: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BaselineOutcome {
    pub freed_bytes: u64,
    /// Notice shown when confirmation succeeded but some data could not be deleted.
    pub warnings: Vec<String>,
}

/// Files to drop from the first snapshot, and the backup data only they use.
struct Cleanup {
    /// First snapshot without the dropped files.
    snapshot: Snapshot,
    removed: Vec<String>,
    /// Size per hash.
    objects: BTreeMap<String, u64>,
}

impl Repo {
    /// Returns the current files and the latest snapshot's files with their sizes.
    /// Already excluded files are included so they can be added back.
    pub fn list_backup_files(&self) -> Result<Vec<BackupFile>> {
        let mut files = BTreeMap::new();
        let mut amount = Amount::default();
        progress::report(Phase::Count, &amount, "");
        for entry in self.walk(&PathFilter::default()) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if e.depth() == 0 => return Err(e.into()),
                // An unreadable folder does not prevent cleaning up the rest.
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = self.relative(entry.path())?;
            let size = entry.metadata().map(|md| md.len()).unwrap_or(0);
            amount.files += 1;
            amount.bytes += size;
            progress::report(Phase::Count, &amount, &path);
            files.insert(path, (size, false));
        }
        if let Some(latest) = self.snapshots.latest()? {
            for (path, hash) in latest.files {
                if !is_generated(&path) && !files.contains_key(&path) {
                    let missing = !self.root.join(&path).is_file();
                    files.insert(path, (self.objects.size(&hash).unwrap_or(0), missing));
                }
            }
        }
        Ok(files
            .into_iter()
            .map(|(path, (size, missing))| BackupFile {
                path,
                size,
                missing,
            })
            .collect())
    }

    /// Computes what confirming with `excluded` changes, without modifying anything.
    pub fn plan_baseline(&self, excluded: &[String]) -> Result<BaselinePlan> {
        self.exclusive(|| Ok(self.plan_baseline_locked(excluded)?.0))
    }

    fn plan_baseline_locked(&self, excluded: &[String]) -> Result<(BaselinePlan, Option<Cleanup>)> {
        if !self.policy()?.awaiting_baseline {
            bail!("{}", crate::tr!("이미 최초 확정된 프로젝트입니다.", "This project already has a baseline."));
        }
        let ids = self.snapshots.list()?;
        if ids.is_empty() {
            bail!("{}", crate::tr!("첫 스냅샷이 아직 없습니다. 첫 스냅샷이 저장된 뒤 확정하세요.", "There is no first snapshot yet. Confirm the baseline after the first snapshot is saved."));
        }

        let excluded = normalize_excluded(excluded)?;
        let filter = PathFilter::new(&excluded);
        let mut plan = BaselinePlan {
            excluded,
            snapshot_id: None,
            kept_files: 0,
            removed_files: 0,
            generated_files: 0,
            generated_folders: BTreeMap::new(),
            freed_bytes: 0,
            missing_originals: Vec::new(),
        };
        // Other snapshots may share the same data, so cleanup runs only when the first snapshot is the only one.
        // Nothing is cleaned up if files exist outside the list (e.g. a `.bak` left without its main file).
        let [id] = ids[..] else {
            return Ok((plan, None));
        };
        if !self.snapshots.contains_only(id)? {
            return Ok((plan, None));
        }

        let mut snapshot = self.snapshots.load(id)?;
        let is_removed = |path: &str| filter.matches(path) || is_generated(path);
        let folders = snapshot.folders();
        let (removed, kept): (BTreeMap<_, _>, BTreeMap<_, _>) =
            std::mem::take(&mut snapshot.files)
                .into_iter()
                .partition(|(path, _)| is_removed(path));
        snapshot.files = kept;
        if let Some(mut folders) = folders {
            // Folders emptied by dropping files still exist in the original, so they are recorded as empty folders.
            folders.retain(|path| !is_removed(path));
            let files = snapshot.files.keys();
            snapshot.empty_folders = Some(empty_folders(files, &folders));
        }
        for paths in [
            &mut snapshot.changes.created,
            &mut snapshot.changes.modified,
            &mut snapshot.changes.deleted,
            &mut snapshot.changes.folders_created,
            &mut snapshot.changes.folders_deleted,
        ] {
            paths.retain(|path| !is_removed(path));
        }
        snapshot.excluded = plan.excluded.clone();

        let used: HashSet<&String> = snapshot.files.values().collect();
        let mut objects = BTreeMap::new();
        for (path, hash) in &removed {
            if !used.contains(hash)
                && let Some(size) = self.objects.size(hash)
            {
                objects.insert(hash.clone(), size);
            }
            plan.freed_bytes += file_size(&self.mirror_path(path)).unwrap_or(0);
            if is_generated(path) {
                // Build outputs can be regenerated, so a missing original is not reported.
                plan.generated_files += 1;
                *plan.generated_folders.entry(generated_folder(path)).or_default() += 1;
            } else if !self.root.join(path).is_file() {
                plan.missing_originals.push(path.clone());
            }
        }
        plan.freed_bytes += objects.values().sum::<u64>();
        plan.snapshot_id = Some(id);
        plan.kept_files = snapshot.files.len() as u64;
        plan.removed_files = removed.len() as u64;
        let cleanup = Cleanup {
            snapshot,
            removed: removed.into_keys().collect(),
            objects,
        };
        Ok((plan, Some(cleanup)))
    }

    /// Saves the exclude list, cleans up the first snapshot and allows automatic backup to start.
    /// `approved` must be a result of `plan_baseline`.
    /// If some files have no original, runs only when `discard_missing` is true.
    pub fn confirm_baseline(
        &self,
        approved: &BaselinePlan,
        discard_missing: bool,
    ) -> Result<BaselineOutcome> {
        self.exclusive(|| self.confirm_baseline_locked(approved, discard_missing))
    }

    fn confirm_baseline_locked(
        &self,
        approved: &BaselinePlan,
        discard_missing: bool,
    ) -> Result<BaselineOutcome> {
        crate::store_backup::ensure_not_running(self.storage_root())?;
        let excluded: Vec<String> = approved.excluded.iter().cloned().collect();
        let (plan, cleanup) = self.plan_baseline_locked(&excluded)?;
        if plan != *approved {
            bail!("{}", crate::tr!("확인한 뒤 파일이 달라져 확정하지 않았습니다. 내용을 다시 확인하세요.", "Files changed after the check, so the baseline was not confirmed. Check the contents again."));
        }
        if !plan.missing_originals.is_empty() && !discard_missing {
            bail!("{}", crate::tr!("원본이 없는 파일의 백업본을 지우려면 별도 동의가 필요합니다.", "Deleting backups of files whose source no longer exists needs separate consent."));
        }

        let mut policy = self.policy()?;
        policy.excluded = plan.excluded;
        let mut outcome = BaselineOutcome::default();
        if let Some(cleanup) = cleanup {
            let kept: Vec<_> = cleanup
                .snapshot
                .files
                .iter()
                .map(|(path, hash)| (path.as_str(), hash.as_str()))
                .collect();
            self.verify_objects(&kept)
                .context(crate::lang::pick("첫 스냅샷을 검사하지 못해 확정하지 않았습니다.", "Could not check the first snapshot, so the baseline was not confirmed."))?;

            // The confirmed flag changes last so an interruption leaves the pre-confirmation state.
            // The generation must be bumped before deleting data so caches pointing at deleted data are not used.
            policy.objects_generation += 1;
            policy.save(self.storage_root())?;
            // The number stays the same but the content changes, so `latest` gets a full check.
            self.reset_mirror_state()?;
            self.snapshots.save(&cleanup.snapshot)?;
            self.clean_up(&cleanup, &mut outcome);
        }
        policy.awaiting_baseline = false;
        policy.save(self.storage_root())?;
        Ok(outcome)
    }

    /// The snapshot is already saved, so data that cannot be deleted only leaves a notice.
    fn clean_up(&self, cleanup: &Cleanup, outcome: &mut BaselineOutcome) {
        let mut amount = Amount {
            total_files: cleanup.objects.len() as u64,
            total_bytes: cleanup.objects.values().sum(),
            ..Default::default()
        };
        progress::report(Phase::Clean, &amount, "");
        let mut failed = 0;
        for (hash, size) in &cleanup.objects {
            match self.objects.remove(hash) {
                Ok(()) => outcome.freed_bytes += size,
                Err(_) => failed += 1,
            }
            amount.files += 1;
            amount.bytes += size;
            progress::report(Phase::Clean, &amount, hash);
        }
        progress::report(Phase::Clean, &amount, "");
        if failed > 0 {
            outcome
                .warnings
                .push(crate::tr!("백업 데이터 {failed}개를 지우지 못했습니다.", "Could not delete {failed} backup data files."));
        }

        let copies: Vec<_> = cleanup
            .removed
            .iter()
            .filter_map(|path| {
                let path = self.mirror_path(path);
                file_size(&path).map(|size| (path, size))
            })
            .collect();
        if let Err(e) = self.sync_latest_mirror(&cleanup.snapshot) {
            outcome.warnings.push(format!("{e:#}"));
        }
        for (path, size) in copies {
            if fs::symlink_metadata(&path).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
                outcome.freed_bytes += size;
            }
        }
    }

    fn mirror_path(&self, rel: &str) -> PathBuf {
        self.storage_root().join("latest").join(rel)
    }

    /// Changes only the exclude list after confirmation. Saved snapshots and backup data are kept.
    pub fn set_excluded(&self, excluded: &[String]) -> Result<()> {
        self.exclusive(|| {
            let mut policy = self.policy()?;
            if policy.awaiting_baseline {
                bail!("{}", crate::tr!("최초 확정 전에는 정리 화면에서 제외할 항목을 선택하세요.", "Before the baseline, choose items to exclude on the cleanup screen."));
            }
            // A different exclude list would change the restore scope when resuming or reverting a stalled rollback.
            self.ensure_no_pending_restore()?;
            policy.excluded = normalize_excluded(excluded)?;
            policy.save(self.storage_root())
        })
    }

    /// Starts a newly registered project in the unconfirmed state.
    pub fn begin_baseline(&self) -> Result<()> {
        self.exclusive(|| {
            let mut policy = self.policy()?;
            policy.awaiting_baseline = true;
            policy.save(self.storage_root())
        })
    }
}

fn file_size(path: &Path) -> Option<u64> {
    let md = fs::symlink_metadata(path).ok()?;
    md.is_file().then(|| md.len())
}

/// Path from `path` up to the build output folder. e.g. `app/.next/cache/a` → `app/.next`.
fn generated_folder(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let end = parts
        .iter()
        .position(|part| is_generated(part))
        .map_or(parts.len(), |i| i + 1);
    parts[..end].join("/")
}
