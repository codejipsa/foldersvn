// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Deletes a project's backup data when it is unregistered.
//!
//! The folder to delete is recomputed from the project's link file and storage settings, not taken from the UI,
//! and is deleted only if it is directly under `projects/{uuid}` of the configured storage or is `.foldersvn` in the project.

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::central::{CentralConfig, LINK_FILE, PROJECTS_SUBDIR, ProjectLink, storage_exists};
use crate::repo::Repo;

/// What is shown before deletion and the actual locations to delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemovalPlan {
    pub project_root: PathBuf,
    /// Backup data folder to delete.
    pub storage: PathBuf,
    /// Link file to delete. None when the backup data lives inside the project.
    pub link: Option<PathBuf>,
    pub files: u64,
    pub bytes: u64,
    pub snapshots: usize,
    /// Files and folders marked important.
    pub marks: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RemovalOutcome {
    pub freed_bytes: u64,
    /// Notices for anything that could not be deleted.
    pub warnings: Vec<String>,
}

/// Computed from the saved storage settings and the registry.
pub fn plan_removal(project_root: &Path) -> Result<RemovalPlan> {
    let central_root = CentralConfig::load()?.central_root;
    let registered = crate::registry::Registry::load()?.projects;
    plan_removal_with(project_root, central_root.as_deref(), &registered)
}

/// `registered` is the list of registered projects. Nothing is deleted if another project uses the same
/// backup data (a folder copied together with its link file).
pub fn plan_removal_with(
    project_root: &Path,
    central_root: Option<&Path>,
    registered: &[PathBuf],
) -> Result<RemovalPlan> {
    let root = fs::canonicalize(project_root).with_context(|| {
        crate::tr!(
            "프로젝트 폴더를 찾을 수 없어 백업 데이터 위치를 확인할 수 없습니다: {}", "Cannot find the project folder, so the backup data location cannot be checked: {}",
            project_root.display()
        )
    })?;
    let (storage, link) = match ProjectLink::load(&root)? {
        Some(link) => {
            let storage = central_storage(&link, central_root)?;
            for other in registered {
                let Ok(other) = fs::canonicalize(other) else { continue };
                if other == root {
                    continue;
                }
                if let Ok(Some(other_link)) = ProjectLink::load(&other)
                    && other_link.project_id.eq_ignore_ascii_case(&link.project_id)
                {
                    bail!("{}", crate::tr!(
                        "다른 등록 프로젝트가 같은 백업 데이터를 쓰고 있어 지우지 않습니다: {}", "Another registered project uses the same backup data, so it is not deleted: {}",
                        other.display()
                    ));
                }
            }
            (storage, Some(ProjectLink::path_in(&root)))
        }
        None => {
            let storage = root.join(crate::repo::FOLDERSVN_DIR);
            ensure_real_dir(&storage)?;
            (storage, None)
        }
    };
    if !storage_exists(&storage) {
        bail!("{}", crate::tr!("백업 데이터 폴더가 아닙니다: {}", "Not a backup data folder: {}", storage.display()));
    }

    let repo = Repo::open(&root)?;
    repo.ensure_no_pending_restore()
        .context(crate::lang::pick("멈춘 롤백이 있어 백업 데이터를 지우지 않습니다. 롤백을 이어서 하거나 되돌린 뒤 다시 시도하세요", "A rollback stopped partway, so the backup data is not deleted. Continue the rollback or undo it, then try again"))?;
    let snapshots = repo.snapshots.list()?.len();
    let marks = repo
        .list_marks()
        .unwrap_or_default()
        .into_iter()
        .map(|mark| if mark.is_folder { format!("{}/", mark.path) } else { mark.path })
        .collect();
    let (files, bytes) = measure(&storage);
    Ok(RemovalPlan {
        project_root: root,
        storage,
        link,
        files,
        bytes,
        snapshots,
        marks,
    })
}

