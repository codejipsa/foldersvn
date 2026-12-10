// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
#![windows_subsystem = "windows"]

use foldersvn::applock::LockSettings;
use foldersvn::assemble::{Archive, AssemblyOutcome, AssemblyPlan};
mod notify;

use foldersvn::autostart::{Autostart, HIDDEN_ARG};
use foldersvn::baseline::{BackupFile, BaselineOutcome, BaselinePlan};
use foldersvn::central::{
    self, CentralConfig, CentralProjectMeta, ProjectLink, ensure_central_initialized,
};
use foldersvn::cleanup::{DeleteOutcome, DeletePlan, StorageUsage};
use foldersvn::compare::{Comparison, changes_between};
use foldersvn::diff::{self, HunkKind};
use foldersvn::events::{Event, EventStatus, EventStore};
use foldersvn::lang;
use foldersvn::metadata::{Loaded, Snapshot, SnapshotStore};
use foldersvn::notes::{Mark, Note, NoteBody};
use foldersvn::progress::{self, Phase};
use foldersvn::registry::Registry;
use foldersvn::relocate::{self, ReconnectPlan};
use foldersvn::restore::PendingRestore;
use foldersvn::store_backup::{self as store_backup, BackupRecord, BackupSettings, BackupState, Decision};
use foldersvn::repo::{FOLDERSVN_DIR, Repo};
use foldersvn::watcher::{self, WatchEvent};
use chrono::{Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};

#[derive(Clone, Serialize)]
struct TaskProgress {
    id: u64,
    title: String,
    phase: &'static str,
    files: u64,
    total_files: u64,
    bytes: u64,
    total_bytes: u64,
    file: String,
    /// 사용자가 시작하지 않은 작업은 처음부터 작게 표시한다.
    background: bool,
}

/// `work` 의 진행 상황을 화면에 보낸다. 실패하거나 패닉이 나도 종료 이벤트를 보낸다.
fn with_progress<T>(app: &tauri::AppHandle, title: String, work: impl FnOnce() -> T) -> T {
    run_with_progress(app, title, false, work)
}

fn run_with_progress<T>(
    app: &tauri::AppHandle,
    title: String,
    background: bool,
    work: impl FnOnce() -> T,
) -> T {
    const INTERVAL: Duration = Duration::from_millis(100);
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    struct Finish(tauri::AppHandle, u64);
    impl Drop for Finish {
        fn drop(&mut self) {
            let _ = self.0.emit("task-finished", self.1);
        }
    }

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let _finish = Finish(app.clone(), id);
    let app = app.clone();
    let last = std::cell::Cell::new(None::<(Phase, Instant)>);
    let reporter = move |p: progress::Progress| {
        // 파일마다 이벤트를 보내면 화면이 느려지므로, 단계가 바뀌거나 끝날 때 외에는 간격을 둔다.
        let recent = last
            .get()
            .is_some_and(|(phase, at)| phase == p.phase && at.elapsed() < INTERVAL);
        // 단계의 끝은 파일 이름 없이 보고되므로 건너뛰지 않는다.
        if recent && !p.file.is_empty() {
            return;
        }
        last.set(Some((p.phase, Instant::now())));
        let phase = match p.phase {
            Phase::Count => "count",
            Phase::Check => "check",
            Phase::Scan => "scan",
            Phase::Mirror => "mirror",
            Phase::Verify => "verify",
            Phase::Restore => "restore",
            Phase::Assemble => "assemble",
            Phase::Clean => "clean",
            Phase::Move => "move",
            Phase::Backup => "backup",
            Phase::Tidy => "tidy",
        };
        let _ = app.emit(
            "task-progress",
            TaskProgress {
                id,
                title: title.clone(),
                phase,
                files: p.amount.files,
                total_files: p.amount.total_files,
                bytes: p.amount.bytes,
                total_bytes: p.amount.total_bytes,
                file: p.file,
                background,
            },
        );
    };
    progress::with_reporter(reporter, work)
}

fn task_title(project_path: &str, task: &str) -> String {
    format!("{} {task}", project_name_from_path(Path::new(project_path)))
}

fn d_day(from_today: &str, target: &str) -> Option<i64> {
    let a = NaiveDate::parse_from_str(from_today, "%Y-%m-%d").ok()?;
    let b = NaiveDate::parse_from_str(target, "%Y-%m-%d").ok()?;
    Some((b - a).num_days())
}

