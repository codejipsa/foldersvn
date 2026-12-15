// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: Moves a registered original folder to another location (cut). Backup data and snapshots carry over.
//!
//! On the same volume it is only renamed. On another volume the original is renamed to a sibling (`{name}.foldersvn-moving`)
//! to lock it, copied to the new location and compared file by file. The old folder is deleted only after the registry is
//! updated (`commit`). Progress is kept in a record file so that after a crash [`recover`] either moves it back to the
//! original location or cleans up the remaining old folder.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::central::{ProjectLink, durable};
use crate::progress::{self, Amount, Phase};
use crate::relocate::{FREE_SPACE_MARGIN, PER_FILE_SLACK, copy_verified_via, free_bytes, measure, volume_of};
use crate::repo::Repo;

/// 2026-12-03: Suffix appended to the original folder name while moving to another volume.
pub const HOLD_SUFFIX: &str = ".foldersvn-moving";

/// 2026-12-03: Windows ERROR_NOT_SAME_DEVICE. For cases drive letters cannot tell apart, such as a volume mounted in a folder.
const ERROR_NOT_SAME_DEVICE: i32 = 17;

#[derive(Debug, Clone, Serialize)]
pub struct SourceMovePlan {
    pub src: PathBuf,
    pub dest: PathBuf,
    /// 2026-12-03: Different volume, so the old folder is deleted after copying.
    pub copy: bool,
    pub files: u64,
    pub bytes: u64,
    /// 2026-12-03: Free space needed for copying. 0 for a rename only.
    pub required_bytes: u64,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Default)]
pub struct SourceMoveOutcome {
    /// 2026-12-03: Old folder that was copied but could not be deleted. Its link file is deleted first.
    pub leftover: Option<PathBuf>,
}

/// 2026-12-03: Record for crash recovery. Whether `commit` happened is decided by whether `dest` is in the registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    src: PathBuf,
    dest: PathBuf,
    hold: Option<PathBuf>,
    partial: Option<PathBuf>,
}

/// 2026-12-03: Checks whether the move is possible and decides the destination: the same folder name under `dest_parent`.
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

/// 2026-12-03: Moves according to the plan. `commit` switches the registry to the new location; on failure it moves back.
/// `force_copy` is an option to exercise the copy path on systems with only one volume.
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

    // 2026-12-03: Renaming first stops before copying anything if a file is open, and keeps the original from changing during the copy.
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
            // 2026-12-03: At least the link file is deleted so the leftover copy does not point at the same backup data.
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

/// 2026-12-03: Deletes the old folder after copying. The link file goes first so it does not point at the same backup data.
fn remove_old(hold: &Path, total_files: u64) -> Result<()> {
    let link = ProjectLink::path_in(hold);
    if fs::symlink_metadata(&link).is_ok() {
        fs::remove_file(&link).with_context(|| format!("remove {link:?}"))?;
    }
    remove_tree(hold, Some(total_files))
}

/// 2026-12-03: Deletes a folder bottom-up. Windows cannot delete read-only files (.git objects etc.), so the attribute is cleared and the delete retried.
/// If `report` is given, progress is reported per file.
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

/// 2026-12-03: Finishes a move if its record remains. If the registry has the new location, deletes the old folder;
/// otherwise renames the original back and deletes the copy. Returns what was done.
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
                // 2026-12-03: The copy is deleted only if the original is back in place. The copy is a folder that did not exist before the move.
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
