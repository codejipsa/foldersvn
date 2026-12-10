// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 조립: 원본 폴더가 없어도 선택한 스냅샷을 빈 폴더에 되살린다.
//!
//! 스냅샷마다 전체 파일 목록이 있으므로 이전 스냅샷을 차례로 적용하지 않고 바로 조립한다.
//! 보관소의 데이터를 읽기만 하고, 조립한 폴더를 등록하거나 보관소에 연결하지 않는다.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::central::{durable, project_dir};
use crate::metadata::SnapshotStore;
use crate::progress::{self, Amount, Phase};
use crate::relocate::free_bytes;
use crate::repo::{
    TEMP_SUFFIX, checked_target, find_damaged, is_storage_full, list_files, temp_path,
    with_storage_lock,
};
use crate::snapshot::ObjectStore;

/// 조립 중인 폴더에 남기는 진행 기록. 끝나면 지우므로, 남아 있으면 중간에 멈춘 것이다.
pub const ASSEMBLY_MARKER: &str = ".foldersvn-assembly.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AssemblyMarker {
    /// 조립하던 저장소. 다른 저장소의 조각과 섞이지 않게 한다.
    storage: PathBuf,
    snapshot_id: u64,
}

/// 프로젝트 폴더 없이 연 저장소.
pub struct Archive {
    storage_root: PathBuf,
    pub objects: ObjectStore,
    pub snapshots: SnapshotStore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblyPlan {
    pub snapshot_id: u64,
    pub files: u64,
    /// 손상되지 않은 파일의 전체 크기.
    pub bytes: u64,
    /// 백업 데이터가 손상됐거나 없어 조립할 수 없는 파일.
    pub damaged: Vec<String>,
    /// false 면 폴더를 기록하지 않은 스냅샷이라 빈 폴더를 되살릴 수 없다.
    pub has_folders: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AssemblyOutcome {
    pub dest: PathBuf,
    pub written: u64,
    pub bytes: u64,
    /// 동의를 받고 뺀 손상된 파일.
    pub skipped: Vec<String>,
    /// 만들지 못한 항목과 원인. 비어 있지 않으면 일부만 조립된 상태다.
    pub failed: Vec<String>,
    /// 중간에 멈춘 조립을 이어서 했는지 여부.
    pub resumed: bool,
    /// 이어서 할 때 이미 맞게 만들어져 있어 건너뛴 파일 수. `written` 에 포함된다.
    pub reused: u64,
}

impl AssemblyOutcome {
    /// 빠진 항목이 없을 때만 조립한 폴더를 반환한다.
    pub fn into_result(self) -> Result<PathBuf> {
        let missing = [self.skipped, self.failed].concat();
        if !missing.is_empty() {
            bail!("{}", crate::tr!("일부 파일을 복원하지 못했습니다.\n{}", "Some files could not be restored.\n{}", list_files(&missing)));
        }
        Ok(self.dest)
    }
}

impl Archive {
    pub fn open(storage_root: &Path) -> Result<Self> {
        let storage_root = fs::canonicalize(storage_root)
            .with_context(|| crate::tr!("저장소를 찾을 수 없습니다: {storage_root:?}", "Cannot find the storage: {storage_root:?}"))?;
        Ok(Self {
            objects: ObjectStore::new(storage_root.join("objects")),
            snapshots: SnapshotStore::new(storage_root.join("snapshots")),
            storage_root,
        })
    }

    /// `project_id` 는 화면에서 받은 값이므로 경로로 쓰기 전에 형식을 확인한다.
    pub fn open_central(central_root: &Path, project_id: &str) -> Result<Self> {
        let id = Uuid::parse_str(project_id).context(crate::lang::pick("잘못된 프로젝트 번호입니다.", "Invalid project ID."))?;
        Self::open(&project_dir(central_root, &id.hyphenated().to_string()))
    }

    /// 아무것도 바꾸지 않고, 조립에 쓸 백업 데이터를 모두 검사한다.
    pub fn plan_assembly(&self, snapshot_id: u64) -> Result<AssemblyPlan> {
        with_storage_lock(&self.storage_root, || {
            let snap = self.snapshots.load(snapshot_id)?;
            let files: Vec<_> = snap
                .files
                .iter()
                .map(|(path, hash)| (path.as_str(), hash.as_str()))
                .collect();
            let damaged = find_damaged(&self.objects, &files);
            let bytes = files
                .iter()
                // `damaged` 는 파일 목록과 같은 순서로 정렬돼 있다.
                .filter(|(path, _)| damaged.binary_search_by(|d| d.as_str().cmp(path)).is_err())
                .filter_map(|(_, hash)| self.objects.size(hash))
                .sum();
            Ok(AssemblyPlan {
                snapshot_id,
                files: files.len() as u64,
                bytes,
                damaged,
                has_folders: snap.empty_folders.is_some(),
            })
        })
    }

    /// `plan` 의 스냅샷을 빈 폴더 `dest` 에 조립한다. 손상된 파일이 있으면 `skip_damaged` 가
    /// true 일 때만 그 파일을 빼고 조립한다. 저장소와 `keep_out` 안에는 조립하지 않는다.
    pub fn assemble(
        &self,
        plan: &AssemblyPlan,
        dest: &Path,
        skip_damaged: bool,
        keep_out: &[PathBuf],
    ) -> Result<AssemblyOutcome> {
        with_storage_lock(&self.storage_root, || {
            self.assemble_locked(plan, dest, skip_damaged, keep_out)
        })
    }

    fn assemble_locked(
        &self,
        plan: &AssemblyPlan,
        dest: &Path,
        skip_damaged: bool,
        keep_out: &[PathBuf],
    ) -> Result<AssemblyOutcome> {
        if !plan.damaged.is_empty() && !skip_damaged {
            bail!("{}", crate::tr!(
                "백업 데이터가 손상됐거나 없는 파일이 있어 조립하지 않았습니다.\n{}", "Some files have damaged or missing backup data, so nothing was assembled.\n{}",
                list_files(&plan.damaged)
            ));
        }
        let snap = self.snapshots.load(plan.snapshot_id)?;
        // 하나라도 허용되지 않는 경로가 있으면 폴더를 만들기 전에 멈춘다.
        for rel in snap.files.keys().chain(snap.empty_folders.iter().flatten()) {
            checked_target(dest, rel)?;
        }

        let marker = AssemblyMarker {
            storage: self.storage_root.clone(),
            snapshot_id: plan.snapshot_id,
        };
        let existed = dest.try_exists()?;
        // 같은 저장소의 같은 회차를 조립하다 멈춘 폴더면 이어서 한다. 그 밖에는 빈 폴더만 쓴다.
        let resume = existed && read_marker(dest).as_ref() == Some(&marker);
        let root = if resume {
            fs::canonicalize(dest)?
        } else {
            prepare_empty_folder(dest)?
        };
        let required = if resume { 0 } else { plan.bytes };
        let allowed = self
            .check_destination(&root, keep_out, required)
            .and_then(|()| write_marker(&root, &marker));
        if let Err(e) = allowed {
            if !existed {
                let _ = fs::remove_dir(&root);
            }
            return Err(e);
        }
        if resume {
            remove_temp_files(&root);
        }

        let mut amount = Amount {
            total_files: plan.files.saturating_sub(plan.damaged.len() as u64),
            total_bytes: plan.bytes,
            ..Default::default()
        };
        let mut outcome = AssemblyOutcome {
            dest: root.clone(),
            written: 0,
            bytes: 0,
            skipped: plan.damaged.clone(),
            failed: Vec::new(),
            resumed: resume,
            reused: 0,
        };
        let damaged: HashSet<&String> = plan.damaged.iter().collect();
        let mut storage_full = false;
        progress::report(Phase::Assemble, &amount, "");
        for (rel, hash) in &snap.files {
            if damaged.contains(rel) {
                continue;
            }
            if storage_full {
                outcome.failed.push(crate::tr!("{rel}: 공간 부족으로 건너뜀", "{rel}: skipped, not enough space"));
                continue;
            }
            let done = amount.bytes;
            let written = checked_target(&root, rel).and_then(|path| {
                if resume {
                    if let Some(size) = matching_file(&path, hash) {
                        outcome.reused += 1;
                        return Ok(size);
                    }
                    // 이 조립은 다 쓴 파일만 최종 이름으로 바꾸므로, 내용이 다른 파일은 멈춘 사이에
                    // 다른 프로그램이나 사람이 만든 것이다. 덮어쓰지 않고 빠진 항목으로 알린다.
                    if fs::symlink_metadata(&path).is_ok() {
                        bail!("{}", crate::tr!("조립을 멈춘 사이에 같은 이름의 다른 파일이 생겨 덮어쓰지 않았습니다. 그 파일을 옮긴 뒤 다시 이어서 하세요", "A different file with the same name appeared while assembling was paused, so it was not overwritten. Move that file and continue again"));
                    }
                }
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).with_context(|| format!("mkdir {parent:?}"))?;
                }
                // 다 쓴 뒤에 디스크에 내리고 바꿔치기해야 멈췄을 때 반쯤 쓰인 파일이 맞는 이름으로 남지 않는다.
                let tmp = temp_path(&path);
                let size = self.objects.copy_to(hash, &tmp, |copied| {
                    amount.bytes = done + copied;
                    progress::report(Phase::Assemble, &amount, rel);
                })?;
                durable::sync_file(&tmp)
                    .and_then(|()| {
                        // 이어서 할 때 다른 파일을 덮어쓰지 않도록, 이름을 바꾸기 직전에도 확인한다.
                        if resume && fs::symlink_metadata(&path).is_ok() {
                            bail!("{}", crate::tr!("조립을 멈춘 사이에 같은 이름의 다른 파일이 생겨 덮어쓰지 않았습니다. 그 파일을 옮긴 뒤 다시 이어서 하세요", "A different file with the same name appeared while assembling was paused, so it was not overwritten. Move that file and continue again"));
                        }
                        fs::rename(&tmp, &path).with_context(|| format!("rename {tmp:?}"))
                    })
                    .inspect_err(|_| {
                        let _ = fs::remove_file(&tmp);
                    })?;
                Ok(size)
            });
            match written {
                Ok(size) => {
                    outcome.written += 1;
                    outcome.bytes += size;
                    amount.files += 1;
                    amount.bytes = done + size;
                }
                Err(e) => {
                    storage_full = is_storage_full(&e);
                    amount.bytes = done;
                    outcome.failed.push(format!("{rel}: {e:#}"));
                }
            }
        }
        for rel in snap.empty_folders.iter().flatten() {
            let created = checked_target(&root, rel).and_then(|path| {
                fs::create_dir_all(&path).with_context(|| format!("mkdir {path:?}"))
            });
            if let Err(e) = created {
                outcome.failed.push(crate::tr!("{rel} (폴더): {e:#}", "{rel} (folder): {e:#}"));
            }
        }
        progress::report(Phase::Assemble, &amount, "");
        // 빠진 항목이 있으면 원인을 해결한 뒤 같은 폴더에서 이어서 할 수 있게 기록을 남긴다.
        if outcome.failed.is_empty() {
            // 기록을 지우기 전에 바뀐 이름들을 디스크에 내려야 정전 뒤에 빠진 파일이 없는 것처럼 보이지 않는다.
            durable::sync_tree_dirs(&root);
            fs::remove_file(root.join(ASSEMBLY_MARKER))
                .with_context(|| format!("remove {ASSEMBLY_MARKER}"))?;
        }
        Ok(outcome)
    }

