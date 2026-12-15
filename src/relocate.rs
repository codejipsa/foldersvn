// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Moving the central storage location.
//!
//! A move follows this order. Originals are deleted only after all links and settings are updated.
//! 1. Check target conflicts and free space
//! 2. Move each project (rename on the same volume, otherwise copy and compare contents)
//! 3. Update project links
//! 4. Save global settings (`commit`)
//! 5. Delete the originals of copied projects
//!
//! A failure in steps 1-4 is rolled back in reverse order.
//!
//! A storage folder moved in Explorer or whose drive letter changed is relinked without moving data.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::central::{
    CENTRAL_META_FILE, durable, CentralProjectMeta, PROJECTS_SUBDIR, ProjectLink,
    ensure_central_initialized, is_central_root, project_dir, scan_central_projects,
    storage_exists,
};
use crate::metadata::SnapshotStore;
use crate::progress::{self, Amount, Phase};
use crate::snapshot::ObjectStore;

/// Per-file allowance for cluster allocation making actual usage exceed the sum of file sizes.
pub(crate) const PER_FILE_SLACK: u64 = 4096;
pub(crate) const FREE_SPACE_MARGIN: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ProjectMove {
    pub id: String,
    pub src_root: PathBuf,
    /// Project folders with a link file pointing at this storage folder.
    pub holders: Vec<PathBuf>,
    pub bytes: u64,
    pub files: u64,
    /// Space needed to copy (sum of file sizes + per-file allowance).
    pub copy_bytes: u64,
}

impl ProjectMove {
    fn src(&self) -> PathBuf {
        project_dir(&self.src_root, &self.id)
    }
}

