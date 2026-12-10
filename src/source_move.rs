// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: 등록된 원본 폴더를 다른 위치로 옮긴다(잘라내기). 백업 데이터와 회차는 그대로 이어진다.
//!
//! 같은 볼륨이면 이름만 바꾼다. 다른 볼륨이면 원본을 옆 이름(`{이름}.foldersvn-moving`)으로 바꿔
//! 잠근 뒤 새 위치에 복사하고 파일마다 내용을 비교한다. 등록 목록을 바꾼(`commit`) 뒤에만 옛 폴더를
//! 지운다. 진행 상황은 기록 파일에 남겨, 중간에 꺼지면 [`recover`] 가 원래 위치로 되돌리거나
//! 남은 옛 폴더를 정리한다.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::central::{ProjectLink, durable};
use crate::progress::{self, Amount, Phase};
use crate::relocate::{FREE_SPACE_MARGIN, PER_FILE_SLACK, copy_verified_via, free_bytes, measure, volume_of};
use crate::repo::Repo;

/// 2026-12-03: 다른 볼륨으로 옮기는 동안 원본 폴더에 붙이는 이름 끝.
pub const HOLD_SUFFIX: &str = ".foldersvn-moving";

/// 2026-12-03: 윈도우 ERROR_NOT_SAME_DEVICE. 폴더에 연결된 볼륨처럼 드라이브 문자로 구분하지 못한 경우.
const ERROR_NOT_SAME_DEVICE: i32 = 17;

#[derive(Debug, Clone, Serialize)]
pub struct SourceMovePlan {
    pub src: PathBuf,
    pub dest: PathBuf,
    /// 2026-12-03: 다른 볼륨이라 복사 후 옛 폴더를 지운다.
    pub copy: bool,
    pub files: u64,
    pub bytes: u64,
    /// 2026-12-03: 복사에 필요한 여유 공간. 이름만 바꾸면 0.
    pub required_bytes: u64,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Default)]
pub struct SourceMoveOutcome {
    /// 2026-12-03: 복사는 끝났지만 지우지 못한 옛 폴더. 연결 파일은 먼저 지운다.
    pub leftover: Option<PathBuf>,
}

/// 2026-12-03: 중단 복구용 기록. `commit` 여부는 등록 목록에 `dest` 가 있는지로 판단한다.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    src: PathBuf,
    dest: PathBuf,
    hold: Option<PathBuf>,
    partial: Option<PathBuf>,
}

/// 2026-12-03: 옮길 수 있는지 확인하고 옮길 위치를 정한다. 새 위치는 `dest_parent` 아래 같은 폴더 이름이다.
pub fn plan(
    src: &Path,
    dest_parent: &Path,
    registered: &[PathBuf],
    central_root: Option<&Path>,
) -> Result<SourceMovePlan> {
    let src = fs::canonicalize(src)
        .with_context(|| crate::tr!("원본 폴더를 찾을 수 없습니다: {}", "Cannot find the source folder: {}", src.display()))?;
    if !src.is_dir() {
        bail!("{}", crate::tr!("원본이 폴더가 아닙니다: {}", "The source is not a folder: {}", src.display()));
    }
    let registered: Vec<PathBuf> = registered
        .iter()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    if !registered.contains(&src) {
        bail!("{}", crate::tr!("등록된 프로젝트가 아닙니다: {}", "Not a registered project: {}", src.display()));
    }
    let repo = Repo::open(&src)?;
    repo.ensure_no_pending_restore()
        .context(crate::lang::pick("멈춘 롤백이 있어 옮기지 않습니다. 롤백을 이어서 하거나 되돌린 뒤 다시 시도하세요", "A rollback stopped partway, so the folder is not moved. Continue the rollback or undo it, then try again"))?;
    drop(repo);

    let parent = fs::canonicalize(dest_parent)
        .with_context(|| crate::tr!("옮길 위치를 찾을 수 없습니다: {}", "Cannot find the destination: {}", dest_parent.display()))?;
    if !parent.is_dir() {
        bail!("{}", crate::tr!("옮길 위치가 폴더가 아닙니다: {}", "The destination is not a folder: {}", parent.display()));
    }
    if src.parent() == Some(parent.as_path()) {
        bail!("{}", crate::tr!("지금 있는 위치와 같습니다. 다른 폴더를 고르세요.", "That is the current location. Choose a different folder."));
    }
    if parent.starts_with(&src) {
        bail!("{}", crate::tr!("옮길 폴더 안으로는 옮길 수 없습니다.", "Cannot move a folder into itself."));
    }
    let name = src
        .file_name()
        .ok_or_else(|| anyhow!("{}", crate::tr!("드라이브 전체는 옮길 수 없습니다: {}", "Cannot move a whole drive: {}", src.display())))?;
    let dest = parent.join(name);
    if fs::symlink_metadata(&dest).is_ok() {
        bail!("{}", crate::tr!("옮길 위치에 같은 이름의 폴더나 파일이 이미 있습니다: {}", "A folder or file with the same name already exists at the destination: {}", dest.display()));
    }
    crate::central::check_project_location_with(&dest, central_root)?;
    for other in registered.iter().filter(|p| **p != src) {
        if dest.starts_with(other) {
            bail!("{}", crate::tr!("다른 등록 프로젝트 안으로는 옮길 수 없습니다: {}", "Cannot move into another registered project: {}", other.display()));
        }
        if other.starts_with(&src) {
            bail!("{}", crate::tr!("이 폴더 안에 다른 등록 프로젝트가 있어 옮길 수 없습니다: {}", "This folder contains another registered project, so it cannot be moved: {}", other.display()));
        }
    }

    let copy = volume_of(&src) != volume_of(&parent);
    let mut plan = SourceMovePlan {
        src,
        dest,
        copy,
        files: 0,
        bytes: 0,
        required_bytes: 0,
        free_bytes: None,
    };
    if copy {
        fill_copy_size(&mut plan, &parent)?;
    }
    Ok(plan)
}

