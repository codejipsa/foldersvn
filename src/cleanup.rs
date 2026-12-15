// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Snapshot deletion and storage space management.
//!
//! Snapshots share backup data, so after deleting a snapshot every remaining snapshot on disk is
//! read again and only data used by none of them is deleted. If any cannot be read, no data is deleted.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::metadata::{Loaded, Snapshot};
use crate::progress::{self, Amount, Phase};
use crate::relocate::free_bytes;
use crate::repo::{Repo, checked_target, find_damaged, is_generated};
use crate::restore::{PendingRestore, RestoreLog};
use crate::snapshot::ObjectStore;

/// What deletion changes. Recomputed right before running; nothing is deleted if more would be lost than reviewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletePlan {
    /// Snapshots to delete. If empty, only unused data is cleaned up.
    pub ids: BTreeSet<u64>,
    /// Oldest intact snapshot after deletion.
    pub base_id: u64,
    /// Latest intact snapshot. It and any damaged snapshots after it cannot be deleted.
    pub latest_id: u64,
    /// Size of the snapshot lists and backup data to delete.
    pub freed_bytes: u64,
    /// Damaged snapshots among those kept. Their data use is unknown, so if any exist only snapshot lists are deleted.
    pub blocked_by: Vec<u64>,
    /// Files found in neither the kept snapshots nor the original, which become unrecoverable.
    pub lost_files: Vec<String>,
    /// Files in the latest snapshot whose backup data is damaged or missing.
    pub damaged: Vec<String>,
    /// Number of undo/redo records that become unusable because they need a deleted snapshot.
    pub lost_undo_steps: usize,
}