#[derive(Debug, Clone, Default)]
pub struct MovePlan {
    pub projects: Vec<ProjectMove>,
    pub total_bytes: u64,
    /// Free space required on the target volume. 0 for a move within the same volume.
    pub required_bytes: u64,
    /// Projects that have a link but whose storage data cannot be found.
    pub broken: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct MoveOutcome {
    pub moved: usize,
    /// Originals that could not be deleted after the move completed.
    pub leftovers: Vec<PathBuf>,
}

/// Rejects locations that cannot be used as storage. `new_root` must be a canonical path.
pub fn validate_central_location(new_root: &Path, registered: &[PathBuf]) -> Result<()> {
    if is_inside_central_projects(new_root) {
        return Err(anyhow!("{}", crate::tr!(
            "선택한 폴더가 다른 보관소의 데이터 폴더(projects) 안에 있습니다. 다른 폴더를 선택하세요.", "The selected folder is inside the data folder (projects) of another storage. Choose a different folder."
        )));
    }
    for project in registered {
        let Ok(project) = fs::canonicalize(project) else {
            continue;
        };
        if new_root.starts_with(&project) {
            return Err(anyhow!("{}", crate::tr!(
                "등록된 프로젝트 폴더 안은 보관소로 지정할 수 없습니다: {}", "A folder inside a registered project cannot be used as the storage: {}",
                project.display()
            )));
        }
    }
    Ok(())
}

/// Checks whether the path is inside `projects/` of an enclosing storage folder.
/// Rejecting merely because a parent has `central.json` would prevent moving from a drive root used as
/// storage to another folder on the same drive.
pub fn is_inside_central_projects(path: &Path) -> bool {
    path.ancestors().skip(1).any(|root| {
        root.join(CENTRAL_META_FILE).is_file() && path.starts_with(root.join(PROJECTS_SUBDIR))
    })
}

/// A project to relink, with information for judging whether it is the same storage folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectProject {
    pub project: PathBuf,
    pub id: String,
    pub snapshots: usize,
    /// Number and save time of the last intact snapshot. None if no snapshot is intact.
    pub latest: Option<(u64, String)>,
    /// Number of data items the last snapshot needs but are missing. The storage copy may be incomplete.
    pub missing_data: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconnectPlan {
    pub root: PathBuf,
    /// Whether `root` has the storage folder layout.
    pub is_central_root: bool,
    pub projects: Vec<ReconnectProject>,
    /// Disconnected projects with no history in `root`, or whose history cannot be read.
    pub unresolved: Vec<PathBuf>,
}

/// Projects whose link points at a missing storage folder. Missing or unreadable links are skipped.
pub fn missing_projects(projects: &[PathBuf]) -> Vec<PathBuf> {
    projects
        .iter()
        .filter(|project| disconnected_id(project).is_some())
        .cloned()
        .collect()
}

fn disconnected_id(project: &Path) -> Option<String> {
    let link = ProjectLink::load(project).ok()??;
    let storage = project_dir(&link.central_root, &link.project_id);
    (!storage_exists(&storage)).then_some(link.project_id)
}

/// Finds projects whose history can continue in `new_root`. Connected projects are not candidates.
/// Links, settings and originals are not changed.
pub fn plan_reconnect(new_root: &Path, registered: &[PathBuf]) -> Result<ReconnectPlan> {
    let root = fs::canonicalize(new_root)
        .with_context(|| crate::tr!("선택한 폴더를 열 수 없습니다: {new_root:?}", "Cannot open the selected folder: {new_root:?}"))?;
    validate_central_location(&root, registered)?;

    let mut plan = ReconnectPlan {
        is_central_root: is_central_root(&root),
        projects: Vec::new(),
        unresolved: Vec::new(),
        root,
    };
    // Unregistered folders whose link remains are included, so history continues when re-registered.
    let mut candidates = missing_projects(registered);
    for meta in scan_central_projects(&plan.root)? {
        if let Ok(path) = fs::canonicalize(&meta.source_path)
            && !registered.contains(&path)
            && !candidates.contains(&path)
            && disconnected_id(&path).is_some_and(|id| id == meta.id)
        {
            candidates.push(path);
        }
    }
    for project in candidates {
        let Some(id) = disconnected_id(&project) else {
            continue;
        };
        match inspect_storage(&plan.root, &id) {
            Ok((snapshots, latest, missing_data)) => plan.projects.push(ReconnectProject {
                project,
                id,
                snapshots,
                latest,
                missing_data,
            }),
            Err(_) => plan.unresolved.push(project),
        }
    }
    Ok(plan)
}

type StorageInfo = (usize, Option<(u64, String)>, usize);

fn inspect_storage(root: &Path, id: &str) -> Result<StorageInfo> {
    let storage = project_dir(root, id);
    if !is_project_storage(root, id) || !storage_exists(&storage) {
        bail!("{}", crate::tr!("프로젝트 저장소가 아닙니다: {storage:?}", "Not a project storage: {storage:?}"));
    }
    let store = SnapshotStore::new(storage.join("snapshots"));
    let count = store.list()?.len();
    let Some(snap) = store.latest()? else {
        return Ok((count, None, 0));
    };
    let objects = ObjectStore::new(storage.join("objects"));
    let hashes: BTreeSet<&String> = snap.files.values().collect();
    let missing = hashes.into_iter().filter(|hash| !objects.exists(hash)).count();
    let time = snap.timestamp.format("%Y-%m-%d %H:%M:%S").to_string();
    Ok((count, Some((snap.id, time)), missing))
}

/// Updates links per the checked plan without moving data. `commit` saves global settings;
/// on failure all links are restored. If data is missing, `accept_missing` must be true.
pub fn execute_reconnect(
    approved: &ReconnectPlan,
    registered: &[PathBuf],
    accept_missing: bool,
    commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let plan = plan_reconnect(&approved.root, registered)?;
    if plan != *approved {
        bail!("{}", crate::tr!("확인한 뒤 보관소나 프로젝트가 달라져 연결하지 않았습니다. 다시 확인하세요.", "The storage or projects changed after the check, so nothing was connected. Check again."));
    }
    let only_location = plan.is_central_root && plan.unresolved.is_empty();
    if plan.projects.is_empty() && !only_location {
        bail!("{}", crate::tr!("선택한 폴더에서 이어갈 수 있는 이력을 찾지 못했습니다.", "No history to continue was found in the selected folder."));
    }
    if !accept_missing && plan.projects.iter().any(|p| p.missing_data > 0) {
        bail!("{}", crate::tr!("마지막 회차의 데이터 일부가 없어 별도 동의가 필요합니다.", "Some data of the last snapshot is missing, so separate consent is needed."));
    }

    let mut undo = Undo::default();
    let result = plan
        .projects
        .iter()
        .try_for_each(|item| set_link(&item.project, &item.id, &plan.root, &mut undo))
        .and_then(|()| ensure_central_initialized(&plan.root))
        .and_then(|()| commit());
    if let Err(error) = result {
        let failures = undo.rollback();
        if failures.is_empty() {
            return Err(error.context(crate::lang::pick("연결하지 못해 원래 상태로 되돌렸습니다", "Could not connect, so the original state was restored")));
        }
        return Err(error.context(crate::tr!(
            "연결에 실패했고 일부는 되돌리지 못했습니다: {}", "Connecting failed and some changes could not be undone: {}",
            failures.join("; ")
        )));
    }
    Ok(())
}

fn set_link(holder: &Path, id: &str, root: &Path, undo: &mut Undo) -> Result<()> {
    let old = ProjectLink::load(holder)?
        .ok_or_else(|| anyhow!("{}", crate::tr!("링크 파일이 없습니다: {}", "The link file does not exist: {}", holder.display())))?;
    let new = ProjectLink {
        project_id: id.to_string(),
        central_root: root.to_path_buf(),
    };
    new.save(holder)?;
    undo.links.push((holder.to_path_buf(), old));
    Ok(())
}

/// true if the link does not point at the actual storage in `new_root`. Local-mode projects are excluded.
pub fn needs_restart(project: &Path, new_root: &Path) -> bool {
    match ProjectLink::load(project) {
        Ok(Some(link)) => {
            !same_dir(&link.central_root, new_root) || !is_project_storage(new_root, &link.project_id)
        }
        Ok(None) => false,
        Err(_) => true,
    }
}

/// Computes what to move and the space required. Writes nothing to disk.
pub fn plan_move(
    old_root: Option<&Path>,
    new_root: &Path,
    registered: &[PathBuf],
) -> Result<MovePlan> {
    let mut found: BTreeMap<String, ProjectMove> = BTreeMap::new();
    let mut broken = Vec::new();

    if let Some(old) = old_root.filter(|p| p.exists() && !same_dir(p, new_root)) {
        let old = fs::canonicalize(old)?;
        for meta in scan_central_projects(&old)? {
            if is_project_storage(&old, &meta.id) {
                add_source(&mut found, &old, &meta.id)?;
            }
        }
    }

    for project in registered {
        let link = match ProjectLink::load(project) {
            Ok(Some(link)) => link,
            Ok(None) => continue,
            Err(_) => {
                broken.push(project.clone());
                continue;
            }
        };
        if !is_project_storage(&link.central_root, &link.project_id) {
            broken.push(project.clone());
            continue;
        }
        if same_dir(&link.central_root, new_root) {
            continue;
        }
        let root = fs::canonicalize(&link.central_root)?;
        add_source(&mut found, &root, &link.project_id)?;
    }

    let mut plan = MovePlan {
        broken,
        ..Default::default()
    };
    let target_volume = volume_of(new_root);
    for (_, mut item) in found {
        let dest = project_dir(new_root, &item.id);
        if dest.exists() {
            return Err(anyhow!("{}", crate::tr!(
                "새 보관소에 같은 ID의 데이터가 이미 있어 이동할 수 없습니다: {}", "The new storage already has data with the same ID, so it cannot be moved: {}",
                dest.display()
            )));
        }

        let mut candidates = registered.to_vec();
        candidates.push(CentralProjectMeta::load(&item.src_root, &item.id)?.source_path);
        for candidate in candidates {
            let Ok(Some(link)) = ProjectLink::load(&candidate) else {
                continue;
            };
            let Ok(canon) = fs::canonicalize(&candidate) else {
                continue;
            };
            if link.project_id == item.id
                && same_dir(&link.central_root, &item.src_root)
                && !item.holders.contains(&canon)
            {
                item.holders.push(canon);
            }
        }

        let (bytes, files) = measure(&item.src())?;
        item.bytes = bytes;
        item.files = files;
        item.copy_bytes = bytes + files * PER_FILE_SLACK;
        plan.total_bytes += bytes;
        if volume_of(&item.src_root) != target_volume {
            plan.required_bytes += item.copy_bytes;
        }
        plan.projects.push(item);
    }
    if plan.required_bytes > 0 {
        plan.required_bytes += FREE_SPACE_MARGIN;
    }
    Ok(plan)
}

/// Moves per the plan. `commit` saves global settings; on failure the whole move is rolled back.
pub fn execute_move(
    plan: &MovePlan,
    new_root: &Path,
    commit: impl FnOnce() -> Result<()>,
) -> Result<MoveOutcome> {
    execute_move_with(plan, new_root, false, commit)
}

/// `force_copy` exercises the copy path on systems with only one volume.
#[doc(hidden)]
pub fn execute_move_with(
    plan: &MovePlan,
    new_root: &Path,
    force_copy: bool,
    commit: impl FnOnce() -> Result<()>,
) -> Result<MoveOutcome> {
    ensure_free(new_root, plan.required_bytes)?;
    ensure_central_initialized(new_root)?;

    let mut undo = Undo::default();
    if let Err(error) = apply(plan, new_root, force_copy, &mut undo).and_then(|_| commit()) {
        let failures = undo.rollback();
        if failures.is_empty() {
            return Err(error.context(crate::lang::pick("이동하지 못해 원래 상태로 되돌렸습니다", "Could not move, so the original state was restored")));
        }
        return Err(error.context(crate::tr!(
            "이동에 실패했고 일부는 되돌리지 못했습니다: {}", "Moving failed and some changes could not be undone: {}",
            failures.join("; ")
        )));
    }

    let mut outcome = MoveOutcome {
        moved: plan.projects.len(),
        ..Default::default()
    };
    for entry in undo.entries.iter().filter(|e| e.copied) {
        if fs::remove_dir_all(&entry.src).is_err() {
            outcome.leftovers.push(entry.src.clone());
        }
    }
    Ok(outcome)
}

struct MovedEntry {
    src: PathBuf,
    dest: PathBuf,
    copied: bool,
}

#[derive(Default)]
struct Undo {
    entries: Vec<MovedEntry>,
    links: Vec<(PathBuf, ProjectLink)>,
}

impl Undo {
    fn rollback(&self) -> Vec<String> {
        let mut failures = Vec::new();
        for (holder, link) in self.links.iter().rev() {
            if let Err(e) = link.save(holder) {
                failures.push(format!("{}: {e}", holder.display()));
            }
        }
        for entry in self.entries.iter().rev() {
            let result = if entry.copied {
                fs::remove_dir_all(&entry.dest)
            } else {
                fs::rename(&entry.dest, &entry.src)
            };
            if let Err(e) = result {
                failures.push(format!("{}: {e}", entry.dest.display()));
            }
        }
        failures
    }
}

fn apply(plan: &MovePlan, new_root: &Path, force_copy: bool, undo: &mut Undo) -> Result<()> {
    let mut amount = Amount {
        total_files: plan.projects.iter().map(|p| p.files).sum(),
        total_bytes: plan.total_bytes,
        ..Default::default()
    };
    progress::report(Phase::Move, &amount, "");
    for item in &plan.projects {
        let src = item.src();
        let dest = project_dir(new_root, &item.id);
        // rename can replace an empty target folder, so check again right before it.
        if dest.exists() {
            return Err(anyhow!("{}", crate::tr!("대상 폴더가 이미 있습니다: {}", "The target folder already exists: {}", dest.display())));
        }
        let copied = force_copy || fs::rename(&src, &dest).is_err();
        if copied {
            ensure_free(new_root, item.copy_bytes)?;
            copy_verified(&src, &dest, |files, bytes, file| {
                let current = Amount {
                    files: (amount.files + files).min(amount.total_files),
                    bytes: (amount.bytes + bytes).min(amount.total_bytes),
                    ..amount.clone()
                };
                progress::report(Phase::Move, &current, &file.to_string_lossy());
            })?;
        }
        amount.files += item.files;
        amount.bytes += item.bytes;
        progress::report(Phase::Move, &amount, "");
        undo.entries.push(MovedEntry { src, dest, copied });
    }

    for item in &plan.projects {
        for holder in &item.holders {
            set_link(holder, &item.id, new_root, undo)?;
        }
    }
    Ok(())
}

/// Copies to a temporary folder, flushes to disk, compares with the original and renames to the final name.
fn copy_verified(
    src: &Path,
    dest: &Path,
    on_progress: impl Fn(u64, u64, &Path),
) -> Result<()> {
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{}", crate::tr!("잘못된 대상 경로: {}", "Invalid target path: {}", dest.display())))?;
    let partial = dest.with_file_name(format!("{name}.partial-{}", Uuid::new_v4()));
    copy_verified_via(src, dest, &partial, on_progress)
}

/// 2026-12-03: [`copy_verified`] using `partial` as the temporary folder. The caller records its location for cleanup after an interruption.
pub(crate) fn copy_verified_via(
    src: &Path,
    dest: &Path,
    partial: &Path,
    on_progress: impl Fn(u64, u64, &Path),
) -> Result<()> {
    let partial = partial.to_path_buf();

    let (mut files, mut bytes) = (0, 0);
    let mut copy = || -> Result<()> {
        for entry in WalkDir::new(src) {
            let entry = entry?;
            let rel = entry.path().strip_prefix(src)?;
            let target = partial.join(rel);
            if entry.file_type().is_dir() {
                fs::create_dir_all(&target)?;
            } else if entry.file_type().is_file() {
                // Report the file first so it is visible even while a large file is copying.
                on_progress(files, bytes, rel);
                let copied = fs::copy(entry.path(), &target)
                    .with_context(|| crate::tr!("복사 실패: {}", "Copy failed: {}", entry.path().display()))?;
                // The original is deleted after the move, so the copy must be flushed to disk.
                sync_copied(&target)?;
                if !same_content(entry.path(), &target)? {
                    return Err(anyhow!("{}", crate::tr!(
                        "복사본이 원본과 다릅니다: {}", "The copy differs from the original: {}",
                        entry.path().display()
                    )));
                }
                files += 1;
                bytes += copied;
                on_progress(files, bytes, rel);
            } else {
                return Err(unsupported(entry.path()));
            }
        }
        durable::sync_tree_dirs(&partial);
        fs::rename(&partial, dest)?;
        if let Some(parent) = dest.parent() {
            durable::sync_dir(parent);
        }
        Ok(())
    };
    let result = copy();

    if result.is_err() && partial.exists() {
        let _ = fs::remove_dir_all(&partial);
    }
    result
}

/// 2026-12-03: Windows cannot open a read-only file with a write handle, so flushing fails. Clear the attribute, flush, then restore it.
fn sync_copied(path: &Path) -> Result<()> {
    let perms = fs::metadata(path)?.permissions();
    if !perms.readonly() {
        return durable::sync_file(path);
    }
    let mut writable = perms.clone();
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    fs::set_permissions(path, writable)?;
    let synced = durable::sync_file(path);
    fs::set_permissions(path, perms)?;
    synced
}

fn same_content(a: &Path, b: &Path) -> Result<bool> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(false);
    }
    let mut a = BufReader::new(File::open(a)?);
    let mut b = BufReader::new(File::open(b)?);
    let mut buf_a = vec![0u8; 64 * 1024];
    let mut buf_b = vec![0u8; 64 * 1024];
    loop {
        let n = a.read(&mut buf_a)?;
        if n == 0 {
            return Ok(b.read(&mut buf_b)? == 0);
        }
        if b.read_exact(&mut buf_b[..n]).is_err() || buf_a[..n] != buf_b[..n] {
            return Ok(false);
        }
    }
}

