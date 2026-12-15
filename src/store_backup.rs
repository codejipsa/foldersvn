// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Storage backup: copies the whole storage folder to a chosen folder on a schedule.
//!
//! Snapshot lists and settings files are read under the storage lock, copying a consistent state. File contents (objects)
//! never change once stored, so they are copied outside the lock while snapshot deletion and initial confirmation are blocked.
//! Files are copied under a temporary name, verified against the original and renamed, so an interrupted run
//! resumes on the next run. `latest` can be rebuilt from file contents, so it is not copied.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use walkdir::WalkDir;

use crate::central::{CENTRAL_META_FILE, PROJECTS_SUBDIR, durable, storage_exists};
use crate::parallel;
use crate::progress::{self, Amount, Phase};
use crate::relocate::free_bytes;
use crate::repo::{is_storage_full, list_files, with_storage_lock};
use crate::snapshot::ObjectStore;

/// Copy folder name. Dated copies append `_date_time`.
pub const BACKUP_DIR: &str = "FOLDERSVN_BACKUP";
/// File written after a copy is complete and verified.
pub const COMPLETE_FILE: &str = "backup_complete.json";
const PARTIAL: &str = ".partial";
const OLD: &str = ".old";
const TEMP: &str = ".backup-tmp";
/// A run within this interval of the scheduled time counts as on time.
const ON_TIME: i64 = 10;
const MAX_HISTORY: usize = 100;
/// File recording when the contents of an incremental copy were last fully verified.
pub const VERIFIED_FILE: &str = "backup_verified.json";
/// Interval (days) between full content verifications of an incremental copy.
const FULL_VERIFY_DAYS: i64 = 30;