    fn check_destination(&self, root: &Path, keep_out: &[PathBuf], required: u64) -> Result<()> {
        for dir in keep_out.iter().chain([&self.storage_root]) {
            // 없는 폴더 안에는 조립할 수 없으므로 검사하지 않아도 된다.
            if fs::canonicalize(dir).is_ok_and(|dir| root.starts_with(&dir)) {
                bail!("{}", crate::tr!(
                    "보관소나 등록된 프로젝트 안에는 조립할 수 없습니다. 다른 빈 폴더를 선택하거나 등록을 해제하세요: {root:?}", "Cannot assemble inside the storage or a registered project. Choose another empty folder or unregister the project: {root:?}"
                ));
            }
        }
        let free = free_bytes(root)?;
        if free < required {
            bail!("{}", crate::tr!("여유 공간이 부족합니다 (필요 {required} 바이트, 여유 {free} 바이트)", "Not enough free space (need {required} bytes, free {free} bytes)"));
        }
        Ok(())
    }
}

fn read_marker(root: &Path) -> Option<AssemblyMarker> {
    let bytes = fs::read(root.join(ASSEMBLY_MARKER)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// 파일을 쓰기 전에 디스크에 기록해야 정전 뒤에도 이어서 할 수 있다.
fn write_marker(root: &Path, marker: &AssemblyMarker) -> Result<()> {
    let path = root.join(ASSEMBLY_MARKER);
    let mut file = fs::File::create(&path).with_context(|| format!("create {path:?}"))?;
    file.write_all(&serde_json::to_vec_pretty(marker)?)?;
    file.sync_all()?;
    Ok(())
}

/// 이미 맞는 내용으로 만들어진 파일이면 크기를 반환한다.
fn matching_file(path: &Path, hash: &str) -> Option<u64> {
    let md = fs::symlink_metadata(path).ok()?;
    if !md.is_file() {
        return None;
    }
    (ObjectStore::hash_file(path).ok()? == hash).then_some(md.len())
}

/// 멈추기 전에 쓰던 임시 파일을 지운다.
fn remove_temp_files(root: &Path) {
    for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
        if entry.file_type().is_file() && entry.file_name().to_string_lossy().ends_with(TEMP_SUFFIX) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 폴더가 없으면 만들고, 비어 있는지 확인해 실제 경로를 반환한다.
pub(crate) fn prepare_empty_folder(dest: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest).with_context(|| format!("mkdir {dest:?}"))?;
    let root = fs::canonicalize(dest)?;
    if fs::read_dir(&root)?.next().is_some() {
        bail!("{}", crate::tr!("빈 폴더에만 복원할 수 있습니다: {root:?}", "You can restore only into an empty folder: {root:?}"));
    }
    Ok(root)
}