/// Checks that the folder the link file points to is directly under `projects/{uuid}` of the configured storage.
fn central_storage(link: &ProjectLink, central_root: Option<&Path>) -> Result<PathBuf> {
    uuid::Uuid::parse_str(&link.project_id)
        .map_err(|_| anyhow!("{}", crate::tr!("{LINK_FILE} 의 프로젝트 번호가 올바르지 않습니다: {}", "The project ID in {LINK_FILE} is invalid: {}", link.project_id)))?;
    let configured = central_root
        .ok_or_else(|| anyhow!("{}", crate::tr!("보관소가 설정되어 있지 않아 백업 데이터를 지우지 않습니다.", "The storage is not set, so the backup data is not deleted.")))?;
    let configured = fs::canonicalize(configured)
        .with_context(|| crate::tr!("보관소를 찾을 수 없습니다: {}", "Cannot find the storage: {}", configured.display()))?;
    let linked = fs::canonicalize(&link.central_root).ok();
    if linked.as_ref() != Some(&configured) {
        bail!("{}", crate::tr!(
            "이 프로젝트는 지금 설정된 보관소({})가 아닌 곳({})에 연결되어 있어 지우지 않습니다.", "This project is not linked to the current storage ({}) but to another place ({}), so it is not deleted.",
            configured.display(),
            link.central_root.display()
        ));
    }
    let projects = configured.join(PROJECTS_SUBDIR);
    let storage = projects.join(&link.project_id);
    ensure_real_dir(&storage)?;
    let canon = fs::canonicalize(&storage)?;
    if canon.parent() != Some(fs::canonicalize(&projects)?.as_path()) {
        bail!("{}", crate::tr!("보관소 밖의 폴더라 지우지 않습니다: {}", "The folder is outside the storage, so it is not deleted: {}", storage.display()));
    }
    Ok(canon)
}