/// 빈 문자열 → None, 이외 "YYYY-MM-DD" 포맷 검증. 포맷 오류 시 Err.
fn normalize_date_input(s: Option<String>) -> Result<Option<String>, String> {
    match s {
        None => Ok(None),
        Some(v) => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
                    .map_err(|e| foldersvn::tr!("날짜 포맷 오류 (YYYY-MM-DD 기대): {e}", "Invalid date format (expected YYYY-MM-DD): {e}"))?;
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

#[derive(Debug, Serialize, Clone)]
struct ProjectInfo {
    path: String,
    name: String,
    folder_name: String,
    display_name: Option<String>,
    snapshot_count: usize,
    last_snapshot_time: Option<String>,
    pending_changes: Option<usize>,
    /// `.foldersvn-link` 는 있는데 대상 중앙 저장소에 해당 UUID 폴더가 없는 상태.
    /// (보관소를 교체한 뒤 새 보관소에 이 프로젝트가 없을 때 발생)
    #[serde(default)]
    link_missing: bool,
    /// 최초 확정 전이라 자동 백업이 꺼진 상태.
    awaiting_baseline: bool,
    /// 중간에 멈춘 롤백이 있어 이어서 하거나 롤백 전으로 되돌려야 하는 상태.
    restore_pending: bool,
    /// 앱을 켤 때 꺼져 있던 동안의 변경을 확인하는지.
    startup_check: bool,
}

/// display_name 이 설정되어 있으면 그 값, 아니면 folder_name.
fn project_display_name(repo: &Repo, folder_name: &str) -> String {
    repo.config
        .display_name
        .clone()
        .unwrap_or_else(|| folder_name.to_string())
}

#[derive(Debug, Serialize, Clone)]
struct SnapshotSummary {
    id: u64,
    timestamp: String,
    note: String,
    file_count: usize,
    parent: Option<u64>,
    created: usize,
    modified: usize,
    deleted: usize,
    /// 추가되거나 삭제된 폴더 수.
    folders: usize,
    /// 남아 있는 가장 오래된 정상 회차.
    is_base: bool,
    agent: Option<String>,
    cost_usd: Option<f64>,
    /// 회차 목록과 사본이 모두 손상된 원인. 값이 있으면 번호 외의 정보는 비어 있다.
    damaged: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
struct SnapshotDetail {
    id: u64,
    timestamp: String,
    note: String,
    parent: Option<u64>,
    created: Vec<String>,
    modified: Vec<String>,
    deleted: Vec<String>,
    all_files: Vec<FileEntry>,
}

#[derive(Debug, Serialize, Clone)]
struct FileEntry {
    path: String,
    hash: String,
}

// ────────────── 회차 요약 캐시 ──────────────

/// 변경 수.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    created: usize,
    modified: usize,
    deleted: usize,
    /// 추가되거나 삭제된 폴더 수.
    folders: usize,
}

impl Counts {
    fn of(changes: &foldersvn::metadata::FileChanges) -> Self {
        Self {
            created: changes.created.len(),
            modified: changes.modified.len(),
            deleted: changes.deleted.len(),
            folders: changes.folders_created.len() + changes.folders_deleted.len(),
        }
    }
}

/// 목록과 달력에 필요한 회차 정보. 파일 목록은 담지 않는다.
#[derive(Debug)]
struct SnapInfo {
    timestamp: chrono::DateTime<Local>,
    note: String,
    parent: Option<u64>,
    file_count: usize,
    /// 회차 파일에 저장된 변경 수(`parent` 와 비교한 값).
    counts: Counts,
    agent: Option<String>,
    cost_usd: Option<f64>,
}

impl SnapInfo {
    fn of(s: &Snapshot) -> Self {
        Self {
            timestamp: s.timestamp,
            note: s.note.clone(),
            parent: s.parent,
            file_count: s.files.len(),
            counts: Counts::of(&s.changes),
            agent: s.agent.clone(),
            cost_usd: s.cost_usd,
        }
    }
}

#[derive(Debug, Clone)]
enum SnapEntry {
    Valid(Arc<SnapInfo>),
    /// 본 파일과 사본이 모두 손상된 원인.
    Damaged(String),
    /// 파일이 잠겼거나 연결이 끊겨 지금은 읽지 못한 원인. 캐시에 넣지 않는다.
    Unreadable(String),
}

/// 회차 파일의 크기와 수정 시각.
type FileStamp = (u64, Option<std::time::SystemTime>);

/// 본 파일이 없으면 사본의 크기와 수정 시각.
fn snapshot_file_stamp(dir: &Path, id: u64) -> Option<FileStamp> {
    [format!("{id:08}.json"), format!("{id:08}.json.bak")]
        .iter()
        .find_map(|name| std::fs::metadata(dir.join(name)).ok())
        .map(|md| (md.len(), md.modified().ok()))
}

struct CachedSnap {
    stamp: FileStamp,
    entry: SnapEntry,
}

#[derive(Default)]
struct StoreSummaries {
    /// 캐시를 채울 때의 `BackupPolicy::objects_generation`. None 이면 캐시하지 않는다.
    generation: Option<u64>,
    snaps: BTreeMap<u64, CachedSnap>,
    /// 저장된 비교 대상 대신 남은 직전 회차와 비교한 변경 수. 키는 (회차, 비교한 회차).
    rebased: BTreeMap<(u64, u64), Counts>,
}

/// 회차 요약 캐시. 키는 회차 폴더. 회차 파일은 저장한 뒤 바뀌지 않으므로 번호와 파일 크기·수정
/// 시각이 같으면 다시 읽지 않는다. 회차를 지우거나 최초 확정으로 다시 쓰면 세대가 바뀌어 그
/// 폴더의 캐시를 모두 버린다.
struct SummaryCache {
    stores: Mutex<BTreeMap<PathBuf, StoreSummaries>>,
    /// 회차 파일을 실제로 읽은 횟수.
    parses: AtomicU64,
}

static SUMMARIES: SummaryCache = SummaryCache::new();

impl SummaryCache {
    const fn new() -> Self {
        Self {
            stores: Mutex::new(BTreeMap::new()),
            parses: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<PathBuf, StoreSummaries>> {
        self.stores.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 세대가 바뀌었으면 비우고, 없어진 회차를 뺀다.
    fn prune(&self, dir: &Path, generation: Option<u64>, ids: &[u64]) {
        let mut stores = self.lock();
        let cached = stores.entry(dir.to_path_buf()).or_default();
        if cached.generation != generation || generation.is_none() {
            *cached = StoreSummaries { generation, ..Default::default() };
            return;
        }
        let exists = |id: &u64| ids.binary_search(id).is_ok();
        cached.snaps.retain(|id, _| exists(id));
        cached.rebased.retain(|(id, base), _| exists(id) && exists(base));
    }

    fn entry(&self, dir: &Path, store: &SnapshotStore, generation: Option<u64>, id: u64) -> SnapEntry {
        // 읽기 전에 시각을 잰다. 그 사이 파일이 바뀌면 다음에 시각이 달라 다시 읽는다.
        let stamp = snapshot_file_stamp(dir, id);
        if generation.is_some()
            && let Some(stamp) = stamp
            && let Some(cached) = self.lock().get(dir)
            && cached.generation == generation
            && let Some(hit) = cached.snaps.get(&id)
            && hit.stamp == stamp
        {
            return hit.entry.clone();
        }
        self.parses.fetch_add(1, Ordering::Relaxed);
        let entry = match store.try_load(id) {
            Ok(Loaded::Valid(snap)) => SnapEntry::Valid(Arc::new(SnapInfo::of(&snap))),
            Ok(Loaded::Damaged(reason)) => SnapEntry::Damaged(reason),
            Err(e) => SnapEntry::Unreadable(format!("{e:#}")),
        };
        if generation.is_some()
            && let Some(stamp) = stamp
            && !matches!(entry, SnapEntry::Unreadable(_))
        {
            let mut stores = self.lock();
            let cached = stores.entry(dir.to_path_buf()).or_default();
            if cached.generation == generation {
                cached.snaps.insert(id, CachedSnap { stamp, entry: entry.clone() });
                cached.rebased.retain(|(a, b), _| *a != id && *b != id);
            }
        }
        entry
    }

    /// 모든 회차를 번호순으로.
    fn entries(
        &self,
        dir: &Path,
        store: &SnapshotStore,
        generation: Option<u64>,
    ) -> anyhow::Result<Vec<(u64, SnapEntry)>> {
        let ids = store.list()?;
        self.prune(dir, generation, &ids);
        Ok(ids.iter().map(|&id| (id, self.entry(dir, store, generation, id))).collect())
    }

    /// 회차 수와 손상되지 않은 가장 최근 회차. 최근 회차부터 필요한 만큼만 읽는다.
    fn latest(
        &self,
        dir: &Path,
        store: &SnapshotStore,
        generation: Option<u64>,
    ) -> anyhow::Result<(usize, Option<Arc<SnapInfo>>)> {
        let ids = store.list()?;
        self.prune(dir, generation, &ids);
        for &id in ids.iter().rev() {
            match self.entry(dir, store, generation, id) {
                SnapEntry::Valid(info) => return Ok((ids.len(), Some(info))),
                SnapEntry::Damaged(_) => {}
                SnapEntry::Unreadable(e) => anyhow::bail!(e),
            }
        }
        Ok((ids.len(), None))
    }

    /// `id` 를 `base` 와 비교한 변경 수. 두 회차의 파일 목록을 모두 읽어야 하므로 결과를 보관한다.
    fn rebased(
        &self,
        dir: &Path,
        store: &SnapshotStore,
        generation: Option<u64>,
        id: u64,
        base: u64,
    ) -> anyhow::Result<Counts> {
        if generation.is_some()
            && let Some(cached) = self.lock().get(dir)
            && cached.generation == generation
            && let Some(counts) = cached.rebased.get(&(id, base))
        {
            return Ok(*counts);
        }
        self.parses.fetch_add(2, Ordering::Relaxed);
        let snap = store.load(id)?;
        let previous = store.load(base)?;
        let counts = Counts::of(&changes_between(Some(&previous), &snap));
        if generation.is_some() {
            let mut stores = self.lock();
            let cached = stores.entry(dir.to_path_buf()).or_default();
            if cached.generation == generation {
                cached.rebased.insert((id, base), counts);
            }
        }
        Ok(counts)
    }

    /// `keep` 에 없는 회차 폴더의 캐시를 버린다.
    fn retain_dirs(&self, keep: &BTreeSet<PathBuf>) {
        self.lock().retain(|dir, _| keep.contains(dir));
    }
}

/// 2026-12-03: 회차 `id` 에서 바뀐 파일 수. 저장한 직후 알림에 쓰며, 읽은 결과는 회차 목록 캐시에 남는다.
fn changed_files(repo: &Repo, id: u64) -> Option<usize> {
    let (dir, generation) = summary_source(repo);
    match SUMMARIES.entry(&dir, &repo.snapshots, generation, id) {
        SnapEntry::Valid(info) => Some(info.counts.created + info.counts.modified + info.counts.deleted),
        _ => None,
    }
}

/// 저장소의 회차 폴더와 캐시 세대. 설정을 읽지 못하면 캐시하지 않는다.
fn summary_source(repo: &Repo) -> (PathBuf, Option<u64>) {
    (
        repo.storage_root().join("snapshots"),
        repo.policy().ok().map(|p| p.objects_generation),
    )
}

/// 저장소의 모든 회차 요약. 같은 회차는 다시 읽지 않는다.
fn repo_snapshot_entries(repo: &Repo) -> anyhow::Result<Vec<(u64, SnapEntry)>> {
    let (dir, generation) = summary_source(repo);
    SUMMARIES.entries(&dir, &repo.snapshots, generation)
}

/// 손상되지 않은 회차만.
fn valid_snapshots(repo: &Repo) -> Vec<(u64, Arc<SnapInfo>)> {
    repo_snapshot_entries(repo)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(id, entry)| match entry {
            SnapEntry::Valid(info) => Some((id, info)),
            _ => None,
        })
        .collect()
}

fn damaged_summary(id: u64, reason: String) -> SnapshotSummary {
    SnapshotSummary {
        id,
        timestamp: String::new(),
        note: String::new(),
        file_count: 0,
        parent: None,
        created: 0,
        modified: 0,
        deleted: 0,
        folders: 0,
        is_base: false,
        agent: None,
        cost_usd: None,
        damaged: Some(reason),
    }
}

/// 최신순 회차 목록. 손상된 회차가 있어도 나머지를 보여준다. 비교하던 회차가 삭제됐거나
/// 손상됐으면 저장된 변경 수 대신 `rebase(회차, 남은 직전 회차)` 로 다시 센다.
fn summarize_entries(
    entries: Vec<(u64, SnapEntry)>,
    mut rebase: impl FnMut(u64, u64) -> anyhow::Result<Counts>,
) -> anyhow::Result<Vec<SnapshotSummary>> {
    let mut out = Vec::with_capacity(entries.len());
    let mut previous: Option<u64> = None;
    for (id, entry) in entries {
        out.push(match entry {
            SnapEntry::Valid(info) => {
                let counts = match previous {
                    Some(prev) if info.parent != Some(prev) => rebase(id, prev)?,
                    _ => info.counts,
                };
                let summary = SnapshotSummary {
                    id,
                    timestamp: info.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
                    note: info.note.clone(),
                    file_count: info.file_count,
                    parent: info.parent,
                    created: counts.created,
                    modified: counts.modified,
                    deleted: counts.deleted,
                    folders: counts.folders,
                    is_base: previous.is_none(),
                    agent: info.agent.clone(),
                    cost_usd: info.cost_usd,
                    damaged: None,
                };
                previous = Some(id);
                summary
            }
            SnapEntry::Damaged(reason) => damaged_summary(id, reason),
            SnapEntry::Unreadable(e) => anyhow::bail!(e),
        });
    }
    out.reverse();
    Ok(out)
}

/// 저장소의 회차 목록. 요약 캐시를 쓴다.
fn summarize_repo(repo: &Repo) -> anyhow::Result<Vec<SnapshotSummary>> {
    let (dir, generation) = summary_source(repo);
    let entries = SUMMARIES.entries(&dir, &repo.snapshots, generation)?;
    summarize_entries(entries, |id, base| {
        SUMMARIES.rebased(&dir, &repo.snapshots, generation, id, base)
    })
}

/// 캐시 없이 회차 목록을 만든다. 회차 폴더 위치를 알 수 없는 저장소에 쓴다.
fn summarize_snapshots(store: &SnapshotStore) -> anyhow::Result<Vec<SnapshotSummary>> {
    let mut entries = Vec::new();
    for id in store.list()? {
        entries.push((
            id,
            match store.try_load(id)? {
                Loaded::Valid(snap) => SnapEntry::Valid(Arc::new(SnapInfo::of(&snap))),
                Loaded::Damaged(reason) => SnapEntry::Damaged(reason),
            },
        ));
    }
    summarize_entries(entries, |id, base| {
        Ok(Counts::of(&changes_between(Some(&store.load(base)?), &store.load(id)?)))
    })
}

/// `dirs` 에 이 프로젝트의 회차 폴더를 넣는다.
fn project_info(path: &PathBuf, dirs: &mut BTreeSet<PathBuf>) -> anyhow::Result<ProjectInfo> {
    let folder_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string();
    let path_s = path.display().to_string();

    let has_legacy = path.join(FOLDERSVN_DIR).exists();
    let has_link = ProjectLink::path_in(path).exists();

    // 중앙 모드인데 대상 폴더가 없으면 "끊김"
    if has_link {
        if let Ok(Some(link)) = ProjectLink::load(path) {
            let storage = central::project_dir(&link.central_root, &link.project_id);
            if !central::storage_exists(&storage) {
                return Ok(ProjectInfo {
                    path: path_s,
                    name: folder_name.clone(),
                    folder_name,
                    display_name: None,
                    snapshot_count: 0,
                    last_snapshot_time: None,
                    pending_changes: None,
                    link_missing: true,
                    awaiting_baseline: false,
                    restore_pending: false,
                    startup_check: true,
                });
            }
        }
    }

    if !has_legacy && !has_link {
        return Ok(ProjectInfo {
            path: path_s,
            name: folder_name.clone(),
            folder_name,
            display_name: None,
            snapshot_count: 0,
            last_snapshot_time: None,
            pending_changes: None,
            link_missing: false,
            awaiting_baseline: false,
            restore_pending: false,
            startup_check: true,
        });
    }
    let repo = match Repo::open(path) {
        Ok(r) => r,
        Err(_) => {
            return Ok(ProjectInfo {
                path: path_s,
                name: folder_name.clone(),
                folder_name,
                display_name: None,
                snapshot_count: 0,
                last_snapshot_time: None,
                pending_changes: None,
                link_missing: false,
                awaiting_baseline: false,
                restore_pending: false,
                startup_check: true,
            });
        }
    };
    let (dir, generation) = summary_source(&repo);
    dirs.insert(dir.clone());
    let (count, latest) = SUMMARIES.latest(&dir, &repo.snapshots, generation)?;
    let last_time = latest.map(|info| info.timestamp.format("%Y-%m-%d %H:%M:%S").to_string());
    let display_name = repo.config.display_name.clone();
    let name = display_name.clone().unwrap_or_else(|| folder_name.clone());
    Ok(ProjectInfo {
        path: path_s,
        name,
        folder_name,
        display_name,
        snapshot_count: count,
        last_snapshot_time: last_time,
        // 파일을 모두 읽어야 하므로 목록을 먼저 보여주고 `get_pending_changes` 로 따로 센다.
        pending_changes: None,
        link_missing: false,
        // 설정을 읽지 못하면 백업이 실패하므로 백업 실패로 표시된다.
        awaiting_baseline: repo.policy().is_ok_and(|p| p.awaiting_baseline),
        // 기록을 읽지 못해도 롤백을 막으므로 멈춘 것으로 표시한다.
        restore_pending: !matches!(PendingRestore::load(repo.storage_root()), Ok(None)),
        startup_check: repo.policy().map_or(true, |p| !p.skip_startup_check),
    })
}

/// 최신 회차 이후 달라진 파일과 폴더 수. 처음 셀 때는 파일을 모두 읽으므로 `first` 면 작게 진행
/// 상황을 표시한다. 그다음부터는 바뀐 파일만 읽어 빠르므로 표시하지 않는다.
#[tauri::command(async)]
fn get_pending_changes(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    first: bool,
) -> Result<usize, String> {
    // 세는 동안 확인 기록(status_cache)을 저장소에 쓴다.
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path)
        .map_err(|e| foldersvn::tr!("저장소를 열지 못해 변경 사항을 확인하지 못했습니다.\n{e:#}", "Could not open the repository, so changes were not checked.\n{e:#}"))?;
    let count = || repo.pending_change_count();
    let result = if first {
        run_with_progress(&app, task_title(&project_path, lang::pick("변경 사항 확인", "Check changes")), true, count)
    } else {
        count()
    };
    result.map_err(|e| foldersvn::tr!("변경 사항을 확인하지 못했습니다.\n{e:#}", "Could not check changes.\n{e:#}"))
}

#[tauri::command(async)]
fn list_projects() -> Result<Vec<ProjectInfo>, String> {
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let mut infos = Vec::new();
    let mut dirs = BTreeSet::new();
    for p in &reg.projects {
        let info = project_info(p, &mut dirs).unwrap_or_else(|_| {
            let folder_name: String = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("?")
                .into();
            ProjectInfo {
                path: p.display().to_string(),
                name: folder_name.clone(),
                folder_name,
                display_name: None,
                snapshot_count: 0,
                last_snapshot_time: None,
                pending_changes: None,
                link_missing: false,
                awaiting_baseline: false,
                restore_pending: false,
                startup_check: true,
            }
        });
        infos.push(info);
    }
    // 등록 해제했거나 저장소를 바꾼 프로젝트의 회차 요약은 버린다.
    SUMMARIES.retain_dirs(&dirs);
    Ok(infos)
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.dialog().file().pick_folder(move |picked| {
        let s = picked.and_then(|p| p.into_path().ok()).map(|p| p.display().to_string());
        let _ = tx.send(s);
    });
    rx.await.ok().flatten()
}

/// 2026-12-10: 등록하려는 폴더가 예전에 쓰던 보관소 이력.
#[derive(Serialize)]
struct PreviousHistory {
    id: String,
    name: String,
    created_at: String,
    snapshots: usize,
    last_time: Option<String>,
}

/// 2026-12-10: 연결 파일 없이 다시 등록하는 폴더에 이어갈 수 있는 보관소 이력을 찾는다.
#[tauri::command(async)]
fn find_previous_history(path: String) -> Result<Vec<PreviousHistory>, String> {
    let canon = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;
    if canon.join(FOLDERSVN_DIR).exists() || ProjectLink::path_in(&canon).exists() {
        return Ok(Vec::new());
    }
    let Some(root) = configured_root()? else {
        return Ok(Vec::new());
    };
    let registered = Registry::load().map_err(|e| e.to_string())?.projects;
    if registered.contains(&canon) {
        return Ok(Vec::new());
    }
    let found = central::previous_histories(&canon, &root, &registered).map_err(|e| format!("{e:#}"))?;
    Ok(found
        .into_iter()
        .map(|meta| {
            let store = SnapshotStore::new(central::project_dir(&root, &meta.id).join("snapshots"));
            let snapshots = store.list().map(|ids| ids.len()).unwrap_or(0);
            let last_time = store
                .latest()
                .ok()
                .flatten()
                .map(|snap| snap.timestamp.format("%Y-%m-%d %H:%M").to_string());
            PreviousHistory {
                id: meta.id,
                name: meta.display_name,
                created_at: meta.created_at.format("%Y-%m-%d %H:%M").to_string(),
                snapshots,
                last_time,
            }
        })
        .collect())
}

#[tauri::command(async)]
fn register_project(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    path: String,
    continue_id: Option<String>,
) -> Result<ProjectInfo, String> {
    let _task = watchers.begin_task()?;
    let canon = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;

    // 보관소가 프로젝트 안에 있으면 스냅샷이 보관소까지 저장하고, 그 변경이 다시 감지된다.
    // 명령줄 등록과 같은 검사를 쓴다.
    foldersvn::central::check_project_location(&canon).map_err(|e| format!("{e:#}"))?;

    // 중앙 저장소가 지정되어 있고 이 폴더가 아직 초기화 전이면 중앙 모드로 신규 생성.
    let has_legacy = canon.join(FOLDERSVN_DIR).exists();
    let has_link = ProjectLink::path_in(&canon).exists();
    let continuing = continue_id.is_some();
    if let (false, false, Some(id)) = (has_legacy, has_link, continue_id) {
        // 2026-12-10: 고른 이력이 지금도 이어갈 수 있는 후보인지 다시 확인한 뒤 연결 파일만 만든다.
        let root = configured_root()?.ok_or_else(|| lang::pick("보관소가 정해져 있지 않습니다.", "No storage folder is set.").to_string())?;
        let registered = Registry::load().map_err(|e| e.to_string())?.projects;
        let found = central::previous_histories(&canon, &root, &registered).map_err(|e| format!("{e:#}"))?;
        if !found.iter().any(|meta| meta.id == id) {
            return Err(lang::pick("이어갈 이력을 찾지 못했습니다. 다시 시도하세요.", "The history to continue was not found. Try again.").into());
        }
        ProjectLink { project_id: id, central_root: root }
            .save(&canon)
            .map_err(|e| format!("{e:#}"))?;
    } else if !has_legacy && !has_link {
        match configured_root()? {
            Some(root) => {
                let display = canon
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("untitled");
                Repo::init_central(&canon, &root, display)
            }
            None => Repo::init(&canon),
        }
        .and_then(|repo| repo.begin_baseline())
        .map_err(|e| format!("{e:#}"))?;
    }

    let mut reg = Registry::load().map_err(|e| e.to_string())?;
    reg.add(&canon).map_err(|e| e.to_string())?;

    // 등록 시 첫 스냅샷 자동 생성 (파일이 있으면)
    let first = Repo::open(&canon).and_then(|repo| {
        with_progress(&app, task_title(&path, lang::pick("첫 스냅샷", "First snapshot")), || {
            repo.create_auto_snapshot(if continuing { "다시 등록 스냅샷" } else { "초기 등록 스냅샷" })
        })
    });
    watchers.sync(&app);
    watchers.report_backup(&app, &canon, &first);

    project_info(&canon, &mut BTreeSet::new()).map_err(|e| e.to_string())
}

/// 백업 데이터까지 지울 때 보여줄 내용: 용량, 회차 수, 중요 표시.
#[tauri::command(async)]
fn get_removal_info(path: String) -> Result<foldersvn::remove::RemovalPlan, String> {
    foldersvn::remove::plan_removal(Path::new(&path)).map_err(|e| format!("{e:#}"))
}

/// `delete_data` 가 true 면 백업 데이터와 연결 파일도 지운다. 지우지 못하면 등록을 되살린다.
#[tauri::command(async)]
fn unregister_project(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    path: String,
    delete_data: Option<bool>,
) -> Result<Option<foldersvn::remove::RemovalOutcome>, String> {
    let _task = watchers.begin_task()?;
    if !delete_data.unwrap_or(false) {
        let mut reg = Registry::load().map_err(|e| e.to_string())?;
        let removed = reg.remove(&path).map_err(|e| format!("{e:#}"))?;
        if !removed {
            return Err(foldersvn::tr!("등록된 프로젝트에서 찾을 수 없습니다: {path}", "Not found among registered projects: {path}"));
        }
        watchers.sync(&app);
        return Ok(None);
    }
    // 진행 중인 스냅샷·복원이 끝난 뒤 지운다. 지울 위치는 화면에서 받지 않고 여기서 다시 계산한다.
    let operations = watchers.lock_operations(&app)?;
    let plan = foldersvn::remove::plan_removal(Path::new(&path)).map_err(|e| format!("{e:#}"))?;
    let mut reg = Registry::load().map_err(|e| e.to_string())?;
    reg.remove(&path).map_err(|e| format!("{e:#}"))?;
    watchers.sync(&app);
    let title = task_title(&path, lang::pick("백업 데이터 삭제", "Delete backup data"));
    match with_progress(&app, title, || foldersvn::remove::remove_storage(&plan)) {
        Ok(outcome) => {
            // 프로젝트에 붙인 색도 지운다. 같은 폴더를 다시 등록하면 새로 고른다.
            let mut colors = load_project_colors();
            let before = colors.len();
            colors.retain(|key, _| key != &path && Path::new(key) != plan.project_root);
            if colors.len() != before {
                let _ = save_project_colors(&colors);
            }
            // 2026-12-04: 단계 표시도 같이 지운다.
            let mut stages = load_project_stages();
            let before = stages.len();
            stages.retain(|key, _| key != &path && Path::new(key) != plan.project_root);
            if stages.len() != before {
                let _ = save_project_stages(&stages);
            }
            Ok(Some(outcome))
        }
        Err(e) => {
            if let Ok(mut reg) = Registry::load() {
                let _ = reg.add(&plan.project_root);
            }
            drop(operations);
            watchers.sync(&app);
            Err(format!("{e:#}"))
        }
    }
}

// ────────────── 2026-12-03: 원본소스 이관 ──────────────

/// 2026-12-03: 중단된 이관을 시작할 때 마무리하기 위한 기록 위치.
fn source_move_journal() -> anyhow::Result<PathBuf> {
    Ok(CentralConfig::appdata_dir()?.join("source_move.json"))
}

/// 2026-12-03: 결과는 윈도우 알림으로 알린다. 창이 뜨기 전이라 화면으로 보낼 곳이 없다.
fn recover_source_move() {
    let Ok(journal) = source_move_journal() else { return };
    if !journal.exists() {
        return;
    }
    let registry = Registry::load();
    let result = match &registry {
        Ok(reg) => foldersvn::source_move::recover(&journal, |dest| reg.contains(dest)),
        Err(e) => Err(anyhow::anyhow!(foldersvn::tr!("등록 목록을 읽지 못했습니다: {e:#}", "Could not read the registered list: {e:#}"))),
    };
    match result {
        Ok(Some(message)) => notify::show(lang::pick("원본소스 이관", "Move source folder"), &message),
        Ok(None) => {}
        Err(e) => notify::show(lang::pick("원본소스 이관 정리 실패", "Move source folder cleanup failed"), &format!("{e:#}")),
    }
}

/// 2026-12-03: 옮길 위치는 `dest_parent` 아래 같은 폴더 이름이다. 확인 창에 보여줄 내용만 계산한다.
#[tauri::command(async)]
fn plan_source_move(path: String, dest_parent: String) -> Result<foldersvn::source_move::SourceMovePlan, String> {
    let registered = Registry::load().map_err(|e| format!("{e:#}"))?.projects;
    let central_root = CentralConfig::load().map_err(|e| format!("{e:#}"))?.central_root;
    foldersvn::source_move::plan(Path::new(&path), Path::new(&dest_parent), &registered, central_root.as_deref())
        .map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
struct SourceMoveResult {
    path: String,
    /// 2026-12-03: 지우지 못한 옛 폴더. 다음에 켤 때 다시 지운다.
    leftover: Option<String>,
    warnings: Vec<String>,
}

/// 2026-12-03: 원본 폴더를 옮기고 등록 목록·보관소 메타·프로젝트 색을 새 경로로 바꾼다. 회차와 메모는 그대로 이어진다.
/// 옮길 위치는 화면에서 받은 계획을 쓰지 않고 다시 계산한다.
#[tauri::command(async)]
fn move_project_source(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    path: String,
    dest_parent: String,
) -> Result<SourceMoveResult, String> {
    let _task = watchers.begin_task()?;
    let operations = watchers.lock_operations(&app)?;
    let registered = Registry::load().map_err(|e| format!("{e:#}"))?.projects;
    let central_root = CentralConfig::load().map_err(|e| format!("{e:#}"))?.central_root;
    let plan = foldersvn::source_move::plan(Path::new(&path), Path::new(&dest_parent), &registered, central_root.as_deref())
        .map_err(|e| format!("{e:#}"))?;
    let journal = source_move_journal().map_err(|e| format!("{e:#}"))?;

    // 2026-12-03: 감시 중인 폴더는 윈도우에서 이름을 바꿀 수 없으므로 감시를 먼저 멈춘다.
    watchers.stop_watching(&plan.src);
    let src = plan.src.clone();
    let result = with_progress(&app, task_title(&path, lang::pick("원본소스 이관", "Move source folder")), || {
        foldersvn::source_move::execute(&plan, &journal, false, |dest| {
            let mut reg = Registry::load()?;
            reg.replace(&src, dest)
        })
    });
    drop(operations);
    watchers.sync(&app);
    let outcome = result.map_err(|e| format!("{e:#}"))?;

    let mut warnings = Vec::new();
    // 2026-12-03: 보관소 메타의 원래 경로는 보관소 이동·재연결에서 연결 파일을 찾을 때 쓴다.
    let meta = ProjectLink::load(&plan.dest).and_then(|link| match link {
        Some(link) => {
            let mut meta = CentralProjectMeta::load(&link.central_root, &link.project_id)?;
            meta.source_path = plan.dest.clone();
            meta.save(&link.central_root)
        }
        None => Ok(()),
    });
    if let Err(e) = meta {
        warnings.push(foldersvn::tr!("보관소에 새 경로를 기록하지 못했습니다: {e:#}", "Could not record the new path in storage: {e:#}"));
    }
    let mut colors = load_project_colors();
    if let Some(color) = colors.remove(&plan.src.display().to_string()) {
        colors.insert(plan.dest.display().to_string(), color);
        if let Err(e) = save_project_colors(&colors) {
            warnings.push(foldersvn::tr!("프로젝트 색을 옮기지 못했습니다: {e:#}", "Could not move the project color: {e:#}"));
        }
    }
    let mut stages = load_project_stages();
    if let Some(stage) = stages.remove(&plan.src.display().to_string()) {
        stages.insert(plan.dest.display().to_string(), stage);
        if let Err(e) = save_project_stages(&stages) {
            warnings.push(foldersvn::tr!("프로젝트 단계를 옮기지 못했습니다: {e:#}", "Could not move the project stage: {e:#}"));
        }
    }
    let _ = app.emit("backup-status-changed", ());
    Ok(SourceMoveResult {
        path: plan.dest.display().to_string(),
        leftover: outcome.leftover.map(|p| p.display().to_string()),
        warnings,
    })
}

#[tauri::command(async)]
fn list_snapshots(project_path: String) -> Result<Vec<SnapshotSummary>, String> {
    Repo::open(&project_path)
        .and_then(|repo| summarize_repo(&repo))
        .map_err(|e| format!("{e:#}"))
}

/// `base_id` 가 없으면 손상되지 않은 직전 회차와 비교한다.
#[tauri::command(async)]
fn compare_snapshots(
    project_path: String,
    snapshot_id: u64,
    base_id: Option<u64>,
) -> Result<Comparison, String> {
    Repo::open(&project_path)
        .and_then(|repo| repo.compare_snapshots(snapshot_id, base_id))
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn get_snapshot_detail(
    project_path: String,
    snapshot_id: u64,
) -> Result<SnapshotDetail, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let s = repo.snapshots.load(snapshot_id).map_err(|e| e.to_string())?;
    let all_files = s
        .files
        .iter()
        .map(|(path, hash)| FileEntry {
            path: path.clone(),
            hash: hash[..12.min(hash.len())].to_string(),
        })
        .collect();
    Ok(SnapshotDetail {
        id: s.id,
        timestamp: s.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
        note: s.note.clone(),
        parent: s.parent,
        created: s.changes.created.clone(),
        modified: s.changes.modified.clone(),
        deleted: s.changes.deleted.clone(),
        all_files,
    })
}

#[tauri::command(async)]
fn create_manual_snapshot(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    note: String,
) -> Result<Option<u64>, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let policy = repo.policy().map_err(|e| format!("{e:#}"))?;
    let has_first = repo.snapshots.latest().map_err(|e| format!("{e:#}"))?.is_some();
    if policy.awaiting_baseline && has_first {
        return Err(lang::pick("최초 확정한 뒤 만들 수 있습니다.", "Available after the baseline is confirmed.").into());
    }
    let n = if note.trim().is_empty() {
        "수동 스냅샷".to_string()
    } else {
        note
    };
    let result = with_progress(&app, task_title(&project_path, lang::pick("수동 스냅샷", "Manual snapshot")), || {
        repo.create_snapshot_if_changed(&n)
    });
    watchers.report_backup(&app, Path::new(&project_path), &result);
    result.map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
struct BackupScope {
    awaiting_baseline: bool,
    excluded: Vec<String>,
    files: Vec<BackupFile>,
}

#[tauri::command(async)]
fn get_backup_scope(app: tauri::AppHandle, project_path: String) -> Result<BackupScope, String> {
    let load = || -> anyhow::Result<BackupScope> {
        let repo = Repo::open(&project_path)?;
        let policy = repo.policy()?;
        Ok(BackupScope {
            awaiting_baseline: policy.awaiting_baseline,
            excluded: policy.excluded.into_iter().collect(),
            files: repo.list_backup_files()?,
        })
    };
    with_progress(&app, task_title(&project_path, lang::pick("파일 목록", "File list")), load)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn plan_baseline(project_path: String, excluded: Vec<String>) -> Result<BaselinePlan, String> {
    Repo::open(&project_path)
        .and_then(|repo| repo.plan_baseline(&excluded))
        .map_err(|e| format!("{e:#}"))
}

/// 화면에서 확인한 `plan` 과 실행 직전의 상태가 다르면 코어에서 거부한다.
#[tauri::command(async)]
fn confirm_baseline(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    plan: BaselinePlan,
    discard_missing: bool,
) -> Result<BaselineOutcome, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    let outcome = with_progress(&app, task_title(&project_path, lang::pick("최초 확정", "Confirm baseline")), || {
        repo.confirm_baseline(&plan, discard_missing)
    })
    .map_err(|e| format!("{e:#}"))?;
    // 첫 스냅샷 이후의 변경을 바로 저장한다.
    watchers.request_check(Path::new(&project_path));
    Ok(outcome)
}

#[tauri::command(async)]
fn set_excluded(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    excluded: Vec<String>,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    refuse_pending_restore(&repo)?;
    repo.set_excluded(&excluded).map_err(|e| format!("{e:#}"))?;
    watchers.request_check(Path::new(&project_path));
    Ok(())
}

fn restore_pending_message() -> &'static str {
    lang::pick(
        "중간에 멈춘 롤백이 있습니다. 이어서 롤백하거나 롤백 전으로 되돌린 뒤 다시 시도하세요.",
        "A rollback stopped partway. Resume it or revert to before the rollback, then try again.",
    )
}

/// 멈춘 롤백이 있으면 거부한다. 기록을 읽지 못하면 상태를 알 수 없으므로 그 오류를 반환한다.
fn refuse_pending_restore(repo: &Repo) -> Result<(), String> {
    match PendingRestore::load(repo.storage_root()) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(restore_pending_message().into()),
        Err(e) => Err(format!("{e:#}")),
    }
}

// ────────────── 메모 · 중요 표시 ──────────────

#[derive(Serialize)]
struct Annotations {
    notes: Vec<Note>,
    marks: Vec<Mark>,
    snapshots: BTreeMap<u64, NoteBody>,
    author: String,
}

#[tauri::command(async)]
fn get_annotations(project_path: String) -> Result<Annotations, String> {
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    let load = || -> anyhow::Result<Annotations> {
        Ok(Annotations {
            notes: repo.list_notes()?,
            marks: repo.list_marks()?,
            snapshots: repo.snapshot_notes()?,
            author: foldersvn::notes::current_author(),
        })
    };
    load().map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn set_note(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    path: String,
    is_folder: bool,
    shared: bool,
    text: String,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    Repo::open(&project_path)
        .and_then(|repo| repo.set_note(&path, is_folder, shared, &text))
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn set_mark(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    path: String,
    is_folder: bool,
    marked: bool,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    Repo::open(&project_path)
        .and_then(|repo| repo.set_mark(&path, is_folder, marked))
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn set_snapshot_note(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    snapshot_id: u64,
    text: String,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    Repo::open(&project_path)
        .and_then(|repo| repo.set_snapshot_note(snapshot_id, &text))
        .map_err(|e| format!("{e:#}"))
}

/// 앞으로 백업에서 뺀다. 이미 저장된 회차와 원본은 바꾸지 않는다.
#[tauri::command(async)]
fn add_exclusion(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    path: String,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    refuse_pending_restore(&repo)?;
    let add = || -> anyhow::Result<()> {
        // 이 경로 안에 둔 예외와 제외는 없애 경로 전체를 뺀다.
        let key = path.replace('\\', "/").to_lowercase();
        let mut excluded: Vec<String> = repo
            .policy()?
            .excluded
            .into_iter()
            .filter(|rule| {
                let rule = rule.trim_start_matches(foldersvn::policy::INCLUDE_PREFIX).to_lowercase();
                rule != key && !rule.starts_with(&format!("{key}/"))
            })
            .collect();
        excluded.push(path.clone());
        repo.set_excluded(&excluded)
    };
    add().map_err(|e| format!("{e:#}"))?;
    watchers.request_check(Path::new(&project_path));
    Ok(())
}

// ────────────── 앱 잠금 ──────────────

/// 잘못 입력해도 기다리지 않고 다시 입력할 수 있는 횟수.
const LOCK_FREE_TRIES: u32 = 5;

struct AppLock {
    locked: AtomicBool,
    /// 연속으로 틀린 횟수와 다시 입력할 수 있는 시각. 짧게만 잡으므로 상태 조회가 기다리지 않는다.
    failures: Mutex<(u32, Option<Instant>)>,
    /// 번호 확인을 한 번에 하나만 한다. 대기 확인, 번호 확인, 횟수 증가를 이 잠금 안에서 하므로
    /// 동시에 보낸 입력이 대기 시간을 건너뛸 수 없다.
    attempt: Mutex<()>,
}

impl AppLock {
    fn new() -> Self {
        // 잠금 설정을 읽지 못하면 잠근 채로 시작해 원인을 알린다.
        let locked = lock_dir()
            .and_then(|dir| LockSettings::load(&dir))
            .map_or(true, |s| s.enabled);
        Self {
            locked: AtomicBool::new(locked),
            failures: Mutex::new((0, None)),
            attempt: Mutex::new(()),
        }
    }

    fn lock(&self, app: &tauri::AppHandle) {
        let enabled = lock_dir()
            .and_then(|dir| LockSettings::load(&dir))
            .map_or(true, |s| s.enabled);
        if enabled && !self.locked.swap(true, Ordering::SeqCst) {
            let _ = app.emit("app-locked", ());
        }
    }
}

fn lock_dir() -> anyhow::Result<PathBuf> {
    CentralConfig::appdata_dir()
}

#[derive(Serialize)]
struct LockStatus {
    enabled: bool,
    has_pin: bool,
    idle_minutes: u32,
    locked: bool,
    /// 다시 입력하기까지 남은 초.
    wait_seconds: u64,
    /// 잠금 설정 파일 위치. 번호를 잊었을 때 안내한다.
    file: String,
}

#[tauri::command(async)]
fn lock_status(state: tauri::State<'_, AppLock>) -> Result<LockStatus, String> {
    let dir = lock_dir().map_err(|e| format!("{e:#}"))?;
    let settings = LockSettings::load(&dir).map_err(|e| format!("{e:#}"))?;
    let wait = state
        .failures
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .1
        .map_or(0, |until| until.saturating_duration_since(Instant::now()).as_secs());
    Ok(LockStatus {
        enabled: settings.enabled,
        has_pin: settings.has_pin(),
        idle_minutes: settings.idle_minutes,
        locked: settings.enabled && state.locked.load(Ordering::SeqCst),
        wait_seconds: wait,
        file: LockSettings::path_in(&dir).display().to_string(),
    })
}

#[tauri::command(async)]
fn unlock_app(state: tauri::State<'_, AppLock>, pin: String) -> Result<(), String> {
    let settings = lock_dir()
        .and_then(|dir| LockSettings::load(&dir))
        .map_err(|e| format!("{e:#}"))?;
    // 대기 확인, 번호 확인, 횟수 증가를 `attempt` 안에서 차례로 한다. 나누면 동시에 보낸 입력이
    // 모두 대기 확인을 통과해 기다리지 않고 여러 번 시도할 수 있다. 번호 확인은 오래 걸리므로
    // `failures` 는 잡지 않아 상태 조회가 기다리지 않게 한다.
    let _attempt = state.attempt.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = state.failures.lock().unwrap_or_else(|e| e.into_inner()).1;
    if let Some(until) = waiting {
        let left = until.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            let wait = left.as_secs() + u64::from(left.subsec_nanos() > 0);
            return Err(foldersvn::tr!("{wait}초 뒤에 다시 입력하세요.", "Try again in {wait} seconds."));
        }
    }
    let verified = settings.verify(&pin);
    let mut failures = state.failures.lock().unwrap_or_else(|e| e.into_inner());
    if verified {
        *failures = (0, None);
        state.locked.store(false, Ordering::SeqCst);
        return Ok(());
    }
    failures.0 += 1;
    if let Some(wait) = lock_wait_seconds(failures.0) {
        failures.1 = Some(Instant::now() + Duration::from_secs(wait));
        return Err(foldersvn::tr!("번호가 맞지 않습니다. {wait}초 뒤에 다시 입력하세요.", "Wrong PIN. Try again in {wait} seconds."));
    }
    Err(foldersvn::tr!("번호가 맞지 않습니다. ({}/{LOCK_FREE_TRIES})", "Wrong PIN. ({}/{LOCK_FREE_TRIES})", failures.0))
}

/// 연속으로 `failures` 번 틀린 뒤 기다릴 초. 틀릴수록 오래 기다리게 한다.
fn lock_wait_seconds(failures: u32) -> Option<u64> {
    (failures >= LOCK_FREE_TRIES).then(|| 30 * u64::from(failures - LOCK_FREE_TRIES + 1))
}

#[tauri::command]
fn lock_app(app: tauri::AppHandle, state: tauri::State<'_, AppLock>) {
    state.lock(&app);
}

/// 번호를 정하거나 바꾼다. 이미 번호가 있으면 지금 번호가 필요하다.
#[tauri::command(async)]
fn set_lock_pin(current: Option<String>, pin: String) -> Result<(), String> {
    let change = || -> anyhow::Result<()> {
        let dir = lock_dir()?;
        let mut settings = LockSettings::load(&dir)?;
        settings.set_pin(current.as_deref(), &pin)?;
        settings.save(&dir)
    };
    change().map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn set_lock_options(
    state: tauri::State<'_, AppLock>,
    current: Option<String>,
    enabled: bool,
    idle_minutes: u32,
) -> Result<(), String> {
    let change = || -> anyhow::Result<()> {
        let dir = lock_dir()?;
        let mut settings = LockSettings::load(&dir)?;
        settings.change(current.as_deref(), enabled, idle_minutes)?;
        settings.save(&dir)
    };
    change().map_err(|e| format!("{e:#}"))?;
    if !enabled {
        state.locked.store(false, Ordering::SeqCst);
    }
    Ok(())
}

#[tauri::command(async)]
fn get_storage_usage(project_path: String) -> Result<StorageUsage, String> {
    Repo::open(&project_path)
        .and_then(|repo| repo.storage_usage())
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn plan_delete_snapshots(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    ids: Vec<u64>,
) -> Result<DeletePlan, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    with_progress(&app, task_title(&project_path, lang::pick("회차 삭제 확인", "Check snapshot deletion")), || {
        repo.plan_delete(&ids)
    })
    .map_err(|e| format!("{e:#}"))
}

/// 화면에서 확인한 `plan` 보다 더 잃게 되면 코어에서 거부한다.
#[tauri::command(async)]
fn delete_snapshots(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    plan: DeletePlan,
    accept_loss: bool,
) -> Result<DeleteOutcome, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    with_progress(&app, task_title(&project_path, lang::pick("회차 삭제", "Delete snapshots")), || {
        repo.delete_snapshots(&plan, accept_loss)
    })
    .map_err(|e| format!("{e:#}"))
}

/// 회차의 설명과 메모를 JSON 파일로 저장한다. 저장할 위치는 사용자가 고르며, 취소하면 None.
#[tauri::command]
async fn export_snapshot_notes(
    app: tauri::AppHandle,
    project_path: String,
    ids: Vec<u64>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let path = project_path.clone();
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        Repo::open(&path).and_then(|repo| repo.export_snapshot_notes(&ids))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))?;
    let name = foldersvn::tr!(
        "{}_회차메모_{}.json",
        "{}_snapshot_notes_{}.json",
        project_name_from_path(Path::new(&project_path)),
        Local::now().format("%Y%m%d_%H%M")
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_file_name(&name)
        .add_filter("JSON", &["json"])
        .save_file(move |picked| {
            let _ = tx.send(picked.and_then(|p| p.into_path().ok()));
        });
    let Some(target) = rx.await.ok().flatten() else {
        return Ok(None);
    };
    std::fs::write(&target, bytes).map_err(|e| foldersvn::tr!("저장하지 못했습니다: {}: {e}", "Could not save: {}: {e}", target.display()))?;
    Ok(Some(target.display().to_string()))
}

/// 끄면서 확보한 용량을 반환한다.
#[tauri::command(async)]
fn set_mirror_enabled(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    enabled: bool,
) -> Result<u64, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    let task = if enabled { lang::pick("복사본 만들기", "Create latest copy") } else { lang::pick("복사본 지우기", "Delete latest copy") };
    with_progress(&app, task_title(&project_path, task), || {
        repo.set_mirror_enabled(enabled)
    })
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn preview_rollback(
    app: tauri::AppHandle,
    project_path: String,
    snapshot_id: u64,
) -> Result<foldersvn::repo::RollbackPreview, String> {
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    with_progress(&app, task_title(&project_path, lang::pick("롤백 미리보기", "Rollback preview")), || {
        repo.preview_rollback(snapshot_id)
    })
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn get_restore_status(
    project_path: String,
) -> Result<foldersvn::restore::RestoreStatus, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    repo.restore_status().map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn undo_restore(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
) -> Result<Option<foldersvn::repo::RollbackOutcome>, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    with_progress(&app, task_title(&project_path, lang::pick("되돌리기", "Undo")), || repo.undo_restore())
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn redo_restore(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
) -> Result<Option<foldersvn::repo::RollbackOutcome>, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    with_progress(&app, task_title(&project_path, lang::pick("다시하기", "Redo")), || repo.redo_restore())
        .map_err(|e| format!("{e:#}"))
}

/// 중간에 멈춘 롤백을 처음 목표대로 끝낸다.
#[tauri::command(async)]
fn resume_restore(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
) -> Result<Option<foldersvn::repo::RollbackOutcome>, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    with_progress(&app, task_title(&project_path, lang::pick("롤백 이어서 하기", "Resume rollback")), || {
        repo.resume_restore()
    })
    .map_err(|e| format!("{e:#}"))
}

/// 중간에 멈춘 롤백을 취소하고 롤백하기 직전 상태로 되돌린다.
#[tauri::command(async)]
fn cancel_restore(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
) -> Result<Option<foldersvn::repo::RollbackOutcome>, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    with_progress(&app, task_title(&project_path, lang::pick("롤백 전으로 되돌리기", "Revert to before rollback")), || {
        repo.cancel_restore()
    })
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn rollback_snapshot(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    snapshot_id: u64,
) -> Result<foldersvn::repo::RollbackOutcome, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    with_progress(&app, task_title(&project_path, lang::pick("복원", "Restore")), || repo.exclusive(|| {
        let outcome = repo
            .rollback_with_autosave(snapshot_id)
            .map_err(|e| format!("{e:#}"))?;
        // 롤백 이후에도 스냅샷을 하나 더 남겨 "되돌린 지점"을 이력에 남김
        let saved = repo.create_snapshot_if_changed(format!("롤백 → 스냅샷 #{snapshot_id}"));
        watchers.report_backup(&app, Path::new(&project_path), &saved);
        Ok(outcome)
    }))
}

#[tauri::command(async)]
fn rollback_selected_snapshot(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    snapshot_id: u64,
    paths: Vec<String>,
) -> Result<foldersvn::repo::RollbackOutcome, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    with_progress(&app, task_title(&project_path, lang::pick("복원", "Restore")), || repo.exclusive(|| {
        let outcome = repo
            .rollback_selected_with_autosave(snapshot_id, paths)
            .map_err(|e| format!("{e:#}"))?;
        // 선택 복원 이후에도 이력용 스냅샷 하나 더 — 작업 흔적 남김
        let saved = repo.create_snapshot_if_changed(format!(
            "선택 복원 → 스냅샷 #{snapshot_id} 일부 파일"
        ));
        watchers.report_backup(&app, Path::new(&project_path), &saved);
        Ok(outcome)
    }))
}