fn fill_copy_size(plan: &mut SourceMovePlan, parent: &Path) -> Result<()> {
    let (bytes, files) = measure(&plan.src)?;
    plan.files = files;
    plan.bytes = bytes;
    plan.required_bytes = bytes + files * PER_FILE_SLACK + FREE_SPACE_MARGIN;
    plan.free_bytes = free_bytes(parent).ok();
    Ok(())
}

/// 2026-12-03: 계획대로 옮긴다. `commit` 은 등록 목록을 새 위치로 바꾸며, 실패하면 원래 위치로 되돌린다.
/// `force_copy` 는 볼륨이 하나뿐인 환경에서 복사 경로를 검증하기 위한 옵션이다.
pub fn execute(
    plan: &SourceMovePlan,
    journal_path: &Path,
    force_copy: bool,
    commit: impl FnOnce(&Path) -> Result<()>,
) -> Result<SourceMoveOutcome> {
    if fs::symlink_metadata(&plan.dest).is_ok() {
        bail!("{}", crate::tr!("옮길 위치에 같은 이름의 폴더나 파일이 이미 있습니다: {}", "A folder or file with the same name already exists at the destination: {}", plan.dest.display()));
    }
    if plan.copy || force_copy {
        return copy_move(plan, journal_path, commit);
    }

    save_journal(journal_path, &Journal { src: plan.src.clone(), dest: plan.dest.clone(), hold: None, partial: None })?;
    progress::report(Phase::Move, &Amount::default(), "");
    if let Err(e) = fs::rename(&plan.src, &plan.dest) {
        if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) {
            let mut plan = plan.clone();
            plan.copy = true;
            if let Some(parent) = plan.dest.parent().map(Path::to_path_buf) {
                fill_copy_size(&mut plan, &parent)?;
            }
            return copy_move(&plan, journal_path, commit);
        }
        clear_journal(journal_path);
        return Err(in_use(e));
    }
    sync_parents(plan);
    if let Err(e) = commit(&plan.dest) {
        if let Err(back) = fs::rename(&plan.dest, &plan.src) {
            return Err(e.context(crate::tr!(
                "등록 목록을 바꾸지 못했고 폴더도 원래 위치로 되돌리지 못했습니다. 폴더는 {} 에 있습니다: {back}", "Could not update the registered list and could not move the folder back. The folder is at {}: {back}",
                plan.dest.display()
            )));
        }
        clear_journal(journal_path);
        return Err(e.context(crate::lang::pick("등록 목록을 바꾸지 못해 원래 위치로 되돌렸습니다", "Could not update the registered list, so the folder was moved back")));
    }
    clear_journal(journal_path);
    Ok(SourceMoveOutcome::default())
}