fn add_source(
    found: &mut BTreeMap<String, ProjectMove>,
    src_root: &Path,
    id: &str,
) -> Result<()> {
    if let Some(existing) = found.get(id) {
        if !same_dir(&existing.src_root, src_root) {
            return Err(anyhow!("{}", crate::tr!("같은 ID의 데이터가 두 보관소에 있습니다: {id}", "Data with the same ID exists in both storages: {id}")));
        }
        return Ok(());
    }
    found.insert(
        id.to_string(),
        ProjectMove {
            id: id.to_string(),
            src_root: src_root.to_path_buf(),
            holders: Vec::new(),
            bytes: 0,
            files: 0,
            copy_bytes: 0,
        },
    );
    Ok(())
}

/// The ID is used in move and delete paths, so only canonical UUIDs are accepted (blocks `..` and other path tricks).
fn is_project_storage(root: &Path, id: &str) -> bool {
    let valid_id = Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id);
    valid_id
        && fs::symlink_metadata(project_dir(root, id)).is_ok_and(|m| m.is_dir())
        && CentralProjectMeta::load(root, id).is_ok_and(|m| m.id == id)
}

pub(crate) fn measure(dir: &Path) -> Result<(u64, u64)> {
    let (mut bytes, mut files) = (0, 0);
    for entry in WalkDir::new(dir) {
        let entry = entry?;
        if entry.file_type().is_file() {
            bytes += entry.metadata()?.len();
            files += 1;
        } else if !entry.file_type().is_dir() {
            return Err(unsupported(entry.path()));
        }
    }
    Ok((bytes, files))
}