// ────────────── 복원 방지 (guard) ──────────────

#[tauri::command(async)]
fn list_guards(project_path: String) -> Result<Vec<foldersvn::guard::GuardEntry>, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let g = foldersvn::guard::GuardList::load(repo.storage_root()).map_err(|e| e.to_string())?;
    Ok(g.entries)
}

#[tauri::command(async)]
fn add_guard(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    path: String,
    kind: String,
    reason: Option<String>,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    // 멈춘 롤백은 저장해 둔 목록으로 이어서 하므로, 그사이 목록이 바뀌면 결과가 달라진다.
    refuse_pending_restore(&repo)?;
    let mut g = foldersvn::guard::GuardList::load(repo.storage_root()).map_err(|e| e.to_string())?;
    match kind.as_str() {
        "file" => g.add_file(path, reason),
        "folder" => g.add_folder(path, reason),
        other => return Err(foldersvn::tr!("알 수 없는 kind: {other} (file|folder 중 하나)", "Unknown kind: {other} (expected file or folder)")),
    }
    g.save(repo.storage_root()).map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command(async)]
fn remove_guard(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    path: String,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    refuse_pending_restore(&repo)?;
    let mut g = foldersvn::guard::GuardList::load(repo.storage_root()).map_err(|e| e.to_string())?;
    g.remove(&path);
    g.save(repo.storage_root()).map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Serialize)]
struct DiffHunkJson {
    kind: String,
    text: String,
    line_before: Option<usize>,
    line_after: Option<usize>,
}

#[derive(Serialize)]
struct FileDiffResponse {
    file_path: String,
    snapshot_id: u64,
    previous_snapshot_id: Option<u64>,
    change_type: String,
    language: String,
    before_content: Option<String>,
    after_content: Option<String>,
    hunks: Vec<DiffHunkJson>,
}

fn load_blob_string(repo: &Repo, hash: &str) -> Option<String> {
    repo.objects
        .load(hash)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// 내용 비교를 표시할 최대 파일 크기. 큰 파일을 통째로 비교하면 화면이 멈춘다.
const MAX_DIFF_BYTES: u64 = 2 * 1024 * 1024;

/// `base_id` 가 없으면 손상되지 않은 직전 회차와 비교한다.
#[tauri::command(async)]
fn get_file_diff(
    project_path: String,
    snapshot_id: u64,
    base_id: Option<u64>,
    file_path: String,
) -> Result<FileDiffResponse, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let target = repo
        .snapshots
        .load(snapshot_id)
        .map_err(|e| format!("{e:#}"))?;
    let after_hash = target.files.get(&file_path).cloned();

    let base = match base_id {
        Some(id) => repo.snapshots.load(id).map(Some),
        None => repo.snapshots.latest_before(snapshot_id),
    }
    .map_err(|e| format!("{e:#}"))?;
    let previous_snapshot_id = base.as_ref().map(|snap| snap.id);
    let before_hash = base.and_then(|snap| snap.files.get(&file_path).cloned());

    let too_large = before_hash
        .iter()
        .chain(&after_hash)
        .any(|hash| repo.objects.size(hash).is_some_and(|size| size > MAX_DIFF_BYTES));
    if too_large {
        return Err(lang::pick("파일이 2MB보다 커서 내용 비교를 표시하지 않습니다.", "The file is larger than 2 MB, so the content comparison is not shown.").into());
    }

    let hunks_raw = diff::file_diff(
        &repo.objects,
        before_hash.as_deref(),
        after_hash.as_deref(),
    )
    .map_err(|e| e.to_string())?;

    let has_changes = hunks_raw
        .iter()
        .any(|h| !matches!(h.kind, HunkKind::Context));

    let change_type = match (before_hash.as_ref(), after_hash.as_ref()) {
        (None, Some(_)) => "created",
        (Some(_), None) => "deleted",
        (Some(_), Some(_)) if has_changes => "modified",
        _ => "unchanged",
    }
    .to_string();

    let before_content = before_hash.as_deref().and_then(|h| load_blob_string(&repo, h));
    let after_content = after_hash.as_deref().and_then(|h| load_blob_string(&repo, h));

    let hunks = hunks_raw
        .into_iter()
        .map(|h| DiffHunkJson {
            kind: match h.kind {
                HunkKind::Context => "context".to_string(),
                HunkKind::Insert => "insert".to_string(),
                HunkKind::Delete => "delete".to_string(),
            },
            text: h.text,
            line_before: h.line_before,
            line_after: h.line_after,
        })
        .collect();

    let language = diff::detect_language(&file_path).to_string();

    Ok(FileDiffResponse {
        file_path,
        snapshot_id,
        previous_snapshot_id,
        change_type,
        language,
        before_content,
        after_content,
        hunks,
    })
}

/// 탐색기는 `\\?\` 로 시작하는 경로를 읽지 못하므로 일반 경로로 바꾼다.
fn explorer_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

/// `path` 를 고른 상태로 탐색기를 연다. 폴더면 그 폴더를 연다.
fn reveal(path: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new("explorer.exe");
    if path.is_dir() {
        command.arg(explorer_path(path));
    } else {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // 쉼표나 공백이 들어간 이름도 한 경로로 읽도록 따옴표로 감싼다.
            command.raw_arg(format!("/select,\"{}\"", explorer_path(path)));
        }
        #[cfg(not(windows))]
        command.arg(path);
    }
    command.spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// 2026-12-10: 회차 파일을 열 때 꺼내 두는 폴더. 켤 때와 끌 때 비운다.
fn open_copy_dir() -> PathBuf {
    std::env::temp_dir().join("foldersvn-open")
}

/// 2026-12-10: 꺼내 둔 회차 파일을 지운다. 아직 열려 있어 지우지 못한 파일은 다음에 지운다.
fn clear_open_copies() {
    fn clear(dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() => clear(&path),
                Ok(_) => {
                    if let Ok(md) = std::fs::metadata(&path) {
                        let mut perms = md.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                        let _ = std::fs::set_permissions(&path, perms);
                    }
                    let _ = std::fs::remove_file(&path);
                }
                Err(_) => {}
            }
        }
        let _ = std::fs::remove_dir(dir);
    }
    clear(&open_copy_dir());
}

/// 2026-12-10: 회차에서 꺼내 바로 열 수 있는 형식. 실행 파일·스크립트·웹 문서는 넣지 않는다.
const OPENABLE_EXT: &[&str] = &[
    "xlsx", "xls", "xlsm", "xlsb", "csv", "pptx", "ppt", "pptm", "docx", "doc", "docm", "rtf",
    "hwp", "hwpx", "pdf", "odt", "ods", "odp", "txt", "png", "jpg", "jpeg", "gif", "bmp", "webp",
    "tif", "tiff",
];

fn is_openable(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.rsplit_once('.').is_some_and(|(_, ext)| OPENABLE_EXT.contains(&ext))
}

/// 2026-12-10: 회차의 파일을 임시 폴더에 읽기 전용으로 꺼내 연결된 프로그램으로 연다.
#[tauri::command(async)]
fn open_snapshot_file(project_path: String, snapshot_id: u64, path: String) -> Result<(), String> {
    if !is_openable(&path) {
        return Err(lang::pick("이 형식은 바로 열 수 없습니다. 실행 파일이나 스크립트는 열지 않습니다.", "This file type cannot be opened directly. Programs and scripts are not opened.").into());
    }
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    let dest = repo
        .extract_snapshot_file(snapshot_id, &path, &open_copy_dir())
        .map_err(|e| format!("{e:#}"))?;
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.raw_arg(format!("\"{}\"", explorer_path(&dest)));
    }
    #[cfg(not(windows))]
    command.arg(&dest);
    command.spawn().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn open_in_explorer(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(foldersvn::tr!("경로가 존재하지 않습니다: {}", "Path does not exist: {}", explorer_path(&p)));
    }
    reveal(&p)
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.is_dir() {
        return Err(foldersvn::tr!("폴더가 존재하지 않습니다: {}", "Folder does not exist: {}", explorer_path(&p)));
    }
    reveal(&p)
}

/// 프로젝트 안의 파일이나 폴더를 탐색기로 연다. `rel` 은 회차에 적힌 상대 경로이므로 프로젝트
/// 밖을 가리키지 못하게 확인한다. 지금 폴더에 없으면 가장 가까운 상위 폴더를 열고 안내를 반환한다.
#[tauri::command]
fn open_project_item(project_path: String, rel: String, folder: bool) -> Result<Option<String>, String> {
    let root = PathBuf::from(&project_path);
    let mut target = root.clone();
    for part in rel.split('/') {
        let ok = !part.is_empty() && part != "." && part != ".." && !part.contains(['\\', ':']);
        if !ok {
            return Err(foldersvn::tr!("허용되지 않는 경로입니다: {rel}", "Path not allowed: {rel}"));
        }
        target.push(part);
    }
    if folder {
        target.pop();
    }
    let mut shown = target.clone();
    while !shown.exists() {
        if !shown.pop() || !shown.starts_with(&root) {
            return Err(foldersvn::tr!("프로젝트 폴더를 찾을 수 없습니다: {}", "Project folder not found: {}", explorer_path(&root)));
        }
    }
    reveal(&shown)?;
    Ok((shown != target).then(|| {
        foldersvn::tr!("현재 폴더에는 이 항목이 없어 가장 가까운 폴더를 열었습니다: {}", "This item is not in the current folder, so the nearest folder was opened: {}", explorer_path(&shown))
    }))
}