fn copy_move(
    plan: &SourceMovePlan,
    journal_path: &Path,
    commit: impl FnOnce(&Path) -> Result<()>,
) -> Result<SourceMoveOutcome> {
    if let Some(free) = plan.dest.parent().and_then(|p| free_bytes(p).ok())
        && free < plan.required_bytes
    {
        bail!("{}", crate::tr!(
            "옮길 위치의 여유 공간이 부족합니다 (필요 {} 바이트, 여유 {free} 바이트)", "Not enough free space at the destination (need {} bytes, free {free} bytes)",
            plan.required_bytes
        ));
    }
    let name = plan
        .src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{}", crate::tr!("폴더 이름을 읽을 수 없습니다: {}", "Cannot read the folder name: {}", plan.src.display())))?;
    let hold = plan.src.with_file_name(format!("{name}{HOLD_SUFFIX}"));
    if fs::symlink_metadata(&hold).is_ok() {
        bail!("{}", crate::tr!("이전 이관에서 남은 폴더가 있습니다. 확인한 뒤 지우고 다시 시도하세요: {}", "A folder left from a previous move exists. Check it, delete it, and try again: {}", hold.display()));
    }
    let partial = plan.dest.with_file_name(format!("{name}{HOLD_SUFFIX}-copy"));
    if fs::symlink_metadata(&partial).is_ok() {
        bail!("{}", crate::tr!("이전 이관에서 남은 복사 폴더가 있습니다. 확인한 뒤 지우고 다시 시도하세요: {}", "A copy folder left from a previous move exists. Check it, delete it, and try again: {}", partial.display()));
    }
    save_journal(
        journal_path,
        &Journal { src: plan.src.clone(), dest: plan.dest.clone(), hold: Some(hold.clone()), partial: Some(partial.clone()) },
    )?;

    // 2026-12-03: 이름을 먼저 바꿔 열린 파일이 있으면 아무것도 복사하기 전에 멈추고, 복사 중 원본이 바뀌지 않게 한다.
    if let Err(e) = fs::rename(&plan.src, &hold) {
        clear_journal(journal_path);
        return Err(in_use(e));
    }
    let restore = |error: anyhow::Error| -> anyhow::Error {
        if let Err(back) = fs::rename(&hold, &plan.src) {
            return error.context(crate::tr!(
                "원본 폴더 이름을 되돌리지 못했습니다. 원본은 {} 에 있습니다: {back}", "Could not restore the source folder name. The source folder is at {}: {back}",
                hold.display()
            ));
        }
        clear_journal(journal_path);
        error.context(crate::lang::pick("옮기지 못해 원래 위치로 되돌렸습니다. 원본은 그대로입니다", "Could not move, so the folder was moved back. The source folder is unchanged"))
    };

    let total = Amount { total_files: plan.files, total_bytes: plan.bytes, ..Default::default() };
    progress::report(Phase::Move, &total, "");
    let copied = copy_verified_via(&hold, &plan.dest, &partial, |files, bytes, file| {
        let current = Amount {
            files: files.min(total.total_files),
            bytes: bytes.min(total.total_bytes),
            ..total.clone()
        };
        progress::report(Phase::Move, &current, &file.to_string_lossy());
    });
    if let Err(e) = copied {
        return Err(restore(e));
    }
    if let Err(e) = commit(&plan.dest) {
        if let Err(remove) = remove_tree(&plan.dest, None) {
            // 2026-12-03: 남은 복사본이 같은 백업 데이터를 가리키지 않게 연결 파일만이라도 지운다.
            let _ = fs::remove_file(ProjectLink::path_in(&plan.dest));
            return Err(restore(e).context(crate::tr!(
                "새 위치의 복사본을 다 지우지 못했습니다. 확인한 뒤 지우세요: {} ({remove:#})", "Could not delete the whole copy at the new location. Check it and delete it: {} ({remove:#})",
                plan.dest.display()
            )));
        }
        return Err(restore(e));
    }

    let mut outcome = SourceMoveOutcome::default();
    if remove_old(&hold, plan.files).is_ok() {
        clear_journal(journal_path);
    } else {
        outcome.leftover = Some(hold);
    }
    Ok(outcome)
}

/// 2026-12-03: 복사를 마친 옛 폴더를 지운다. 같은 백업 데이터를 가리키지 않도록 연결 파일부터 지운다.
fn remove_old(hold: &Path, total_files: u64) -> Result<()> {
    let link = ProjectLink::path_in(hold);
    if fs::symlink_metadata(&link).is_ok() {
        fs::remove_file(&link).with_context(|| format!("remove {link:?}"))?;
    }
    remove_tree(hold, Some(total_files))
}

