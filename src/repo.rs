// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use walkdir::WalkDir;

use crate::assemble::{Archive, prepare_empty_folder};
use crate::central::{
    CentralProjectMeta, LINK_FILE, ProjectLink, ensure_central_initialized, new_project_id,
    project_dir, storage_exists,
};
use crate::metadata::{FileChanges, Snapshot, SnapshotStore, empty_folders};
use crate::policy::{BackupPolicy, PathFilter};
use crate::parallel;
use crate::progress::{self, Amount, Phase};
use crate::restore::{PendingRestore, RestoreKind, RestoreLog, RestoreStatus};
use crate::snapshot::{ObjectStore, SaveFileError};

pub const FOLDERSVN_DIR: &str = ".foldersvn";

/// Outputs that tools can regenerate. Dev servers keep rewriting them, so they are excluded from
/// snapshots and restore regardless of project settings.
const GENERATED_DIRS: [&str; 5] = [".next", ".nuxt", ".svelte-kit", ".turbo", ".parcel-cache"];

/// 2026-12-10: Lock files Office keeps while a document is open, and temp files it uses briefly on save.
/// `~$report.xlsx` (Excel/Word/PowerPoint lock), `~WRL0001.tmp` (Word), `ppt1A2B.tmp` (PowerPoint),
/// `.~lock.report#` (LibreOffice). The 8-character extensionless names Excel uses on save cannot be told apart
/// from regular files, so they are not included.
pub fn is_office_temp(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with("~$")
        || (name.starts_with('~') && lower.ends_with(".tmp"))
        || (lower.starts_with("ppt") && lower.ends_with(".tmp"))
        || (name.starts_with(".~lock.") && name.ends_with('#'))
}

/// File recording the snapshot last applied to `latest/`. Kept in the same folder as `latest/`.
const MIRROR_STATE_FILE: &str = "latest_state.json";

/// Name suffix of temp files used to swap in restored files once fully written. Skipped by snapshots and the watcher.
pub const TEMP_SUFFIX: &str = ".foldersvn-tmp";

/// Counter that keeps temp files distinct when created concurrently in the same folder.
static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Lock file that keeps the CLI and GUI from modifying the same storage at once.
const LOCK_FILE: &str = "storage.lock";

/// Maximum number of files listed in an error message.
const MAX_LISTED_FILES: usize = 10;

use crate::scan_cache::{self, FileMeta};

/// Per-storage operation lock. `Repo` is reopened on every call, so this is shared process-wide.
static STORAGE_LOCKS: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

/// Hash cache used only for change counts. It does not guarantee blobs are stored, so snapshots do not use it.
static STATUS_CACHE: Mutex<BTreeMap<PathBuf, BTreeMap<String, FileMeta>>> =
    Mutex::new(BTreeMap::new());

/// Per-project change counting lock. Counting the same project concurrently reads the same files repeatedly,
/// so a later request waits for the earlier one and then counts quickly from its record.
static COUNTING: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

/// Per-project rollback preview lock. A preview checks every file, so previews of one project run one at a time.
static PREVIEWING: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

/// Per-project file record generation, bumped by `forget_scan_cache`. Another `Repo` on the same project
/// (a long-lived one such as the watcher thread) sees the changed generation and drops its in-memory record.
/// Saving a record also takes this lock and rechecks the generation, so a scan started before the drop cannot
/// bring the old record back when it finishes.
static CACHE_EPOCHS: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// File recording why the latest copy could not be updated. Deleted when an update succeeds.
pub const MIRROR_WARNING_FILE: &str = "mirror_warning.txt";

fn cache_epoch(root: &Path) -> u64 {
    CACHE_EPOCHS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        .copied()
        .unwrap_or(0)
}

/// Runs `work` only if the generation is still `epoch`. The generation does not change while it runs.
fn if_epoch_unchanged<T>(root: &Path, epoch: u64, work: impl FnOnce() -> T) -> Option<T> {
    let epochs = CACHE_EPOCHS.lock().unwrap_or_else(|e| e.into_inner());
    let same = epochs.get(root).copied().unwrap_or(0) == epoch;
    let result = same.then(work);
    drop(epochs);
    result
}

/// (modification time ns, size), read the same way as the scan.
fn file_stamp(md: &fs::Metadata) -> (i64, u64) {
    let mtime_ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    (mtime_ns, md.len())
}

/// Files changed after the current state was saved. Restore neither writes nor deletes them.
#[derive(Debug)]
struct ChangedAfterScan;

impl std::fmt::Display for ChangedAfterScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::lang::pick("현재 상태를 저장한 뒤 바뀐 파일이라 그대로 두었습니다", "This file changed after the current state was saved, so it was left as is"))
    }
}

impl std::error::Error for ChangedAfterScan {}

/// Takes the lock for `root` from `gates`. The caller acquires it.
fn gate_for(gates: &Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>, root: &Path) -> Arc<Mutex<()>> {
    gates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(root.to_path_buf())
        .or_default()
        .clone()
}

/// Adds newly checked hashes to the change count record. Entries for files gone now are never looked up, so they are kept.
fn merge_status(root: &Path, files: &BTreeMap<String, FileMeta>) {
    let mut status = STATUS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = status.entry(root.to_path_buf()).or_default();
    for (path, meta) in files {
        entry.insert(path.clone(), meta.clone());
    }
}

/// Merges two records. For the same file, the later modification time wins; on a tie, `newer` wins.
/// Any entry is used only when its modification time and size match the current file.
fn merge_records(
    older: BTreeMap<String, FileMeta>,
    newer: BTreeMap<String, FileMeta>,
) -> BTreeMap<String, FileMeta> {
    let mut merged = older;
    for (path, meta) in newer {
        match merged.get(&path) {
            Some(old) if old.0 > meta.0 => {}
            _ => {
                merged.insert(path, meta);
            }
        }
    }
    merged
}

thread_local! {
    static HELD_LOCKS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// Computes the hash only, without storing backup data. Large files are not loaded entirely into memory.
fn hash_only(path: &Path, _size: u64) -> Result<String, SaveFileError> {
    ObjectStore::hash_file(path).map_err(SaveFileError::Read)
}

pub(crate) fn is_generated(rel: &str) -> bool {
    rel.split('/').any(|part| GENERATED_DIRS.contains(&part))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RollbackPreview {
    pub to_create: Vec<String>,
    pub to_modify: Vec<String>,
    pub to_delete: Vec<String>,
    pub unchanged_count: usize,
    /// Paths protected by restore protection and therefore excluded from rollback automatically.
    /// The UI disables their checkboxes and shows a lock icon.
    #[serde(default)]
    pub protected: Vec<String>,
    #[serde(default)]
    pub folders_to_create: Vec<String>,
    /// Empty folders to delete. Parent folders that become empty after deleting files are removed with them, so they are not listed.
    #[serde(default)]
    pub folders_to_delete: Vec<String>,
    /// Files in `to_create` and `to_modify` that cannot be restored because their backup data is damaged or missing.
    #[serde(default)]
    pub damaged: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackOutcome {
    pub autosave_id: Option<u64>,
    /// Number of files actually written. Files already identical to the snapshot are not rewritten or counted.
    pub restored: usize,
    /// Number of files actually deleted.
    #[serde(default)]
    pub deleted: usize,
    /// Files that could not be written or deleted, with causes. If not empty, the restore is partial.
    #[serde(default)]
    pub failed: Vec<String>,
    /// Messages shown alongside, such as why no file was changed.
    #[serde(default)]
    pub notice: Option<String>,
}

/// Current state of `latest/`. It is deleted when an update starts and written again at the end, so a missing file
/// means an interrupted update and all of `latest/` is checked.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MirrorState {
    snapshot_id: u64,
    /// Files that could not be written or deleted and are retried on the next update.
    #[serde(default)]
    pending: BTreeSet<String>,
}

/// Files in the project folder (path -> hash) and all folders.
#[derive(Default)]
struct Tree {
    files: BTreeMap<String, String>,
    folders: BTreeSet<String>,
    /// Per-file (modification time ns, size) seen before reading the content. Used to detect changes right before restore.
    stamps: BTreeMap<String, (i64, u64)>,
}

impl Tree {
    /// Record of `rel` seen during the scan. On Windows, names differing only in case refer to the same file, so
    /// without an exact match the record of a case-insensitive match is used.
    fn stamp_of(&self, rel: &str) -> Option<(i64, u64)> {
        if let Some(stamp) = self.stamps.get(rel) {
            return Some(*stamp);
        }
        let lower = rel.to_lowercase();
        self.stamps
            .iter()
            .find(|(path, _)| path.to_lowercase() == lower)
            .map(|(_, stamp)| *stamp)
    }

    /// If something exists at `path` now, checks it is the same file as at scan time. Returns whether it exists.
    /// Fails with `ChangedAfterScan` if something appeared that was absent at scan time, or its modification time or size changed.
    fn check_unchanged(&self, rel: &str, path: &Path) -> Result<bool> {
        let md = match fs::symlink_metadata(path) {
            Ok(md) => md,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("metadata {path:?}")),
        };
        match self.stamp_of(rel) {
            Some(stamp) if md.is_file() && file_stamp(&md) == stamp => Ok(true),
            _ => Err(ChangedAfterScan.into()),
        }
    }
}

#[derive(Default)]
struct Scan {
    tree: Tree,
    cache: BTreeMap<String, FileMeta>,
    unreadable: Vec<String>,
}

impl Scan {
    /// Fails if any file could not be read. Saving without it would record the file as deleted.
    fn into_tree(self) -> Result<Tree> {
        if !self.unreadable.is_empty() {
            bail!("{}", crate::tr!("읽을 수 없는 파일이 있습니다.\n{}", "Some files cannot be read.\n{}", list_files(&self.unreadable)));
        }
        Ok(self.tree)
    }
}

#[derive(Default)]
struct Restored {
    written: usize,
    deleted: usize,
    failed: Vec<String>,
}

impl Restored {
    fn into_result(self) -> Result<usize> {
        if !self.failed.is_empty() {
            bail!("{}", crate::tr!("일부 파일을 복원하지 못했습니다.\n{}", "Some files could not be restored.\n{}", list_files(&self.failed)));
        }
        Ok(self.written)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub project_name: String,
    pub ignore: Vec<String>,
    #[serde(default)]
    pub start_date: Option<String>,
    #[serde(default)]
    pub end_date: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    /// 2026-12-04: Maintenance period. None means the project has no maintenance record.
    #[serde(default)]
    pub maintenance: Option<Maintenance>,
    /// 2026-12-04: Handover records, in the order entered.
    #[serde(default)]
    pub handovers: Vec<Handover>,
}

/// 2026-12-04: A missing `start` means from the end of development; a missing `end` means through today.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Maintenance {
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub end: Option<String>,
}

/// 2026-12-04: Record of owner `from` handing over to `to` on `date`.
/// `kind` is "give" (handed over) or "take" (taken over). Empty means give.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Handover {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub note: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            project_name: "untitled".into(),
            ignore: vec![
                ".foldersvn".into(),
                ".foldersvn-link".into(),
                ".git".into(),
                ".svn".into(),
                "node_modules".into(),
                "target".into(),
                "dist".into(),
                "build".into(),
                "__pycache__".into(),
                ".venv".into(),
                "venv".into(),
                ".DS_Store".into(),
                "Thumbs.db".into(),
            ],
            start_date: None,
            end_date: None,
            display_name: None,
            maintenance: None,
            handovers: Vec::new(),
        }
    }
}

