// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 등록 해제할 때 프로젝트의 백업 데이터까지 지운다.
//!
//! 지울 폴더는 화면에서 받은 경로가 아니라 프로젝트의 연결 파일과 보관소 설정으로 다시 계산하고,
//! 설정된 보관소의 `projects/{uuid}` 바로 아래이거나 프로젝트 안의 `.foldersvn` 일 때만 지운다.

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::central::{CentralConfig, LINK_FILE, PROJECTS_SUBDIR, ProjectLink, storage_exists};
use crate::repo::Repo;

/// 지우기 전에 보여주는 내용과 실제로 지울 위치.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemovalPlan {
    pub project_root: PathBuf,
    /// 지울 백업 데이터 폴더.
    pub storage: PathBuf,
    /// 지울 연결 파일. 프로젝트 안에 백업 데이터가 있는 방식이면 None.
    pub link: Option<PathBuf>,
    pub files: u64,
    pub bytes: u64,
    pub snapshots: usize,
    /// 중요 표시한 파일·폴더.
    pub marks: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RemovalOutcome {
    pub freed_bytes: u64,
    /// 다 지우지 못했을 때의 안내.
    pub warnings: Vec<String>,
}

/// 저장된 보관소 설정과 등록 목록으로 계산한다.
pub fn plan_removal(project_root: &Path) -> Result<RemovalPlan> {
    let central_root = CentralConfig::load()?.central_root;
    let registered = crate::registry::Registry::load()?.projects;
    plan_removal_with(project_root, central_root.as_deref(), &registered)
}

/// `registered` 는 등록된 프로젝트 목록이다. 같은 백업 데이터를 쓰는 다른 프로젝트가 있으면 지우지
/// 않는다(연결 파일째 복사한 폴더).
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

/// 연결 파일이 가리키는 폴더가 설정된 보관소의 `projects/{uuid}` 바로 아래인지 확인한다.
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

/// 바로가기(심볼릭 링크·정션)가 아닌 실제 폴더인지 확인한다.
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

/// 이름을 바꾼 뒤 지우는 중인 백업 데이터 폴더의 이름 끝.
pub const DELETING_SUFFIX: &str = ".deleting";

/// `plan` 의 백업 데이터를 지운다. 감시와 다른 작업을 멈춘 뒤 불러야 한다.
///
/// 먼저 폴더 이름을 바꿔 열려 있는 파일이 있으면 아무것도 지우지 않고 실패한다. 이름을 바꾼 뒤에는
/// 연결 파일을 지우고 폴더를 지운다. 그 뒤의 실패는 경고로 돌려준다.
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
    // 다 지우지 못해도 보관소의 프로젝트 목록에 다시 나타나지 않도록 설명 파일부터 지운다.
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

/// 파일을 하나씩 지우며 진행 상황을 알린다. 지우지 못한 파일이 있어도 나머지는 계속 지우고,
/// 지운 용량과 첫 오류를 돌려준다.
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

/// 확인한 뒤 연결이 바뀌었으면 지우지 않는다.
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