#[derive(Serialize)]
struct CalendarData {
    year: i32,
    month: u32,
    today: String,
    projects: Vec<CalendarProject>,
    days: BTreeMap<String, DayActivity>,
}

#[derive(Serialize)]
struct CalendarProject {
    path: String,
    name: String,
    first_snapshot_at: Option<String>,
    last_snapshot_at: Option<String>,
    snapshot_count: usize,
}

#[derive(Serialize)]
struct DayActivity {
    total_snapshots: usize,
    projects: Vec<DayProjectActivity>,
}

#[derive(Serialize)]
struct DayProjectActivity {
    path: String,
    name: String,
    snapshot_count: usize,
    changes: ChangeCounts,
}

#[derive(Serialize, Default)]
struct ChangeCounts {
    created: usize,
    modified: usize,
    deleted: usize,
}

#[derive(Serialize)]
struct DayDetail {
    project_path: String,
    project_name: String,
    snapshots: Vec<DaySnapshotSummary>,
}

#[derive(Serialize)]
struct DaySnapshotSummary {
    id: u64,
    timestamp: String,
    note: String,
    created: usize,
    modified: usize,
    deleted: usize,
    file_count: usize,
}

#[derive(Serialize)]
struct NowResponse {
    date: String,
    time: String,
    iso: String,
}

fn project_name_from_path(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string()
}

/// 등록된 프로젝트의 이름과 손상되지 않은 회차 요약. 로컬·중앙 저장소를 모두 지원하며,
/// 열지 못한 프로젝트는 폴더 이름과 빈 목록을 반환한다.
fn project_snapshots(path: &Path) -> (String, Vec<(u64, Arc<SnapInfo>)>) {
    let folder_name = project_name_from_path(path);
    match Repo::open(path) {
        Ok(repo) => (project_display_name(&repo, &folder_name), valid_snapshots(&repo)),
        Err(_) => (folder_name, Vec::new()),
    }
}

#[tauri::command(async)]
fn get_calendar_data(year: i32, month: u32) -> Result<CalendarData, String> {
    if !(1..=12).contains(&month) {
        return Err(foldersvn::tr!("월 범위가 올바르지 않습니다: {month}", "Invalid month: {month}"));
    }
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let today = Local::now().format("%Y-%m-%d").to_string();

    let mut projects_out: Vec<CalendarProject> = Vec::new();
    let mut days: BTreeMap<String, DayActivity> = BTreeMap::new();

    for project_path in &reg.projects {
        let path_s = project_path.display().to_string();
        let (name, snaps) = project_snapshots(project_path);

        let first = snaps
            .iter()
            .map(|(_, s)| s.timestamp)
            .min()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string());
        let last = snaps
            .iter()
            .map(|(_, s)| s.timestamp)
            .max()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string());

        projects_out.push(CalendarProject {
            path: path_s.clone(),
            name: name.clone(),
            first_snapshot_at: first,
            last_snapshot_at: last,
            snapshot_count: snaps.len(),
        });

        // 해당 월에 속하는 스냅샷만 추려 날짜별 누적
        let mut per_day: BTreeMap<String, (usize, ChangeCounts)> = BTreeMap::new();
        for (_, s) in &snaps {
            let t = s.timestamp;
            if t.year() != year || t.month() != month {
                continue;
            }
            let date_key = t.format("%Y-%m-%d").to_string();
            let entry = per_day.entry(date_key).or_default();
            entry.0 += 1;
            entry.1.created += s.counts.created;
            entry.1.modified += s.counts.modified;
            entry.1.deleted += s.counts.deleted;
        }

        for (date_key, (snap_count, changes)) in per_day {
            if snap_count == 0 {
                continue;
            }
            let day = days.entry(date_key).or_insert_with(|| DayActivity {
                total_snapshots: 0,
                projects: Vec::new(),
            });
            day.total_snapshots += snap_count;
            day.projects.push(DayProjectActivity {
                path: path_s.clone(),
                name: name.clone(),
                snapshot_count: snap_count,
                changes,
            });
        }
    }

    Ok(CalendarData {
        year,
        month,
        today,
        projects: projects_out,
        days,
    })
}

#[tauri::command(async)]
fn get_day_detail(date: String) -> Result<Vec<DayDetail>, String> {
    let target = NaiveDate::parse_from_str(&date, "%Y-%m-%d")
        .map_err(|e| foldersvn::tr!("날짜 포맷 오류 (YYYY-MM-DD 기대): {e}", "Invalid date format (expected YYYY-MM-DD): {e}"))?;
    let reg = Registry::load().map_err(|e| e.to_string())?;

    let mut out: Vec<DayDetail> = Vec::new();
    for project_path in &reg.projects {
        let (name, snaps) = project_snapshots(project_path);
        let mut day_snaps: Vec<DaySnapshotSummary> = snaps
            .iter()
            .filter(|(_, s)| s.timestamp.date_naive() == target)
            .map(|(id, s)| DaySnapshotSummary {
                id: *id,
                timestamp: s.timestamp.format("%H:%M:%S").to_string(),
                note: s.note.clone(),
                created: s.counts.created,
                modified: s.counts.modified,
                deleted: s.counts.deleted,
                file_count: s.file_count,
            })
            .collect();
        if day_snaps.is_empty() {
            continue;
        }
        day_snaps.sort_by_key(|s| s.id);
        out.push(DayDetail {
            project_path: project_path.display().to_string(),
            project_name: name,
            snapshots: day_snaps,
        });
    }
    Ok(out)
}

#[tauri::command]
fn now() -> NowResponse {
    let n = Local::now();
    NowResponse {
        date: n.format("%Y-%m-%d").to_string(),
        time: n.format("%H:%M:%S").to_string(),
        iso: n.to_rfc3339(),
    }
}

#[derive(Debug, Serialize, Clone)]
struct ScanResult {
    scanned: usize,
    snapshots_created: Vec<(String, u64)>,
    failed: Vec<(String, String)>,
}

/// 꺼져 있던 동안 바뀐 파일을 회차로 남긴다.
fn scan_projects(projects: &[PathBuf]) -> ScanResult {
    let mut created = Vec::new();
    let mut failed = Vec::new();
    for p in projects {
        // 2026-12-10: 종료를 누르면 남은 프로젝트는 다음에 켤 때 확인한다.
        if is_quitting() {
            break;
        }
        let result = Repo::open(p)
            .and_then(|repo| repo.create_auto_snapshot("오프라인 중 변경 자동 감지"));
        match result {
            Ok(Some(id)) => created.push((p.display().to_string(), id)),
            Ok(None) => {}
            Err(e) => failed.push((p.display().to_string(), format!("{e:#}"))),
        }
    }
    ScanResult {
        scanned: projects.len(),
        snapshots_created: created,
        failed,
    }
}

// ────────────── 프로젝트 색 ──────────────

/// 자동으로 고르는 색. 화면에서 추가·삭제를 뜻하는 초록·빨강은 넣지 않는다.
const PROJECT_PALETTE: [&str; 10] = [
    "#2f6fd0", "#7c4dcc", "#138a8a", "#d97a14", "#c2418c",
    "#34495e", "#2a9bd8", "#9a6b2f", "#4b5bd6", "#6b8e23",
];

fn project_colors_path() -> anyhow::Result<PathBuf> {
    Ok(CentralConfig::appdata_dir()?.join("project_colors.json"))
}