pub struct Repo {
    pub root: PathBuf,
    /// Directory that actually holds snapshots, objects and config.json.
    /// Legacy: `{root}/.foldersvn/`, central: `{central_root}/projects/{uuid}/`.
    storage_root: PathBuf,
    pub config: Config,
    pub objects: ObjectStore,
    pub snapshots: SnapshotStore,
    /// In-memory cache (path -> (mtime_ns, size, hash)). Avoids rehashing unchanged files.
    /// Kept for the process lifetime; after a restart only the first snapshot is slow.
    file_meta_cache: Mutex<BTreeMap<String, (i64, u64, String)>>,
    /// `BackupPolicy::objects_generation` at the time `file_meta_cache` was built.
    cache_generation: Mutex<u64>,
    /// Whether the record saved in the storage has already been read, or was decided not to be read.
    cache_loaded: std::sync::atomic::AtomicBool,
    /// Snapshot number and file list last applied to `latest/`. Another `Repo` may have updated it, so it is
    /// used only when it matches the number recorded on disk.
    mirror_cache: Mutex<Option<(u64, BTreeMap<String, String>)>>,
    /// Generation in `CACHE_EPOCHS` that `file_meta_cache` follows.
    cache_epoch: Mutex<u64>,
    /// Files whose content the next scan rereads regardless of the record. Used to preserve state right before selective restore.
    rehash_paths: Mutex<Option<HashSet<String>>>,
}

impl Repo {
    pub fn init(project_root: impl AsRef<Path>) -> Result<Self> {
        let root = fs::canonicalize(project_root.as_ref())?;
        if ProjectLink::path_in(&root).exists() {
            return Err(anyhow!("{}", crate::tr!(
                "이미 중앙 저장소에 연결된 프로젝트입니다: {:?}", "This project is already linked to the central storage: {:?}",
                ProjectLink::path_in(&root)
            )));
        }
        let foldersvn = root.join(FOLDERSVN_DIR);
        if foldersvn.exists() {
            return Err(anyhow!("{}", crate::tr!("이미 초기화된 저장소입니다: {:?}", "This storage is already initialized: {:?}", foldersvn)));
        }
        Self::write_fresh_storage(&foldersvn, &root)?;
        Self::open(&root)
    }

    /// Creates the objects/snapshots/config.json scaffold in the given storage_dir.
    /// project_name defaults to the root folder name.
    fn write_fresh_storage(storage_dir: &Path, project_root: &Path) -> Result<()> {
        fs::create_dir_all(storage_dir.join("objects"))?;
        fs::create_dir_all(storage_dir.join("snapshots"))?;
        let mut config = Config::default();
        config.project_name = project_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .into();
        fs::write(
            storage_dir.join("config.json"),
            serde_json::to_string_pretty(&config)?,
        )?;
        Ok(())
    }

    /// 2026-12-10: Extracts one file of a snapshot into a new folder under `dir` with its original name, read-only.
    /// The original folder and the storage are not changed. If the data is damaged, removes the created file and fails.
    pub fn extract_snapshot_file(&self, snapshot_id: u64, rel: &str, dir: &Path) -> Result<PathBuf> {
        let snap = self.snapshots.load(snapshot_id)?;
        let hash = snap
            .files
            .get(rel)
            .ok_or_else(|| anyhow!("{}", crate::tr!("#{snapshot_id} 회차에 이 파일이 없습니다: {rel}", "Snapshot #{snapshot_id} does not have this file: {rel}")))?;
        let name = rel.rsplit('/').next().filter(|n| !n.is_empty() && !n.contains(['\\', ':']))
            .ok_or_else(|| anyhow!("{}", crate::tr!("파일 이름이 올바르지 않습니다: {rel}", "Invalid file name: {rel}")))?;
        let folder = dir.join(format!("{snapshot_id}-{}", &crate::central::new_project_id()[..8]));
        fs::create_dir_all(&folder).with_context(|| format!("mkdir {folder:?}"))?;
        let dest = folder.join(name);
        self.objects.copy_to(hash, &dest, |_| {})?;
        let mut perms = fs::metadata(&dest)?.permissions();
        perms.set_readonly(true);
        fs::set_permissions(&dest, perms)?;
        Ok(dest)
    }

    pub fn open(project_root: impl AsRef<Path>) -> Result<Self> {
        let root = fs::canonicalize(project_root.as_ref())?;

        // Backward compatibility: a leftover .aisvn/ or .aisvn-link is moved to the new name automatically
        migrate_legacy_names(&root);

        // 2026-12-10: If a registered folder has lost its link file, find it in the storage and recreate it.
        let link_path = ProjectLink::path_in(&root);
        if !link_path.exists() && !root.join(FOLDERSVN_DIR).exists() {
            let _ = crate::central::repair_lost_link(&root);
        }

        // 1) Central mode: if `.foldersvn-link` exists, use its target as storage_root.
        if let Some(link) = ProjectLink::load(&root)? {
            ProjectLink::hide(&root);
            let storage = project_dir(&link.central_root, &link.project_id);
            if !storage.exists() {
                return Err(anyhow!("{}", crate::tr!(
                    ".foldersvn-link 가 가리키는 중앙 저장소 경로가 존재하지 않습니다: {storage:?}", "The central storage path in .foldersvn-link does not exist: {storage:?}"
                )));
            }
            return Self::open_at(root, storage);
        }

        // 2) Legacy mode: if `.foldersvn/` exists, use it.
        let foldersvn = root.join(FOLDERSVN_DIR);
        if foldersvn.exists() {
            return Self::open_at(root, foldersvn);
        }

        // 3) Neither exists -> not initialized.
        Err(anyhow!("{}", crate::tr!(
            "초기화되지 않은 폴더입니다. 'foldersvn init' 먼저 실행하세요.", "This folder is not initialized. Run 'foldersvn init' first."
        )))
    }

    fn open_at(root: PathBuf, storage_root: PathBuf) -> Result<Self> {
        let config_bytes = fs::read(storage_root.join("config.json"))
            .with_context(|| crate::tr!("config.json 읽기 실패: {storage_root:?}", "Failed to read config.json: {storage_root:?}"))?;
        let config: Config = serde_json::from_slice(&config_bytes)?;
        let epoch = cache_epoch(&root);
        Ok(Self {
            objects: ObjectStore::new(storage_root.join("objects")),
            snapshots: SnapshotStore::new(storage_root.join("snapshots")),
            root,
            storage_root,
            config,
            file_meta_cache: Mutex::new(BTreeMap::new()),
            cache_generation: Mutex::new(0),
            cache_loaded: std::sync::atomic::AtomicBool::new(false),
            mirror_cache: Mutex::new(None),
            cache_epoch: Mutex::new(epoch),
            rehash_paths: Mutex::new(None),
        })
    }

    /// Actual storage directory of this Repo. `{root}/.foldersvn` in legacy mode; in central mode
    /// `{central_root}/projects/{uuid}/`.
    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    /// Fails instead of using defaults when the storage is missing. Every storage operation reads this setting,
    /// so a moved storage is never recreated at its old location.
    pub fn policy(&self) -> Result<BackupPolicy> {
        if !storage_exists(&self.storage_root) {
            bail!("{}", crate::tr!("보관소를 찾을 수 없습니다: {:?}", "Cannot find the storage: {:?}", self.storage_root));
        }
        BackupPolicy::load(&self.storage_root)
    }

    /// Path relative to the project root. Always separated by '/'.
    pub(crate) fn relative(&self, path: &Path) -> Result<String> {
        let rel = path.strip_prefix(&self.root).context("strip_prefix")?;
        Ok(rel.to_string_lossy().replace('\\', "/"))
    }

    /// Writes to a temp file and swaps it in so config.json is never left empty or truncated by an interrupted write.
    pub fn save_config(&self) -> Result<()> {
        let path = self.storage_root.join("config.json");
        let n = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = self
            .storage_root
            .join(format!(".config.json.{}-{n}.tmp", std::process::id()));
        let bytes = serde_json::to_string_pretty(&self.config)?;
        let write = || -> Result<()> {
            let mut file = fs::File::create(&tmp).with_context(|| format!("create {tmp:?}"))?;
            file.write_all(bytes.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &path).with_context(|| format!("rename {tmp:?}"))
        };
        write().inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    /// Fails if an interrupted rollback exists. Operations that change restore scope or the project folder check this
    /// before the interrupted rollback is resumed or reverted.
    pub fn ensure_no_pending_restore(&self) -> Result<()> {
        crate::guard::ensure_no_pending_restore(&self.storage_root)
    }

    pub fn update_dates(&mut self, start: Option<String>, end: Option<String>) -> Result<()> {
        self.config.start_date = start;
        self.config.end_date = end;
        self.save_config()
    }

    /// 2026-12-04: Updates the maintenance period and handover records together.
    pub fn update_records(&mut self, maintenance: Option<Maintenance>, handovers: Vec<Handover>) -> Result<()> {
        self.config.maintenance = maintenance;
        self.config.handovers = handovers;
        self.save_config()
    }

    pub fn update_display_name(&mut self, name: Option<String>) -> Result<()> {
        self.config.display_name = name.and_then(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        });
        self.save_config()
    }