/// 2026-12-03: 폴더를 아래쪽부터 지운다. 윈도우는 읽기 전용 파일(.git 객체 등)을 지우지 못하므로 속성을 풀고 다시 지운다.
/// `report` 가 있으면 파일마다 진행 상황을 알린다.
fn remove_tree(root: &Path, report: Option<u64>) -> Result<()> {
    let mut amount = Amount { total_files: report.unwrap_or(0), ..Default::default() };
    if report.is_some() {
        progress::report(Phase::Tidy, &amount, "");
    }
    for entry in WalkDir::new(root).contents_first(true) {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type().is_dir() {
            fs::remove_dir(path).with_context(|| format!("remove {path:?}"))?;
            continue;
        }
        if fs::remove_file(path).is_err() {
            if let Ok(meta) = fs::symlink_metadata(path) {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
            fs::remove_file(path).with_context(|| format!("remove {path:?}"))?;
        }
        if report.is_some() {
            amount.files += 1;
            amount.total_files = amount.total_files.max(amount.files);
            progress::report(Phase::Tidy, &amount, &path.to_string_lossy());
        }
    }
    Ok(())
}

/// 2026-12-03: 이관 기록이 남아 있으면 마무리한다. 등록 목록에 새 위치가 있으면 옛 폴더를 지우고,
/// 없으면 원본을 원래 이름으로 되돌린 뒤 복사본을 지운다. 처리한 내용을 돌려준다.
pub fn recover(journal_path: &Path, is_registered: impl Fn(&Path) -> bool) -> Result<Option<String>> {
    let Some(journal) = durable::load_json_with_backup::<Journal>(journal_path, crate::lang::pick("원본소스 이관 기록", "move source folder record"))? else {
        return Ok(None);
    };
    let exists = |p: &Path| fs::symlink_metadata(p).is_ok();
    let message = if is_registered(&journal.dest) {
        match &journal.hold {
            Some(hold) if exists(hold) => {
                remove_old(hold, 0).with_context(|| crate::tr!("이관 뒤 남은 옛 폴더를 지우지 못했습니다: {}", "Could not delete the old folder left after the move: {}", hold.display()))?;
                crate::tr!("이관 뒤 남은 옛 폴더를 정리했습니다: {}", "Cleaned up the old folder left after the move: {}", hold.display())
            }
            _ => String::new(),
        }
    } else {
        match &journal.hold {
            None => {
                if !exists(&journal.src) && exists(&journal.dest) {
                    fs::rename(&journal.dest, &journal.src).with_context(|| {
                        crate::tr!("중단된 이관을 되돌리지 못했습니다. 원본은 {} 에 있습니다", "Could not undo the interrupted move. The source folder is at {}", journal.dest.display())
                    })?;
                }
            }
            Some(hold) => {
                if exists(hold) && !exists(&journal.src) {
                    fs::rename(hold, &journal.src).with_context(|| {
                        crate::tr!("중단된 이관을 되돌리지 못했습니다. 원본은 {} 에 있습니다", "Could not undo the interrupted move. The source folder is at {}", hold.display())
                    })?;
                }
                if let Some(partial) = &journal.partial
                    && exists(partial)
                {
                    remove_tree(partial, None)?;
                }
                // 2026-12-03: 원본이 제자리에 있을 때만 복사본을 지운다. 복사본은 이관 전에는 없던 폴더다.
                if exists(&journal.src) && exists(&journal.dest) {
                    remove_tree(&journal.dest, None)?;
                }
            }
        }
        crate::tr!("중단된 원본소스 이관을 되돌렸습니다: {}", "Undid the interrupted source folder move: {}", journal.src.display())
    };
    clear_journal(journal_path);
    Ok((!message.is_empty()).then_some(message))
}

fn save_journal(path: &Path, journal: &Journal) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    durable::save_json_with_backup(path, journal)
}

fn clear_journal(path: &Path) {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path.with_file_name(name));
}

fn sync_parents(plan: &SourceMovePlan) {
    for dir in [plan.src.parent(), plan.dest.parent()].into_iter().flatten() {
        durable::sync_dir(dir);
    }
}

fn in_use(e: std::io::Error) -> anyhow::Error {
    anyhow!("{}", crate::tr!(
        "폴더를 옮기지 못했습니다. 이 폴더의 파일이나 폴더를 연 프로그램(편집기, 탐색기 창, 터미널 등)을 닫고 다시 시도하세요. 아무것도 바꾸지 않았습니다. ({e})", "Could not move the folder. Close programs that have its files or folders open (editor, File Explorer window, terminal, etc.) and try again. Nothing was changed. ({e})"
    ))
}