fn load_project_colors() -> BTreeMap<String, String> {
    project_colors_path()
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_project_colors(colors: &BTreeMap<String, String>) -> anyhow::Result<()> {
    write_replacing(&project_colors_path()?, &serde_json::to_vec_pretty(colors)?)
}

/// 임시 파일에 다 쓴 뒤 이름을 바꿔 교체한다. 쓰는 도중 꺼져도 기존 파일이 반쯤 쓰인 채 남지 않는다.
fn write_replacing(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn is_color(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// 등록된 프로젝트의 색. 색이 없는 프로젝트에는 아직 쓰지 않은 색을 골라 저장한다.
/// 손상돼 마지막 사본으로 읽은 설정 파일. 한 번 돌려주면 목록에서 지운다.
#[tauri::command]
fn get_recovered_files() -> Vec<String> {
    foldersvn::central::durable::take_recovered()
        .into_iter()
        .map(|path| path.display().to_string())
        .collect()
}

/// 탐색기용 latest 복사본을 마지막으로 갱신하지 못한 이유.
#[tauri::command(async)]
fn get_mirror_warning(project_path: String) -> Option<String> {
    Repo::open(&project_path).ok()?.mirror_warning()
}

/// 프로그램 정보 창에 쓰는 버전.
#[tauri::command]
fn get_app_version(app: tauri::AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
fn get_project_colors() -> Result<BTreeMap<String, String>, String> {
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let paths: Vec<String> = reg.projects.iter().map(|p| p.display().to_string()).collect();
    let saved = load_project_colors();
    let mut colors: BTreeMap<String, String> = saved
        .iter()
        .filter(|(path, color)| paths.contains(path) && is_color(color))
        .map(|(path, color)| (path.clone(), color.clone()))
        .collect();
    for path in &paths {
        if colors.contains_key(path) {
            continue;
        }
        let used = |c: &&str| colors.values().filter(|v| v.eq_ignore_ascii_case(c)).count();
        // 가장 적게 쓴 색 중 앞의 것을 고른다.
        let color = PROJECT_PALETTE.iter().min_by_key(|c| used(c)).copied().unwrap_or(PROJECT_PALETTE[0]);
        colors.insert(path.clone(), color.to_string());
    }
    if colors != saved {
        save_project_colors(&colors).map_err(|e| format!("{e:#}"))?;
    }
    Ok(colors)
}

#[tauri::command]
fn set_project_color(project_path: String, color: String) -> Result<(), String> {
    if !is_color(&color) {
        return Err(foldersvn::tr!("색 형식이 올바르지 않습니다: {color}", "Invalid color format: {color}"));
    }
    let reg = Registry::load().map_err(|e| e.to_string())?;
    if !reg.projects.iter().any(|p| p.display().to_string() == project_path) {
        return Err(lang::pick("등록된 프로젝트가 아닙니다.", "Not a registered project.").into());
    }
    let mut colors = load_project_colors();
    colors.insert(project_path, color.to_lowercase());
    save_project_colors(&colors).map_err(|e| format!("{e:#}"))
}

// ────────────── 2026-12-08: 화면 언어 ──────────────

fn language_path() -> anyhow::Result<PathBuf> {
    Ok(CentralConfig::appdata_dir()?.join("language.json"))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LanguageSetting {
    #[serde(default)]
    lang: Option<String>,
}

/// 2026-12-08: 저장한 언어가 없거나 읽지 못하면 윈도우 표시 언어를 따른다.
fn load_language() -> &'static str {
    let saved = language_path()
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<LanguageSetting>(&bytes).ok())
        .and_then(|setting| setting.lang);
    match saved.as_deref() {
        Some(lang::KO) => lang::KO,
        Some(lang::EN) => lang::EN,
        _ => lang::system_default(),
    }
}

#[tauri::command]
fn get_language() -> &'static str {
    lang::code()
}

#[tauri::command]
fn set_language(app: tauri::AppHandle, language: String) -> Result<(), String> {
    if language != lang::KO && language != lang::EN {
        return Err(format!("unsupported language: {language}"));
    }
    let path = language_path().map_err(|e| format!("{e:#}"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_vec_pretty(&LanguageSetting { lang: Some(language.clone()) }).map_err(|e| e.to_string())?;
    std::fs::write(&path, body).map_err(|e| e.to_string())?;
    lang::set(&language);
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), tray_menu(&app)) {
        let _ = tray.set_menu(Some(menu));
    }
    Ok(())
}

// ────────────── 2026-12-04: 프로젝트 순서·단계 ──────────────

/// 2026-12-04: 화면에서 고를 수 있는 단계. 저장 값은 영문 키이고 글자는 화면이 정한다.
const PROJECT_STAGES: [&str; 6] = ["start", "prototype", "develop", "build", "done", "maintain"];

fn project_stages_path() -> anyhow::Result<PathBuf> {
    Ok(CentralConfig::appdata_dir()?.join("project_stages.json"))
}

fn load_project_stages() -> BTreeMap<String, String> {
    project_stages_path()
        .ok()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_project_stages(stages: &BTreeMap<String, String>) -> anyhow::Result<()> {
    write_replacing(&project_stages_path()?, &serde_json::to_vec_pretty(stages)?)
}

/// 2026-12-04: 등록된 프로젝트의 단계만 돌려준다. 단계를 고르지 않은 프로젝트는 빠진다.
#[tauri::command]
fn get_project_stages() -> Result<BTreeMap<String, String>, String> {
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let paths: BTreeSet<String> = reg.projects.iter().map(|p| p.display().to_string()).collect();
    Ok(load_project_stages()
        .into_iter()
        .filter(|(path, stage)| paths.contains(path) && PROJECT_STAGES.contains(&stage.as_str()))
        .collect())
}

/// 2026-12-04: `stage` 가 None 이면 단계 표시를 지운다.
#[tauri::command]
fn set_project_stage(project_path: String, stage: Option<String>) -> Result<(), String> {
    if let Some(stage) = stage.as_deref().filter(|s| !PROJECT_STAGES.contains(s)) {
        return Err(foldersvn::tr!("알 수 없는 단계입니다: {stage}", "Unknown stage: {stage}"));
    }
    let reg = Registry::load().map_err(|e| e.to_string())?;
    if !reg.projects.iter().any(|p| p.display().to_string() == project_path) {
        return Err(lang::pick("등록된 프로젝트가 아닙니다.", "Not a registered project.").into());
    }
    let mut stages = load_project_stages();
    match stage {
        Some(stage) => stages.insert(project_path, stage),
        None => stages.remove(&project_path),
    };
    save_project_stages(&stages).map_err(|e| format!("{e:#}"))
}

/// 2026-12-04: 왼쪽 목록에서 끌어 놓은 순서대로 등록 목록을 다시 저장한다.
#[tauri::command]
fn reorder_projects(paths: Vec<String>) -> Result<(), String> {
    let order: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let mut reg = Registry::load().map_err(|e| e.to_string())?;
    reg.reorder(&order).map_err(|e| format!("{e:#}"))
}

// ────────────── 켤 때 확인 ──────────────

/// 자동 확인할 프로젝트가 이보다 많으면 켤 때 어떻게 할지 묻는다.
const STARTUP_ASK_LIMIT: usize = 20;

/// 켤 때 확인 방식. ask: 많을 때만 묻고 아니면 자동 확인 프로젝트만, auto: 자동 확인 프로젝트만,
/// all: 모든 프로젝트, skip: 확인하지 않음.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum StartupMode {
    Ask,
    Auto,
    All,
    Skip,
}

#[derive(Serialize, Deserialize)]
struct StartupSettings {
    mode: StartupMode,
}

impl StartupSettings {
    fn path() -> anyhow::Result<PathBuf> {
        Ok(CentralConfig::appdata_dir()?.join("startup_check.json"))
    }

    fn load() -> StartupMode {
        Self::path()
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .map_or(StartupMode::Ask, |s| s.mode)
    }

    fn save(mode: StartupMode) -> anyhow::Result<()> {
        write_replacing(&Self::path()?, &serde_json::to_vec_pretty(&Self { mode })?)
    }
}

/// (자동 확인 프로젝트, 모든 프로젝트)
fn startup_targets() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let all = Registry::load().map(|r| r.projects).unwrap_or_default();
    // 설정을 읽지 못하는 프로젝트는 확인해서 오류를 알린다.
    let auto = all
        .iter()
        .filter(|p| Repo::open(p).and_then(|r| r.policy()).map_or(true, |p| !p.skip_startup_check))
        .cloned()
        .collect();
    (auto, all)
}

#[derive(Default)]
struct StartupCheck {
    /// 켤 때 확인 방식을 묻는 중.
    asking: AtomicBool,
    /// 진행 중인 꺼져 있던 동안의 변경 확인 수.
    scanning: AtomicUsize,
}

#[derive(Serialize)]
struct StartupCheckView {
    asking: bool,
    /// 꺼져 있던 동안의 변경을 확인하는 중. 끝나면 `startup-scan-finished` 를 보낸다.
    scanning: bool,
    /// 저장된 켤 때 확인 방식.
    mode: StartupMode,
    auto_count: usize,
    total: usize,
    limit: usize,
}

#[tauri::command(async)]
fn get_startup_check(state: tauri::State<'_, StartupCheck>) -> StartupCheckView {
    let (auto, all) = startup_targets();
    StartupCheckView {
        asking: state.asking.load(Ordering::SeqCst),
        scanning: state.scanning.load(Ordering::SeqCst) > 0,
        mode: StartupSettings::load(),
        auto_count: auto.len(),
        total: all.len(),
        limit: STARTUP_ASK_LIMIT,
    }
}

/// 켤 때 확인을 시작한다. 묻는 중이 아니면 아무것도 하지 않는다.
#[tauri::command(async)]
fn run_startup_check(
    app: tauri::AppHandle,
    state: tauri::State<'_, StartupCheck>,
    mode: StartupMode,
    remember: bool,
) -> Result<(), String> {
    if mode == StartupMode::Ask {
        return Err(lang::pick("확인 방식을 고르세요.", "Choose a check method.").into());
    }
    if remember {
        StartupSettings::save(mode).map_err(|e| format!("{e:#}"))?;
    }
    if state.asking.swap(false, Ordering::SeqCst) {
        let (auto, all) = startup_targets();
        match mode {
            StartupMode::All => spawn_startup_scan(app, all),
            StartupMode::Auto => spawn_startup_scan(app, auto),
            _ => {}
        }
    }
    Ok(())
}

#[tauri::command]
fn set_startup_mode(mode: StartupMode) -> Result<(), String> {
    StartupSettings::save(mode).map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn set_project_startup_check(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    enabled: bool,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    Repo::open(&project_path)
        .and_then(|repo| repo.set_startup_check(enabled))
        .map_err(|e| format!("{e:#}"))
}

/// 꺼져 있던 동안의 변경을 지금 확인한다. `precise` 면 저장한 기록을 버리고 모든 파일을 읽는다.
#[tauri::command(async)]
fn check_project_now(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    precise: bool,
) -> Result<Option<u64>, String> {
    let _checking = InFlight::begin(&watchers.checking, PathBuf::from(&project_path))
        .ok_or(lang::pick("이미 확인 중입니다.", "A check is already running."))?;
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| format!("{e:#}"))?;
    // 확정 전에는 자동 회차를 만들지 않으므로, 확인해도 바뀐 것이 없다고만 나온다.
    if repo.policy().map_err(|e| format!("{e:#}"))?.awaiting_baseline {
        return Err(lang::pick("최초 확정 전에는 확인하지 않습니다. 정리 화면에서 확정한 뒤 사용하세요.", "Changes are not checked before the baseline. Confirm the baseline in the cleanup screen first.").into());
    }
    refuse_pending_restore(&repo)?;
    let title = task_title(&project_path, if precise { lang::pick("정밀 검사", "Full scan") } else { lang::pick("변경 사항 확인", "Check changes") });
    let created = run_with_progress(&app, title, true, || {
        if precise {
            repo.forget_scan_cache();
        }
        repo.create_auto_snapshot(if precise { "정밀 검사로 변경 감지" } else { "변경 확인으로 감지" })
    })
    .map_err(|e| format!("{e:#}"))?;
    // 자동 스냅샷 알림과 구분하도록 다른 이벤트로 보낸다. 화면은 이 명령의 결과로 따로 알린다.
    if let Some(id) = created {
        let _ = app.emit("project-checked", ProjectChecked { project_path: project_path.clone(), id });
    }
    Ok(created)
}

#[derive(Clone, Serialize)]
struct ProjectChecked {
    project_path: String,
    id: u64,
}

#[derive(Clone, Serialize)]
struct StartupScanFinished {
    /// 확인을 마친 프로젝트. 실패한 프로젝트도 포함하며 실패는 백업 실패로 따로 표시된다.
    projects: Vec<String>,
    /// 보관소 작업이나 종료가 진행 중이라 확인하지 못한 원인. 값이 있으면 `projects` 는 비어 있다.
    blocked: Option<String>,
}

/// 꺼져 있던 동안의 변경을 따로 실행해 저장한다. 파일이 많아도 화면이 멈추지 않는다.
/// 끝나면 확인한 프로젝트를 `startup-scan-finished` 로 알린다. 확인할 프로젝트가 없어도 보낸다.
fn spawn_startup_scan(handle: tauri::AppHandle, projects: Vec<PathBuf>) {
    // 스레드를 시작하기 전에 늘려야 화면이 곧바로 물어도 확인 중으로 보인다.
    handle.state::<StartupCheck>().scanning.fetch_add(1, Ordering::SeqCst);
    /// 패닉이 나도 확인 중 상태가 남지 않게 한다.
    struct Scanning(tauri::AppHandle);
    impl Drop for Scanning {
        fn drop(&mut self) {
            self.0.state::<StartupCheck>().scanning.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let scanning = Scanning(handle.clone());
    std::thread::spawn(move || {
        foldersvn::parallel::mark_automatic_thread();
        /// 확인 중 패닉이 나도 화면이 끝났다는 알림을 받아 세기를 시작하게 한다.
        struct Finished(tauri::AppHandle, Option<StartupScanFinished>);
        impl Drop for Finished {
            fn drop(&mut self) {
                let event = self.1.take().unwrap_or(StartupScanFinished {
                    projects: Vec::new(),
                    blocked: Some(lang::pick("변경 사항 확인 중 오류가 나 멈췄습니다.", "Stopped because of an error while checking changes.").into()),
                });
                let _ = self.0.emit("startup-scan-finished", event);
            }
        }
        let mut finished_guard = Finished(handle.clone(), None);
        let watchers = handle.state::<Watchers>();
        let finished = match watchers.operation() {
            Ok(_op) if projects.is_empty() => StartupScanFinished { projects: Vec::new(), blocked: None },
            Ok(_op) => {
                let scan = run_with_progress(&handle, lang::pick("변경 사항 확인", "Check changes").into(), true, || scan_projects(&projects));
                drop(_op);
                watchers.report_scan(&handle, &scan);
                for created in scan.snapshots_created {
                    let _ = handle.emit("snapshot-created", created);
                }
                StartupScanFinished {
                    projects: projects.iter().map(|p| p.display().to_string()).collect(),
                    blocked: None,
                }
            }
            Err(message) => StartupScanFinished { projects: Vec::new(), blocked: Some(message) },
        };
        drop(scanning);
        finished_guard.1 = Some(finished);
        drop(finished_guard);
    });
}

#[derive(Serialize)]
struct ProjectDatesResponse {
    start_date: Option<String>,
    end_date: Option<String>,
    d_day: Option<i64>,
    elapsed_days: Option<i64>,
    total_days: Option<i64>,
    /// 2026-12-04: 기간 계산에 쓰는 오늘 날짜.
    today: String,
    maintenance: Option<foldersvn::repo::Maintenance>,
    handovers: Vec<foldersvn::repo::Handover>,
}

fn project_dates_of(repo: &Repo, today: &str) -> ProjectDatesResponse {
    let mut dates = build_project_dates_response(repo.config.start_date.clone(), repo.config.end_date.clone(), today);
    dates.maintenance = repo.config.maintenance.clone();
    dates.handovers = repo.config.handovers.clone();
    dates
}

fn build_project_dates_response(
    start_date: Option<String>,
    end_date: Option<String>,
    today: &str,
) -> ProjectDatesResponse {
    let d_day_val = end_date.as_deref().and_then(|d| d_day(today, d));
    let elapsed_days = start_date.as_deref().and_then(|d| d_day(d, today));
    let total_days = match (start_date.as_deref(), end_date.as_deref()) {
        (Some(s), Some(e)) => d_day(s, e),
        _ => None,
    };
    ProjectDatesResponse {
        start_date,
        end_date,
        d_day: d_day_val,
        elapsed_days,
        total_days,
        today: today.to_string(),
        maintenance: None,
        handovers: Vec::new(),
    }
}

#[tauri::command]
fn get_project_dates(project_path: String) -> Result<ProjectDatesResponse, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    Ok(project_dates_of(&repo, &today))
}

#[tauri::command(async)]
fn set_project_dates(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    start_date: Option<String>,
    end_date: Option<String>,
    maintenance: Option<foldersvn::repo::Maintenance>,
    handovers: Option<Vec<foldersvn::repo::Handover>>,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let start = normalize_date_input(start_date)?;
    let end = normalize_date_input(end_date)?;
    let mut repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    // 2026-12-04: 유지보수·인수인계를 보내지 않은 호출은 기존 기록을 그대로 둔다.
    let records = match handovers {
        Some(handovers) => Some((normalize_maintenance(maintenance)?, normalize_handovers(handovers)?)),
        None => None,
    };
    repo.update_dates(start, end).map_err(|e| e.to_string())?;
    if let Some((maintenance, handovers)) = records {
        repo.update_records(maintenance, handovers).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn normalize_maintenance(
    maintenance: Option<foldersvn::repo::Maintenance>,
) -> Result<Option<foldersvn::repo::Maintenance>, String> {
    let Some(m) = maintenance else { return Ok(None) };
    let start = normalize_date_input(m.start)?;
    let end = normalize_date_input(m.end)?;
    if matches!((&start, &end), (Some(s), Some(e)) if s > e) {
        return Err(lang::pick("유지보수 시작일이 마감일보다 늦습니다.", "The maintenance start date is later than its end date.").into());
    }
    Ok(Some(foldersvn::repo::Maintenance { start, end }))
}

/// 2026-12-04: 이름·메모를 모두 비운 줄은 날짜가 있어도 버리고, 이름과 메모는 앞뒤 공백을 없앤다.
fn normalize_handovers(handovers: Vec<foldersvn::repo::Handover>) -> Result<Vec<foldersvn::repo::Handover>, String> {
    const LIMIT: usize = 500;
    let clip = |text: &str| text.trim().chars().take(LIMIT).collect::<String>();
    let mut out = Vec::new();
    for h in handovers {
        let kind = match h.kind.trim() {
            "" | "give" => "give",
            "take" => "take",
            other => return Err(foldersvn::tr!("알 수 없는 인수인계 종류입니다: {other}", "Unknown handover kind: {other}")),
        };
        let item = foldersvn::repo::Handover {
            kind: kind.to_string(),
            date: normalize_date_input(h.date)?,
            from: clip(&h.from),
            to: clip(&h.to),
            note: clip(&h.note),
        };
        if item.from.is_empty() && item.to.is_empty() && item.note.is_empty() {
            continue;
        }
        out.push(item);
    }
    Ok(out)
}

#[tauri::command(async)]
fn set_project_display_name(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    display_name: Option<String>,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let mut repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    repo.update_display_name(display_name)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct EventResponse {
    id: u64,
    title: String,
    due_date: Option<String>,
    description: String,
    status: String,
    created_at: String,
    d_day: Option<i64>,
    auto_dev_requested: bool,
}

fn status_to_string(s: &EventStatus) -> String {
    match s {
        EventStatus::Open => "open".to_string(),
        EventStatus::Done => "done".to_string(),
    }
}

fn status_from_string(s: &str) -> Result<EventStatus, String> {
    match s {
        "open" => Ok(EventStatus::Open),
        "done" => Ok(EventStatus::Done),
        other => Err(foldersvn::tr!("알 수 없는 상태값: {other}", "Unknown status: {other}")),
    }
}

fn to_event_response(e: &Event, today: &str) -> EventResponse {
    let d = e.due_date.as_deref().and_then(|due| d_day(today, due));
    EventResponse {
        id: e.id,
        title: e.title.clone(),
        due_date: e.due_date.clone(),
        description: e.description.clone(),
        status: status_to_string(&e.status),
        created_at: e.created_at.to_rfc3339(),
        d_day: d,
        auto_dev_requested: e.auto_dev_requested,
    }
}

#[derive(Deserialize)]
struct EventPatch {
    #[serde(default)]
    title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_optional")]
    due_date: Option<Option<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    auto_dev_requested: Option<bool>,
}

/// 중첩 Option 역직렬화: 필드 누락 → None, `null` → Some(None), 값 → Some(Some(..))
fn deserialize_optional_optional<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v: Option<String> = Option::deserialize(deserializer)?;
    Ok(Some(v))
}

#[tauri::command(async)]
fn list_events(project_path: String) -> Result<Vec<EventResponse>, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let store = EventStore::load(&repo.root).map_err(|e| format!("{e:#}"))?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    Ok(store
        .events
        .iter()
        .map(|e| to_event_response(e, &today))
        .collect())
}

#[tauri::command(async)]
fn add_event(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    title: String,
    due_date: Option<String>,
    description: Option<String>,
) -> Result<EventResponse, String> {
    let _op = watchers.operation()?;
    let title = title.trim();
    if title.is_empty() {
        return Err(lang::pick("제목은 비어있을 수 없습니다.", "Title cannot be empty.").to_string());
    }
    let due = normalize_date_input(due_date)?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let mut store = EventStore::load(&repo.root).map_err(|e| e.to_string())?;
    let ev = Event {
        id: 0,
        title: title.to_string(),
        due_date: due,
        description: description.unwrap_or_default(),
        status: EventStatus::default(),
        created_at: Local::now(),
        auto_dev_requested: false,
    };
    let inserted = store.add(ev).clone();
    store.save(&repo.root).map_err(|e| e.to_string())?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    Ok(to_event_response(&inserted, &today))
}

#[tauri::command(async)]
fn update_event(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    event_id: u64,
    patch: EventPatch,
) -> Result<EventResponse, String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let mut store = EventStore::load(&repo.root).map_err(|e| e.to_string())?;

    // 중첩 Option: Some(..) 이면 적용, due_date 는 inner None 이면 지우기.
    let new_due = match patch.due_date {
        Some(inner) => Some(normalize_date_input(inner)?),
        None => None,
    };
    let new_status = match patch.status {
        Some(s) => Some(status_from_string(&s)?),
        None => None,
    };

    let ev = store
        .find_mut(event_id)
        .ok_or_else(|| foldersvn::tr!("이벤트를 찾을 수 없습니다: id={event_id}", "Event not found: id={event_id}"))?;

    if let Some(t) = patch.title {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            return Err(lang::pick("제목은 비어있을 수 없습니다.", "Title cannot be empty.").to_string());
        }
        ev.title = trimmed.to_string();
    }
    if let Some(d) = new_due {
        ev.due_date = d;
    }
    if let Some(desc) = patch.description {
        ev.description = desc;
    }
    if let Some(s) = new_status {
        ev.status = s;
    }
    if let Some(flag) = patch.auto_dev_requested {
        ev.auto_dev_requested = flag;
    }

    let snapshot_ev = ev.clone();
    store.save(&repo.root).map_err(|e| e.to_string())?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    Ok(to_event_response(&snapshot_ev, &today))
}

#[tauri::command(async)]
fn delete_event(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    event_id: u64,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let mut store = EventStore::load(&repo.root).map_err(|e| e.to_string())?;
    if !store.remove(event_id) {
        return Err(foldersvn::tr!("이벤트를 찾을 수 없습니다: id={event_id}", "Event not found: id={event_id}"));
    }
    store.save(&repo.root).map_err(|e| e.to_string())?;
    Ok(())
}

/// 2026-12-03: 모아보기의 날짜 하나. 회차나 메모가 있는 날만.
#[derive(Serialize)]
struct SnapshotDay {
    date: String,
    snapshot_count: usize,
    created: usize,
    modified: usize,
    deleted: usize,
    memo: Option<String>,
}

#[derive(Serialize)]
struct SnapshotDaysResponse {
    today: String,
    /// 2026-12-03: 최근 날짜부터.
    days: Vec<SnapshotDay>,
    /// 2026-12-03: 날짜 메모를 읽지 못한 원인.
    memo_error: Option<String>,
}

/// 2026-12-03: 회차나 메모가 있는 날짜를 모두 모은다. 회차 요약은 캐시를 쓰므로 회차 파일을 다시 읽지 않는다.
#[tauri::command(async)]
fn get_snapshot_days(project_path: String) -> Result<SnapshotDaysResponse, String> {
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let mut days: BTreeMap<String, SnapshotDay> = BTreeMap::new();
    let new_day = |date: &String| SnapshotDay {
        date: date.clone(),
        snapshot_count: 0,
        created: 0,
        modified: 0,
        deleted: 0,
        memo: None,
    };
    for (_, s) in &valid_snapshots(&repo) {
        let date = s.timestamp.format("%Y-%m-%d").to_string();
        let day = days.entry(date.clone()).or_insert_with(|| new_day(&date));
        day.snapshot_count += 1;
        day.created += s.counts.created;
        day.modified += s.counts.modified;
        day.deleted += s.counts.deleted;
    }
    let memo_error = match repo.day_notes() {
        Ok(notes) => {
            for (date, body) in notes {
                days.entry(date.clone()).or_insert_with(|| new_day(&date)).memo = Some(body.text);
            }
            None
        }
        Err(e) => Some(foldersvn::tr!("날짜 메모를 읽지 못했습니다.\n{e:#}", "Could not read date notes.\n{e:#}")),
    };
    Ok(SnapshotDaysResponse {
        today: Local::now().format("%Y-%m-%d").to_string(),
        days: days.into_values().rev().collect(),
        memo_error,
    })
}

#[tauri::command(async)]
fn set_day_note(
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
    date: String,
    text: String,
) -> Result<(), String> {
    let _op = watchers.operation()?;
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    repo.set_day_note(&date, &text).map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
struct ProjectCalendarResponse {
    year: i32,
    month: u32,
    today: String,
    dates: ProjectDatesResponse,
    days: BTreeMap<String, ProjectDayEntry>,
    events_this_month: Vec<EventResponse>,
    /// 일정 파일을 읽지 못한 원인. 값이 있으면 일정 목록은 비어 있다.
    events_error: Option<String>,
}

#[derive(Serialize)]
struct ProjectDayEntry {
    snapshot_count: usize,
    created: usize,
    modified: usize,
    deleted: usize,
    snapshots: Vec<ProjectDaySnapshot>,
    events: Vec<ProjectDayEvent>,
    /// 2026-12-03: 날짜 메모.
    memo: Option<String>,
}

impl ProjectDayEntry {
    fn empty() -> Self {
        Self {
            snapshot_count: 0,
            created: 0,
            modified: 0,
            deleted: 0,
            snapshots: Vec::new(),
            events: Vec::new(),
            memo: None,
        }
    }
}

#[derive(Serialize)]
struct ProjectDaySnapshot {
    id: u64,
    time: String,
    note: String,
    created: usize,
    modified: usize,
    deleted: usize,
    file_count: usize,
}

#[derive(Serialize)]
struct ProjectDayEvent {
    id: u64,
    title: String,
    status: String,
    d_day_from_today: Option<i64>,
}

#[tauri::command(async)]
fn get_project_calendar(
    project_path: String,
    year: i32,
    month: u32,
) -> Result<ProjectCalendarResponse, String> {
    if !(1..=12).contains(&month) {
        return Err(foldersvn::tr!("월 범위가 올바르지 않습니다: {month}", "Invalid month: {month}"));
    }
    let repo = Repo::open(&project_path).map_err(|e| e.to_string())?;
    let today = Local::now().format("%Y-%m-%d").to_string();

    let dates = project_dates_of(&repo, &today);

    // 스냅샷 집계
    let snaps = valid_snapshots(&repo);
    let mut days: BTreeMap<String, ProjectDayEntry> = BTreeMap::new();
    for (id, s) in &snaps {
        let t = s.timestamp;
        if t.year() != year || t.month() != month {
            continue;
        }
        let date_key = t.format("%Y-%m-%d").to_string();
        let entry = days.entry(date_key).or_insert_with(ProjectDayEntry::empty);
        entry.snapshot_count += 1;
        entry.created += s.counts.created;
        entry.modified += s.counts.modified;
        entry.deleted += s.counts.deleted;
        entry.snapshots.push(ProjectDaySnapshot {
            id: *id,
            time: t.format("%H:%M:%S").to_string(),
            note: s.note.clone(),
            created: s.counts.created,
            modified: s.counts.modified,
            deleted: s.counts.deleted,
            file_count: s.file_count,
        });
    }
    for entry in days.values_mut() {
        entry.snapshots.sort_by_key(|x| x.id);
    }

    // 이벤트 집계
    //  - 마감일 있음: 해당 월(YYYY-MM-) 과 일치하는 것만
    //  - 마감일 없음(미정): 어느 달을 보든 항상 포함 (언제 보든 잊지 않도록)
    // 일정 파일을 읽지 못해도 회차 달력은 보여주고, 일정 오류는 따로 알린다.
    let (store, events_error) = match EventStore::load(&repo.root) {
        Ok(store) => (store, None),
        Err(e) => (
            EventStore::default(),
            Some(foldersvn::tr!("일정 파일을 읽지 못해 일정을 표시하지 않았습니다.\n{e:#}", "Could not read the schedule file, so events are not shown.\n{e:#}")),
        ),
    };
    let month_prefix = format!("{year:04}-{month:02}-");
    let mut events_this_month: Vec<&Event> = store
        .events
        .iter()
        .filter(|e| match e.due_date.as_deref() {
            Some(d) => d.starts_with(&month_prefix),
            None => true,
        })
        .collect();
    // due_date 가 있는 것부터(오름차순), 미정은 맨 뒤로
    events_this_month.sort_by(|a, b| match (&a.due_date, &b.due_date) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.id.cmp(&b.id),
    });

    for e in &events_this_month {
        if let Some(due) = e.due_date.clone() {
            let entry = days.entry(due).or_insert_with(ProjectDayEntry::empty);
            entry.events.push(ProjectDayEvent {
                id: e.id,
                title: e.title.clone(),
                status: status_to_string(&e.status),
                d_day_from_today: e
                    .due_date
                    .as_deref()
                    .and_then(|d| d_day(&today, d)),
            });
        }
    }

    // 2026-12-03: 날짜 메모. 메모를 읽지 못해도 달력은 보여준다.
    let month_prefix_memo = format!("{year:04}-{month:02}-");
    for (date, body) in repo.day_notes().unwrap_or_default() {
        if date.starts_with(&month_prefix_memo) {
            days.entry(date).or_insert_with(ProjectDayEntry::empty).memo = Some(body.text);
        }
    }

    let events_this_month_resp: Vec<EventResponse> = events_this_month
        .iter()
        .map(|e| to_event_response(e, &today))
        .collect();

    Ok(ProjectCalendarResponse {
        year,
        month,
        today,
        dates,
        days,
        events_this_month: events_this_month_resp,
        events_error,
    })
}

// ============================================================================
// 중앙 저장소 (central storage) 전용 커맨드들
// ============================================================================

#[derive(Serialize)]
struct CentralConfigResponse {
    central_root: Option<String>,
    is_configured: bool,
}

#[derive(Serialize)]
struct LegacyProjectsSummary {
    legacy_count: usize,
    central_count: usize,
    total: usize,
}

#[derive(Serialize)]
struct CentralProjectResponse {
    id: String,
    display_name: String,
    source_path: String,
    created_at: String,
    exists_locally: bool,
    locally_linked: bool,
}

#[derive(Serialize)]
struct MigrationItem {
    project_path: String,
    project_id: Option<String>,
    skipped: bool,
    error: Option<String>,
}

#[tauri::command]
fn get_central_config() -> Result<CentralConfigResponse, String> {
    let cfg = CentralConfig::load().map_err(|e| e.to_string())?;
    let central_root = cfg
        .central_root
        .as_ref()
        .map(|p| p.display().to_string());
    let is_configured = cfg.is_configured();
    Ok(CentralConfigResponse {
        central_root,
        is_configured,
    })
}

/// 보관소 변경 전 확인 정보. 조회만 하며 디스크에 쓰지 않는다.
#[derive(Serialize)]
struct CentralChangePreview {
    path: String,
    same_path: bool,
    /// 이동하거나 새로 시작할 대상이 있어 사용자가 방식을 골라야 하는지 여부.
    needs_choice: bool,
    move_count: usize,
    restart_count: usize,
    total_bytes: u64,
    required_bytes: u64,
    free_bytes: Option<u64>,
    /// 이동할 수 없는 이유. 이동할 수 있으면 None.
    move_blocked: Option<String>,
    broken_paths: Vec<String>,
}

#[derive(Serialize)]
struct SetCentralOutcome {
    /// "noop" | "move" | "fresh"
    mode: String,
    processed: usize,
    /// 처리하지 못한 프로젝트와 이유.
    failed: Vec<String>,
    /// 이동은 끝났지만 지우지 못한 원본 폴더.
    leftovers: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CentralChangeMode {
    Move,
    Fresh,
}

struct CentralChange {
    new_root: PathBuf,
    old_root: Option<PathBuf>,
    registered: Vec<PathBuf>,
}

impl CentralChange {
    fn load(path: &str) -> Result<Self, String> {
        let new_root = std::fs::canonicalize(path.trim())
            .map_err(|e| foldersvn::tr!("선택한 폴더를 열 수 없습니다: {e}", "Cannot open the selected folder: {e}"))?;
        let registered = Registry::load().map_err(|e| e.to_string())?.projects;
        relocate::validate_central_location(&new_root, &registered).map_err(|e| e.to_string())?;
        let old_root = CentralConfig::load()
            .map_err(|e| e.to_string())?
            .central_root;
        Ok(Self {
            new_root,
            old_root,
            registered,
        })
    }

    fn same_path(&self) -> bool {
        self.old_root
            .as_ref()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .is_some_and(|p| p == self.new_root)
    }

    fn plan(&self) -> anyhow::Result<relocate::MovePlan> {
        relocate::plan_move(self.old_root.as_deref(), &self.new_root, &self.registered)
    }

    fn restart_targets(&self) -> Vec<&PathBuf> {
        self.registered
            .iter()
            .filter(|p| relocate::needs_restart(p, &self.new_root))
            .collect()
    }

    fn save_config(&self) -> anyhow::Result<()> {
        CentralConfig {
            central_root: Some(self.new_root.clone()),
        }
        .save()
    }
}

#[tauri::command(async)]
fn preview_central_change(path: String) -> Result<CentralChangePreview, String> {
    let change = CentralChange::load(&path)?;
    let same_path = change.same_path();
    let mut preview = CentralChangePreview {
        path: change.new_root.display().to_string(),
        same_path,
        needs_choice: false,
        move_count: 0,
        restart_count: change.restart_targets().len(),
        total_bytes: 0,
        required_bytes: 0,
        free_bytes: relocate::free_bytes(&change.new_root).ok(),
        move_blocked: None,
        broken_paths: Vec::new(),
    };
    if same_path {
        return Ok(preview);
    }

    match change.plan() {
        Ok(plan) => {
            preview.move_count = plan.projects.len();
            preview.total_bytes = plan.total_bytes;
            preview.required_bytes = plan.required_bytes;
            preview.broken_paths = plan
                .broken
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            preview.needs_choice = preview.move_count > 0 || preview.restart_count > 0;
            if plan.projects.is_empty() {
                preview.move_blocked = Some(lang::pick("이동할 수 있는 기존 데이터가 없습니다.", "There is no existing data that can be moved.").into());
            } else if plan.required_bytes > 0 {
                preview.move_blocked = match preview.free_bytes {
                    None => Some(lang::pick("새 보관소의 여유 공간을 확인할 수 없습니다.", "Cannot check free space in the new storage.").into()),
                    Some(free) if free < plan.required_bytes => {
                        Some(lang::pick("새 보관소의 여유 공간이 부족합니다.", "Not enough free space in the new storage.").into())
                    }
                    Some(_) => None,
                };
            }
        }
        Err(e) => {
            preview.needs_choice = true;
            preview.move_blocked = Some(format!("{e:#}"));
        }
    }
    Ok(preview)
}

#[tauri::command(async)]
fn set_central_root(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    path: String,
    mode: CentralChangeMode,
) -> Result<SetCentralOutcome, String> {
    watchers.run_exclusive(&app, || {
        with_progress(&app, lang::pick("보관소 변경", "Change storage").into(), || change_central_root(&path, mode))
    })
}

fn change_central_root(path: &str, mode: CentralChangeMode) -> Result<SetCentralOutcome, String> {
    let change = CentralChange::load(path)?;
    let mut outcome = SetCentralOutcome {
        mode: "noop".into(),
        processed: 0,
        failed: Vec::new(),
        leftovers: Vec::new(),
    };
    if change.same_path() {
        ensure_central_initialized(&change.new_root).map_err(|e| e.to_string())?;
        return Ok(outcome);
    }

    match mode {
        CentralChangeMode::Move => {
            let plan = change.plan().map_err(|e| format!("{e:#}"))?;
            if plan.projects.is_empty() {
                return Err(lang::pick("이동할 수 있는 기존 데이터가 없습니다.", "There is no existing data that can be moved.").into());
            }
            let moved = relocate::execute_move(&plan, &change.new_root, || change.save_config())
                .map_err(|e| format!("{e:#}"))?;
            outcome.mode = "move".into();
            outcome.processed = moved.moved;
            outcome.leftovers = moved
                .leftovers
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            outcome.failed = plan
                .broken
                .iter()
                .map(|p| foldersvn::tr!("{}: 기존 데이터를 찾을 수 없음", "{}: existing data not found", p.display()))
                .collect();
        }
        CentralChangeMode::Fresh => {
            refuse_existing_history(&change.new_root, &change.registered)?;
            let targets = change.restart_targets();
            ensure_central_initialized(&change.new_root).map_err(|e| e.to_string())?;
            change.save_config().map_err(|e| e.to_string())?;
            outcome.mode = "fresh".into();
            for project in targets {
                let name = project_name_from_path(project);
                match Repo::restart_in_central(
                    project,
                    &change.new_root,
                    &name,
                    "보관소 변경 후 첫 스냅샷",
                ) {
                    Ok(_) => outcome.processed += 1,
                    Err(e) => outcome
                        .failed
                        .push(format!("{}: {e:#}", project.display())),
                }
            }
        }
    }
    Ok(outcome)
}

// ────────────── 보관소를 찾을 수 없을 때 ──────────────

/// 지정된 보관소. 지정됐지만 찾을 수 없으면, 예전 위치에 새로 만들지 않도록 실패한다.
fn configured_root() -> Result<Option<PathBuf>, String> {
    let root = CentralConfig::load()
        .map_err(|e| e.to_string())?
        .central_root;
    match root {
        Some(root) if !central::is_central_root(&root) => Err(foldersvn::tr!(
            "중앙 보관소를 찾을 수 없습니다: {}\n보관소 위치를 먼저 선택하세요.",
            "Central storage not found: {}\nSelect the storage location first.",
            root.display()
        )),
        root => Ok(root),
    }
}

/// 기존 이력이 있는 보관소에서 새로 시작하면 이력이 나뉘므로 거부한다.
fn refuse_existing_history(root: &Path, registered: &[PathBuf]) -> Result<(), String> {
    let plan = relocate::plan_reconnect(root, registered).map_err(|e| format!("{e:#}"))?;
    if plan.projects.is_empty() {
        return Ok(());
    }
    Err(lang::pick("선택한 폴더에 기존 이력이 있습니다. 기존 이력에 연결하거나 다른 폴더를 선택하세요.", "The selected folder already has history. Connect to the existing history or select another folder.").into())
}

#[derive(Serialize)]
struct MissingStore {
    /// 지정된 보관소 위치.
    central_root: Option<String>,
    /// 지정된 보관소를 찾을 수 없는지 여부.
    central_missing: bool,
    /// 저장소 연결이 끊긴 프로젝트.
    projects: Vec<PathBuf>,
}

/// 아무것도 만들거나 바꾸지 않는다. 보관소를 옮기는 중에는 상태를 알 수 없으므로 None.
#[tauri::command(async)]
fn get_missing_store(
    watchers: tauri::State<'_, Watchers>,
) -> Result<Option<MissingStore>, String> {
    if watchers.busy.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let root = CentralConfig::load()
        .map_err(|e| e.to_string())?
        .central_root;
    let registered = Registry::load().map_err(|e| e.to_string())?.projects;
    let missing = MissingStore {
        central_missing: root.as_ref().is_some_and(|r| !central::is_central_root(r)),
        central_root: root.map(|r| r.display().to_string()),
        projects: relocate::missing_projects(&registered),
    };
    // 확인하는 동안 보관소 이동이 시작됐을 수 있다.
    Ok((!watchers.busy.load(Ordering::SeqCst)).then_some(missing))
}

#[tauri::command(async)]
fn preview_reconnect(path: String) -> Result<ReconnectPlan, String> {
    let registered = Registry::load().map_err(|e| e.to_string())?.projects;
    relocate::plan_reconnect(Path::new(&path), &registered).map_err(|e| format!("{e:#}"))
}

/// 데이터는 옮기지 않고 링크만 바꾼다. 감시를 다시 시작하면서 그동안의 변경도 확인한다.
#[tauri::command(async)]
fn reconnect_store(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    plan: ReconnectPlan,
    accept_missing: bool,
) -> Result<usize, String> {
    watchers.run_exclusive(&app, || {
        let registered = Registry::load().map_err(|e| e.to_string())?.projects;
        let config = CentralConfig::load().map_err(|e| e.to_string())?;
        relocate::execute_reconnect(&plan, &registered, accept_missing, || {
            match &config.central_root {
                // 정상인 보관소를 쓰고 있으면 프로젝트의 연결만 바꾼다.
                Some(root) if !central::is_central_root(root) => CentralConfig {
                    central_root: Some(plan.root.clone()),
                }
                .save(),
                _ => Ok(()),
            }
        })
        .map_err(|e| format!("{e:#}"))?;
        Ok(plan.projects.len())
    })
}

/// 연결이 끊긴 프로젝트만 첫 회차부터 새로 시작한다. 보관소를 찾을 수 없으면 새 보관소로 쓸
/// `path` 가 필요하고, 보관소가 있으면 그 보관소를 쓴다.
#[tauri::command(async)]
fn start_fresh_store(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    path: Option<String>,
) -> Result<SetCentralOutcome, String> {
    watchers.run_exclusive(&app, || {
        with_progress(&app, lang::pick("새 보관소 첫 스냅샷", "First snapshot in new storage").into(), || restart_missing(path))
    })
}

fn restart_missing(path: Option<String>) -> Result<SetCentralOutcome, String> {
    let registered = Registry::load().map_err(|e| e.to_string())?.projects;
    let current = CentralConfig::load()
        .map_err(|e| e.to_string())?
        .central_root
        .filter(|root| central::is_central_root(root));
    let targets = relocate::missing_projects(&registered);
    let (root, is_new) = match (current, path) {
        (Some(root), None) => (root, false),
        (None, Some(path)) => (CentralChange::load(&path)?.new_root, true),
        (Some(_), Some(_)) => {
            return Err(lang::pick("보관소를 다시 찾았습니다. 상태를 다시 확인하세요.", "Storage was found again. Check the status again.").into());
        }
        (None, None) => return Err(lang::pick("새 보관소로 쓸 폴더를 선택하세요.", "Select a folder to use as the new storage.").into()),
    };
    refuse_existing_history(&root, &registered)?;
    if is_new {
        ensure_central_initialized(&root).map_err(|e| format!("{e:#}"))?;
        CentralConfig {
            central_root: Some(root.clone()),
        }
        .save()
        .map_err(|e| format!("{e:#}"))?;
    }

    let mut outcome = SetCentralOutcome {
        mode: "fresh".into(),
        processed: 0,
        failed: Vec::new(),
        leftovers: Vec::new(),
    };
    for project in targets {
        let name = project_name_from_path(&project);
        match Repo::restart_in_central(&project, &root, &name, "새로 시작한 첫 스냅샷") {
            Ok(_) => outcome.processed += 1,
            Err(e) => outcome
                .failed
                .push(format!("{}: {e:#}", project.display())),
        }
    }
    Ok(outcome)
}

#[tauri::command]
fn clear_central_root() -> Result<(), String> {
    let cfg = CentralConfig { central_root: None };
    cfg.save().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn pick_central_folder(app: tauri::AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
    app.dialog().file().pick_folder(move |picked| {
        let s = picked.and_then(|p| p.into_path().ok()).map(|p| p.display().to_string());
        let _ = tx.send(s);
    });
    rx.await.ok().flatten()
}

/// 등록된 프로젝트들 중 아직 레거시(`.foldersvn/`) 모드인 것과 이미 중앙 모드인 것을 집계.
#[tauri::command]
fn count_projects_by_mode() -> Result<LegacyProjectsSummary, String> {
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let mut legacy = 0usize;
    let mut central = 0usize;
    for p in &reg.projects {
        if ProjectLink::path_in(p).exists() {
            central += 1;
        } else if p.join(FOLDERSVN_DIR).exists() {
            legacy += 1;
        }
    }
    Ok(LegacyProjectsSummary {
        legacy_count: legacy,
        central_count: central,
        total: reg.projects.len(),
    })
}

#[tauri::command(async)]
fn migrate_project_to_central(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    project_path: String,
) -> Result<String, String> {
    watchers.run_exclusive(&app, || migrate_project(project_path))
}

fn migrate_project(project_path: String) -> Result<String, String> {
    let root = configured_root()?
        .ok_or_else(|| lang::pick("중앙 저장소가 지정되지 않았습니다.", "Central storage is not set.").to_string())?;
    let p = PathBuf::from(&project_path);
    let display = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("untitled")
        .to_string();
    Repo::migrate_to_central(&p, &root, &display).map_err(|e| e.to_string())
}

/// 등록된 모든 레거시 프로젝트를 중앙 저장소로 일괄 이전.
#[tauri::command(async)]
fn migrate_all_to_central(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
) -> Result<Vec<MigrationItem>, String> {
    watchers.run_exclusive(&app, migrate_all_projects)
}

fn migrate_all_projects() -> Result<Vec<MigrationItem>, String> {
    let root = configured_root()?
        .ok_or_else(|| lang::pick("중앙 저장소가 지정되지 않았습니다.", "Central storage is not set.").to_string())?;
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    for p in &reg.projects {
        if ProjectLink::path_in(p).exists() {
            items.push(MigrationItem {
                project_path: p.display().to_string(),
                project_id: None,
                skipped: true,
                error: None,
            });
            continue;
        }
        if !p.join(FOLDERSVN_DIR).exists() {
            items.push(MigrationItem {
                project_path: p.display().to_string(),
                project_id: None,
                skipped: true,
                error: Some(lang::pick("초기화되지 않은 폴더", "Folder not initialized").into()),
            });
            continue;
        }
        let display = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .to_string();
        match Repo::migrate_to_central(p, &root, &display) {
            Ok(id) => items.push(MigrationItem {
                project_path: p.display().to_string(),
                project_id: Some(id),
                skipped: false,
                error: None,
            }),
            Err(e) => items.push(MigrationItem {
                project_path: p.display().to_string(),
                project_id: None,
                skipped: false,
                error: Some(e.to_string()),
            }),
        }
    }
    Ok(items)
}

#[tauri::command(async)]
fn scan_central_projects_cmd() -> Result<Vec<CentralProjectResponse>, String> {
    let root = configured_root()?
        .ok_or_else(|| lang::pick("중앙 저장소가 지정되지 않았습니다.", "Central storage is not set.").to_string())?;
    let metas = central::scan_central_projects(&root).map_err(|e| e.to_string())?;
    let reg = Registry::load().map_err(|e| e.to_string())?;
    let out = metas
        .into_iter()
        .map(|m: CentralProjectMeta| {
            let exists_locally = m.source_path.exists();
            // 레지스트리에 등록되어 있고, 그 경로의 .foldersvn-link 가 이 id 를 가리키면 연결됨
            let locally_linked = reg.projects.iter().any(|p| {
                ProjectLink::load(p)
                    .ok()
                    .flatten()
                    .map(|lk| lk.project_id == m.id)
                    .unwrap_or(false)
            });
            CentralProjectResponse {
                id: m.id,
                display_name: m.display_name,
                source_path: m.source_path.display().to_string(),
                created_at: m.created_at.to_rfc3339(),
                exists_locally,
                locally_linked,
            }
        })
        .collect();
    Ok(out)
}

/// 등록된 프로젝트는 폴더로, 원본 폴더가 없는 프로젝트는 보관소의 번호로 저장소를 연다.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ArchiveSource {
    Project(String),
    Central(String),
}

impl ArchiveSource {
    fn open(&self) -> Result<Archive, String> {
        match self {
            Self::Project(path) => {
                Repo::open(path).and_then(|repo| Archive::open(repo.storage_root()))
            }
            Self::Central(id) => {
                let root = CentralConfig::load()
                    .map_err(|e| e.to_string())?
                    .central_root
                    .ok_or(lang::pick("중앙 저장소가 지정되지 않았습니다.", "Central storage is not set."))?;
                Archive::open_central(&root, id)
            }
        }
        .map_err(|e| format!("{e:#}"))
    }
}

#[tauri::command(async)]
fn list_archive_snapshots(source: ArchiveSource) -> Result<Vec<SnapshotSummary>, String> {
    summarize_snapshots(&source.open()?.snapshots).map_err(|e| format!("{e:#}"))
}

#[tauri::command(async)]
fn plan_assembly(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    source: ArchiveSource,
    snapshot_id: u64,
) -> Result<AssemblyPlan, String> {
    let _op = watchers.operation()?;
    let archive = source.open()?;
    with_progress(&app, foldersvn::tr!("#{snapshot_id} 조각 검사", "Check pieces #{snapshot_id}"), || {
        archive.plan_assembly(snapshot_id)
    })
    .map_err(|e| format!("{e:#}"))
}

/// 조립한 폴더는 등록하지 않고 보관소에도 연결하지 않는다.
#[tauri::command(async)]
fn assemble_snapshot(
    app: tauri::AppHandle,
    watchers: tauri::State<'_, Watchers>,
    source: ArchiveSource,
    plan: AssemblyPlan,
    dest_path: String,
    skip_damaged: bool,
) -> Result<AssemblyOutcome, String> {
    let _task = watchers.begin_task()?;
    let archive = source.open()?;
    // 감시 중인 폴더나 보관소 안에 조립하면 조립한 파일이 다시 백업되거나 데이터와 섞인다.
    let mut keep_out = Registry::load().map_err(|e| e.to_string())?.projects;
    keep_out.extend(CentralConfig::load().map_err(|e| e.to_string())?.central_root);
    with_progress(&app, foldersvn::tr!("#{} 조립", "Assemble #{}", plan.snapshot_id), || {
        archive.assemble(&plan, Path::new(&dest_path), skip_damaged, &keep_out)
    })
    .map_err(|e| format!("{e:#}"))
}

// ────────────── 보관소 백업 ──────────────

/// 일정을 확인하는 간격.
const BACKUP_CHECK_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Default)]
struct StoreBackupTask {
    running: AtomicBool,
    cancel: AtomicBool,
    /// 막혀서 알린 마지막 예정 시각. 같은 예정 시각을 다시 시도하다 막혀도 다시 알리지 않는다.
    blocked_slot: Mutex<Option<chrono::NaiveDateTime>>,
}