    /// Display name: display_name if set, otherwise project_name.
    pub fn effective_display_name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.project_name)
    }

    /// Runs snapshot and restore operations on the same storage one at a time.
    /// Nested calls on the same thread are allowed so that restore can create snapshots internally.
    pub fn exclusive<T>(&self, work: impl FnOnce() -> T) -> T {
        with_storage_lock(&self.storage_root, work)
    }

    pub fn is_ignored_name(&self, name: &str) -> bool {
        // Always ignore the central storage pointer (legacy config compatibility).
        if name == LINK_FILE
            || GENERATED_DIRS.contains(&name)
            || name.ends_with(TEMP_SUFFIX)
            || is_office_temp(name)
        {
            return true;
        }
        self.config.ignore.iter().any(|p| p == name)
    }

    pub fn is_ignored_path(&self, rel: &Path) -> bool {
        for comp in rel.components() {
            if let Some(s) = comp.as_os_str().to_str() {
                if self.is_ignored_name(s) {
                    return true;
                }
            }
        }
        false
    }

    pub fn scan_files(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut map = BTreeMap::new();
        let walker = WalkDir::new(&self.root).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !self.is_ignored_name(&name)
        });
        for entry in walker {
            let entry = entry?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(&self.root)
                .with_context(|| "strip_prefix")?;
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            let bytes = fs::read(entry.path())
                .with_context(|| format!("read {:?}", entry.path()))?;
            map.insert(rel_s, bytes);
        }
        Ok(map)
    }

    /// Walks the disk and reuses cached hashes for files with matching (mtime, size).
    /// Only changed files go through fs::read + SHA256 + blob save, which keeps per-change cost low.
    /// The cache lives for the process lifetime; after a restart only the first scan pays full cost.
    /// The second value tells whether the record saved in the storage was read and used this time.
    fn scan_with_cache(&self) -> Result<(Tree, bool)> {
        let policy = self.policy()?;
        let mut from_disk = false;
        // If another `Repo` dropped the record, drop this `Repo`'s in-memory record too and reread every file.
        let epoch = cache_epoch(&self.root);
        {
            let mut own = self.cache_epoch.lock().unwrap();
            if *own != epoch {
                self.file_meta_cache.lock().unwrap().clear();
                self.cache_loaded.store(true, std::sync::atomic::Ordering::SeqCst);
                *own = epoch;
            }
        }
        // The first check after the app starts uses the record saved in the storage.
        if !self.cache_loaded.swap(true, std::sync::atomic::Ordering::SeqCst)
            && let Some(files) = scan_cache::load(&self.storage_root, policy.objects_generation)
        {
            *self.file_meta_cache.lock().unwrap() = files;
            *self.cache_generation.lock().unwrap() = policy.objects_generation;
            from_disk = true;
        }
        {
            // After backup data is deleted, cached hashes may point to missing data.
            let mut generation = self.cache_generation.lock().unwrap();
            if *generation != policy.objects_generation {
                self.file_meta_cache.lock().unwrap().clear();
                *generation = policy.objects_generation;
            }
        }
        let mut old_cache = self.file_meta_cache.lock().unwrap().clone();
        if let Some(paths) = self.rehash_paths.lock().unwrap().as_ref() {
            old_cache.retain(|rel, _| !paths.contains(rel));
        }
        let mut scan = self.scan_hashes(&old_cache, &policy.filter(), |path, size| {
            self.objects.save_file(path, size)
        })?;
        // If the record was dropped during the scan, hashes from the old record may be mixed in, so do not keep it.
        let cache = std::mem::take(&mut scan.cache);
        let kept = if_epoch_unchanged(&self.root, epoch, || {
            // Keep the cache even if some files could not be read, so a retry does not reread every file.
            if cache != old_cache {
                // Failing to save the record only means rereading on next start, so the backup continues.
                let _ = scan_cache::save(&self.storage_root, policy.objects_generation, &cache);
            }
            // Counting changes with the hashes just checked avoids rereading the same files.
            merge_status(&self.root, &cache);
            *self.file_meta_cache.lock().unwrap() = cache;
        });
        if kept.is_none() {
            self.file_meta_cache.lock().unwrap().clear();
        }
        Ok((scan.into_tree()?, from_disk))
    }

    /// Reads the files for the new snapshot and the previous snapshot. If the storage was replaced by another copy,
    /// cached data may be missing, so data absent from the previous snapshot is checked and stored again if missing.
    /// When the record saved in the storage is used for the first time, the backup data may have changed since the
    /// record was written, so all data is checked.
    fn scan_for_snapshot(&self) -> Result<(Tree, Option<Snapshot>)> {
        let latest = self.snapshots.latest()?;
        let known: HashSet<&String> = latest.iter().flat_map(|s| s.files.values()).collect();
        let is_stored = |tree: &Tree, check_all: bool| {
            let mut hashes = tree
                .files
                .values()
                .filter(|hash| check_all || !known.contains(hash));
            hashes.all(|hash| self.objects.exists(hash))
        };
        let (mut tree, from_disk) = self.scan_with_cache()?;
        if !is_stored(&tree, from_disk) {
            self.file_meta_cache.lock().unwrap().clear();
            scan_cache::remove(&self.storage_root);
            tree = self.scan_with_cache()?.0;
            if !is_stored(&tree, false) {
                bail!("{}", crate::tr!("저장한 백업 데이터를 찾을 수 없습니다: {:?}", "Cannot find the saved backup data: {:?}", self.storage_root));
            }
        }
        drop(known);
        Ok((tree, latest))
    }

    /// Walks the project folder, skipping excluded entries.
    pub(crate) fn walk<'a>(
        &'a self,
        excluded: &'a PathFilter,
    ) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> + 'a {
        WalkDir::new(&self.root).into_iter().filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            if self.is_ignored_name(&e.file_name().to_string_lossy()) {
                return false;
            }
            excluded.is_empty() || !self.relative(e.path()).is_ok_and(|rel| excluded.matches(&rel))
        })
    }

    /// Counts the files and bytes to scan. Reports files found while counting.
    fn measure_with_progress(&self, excluded: &PathFilter) -> Amount {
        let mut found = Amount::default();
        progress::report(Phase::Count, &found, "");
        for entry in self.walk(excluded).flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            found.files += 1;
            found.bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            let rel = entry.path().strip_prefix(&self.root).unwrap_or(entry.path());
            progress::report(Phase::Count, &found, &rel.to_string_lossy());
        }
        Amount {
            total_files: found.files,
            total_bytes: found.bytes,
            ..Default::default()
        }
    }

    /// Reads only files whose modification time or size differs from the cache and passes them to `hash_file`.
    /// Files that cannot be read are collected and returned; processing continues with the rest.
    fn scan_hashes(
        &self,
        old_cache: &BTreeMap<String, FileMeta>,
        excluded: &PathFilter,
        hash_file: impl Fn(&Path, u64) -> Result<String, SaveFileError> + Sync,
    ) -> Result<Scan> {
        // Runs automatically while watching, so other programs get priority for CPU and disk.
        let _background = parallel::background();
        let mut scan = Scan::default();
        let mut changed = Vec::new();

        // The cost of walking everything twice is paid only when showing progress.
        let mut amount = Amount::default();
        if progress::is_active() {
            amount = self.measure_with_progress(excluded);
        }
        progress::report(Phase::Scan, &amount, "");

        for entry in self.walk(excluded) {
            let entry = match entry {
                Ok(entry) => entry,
                // If the project folder itself cannot be opened, there are no more files to process.
                Err(e) if e.depth() == 0 => return Err(e.into()),
                Err(e) => {
                    scan.unreadable.push(e.to_string());
                    continue;
                }
            };
            if entry.file_type().is_dir() && entry.depth() > 0 {
                scan.tree.folders.insert(self.relative(entry.path())?);
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let rel_s = self.relative(entry.path())?;

            // Size and time in directory listings can lag for files opened by other programs, so read them from the file
            // itself. The pre-restore check uses the same method, so unchanged files are not seen as changed.
            let md = match fs::symlink_metadata(entry.path()) {
                Ok(md) => md,
                Err(e) => {
                    scan.unreadable.push(format!("{rel_s}: {e}"));
                    continue;
                }
            };
            let (mtime_ns, size) = file_stamp(&md);

            if let Some((c_mt, c_sz, c_hash)) = old_cache.get(&rel_s)
                && *c_mt == mtime_ns
                && *c_sz == size
            {
                // Cache hit: no file read, no hashing, no blob save
                let hash = c_hash.clone();
                scan.cache.insert(rel_s.clone(), (mtime_ns, size, hash.clone()));
                scan.tree.stamps.insert(rel_s.clone(), (mtime_ns, size));
                amount.files = (amount.files + 1).min(amount.total_files);
                amount.bytes = (amount.bytes + size).min(amount.total_bytes);
                progress::report(Phase::Scan, &amount, &rel_s);
                scan.tree.files.insert(rel_s, hash);
                continue;
            }
            changed.push((rel_s, entry.into_path(), mtime_ns, size));
        }

        // Changed files are read and stored concurrently. Results arrive in completion order.
        let mut failure = None;
        parallel::for_each(
            &changed,
            |&(_, _, _, size)| parallel::file_weight(size),
            |(rel_s, path, _, size)| match hash_file(path, *size) {
                Ok(hash) => Ok(Ok(hash)),
                Err(SaveFileError::Read(e)) => Ok(Err(format!("{rel_s}: {e:#}"))),
                Err(SaveFileError::Store(e)) => Err(e),
            },
            |i, result| {
                let (rel_s, _, mtime_ns, size) = &changed[i];
                match result {
                    Ok(Ok(hash)) => {
                        scan.cache.insert(rel_s.clone(), (*mtime_ns, *size, hash.clone()));
                        scan.tree.stamps.insert(rel_s.clone(), (*mtime_ns, *size));
                        scan.tree.files.insert(rel_s.clone(), hash);
                    }
                    Ok(Err(unreadable)) => scan.unreadable.push(unreadable),
                    Err(e) => {
                        failure.get_or_insert(e);
                    }
                }
                // Files may change between counting and checking, so do not exceed the total.
                amount.files = (amount.files + 1).min(amount.total_files);
                amount.bytes = (amount.bytes + size).min(amount.total_bytes);
                progress::report(Phase::Scan, &amount, rel_s);
            },
        );
        if let Some(e) = failure {
            return Err(e);
        }

        amount.files = amount.total_files;
        amount.bytes = amount.total_bytes;
        progress::report(Phase::Scan, &amount, "");
        Ok(scan)
    }

    /// Reads every file and computes its hash. Used for restore decisions, so no cache is used.
    fn current_tree(&self) -> Result<Tree> {
        let excluded = self.policy()?.filter();
        self.scan_hashes(&BTreeMap::new(), &excluded, hash_only)?
            .into_tree()
    }

    /// Current state for previews. Files whose hash was checked in this process and whose modification time and size
    /// match are not reread. Checked hashes are added to the change count record.
    fn preview_tree(&self) -> Result<Tree> {
        let epoch = cache_epoch(&self.root);
        let excluded = self.policy()?.filter();
        let memory = STATUS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.root)
            .cloned()
            .unwrap_or_default();
        let own = self.file_meta_cache.lock().unwrap().clone();
        let seed = merge_records(own, memory);
        let mut scan = self.scan_hashes(&seed, &excluded, hash_only)?;
        if_epoch_unchanged(&self.root, epoch, || merge_status(&self.root, &scan.cache));
        scan.cache.clear();
        scan.into_tree()
    }

    /// Compares the current files with the latest snapshot and returns a change summary.
    /// Without snapshots, everything counts as new.
    pub fn diff_against_latest(&self) -> Result<FileChanges> {
        let latest = self.snapshots.latest()?;
        let current = self.current_tree()?;
        let excluded = self.policy()?.filter();
        Ok(changes_since(latest.as_ref(), &current, &excluded))
    }

    /// Number of files and folders changed since the latest snapshot. Files with the same modification time and size are not reread.
    /// Decides whether to check for changes made while the app was not running.
    pub fn set_startup_check(&self, enabled: bool) -> Result<()> {
        self.exclusive(|| {
            let mut policy = self.policy()?;
            policy.skip_startup_check = !enabled;
            policy.save(&self.storage_root)
        })
    }

    /// Drops the saved file record. The next check rereads every file (full check).
    /// Other `Repo`s on the same project also drop their in-memory record on their next check.
    pub fn forget_scan_cache(&self) {
        let mut epochs = CACHE_EPOCHS.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = epochs.entry(self.root.clone()).or_insert(0);
        *epoch += 1;
        *self.cache_epoch.lock().unwrap() = *epoch;
        self.cache_loaded.store(true, std::sync::atomic::Ordering::SeqCst);
        self.file_meta_cache.lock().unwrap().clear();
        scan_cache::remove(&self.storage_root);
        STATUS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.root);
        drop(epochs);
    }

    pub fn pending_change_count(&self) -> Result<usize> {
        let gate = gate_for(&COUNTING, &self.root);
        let _counting = gate.lock().unwrap_or_else(|e| e.into_inner());
        let policy = self.policy()?;
        // Take the generation before reading the record, so a record dropped by a full check in between is not reused.
        let epoch = cache_epoch(&self.root);
        let old = self.status_seed(policy.objects_generation);
        let excluded = policy.filter();
        let mut scan = self.scan_hashes(&old, &excluded, hash_only)?;
        let cache = std::mem::take(&mut scan.cache);
        // If the record was dropped while counting, hashes from the old record may be mixed in, so do not keep it.
        if_epoch_unchanged(&self.root, epoch, || {
            if cache != old {
                // Failing to save only means rereading next time.
                let _ = scan_cache::save_status(&self.storage_root, policy.objects_generation, &cache);
            }
            STATUS_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(self.root.clone(), cache);
        });
        let tree = scan.into_tree()?;
        let latest = self.snapshots.latest()?;
        Ok(changes_since(latest.as_ref(), &tree, &excluded).total())
    }

    /// Starting record for counting changes: the in-memory record if this process has already checked, otherwise the
    /// last count's record merged with the one left by snapshot saves. Snapshot saves and counting both fill the
    /// in-memory record, so it covers all current files.
    fn status_seed(&self, generation: u64) -> BTreeMap<String, FileMeta> {
        let memory = STATUS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.root)
            .cloned();
        if let Some(memory) = memory {
            return memory;
        }
        let snapshot = scan_cache::load(&self.storage_root, generation).unwrap_or_default();
        let status = scan_cache::load_status(&self.storage_root, generation).unwrap_or_default();
        merge_records(snapshot, status)
    }

    pub fn create_snapshot(&self, note: impl Into<String>) -> Result<u64> {
        self.exclusive(|| self.create_snapshot_locked(note))
    }

    fn create_snapshot_locked(&self, note: impl Into<String>) -> Result<u64> {
        let (tree, latest) = self.scan_for_snapshot()?;
        let excluded = self.policy()?.filter();
        let changes = changes_since(latest.as_ref(), &tree, &excluded);
        self.commit_snapshot(note, tree, changes, latest)
    }

    /// Writes a Snapshot to disk from a scan result. Shared internal path that avoids a second scan.
    fn commit_snapshot(
        &self,
        note: impl Into<String>,
        tree: Tree,
        changes: FileChanges,
        latest: Option<Snapshot>,
    ) -> Result<u64> {
        let policy = self.policy()?;
        let id = self.snapshots.next_id()?.max(policy.last_snapshot_id + 1);
        let parent = latest.as_ref().map(|s| s.id);
        let mut snap = Snapshot::new(id, parent, note);
        snap.empty_folders = Some(empty_folders(tree.files.keys(), &tree.folders));
        snap.files = tree.files;
        snap.changes = changes;
        snap.excluded = policy.excluded;
        self.snapshots.save_new(&snap)?;

        // Update the original folder mirror, so Explorer can restore even when foldersvn does not run.
        // A failure still counts the snapshot as successful (blob storage is primary; the mirror is auxiliary).
        // The cause of a failure is kept and readable via `mirror_warning`.
        let _ = self.sync_latest_mirror(&snap);

        Ok(id)
    }

    /// Incrementally syncs `{storage_root}/latest/` to the file tree of the given snapshot.
    /// Separate from the blob store (`objects/`), a safeguard that shows the original file tree
    /// with Windows Explorer alone, without foldersvn.
    ///
    /// Writes and deletes only files that differ from the snapshot last applied to `latest/`. If that record is missing or
    /// the snapshot cannot be read, every file in `latest/` is checked.
    /// The result is also kept via `mirror_warning`: on failure the cause is recorded, on success the record is deleted.
    pub fn sync_latest_mirror(&self, snap: &Snapshot) -> Result<()> {
        self.exclusive(|| {
            let result = self.sync_latest_mirror_locked(snap);
            self.record_mirror_result(&result);
            result
        })
    }

    /// Cause of the last failed update of the latest copy. The backup snapshot was saved, but the copy browsable in
    /// Explorer is not current. Becomes None after the next successful update.
    pub fn mirror_warning(&self) -> Option<String> {
        let text = fs::read_to_string(self.storage_root.join(MIRROR_WARNING_FILE)).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    /// Failing to record this does not affect backup snapshots, so it is ignored.
    fn record_mirror_result(&self, result: &Result<()>) {
        let path = self.storage_root.join(MIRROR_WARNING_FILE);
        match result {
            Ok(()) => {
                let _ = remove_if_exists(&path);
            }
            Err(e) => {
                let text = format!("latest 복사본을 갱신하지 못했습니다. 백업 회차는 저장됐습니다.
{e:#}");
                let tmp = path.with_extension("tmp");
                if fs::write(&tmp, text).is_ok() && fs::rename(&tmp, &path).is_err() {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }

    fn sync_latest_mirror_locked(&self, snap: &Snapshot) -> Result<()> {
        if self.policy()?.mirror_disabled {
            return Ok(());
        }
        let latest_dir = self.storage_root.join("latest");
        create_dirs_below(&self.storage_root, &latest_dir)?;

        let state = self.load_mirror_state();
        let cached = self.mirror_cache.lock().unwrap().take();
        let prev = state.as_ref().and_then(|state| match cached {
            Some((id, files)) if id == state.snapshot_id => Some(files),
            _ => self.snapshots.load(state.snapshot_id).ok().map(|s| s.files),
        });
        // Delete the record first so an interrupted update leads to a full check next time.
        let state_path = self.storage_root.join(MIRROR_STATE_FILE);
        if let Err(e) = fs::remove_file(&state_path) {
            if e.kind() != ErrorKind::NotFound {
                return Err(e).with_context(|| format!("remove {state_path:?}"));
            }
        }

        let mut pending = BTreeSet::new();
        let mut errors = Vec::new();
        let mut fail = |rel: &str, e: anyhow::Error| {
            errors.push(format!("{rel}: {e:#}"));
            pending.insert(rel.to_string());
        };

        // 1) Delete files that may remain but are not in the snapshot
        let retry = state.map(|s| s.pending).unwrap_or_default();
        let existing: BTreeSet<String> = match &prev {
            Some(prev) => prev.keys().chain(&retry).cloned().collect(),
            None => list_mirror_files(&latest_dir)?,
        };
        for rel in existing.iter().filter(|rel| !snap.files.contains_key(*rel)) {
            let removed = checked_target(&latest_dir, rel).and_then(|path| {
                remove_if_exists(&path)?;
                remove_empty_parent_dirs(&latest_dir, &path, &BTreeSet::new());
                Ok(())
            });
            if let Err(e) = removed {
                fail(rel, e);
            }
        }

        // 2) Write only files whose content differs or needs checking
        let mut amount = Amount {
            total_files: snap.files.len() as u64,
            ..Default::default()
        };
        progress::report(Phase::Mirror, &amount, "");
        // With a record of the last applied snapshot, pick only changed files. Without it, every file must be read and compared.
        let files: Vec<(&String, &String)> = snap
            .files
            .iter()
            .filter(|&(rel, hash)| match &prev {
                Some(prev) => prev.get(rel) != Some(hash) || retry.contains(rel),
                None => true,
            })
            .collect();
        amount.files = amount.total_files - files.len() as u64;
        parallel::for_each(
            &files,
            |&(_, hash)| parallel::file_weight(self.objects.size(hash).unwrap_or(0)),
            |&(rel, hash)| {
                let up_to_date = prev.is_none()
                    && existing.contains(rel)
                    && ObjectStore::hash_file(&latest_dir.join(rel)).is_ok_and(|h| h == *hash);
                (!up_to_date).then(|| self.write_object(&latest_dir, rel, hash, false, |_| Ok(())))
            },
            |i, written| {
                let rel = files[i].0;
                amount.files += 1;
                match written {
                    Some(Ok(size)) => amount.bytes += size,
                    Some(Err(e)) => fail(rel, e),
                    None => {}
                }
                progress::report(Phase::Mirror, &amount, rel);
            },
        );
        progress::report(Phase::Mirror, &amount, "");

        // 3) Record the applied snapshot
        let state = MirrorState {
            snapshot_id: snap.id,
            pending,
        };
        let tmp = state_path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&state)?).with_context(|| format!("write {tmp:?}"))?;
        fs::rename(&tmp, &state_path).with_context(|| format!("rename {tmp:?}"))?;
        *self.mirror_cache.lock().unwrap() = Some((snap.id, snap.files.clone()));

        if !errors.is_empty() {
            bail!("{}", crate::tr!("latest 복사본을 모두 갱신하지 못했습니다.\n{}", "Could not update the whole latest copy.\n{}", list_files(&errors)));
        }
        Ok(())
    }

    /// Makes the next update check all of `latest/`.
    pub(crate) fn reset_mirror_state(&self) -> Result<()> {
        remove_if_exists(&self.storage_root.join(MIRROR_STATE_FILE))
    }

    fn load_mirror_state(&self) -> Option<MirrorState> {
        let bytes = fs::read(self.storage_root.join(MIRROR_STATE_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Writes backup data under `base` and returns its size.
    /// Copies backup data into a temp file in the same folder without loading it into memory, verifies the hash, then
    /// swaps it in. An interruption never leaves a half-written file. If `durable`, the swap happens after the data is
    /// confirmed on disk. `check` is called with the target path right before the swap; if it fails, the target is
    /// left untouched.
    fn write_object(
        &self,
        base: &Path,
        rel: &str,
        hash: &str,
        durable: bool,
        check: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<u64> {
        let dest = checked_target(base, rel)?;
        let parent = dest.parent().context(crate::lang::pick("상위 폴더가 없습니다", "No parent folder"))?;
        create_dirs_below(base, parent)?;
        let tmp = temp_path(&dest);
        let written = (|| -> Result<u64> {
            let size = self.objects.copy_to_durable(hash, &tmp, durable, |_| {})?;
            // The target may have changed during the copy, so check right before swapping.
            check(&dest)?;
            fs::rename(&tmp, &dest).with_context(|| format!("rename {tmp:?}"))?;
            Ok(size)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    /// Resyncs the mirror to the current latest snapshot. Without snapshots, the mirror is emptied.
    /// Assumes outside changes may have damaged the mirror, so the record is deleted and everything rewritten.
    pub fn resync_latest_mirror(&self) -> Result<()> {
        self.exclusive(|| {
            // If the snapshot cannot be read, the existing mirror is not deleted.
            let latest = self.snapshots.latest()?;
            if latest.is_none() && !self.snapshots.list()?.is_empty() {
                bail!("{}", crate::tr!("정상인 스냅샷이 없어 latest 복사본을 바꾸지 않았습니다.", "There is no healthy snapshot, so the latest copy was not changed."));
            }
            self.reset_mirror_state()?;
            let latest_dir = self.storage_root.join("latest");
            if latest_dir.exists() {
                fs::remove_dir_all(&latest_dir).ok();
            }
            match latest {
                Some(snap) => self.sync_latest_mirror(&snap),
                None => Ok(()),
            }
        })
    }

    /// Creates a snapshot only when there are changes. Some(id) if created, None if no changes.
    /// 2026-12-03: Scans only once. Calling diff_against_latest and create_snapshot separately
    /// runs the full scan twice.
    pub fn create_snapshot_if_changed(&self, note: impl Into<String>) -> Result<Option<u64>> {
        self.exclusive(|| self.create_snapshot_if_changed_locked(note))
    }

    fn create_snapshot_if_changed_locked(&self, note: impl Into<String>) -> Result<Option<u64>> {
        self.snapshot_if_changed_keeping_tree(note, false).map(|(id, _)| id)
    }

    /// Creates a snapshot if there are changes. With `keep`, also returns the scanned current state.
    fn snapshot_if_changed_keeping_tree(
        &self,
        note: impl Into<String>,
        keep: bool,
    ) -> Result<(Option<u64>, Tree)> {
        let (mut tree, latest) = self.scan_for_snapshot()?;
        let excluded = self.policy()?.filter();
        let changes = changes_since(latest.as_ref(), &tree, &excluded);
        if changes.is_empty() && latest.is_some() {
            return Ok((None, tree));
        }
        let kept = if keep {
            Tree {
                files: tree.files.clone(),
                folders: tree.folders.clone(),
                stamps: std::mem::take(&mut tree.stamps),
            }
        } else {
            Tree::default()
        };
        let id = self.commit_snapshot(note, tree, changes, latest)?;
        Ok((Some(id), kept))
    }

    /// Automatic backup. Before the first confirmation, only the first snapshot is created.
    pub fn create_auto_snapshot(&self, note: impl Into<String>) -> Result<Option<u64>> {
        self.exclusive(|| {
            // If the first snapshot is damaged, create it again so at least the current state is kept.
            if self.policy()?.awaiting_baseline && self.snapshots.latest()?.is_some() {
                return Ok(None);
            }
            self.create_snapshot_if_changed_locked(note)
        })
    }

    /// Computes in advance, without actually rolling back, which files would be created/modified/deleted
    /// relative to the current state when returning to the target snapshot.
    /// Files and folders under restore protection (guard) are excluded from rollback automatically, so they appear only in
    /// the `protected` field and are left out of to_create/to_modify/to_delete.
    ///
    /// For display only, so files with unchanged modification time and size use recorded hashes. An actual rollback
    /// rereads every file to decide. Previews of the same project run one at a time.
    pub fn preview_rollback(&self, snapshot_id: u64) -> Result<RollbackPreview> {
        let gate = gate_for(&PREVIEWING, &self.root);
        let _previewing = gate.lock().unwrap_or_else(|e| e.into_inner());
        let snap = self.snapshots.load(snapshot_id)?;
        let current = self.preview_tree()?;
        let guard = crate::guard::GuardList::load(&self.storage_root)?;
        let excluded = self.restore_exclusions(&snap)?;
        let mut preview = RollbackPreview::default();
        let mut protected: BTreeSet<String> = BTreeSet::new();

        for (path, hash) in &snap.files {
            if is_generated(path) || excluded.matches(path) {
                continue;
            }
            if guard.is_protected(path) {
                protected.insert(path.clone());
                continue;
            }
            match current.files.get(path) {
                None => preview.to_create.push(path.clone()),
                Some(curr) if curr != hash => preview.to_modify.push(path.clone()),
                _ => preview.unchanged_count += 1,
            }
        }
        for path in current.files.keys() {
            if !snap.files.contains_key(path) && !excluded.matches(path) {
                if guard.is_protected(path) {
                    protected.insert(path.clone());
                    continue;
                }
                preview.to_delete.push(path.clone());
            }
        }
        preview.protected = protected.into_iter().collect();

        let (create, delete) = self.folder_changes(&snap, &current);
        let in_scope = |path: &String| {
            !guard.is_protected(path) && !is_generated(path) && !excluded.matches(path)
        };
        preview.folders_to_create = create.into_iter().filter(in_scope).collect();
        preview.folders_to_delete = delete.into_iter().filter(in_scope).collect();

        let to_write: Vec<_> = preview
            .to_create
            .iter()
            .chain(&preview.to_modify)
            .map(|path| (path.as_str(), snap.files[path].as_str()))
            .collect();
        preview.damaged = find_damaged(&self.objects, &to_write);
        Ok(preview)
    }

    /// Empty folders to create and to delete when bringing the tree to `snap`. If the snapshot does not record
    /// folders, which folders existed is unknown, so nothing is changed.
    fn folder_changes(&self, snap: &Snapshot, current: &Tree) -> (Vec<String>, Vec<String>) {
        let (Some(empty), Some(target)) = (&snap.empty_folders, snap.folders()) else {
            return Default::default();
        };
        let create = empty.difference(&current.folders).cloned().collect();
        let delete = empty_folders(current.files.keys(), &current.folders)
            .into_iter()
            .filter(|path| !target.contains(path))
            // Do not delete if it contains files or folders that are not saved.
            .filter(|path| {
                fs::read_dir(self.root.join(path)).is_ok_and(|mut dir| dir.next().is_none())
            })
            .collect();
        (create, delete)
    }

    /// Saves the current state as an autosave snapshot right before rollback, then restores.
    /// autosave_id = None when the autosave is skipped because there are no changes.
    /// On success the action is also recorded in restore_log, enabling undo/redo.
    pub fn rollback_with_autosave(&self, snapshot_id: u64) -> Result<RollbackOutcome> {
        self.rollback_with_autosave_impl(snapshot_id, None)
    }

    /// Rolls back only the selected files, including autosave and the undo chain.
    pub fn rollback_selected_with_autosave(
        &self,
        snapshot_id: u64,
        paths: Vec<String>,
    ) -> Result<RollbackOutcome> {
        self.rollback_with_autosave_impl(snapshot_id, Some(paths))
    }

    fn rollback_with_autosave_impl(
        &self,
        snapshot_id: u64,
        selected: Option<Vec<String>>,
    ) -> Result<RollbackOutcome> {
        self.exclusive(|| self.rollback_with_autosave_locked(snapshot_id, selected))
    }

    fn rollback_with_autosave_locked(
        &self,
        snapshot_id: u64,
        selected: Option<Vec<String>>,
    ) -> Result<RollbackOutcome> {
        let note = if selected.is_some() {
            format!("선택 복원 전 자동 보존 (#{snapshot_id} 일부 파일 복구)")
        } else {
            format!("롤백 전 자동 보존 (#{snapshot_id} 로 복구)")
        };
        self.run_restore(RestoreKind::Rollback, snapshot_id, selected, None, note)
    }

    /// Saves the current state, writes a progress record, then restores to `target_id`. Only after a full restore
    /// are the progress record deleted and the undo record updated. On a partial restore or interruption the progress
    /// record remains so the rollback can be resumed or reverted. `resumed` is the progress record being resumed.
    fn run_restore(
        &self,
        kind: RestoreKind,
        target_id: u64,
        selected: Option<Vec<String>>,
        resumed: Option<&PendingRestore>,
        note: String,
    ) -> Result<RollbackOutcome> {
        let target_note = self.snapshots.load(target_id)?.note;
        if resumed.is_none() && PendingRestore::load(&self.storage_root)?.is_some() {
            bail!("{}", crate::tr!("중간에 멈춘 롤백이 있습니다. 먼저 이어서 롤백하거나 롤백 전으로 되돌리세요.", "A rollback stopped partway. Continue it first or return to the state before the rollback."));
        }
        if resumed.is_some() {
            self.remove_restore_temps();
        }
        let (autosave_id, saved, current) = self.save_current_state(note, selected.as_deref())?;
        // Even when resuming, it must be possible to go back to the state right before the first rollback.
        let saved_id = resumed.map_or(saved.id, |pending| pending.saved_id);
        PendingRestore {
            kind,
            target_id,
            selected: selected.clone(),
            saved_id,
            started: resumed.map_or_else(chrono::Local::now, |pending| pending.started),
        }
        .save(&self.storage_root)?;

        // Errors come only from checks before the original is changed, so a newly started rollback deletes its progress record.
        let restored = match self.rollback_paths_locked(
            target_id,
            selected.as_deref(),
            Some((&saved, current)),
        ) {
            Ok(restored) => restored,
            Err(e) => {
                if resumed.is_none() {
                    PendingRestore::clear(&self.storage_root)?;
                }
                return Err(e);
            }
        };
        if restored.failed.is_empty() {
            PendingRestore::clear(&self.storage_root)?;
            let mut log = RestoreLog::load(&self.storage_root)?;
            match kind {
                RestoreKind::Rollback => log.push_rollback(
                    target_id,
                    autosave_id.filter(|&id| id == saved_id),
                    Some(saved_id),
                    Some(target_note),
                    selected,
                ),
                RestoreKind::Undo => log.step_back(),
                RestoreKind::Redo => log.step_forward(),
            }
            log.save(&self.storage_root)?;
        }
        Ok(RollbackOutcome {
            autosave_id,
            restored: restored.written,
            deleted: restored.deleted,
            failed: restored.failed,
            notice: None,
        })
    }

    /// Deletes temp files an interrupted rollback left in the project folder. Folders not backed up are skipped.
    fn remove_restore_temps(&self) {
        let entries = WalkDir::new(&self.root).into_iter().filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !self.is_ignored_name(&e.file_name().to_string_lossy())
        });
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy();
            if entry.file_type().is_file() && name.ends_with(TEMP_SUFFIX) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Finishes an interrupted rollback toward its original target. None if there is no interrupted rollback.
    pub fn resume_restore(&self) -> Result<Option<RollbackOutcome>> {
        self.exclusive(|| {
            let Some(pending) = PendingRestore::load(&self.storage_root)? else {
                return Ok(None);
            };
            let note = format!("멈춘 롤백을 이어서 하기 전 자동 보존 (#{} 로 복구)", pending.target_id);
            let selected = pending.selected.clone();
            self.run_restore(pending.kind, pending.target_id, selected, Some(&pending), note)
                .map(Some)
        })
    }

    /// Cancels an interrupted rollback and returns to the state right before the original was changed. The undo record is unchanged.
    pub fn cancel_restore(&self) -> Result<Option<RollbackOutcome>> {
        self.exclusive(|| {
            let Some(pending) = PendingRestore::load(&self.storage_root)? else {
                return Ok(None);
            };
            self.remove_restore_temps();
            let (autosave_id, saved, current) = self.save_current_state(
                format!("멈춘 롤백을 취소하기 전 자동 보존 (#{} 로 복구)", pending.saved_id),
                pending.selected.as_deref(),
            )?;
            let restored = self.rollback_paths_locked(
                pending.saved_id,
                pending.selected.as_deref(),
                Some((&saved, current)),
            )?;
            if restored.failed.is_empty() {
                PendingRestore::clear(&self.storage_root)?;
            }
            Ok(Some(RollbackOutcome {
                autosave_id,
                restored: restored.written,
                deleted: restored.deleted,
                failed: restored.failed,
                notice: None,
            }))
        })
    }

    /// Saves the current state about to be changed by restore and returns the snapshot holding it and the scanned current state.
    /// Files about to be restored are reread without the record, so changes with an unchanged modification time are saved too.
    /// With `selected`, only those files are reread and the record is used for the rest. Selective restore changes only the
    /// chosen files, so only they need preserving. Called while holding the storage lock, so the returned current
    /// state is used directly for restore decisions. Files changed after the scan are detected at restore time by
    /// modification time and size and left untouched.
    fn save_current_state(
        &self,
        note: String,
        selected: Option<&[String]>,
    ) -> Result<(Option<u64>, Snapshot, Tree)> {
        self.exclusive(|| {
            match selected {
                Some(paths) => {
                    *self.rehash_paths.lock().unwrap() = Some(paths.iter().cloned().collect());
                }
                None => {
                    self.cache_loaded.store(true, std::sync::atomic::Ordering::SeqCst);
                    self.file_meta_cache.lock().unwrap().clear();
                }
            }
            let result = self.snapshot_if_changed_keeping_tree(note, true);
            *self.rehash_paths.lock().unwrap() = None;
            let (autosave_id, current) = result
                .context(crate::lang::pick("현재 상태를 저장하지 못해 복원을 중단했습니다. 원본 파일은 바꾸지 않았습니다.", "Could not save the current state, so the restore was stopped. Source files were not changed."))?;
            let saved = self
                .snapshots
                .latest()?
                .ok_or_else(|| anyhow!("{}", crate::tr!("현재 상태를 저장한 스냅샷을 찾을 수 없습니다.", "Cannot find the snapshot that saved the current state.")))?;
            Ok((autosave_id, saved, current))
        })
    }

    pub fn restore_status(&self) -> Result<RestoreStatus> {
        let foldersvn = &self.storage_root;
        let log = RestoreLog::load(foldersvn)?;
        let undo_hint = log.undo_target().map(|a| {
            match a.pre_rollback_ref.or(a.autosave_id) {
                Some(id) => crate::tr!("#{} 롤백 취소 (보존 #{id})", "Undo rollback to #{} (kept #{id})", a.target_id),
                None => crate::tr!("#{} 롤백 취소", "Undo rollback to #{}", a.target_id),
            }
        });
        let redo_hint = log
            .redo_target()
            .map(|a| crate::tr!("#{} 로 다시 롤백", "Roll back to #{} again", a.target_id));
        let pending = PendingRestore::load(foldersvn)?;
        Ok(RestoreStatus {
            can_undo: log.can_undo() && pending.is_none(),
            can_redo: log.can_redo() && pending.is_none(),
            undo_hint,
            redo_hint,
            pending,
        })
    }

    /// Undo: restore to the "state just before rollback" snapshot of the most recent rollback.
    /// pre_rollback_ref is used first; if absent (old log format), falls back to autosave_id.
    pub fn undo_restore(&self) -> Result<Option<RollbackOutcome>> {
        self.exclusive(|| self.undo_restore_locked())
    }

    fn undo_restore_locked(&self) -> Result<Option<RollbackOutcome>> {
        let foldersvn = self.storage_root.clone();
        let mut log = RestoreLog::load(&foldersvn)?;
        let Some(action) = log.undo_target().cloned() else {
            return Ok(None);
        };
        let ref_id = action.pre_rollback_ref.or(action.autosave_id);
        let Some(ref_id) = ref_id else {
            // With no restore reference at all, only move the cursor back one step (safeguard)
            log.step_back();
            log.save(&foldersvn)?;
            return Ok(Some(RollbackOutcome {
                autosave_id: None,
                restored: 0,
                deleted: 0,
                failed: Vec::new(),
                notice: Some(
                    crate::lang::pick("롤백 직전 상태가 기록되지 않아 파일은 바꾸지 않았습니다. 되돌리기 기록만 한 칸 뒤로 옮겼습니다.", "The state right before the rollback was not recorded, so files were not changed. Only the undo history moved back one step.")
                        .to_string(),
                ),
            }));
        };
        // Save first so work done after the rollback is not lost. For a selective restore, apply to the same scope only.
        let note = format!("되돌리기 전 자동 보존 (#{ref_id} 로 복구)");
        let selected = action.selected_paths.clone();
        self.run_restore(RestoreKind::Undo, ref_id, selected, None, note)
            .map(Some)
    }

    /// Redo: perform the undone rollback again.
    pub fn redo_restore(&self) -> Result<Option<RollbackOutcome>> {
        self.exclusive(|| self.redo_restore_locked())
    }

    fn redo_restore_locked(&self) -> Result<Option<RollbackOutcome>> {
        let foldersvn = self.storage_root.clone();
        let log = RestoreLog::load(&foldersvn)?;
        let Some(action) = log.redo_target().cloned() else {
            return Ok(None);
        };
        let target_id = action.target_id;
        let note = format!("다시하기 전 자동 보존 (#{target_id} 로 복구)");
        let selected = action.selected_paths.clone();
        self.run_restore(RestoreKind::Redo, target_id, selected, None, note)
            .map(Some)
    }

    pub fn rollback(&self, snapshot_id: u64) -> Result<usize> {
        self.rollback_paths(snapshot_id, None)
    }

    /// Restores only the selected files to the given snapshot state. Other files are kept.
    /// Does not include autosave or the undo chain (handled by the outer wrapper).
    pub fn rollback_selected(&self, snapshot_id: u64, paths: &[String]) -> Result<usize> {
        self.rollback_paths(snapshot_id, Some(paths))
    }

    /// Shared core of rollback / rollback_selected. `selected = None` means full rollback,
    /// `Some(paths)` applies only to those paths (create, modify and delete all limited to that scope).
    /// Paths under restore protection (guard) are always **skipped**, whether or not they are in selected.
    /// Paths excluded now or when the snapshot was saved. Restore neither writes nor deletes them.
    fn restore_exclusions(&self, snap: &Snapshot) -> Result<RestoreExclusions> {
        // Check the two lists separately so the exceptions of one do not undo the exclusions of the other.
        Ok(RestoreExclusions(self.policy()?.filter(), PathFilter::new(&snap.excluded)))
    }

    fn rollback_paths(&self, snapshot_id: u64, selected: Option<&[String]>) -> Result<usize> {
        // Changes are made without autosave, so read the current state exactly for comparison.
        self.exclusive(|| self.rollback_paths_locked(snapshot_id, selected, None))?
            .into_result()
    }

    /// `saved` is the snapshot of the current state just saved and the current state scanned then. If None, every
    /// file is read now to build the current state.
    fn rollback_paths_locked(
        &self,
        snapshot_id: u64,
        selected: Option<&[String]>,
        saved: Option<(&Snapshot, Tree)>,
    ) -> Result<Restored> {
        let snap = self.snapshots.load(snapshot_id)?;
        let excluded = self.restore_exclusions(&snap)?;
        let (saved, current) = match saved {
            Some((saved, current)) => (Some(saved), current),
            None => (None, self.current_tree()?),
        };
        self.restore_snapshot_locked(&snap, selected, saved, current, &excluded)
    }

    /// Changes the disk only after checking all files to change and their backup data.
    /// Given `saved`, also checks that the files to change can be recovered from that snapshot.
    /// `current` is the current state used for decisions. Right before writing or deleting a file, checks that its
    /// modification time and size match the scan of `current`; if not, that file is left untouched and recorded as failed.
    fn restore_snapshot_locked(
        &self,
        snap: &Snapshot,
        selected: Option<&[String]>,
        saved: Option<&Snapshot>,
        current: Tree,
        excluded: &RestoreExclusions,
    ) -> Result<Restored> {
        let guard = crate::guard::GuardList::load(&self.storage_root)?;

        let selected_set: Option<HashSet<&str>> =
            selected.map(|p| p.iter().map(|s| s.as_str()).collect());
        let is_in_scope = |rel: &str| -> bool {
            // Never touch protected paths, even if explicitly checked in selective restore.
            if guard.is_protected(rel) || is_generated(rel) || excluded.matches(rel) {
                return false;
            }
            selected_set
                .as_ref()
                .map(|s| s.contains(rel))
                .unwrap_or(true)
        };

        let to_delete: Vec<&str> = current
            .files
            .keys()
            .filter(|rel| !snap.files.contains_key(*rel) && is_in_scope(rel))
            .map(String::as_str)
            .collect();
        // Identical files are not written, so restore does not fail when another program is using them.
        let to_write: Vec<(&str, &str)> = snap
            .files
            .iter()
            .filter(|(rel, hash)| is_in_scope(rel) && current.files.get(*rel) != Some(*hash))
            .map(|(rel, hash)| (rel.as_str(), hash.as_str()))
            .collect();

        let (mut create_folders, mut delete_folders) = self.folder_changes(snap, &current);
        create_folders.retain(|rel| is_in_scope(rel));
        delete_folders.retain(|rel| is_in_scope(rel));
        if let Some(saved) = saved {
            // Delete only folders that can be recreated on undo.
            let saved = saved.folders().unwrap_or_default();
            delete_folders.retain(|rel| saved.contains(rel));
        }

        let changed = to_delete
            .iter()
            .copied()
            .chain(to_write.iter().map(|(rel, _)| *rel));
        let folders = create_folders.iter().chain(&delete_folders);
        for rel in changed.clone().chain(folders.map(String::as_str)) {
            checked_target(&self.root, rel)?;
        }
        let mut verified = BTreeMap::new();
        self.verify_objects_into(&to_write, &mut verified)?;
        if let Some(saved) = saved {
            self.ensure_recoverable(changed, &current.files, saved, &verified)?;
        }
        let keep_folders = snap.folders().unwrap_or_default();

        let mut result = Restored::default();
        let skipped = |rel: &str, e: &anyhow::Error| {
            e.downcast_ref::<ChangedAfterScan>()
                .map(|reason| crate::tr!("{rel} (건너뜀): {reason}", "{rel} (skipped): {reason}"))
        };
        for rel in &to_delete {
            let removed = checked_target(&self.root, rel).and_then(|path| {
                // Files changed after the check are not deleted. If already gone, there is nothing to delete.
                if !current.check_unchanged(rel, &path)? {
                    return Ok(false);
                }
                remove_if_exists(&path)?;
                remove_empty_parent_dirs(&self.root, &path, &keep_folders);
                Ok(true)
            });
            match removed {
                Ok(true) => result.deleted += 1,
                Ok(false) => {}
                Err(e) => result
                    .failed
                    .push(skipped(rel, &e).unwrap_or_else(|| crate::tr!("{rel} (삭제 실패): {e:#}", "{rel} (delete failed): {e:#}"))),
            }
        }
        for rel in &delete_folders {
            let removed = checked_target(&self.root, rel).and_then(|path| {
                // Only empty folders are deleted. Folders that gained files after the check are kept.
                match fs::remove_dir(&path) {
                    Ok(()) => remove_empty_parent_dirs(&self.root, &path, &keep_folders),
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                        ) => {}
                    Err(e) => return Err(e).with_context(|| format!("remove {path:?}")),
                }
                Ok(())
            });
            if let Err(e) = removed {
                result.failed.push(crate::tr!("{rel} (폴더 삭제 실패): {e:#}", "{rel} (folder delete failed): {e:#}"));
            }
        }

        let mut amount = Amount {
            total_files: to_write.len() as u64,
            ..Default::default()
        };
        for (i, (rel, hash)) in to_write.iter().enumerate() {
            progress::report(Phase::Restore, &amount, rel);
            // Check before starting the copy as well, so a changed file does not waste a large copy.
            let written = checked_target(&self.root, rel)
                .and_then(|path| current.check_unchanged(rel, &path))
                .and_then(|_| {
                    self.write_object(&self.root, rel, hash, true, |dest| {
                        current.check_unchanged(rel, dest).map(drop)
                    })
                });
            match written {
                Ok(size) => {
                    amount.bytes += size;
                    result.written += 1;
                }
                Err(e) => {
                    if let Some(skip) = skipped(rel, &e) {
                        result.failed.push(skip);
                        amount.files += 1;
                        continue;
                    }
                    result.failed.push(crate::tr!("{rel} (쓰기 실패): {e:#}", "{rel} (write failed): {e:#}"));
                    // Continuing when space runs out could turn the remaining originals into empty files.
                    if is_storage_full(&e) {
                        let rest = to_write[i + 1..].iter();
                        result
                            .failed
                            .extend(rest.map(|(rel, _)| crate::tr!("{rel}: 공간 부족으로 건너뜀", "{rel}: skipped, not enough space")));
                        break;
                    }
                }
            }
            amount.files += 1;
        }
        progress::report(Phase::Restore, &amount, "");
        for rel in &create_folders {
            let created = checked_target(&self.root, rel).and_then(|path| {
                fs::create_dir_all(&path).with_context(|| format!("mkdir {path:?}"))
            });
            if let Err(e) = created {
                result.failed.push(crate::tr!("{rel} (폴더 생성 실패): {e:#}", "{rel} (folder create failed): {e:#}"));
            }
        }

        // Rebuild the mirror only on full rollback. Selective restore leaves disk state != snap, so the mirror is kept
        // and catches up with the next regular snapshot.
        if selected.is_none() && result.failed.is_empty() {
            let _ = self.sync_latest_mirror(snap);
        }

        Ok(result)
    }

    /// Verifies all backup data needed for restore. Fails if any is missing or damaged.
    pub(crate) fn verify_objects(&self, files: &[(&str, &str)]) -> Result<()> {
        self.verify_objects_into(files, &mut BTreeMap::new())
    }

    /// Same as `verify_objects`, recording checked hashes and results in `checked`. Hashes already present are not
    /// reread.
    fn verify_objects_into(
        &self,
        files: &[(&str, &str)],
        checked: &mut BTreeMap<String, bool>,
    ) -> Result<()> {
        let damaged_files = find_damaged_with(&self.objects, files, checked);
        if !damaged_files.is_empty() {
            bail!("{}", crate::tr!(
                "백업 데이터가 손상됐거나 없어 작업을 중단했습니다. 원본 파일은 바꾸지 않았습니다.\n{}", "Backup data is damaged or missing, so the operation was stopped. Source files were not changed.\n{}",
                list_files(&damaged_files)
            ));
        }
        Ok(())
    }

    /// Checks that the current content of files about to change is stored exactly in `saved`.
    /// If the backup data is damaged, stores it again from the intact current file. Hashes confirmed valid in
    /// `verified` are not reread.
    fn ensure_recoverable<'a>(
        &self,
        changed: impl Iterator<Item = &'a str>,
        current: &BTreeMap<String, String>,
        saved: &Snapshot,
        verified: &BTreeMap<String, bool>,
    ) -> Result<()> {
        // On Windows, names differing only in case refer to the same file.
        let known: HashSet<String> = current.keys().map(|rel| rel.to_lowercase()).collect();
        let mut unsaved = Vec::new();
        for rel in changed {
            let path = checked_target(&self.root, rel)?;
            let Some(hash) = current.get(rel) else {
                // Existing files excluded from backup are not stored, so overwriting them is unrecoverable.
                if path.is_file() && !known.contains(&rel.to_lowercase()) {
                    unsaved.push(rel.to_string());
                }
                continue;
            };
            if saved.files.get(rel) != Some(hash) {
                unsaved.push(rel.to_string());
            } else if verified.get(hash) == Some(&true) {
                continue;
            } else if self.objects.verify(hash).is_err() {
                // Repair the backup data from the file only when the file still has exactly the saved content.
                let same = ObjectStore::hash_file(&path).is_ok_and(|h| h == *hash);
                if same && self.objects.save_file_verified(&path)? == *hash {
                    continue;
                }
                unsaved.push(rel.to_string());
            }
        }
        if !unsaved.is_empty() {
            bail!("{}", crate::tr!(
                "현재 내용이 저장되지 않은 파일이 있어 복원을 중단했습니다. 원본 파일은 바꾸지 않았습니다.\n{}", "The current contents of some files are not saved, so the restore was stopped. Source files were not changed.\n{}",
                list_files(&unsaved)
            ));
        }
        Ok(())
    }

    // ───────── Central storage migration/recovery ─────────

    /// Moves the contents of the existing `.foldersvn/` storage into a new UUID directory in central storage and
    /// leaves `.foldersvn-link` in the project root. All snapshots and objects are kept as is.
    /// Returns the newly assigned project_id.
    pub fn migrate_to_central(
        project_root: &Path,
        central_root: &Path,
        display_name: &str,
    ) -> Result<String> {
        let root = fs::canonicalize(project_root)?;
        let foldersvn = root.join(FOLDERSVN_DIR);
        if !foldersvn.exists() {
            return Err(anyhow!("{}", crate::tr!(
                "이전할 레거시 저장소가 없습니다: {foldersvn:?}", "There is no legacy storage to migrate: {foldersvn:?}"
            )));
        }
        if ProjectLink::path_in(&root).exists() {
            return Err(anyhow!("{}", crate::tr!(
                "이미 중앙 저장소로 이전된 프로젝트입니다: {:?}", "This project is already migrated to the central storage: {:?}",
                ProjectLink::path_in(&root)
            )));
        }
        ensure_central_initialized(central_root)?;

        let project_id = new_project_id();
        let dest = project_dir(central_root, &project_id);
        if dest.exists() {
            // UUID v4 collisions are practically impossible, but guard against them anyway.
            return Err(anyhow!("{}", crate::tr!("대상 디렉터리가 이미 존재합니다: {dest:?}", "The target folder already exists: {dest:?}")));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        // No other operation may modify the same storage during the move. On the same volume it is only renamed;
        // otherwise every file is copied, compared with the original and flushed to disk. The original is deleted only
        // after the metadata and link file are written, so on failure the original storage remains intact.
        //
        // On Windows a folder containing open files cannot be renamed, so take only the in-process lock and try
        // the rename first. If another process is using the storage the rename fails, and then the lock file is
        // taken too, waiting for that operation to finish before copying.
        let key = fs::canonicalize(&foldersvn).unwrap_or_else(|_| foldersvn.clone());
        let gate = gate_for(&STORAGE_LOCKS, &key);
        // If this thread already holds the lock, do not take it again; doing so would wait forever.
        let nested = HELD_LOCKS.with(|held| held.borrow().contains(&key));
        // The lock file must be closed before deleting the original, but the in-process lock is held until deletion so
        // a long-lived Repo does not write snapshots into the folder being deleted.
        let _gate = (!nested).then(|| gate.lock().unwrap_or_else(|e| e.into_inner()));
        let copied = {
            let renamed = fs::rename(&foldersvn, &dest).is_ok();
            let _file = (!renamed && !nested).then(|| lock_file(&key)).flatten();
            if !renamed
                && let Err(e) = copy_dir_verified(&foldersvn, &dest, &[LOCK_FILE])
            {
                let _ = fs::remove_dir_all(&dest);
                return Err(e.context(
                    crate::lang::pick("중앙 저장소로 복사하지 못했습니다. 기존 저장소는 그대로 있습니다.", "Could not copy to the central storage. The existing storage is unchanged."),
                ));
            }
            let linked = (|| -> Result<()> {
                CentralProjectMeta {
                    id: project_id.clone(),
                    display_name: display_name.to_string(),
                    source_path: root.clone(),
                    created_at: chrono::Local::now(),
                }
                .save(central_root)?;
                ProjectLink {
                    project_id: project_id.clone(),
                    central_root: central_root.to_path_buf(),
                }
                .save(&root)
            })();
            if let Err(e) = linked {
                let _ = fs::remove_file(ProjectLink::path_in(&root));
                if renamed {
                    // If the rename cannot be reverted, the data remains in central storage, so do not delete it.
                    if let Err(back) = fs::rename(&dest, &foldersvn) {
                        return Err(e.context(crate::tr!(
                            "연결 정보를 쓰지 못했고 저장소를 원래 위치로 되돌리지도 못했습니다. 저장소는 {dest:?} 에 있습니다: {back}", "Could not write the link info, and could not move the storage back. The storage is at {dest:?}: {back}"
                        )));
                    }
                } else {
                    let _ = fs::remove_dir_all(&dest);
                }
                return Err(e.context(crate::lang::pick("연결 정보를 쓰지 못했습니다. 기존 저장소는 그대로 있습니다.", "Could not write the link info. The existing storage is unchanged.")));
            }
            !renamed
        };

        // Delete after closing the lock file. The link file already points to central storage, so the original
        // is not used afterwards.
        if copied && let Err(e) = fs::remove_dir_all(&foldersvn) {
            bail!("{}", crate::tr!(
                "중앙 저장소로 옮겼지만 기존 저장소 폴더를 지우지 못했습니다. 프로젝트는 중앙 저장소를 씁니다. 사용 중인 프로그램을 닫고 직접 지우세요: {foldersvn:?} ({e})", "Moved to the central storage, but could not delete the old storage folder. The project uses the central storage. Close programs using it and delete it yourself: {foldersvn:?} ({e})"
            ));
        }
        Ok(project_id)
    }

    /// Creates a new project in central storage. Assumes no legacy `.foldersvn/` coexists.
    /// No initial snapshot is created (the caller's responsibility).
    pub fn init_central(
        project_root: &Path,
        central_root: &Path,
        display_name: &str,
    ) -> Result<Self> {
        let root = fs::canonicalize(project_root)?;
        if ProjectLink::path_in(&root).exists() {
            return Err(anyhow!("{}", crate::tr!(
                "이미 중앙 저장소와 연결된 프로젝트입니다: {:?}", "This project is already linked to the central storage: {:?}",
                ProjectLink::path_in(&root)
            )));
        }
        if root.join(FOLDERSVN_DIR).exists() {
            return Err(anyhow!("{}", crate::tr!(
                "레거시 `.foldersvn/` 이 이미 존재합니다. migrate_to_central 을 사용하세요.", "Legacy `.foldersvn/` already exists. Use migrate_to_central."
            )));
        }
        ensure_central_initialized(central_root)?;

        let project_id = new_project_id();
        let storage = project_dir(central_root, &project_id);
        if storage.exists() {
            return Err(anyhow!("{}", crate::tr!("대상 디렉터리가 이미 존재합니다: {storage:?}", "The target folder already exists: {storage:?}")));
        }
        fs::create_dir_all(&storage)?;
        Self::write_fresh_storage(&storage, &root)?;

        let meta = CentralProjectMeta {
            id: project_id.clone(),
            display_name: display_name.to_string(),
            source_path: root.clone(),
            created_at: chrono::Local::now(),
        };
        meta.save(central_root)?;

        let link = ProjectLink {
            project_id: project_id.clone(),
            central_root: central_root.to_path_buf(),
        };
        link.save(&root)?;

        Self::open(&root)
    }

    /// Settings carried over when starting a storage afresh. If the existing settings cannot be read, what to exclude
    /// is unknown, so it starts in the unconfirmed state.
    pub fn carried_policy(project_root: &Path) -> BackupPolicy {
        match Self::open(project_root).and_then(|repo| repo.policy()) {
            Ok(policy) => BackupPolicy {
                objects_generation: 0,
                last_snapshot_id: 0,
                ..policy
            },
            Err(_) => BackupPolicy {
                awaiting_baseline: true,
                ..Default::default()
            },
        }
    }

    /// Leaves the existing storage as is and starts fresh in `central_root` from the first snapshot.
    /// The link is switched after the first snapshot is saved, so on failure the existing link remains.
    pub fn restart_in_central(
        project_root: &Path,
        central_root: &Path,
        display_name: &str,
        note: &str,
    ) -> Result<Self> {
        let root = fs::canonicalize(project_root)?;
        let policy = Self::carried_policy(&root);
        ensure_central_initialized(central_root)?;

        let project_id = new_project_id();
        let storage = project_dir(central_root, &project_id);
        if storage.exists() {
            return Err(anyhow!("{}", crate::tr!("대상 디렉터리가 이미 존재합니다: {storage:?}", "The target folder already exists: {storage:?}")));
        }

        let result = (|| -> Result<Self> {
            Self::write_fresh_storage(&storage, &root)?;
            policy.save(&storage)?;
            CentralProjectMeta {
                id: project_id.clone(),
                display_name: display_name.to_string(),
                source_path: root.clone(),
                created_at: chrono::Local::now(),
            }
            .save(central_root)?;
            let repo = Self::open_at(root.clone(), storage.clone())?;
            repo.create_snapshot(note)?;
            ProjectLink {
                project_id: project_id.clone(),
                central_root: central_root.to_path_buf(),
            }
            .save(&root)?;
            Ok(repo)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&storage);
        }
        result
    }

    /// Disaster recovery: restores project_id from central storage into dest_path. dest_path is
    /// created if missing. Restores only into an empty folder so no existing file is deleted or overwritten,
    /// and writes `.foldersvn-link` after all files are restored.
    pub fn restore_from_central(
        central_root: &Path,
        project_id: &str,
        dest_path: &Path,
    ) -> Result<Self> {
        let storage = project_dir(central_root, project_id);
        if !storage.exists() {
            return Err(anyhow!("{}", crate::tr!(
                "중앙 저장소에 해당 프로젝트가 없습니다: {storage:?}", "The project does not exist in the central storage: {storage:?}"
            )));
        }
        let archive = Archive::open(&storage)?;
        let root = match archive.snapshots.latest()? {
            Some(latest) => {
                let plan = archive.plan_assembly(latest.id)?;
                // Do not assemble into another registered project or inside the storage.
                let mut keep_out = crate::registry::Registry::load()?.projects;
                keep_out.push(central_root.to_path_buf());
                archive
                    .assemble(&plan, dest_path, false, &keep_out)?
                    .into_result()?
            }
            None if archive.snapshots.list()?.is_empty() => prepare_empty_folder(dest_path)?,
            None => bail!("{}", crate::tr!("정상인 스냅샷이 없어 복원할 수 없습니다.", "There is no healthy snapshot to restore.")),
        };
        let repo = Self::open_at(root.clone(), storage)?;
        ProjectLink {
            project_id: project_id.to_string(),
            central_root: central_root.to_path_buf(),
        }
        .save(&root)?;
        Ok(repo)
    }
}

fn changes_since(
    latest: Option<&Snapshot>,
    current: &Tree,
    excluded: &PathFilter,
) -> FileChanges {
    compare_states(latest, &current.files, Some(&current.folders), excluded)
}

/// Files and folders changed since `base`. Newly excluded entries and generated outputs are not counted as
/// deleted even if present in `base`. Folders are not compared if either side did not record them.
pub(crate) fn compare_states(
    base: Option<&Snapshot>,
    files: &BTreeMap<String, String>,
    folders: Option<&BTreeSet<String>>,
    excluded: &PathFilter,
) -> FileChanges {
    let is_known = |path: &str| !is_generated(path) && !excluded.matches(path);
    let previous = base.map(|snap| {
        snap.files
            .iter()
            .filter(|(path, _)| is_known(path))
            .map(|(path, hash)| (path.clone(), hash.clone()))
            .collect::<BTreeMap<_, _>>()
    });
    let mut changes = FileChanges::compute(previous.as_ref(), files);
    if let (Some(previous), Some(folders)) = (base.and_then(Snapshot::folders), folders) {
        changes.folders_created = folders.difference(&previous).cloned().collect();
        changes.folders_deleted = previous
            .difference(folders)
            .filter(|path| is_known(path))
            .cloned()
            .collect();
    }
    changes
}

/// Runs operations on the same storage one at a time. Nested calls on the same thread are allowed.
pub(crate) fn with_storage_lock<T>(storage_root: &Path, work: impl FnOnce() -> T) -> T {
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            HELD_LOCKS.with(|held| held.borrow_mut().pop());
        }
    }

    // Use the same lock even if the link and the settings spell the path differently.
    let key = fs::canonicalize(storage_root).unwrap_or_else(|_| storage_root.to_path_buf());
    if HELD_LOCKS.with(|held| held.borrow().contains(&key)) {
        return work();
    }
    let lock = STORAGE_LOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key.clone())
        .or_default()
        .clone();
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let _file = lock_file(&key);
    HELD_LOCKS.with(|held| held.borrow_mut().push(key));
    let _held = Held;
    work()
}

/// Opens and locks the lock file shared with other processes; closing it releases the lock. None where the lock
/// file cannot be written, such as read-only media; locking is then in-process only.
fn lock_file(storage_root: &Path) -> Option<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(storage_root.join(LOCK_FILE))
        .ok()
        .filter(|file| file.lock().is_ok())
}

/// Finds files whose backup data is damaged or missing. `files` is a list of (path, hash).
pub(crate) fn find_damaged(objects: &ObjectStore, files: &[(&str, &str)]) -> Vec<String> {
    find_damaged_with(objects, files, &mut BTreeMap::new())
}

/// Same as `find_damaged`, recording results in `checked`. Hashes already present are not reread.
fn find_damaged_with(
    objects: &ObjectStore,
    files: &[(&str, &str)],
    checked: &mut BTreeMap<String, bool>,
) -> Vec<String> {
    let mut damaged = Vec::new();
    let mut amount = Amount {
        total_files: files.len() as u64,
        ..Default::default()
    };
    progress::report(Phase::Verify, &amount, "");
    for (rel, hash) in files {
        progress::report(Phase::Verify, &amount, rel);
        // Data shared by several files is checked only once.
        let valid = *checked
            .entry(hash.to_string())
            .or_insert_with(|| match objects.verify(hash) {
                Ok(size) => {
                    amount.bytes += size;
                    true
                }
                Err(_) => false,
            });
        if !valid {
            damaged.push(rel.to_string());
        }
        amount.files += 1;
    }
    progress::report(Phase::Verify, &amount, "");
    damaged
}

pub(crate) fn list_files(files: &[String]) -> String {
    let mut text = files
        .iter()
        .take(MAX_LISTED_FILES)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    if files.len() > MAX_LISTED_FILES {
        text.push_str(&crate::tr!("\n외 {}개", "\nand {} more", files.len() - MAX_LISTED_FILES));
    }
    text
}

/// Checks that a relative path recorded in a snapshot does not point outside `base` and builds the full path.
/// Rejects intermediate folders or targets that are links (including junctions), since they could change things outside `base`.
pub(crate) fn checked_target(base: &Path, rel: &str) -> Result<PathBuf> {
    let parts = Path::new(rel)
        .components()
        .map(|part| match part {
            // On Windows `:` denotes an alternate data stream of a file.
            Component::Normal(name) if !name.to_string_lossy().contains(':') => Ok(name),
            _ => Err(anyhow!("{}", crate::tr!("허용되지 않는 경로입니다: {rel:?}", "Path not allowed: {rel:?}"))),
        })
        .collect::<Result<Vec<_>>>()?;
    if parts.is_empty() {
        bail!("{}", crate::tr!("허용되지 않는 경로입니다: {rel:?}", "Path not allowed: {rel:?}"));
    }

    let mut path = base.to_path_buf();
    for part in parts {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(md) if md.file_type().is_symlink() => {
                bail!("{}", crate::tr!("링크된 경로에는 복원할 수 없습니다: {path:?}", "Cannot restore to a linked path: {path:?}"))
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(e) => return Err(e).with_context(|| format!("metadata {path:?}")),
        }
    }
    Ok(path)
}

/// Temp file path in the same folder as `dest`.
pub(crate) fn temp_path(dest: &Path) -> PathBuf {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let n = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dest.with_file_name(format!(".{name}.{}-{n}{TEMP_SUFFIX}", std::process::id()))
}

/// Creates folders only under `base`. Fails without creating anything if `base` is missing.
fn create_dirs_below(base: &Path, dir: &Path) -> Result<()> {
    let mut path = base.to_path_buf();
    for part in dir.strip_prefix(base).context("strip_prefix")?.components() {
        path.push(part);
        if let Err(e) = fs::create_dir(&path)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e).with_context(|| format!("mkdir {path:?}"));
        }
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("remove {path:?}"))
        }
        _ => Ok(()),
    }
}