fn unsupported(path: &Path) -> anyhow::Error {
    anyhow!("{}", crate::tr!("링크 등 지원하지 않는 항목이 있습니다: {}", "There are unsupported items such as links: {}", path.display()))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Drive or UNC share of a canonical path. Volumes mounted on folders are not distinguished;
/// in that case rename fails and free space is checked again right before copying.
pub(crate) fn volume_of(path: &Path) -> Option<OsString> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match canon.components().next() {
        Some(Component::Prefix(p)) => Some(p.as_os_str().to_ascii_lowercase()),
        _ => None,
    }
}

pub(crate) fn ensure_free(path: &Path, required: u64) -> Result<()> {
    if required == 0 {
        return Ok(());
    }
    let free = free_bytes(path)?;
    if free < required {
        return Err(anyhow!("{}", crate::tr!(
            "새 보관소의 여유 공간이 부족합니다 (필요 {required} 바이트, 여유 {free} 바이트)", "Not enough free space in the new storage (need {required} bytes, free {free} bytes)"
        )));
    }
    Ok(())
}

/// Free space available to the current user. Per-user quotas are taken into account.
#[cfg(windows)]
pub fn free_bytes(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            available: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    // UNC paths need a trailing backslash.
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.last() != Some(&(b'\\' as u16)) {
        wide.push(b'\\' as u16);
    }
    wide.push(0);

    let mut available = 0u64;
    // SAFETY: `wide` is NUL-terminated, and the output pointers are valid or NULL where the API allows.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| crate::tr!("여유 공간 확인 실패: {}", "Could not check free space: {}", path.display()));
    }
    Ok(available)
}

#[cfg(not(windows))]
pub fn free_bytes(_path: &Path) -> Result<u64> {
    Err(anyhow!("{}", crate::tr!("이 운영체제에서는 여유 공간을 확인할 수 없습니다", "Free space cannot be checked on this operating system")))
}