/// `store-backup-changed` 이벤트 내용.
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoreBackupEvent {
    /// 백업을 시작했거나 상태가 바뀌었다. 화면은 상태를 다시 읽는다.
    Changed,
    /// 보관소 작업이나 종료가 진행 중이라 시작하지 못했다. 기록은 남기지 않는다.
    Blocked { message: String, scheduled: bool },
    /// 백업이 끝났다. `started` 는 기록의 `started` 와 같은 값이다.
    Finished {
        started: chrono::DateTime<Local>,
        ok: bool,
        error: Option<String>,
        /// 결과를 기록 파일에 남겼는지. false 면 기록 목록에 이 결과가 없다.
        recorded: bool,
    },
}

#[derive(Serialize)]
struct StoreBackupView {
    settings: BackupSettings,
    running: bool,
    next_run: Option<String>,
    history: Vec<BackupRecord>,
    log_path: Option<String>,
}

#[tauri::command(async)]
fn get_store_backup(task: tauri::State<'_, StoreBackupTask>) -> Result<StoreBackupView, String> {
    let settings = BackupSettings::load().map_err(|e| format!("{e:#}"))?;
    let mut history = BackupState::load().map_err(|e| format!("{e:#}"))?.history;
    history.truncate(20);
    let next_run = settings
        .next_slot(store_backup::now())
        .map(|slot| slot.format("%Y-%m-%d %H:%M").to_string());
    Ok(StoreBackupView {
        settings,
        running: task.running.load(Ordering::SeqCst),
        next_run,
        history,
        log_path: BackupState::log_path().ok().map(|p| p.display().to_string()),
    })
}

/// 저장한 시점 이전의 예정 시각은 놓친 것으로 보지 않는다.
#[tauri::command(async)]
fn save_store_backup(settings: BackupSettings) -> Result<BackupSettings, String> {
    let settings = settings.normalized().map_err(|e| format!("{e:#}"))?;
    if let Some(dest) = &settings.dest {
        if !dest.is_dir() {
            return Err(foldersvn::tr!("사본을 둘 폴더를 찾을 수 없습니다: {}", "Backup destination folder not found: {}", dest.display()));
        }
        // 실행할 때 거부될 위치는 저장할 때 미리 거부한다.
        let keep_out = Registry::load().map_err(|e| format!("{e:#}"))?.projects;
        let root = CentralConfig::load().map_err(|e| format!("{e:#}"))?.central_root;
        check_backup_dest(dest, &keep_out, root.as_deref())?;
    }
    settings.save().map_err(|e| format!("{e:#}"))?;
    let mut state = BackupState::load().map_err(|e| format!("{e:#}"))?;
    state.handled = Some(store_backup::now());
    state.save().map_err(|e| format!("{e:#}"))?;
    Ok(settings)
}

/// `store_backup::run_backup` 이 실행할 때 하는 위치 확인과 같다. 사본은 등록된 프로젝트나
/// 보관소 안에 둘 수 없고, 보관소를 품은 폴더에도 둘 수 없다.
fn check_backup_dest(dest: &Path, keep_out: &[PathBuf], store: Option<&Path>) -> Result<(), String> {
    // 네트워크 드라이브에서는 실제 경로 확인이 실패할 수 있으므로 입력한 경로도 함께 비교한다.
    let dest = std::path::absolute(dest).map_err(|e| e.to_string())?;
    let real_dest = std::fs::canonicalize(&dest).ok();
    let store = store.map(|s| std::fs::canonicalize(s).unwrap_or_else(|_| s.to_path_buf()));
    for dir in keep_out.iter().chain(store.as_ref()) {
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if dest.starts_with(&dir) || real_dest.as_ref().is_some_and(|d| d.starts_with(&dir)) {
            return Err(foldersvn::tr!(
                "보관소나 등록된 프로젝트 안에는 사본을 둘 수 없습니다: {}",
                "The copy cannot be placed inside storage or a registered project: {}",
                explorer_path(&dest)
            ));
        }
    }
    if let Some(store) = &store
        && (store.starts_with(&dest) || real_dest.as_ref().is_some_and(|d| store.starts_with(d)))
    {
        return Err(foldersvn::tr!(
            "보관소가 들어 있는 폴더에는 사본을 둘 수 없습니다: {}",
            "The copy cannot be placed in a folder that contains the storage: {}",
            explorer_path(&dest)
        ));
    }
    Ok(())
}