pub(crate) fn is_storage_full(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|e| matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded))
}

/// Builds the list of files actually in `latest/`. Empty folders may clash with new file names, so they are deleted.
fn list_mirror_files(latest_dir: &Path) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    for entry in WalkDir::new(latest_dir).min_depth(1).contents_first(true) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            // Non-empty folders are not deleted.
            let _ = fs::remove_dir(entry.path());
        } else if entry.file_type().is_file() {
            let rel = entry.path().strip_prefix(latest_dir)?;
            files.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(files)
}

/// Renames leftovers of the old aisvn name (`.aisvn/`, `.aisvn-link`) to the new name once, automatically.
/// If the new name already exists or the rename fails, it is skipped silently; avoiding data loss comes first.
fn migrate_legacy_names(root: &Path) {
    let legacy_dir = root.join(".aisvn");
    let new_dir = root.join(FOLDERSVN_DIR);
    if legacy_dir.exists() && !new_dir.exists() {
        let _ = fs::rename(&legacy_dir, &new_dir);
    }
    let legacy_link = root.join(".aisvn-link");
    let new_link = root.join(crate::central::LINK_FILE);
    if legacy_link.exists() && !new_link.exists() {
        let _ = fs::rename(&legacy_link, &new_link);
    }
}

/// Recursive directory copy, used when `fs::rename` fails across volumes. Compares each copied file's size and
/// hash with the original and flushes files and folders to disk before returning. Entries that are neither files
/// nor folders (links, etc.) could be lost in a move, so this fails. `skip` names entries directly under `src` not to copy.
fn copy_dir_verified(src: &Path, dst: &Path, skip: &[&str]) -> Result<()> {
    fs::create_dir(dst).with_context(|| format!("mkdir {dst:?}"))?;
    for entry in fs::read_dir(src).with_context(|| format!("read_dir {src:?}"))? {
        let entry = entry?;
        if skip.iter().any(|name| entry.file_name() == *name) {
            continue;
        }
        let ft = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_verified(&src_path, &dst_path, &[])?;
        } else if ft.is_file() {
            copy_file_verified(&src_path, &dst_path)?;
        } else {
            bail!("{}", crate::tr!("옮길 수 없는 항목이 있습니다(링크 등): {src_path:?}", "There are items that cannot be moved (links etc.): {src_path:?}"));
        }
    }
    sync_dir(dst);
    Ok(())
}

