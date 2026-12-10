// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 최초 확정: 첫 스냅샷에서 불필요한 파일을 빼고 자동 백업을 시작한다.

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

/// 정리 화면에 표시할 파일.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupFile {
    pub path: String,
    pub size: u64,
    /// 최신 스냅샷에는 있지만 원본은 없는 파일.
    pub missing: bool,
}

/// 확정하면 달라지는 내용. 사용자가 확인한 값과 실행 직전의 값이 다르면 확정하지 않는다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselinePlan {
    pub excluded: BTreeSet<String>,
    /// 정리할 첫 스냅샷. 첫 스냅샷만 있는 상태가 아니면 정리하지 않으므로 None.
    pub snapshot_id: Option<u64>,
    pub kept_files: u64,
    pub removed_files: u64,
    /// `removed_files` 중 항상 제외하는 빌드 산출물.
    pub generated_files: u64,
    /// 빌드 산출물이 들어 있던 폴더별 파일 수. 목록에 보이지 않는 파일이 왜 빠지는지 보여주기 위해 쓴다.
    #[serde(default)]
    pub generated_folders: BTreeMap<String, u64>,
    /// 지울 백업 데이터와 `latest` 복사본의 크기.
    pub freed_bytes: u64,
    /// 원본이 없어, 백업 데이터를 지우면 되살릴 수 없는 파일.
    pub missing_originals: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BaselineOutcome {
    pub freed_bytes: u64,
    /// 확정은 됐지만 지우지 못한 데이터가 있을 때의 안내.
    pub warnings: Vec<String>,
}

/// 첫 스냅샷에서 뺄 파일과, 그 파일만 쓰던 백업 데이터.
struct Cleanup {
    /// 뺄 파일을 제외한 첫 스냅샷.
    snapshot: Snapshot,
    removed: Vec<String>,
    /// 해시별 크기.
    objects: BTreeMap<String, u64>,
}

impl Repo {
    /// 현재 파일과 최신 스냅샷의 파일을 크기와 함께 반환한다.
    /// 다시 포함할 수 있도록 이미 제외한 파일도 넣는다.
    pub fn list_backup_files(&self) -> Result<Vec<BackupFile>> {
        let mut files = BTreeMap::new();
        let mut amount = Amount::default();
        progress::report(Phase::Count, &amount, "");
        for entry in self.walk(&PathFilter::default()) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if e.depth() == 0 => return Err(e.into()),
                // 읽을 수 없는 폴더가 있어도 나머지는 정리할 수 있게 한다.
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

    /// 아무것도 바꾸지 않고, `excluded` 로 확정할 때 달라지는 내용을 계산한다.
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
        // 다른 스냅샷이 같은 데이터를 쓸 수 있으므로 첫 스냅샷만 있을 때만 정리한다.
        // 목록에 잡히지 않는 파일(예: 본 파일 없이 남은 `.bak`)이 있어도 정리하지 않는다.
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
            // 파일을 빼서 비게 된 폴더도 원본에는 남아 있으므로 빈 폴더로 기록한다.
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
                // 빌드 산출물은 다시 만들 수 있으므로 원본이 없어도 알리지 않는다.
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

    /// 제외 목록을 저장하고 첫 스냅샷을 정리한 뒤 자동 백업을 시작할 수 있게 한다.
    /// `approved` 는 `plan_baseline` 의 결과여야 한다.
    /// 원본이 없는 파일이 있으면 `discard_missing` 이 true 일 때만 실행한다.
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

            // 중간에 중단돼도 확정 전 상태로 남도록 확정 여부는 마지막에 바꾼다.
            // 데이터를 지우기 전에 세대를 올려야 지워진 데이터를 가리키는 캐시가 쓰이지 않는다.
            policy.objects_generation += 1;
            policy.save(self.storage_root())?;
            // 번호는 같지만 내용이 바뀌므로 `latest` 를 전체 검사하게 한다.
            self.reset_mirror_state()?;
            self.snapshots.save(&cleanup.snapshot)?;
            self.clean_up(&cleanup, &mut outcome);
        }
        policy.awaiting_baseline = false;
        policy.save(self.storage_root())?;
        Ok(outcome)
    }

    /// 스냅샷은 이미 저장됐으므로, 지우지 못한 데이터가 있어도 계속하고 안내만 남긴다.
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

    /// 확정한 뒤 제외 목록만 바꾼다. 이미 저장된 스냅샷과 백업 데이터는 지우지 않는다.
    pub fn set_excluded(&self, excluded: &[String]) -> Result<()> {
        self.exclusive(|| {
            let mut policy = self.policy()?;
            if policy.awaiting_baseline {
                bail!("{}", crate::tr!("최초 확정 전에는 정리 화면에서 제외할 항목을 선택하세요.", "Before the baseline, choose items to exclude on the cleanup screen."));
            }
            // 멈춘 롤백을 이어서 하거나 되돌릴 때 제외 목록이 달라지면 복원 범위가 바뀐다.
            self.ensure_no_pending_restore()?;
            policy.excluded = normalize_excluded(excluded)?;
            policy.save(self.storage_root())
        })
    }

    /// 새로 등록한 프로젝트를 확정 전 상태로 시작한다.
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

/// `path` 에서 빌드 산출물 폴더까지의 경로. 예: `app/.next/cache/a` → `app/.next`.
fn generated_folder(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let end = parts
        .iter()
        .position(|part| is_generated(part))
        .map_or(parts.len(), |i| i + 1);
    parts[..end].join("/")
}