impl DeletePlan {
    /// A new snapshot created after review only adds data to keep, so the plan can still run.
    fn is_within(&self, approved: &Self) -> bool {
        self.ids == approved.ids
            && self.base_id == approved.base_id
            && self.blocked_by == approved.blocked_by
            && self.latest_id >= approved.latest_id
            && self.freed_bytes <= approved.freed_bytes
            && self.lost_undo_steps <= approved.lost_undo_steps
            && self.lost_files.iter().all(|path| approved.lost_files.contains(path))
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeleteOutcome {
    pub deleted: Vec<u64>,
    pub freed_bytes: u64,
    /// Notice shown when some snapshots or data could not be deleted.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageUsage {
    /// File contents. Shared by all snapshots.
    pub objects: u64,
    /// Snapshot lists and copies.
    pub snapshots: u64,
    /// The `latest` copy viewable in Explorer.
    pub mirror: u64,
    pub mirror_enabled: bool,
}

/// Backup data used by saved snapshots.
struct References {
    hashes: HashSet<String>,
    damaged: Vec<u64>,
}

impl Repo {
    /// Computes what deleting `ids` changes, without modifying files in the original or the storage folder.
    pub fn plan_delete(&self, ids: &[u64]) -> Result<DeletePlan> {
        self.exclusive(|| {
            let (mut plan, latest) = self.compute_delete_plan(ids.iter().copied().collect())?;
            // Deleting older snapshots makes the latest one more important, so check that it can actually be restored.
            plan.damaged = find_damaged(&self.objects, &file_list(&latest));
            Ok(plan)
        })
    }

    fn compute_delete_plan(&self, ids: BTreeSet<u64>) -> Result<(DeletePlan, Snapshot)> {
        crate::store_backup::ensure_not_running(self.storage_root())?;
        if PendingRestore::load(self.storage_root())?.is_some() {
            bail!("{}", crate::tr!("중간에 멈춘 롤백이 있어 회차를 삭제할 수 없습니다. 먼저 이어서 하거나 롤백 전으로 되돌리세요.", "A rollback stopped partway, so snapshots cannot be deleted. Continue it first or return to the state before the rollback."));
        }
        if self.policy()?.awaiting_baseline {
            bail!("{}", crate::tr!("최초 확정 전에는 회차를 삭제할 수 없습니다. 정리 화면에서 필요 없는 파일을 빼세요.", "Snapshots cannot be deleted before the baseline. Remove unneeded files on the cleanup screen."));
        }
        let all = self.snapshots.list()?;
        if let Some(id) = ids.iter().find(|id| !all.contains(id)) {
            bail!("{}", crate::tr!("회차 #{id} 이 없습니다.", "Snapshot #{id} does not exist."));
        }

        let mut amount = Amount {
            total_files: all.len() as u64,
            ..Default::default()
        };
        let mut used = HashSet::new();
        let mut remaining_paths = HashSet::new();
        let mut removed: BTreeMap<String, HashSet<String>> = BTreeMap::new();
        let mut blocked_by = Vec::new();
        let mut base_id = None;
        let mut latest = None;
        for &id in &all {
            progress::report(Phase::Check, &amount, &format!("#{id}"));
            amount.files += 1;
            let deleting = ids.contains(&id);
            match self.snapshots.try_load(id)? {
                Loaded::Valid(snap) if deleting => {
                    for (path, hash) in &snap.files {
                        removed.entry(path.clone()).or_default().insert(hash.clone());
                    }
                    latest = Some(*snap);
                }
                Loaded::Valid(snap) => {
                    base_id.get_or_insert(id);
                    used.extend(snap.files.values().cloned());
                    remaining_paths.extend(snap.files.keys().map(|path| path.to_lowercase()));
                    latest = Some(*snap);
                }
                Loaded::Damaged(_) if !deleting => blocked_by.push(id),
                Loaded::Damaged(_) => {}
            }
        }
        progress::report(Phase::Check, &amount, "");

        let Some(latest) = latest else {
            bail!("{}", crate::tr!("정상인 회차가 없어 삭제할 수 없습니다.", "There is no healthy snapshot, so nothing can be deleted."));
        };
        // Deleting damaged snapshots newer than the latest intact one also cleans up their data,
        // so this is allowed only after the current state has been saved as a new snapshot.
        let Some(base_id) = base_id.filter(|_| ids.range(latest.id..).next().is_none()) else {
            bail!("{}", crate::tr!(
                "최신 정상 회차(#{})와 그 뒤의 회차는 삭제할 수 없습니다.", "The latest healthy snapshot (#{}) and later snapshots cannot be deleted.",
                latest.id
            ));
        };

        let lost_files = removed
            .into_iter()
            .filter(|(path, hashes)| {
                !is_generated(path)
                    && !remaining_paths.contains(&path.to_lowercase())
                    && hashes.iter().any(|hash| !used.contains(hash))
                    && !self.root.join(path).is_file()
            })
            .map(|(path, _)| path)
            .collect();

        let mut freed_bytes = ids.iter().map(|&id| self.snapshots.size(id)).sum();
        if blocked_by.is_empty() {
            let unused = self.objects.unused(&used)?;
            freed_bytes += unused.iter().map(|(_, size)| size).sum::<u64>();
        }
        let mut log = RestoreLog::load(self.storage_root())?;
        let plan = DeletePlan {
            base_id,
            latest_id: latest.id,
            freed_bytes,
            blocked_by,
            lost_files,
            damaged: Vec::new(),
            lost_undo_steps: log.forget_snapshots(&ids),
            ids,
        };
        Ok((plan, latest))
    }

    /// `approved` must be a result of `plan_delete`. If files would become unrecoverable or the latest
    /// snapshot has damaged files, runs only when `accept_loss` is true.
    pub fn delete_snapshots(
        &self,
        approved: &DeletePlan,
        accept_loss: bool,
    ) -> Result<DeleteOutcome> {
        self.exclusive(|| self.delete_snapshots_locked(approved, accept_loss))
    }

    fn delete_snapshots_locked(
        &self,
        approved: &DeletePlan,
        accept_loss: bool,
    ) -> Result<DeleteOutcome> {
        // The latest snapshot's data was fully checked on the review screen, so it is not read again.
        let (plan, _) = self.compute_delete_plan(approved.ids.clone())?;
        if !plan.is_within(approved) {
            bail!("{}", crate::tr!("확인한 뒤 회차나 파일이 달라져 삭제하지 않았습니다. 내용을 다시 확인하세요.", "Snapshots or files changed after the check, so nothing was deleted. Check the contents again."));
        }
        if !accept_loss && !(plan.lost_files.is_empty() && approved.damaged.is_empty()) {
            bail!("{}", crate::tr!("되살릴 수 없게 되는 파일이나 손상된 파일이 있어 별도 동의가 필요합니다.", "Some files would become unrecoverable or are damaged, so separate consent is needed."));
        }

        // Saved before deleting snapshots so an interruption does not reuse numbers or leave caches
        // pointing at deleted data.
        let mut policy = self.policy()?;
        let last_id = self.snapshots.list()?.last().copied().unwrap_or(0);
        policy.last_snapshot_id = policy.last_snapshot_id.max(last_id);
        policy.objects_generation += 1;
        policy.save(self.storage_root())?;

        let mut log = RestoreLog::load(self.storage_root())?;
        if log.forget_snapshots(&plan.ids) > 0 {
            log.save(self.storage_root())?;
        }

        let mut outcome = DeleteOutcome::default();
        for &id in &plan.ids {
            let size = self.snapshots.size(id);
            match self.snapshots.remove(id) {
                Ok(()) => {
                    outcome.deleted.push(id);
                    outcome.freed_bytes += size;
                }
                Err(e) => outcome
                    .warnings
                    .push(crate::tr!("회차 #{id} 을 지우지 못했습니다: {e:#}", "Could not delete snapshot #{id}: {e:#}")),
            }
        }
        let deleted: BTreeSet<u64> = outcome.deleted.iter().copied().collect();
        if let Err(e) = self.forget_snapshot_notes(&deleted) {
            outcome
                .warnings
                .push(crate::tr!("삭제한 회차의 메모를 정리하지 못했습니다: {e:#}", "Could not clean up the notes of deleted snapshots: {e:#}"));
        }
        if let Err(e) = self.remove_unused_objects(&mut outcome) {
            outcome.warnings.push(crate::tr!(
                "백업 데이터를 정리하지 못했습니다. 다음에 다시 정리할 수 있습니다: {e:#}", "Could not clean up backup data. You can clean it up again later: {e:#}"
            ));
        }
        Ok(outcome)
    }

    /// Deletes unused data based on the snapshots actually left on disk, not on the plan.
    fn remove_unused_objects(&self, outcome: &mut DeleteOutcome) -> Result<()> {
        let references = self.references()?;
        if !references.damaged.is_empty() {
            outcome.warnings.push(crate::tr!(
                "손상된 회차({})가 남아 있어 백업 데이터는 지우지 않았습니다.", "Damaged snapshots ({}) remain, so backup data was not deleted.",
                id_list(&references.damaged)
            ));
            return Ok(());
        }
        let unused = self.objects.unused(&references.hashes)?;
        let (freed, failed) = remove_files(&unused);
        outcome.freed_bytes += freed;
        if failed > 0 {
            outcome
                .warnings
                .push(crate::tr!("백업 데이터 {failed}개를 지우지 못했습니다.", "Could not delete {failed} backup data files."));
        }
        Ok(())
    }

    fn references(&self) -> Result<References> {
        let mut found = References {
            hashes: HashSet::new(),
            damaged: Vec::new(),
        };
        let ids = self.snapshots.list()?;
        if ids.is_empty() {
            // The list can also look empty when the storage folder is disconnected.
            bail!("{}", crate::tr!("회차 목록이 비어 있습니다.", "The snapshot list is empty."));
        }
        for id in ids {
            match self.snapshots.try_load(id)? {
                Loaded::Valid(snap) => found.hashes.extend(snap.files.into_values()),
                Loaded::Damaged(_) => found.damaged.push(id),
            }
        }
        Ok(found)
    }

    pub fn storage_usage(&self) -> Result<StorageUsage> {
        Ok(StorageUsage {
            objects: dir_size(&self.storage_root().join("objects")),
            snapshots: dir_size(&self.storage_root().join("snapshots")),
            mirror: dir_size(&self.mirror_dir()),
            mirror_enabled: !self.policy()?.mirror_disabled,
        })
    }

    /// Turns the Explorer `latest` copy on or off, returning the space freed when turned off. Snapshots
    /// and backup data are kept, so every snapshot can still be restored with it off.
    pub fn set_mirror_enabled(&self, enabled: bool) -> Result<u64> {
        self.exclusive(|| {
            if enabled {
                self.enable_mirror().map(|()| 0)
            } else {
                self.disable_mirror()
            }
        })
    }

    fn enable_mirror(&self) -> Result<()> {
        let latest = self.snapshots.latest()?;
        let mut policy = self.policy()?;
        if policy.mirror_disabled {
            let required: u64 = latest
                .iter()
                .flat_map(|snap| snap.files.values())
                .filter_map(|hash| self.objects.size(hash))
                .sum();
            let free = free_bytes(self.storage_root())?;
            if free < required {
                bail!("{}", crate::tr!("여유 공간이 부족합니다 (필요 {required} 바이트, 여유 {free} 바이트)", "Not enough free space (need {required} bytes, free {free} bytes)"));
            }
            policy.mirror_disabled = false;
            policy.save(self.storage_root())?;
        }
        self.reset_mirror_state()?;
        match latest {
            Some(snap) => self.sync_latest_mirror(&snap),
            None => Ok(()),
        }
    }

    fn disable_mirror(&self) -> Result<u64> {
        let dir = self.mirror_dir();
        let exists = match fs::symlink_metadata(&dir) {
            Ok(md) if md.is_dir() && !md.file_type().is_symlink() => true,
            Ok(_) => bail!("{}", crate::tr!("latest 가 일반 폴더가 아니어서 지우지 않았습니다: {dir:?}", "latest is not a regular folder, so it was not deleted: {dir:?}")),
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e).with_context(|| format!("metadata {dir:?}")),
        };
        if exists {
            // If the latest snapshot's list is damaged, latest may be the only copy of that snapshot.
            let newest = self.snapshots.list()?.last().copied();
            match self.snapshots.latest()? {
                Some(latest) if Some(latest.id) == newest => self.repair_from_mirror(&latest)?,
                _ => bail!("{}", crate::tr!(
                    "최신 회차를 읽을 수 없어 latest 복사본을 지우지 않았습니다. 새 회차가 저장된 뒤 다시 시도하세요.", "Cannot read the latest snapshot, so the latest copy was not deleted. Try again after a new snapshot is saved."
                )),
            }
        }

        let mut policy = self.policy()?;
        policy.mirror_disabled = true;
        policy.save(self.storage_root())?;
        self.reset_mirror_state()?;
        if !exists {
            return Ok(0);
        }

        let mut files = Vec::new();
        for entry in WalkDir::new(&dir) {
            let entry = entry?;
            if entry.file_type().is_file() {
                files.push((entry.path().to_path_buf(), entry.metadata()?.len()));
            }
        }
        let (freed, failed) = remove_files(&files);
        if failed > 0 {
            bail!("{}", crate::tr!("latest 복사본을 껐지만 파일 {failed}개를 지우지 못했습니다. 사용 중인 프로그램을 닫고 다시 지우세요.", "The latest copy was turned off, but {failed} files could not be deleted. Close programs using them and delete again."));
        }
        fs::remove_dir_all(&dir).with_context(|| format!("remove {dir:?}"))?;
        Ok(freed)
    }

    /// Repairs damaged backup data from an intact `latest` copy. Fails if it cannot be repaired,
    /// so the only intact copy is never deleted.
    fn repair_from_mirror(&self, latest: &Snapshot) -> Result<()> {
        let dir = self.mirror_dir();
        for rel in find_damaged(&self.objects, &file_list(latest)) {
            // Hashes and stores large files without loading them fully into memory.
            let path = checked_target(&dir, &rel)?;
            let hash = match ObjectStore::hash_file(&path) {
                Ok(hash) => hash,
                Err(_) if !path.exists() => continue,
                Err(e) => return Err(e).with_context(|| format!("read latest/{rel}")),
            };
            if latest.files.get(&rel) == Some(&hash) {
                let stored = self
                    .objects
                    .save_file_verified(&path)
                    .with_context(|| crate::tr!("손상된 백업 데이터를 고치지 못했습니다: {rel}", "Could not repair damaged backup data: {rel}"))?;
                if stored != hash {
                    bail!("{}", crate::tr!("손상된 백업 데이터를 고치지 못했습니다: {rel}", "Could not repair damaged backup data: {rel}"));
                }
            }
        }
        Ok(())
    }

    fn mirror_dir(&self) -> PathBuf {
        self.storage_root().join("latest")
    }
}

fn file_list(snap: &Snapshot) -> Vec<(&str, &str)> {
    snap.files
        .iter()
        .map(|(path, hash)| (path.as_str(), hash.as_str()))
        .collect()
}

fn id_list(ids: &[u64]) -> String {
    let ids: Vec<_> = ids.iter().map(|id| format!("#{id}")).collect();
    ids.join(", ")
}

/// Returns the size deleted and the number of files that could not be deleted.
fn remove_files(files: &[(PathBuf, u64)]) -> (u64, usize) {
    let mut amount = Amount {
        total_files: files.len() as u64,
        total_bytes: files.iter().map(|(_, size)| size).sum(),
        ..Default::default()
    };
    let (mut freed, mut failed) = (0, 0);
    progress::report(Phase::Clean, &amount, "");
    for (path, size) in files {
        match fs::remove_file(path) {
            Ok(()) => freed += size,
            Err(_) => failed += 1,
        }
        amount.files += 1;
        amount.bytes += size;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        progress::report(Phase::Clean, &amount, &name);
    }
    progress::report(Phase::Clean, &amount, "");
    (freed, failed)
}

fn dir_size(dir: &Path) -> u64 {
    WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|md| md.len())
        .sum()
}