/// Creates and copies a new file, flushes it to disk, then rereads it and compares size and hash with the original.
fn copy_file_verified(src: &Path, dst: &Path) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut source = fs::File::open(src).with_context(|| format!("open {src:?}"))?;
    let mut file = fs::File::create_new(dst).with_context(|| format!("create {dst:?}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    let mut size = 0u64;
    loop {
        let n = source
            .read(&mut buffer)
            .with_context(|| format!("read {src:?}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n])
            .with_context(|| format!("write {dst:?}"))?;
        hasher.update(&buffer[..n]);
        size += n as u64;
    }
    file.sync_all().with_context(|| format!("sync {dst:?}"))?;
    drop(file);
    let expected = hex::encode(hasher.finalize());
    let copied_size = fs::metadata(dst).with_context(|| format!("metadata {dst:?}"))?.len();
    let copied_hash = ObjectStore::hash_file(dst)?;
    if copied_size != size || copied_hash != expected {
        bail!("{}", crate::tr!("복사한 파일이 원본과 다릅니다: {dst:?}", "The copied file differs from the original: {dst:?}"));
    }
    Ok(())
}

/// Flushes a folder's entry changes to disk. Skipped on file systems that do not support it.
fn sync_dir(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Opening a folder requires the backup semantics flag.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        if let Ok(file) = fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
        {
            let _ = file.sync_all();
        }
    }
    #[cfg(not(windows))]
    if let Ok(file) = fs::File::open(dir) {
        let _ = file.sync_all();
    }
}

/// Deletes empty parent folders of `from` that are not in `keep`, bottom up.
fn remove_empty_parent_dirs(root: &Path, from: &Path, keep: &BTreeSet<String>) {
    for dir in from.ancestors().skip(1) {
        let Ok(rel) = dir.strip_prefix(root) else {
            break;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // Non-empty folders are not deleted.
        if rel.is_empty() || keep.contains(&rel) || fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

/// Paths left untouched by restore: excluded if either the current exclude list or the one in effect when the
/// snapshot was saved excludes them.
struct RestoreExclusions(PathFilter, PathFilter);

impl RestoreExclusions {
    fn matches(&self, rel: &str) -> bool {
        self.0.matches(rel) || self.1.matches(rel)
    }
}
