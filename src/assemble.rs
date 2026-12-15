// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Assemble: restores a selected snapshot into an empty folder, even without the original folder.
//!
//! Each snapshot holds the full file list, so it is assembled directly without replaying earlier snapshots.
//! Storage data is only read; the assembled folder is not registered or linked to the storage folder.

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

/// Progress record kept in the folder being assembled. Removed on completion; if present, assembly was interrupted.
pub const ASSEMBLY_MARKER: &str = ".foldersvn-assembly.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AssemblyMarker {
    /// Storage folder being assembled from. Prevents mixing in chunks from another storage folder.
    storage: PathBuf,
    snapshot_id: u64,
}

/// Storage folder opened without a project folder.
pub struct Archive {
    storage_root: PathBuf,
    pub objects: ObjectStore,
    pub snapshots: SnapshotStore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblyPlan {
    pub snapshot_id: u64,
    pub files: u64,
    /// Total size of the undamaged files.
    pub bytes: u64,
    /// Files that cannot be assembled because their backup data is damaged or missing.
    pub damaged: Vec<String>,
    /// false if the snapshot does not record folders, so empty folders cannot be restored.
    pub has_folders: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AssemblyOutcome {
    pub dest: PathBuf,
    pub written: u64,
    pub bytes: u64,
    /// Damaged files left out with consent.
    pub skipped: Vec<String>,
    /// Items that could not be created and why. If non-empty, the folder is only partially assembled.
    pub failed: Vec<String>,
    /// Whether an interrupted assembly was resumed.
    pub resumed: bool,
    /// Files skipped on resume because they were already correct. Included in `written`.
    pub reused: u64,
}

impl AssemblyOutcome {
    /// Returns the assembled folder only if no items are missing.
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

    /// `project_id` comes from the UI, so its format is validated before use in a path.
    pub fn open_central(central_root: &Path, project_id: &str) -> Result<Self> {
        let id = Uuid::parse_str(project_id).context(crate::lang::pick("잘못된 프로젝트 번호입니다.", "Invalid project ID."))?;
        Self::open(&project_dir(central_root, &id.hyphenated().to_string()))
    }

    /// Changes nothing; verifies all backup data needed for the assembly.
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
                // `damaged` is sorted in the same order as the file list.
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

    /// Assembles the snapshot in `plan` into the empty folder `dest`. Damaged files are left out only if
    /// `skip_damaged` is true. Never assembles inside the storage folder or `keep_out`.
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
        // Stop before creating the folder if any path is not allowed.
        for rel in snap.files.keys().chain(snap.empty_folders.iter().flatten()) {
            checked_target(dest, rel)?;
        }

        let marker = AssemblyMarker {
            storage: self.storage_root.clone(),
            snapshot_id: plan.snapshot_id,
        };
        let existed = dest.try_exists()?;
        // Resume a folder interrupted while assembling the same snapshot of the same storage folder. Otherwise require an empty folder.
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
                    // This assembly renames only fully written files to their final names, so a file with different content
                    // was created by another program or person during the interruption. Report it as missing; do not overwrite.
                    if fs::symlink_metadata(&path).is_ok() {
                        bail!("{}", crate::tr!("조립을 멈춘 사이에 같은 이름의 다른 파일이 생겨 덮어쓰지 않았습니다. 그 파일을 옮긴 뒤 다시 이어서 하세요", "A different file with the same name appeared while assembling was paused, so it was not overwritten. Move that file and continue again"));
                    }
                }
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).with_context(|| format!("mkdir {parent:?}"))?;
                }
                // Flush to disk before renaming, so an interruption never leaves a half-written file under the final name.
                let tmp = temp_path(&path);
                let size = self.objects.copy_to(hash, &tmp, |copied| {
                    amount.bytes = done + copied;
                    progress::report(Phase::Assemble, &amount, rel);
                })?;
                durable::sync_file(&tmp)
                    .and_then(|()| {
                        // Check again right before renaming so a resume never overwrites another file.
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
        // If items are missing, keep the record so the same folder can be resumed after fixing the cause.
        if outcome.failed.is_empty() {
            // Flush the renames before removing the record, so a power loss cannot make missing files look complete.
            durable::sync_tree_dirs(&root);
            fs::remove_file(root.join(ASSEMBLY_MARKER))
                .with_context(|| format!("remove {ASSEMBLY_MARKER}"))?;
        }
        Ok(outcome)
    }

    fn check_destination(&self, root: &Path, keep_out: &[PathBuf], required: u64) -> Result<()> {
        for dir in keep_out.iter().chain([&self.storage_root]) {
            // Nothing can be assembled inside a nonexistent folder, so no check is needed.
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

/// Must be written to disk before any file is written, so resume works after a power loss.
fn write_marker(root: &Path, marker: &AssemblyMarker) -> Result<()> {
    let path = root.join(ASSEMBLY_MARKER);
    let mut file = fs::File::create(&path).with_context(|| format!("create {path:?}"))?;
    file.write_all(&serde_json::to_vec_pretty(marker)?)?;
    file.sync_all()?;
    Ok(())
}

/// Returns the size if the file already exists with the correct content.
fn matching_file(path: &Path, hash: &str) -> Option<u64> {
    let md = fs::symlink_metadata(path).ok()?;
    if !md.is_file() {
        return None;
    }
    (ObjectStore::hash_file(path).ok()? == hash).then_some(md.len())
}

/// Removes temporary files left by the interrupted run.
fn remove_temp_files(root: &Path) {
    for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
        if entry.file_type().is_file() && entry.file_name().to_string_lossy().ends_with(TEMP_SUFFIX) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Creates the folder if missing, checks that it is empty and returns its canonical path.
pub(crate) fn prepare_empty_folder(dest: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest).with_context(|| format!("mkdir {dest:?}"))?;
    let root = fs::canonicalize(dest)?;
    if fs::read_dir(&root)?.next().is_some() {
        bail!("{}", crate::tr!("빈 폴더에만 복원할 수 있습니다: {root:?}", "You can restore only into an empty folder: {root:?}"));
    }
    Ok(root)
}