/// Checks that this is a real folder, not a shortcut (symbolic link or junction).
fn ensure_real_dir(path: &Path) -> Result<()> {
    let md = fs::symlink_metadata(path)
        .with_context(|| crate::tr!("백업 데이터 폴더를 찾을 수 없습니다: {}", "Cannot find the backup data folder: {}", path.display()))?;
    if !md.is_dir() || md.file_type().is_symlink() || is_reparse_point(&md) {
        bail!("{}", crate::tr!("백업 데이터 폴더가 일반 폴더가 아니라 지우지 않습니다: {}", "The backup data folder is not a regular folder, so it is not deleted: {}", path.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

fn measure(dir: &Path) -> (u64, u64) {
    let mut files = 0;
    let mut bytes = 0;
    for entry in walkdir::WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_file() {
            files += 1;
            bytes += entry.metadata().map(|md| md.len()).unwrap_or(0);
        }
    }
    (files, bytes)
}

/// Name suffix of a backup data folder that has been renamed and is being deleted.
pub const DELETING_SUFFIX: &str = ".deleting";

/// Deletes the backup data of `plan`. Call only after stopping the watcher and other tasks.
///
/// The folder is renamed first; if any file in it is open, this fails without deleting anything. After the
/// rename, the link file and then the folder are deleted. Later failures are returned as warnings.
pub fn remove_storage(plan: &RemovalPlan) -> Result<RemovalOutcome> {
    let current = plan_removal_with_same_target(plan)?;
    let parent = current
        .parent()
        .ok_or_else(|| anyhow!("{}", crate::tr!("백업 데이터 폴더의 위치가 올바르지 않습니다", "The location of the backup data folder is invalid")))?;
    let name = current
        .file_name()
        .ok_or_else(|| anyhow!("{}", crate::tr!("백업 데이터 폴더의 이름이 올바르지 않습니다", "The name of the backup data folder is invalid")))?
        .to_string_lossy()
        .to_string();
    let mut deleting = parent.join(format!("{name}{DELETING_SUFFIX}"));
    let mut n = 1;
    while deleting.exists() {
        n += 1;
        deleting = parent.join(format!("{name}{DELETING_SUFFIX}{n}"));
    }
    fs::rename(&current, &deleting).with_context(|| {
        crate::lang::pick("백업 데이터를 쓰고 있는 프로그램이 있어 지우지 못했습니다. 탐색기 창이나 다른 프로그램을 닫고 다시 시도하세요", "A program is using the backup data, so it could not be deleted. Close File Explorer windows or other programs and try again")
    })?;

    let mut outcome = RemovalOutcome::default();
    if let Some(link) = &plan.link
        && let Err(e) = fs::remove_file(link)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        outcome.warnings.push(crate::tr!(
            "프로젝트 폴더의 연결 파일을 지우지 못했습니다. 직접 지우세요: {} ({e})", "Could not delete the link file in the project folder. Delete it yourself: {} ({e})",
            link.display()
        ));
    }
    // Delete the description file first so the project does not reappear in the storage list even if deletion is incomplete.
    let _ = fs::remove_file(deleting.join(crate::central::PROJECT_META_FILE));
    let (freed, error) = delete_with_progress(&deleting, plan);
    outcome.freed_bytes = freed;
    if let Some(e) = error {
        outcome.warnings.push(crate::tr!(
            "백업 데이터 일부를 지우지 못했습니다. 이 폴더를 직접 지우세요: {} ({e})", "Could not delete some backup data. Delete this folder yourself: {} ({e})",
            deleting.display()
        ));
    }
    Ok(outcome)
}

/// Deletes files one by one and reports progress. Continues past files that cannot be deleted, and
/// returns the bytes freed and the first error.
fn delete_with_progress(dir: &Path, plan: &RemovalPlan) -> (u64, Option<String>) {
    use crate::progress::{Amount, Phase, report};
    let mut amount = Amount {
        total_files: plan.files,
        total_bytes: plan.bytes,
        ..Amount::default()
    };
    report(Phase::Clean, &amount, "");
    let mut error = None;
    for entry in walkdir::WalkDir::new(dir).follow_links(false).contents_first(true) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                error.get_or_insert_with(|| e.to_string());
                continue;
            }
        };
        let path = entry.path();
        let result = if entry.file_type().is_dir() {
            fs::remove_dir(path)
        } else {
            let size = entry.metadata().map(|md| md.len()).unwrap_or(0);
            let removed = fs::remove_file(path);
            if removed.is_ok() {
                amount.files += 1;
                amount.bytes += size;
                let rel = path.strip_prefix(dir).unwrap_or(path).to_string_lossy();
                report(Phase::Clean, &amount, &rel);
            }
            removed
        };
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::NotFound
        {
            error.get_or_insert_with(|| format!("{}: {e}", path.display()));
        }
    }
    report(Phase::Clean, &amount, "");
    let freed = if dir.exists() { amount.bytes } else { plan.bytes.max(amount.bytes) };
    (freed, if dir.exists() { error.or(Some(crate::lang::pick("폴더가 남아 있습니다", "The folder still remains").into())) } else { None })
}

/// Does not delete if the link has changed since it was checked.
fn plan_removal_with_same_target(plan: &RemovalPlan) -> Result<PathBuf> {
    let storage = match ProjectLink::load(&plan.project_root)? {
        Some(link) => {
            let central = fs::canonicalize(&plan.storage)
                .ok()
                .and_then(|s| s.parent().and_then(Path::parent).map(Path::to_path_buf));
            central_storage(&link, central.as_deref())?
        }
        None => {
            let storage = plan.project_root.join(crate::repo::FOLDERSVN_DIR);
            ensure_real_dir(&storage)?;
            storage
        }
    };
    let same = fs::canonicalize(&storage).ok() == fs::canonicalize(&plan.storage).ok();
    if !same || plan.link.is_some() != ProjectLink::path_in(&plan.project_root).exists() {
        bail!("{}", crate::tr!("확인한 뒤 백업 데이터 위치가 바뀌어 지우지 않았습니다. 다시 시도하세요.", "The backup data location changed after the check, so nothing was deleted. Try again."));
    }
    Ok(storage)
}