/// Storage folders being backed up. Deleting backup data inside them is blocked during the backup.
static RUNNING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Fails if the storage folder containing `storage_root` is being backed up.
pub(crate) fn ensure_not_running(storage_root: &Path) -> Result<()> {
    let storage = fs::canonicalize(storage_root).unwrap_or_else(|_| storage_root.to_path_buf());
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if running.iter().any(|root| storage.starts_with(root)) {
        bail!("{}", crate::tr!("보관소 백업 중입니다. 백업이 끝난 뒤 다시 시도하세요.", "Storage backup is running. Try again after it finishes."));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupMode {
    /// Copies and verifies a new copy completely, then swaps it with the existing copy.
    #[default]
    Replace,
    /// Adds only new data to the same copy. Data deleted from the original stays in the copy.
    Incremental,
    /// Creates a new dated copy on every run.
    Dated,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    #[default]
    Off,
    Daily,
    /// Only the weekdays selected in `days`.
    Days,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupSettings {
    /// Folder for copies. A `FOLDERSVN_BACKUP` folder is created inside it.
    pub dest: Option<PathBuf>,
    #[serde(default)]
    pub mode: BackupMode,
    /// Number of dated copies to keep. 0 keeps all.
    #[serde(default)]
    pub keep: u32,
    #[serde(default)]
    pub repeat: Repeat,
    /// 0 = Sunday ... 6 = Saturday.
    #[serde(default)]
    pub days: BTreeSet<u8>,
    /// "HH:MM". Multiple runs per day are allowed.
    #[serde(default)]
    pub times: Vec<String>,
    /// If the app was off at the scheduled time, run at the next start.
    #[serde(default)]
    pub catch_up: bool,
}

impl BackupSettings {
    /// Validates before saving. Times are sorted and deduplicated.
    pub fn normalized(mut self) -> Result<Self> {
        let mut times = BTreeSet::new();
        for time in &self.times {
            let parsed = NaiveTime::parse_from_str(time.trim(), "%H:%M")
                .map_err(|_| anyhow!("{}", crate::tr!("시각은 03:00 처럼 입력하세요: {time:?}", "Enter the time like 03:00: {time:?}")))?;
            times.insert(parsed.format("%H:%M").to_string());
        }
        self.times = times.into_iter().collect();
        if self.days.iter().any(|day| *day > 6) {
            bail!("{}", crate::tr!("요일 값이 올바르지 않습니다.", "Invalid day of the week."));
        }
        if self.repeat != Repeat::Off {
            if self.times.is_empty() {
                bail!("{}", crate::tr!("백업할 시각을 하나 이상 입력하세요.", "Enter at least one backup time."));
            }
            if self.repeat == Repeat::Days && self.days.is_empty() {
                bail!("{}", crate::tr!("백업할 요일을 하나 이상 고르세요.", "Choose at least one backup day."));
            }
            if self.dest.is_none() {
                bail!("{}", crate::tr!("사본을 둘 폴더를 선택하세요.", "Choose a folder for the copy."));
            }
        }
        if let Some(dest) = &self.dest {
            self.dest = Some(std::path::absolute(dest)?);
        }
        Ok(self)
    }

    fn slots_on(&self, date: NaiveDate) -> Vec<NaiveDateTime> {
        let day = date.weekday().num_days_from_sunday() as u8;
        let active = match self.repeat {
            Repeat::Off => false,
            Repeat::Daily => true,
            Repeat::Days => self.days.contains(&day),
        };
        if !active {
            return Vec::new();
        }
        self.times
            .iter()
            .filter_map(|time| NaiveTime::parse_from_str(time, "%H:%M").ok())
            .map(|time| date.and_time(time))
            .collect()
    }

    /// First scheduled time after `after`. None if there is no schedule.
    pub fn next_slot(&self, after: NaiveDateTime) -> Option<NaiveDateTime> {
        (0..=7)
            .flat_map(|offset| self.slots_on(after.date() + Duration::days(offset)))
            .filter(|slot| *slot > after)
            .min()
    }

    /// Decides what to do from the scheduled times between `handled` and `now`.
    pub fn decide(&self, handled: NaiveDateTime, now: NaiveDateTime) -> Decision {
        // Even after a long time off, run only the most recent scheduled time.
        let mut latest = None;
        let mut date = handled.date();
        while date <= now.date() {
            for slot in self.slots_on(date) {
                if slot > handled && slot <= now && latest.is_none_or(|l| slot > l) {
                    latest = Some(slot);
                }
            }
            date += Duration::days(1);
        }
        match latest {
            None => Decision::Wait,
            Some(slot) if now - slot <= Duration::minutes(ON_TIME) || self.catch_up => {
                Decision::Run(slot)
            }
            Some(slot) => Decision::Skip(slot),
        }
    }

    fn path() -> Result<PathBuf> {
        Ok(crate::central::CentralConfig::appdata_dir()?.join("store_backup.json"))
    }

    /// Treating corrupt settings as empty would silently disable the schedule, so an error is returned.
    pub fn load() -> Result<Self> {
        read_json(&Self::path()?).map(Option::unwrap_or_default)
    }

    pub fn save(&self) -> Result<()> {
        write_json(&Self::path()?, self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Run(NaiveDateTime),
    /// Missed time. Recorded as handled without running.
    Skip(NaiveDateTime),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub started: DateTime<Local>,
    pub finished: DateTime<Local>,
    /// "schedule" | "catch-up" | "manual"
    pub trigger: String,
    pub mode: BackupMode,
    pub folder: Option<PathBuf>,
    pub ok: bool,
    pub copied_files: u64,
    pub copied_bytes: u64,
    pub total_files: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupState {
    /// Scheduled times up to this point have been run or skipped.
    pub handled: Option<NaiveDateTime>,
    /// Newest entry first.
    #[serde(default)]
    pub history: Vec<BackupRecord>,
}

impl BackupState {
    fn path() -> Result<PathBuf> {
        Ok(crate::central::CentralConfig::appdata_dir()?.join("store_backup_state.json"))
    }

    pub fn load() -> Result<Self> {
        read_json(&Self::path()?).map(Option::unwrap_or_default)
    }

    pub fn save(&self) -> Result<()> {
        write_json(&Self::path()?, self)
    }

    pub fn last_success(&self) -> Option<&BackupRecord> {
        self.history.iter().find(|record| record.ok)
    }

    /// Appends an entry and also writes it to a human-readable log file.
    pub fn record(&mut self, record: BackupRecord) {
        let _ = append_log(&record);
        self.history.insert(0, record);
        self.history.truncate(MAX_HISTORY);
    }

    pub fn log_path() -> Result<PathBuf> {
        Ok(crate::central::CentralConfig::appdata_dir()?.join("store_backup.log"))
    }
}

fn append_log(record: &BackupRecord) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(BackupState::log_path()?)?;
    let result = match &record.error {
        None => format!(
            "성공 · 새로 복사 {}개 {} 바이트 · 전체 {}개",
            record.copied_files, record.copied_bytes, record.total_files
        ),
        Some(error) => format!("실패 · {}", error.replace('\n', " / ")),
    };
    writeln!(
        file,
        "{} ~ {} [{}] {:?} {} · {}",
        record.started.format("%Y-%m-%d %H:%M:%S"),
        record.finished.format("%H:%M:%S"),
        record.trigger,
        record.mode,
        record.folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
        result
    )?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| crate::tr!("설정을 읽을 수 없습니다: {path:?}", "Cannot read the settings: {path:?}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {path:?}")),
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    durable::write_file(path, &serde_json::to_vec_pretty(value)?)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BackupReport {
    pub folder: PathBuf,
    pub copied_files: u64,
    pub copied_bytes: u64,
    pub total_files: u64,
    /// Dated copies deleted for exceeding the keep count.
    pub removed: Vec<PathBuf>,
}

/// File to copy. Snapshot lists and settings are content read under the lock; file contents are original paths.
enum Source {
    Bytes(Vec<u8>),
    Object { path: PathBuf, hash: String, size: u64 },
}

struct Entry {
    /// Path relative to the storage folder.
    rel: PathBuf,
    source: Source,
}

impl Entry {
    fn size(&self) -> u64 {
        match &self.source {
            Source::Bytes(bytes) => bytes.len() as u64,
            Source::Object { size, .. } => *size,
        }
    }
}

/// Copies the storage folder `central_root` according to `settings`. Never creates a copy inside `keep_out`.
/// When `cancel` is set, finishes the file being copied and stops. The next run resumes.
pub fn run_backup(
    central_root: &Path,
    settings: &BackupSettings,
    keep_out: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<BackupReport> {
    run_backup_with(central_root, settings, keep_out, cancel, false)
}

/// Same as [`run_backup`]. If `full_verify` is true, the contents of already copied files are also
/// re-hashed, and copy files with matching size but damaged content are copied again. Incremental mode
/// does a full verification even if `full_verify` is false once 30 days have passed since the last one.
pub fn run_backup_with(
    central_root: &Path,
    settings: &BackupSettings,
    keep_out: &[PathBuf],
    cancel: &AtomicBool,
    full_verify: bool,
) -> Result<BackupReport> {
    let source = fs::canonicalize(central_root)
        .with_context(|| crate::tr!("보관소를 찾을 수 없습니다: {central_root:?}", "Cannot find the storage: {central_root:?}"))?;
    if !RUNNING.lock().unwrap_or_else(|e| e.into_inner()).insert(source.clone()) {
        bail!("{}", crate::tr!("이미 보관소 백업 중입니다.", "Storage backup is already running."));
    }
    struct Done(PathBuf);
    impl Drop for Done {
        fn drop(&mut self) {
            RUNNING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        }
    }
    let _done = Done(source.clone());

    let dest = settings
        .dest
        .as_deref()
        .ok_or_else(|| anyhow!("{}", crate::tr!("사본을 둘 폴더를 선택하세요.", "Choose a folder for the copy.")))?;
    // Canonicalization can fail on network drives, so the path is used as entered.
    let dest = std::path::absolute(dest)?;
    if !dest.is_dir() {
        bail!("{}", crate::tr!("사본을 둘 폴더를 찾을 수 없습니다: {dest:?}", "Cannot find the folder for the copy: {dest:?}"));
    }
    for dir in keep_out.iter().chain([&source]) {
        let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if dest.starts_with(&dir) || fs::canonicalize(&dest).is_ok_and(|d| d.starts_with(&dir)) {
            bail!("{}", crate::tr!("보관소나 등록된 프로젝트 안에는 사본을 둘 수 없습니다: {dest:?}", "The copy cannot be placed inside the storage or a registered project: {dest:?}"));
        }
    }
    if source.starts_with(&dest) {
        bail!("{}", crate::tr!("보관소가 들어 있는 폴더에는 사본을 둘 수 없습니다: {dest:?}", "The copy cannot be placed in a folder that contains the storage: {dest:?}"));
    }

    let entries = collect(&source)?;
    let total_files = entries.len() as u64;
    let (folder, work) = prepare(&dest, settings.mode)?;
    let verify = full_verify || (settings.mode == BackupMode::Incremental && full_verify_due(&work));
    let mut checked = Amount {
        total_files: entries.len() as u64,
        ..Default::default()
    };
    let mut missing = Vec::new();
    for entry in &entries {
        if cancel.load(Ordering::Relaxed) {
            bail!("{}", crate::tr!("보관소 백업을 멈췄습니다. 다음에 실행하면 이어서 복사합니다.", "Storage backup stopped. It continues copying on the next run."));
        }
        if !is_copied(&work.join(&entry.rel), entry, verify) {
            missing.push(entry);
        }
        checked.files += 1;
        if verify {
            progress::report(Phase::Backup, &checked, &entry.rel.to_string_lossy());
        }
    }
    let required: u64 = missing.iter().map(|entry| entry.size()).sum();
    let free = free_bytes(&dest)?;
    if free < required {
        bail!("{}", crate::tr!("사본을 둘 곳의 여유 공간이 부족합니다 (필요 {required} 바이트, 여유 {free} 바이트)", "Not enough free space for the copy (need {required} bytes, free {free} bytes)"));
    }

    let mut amount = Amount {
        total_files: missing.len() as u64,
        total_bytes: required,
        ..Default::default()
    };
    let mut failed = Vec::new();
    let mut storage_full = false;
    progress::report(Phase::Backup, &amount, "");
    // File contents referenced by snapshot lists must be in the copy first, so an interruption leaves no snapshot missing content.
    let (objects, others): (Vec<&Entry>, Vec<&Entry>) = missing
        .iter()
        .partition(|entry| matches!(entry.source, Source::Object { .. }));
    for group in [objects, others] {
        if !failed.is_empty() || cancel.load(Ordering::Relaxed) {
            break;
        }
        parallel::for_each(
            &group,
            |entry| entry.size(),
            |entry| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(anyhow!("{}", crate::tr!("취소됨", "Canceled")));
                }
                copy_entry(&work, entry)
            },
            |i, result| {
                let rel = group[i].rel.to_string_lossy();
                amount.files += 1;
                amount.bytes += group[i].size();
                if let Err(e) = result {
                    storage_full |= is_storage_full(&e);
                    failed.push(format!("{rel}: {e:#}"));
                }
                progress::report(Phase::Backup, &amount, &rel);
            },
        );
    }
    progress::report(Phase::Backup, &amount, "");
    if cancel.load(Ordering::Relaxed) {
        bail!("{}", crate::tr!("보관소 백업을 멈췄습니다. 다음에 실행하면 이어서 복사합니다.", "Storage backup stopped. It continues copying on the next run."));
    }
    if storage_full {
        bail!("{}", crate::tr!("사본을 둘 곳의 공간이 부족해 멈췄습니다. 다음에 실행하면 이어서 복사합니다.", "Not enough space for the copy, so it stopped. It continues copying on the next run."));
    }
    if !failed.is_empty() {
        bail!("{}", crate::tr!(
            "파일 {}개를 복사하지 못했습니다. 다음에 실행하면 이어서 복사합니다.\n{}", "Could not copy {} files. It continues copying on the next run.\n{}",
            failed.len(),
            list_files(&failed)
        ));
    }

    // An incremental copy may still hold snapshots since deleted from the original.
    if settings.mode != BackupMode::Incremental {
        remove_extra_files(&work, &entries)?;
    }
    // Copied files were flushed one by one. Flush the new names too before recording completion.
    durable::sync_tree_dirs(&work);
    if verify {
        write_json(&work.join(VERIFIED_FILE), &serde_json::json!({ "verified": Local::now() }))?;
    }
    write_json(
        &work.join(COMPLETE_FILE),
        &serde_json::json!({ "completed": Local::now(), "files": total_files }),
    )?;
    let removed = finish(&dest, &folder, &work, settings)?;
    Ok(BackupReport {
        folder,
        copied_files: missing.len() as u64,
        copied_bytes: required,
        total_files,
        removed,
    })
}

/// List of files to copy. Snapshot lists and settings are read under each project's storage lock.
fn collect(source: &Path) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let meta = source.join(CENTRAL_META_FILE);
    entries.push(Entry {
        rel: PathBuf::from(CENTRAL_META_FILE),
        source: Source::Bytes(fs::read(&meta).with_context(|| format!("read {meta:?}"))?),
    });
    let projects = source.join(PROJECTS_SUBDIR);
    for project in fs::read_dir(&projects).with_context(|| format!("read {projects:?}"))? {
        let storage = project?.path();
        // `<id>.partial-<uuid>` folders left by an interrupted storage move are incomplete copies.
        let partial = storage
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains(".partial-"));
        if partial || !storage.is_dir() || !storage_exists(&storage) {
            continue;
        }
        with_storage_lock(&storage, || -> Result<()> {
            for entry in WalkDir::new(&storage).min_depth(1).into_iter().filter_entry(|e| {
                // latest and file records can be rebuilt; lock files and temporary files are not copied.
                let name = e.file_name().to_string_lossy();
                !(e.depth() == 1
                    && matches!(
                        name.as_ref(),
                        "latest"
                            | "storage.lock"
                            | "latest_state.json"
                            | crate::scan_cache::FILE_NAME
                            | crate::scan_cache::STATUS_FILE_NAME
                            | crate::repo::MIRROR_WARNING_FILE
                    ))
                    && !name.ends_with(".tmp")
            }) {
                let entry = entry?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path().to_path_buf();
                let rel = path.strip_prefix(source)?.to_path_buf();
                let in_objects = entry.depth() == 3
                    && path.parent().and_then(Path::parent).is_some_and(|p| p.ends_with("objects"));
                let source = if in_objects {
                    let prefix = path.parent().and_then(Path::file_name).unwrap_or_default();
                    let hash = format!("{}{}", prefix.to_string_lossy(), entry.file_name().to_string_lossy());
                    Source::Object { size: entry.metadata()?.len(), path, hash }
                } else {
                    Source::Bytes(fs::read(&path).with_context(|| format!("read {path:?}"))?)
                };
                entries.push(Entry { rel, source });
            }
            Ok(())
        })?;
    }
    Ok(entries)
}

/// true if the set number of days has passed since the last full verification, or there is no record.
fn full_verify_due(work: &Path) -> bool {
    #[derive(Deserialize)]
    struct Verified {
        verified: DateTime<Local>,
    }
    match read_json::<Verified>(&work.join(VERIFIED_FILE)) {
        Ok(Some(v)) => Local::now() - v.verified > Duration::days(FULL_VERIFY_DAYS),
        _ => true,
    }
}

/// Checks whether the file is already copied with the same content. Contents were hash-checked when copied,
/// so normally only the size is compared. If the original is newer than the copy (e.g. repaired) or `verify` is
/// true, the copy is re-hashed to find copies with the same size but different content.
fn is_copied(path: &Path, entry: &Entry, verify: bool) -> bool {
    let Ok(md) = fs::metadata(path) else {
        return false;
    };
    match &entry.source {
        Source::Object { size, path: from, hash } => {
            if md.len() != *size {
                return false;
            }
            let source_newer = fs::metadata(from)
                .and_then(|src| Ok(src.modified()? > md.modified()?))
                .unwrap_or(true);
            if verify || source_newer {
                return ObjectStore::hash_file(path).is_ok_and(|h| h == *hash);
            }
            true
        }
        Source::Bytes(bytes) => md.len() == bytes.len() as u64 && fs::read(path).is_ok_and(|b| b == *bytes),
    }
}

/// Copies under a temporary name, verifies against the original, then renames.
fn copy_entry(work: &Path, entry: &Entry) -> Result<()> {
    let path = work.join(&entry.rel);
    let parent = path.parent().context(crate::lang::pick("상위 폴더가 없습니다", "No parent folder"))?;
    fs::create_dir_all(parent).with_context(|| format!("mkdir {parent:?}"))?;
    let mut tmp = path.clone().into_os_string();
    tmp.push(TEMP);
    let tmp = PathBuf::from(tmp);
    let copied = (|| -> Result<()> {
        match &entry.source {
            Source::Bytes(bytes) => {
                let mut file = fs::File::create(&tmp).with_context(|| format!("create {tmp:?}"))?;
                file.write_all(bytes).with_context(|| format!("write {tmp:?}"))?;
                file.sync_all().with_context(|| format!("sync {tmp:?}"))?;
                drop(file);
                if fs::read(&tmp)? != *bytes {
                    bail!("{}", crate::tr!("복사본이 원본과 다릅니다", "The copy differs from the original"));
                }
            }
            Source::Object { path: from, hash, .. } => {
                fs::copy(from, &tmp).with_context(|| format!("copy {from:?}"))?;
                durable::sync_file(&tmp)?;
                if ObjectStore::hash_file(&tmp)? != *hash {
                    bail!("{}", crate::tr!("복사본이 원본과 다릅니다", "The copy differs from the original"));
                }
            }
        }
        fs::rename(&tmp, &path).with_context(|| format!("rename {tmp:?}"))
    })();
    if copied.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copied
}

/// Deletes files from the copy that are not in the original. Used only in full-copy mode.
fn remove_extra_files(work: &Path, entries: &[Entry]) -> Result<()> {
    let keep: BTreeSet<&Path> = entries.iter().map(|entry| entry.rel.as_path()).collect();
    for file in WalkDir::new(work).min_depth(1).contents_first(true) {
        let file = file?;
        let rel = file.path().strip_prefix(work)?;
        if file.file_type().is_file() && !keep.contains(rel) && rel != Path::new(COMPLETE_FILE) {
            fs::remove_file(file.path()).with_context(|| format!("remove {:?}", file.path()))?;
        } else if file.file_type().is_dir() {
            // Non-empty folders are not removed.
            let _ = fs::remove_dir(file.path());
        }
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// The final copy folder and the folder to copy into now. An interrupted copy folder is reused.
fn prepare(dest: &Path, mode: BackupMode) -> Result<(PathBuf, PathBuf)> {
    let base = dest.join(BACKUP_DIR);
    match mode {
        BackupMode::Incremental => {
            fs::create_dir_all(&base)?;
            // The copy is incomplete while being updated, so remove the completion record and rewrite it after copying.
            let _ = fs::remove_file(base.join(COMPLETE_FILE));
            Ok((base.clone(), base))
        }
        BackupMode::Replace => {
            // If interrupted during the swap, first restore the existing copy to its original name.
            let old = with_suffix(&base, OLD);
            if old.exists() {
                if base.join(COMPLETE_FILE).is_file() {
                    fs::remove_dir_all(&old).with_context(|| format!("remove {old:?}"))?;
                } else if base.exists() {
                    bail!("{}", crate::tr!(
                        "끝까지 복사됐는지 알 수 없는 사본과 이전 사본이 함께 있어 어느 쪽도 지우지 않았습니다. \
                         두 폴더를 확인해 하나를 다른 곳으로 옮긴 뒤 다시 실행하세요: {base:?}, {old:?}", "A copy that may not have finished and an earlier copy both exist, so neither was deleted. Check the two folders, move one elsewhere, and run again: {base:?}, {old:?}"
                    ));
                } else {
                    fs::rename(&old, &base).with_context(|| format!("rename {old:?}"))?;
                }
            }
            let work = with_suffix(&base, PARTIAL);
            fs::create_dir_all(&work)?;
            Ok((base, work))
        }
        BackupMode::Dated => {
            let partial = dated(dest)?
                .into_iter()
                .filter(|path| path.to_string_lossy().ends_with(PARTIAL))
                .max();
            let work = match partial {
                Some(work) => work,
                None => {
                    let name = format!("{BACKUP_DIR}_{}{PARTIAL}", Local::now().format("%Y%m%d_%H%M%S"));
                    dest.join(name)
                }
            };
            fs::create_dir_all(&work)?;
            let folder = PathBuf::from(work.to_string_lossy().trim_end_matches(PARTIAL));
            Ok((folder, work))
        }
    }
}

/// Dated copy folders (completed and in progress).
fn dated(dest: &Path) -> Result<Vec<PathBuf>> {
    let prefix = format!("{BACKUP_DIR}_");
    let mut found = Vec::new();
    for entry in fs::read_dir(dest)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.file_name().to_string_lossy().starts_with(&prefix) {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Renames the verified copy to its final name and deletes old copies if needed.
fn finish(dest: &Path, folder: &Path, work: &Path, settings: &BackupSettings) -> Result<Vec<PathBuf>> {
    match settings.mode {
        BackupMode::Incremental => Ok(Vec::new()),
        BackupMode::Replace => {
            let old = with_suffix(folder, OLD);
            if folder.exists() {
                fs::rename(folder, &old).with_context(|| format!("rename {folder:?}"))?;
            }
            if let Err(e) = fs::rename(work, folder) {
                let _ = fs::rename(&old, folder);
                return Err(e).with_context(|| format!("rename {work:?}"));
            }
            // Delete the previous copy only after the new copy's name is flushed to disk.
            if let Some(parent) = folder.parent() {
                durable::sync_dir(parent);
            }
            if old.exists() {
                fs::remove_dir_all(&old).with_context(|| crate::tr!("기존 사본을 지우지 못했습니다: {old:?}", "Could not delete the existing copy: {old:?}"))?;
            }
            Ok(Vec::new())
        }
        BackupMode::Dated => {
            fs::rename(work, folder).with_context(|| format!("rename {work:?}"))?;
            durable::sync_dir(dest);
            let mut done: Vec<_> = dated(dest)?
                .into_iter()
                .filter(|path| path.join(COMPLETE_FILE).is_file())
                .collect();
            let mut removed = Vec::new();
            if settings.keep > 0 {
                // Keep the copy just made. Names contain the date, so name order is time order.
                done.retain(|path| path != folder);
                let excess = (done.len() + 1).saturating_sub(settings.keep as usize);
                for old in done.into_iter().take(excess) {
                    fs::remove_dir_all(&old).with_context(|| crate::tr!("오래된 사본을 지우지 못했습니다: {old:?}", "Could not delete the old copy: {old:?}"))?;
                    removed.push(old);
                }
            }
            Ok(removed)
        }
    }
}

/// Current time used by tests and the UI. Sub-second precision is dropped.
pub fn now() -> NaiveDateTime {
    let now = Local::now().naive_local();
    now.with_second(0).and_then(|t| t.with_nanosecond(0)).unwrap_or(now)
}