#[tauri::command]
fn run_store_backup_now(app: tauri::AppHandle) -> Result<(), String> {
    start_store_backup(&app, "manual", None)
}

#[tauri::command]
fn cancel_store_backup(task: tauri::State<'_, StoreBackupTask>) {
    task.cancel.store(true, Ordering::SeqCst);
}

/// 백업을 별도 스레드에서 시작한다. `slot` 은 일정에 따라 실행한 예정 시각이다.
fn start_store_backup(
    app: &tauri::AppHandle,
    trigger: &'static str,
    slot: Option<chrono::NaiveDateTime>,
) -> Result<(), String> {
    let task = app.state::<StoreBackupTask>();
    if task.running.swap(true, Ordering::SeqCst) {
        return Err(lang::pick("이미 보관소 백업 중입니다.", "Storage backup is already running.").into());
    }
    task.cancel.store(false, Ordering::SeqCst);
    let app = app.clone();
    std::thread::spawn(move || {
        foldersvn::parallel::mark_automatic_thread();
        let started = Local::now();
        let result = match run_store_backup(&app, trigger) {
            Ok(result) => result,
            Err(Blocked(message)) => {
                // 보관소 작업이 끝난 뒤 다음 확인 때 다시 시작하도록 예정 시각을 처리하지 않는다.
                let task = app.state::<StoreBackupTask>();
                task.running.store(false, Ordering::SeqCst);
                // 일정에 따른 백업은 20초마다 다시 시도하므로 예정 시각마다 한 번만 알린다.
                let announce = match slot {
                    None => true,
                    Some(slot) => {
                        let mut last = task.blocked_slot.lock().unwrap_or_else(|e| e.into_inner());
                        last.replace(slot) != Some(slot)
                    }
                };
                if announce {
                    let _ = app.emit(
                        "store-backup-changed",
                        StoreBackupEvent::Blocked { message, scheduled: slot.is_some() },
                    );
                }
                return;
            }
        };
        let settings = BackupSettings::load().unwrap_or_default();
        let (report, error) = match result {
            Ok(report) => (Some(report), None),
            Err(e) => (None, Some(e)),
        };
        let record = BackupRecord {
            started,
            finished: Local::now(),
            trigger: trigger.into(),
            mode: settings.mode,
            folder: report.as_ref().map(|r| r.folder.clone()).or(settings.dest),
            ok: error.is_none(),
            copied_files: report.as_ref().map_or(0, |r| r.copied_files),
            copied_bytes: report.as_ref().map_or(0, |r| r.copied_bytes),
            total_files: report.as_ref().map_or(0, |r| r.total_files),
            error: error.clone(),
        };
        let recorded = match BackupState::load() {
            Ok(mut state) => {
                state.record(record);
                if let Some(slot) = slot {
                    state.handled = state.handled.max(Some(slot));
                }
                state.save().is_ok()
            }
            Err(_) => false,
        };
        app.state::<StoreBackupTask>().running.store(false, Ordering::SeqCst);
        match &error {
            Some(error) => notify::show(
                lang::pick("보관소 백업 실패", "Storage backup failed"),
                &foldersvn::tr!("{} 설정에서 재시도할 수 있습니다.", "{} You can retry in Settings.", error.lines().next().unwrap_or_default()),
            ),
            // 직접 누른 백업은 화면에서 결과를 보므로 일정에 따른 백업만 알린다.
            None if trigger != "manual" => notify::show(
                lang::pick("보관소 백업 완료", "Storage backup complete"),
                lang::pick("보관소 사본을 만들었습니다.", "A copy of the storage was created."),
            ),
            None => {}
        }
        let _ = app.emit(
            "store-backup-changed",
            StoreBackupEvent::Finished { started, ok: error.is_none(), error, recorded },
        );
    });
    Ok(())
}

/// 보관소 작업이나 종료가 진행 중이라 백업을 시작하지 못했다.
struct Blocked(String);

fn run_store_backup(
    app: &tauri::AppHandle,
    trigger: &str,
) -> Result<Result<store_backup::BackupReport, String>, Blocked> {
    let watchers = app.state::<Watchers>();
    // 보관소를 옮기거나 앱을 끄는 중에는 시작하지 않는다.
    let _op = watchers.operation().map_err(Blocked)?;
    // 실제로 시작할 수 있을 때만 시작을 알린다. 막혔을 때 알리면 화면이 지난 결과를 다시 보여준다.
    let _ = app.emit("store-backup-changed", StoreBackupEvent::Changed);
    Ok(backup_store(app, trigger))
}

fn backup_store(app: &tauri::AppHandle, trigger: &str) -> Result<store_backup::BackupReport, String> {
    let settings = BackupSettings::load().map_err(|e| format!("{e:#}"))?;
    let root = configured_root()?.ok_or(lang::pick("중앙 보관소가 지정되지 않았습니다.", "Central storage is not set."))?;
    let keep_out = Registry::load().map_err(|e| e.to_string())?.projects;
    let cancel = &app.state::<StoreBackupTask>().cancel;
    run_with_progress(app, lang::pick("보관소 백업", "Storage backup").into(), trigger != "manual", || {
        store_backup::run_backup(&root, &settings, &keep_out, cancel)
    })
    .map_err(|e| format!("{e:#}"))
}

/// 앱이 켜져 있는 동안 일정을 확인해 백업을 시작한다.
fn spawn_backup_scheduler(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        loop {
            check_backup_schedule(&app);
            std::thread::sleep(BACKUP_CHECK_INTERVAL);
        }
    });
}

fn check_backup_schedule(app: &tauri::AppHandle) {
    if app.state::<StoreBackupTask>().running.load(Ordering::SeqCst) {
        return;
    }
    // 보관소 작업이나 종료가 진행 중이면 끝난 뒤 다음 확인에서 시작한다.
    if app.state::<Watchers>().operation().is_err() {
        return;
    }
    let (Ok(settings), Ok(mut state)) = (BackupSettings::load(), BackupState::load()) else {
        return;
    };
    let now = store_backup::now();
    let Some(handled) = state.handled else {
        // 처음 확인할 때는 그 전의 예정 시각을 놓친 것으로 보지 않는다.
        state.handled = Some(now);
        let _ = state.save();
        return;
    };
    match settings.decide(handled, now) {
        Decision::Wait => {}
        Decision::Skip(slot) => {
            state.handled = Some(slot);
            let _ = state.save();
        }
        Decision::Run(slot) => {
            let trigger = if now - slot > chrono::Duration::minutes(10) { "catch-up" } else { "schedule" };
            let _ = start_store_backup(app, trigger, Some(slot));
        }
    }
}

// ============================================================================

/// 감시를 시작하지 못했을 때 다시 시도하는 간격.
const WATCH_RESTART_DELAY: Duration = Duration::from_secs(30);

struct ProjectWatcher {
    stop: Arc<AtomicBool>,
    /// 켜면 파일 변경이 없어도 감시 스레드가 백업을 확인한다.
    check: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl ProjectWatcher {
    fn spawn(app: &tauri::AppHandle, project: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let check = Arc::new(AtomicBool::new(false));
        let (thread_stop, thread_check) = (stop.clone(), check.clone());
        let handle = app.clone();
        let thread = std::thread::spawn(move || {
            foldersvn::parallel::mark_automatic_thread();
            let watchers = handle.state::<Watchers>();
            let path_s = project.display().to_string();
            while !thread_stop.load(Ordering::Relaxed) {
                let result = Repo::open(&project).and_then(|repo| {
                    let name = project_name_from_path(&project);
                    let saving = SavingNotice::new(&handle, &project, &name);
                    let on_start = || saving.start();
                    watcher::watch_with_status(&repo, 3, &thread_stop, &thread_check, on_start, |event| {
                        let files = match event {
                            WatchEvent::Saved(id) => changed_files(&repo, id),
                            _ => None,
                        };
                        saving.finish(&event, files);
                        let failure = match event {
                            WatchEvent::Saved(id) => {
                                let _ = handle.emit("snapshot-created", (path_s.clone(), id));
                                None
                            }
                            WatchEvent::Unchanged => None,
                            WatchEvent::Failed(message) => Some(message),
                        };
                        watchers.set_failure(&handle, &project, failure);
                    })
                });
                let Err(e) = result else {
                    return;
                };
                let message = foldersvn::tr!("감시를 시작하지 못했습니다.\n{e:#}", "Could not start watching.\n{e:#}");
                watchers.set_failure(&handle, &project, Some(message));
                // 감시가 멈춘 동안의 변경은 이벤트가 없으므로 다시 시작하면 전체를 확인한다.
                thread_check.store(true, Ordering::Relaxed);
                let retry_at = Instant::now() + WATCH_RESTART_DELAY;
                while Instant::now() < retry_at && !thread_stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        });
        Self {
            stop,
            check,
            thread,
        }
    }
}

/// 보관소 작업이 진행 중인 스냅샷·복원이 끝나기를 기다리는 최대 시간.
const OPERATION_LOCK_TIMEOUT: Duration = Duration::from_secs(120);

/// 등록된 프로젝트의 감시 스레드. 각 스레드는 시작할 때 연 `Repo` 를 계속 쓰므로
/// 저장소 연결을 바꾸기 전에 모두 멈추고, 바꾼 뒤 다시 시작해야 한다.
#[derive(Default)]
struct Watchers {
    running: Mutex<BTreeMap<PathBuf, ProjectWatcher>>,
    /// 등록이나 저장소 변경 중에는 다른 등록·저장소 작업과 종료를 막는다.
    busy: AtomicBool,
    /// 스냅샷·복원은 읽기 잠금, 저장소 변경과 종료는 쓰기 잠금을 잡는다.
    operations: RwLock<()>,
    /// 쓰기 잠금을 기다리는 중. 켜져 있으면 새 읽기 잠금을 주지 않아, 읽기 작업이 이어져도
    /// 쓰기 잠금이 끝없이 밀리지 않는다.
    writer_waiting: AtomicBool,
    /// 마지막 백업이 실패한 프로젝트와 원인. 창이 숨겨져 있어도 다시 열면 볼 수 있게 보관한다.
    failures: Mutex<BTreeMap<PathBuf, String>>,
    /// 자동 스냅샷을 저장하고 있는 프로젝트.
    saving: Mutex<BTreeSet<PathBuf>>,
    /// `check_project_now` 로 확인하고 있는 프로젝트.
    checking: Mutex<BTreeSet<PathBuf>>,
}

/// 같은 대상의 작업이 겹치지 않게 한다. 범위를 벗어나면 대상을 목록에서 뺀다.
struct InFlight<'a> {
    set: &'a Mutex<BTreeSet<PathBuf>>,
    key: PathBuf,
}

impl<'a> InFlight<'a> {
    /// 이미 진행 중이면 None.
    fn begin(set: &'a Mutex<BTreeSet<PathBuf>>, key: PathBuf) -> Option<Self> {
        let inserted = set.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone());
        inserted.then_some(Self { set, key })
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.set.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

/// 2026-12-07: 변경 확인이 이보다 오래 걸리면 "오래 걸린 저장"으로 본다.
const SLOW_SNAPSHOT: Duration = Duration::from_secs(5);
/// 2026-12-03: 회차를 저장한 뒤 이 시간 동안 다음 저장이 없으면 알린다. 이어진 저장은 하나로 묶는다.
const SAVED_NOTICE_QUIET: Duration = Duration::from_secs(10);

/// 2026-12-03: 알리기를 기다리는 저장 회차.
#[derive(Default)]
struct PendingSaves {
    first: u64,
    last: u64,
    count: usize,
    /// 2026-12-03: 바뀐 파일 수의 합. 읽지 못한 회차는 더하지 않는다.
    files: usize,
}

struct SavingNotice {
    app: tauri::AppHandle,
    project: PathBuf,
    name: String,
    /// 저장을 시작할 때마다 늘어난다. 늦게 깨어난 타이머가 다음 저장을 알리지 않게 한다.
    round: Arc<AtomicU64>,
    /// 2026-12-07: 이번 확인이 SLOW_SNAPSHOT 보다 오래 걸렸는지.
    announced: Arc<AtomicBool>,
    /// 2026-12-03: 저장할 때마다 늘어난다. 묶음 타이머가 마지막 저장 뒤에만 알리게 한다.
    saves: Arc<AtomicU64>,
    pending: Arc<Mutex<PendingSaves>>,
}

impl SavingNotice {
    fn new(app: &tauri::AppHandle, project: &Path, name: &str) -> Self {
        Self {
            app: app.clone(),
            project: project.to_path_buf(),
            name: name.to_string(),
            round: Arc::new(AtomicU64::new(0)),
            announced: Arc::new(AtomicBool::new(false)),
            saves: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(PendingSaves::default())),
        }
    }

    fn start(&self) {
        let round = self.round.fetch_add(1, Ordering::SeqCst) + 1;
        self.announced.store(false, Ordering::SeqCst);
        let watchers = self.app.state::<Watchers>();
        watchers.saving.lock().unwrap_or_else(|e| e.into_inner()).insert(self.project.clone());
        watchers.update_tray(&self.app);
        let (current, announced) = (self.round.clone(), self.announced.clone());
        std::thread::spawn(move || {
            std::thread::sleep(SLOW_SNAPSHOT);
            // 2026-12-07: 확인 중에는 알리지 않는다. 오래 걸린 확인이었다는 표시만 남겨 "오래 걸릴 때만" 설정이 저장 완료를 알리게 한다.
            if current.load(Ordering::SeqCst) == round {
                announced.store(true, Ordering::SeqCst);
            }
        });
    }

    /// 2026-12-03: `files` 는 저장한 회차에서 바뀐 파일 수. 읽지 못했으면 None.
    fn finish(&self, event: &WatchEvent, files: Option<usize>) {
        // 다음 저장이 시작되기 전까지 타이머가 알리지 않게 한다.
        self.round.fetch_add(1, Ordering::SeqCst);
        let watchers = self.app.state::<Watchers>();
        watchers.saving.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.project);
        watchers.update_tray(&self.app);
        let announced = self.announced.swap(false, Ordering::SeqCst);
        // 2026-12-03: 실패는 실패 상태가 바뀔 때 따로 알린다. 바뀐 내용이 없으면 알리지 않는다.
        let WatchEvent::Saved(id) = *event else { return };
        match notify::NotifySettings::load().snapshot {
            notify::SnapshotNotify::Off => {}
            notify::SnapshotNotify::Slow => {
                if announced {
                    notify::show(&foldersvn::tr!("{} 스냅샷 저장 완료", "{} snapshot saved", self.name), &saved_text(id, id, 1, files));
                }
            }
            notify::SnapshotNotify::Always => self.queue_saved(id, files),
        }
    }

    /// 2026-12-03: 저장 알림을 모았다가 조용해지면 한 번에 띄운다.
    fn queue_saved(&self, id: u64, files: Option<usize>) {
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.count == 0 {
                pending.first = id;
            }
            pending.last = id;
            pending.count += 1;
            pending.files += files.unwrap_or(0);
        }
        let save = self.saves.fetch_add(1, Ordering::SeqCst) + 1;
        let (saves, pending, name) = (self.saves.clone(), self.pending.clone(), self.name.clone());
        std::thread::spawn(move || {
            std::thread::sleep(SAVED_NOTICE_QUIET);
            if saves.load(Ordering::SeqCst) != save {
                return;
            }
            let done = std::mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()));
            if done.count > 0 {
                let files = (done.files > 0).then_some(done.files);
                notify::show(
                    &foldersvn::tr!("{name} 스냅샷 저장", "{name} snapshot saved"),
                    &saved_text(done.first, done.last, done.count, files),
                );
            }
        });
    }
}

fn saved_text(first: u64, last: u64, count: usize, files: Option<usize>) -> String {
    let what = if count == 1 {
        foldersvn::tr!("회차 #{last}", "snapshot #{last}")
    } else {
        foldersvn::tr!("회차 #{first}~#{last} ({count}개)", "snapshots #{first}-#{last} ({count})")
    };
    match files {
        Some(n) => foldersvn::tr!("{what} 를 저장했습니다. 바뀐 파일 {n}개.", "Saved {what}. Changed files: {n}."),
        None => foldersvn::tr!("{what} 를 저장했습니다.", "Saved {what}."),
    }
}

#[tauri::command]
fn get_notify_enabled() -> bool {
    notify::NotifySettings::load().enabled
}

#[tauri::command(async)]
fn test_notify() -> Result<(), String> {
    notify::test().map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn set_notify_enabled(enabled: bool) -> Result<(), String> {
    notify::NotifySettings { enabled, ..notify::NotifySettings::load() }
        .save()
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn get_snapshot_notify() -> notify::SnapshotNotify {
    notify::NotifySettings::load().snapshot
}

#[tauri::command]
fn set_snapshot_notify(mode: notify::SnapshotNotify) -> Result<(), String> {
    notify::NotifySettings { snapshot: mode, ..notify::NotifySettings::load() }
        .save()
        .map_err(|e| format!("{e:#}"))
}

/// 범위를 벗어나면 작업 중 상태를 해제한다. 오류나 패닉이 나도 상태가 남지 않게 한다.
struct TaskGuard<'a>(&'a AtomicBool);

impl Drop for TaskGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Watchers {
    fn begin_task(&self) -> Result<TaskGuard<'_>, String> {
        if is_quitting() {
            return Err(lang::pick("종료하는 중입니다.", "FolderSVN is quitting.").into());
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(lang::pick("다른 작업이 진행 중입니다. 끝난 뒤 다시 시도하세요.", "Another task is in progress. Try again after it finishes.").into());
        }
        Ok(TaskGuard(&self.busy))
    }

    /// 스냅샷이나 복원을 시작한다. 저장소 변경이나 종료가 진행 중이면 시작하지 않는다.
    fn operation(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>, String> {
        let message = lang::pick("보관소 작업이나 종료가 진행 중입니다.", "A storage task or shutdown is in progress.");
        if self.writer_waiting.load(Ordering::SeqCst) {
            return Err(message.into());
        }
        self.operations.try_read().map_err(|_| message.to_string())
    }

    /// 감시 상태를 등록 목록에 맞춘다. 이미 감시 중인 프로젝트는 그대로 두므로
    /// 중복 감시가 생기지 않고, 해당 프로젝트의 해시 캐시도 유지된다.
    fn sync(&self, app: &tauri::AppHandle) {
        let Ok(reg) = Registry::load() else {
            return;
        };
        let registered = reg.projects.clone();
        let mut removed = Vec::new();
        {
            let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
            let stale: Vec<PathBuf> = running
                .iter()
                .filter(|(path, w)| !reg.projects.contains(*path) || w.thread.is_finished())
                .map(|(path, _)| path.clone())
                .collect();
            for path in stale {
                if let Some(w) = running.remove(&path) {
                    w.stop.store(true, Ordering::Relaxed);
                    removed.push(w);
                }
            }
            for project in reg.projects {
                running
                    .entry(project.clone())
                    .or_insert_with(|| ProjectWatcher::spawn(app, project));
            }
        }
        for w in removed {
            let _ = w.thread.join();
        }
        // 감시가 끝난 뒤에 지워야 등록 해제한 프로젝트의 실패 표시가 다시 생기지 않는다.
        self.update_failures(app, |failures| {
            failures.retain(|path, _| registered.contains(path));
        });
    }

    /// 2026-12-03: 한 프로젝트의 감시를 멈추고 스레드가 끝나기를 기다린다. 다시 시작은 `sync` 가 한다.
    fn stop_watching(&self, project: &Path) {
        let watcher = self.running.lock().unwrap_or_else(|e| e.into_inner()).remove(project);
        if let Some(w) = watcher {
            w.stop.store(true, Ordering::Relaxed);
            let _ = w.thread.join();
        }
    }

    fn update_failures(
        &self,
        app: &tauri::AppHandle,
        update: impl FnOnce(&mut BTreeMap<PathBuf, String>),
    ) {
        {
            let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
            let before = failures.clone();
            update(&mut failures);
            if *failures == before {
                return;
            }
        }
        let _ = app.emit("backup-status-changed", ());
        self.update_tray(app);
    }

    /// 트레이 아이콘에 마우스를 올리면 보이는 설명을 저장 중·실패 상태에 맞춘다.
    fn update_tray(&self, app: &tauri::AppHandle) {
        let handle = app.clone();
        // 감시 스레드가 화면 스레드를 기다리지 않도록 맡기기만 한다.
        let _ = app.run_on_main_thread(move || {
            let watchers = handle.state::<Watchers>();
            let failed = watchers.failures.lock().unwrap_or_else(|e| e.into_inner()).len();
            let saving: Vec<String> = watchers
                .saving
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|path| project_name_from_path(path))
                .collect();
            let mut text = "FolderSVN".to_string();
            if !saving.is_empty() {
                text.push_str(&foldersvn::tr!(" - {} 스냅샷 저장 중", " - saving snapshot: {}", saving.join(", ")));
            }
            if failed > 0 {
                text.push_str(&foldersvn::tr!(" - 백업 실패 {failed}개", " - backup failed: {failed}"));
            }
            if let Some(tray) = handle.tray_by_id(TRAY_ID) {
                let _ = tray.set_tooltip(Some(text));
            }
        });
    }

    /// 실패하기 시작했을 때만 알린다. 다시 시도하다 또 실패해도 알리지 않는다.
    fn set_failure(&self, app: &tauri::AppHandle, project: &Path, failure: Option<String>) {
        let mut newly_failed = false;
        self.update_failures(app, |failures| {
            match failure {
                Some(message) => {
                    newly_failed = failures.insert(project.to_path_buf(), message).is_none();
                }
                None => {
                    failures.remove(project);
                }
            };
        });
        if newly_failed {
            notify::show(
                &foldersvn::tr!("{} 백업 실패", "{} backup failed", project_name_from_path(project)),
                lang::pick("FolderSVN 을 열어 원인을 확인하세요. 성공할 때까지 자동으로 다시 시도합니다.", "Open FolderSVN to check the cause. It will retry automatically until it succeeds."),
            );
        }
    }

    /// 감시 스레드 밖에서 실행한 백업의 결과를 반영한다. 실패했으면 감시 스레드가 다시 시도한다.
    fn report_backup<T>(
        &self,
        app: &tauri::AppHandle,
        project: &Path,
        result: &anyhow::Result<T>,
    ) {
        let failure = result.as_ref().err().map(|e| format!("{e:#}"));
        self.set_failure_and_retry(app, project, failure);
    }

    fn report_scan(&self, app: &tauri::AppHandle, scan: &ScanResult) {
        for (project, message) in &scan.failed {
            self.set_failure_and_retry(app, Path::new(project), Some(message.clone()));
        }
    }

    fn set_failure_and_retry(
        &self,
        app: &tauri::AppHandle,
        project: &Path,
        failure: Option<String>,
    ) {
        let failed = failure.is_some();
        self.set_failure(app, project, failure);
        if failed {
            self.request_check(project);
        }
    }

    /// 파일 변경이 없어도 감시 스레드가 백업을 확인하게 한다.
    fn request_check(&self, project: &Path) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = running.get(project) {
            w.check.store(true, Ordering::Relaxed);
        }
    }

    fn signal_stop(&self) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        for w in running.values() {
            w.stop.store(true, Ordering::Relaxed);
        }
    }

    /// 중지 신호를 보내고 진행 중인 스냅샷이 끝날 때까지 기다린다.
    fn stop_and_wait(&self) {
        self.signal_stop();
        let watchers = std::mem::take(&mut *self.running.lock().unwrap_or_else(|e| e.into_inner()));
        for (_, w) in watchers {
            let _ = w.thread.join();
        }
    }

    fn run_exclusive<T>(
        &self,
        app: &tauri::AppHandle,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let task = self.begin_task()?;
        let operations = self.lock_operations(app)?;
        self.stop_and_wait();
        let result = work();
        self.sync(app);
        drop(operations);
        drop(task);
        // 감시가 멈춘 동안 바뀐 파일을 따로 확인한다. 잠금을 쥔 채 확인하면 그동안 다른 작업과
        // 종료가 모두 막힌다. 켤 때 확인을 끈 프로젝트는 전체를 읽지 않고 감시 스레드에 확인만
        // 맡긴다. 감시 스레드는 위의 `sync` 로 새로 시작했다.
        let (auto, all) = startup_targets();
        for project in all.iter().filter(|p| !auto.contains(p)) {
            self.request_check(project);
        }
        spawn_startup_scan(app.clone(), auto);
        result
    }

    /// 쓰기 잠금을 잡는다. 스냅샷과 복원은 끝날 때까지 기다리지만, 보관소 백업은 몇 시간이
    /// 걸릴 수 있으므로 기다리지 않고 거부한다. 백업은 시작 표시를 먼저 한 뒤 읽기 잠금을 잡으므로
    /// 기다리는 동안 매번 다시 확인한다.
    ///
    /// 기다리는 동안 새 읽기 잠금을 막는다. `OPERATION_LOCK_TIMEOUT` 안에 잡지 못하면 포기해,
    /// 작업 중 상태가 남아 앱을 끄지 못하는 일이 없게 한다.
    fn lock_operations(
        &self,
        app: &tauri::AppHandle,
    ) -> Result<std::sync::RwLockWriteGuard<'_, ()>, String> {
        let backup = &app.state::<StoreBackupTask>().running;
        self.writer_waiting.store(true, Ordering::SeqCst);
        let _waiting = TaskGuard(&self.writer_waiting);
        let deadline = Instant::now() + OPERATION_LOCK_TIMEOUT;
        loop {
            if backup.load(Ordering::SeqCst) {
                return Err(lang::pick("보관소 백업 중입니다. 백업이 끝나거나 멈춘 뒤 다시 시도하세요.", "Storage backup is running. Try again after it finishes or stops.").into());
            }
            match self.operations.try_write() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() >= deadline => {
                    return Err(foldersvn::tr!(
                        "진행 중인 스냅샷이나 복원이 {}분 안에 끝나지 않아 시작하지 않았습니다. 끝난 뒤 다시 시도하세요.",
                        "A snapshot or restore in progress did not finish within {} minutes, so this did not start. Try again after it finishes.",
                        OPERATION_LOCK_TIMEOUT.as_secs() / 60
                    ));
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

#[tauri::command]
fn list_backup_failures(watchers: tauri::State<'_, Watchers>) -> BTreeMap<String, String> {
    watchers
        .failures
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(path, message)| (path.display().to_string(), message.clone()))
        .collect()
}

#[tauri::command]
fn get_autostart() -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Autostart::default()
        .is_enabled(&exe)
        .map_err(|e| format!("{e:#}"))
}

/// 등록 경로는 화면에서 받지 않고 현재 실행 파일로 고정한다.
#[tauri::command]
fn set_autostart(enabled: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Autostart::default()
        .set_enabled(&exe, enabled)
        .map_err(|e| format!("{e:#}"))?;
    get_autostart()
}

const TRAY_ID: &str = "main";
const TRAY_OPEN: &str = "open";
const TRAY_QUIT: &str = "quit";
const TRAY_ABOUT: &str = "about";

fn show_main_window(app: &tauri::AppHandle) {
    // 트레이에서 다시 열 때도 잠금을 켜 두었으면 잠근 화면부터 보여준다.
    app.state::<AppLock>().lock(app);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// 2026-12-10: 종료를 시작했는지. 종료를 기다리는 동안에는 새 작업을 시작하지 않는다.
static QUITTING: AtomicBool = AtomicBool::new(false);

fn is_quitting() -> bool {
    QUITTING.load(Ordering::SeqCst)
}

/// 2026-12-10: 새 작업은 막고, 진행 중인 등록·보관소 작업·스냅샷·복원이 끝나면 종료한다.
/// 다시 누르면 같은 안내만 보인다.
fn request_quit(app: &tauri::AppHandle) {
    let _ = app.emit("app-quitting", ());
    if QUITTING.swap(true, Ordering::SeqCst) {
        return;
    }
    // 2026-12-10: 곧바로 꺼지지 않으면 창을 띄워 작업이 끝나기를 기다린다고 알린다.
    let notice = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800));
        show_main_window(&notice);
        let _ = notice.emit("app-quitting", ());
    });
    // 스냅샷이 끝나기를 기다리는 동안 화면이 멈추지 않도록 별도 스레드에서 처리한다.
    let app = app.clone();
    std::thread::spawn(move || {
        let watchers = app.state::<Watchers>();
        // 백업은 복사 중인 파일까지만 끝내고 멈춘다. 다음에 실행하면 이어서 한다.
        app.state::<StoreBackupTask>().cancel.store(true, Ordering::SeqCst);
        // 새 스냅샷과 복원은 시작하지 않는다.
        watchers.writer_waiting.store(true, Ordering::SeqCst);
        // 진행 중인 등록·보관소 작업이 끝나기를 기다린다.
        while watchers.busy.swap(true, Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        // 진행 중인 복원이 끝나기 전에 프로세스가 종료되면 파일이 일부만 복원될 수 있다.
        let _operations = watchers.operations.write().unwrap_or_else(|e| e.into_inner());
        watchers.stop_and_wait();
        clear_open_copies();
        app.exit(0);
    });
}

/// 2026-12-08: 트레이 메뉴. 언어를 바꾸면 다시 만든다.
fn tray_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let open = MenuItem::with_id(app, TRAY_OPEN, lang::pick("열기", "Open"), true, None::<&str>)?;
    let about = MenuItem::with_id(app, TRAY_ABOUT, lang::pick("프로그램 정보", "About"), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, TRAY_QUIT, lang::pick("종료", "Quit"), true, None::<&str>)?;
    Menu::with_items(app, &[&open, &about, &quit])
}

fn create_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let menu = tray_menu(app)?;

    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("FolderSVN")
        .menu(&menu)
        // 왼쪽 클릭에 메뉴가 열리면 더블클릭을 방해한다.
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            TRAY_OPEN => show_main_window(app),
            TRAY_ABOUT => {
                show_main_window(app);
                let _ = app.emit("show-about", ());
            }
            TRAY_QUIT => request_quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// 백업 작업이 사용자의 다른 프로그램과 CPU 를 다투지 않도록 프로세스 우선순위를 낮춘다.
/// 이후에 만드는 하위 프로세스(화면 표시용 WebView 포함)도 같은 우선순위를 물려받는다.
/// 바꾸지 못해도 실행에는 지장이 없으므로 무시한다.
fn lower_process_priority() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
        // SAFETY: 현재 프로세스의 의사 핸들은 닫을 필요가 없고 항상 유효하다.
        if let Err(e) = unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) } {
            eprintln!("[foldersvn] 우선순위 변경 실패: {e}");
        }
    }
}

fn main() {
    lower_process_priority();
    lang::set(load_language());
    tauri::Builder::default()
        // 이미 실행 중이면 새 프로세스는 종료되고 기존 창을 연다. 다른 플러그인보다 먼저 등록해야 한다.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            // 자동 실행이 겹친 경우에는 창을 띄우지 않는다.
            if !args.iter().any(|arg| arg == HIDDEN_ARG) {
                show_main_window(app);
            }
        }))
        .manage(Watchers::default())
        .manage(StoreBackupTask::default())
        .manage(AppLock::new())
        .manage(StartupCheck::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .invoke_handler(tauri::generate_handler![
            list_projects,
            get_pending_changes,
            find_previous_history,
            register_project,
            unregister_project,
            plan_source_move,
            move_project_source,
            list_snapshots,
            get_snapshot_detail,
            create_manual_snapshot,
            rollback_snapshot,
            rollback_selected_snapshot,
            list_guards,
            add_guard,
            remove_guard,
            preview_rollback,
            get_restore_status,
            undo_restore,
            redo_restore,
            resume_restore,
            get_store_backup,
            save_store_backup,
            run_store_backup_now,
            cancel_store_backup,
            cancel_restore,
            get_autostart,
            get_notify_enabled,
            set_notify_enabled,
            get_snapshot_notify,
            set_snapshot_notify,
            get_snapshot_days,
            set_day_note,
            test_notify,
            set_autostart,
            get_central_config,
            preview_central_change,
            set_central_root,
            clear_central_root,
            pick_central_folder,
            count_projects_by_mode,
            migrate_project_to_central,
            migrate_all_to_central,
            scan_central_projects_cmd,
            list_archive_snapshots,
            plan_assembly,
            assemble_snapshot,
            compare_snapshots,
            get_storage_usage,
            get_annotations,
            get_startup_check,
            get_project_colors,
            get_removal_info,
            export_snapshot_notes,
            get_app_version,
            get_recovered_files,
            get_mirror_warning,
            set_project_color,
            get_project_stages,
            get_language,
            set_language,
            set_project_stage,
            reorder_projects,
            run_startup_check,
            set_startup_mode,
            set_project_startup_check,
            check_project_now,
            set_note,
            set_mark,
            set_snapshot_note,
            add_exclusion,
            lock_status,
            unlock_app,
            lock_app,
            set_lock_pin,
            set_lock_options,
            plan_delete_snapshots,
            delete_snapshots,
            set_mirror_enabled,
            get_missing_store,
            preview_reconnect,
            reconnect_store,
            start_fresh_store,
            pick_folder,
            list_backup_failures,
            get_backup_scope,
            plan_baseline,
            confirm_baseline,
            set_excluded,
            get_file_diff,
            open_in_explorer,
            open_snapshot_file,
            open_folder,
            open_project_item,
            get_calendar_data,
            get_day_detail,
            now,
            get_project_dates,
            set_project_dates,
            set_project_display_name,
            list_events,
            add_event,
            update_event,
            delete_event,
            get_project_calendar,
        ])
        .setup(|app| {
            // 2026-12-10: 지난번에 꺼내 둔 회차 파일을 정리한다.
            std::thread::spawn(clear_open_copies);
            // 트레이를 만들지 못해도 앱은 실행한다. 이때 창을 닫으면 앱이 종료된다.
            let has_tray = match create_tray(app.handle()) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("[foldersvn] 트레이 생성 실패: {e}");
                    false
                }
            };
            // 자동 실행일 때만 창을 숨긴다. 트레이가 없으면 다시 열 방법이 없으므로 항상 띄운다.
            if !has_tray || !std::env::args().any(|arg| arg == HIDDEN_ARG) {
                show_main_window(app.handle());
            }
            // 2026-12-03: 중단된 원본소스 이관은 감시를 시작하기 전에 마무리한다. 경로가 바뀌므로 감시 대상이 달라진다.
            recover_source_move();
            // 감시를 먼저 시작해 스캔 중에 바뀐 파일도 놓치지 않는다.
            app.state::<Watchers>().sync(app.handle());
            spawn_backup_scheduler(app.handle().clone());
            // 꺼져 있던 동안의 변경을 저장한다. 자동 확인할 프로젝트가 많으면 화면에서 묻는다.
            let (auto, all) = startup_targets();
            match StartupSettings::load() {
                StartupMode::Ask if auto.len() >= STARTUP_ASK_LIMIT => {
                    app.state::<StartupCheck>().asking.store(true, Ordering::SeqCst);
                }
                StartupMode::Ask | StartupMode::Auto => spawn_startup_scan(app.handle().clone(), auto),
                StartupMode::All => spawn_startup_scan(app.handle().clone(), all),
                StartupMode::Skip => {}
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            let watchers = window.state::<Watchers>();
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    // 트레이가 있고 창을 숨기는 데 성공하면 앱은 계속 실행된다.
                    let hidden = window.app_handle().tray_by_id(TRAY_ID).is_some()
                        && window.hide().is_ok();
                    let working = watchers.busy.load(Ordering::SeqCst)
                        || watchers.operations.try_write().is_err();
                    if hidden || working {
                        api.prevent_close();
                    }
                }
                tauri::WindowEvent::Destroyed => watchers.signal_stop(),
                _ => {}
            }
        })
        .run(tauri::generate_context!())
        .expect("foldersvn-gui 실행 실패");
}

#[cfg(test)]
mod tests {
    use super::{
        InFlight, SnapEntry, StoreBackupEvent, SummaryCache, check_backup_dest, explorer_path,
        lock_wait_seconds, summarize_entries, write_replacing,
    };
    use foldersvn::metadata::{Snapshot, SnapshotStore};
    use std::sync::atomic::Ordering;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    #[test]
    fn lock_wait_grows_after_free_tries() {
        assert_eq!(lock_wait_seconds(1), None);
        assert_eq!(lock_wait_seconds(4), None);
        assert_eq!(lock_wait_seconds(5), Some(30));
        assert_eq!(lock_wait_seconds(7), Some(90));
    }

    #[test]
    fn in_flight_refuses_the_same_key_until_dropped() {
        let set = Mutex::new(BTreeSet::new());
        let first = InFlight::begin(&set, PathBuf::from(r"D:\a")).expect("first");
        assert!(InFlight::begin(&set, PathBuf::from(r"D:\a")).is_none());
        assert!(InFlight::begin(&set, PathBuf::from(r"D:\b")).is_some());
        drop(first);
        assert!(InFlight::begin(&set, PathBuf::from(r"D:\a")).is_some());
        assert!(set.lock().unwrap().is_empty());
    }

    #[test]
    fn backup_dest_must_stay_out_of_store_and_projects() {
        let base = std::env::temp_dir().join(format!("foldersvn-gui-dest-{}", std::process::id()));
        let store = base.join("store");
        let project = base.join("project");
        let outside = base.join("outside");
        for dir in [&store, &project, &outside, &store.join("inner"), &project.join("inner")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let keep_out = vec![project.clone()];
        assert!(check_backup_dest(&outside, &keep_out, Some(&store)).is_ok());
        assert!(check_backup_dest(&store.join("inner"), &keep_out, Some(&store)).is_err());
        assert!(check_backup_dest(&project.join("inner"), &keep_out, Some(&store)).is_err());
        assert!(check_backup_dest(&base, &keep_out, Some(&store)).is_err());
        assert!(check_backup_dest(&base, &[], None).is_ok());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn write_replacing_overwrites_without_leaving_tmp() {
        let dir = std::env::temp_dir().join(format!("foldersvn-gui-write-{}", std::process::id()));
        let path = dir.join("startup_check.json");
        write_replacing(&path, b"one").unwrap();
        write_replacing(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert!(!dir.join("startup_check.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn temp_snapshots(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("foldersvn-gui-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save_snapshot(store: &SnapshotStore, id: u64, parent: Option<u64>, files: &[&str]) {
        let mut snap = Snapshot::new(id, parent, format!("note {id}"));
        for f in files {
            snap.files.insert((*f).to_string(), format!("{id:064}"));
        }
        snap.changes.created = files.iter().map(|f| f.to_string()).collect();
        store.save(&snap).unwrap();
    }

    #[test]
    fn summary_cache_reads_each_snapshot_once() {
        let dir = temp_snapshots("summary-cache");
        let store = SnapshotStore::new(&dir);
        for id in 1..=200 {
            save_snapshot(&store, id, (id > 1).then(|| id - 1), &["a.txt", "b.txt"]);
        }
        let cache = SummaryCache::new();
        let parses = || cache.parses.load(Ordering::Relaxed);

        let first = cache.entries(&dir, &store, Some(1)).unwrap();
        assert_eq!(first.len(), 200);
        assert_eq!(parses(), 200);
        let second = cache.entries(&dir, &store, Some(1)).unwrap();
        assert_eq!(second.len(), 200);
        assert_eq!(parses(), 200, "second call must not re-read snapshot files");
        let (count, latest) = cache.latest(&dir, &store, Some(1)).unwrap();
        assert_eq!((count, latest.map(|i| i.note.clone())), (200, Some("note 200".to_string())));
        assert_eq!(parses(), 200);

        // 새 회차만 읽는다.
        save_snapshot(&store, 201, Some(200), &["a.txt"]);
        assert_eq!(cache.entries(&dir, &store, Some(1)).unwrap().len(), 201);
        assert_eq!(parses(), 201);

        // 지운 회차는 빠지고, 남은 직전 회차와 다시 센 값은 한 번만 계산한다.
        for name in ["00000200.json", "00000200.json.bak"] {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        let summarize = || {
            let entries = cache.entries(&dir, &store, Some(1)).unwrap();
            summarize_entries(entries, |id, base| cache.rebased(&dir, &store, Some(1), id, base)).unwrap()
        };
        let list = summarize();
        assert_eq!(list.len(), 200);
        assert_eq!((list[0].id, list[0].created, list[0].deleted), (201, 0, 1));
        let after_rebase = parses();
        assert_eq!(after_rebase, 203);
        summarize();
        assert_eq!(parses(), after_rebase);

        // 세대가 바뀌면 모두 다시 읽는다.
        cache.entries(&dir, &store, Some(2)).unwrap();
        assert_eq!(parses(), after_rebase + 200);

        // 다시 쓴 회차는 다시 읽는다.
        save_snapshot(&store, 1, None, &["only.txt"]);
        let entries = cache.entries(&dir, &store, Some(2)).unwrap();
        assert_eq!(parses(), after_rebase + 201);
        match &entries[0].1 {
            SnapEntry::Valid(info) => assert_eq!(info.file_count, 1),
            other => panic!("unexpected {other:?}"),
        }

        // 세대를 모르면 캐시하지 않는다.
        cache.entries(&dir, &store, None).unwrap();
        assert_eq!(parses(), after_rebase + 401);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_backup_events_carry_a_kind() {
        let blocked = serde_json::to_value(StoreBackupEvent::Blocked { message: "m".into(), scheduled: true }).unwrap();
        assert_eq!(blocked, serde_json::json!({ "kind": "blocked", "message": "m", "scheduled": true }));
        assert_eq!(serde_json::to_value(StoreBackupEvent::Changed).unwrap(), serde_json::json!({ "kind": "changed" }));
        let finished = serde_json::to_value(StoreBackupEvent::Finished {
            started: chrono::Local::now(),
            ok: false,
            error: Some("e".into()),
            recorded: true,
        })
        .unwrap();
        assert_eq!(finished["kind"], "finished");
        assert_eq!(finished["ok"], false);
        assert!(finished["started"].is_string());
    }

    #[test]
    fn explorer_paths_drop_the_verbatim_prefix() {
        assert_eq!(explorer_path(Path::new(r"\\?\D:\work\app\a.json")), r"D:\work\app\a.json");
        assert_eq!(explorer_path(Path::new(r"\\?\UNC\server\share\x")), r"\\server\share\x");
        assert_eq!(explorer_path(Path::new(r"D:\plain")), r"D:\plain");
    }
}
