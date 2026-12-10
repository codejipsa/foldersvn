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

/// 도구가 다시 만들 수 있는 산출물. 개발 서버가 계속 바꾸므로 프로젝트 설정과 관계없이
/// 스냅샷과 복원 대상에서 제외한다.
const GENERATED_DIRS: [&str; 5] = [".next", ".nuxt", ".svelte-kit", ".turbo", ".parcel-cache"];

/// 2026-12-10: 오피스 프로그램이 문서를 여는 동안 두는 잠금 파일과 저장할 때 잠깐 쓰는 임시 파일.
/// `~$문서.xlsx`(엑셀·워드·파워포인트 잠금), `~WRL0001.tmp`(워드), `ppt1A2B.tmp`(파워포인트),
/// `.~lock.문서#`(리브레오피스). 엑셀이 저장할 때 쓰는 확장자 없는 8글자 이름은 일반 파일과
/// 구분할 수 없어 넣지 않는다.
pub fn is_office_temp(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with("~$")
        || (name.starts_with('~') && lower.ends_with(".tmp"))
        || (lower.starts_with("ppt") && lower.ends_with(".tmp"))
        || (name.starts_with(".~lock.") && name.ends_with('#'))
}

/// `latest/` 에 마지막으로 반영한 스냅샷을 기록하는 파일. `latest/` 와 같은 폴더에 둔다.
const MIRROR_STATE_FILE: &str = "latest_state.json";

/// 복원하는 파일을 다 쓴 뒤 바꿔치기할 때 쓰는 임시 파일의 끝 이름. 스냅샷과 감시에서 뺀다.
pub const TEMP_SUFFIX: &str = ".foldersvn-tmp";

/// 같은 폴더에 동시에 임시 파일을 만들어도 겹치지 않게 하는 번호.
static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// CLI 와 GUI 가 같은 저장소를 동시에 바꾸지 않게 하는 잠금 파일.
const LOCK_FILE: &str = "storage.lock";

/// 오류 메시지에 표시할 최대 파일 수.
const MAX_LISTED_FILES: usize = 10;

use crate::scan_cache::{self, FileMeta};

/// 저장소별 작업 잠금. `Repo` 는 호출할 때마다 새로 열리므로 프로세스 전체에서 공유한다.
static STORAGE_LOCKS: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

/// 변경 개수 표시에만 쓰는 해시 캐시. blob 저장을 보장하지 않으므로 스냅샷에는 쓰지 않는다.
static STATUS_CACHE: Mutex<BTreeMap<PathBuf, BTreeMap<String, FileMeta>>> =
    Mutex::new(BTreeMap::new());

/// 프로젝트별 변경 개수 세기 잠금. 같은 프로젝트를 동시에 세면 같은 파일을 여러 번 읽으므로,
/// 뒤에 온 요청은 앞의 것이 끝나기를 기다렸다가 그 기록으로 빠르게 센다.
static COUNTING: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

/// 프로젝트별 롤백 미리보기 잠금. 미리보기는 모든 파일을 확인하므로 같은 프로젝트는 하나씩 한다.
static PREVIEWING: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

/// 프로젝트별 파일 기록 세대. `forget_scan_cache` 가 올린다. 같은 프로젝트를 연 다른 `Repo`
/// (감시 스레드처럼 오래 유지되는 것)는 세대가 바뀐 것을 보고 메모리 기록을 버린다. 기록을
/// 저장할 때도 이 잠금을 잡고 세대를 다시 확인하므로, 버리기 전에 시작한 스캔이 끝나면서 예전
/// 기록을 되살리지 못한다.
static CACHE_EPOCHS: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// latest 복사본을 갱신하지 못했을 때 원인을 남기는 파일. 갱신에 성공하면 지운다.
pub const MIRROR_WARNING_FILE: &str = "mirror_warning.txt";

fn cache_epoch(root: &Path) -> u64 {
    CACHE_EPOCHS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(root)
        .copied()
        .unwrap_or(0)
}

/// 세대가 `epoch` 그대로일 때만 `work` 를 실행한다. 실행하는 동안 세대는 바뀌지 않는다.
fn if_epoch_unchanged<T>(root: &Path, epoch: u64, work: impl FnOnce() -> T) -> Option<T> {
    let epochs = CACHE_EPOCHS.lock().unwrap_or_else(|e| e.into_inner());
    let same = epochs.get(root).copied().unwrap_or(0) == epoch;
    let result = same.then(work);
    drop(epochs);
    result
}

/// 스캔과 같은 방식으로 읽은 (수정 시각 ns, 크기).
fn file_stamp(md: &fs::Metadata) -> (i64, u64) {
    let mtime_ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    (mtime_ns, md.len())
}

/// 현재 상태를 저장한 뒤 바뀐 파일. 복원은 이 파일을 쓰지도 지우지도 않는다.
#[derive(Debug)]
struct ChangedAfterScan;

impl std::fmt::Display for ChangedAfterScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::lang::pick("현재 상태를 저장한 뒤 바뀐 파일이라 그대로 두었습니다", "This file changed after the current state was saved, so it was left as is"))
    }
}

impl std::error::Error for ChangedAfterScan {}

/// `gates` 에서 `root` 의 잠금을 꺼낸다. 잠금은 호출한 쪽이 잡는다.
fn gate_for(gates: &Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>, root: &Path) -> Arc<Mutex<()>> {
    gates
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(root.to_path_buf())
        .or_default()
        .clone()
}

/// 변경 개수 기록에 새로 확인한 해시를 더한다. 지금 없는 파일의 항목은 조회되지 않으므로 남겨 둔다.
fn merge_status(root: &Path, files: &BTreeMap<String, FileMeta>) {
    let mut status = STATUS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = status.entry(root.to_path_buf()).or_default();
    for (path, meta) in files {
        entry.insert(path.clone(), meta.clone());
    }
}

/// 두 기록을 합친다. 같은 파일이면 수정 시각이 늦은 쪽을, 같으면 `newer` 쪽을 쓴다.
/// 어느 항목이든 수정 시각과 크기가 지금 파일과 같을 때만 쓰인다.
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

/// 백업 데이터를 저장하지 않고 해시만 계산한다. 큰 파일도 메모리에 모두 올리지 않는다.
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
    /// 복원 방지로 보호되어 롤백 대상에서 자동 제외되는 경로들.
    /// UI 에서 체크박스 비활성 + 잠금 표시에 사용.
    #[serde(default)]
    pub protected: Vec<String>,
    #[serde(default)]
    pub folders_to_create: Vec<String>,
    /// 지울 빈 폴더. 파일을 지운 뒤 비게 되는 상위 폴더는 함께 지워지므로 넣지 않는다.
    #[serde(default)]
    pub folders_to_delete: Vec<String>,
    /// `to_create` 와 `to_modify` 중 백업 데이터가 손상됐거나 없어 복원할 수 없는 파일.
    #[serde(default)]
    pub damaged: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackOutcome {
    pub autosave_id: Option<u64>,
    /// 실제로 쓴 파일 수. 이미 스냅샷과 같은 파일은 다시 쓰지 않으므로 세지 않는다.
    pub restored: usize,
    /// 실제로 지운 파일 수.
    #[serde(default)]
    pub deleted: usize,
    /// 쓰거나 지우지 못한 파일과 원인. 비어 있지 않으면 일부만 복원된 상태다.
    #[serde(default)]
    pub failed: Vec<String>,
    /// 파일을 바꾸지 않고 끝난 이유처럼 화면에 함께 알릴 내용.
    #[serde(default)]
    pub notice: Option<String>,
}

/// `latest/` 의 현재 상태. 갱신을 시작할 때 지우고 끝난 뒤 다시 쓰므로, 파일이 없으면
/// 중간에 중단된 것으로 보고 `latest/` 전체를 검사한다.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MirrorState {
    snapshot_id: u64,
    /// 쓰거나 지우지 못해 다음 갱신 때 다시 처리할 파일.
    #[serde(default)]
    pending: BTreeSet<String>,
}

/// 프로젝트 폴더의 파일(경로 → 해시)과 모든 폴더.
#[derive(Default)]
struct Tree {
    files: BTreeMap<String, String>,
    folders: BTreeSet<String>,
    /// 파일별로 내용을 읽기 전에 확인한 (수정 시각 ns, 크기). 복원 직전에 바뀌었는지 확인한다.
    stamps: BTreeMap<String, (i64, u64)>,
}

impl Tree {
    /// 스캔할 때 확인한 `rel` 의 기록. 윈도우에서는 대소문자만 다른 이름이 같은 파일이므로,
    /// 같은 이름이 없으면 대소문자만 다른 이름의 기록을 쓴다.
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

    /// `path` 에 지금 무언가 있으면 스캔할 때와 같은 파일인지 확인한다. 지금 있는지를 반환한다.
    /// 스캔할 때 없던 것이 생겼거나 수정 시각이나 크기가 달라졌으면 `ChangedAfterScan` 으로 실패한다.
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
    /// 읽지 못한 파일이 있으면 실패한다. 빠진 채로 저장하면 삭제된 파일로 기록된다.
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
    /// 2026-12-04: 유지보수 기간. 없으면 유지보수를 기록하지 않은 프로젝트다.
    #[serde(default)]
    pub maintenance: Option<Maintenance>,
    /// 2026-12-04: 인수인계 기록. 적은 순서대로 둔다.
    #[serde(default)]
    pub handovers: Vec<Handover>,
}

/// 2026-12-04: `start` 가 없으면 개발 종료일부터, `end` 가 없으면 오늘까지 이어지는 것으로 본다.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Maintenance {
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub end: Option<String>,
}

/// 2026-12-04: 담당자 `from` 이 `to` 에게 `date` 에 넘긴 기록.
/// `kind` 는 "give"(내가 넘겨줌) 또는 "take"(내가 넘겨받음). 비어 있으면 넘겨줌으로 본다.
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
    /// 스냅샷·오브젝트·config.json 이 실제로 놓이는 디렉터리.
    /// 레거시: `{root}/.foldersvn/`, 중앙: `{central_root}/projects/{uuid}/`.
    storage_root: PathBuf,
    pub config: Config,
    pub objects: ObjectStore,
    pub snapshots: SnapshotStore,
    /// (path → (mtime_ns, size, hash)) 메모리 캐시. 변경 없는 파일 재해시 방지.
    /// 프로세스 수명 동안만 유지 — 재시작 시 첫 스냅샷만 느리고 이후는 빠름.
    file_meta_cache: Mutex<BTreeMap<String, (i64, u64, String)>>,
    /// `file_meta_cache` 를 만들 때의 `BackupPolicy::objects_generation`.
    cache_generation: Mutex<u64>,
    /// 보관소에 저장된 기록을 이미 읽었거나, 읽지 않기로 했는지.
    cache_loaded: std::sync::atomic::AtomicBool,
    /// `latest/` 에 마지막으로 반영한 스냅샷 번호와 파일 목록. 다른 `Repo` 가 갱신했을 수 있으므로
    /// 디스크에 기록된 번호와 같을 때만 쓴다.
    mirror_cache: Mutex<Option<(u64, BTreeMap<String, String>)>>,
    /// `file_meta_cache` 가 따르는 `CACHE_EPOCHS` 의 세대.
    cache_epoch: Mutex<u64>,
    /// 다음 스캔에서 기록과 상관없이 내용을 다시 읽을 파일. 선택 복원 직전 보존에 쓴다.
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

    /// 지정된 storage_dir 에 objects/snapshots/config.json 스캐폴드를 만든다.
    /// project_name 은 root 폴더명을 기본으로 사용.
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

    /// 2026-12-10: 회차의 파일 하나를 `dir` 아래 새 폴더에 원래 이름으로 꺼내고 읽기 전용으로 둔다.
    /// 원본 폴더와 보관소는 바꾸지 않는다. 데이터가 손상됐으면 만든 파일을 지우고 실패한다.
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

        // 하위 호환: 과거 .aisvn/ 또는 .aisvn-link 가 남아있으면 새 이름으로 자동 이전
        migrate_legacy_names(&root);

        // 2026-12-10: 등록된 폴더에서 연결 파일이 없어졌으면 보관소에서 찾아 다시 만든다.
        let link_path = ProjectLink::path_in(&root);
        if !link_path.exists() && !root.join(FOLDERSVN_DIR).exists() {
            let _ = crate::central::repair_lost_link(&root);
        }

        // 1) 중앙 모드: `.foldersvn-link` 가 있으면 그쪽을 storage_root 로 사용.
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

        // 2) 레거시 모드: `.foldersvn/` 이 있으면 그걸 사용.
        let foldersvn = root.join(FOLDERSVN_DIR);
        if foldersvn.exists() {
            return Self::open_at(root, foldersvn);
        }

        // 3) 둘 다 없음 → 미초기화.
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

    /// 현재 Repo 의 실제 저장 디렉터리. 레거시면 `{root}/.foldersvn`, 중앙이면
    /// `{central_root}/projects/{uuid}/`.
    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    /// 저장소가 없으면 기본값을 쓰지 않고 실패한다. 저장소를 쓰는 작업은 모두 이 설정을 읽으므로,
    /// 옮겨진 저장소를 예전 위치에 새로 만들지 않게 된다.
    pub fn policy(&self) -> Result<BackupPolicy> {
        if !storage_exists(&self.storage_root) {
            bail!("{}", crate::tr!("보관소를 찾을 수 없습니다: {:?}", "Cannot find the storage: {:?}", self.storage_root));
        }
        BackupPolicy::load(&self.storage_root)
    }

    /// 프로젝트 루트 기준 상대 경로. 항상 '/' 로 구분한다.
    pub(crate) fn relative(&self, path: &Path) -> Result<String> {
        let rel = path.strip_prefix(&self.root).context("strip_prefix")?;
        Ok(rel.to_string_lossy().replace('\\', "/"))
    }

    /// 쓰는 도중 멈춰도 config.json 이 비거나 잘리지 않도록 임시 파일에 쓰고 바꿔치기한다.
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

    /// 중간에 멈춘 롤백이 있으면 실패한다. 멈춘 롤백을 이어서 하거나 되돌리기 전에 복원 범위나
    /// 프로젝트 폴더를 바꾸는 작업이 먼저 확인한다.
    pub fn ensure_no_pending_restore(&self) -> Result<()> {
        crate::guard::ensure_no_pending_restore(&self.storage_root)
    }

    pub fn update_dates(&mut self, start: Option<String>, end: Option<String>) -> Result<()> {
        self.config.start_date = start;
        self.config.end_date = end;
        self.save_config()
    }

    /// 2026-12-04: 유지보수 기간과 인수인계 기록을 함께 바꾼다.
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

    /// 표시용 이름. display_name 이 있으면 그것, 없으면 project_name.
    pub fn effective_display_name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.project_name)
    }

    /// 같은 저장소의 스냅샷·복원 작업을 한 번에 하나씩 실행한다.
    /// 복원이 내부에서 스냅샷을 만들 수 있도록 같은 스레드의 중첩 호출은 허용한다.
    pub fn exclusive<T>(&self, work: impl FnOnce() -> T) -> T {
        with_storage_lock(&self.storage_root, work)
    }

    pub fn is_ignored_name(&self, name: &str) -> bool {
        // 중앙 저장소 포인터는 항상 무시 (레거시 config 하위호환).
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

    /// 디스크 순회하며 (mtime, size) 일치 파일은 캐시된 해시 재사용.
    /// 변경된 파일만 fs::read + SHA256 + blob save → 매 변경마다 비용 폭락.
    /// 프로세스 수명 동안 캐시 유지. 재시작 시 첫 스캔만 풀비용이고 이후는 빠름.
    /// 두 번째 값은 이번에 보관소에 저장된 기록을 읽어 썼는지다.
    fn scan_with_cache(&self) -> Result<(Tree, bool)> {
        let policy = self.policy()?;
        let mut from_disk = false;
        // 다른 `Repo` 가 기록을 버렸으면 이 `Repo` 의 메모리 기록도 버리고 모든 파일을 다시 읽는다.
        let epoch = cache_epoch(&self.root);
        {
            let mut own = self.cache_epoch.lock().unwrap();
            if *own != epoch {
                self.file_meta_cache.lock().unwrap().clear();
                self.cache_loaded.store(true, std::sync::atomic::Ordering::SeqCst);
                *own = epoch;
            }
        }
        // 앱을 다시 켠 뒤 처음 확인할 때는 보관소에 저장해 둔 기록을 쓴다.
        if !self.cache_loaded.swap(true, std::sync::atomic::Ordering::SeqCst)
            && let Some(files) = scan_cache::load(&self.storage_root, policy.objects_generation)
        {
            *self.file_meta_cache.lock().unwrap() = files;
            *self.cache_generation.lock().unwrap() = policy.objects_generation;
            from_disk = true;
        }
        {
            // 백업 데이터가 지워진 뒤에는 캐시의 해시가 없는 데이터를 가리킬 수 있다.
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
        // 스캔하는 동안 기록을 버렸으면 예전 기록에서 온 해시가 섞였을 수 있으므로 남기지 않는다.
        let cache = std::mem::take(&mut scan.cache);
        let kept = if_epoch_unchanged(&self.root, epoch, || {
            // 일부 파일을 읽지 못해도 캐시는 남겨, 다시 시도할 때 모든 파일을 읽지 않게 한다.
            if cache != old_cache {
                // 기록을 저장하지 못해도 다음에 켤 때 다시 읽을 뿐이므로 백업은 계속한다.
                let _ = scan_cache::save(&self.storage_root, policy.objects_generation, &cache);
            }
            // 방금 확인한 해시로 변경 개수를 세면 같은 파일을 다시 읽지 않는다.
            merge_status(&self.root, &cache);
            *self.file_meta_cache.lock().unwrap() = cache;
        });
        if kept.is_none() {
            self.file_meta_cache.lock().unwrap().clear();
        }
        Ok((scan.into_tree()?, from_disk))
    }

    /// 새 회차에 넣을 파일과 직전 회차를 읽는다. 저장소가 다른 사본으로 바뀌면 캐시의 데이터가
    /// 없을 수 있으므로, 직전 회차에 없던 데이터는 실제로 있는지 확인하고 없으면 다시 저장한다.
    /// 보관소에 저장된 기록을 처음 쓴 경우에는 기록을 남긴 뒤 백업 데이터가 바뀌었을 수 있으므로
    /// 모든 데이터를 확인한다.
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

    /// 제외 대상을 건너뛰며 프로젝트 폴더를 순회한다.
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

    /// 스캔할 파일 수와 용량을 센다. 세는 동안에도 찾은 파일을 알린다.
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

    /// 캐시와 수정 시각 또는 크기가 다른 파일만 읽어 `hash_file` 로 처리한다.
    /// 읽지 못한 파일은 모아서 돌려주고 나머지를 계속 처리한다.
    fn scan_hashes(
        &self,
        old_cache: &BTreeMap<String, FileMeta>,
        excluded: &PathFilter,
        hash_file: impl Fn(&Path, u64) -> Result<String, SaveFileError> + Sync,
    ) -> Result<Scan> {
        // 감시 중 자동으로 도는 작업이므로 다른 프로그램의 CPU 와 디스크 사용을 앞세운다.
        let _background = parallel::background();
        let mut scan = Scan::default();
        let mut changed = Vec::new();

        // 전체를 두 번 순회하는 비용은 진행률을 표시할 때만 든다.
        let mut amount = Amount::default();
        if progress::is_active() {
            amount = self.measure_with_progress(excluded);
        }
        progress::report(Phase::Scan, &amount, "");

        for entry in self.walk(excluded) {
            let entry = match entry {
                Ok(entry) => entry,
                // 프로젝트 폴더 자체를 열 수 없으면 더 처리할 파일이 없다.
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

            // 폴더 목록의 크기·시각은 다른 프로그램이 연 파일에서 늦게 바뀔 수 있으므로 파일에서
            // 직접 읽는다. 복원 직전 확인도 같은 방법을 쓰므로 바뀌지 않은 파일을 바뀐 것으로 보지 않는다.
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
                // 캐시 히트 — 파일 안 읽고, 해시 안 돌리고, blob save 도 안 함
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

        // 바뀐 파일은 여러 개를 동시에 읽고 저장한다. 결과는 끝나는 순서대로 받는다.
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
                // 세는 동안과 확인하는 동안 파일이 달라질 수 있으므로 전체 값을 넘지 않게 한다.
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

    /// 모든 파일을 실제로 읽어 해시를 계산한다. 복원 판단에 쓰이므로 캐시를 사용하지 않는다.
    fn current_tree(&self) -> Result<Tree> {
        let excluded = self.policy()?.filter();
        self.scan_hashes(&BTreeMap::new(), &excluded, hash_only)?
            .into_tree()
    }

    /// 미리보기용 현재 상태. 이 프로세스에서 확인한 해시 중 수정 시각과 크기가 같은 파일은 다시
    /// 읽지 않는다. 확인한 해시는 변경 개수 기록에 더한다.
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

    /// 현재 파일 상태와 최신 스냅샷을 비교해 변경 요약 반환.
    /// 스냅샷이 없으면 전체를 신규로 간주.
    pub fn diff_against_latest(&self) -> Result<FileChanges> {
        let latest = self.snapshots.latest()?;
        let current = self.current_tree()?;
        let excluded = self.policy()?.filter();
        Ok(changes_since(latest.as_ref(), &current, &excluded))
    }

    /// 최신 스냅샷 이후 달라진 파일과 폴더 수. 수정 시각과 크기가 같은 파일은 다시 읽지 않는다.
    /// 앱을 켤 때 꺼져 있던 동안의 변경을 확인할지 정한다.
    pub fn set_startup_check(&self, enabled: bool) -> Result<()> {
        self.exclusive(|| {
            let mut policy = self.policy()?;
            policy.skip_startup_check = !enabled;
            policy.save(&self.storage_root)
        })
    }

    /// 저장해 둔 파일 기록을 버린다. 다음 확인은 모든 파일을 다시 읽는다(정밀 검사).
    /// 같은 프로젝트를 연 다른 `Repo` 도 다음 확인에서 메모리 기록을 버린다.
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
        // 기록을 읽기 전에 세대를 잡아야, 그 사이 정밀 검사로 버린 기록을 다시 쓰지 않는다.
        let epoch = cache_epoch(&self.root);
        let old = self.status_seed(policy.objects_generation);
        let excluded = policy.filter();
        let mut scan = self.scan_hashes(&old, &excluded, hash_only)?;
        let cache = std::mem::take(&mut scan.cache);
        // 세는 동안 기록을 버렸으면 예전 기록에서 온 해시가 섞였을 수 있으므로 남기지 않는다.
        if_epoch_unchanged(&self.root, epoch, || {
            if cache != old {
                // 저장하지 못해도 다음에 다시 읽을 뿐이다.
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

    /// 변경 개수를 셀 때 시작할 기록. 이 프로세스에서 이미 확인했으면 메모리 기록을, 아니면 지난번에
    /// 센 기록과 회차를 저장하며 남긴 기록을 합친 것을 쓴다. 메모리 기록은 회차 저장과 개수 세기가
    /// 모두 채우므로 지금 파일 전체를 담고 있다.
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

    /// scan 결과를 받아 Snapshot 을 실제로 디스크에 기록. 중복 스캔 방지용 내부 공통.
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

        // 원본 폴더 미러 갱신 — foldersvn 이 작동 안 해도 탐색기로 복원 가능.
        // 실패해도 스냅샷 자체는 성공으로 처리(blob 저장이 핵심이고 미러는 보조).
        // 실패 원인은 `mirror_warning` 으로 읽을 수 있게 남는다.
        let _ = self.sync_latest_mirror(&snap);

        Ok(id)
    }

    /// `{storage_root}/latest/` 를 지정된 스냅샷의 파일 구조로 증분 동기화.
    /// 블롭 저장소(`objects/`) 와 별도로, 사용자가 foldersvn 없이도 윈도우 탐색기만으로
    /// 원본 파일 구조를 바로 볼 수 있게 하는 안전장치.
    ///
    /// `latest/` 에 마지막으로 반영한 스냅샷과 비교해 달라진 파일만 쓰고 지운다. 그 기록이 없거나
    /// 해당 스냅샷을 읽을 수 없으면 `latest/` 의 파일을 모두 검사한다.
    /// 결과는 `mirror_warning` 으로도 남는다. 실패하면 원인을 기록하고, 성공하면 기록을 지운다.
    pub fn sync_latest_mirror(&self, snap: &Snapshot) -> Result<()> {
        self.exclusive(|| {
            let result = self.sync_latest_mirror_locked(snap);
            self.record_mirror_result(&result);
            result
        })
    }

    /// latest 복사본을 마지막으로 갱신할 때 실패했으면 그 원인. 백업 회차는 저장됐지만 탐색기로 볼
    /// 수 있는 사본이 최신이 아니라는 뜻이다. 다음 갱신이 성공하면 None 이 된다.
    pub fn mirror_warning(&self) -> Option<String> {
        let text = fs::read_to_string(self.storage_root.join(MIRROR_WARNING_FILE)).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    /// 기록하지 못해도 백업 회차에는 영향이 없으므로 무시한다.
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
        // 기록을 먼저 지워, 갱신 중 중단되면 다음에 전체를 검사하게 한다.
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

        // 1) 남아 있을 수 있는 파일 중 스냅샷에 없는 것을 삭제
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

        // 2) 내용이 다르거나 확인이 필요한 파일만 쓰기
        let mut amount = Amount {
            total_files: snap.files.len() as u64,
            ..Default::default()
        };
        progress::report(Phase::Mirror, &amount, "");
        // 직전 반영 기록이 있으면 바뀐 파일만 고른다. 없으면 모든 파일을 읽어 비교해야 한다.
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

        // 3) 반영한 스냅샷 기록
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

    /// 다음 갱신 때 `latest/` 를 전체 검사하게 한다.
    pub(crate) fn reset_mirror_state(&self) -> Result<()> {
        remove_if_exists(&self.storage_root.join(MIRROR_STATE_FILE))
    }

    fn load_mirror_state(&self) -> Option<MirrorState> {
        let bytes = fs::read(self.storage_root.join(MIRROR_STATE_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// 백업 데이터를 `base` 아래에 쓰고 크기를 반환한다.
    /// 백업 데이터를 메모리에 모두 올리지 않고 같은 폴더의 임시 파일에 복사하면서 해시를 검사한 뒤
    /// 바꿔치기한다. 중간에 멈춰도 반쯤 쓰인 파일이 남지 않는다. `durable` 이면 디스크에 기록된
    /// 것을 확인한 뒤 바꾼다. `check` 는 바꿔치기 직전에 대상 경로로 호출하며, 실패하면 대상을
    /// 건드리지 않는다.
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
            // 복사하는 동안 대상이 바뀌었을 수 있으므로 바꾸기 직전에 확인한다.
            check(&dest)?;
            fs::rename(&tmp, &dest).with_context(|| format!("rename {tmp:?}"))?;
            Ok(size)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    /// 현재 최신 스냅샷 기준으로 미러 재동기화. 스냅샷이 없으면 미러를 깨끗이 비움.
    /// 외부 조작으로 미러가 손상됐을 수 있다는 가정이라 기록을 지우고 풀 재작성.
    pub fn resync_latest_mirror(&self) -> Result<()> {
        self.exclusive(|| {
            // 스냅샷을 읽지 못하면 기존 미러를 지우지 않는다.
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

    /// 변경이 있을 때만 스냅샷 생성. 생성 시 Some(id), 변경 없으면 None.
    /// 2026-12-03: scan 을 한 번만 수행한다. diff_against_latest 와 create_snapshot 을 따로 부르면
    /// 전체 스캔이 두 번 돈다.
    pub fn create_snapshot_if_changed(&self, note: impl Into<String>) -> Result<Option<u64>> {
        self.exclusive(|| self.create_snapshot_if_changed_locked(note))
    }

    fn create_snapshot_if_changed_locked(&self, note: impl Into<String>) -> Result<Option<u64>> {
        self.snapshot_if_changed_keeping_tree(note, false).map(|(id, _)| id)
    }

    /// 변경이 있으면 스냅샷을 만든다. `keep` 이면 스캔한 현재 상태도 함께 반환한다.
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

    /// 자동 백업. 최초 확정 전에는 첫 스냅샷만 만든다.
    pub fn create_auto_snapshot(&self, note: impl Into<String>) -> Result<Option<u64>> {
        self.exclusive(|| {
            // 첫 스냅샷이 손상됐으면 현재 상태라도 남도록 다시 만든다.
            if self.policy()?.awaiting_baseline && self.snapshots.latest()?.is_some() {
                return Ok(None);
            }
            self.create_snapshot_if_changed_locked(note)
        })
    }

    /// 롤백을 실제로 수행하지 않고, 대상 스냅샷으로 되돌릴 때 현재 상태 대비
    /// 어떤 파일이 생성/수정/삭제될지 미리 계산한다.
    /// 보호(guard) 등록된 파일·폴더는 rollback 대상에서 자동 제외되므로 `protected`
    /// 필드에만 담기고 to_create/to_modify/to_delete 에선 빠진다.
    ///
    /// 화면 표시용이므로 수정 시각과 크기가 그대로인 파일은 기록된 해시를 쓴다. 실제 롤백은
    /// 모든 파일을 다시 읽어 판단한다. 같은 프로젝트의 미리보기는 하나씩 실행한다.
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

    /// `snap` 상태로 만들 때 새로 만들 빈 폴더와 지울 빈 폴더. 폴더를 기록하지 않은
    /// 스냅샷이면 어떤 폴더가 있었는지 모르므로 바꾸지 않는다.
    fn folder_changes(&self, snap: &Snapshot, current: &Tree) -> (Vec<String>, Vec<String>) {
        let (Some(empty), Some(target)) = (&snap.empty_folders, snap.folders()) else {
            return Default::default();
        };
        let create = empty.difference(&current.folders).cloned().collect();
        let delete = empty_folders(current.files.keys(), &current.folders)
            .into_iter()
            .filter(|path| !target.contains(path))
            // 저장하지 않는 파일이나 폴더가 들어 있으면 지우지 않는다.
            .filter(|path| {
                fs::read_dir(self.root.join(path)).is_ok_and(|mut dir| dir.next().is_none())
            })
            .collect();
        (create, delete)
    }

    /// 롤백 실행 직전에 현재 상태를 자동 보존 스냅샷으로 저장한 뒤 복구.
    /// 변경 사항이 없어 자동 보존이 생략된 경우 autosave_id = None.
    /// 성공 시 restore_log 에도 액션을 기록해 undo/redo 가 가능해진다.
    pub fn rollback_with_autosave(&self, snapshot_id: u64) -> Result<RollbackOutcome> {
        self.rollback_with_autosave_impl(snapshot_id, None)
    }

    /// 선택한 파일만 자동 보존·undo 체인 포함해서 되돌림.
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

    /// 현재 상태를 저장하고 진행 기록을 남긴 뒤 `target_id` 로 복원한다. 모두 복원했을 때만
    /// 진행 기록을 지우고 되돌리기 기록을 바꾼다. 일부만 복원됐거나 중간에 멈추면 진행 기록이
    /// 남아 이어서 하거나 롤백 전으로 되돌릴 수 있다. `resumed` 는 이어서 하는 진행 기록이다.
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
        // 이어서 할 때도 처음 롤백하기 직전 상태로 되돌릴 수 있어야 한다.
        let saved_id = resumed.map_or(saved.id, |pending| pending.saved_id);
        PendingRestore {
            kind,
            target_id,
            selected: selected.clone(),
            saved_id,
            started: resumed.map_or_else(chrono::Local::now, |pending| pending.started),
        }
        .save(&self.storage_root)?;

        // 오류는 원본을 바꾸기 전의 검사에서만 나므로, 새로 시작한 롤백이면 진행 기록을 지운다.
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

    /// 멈춘 롤백이 프로젝트 폴더에 남긴 임시 파일을 지운다. 백업하지 않는 폴더는 보지 않는다.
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

    /// 중간에 멈춘 롤백을 처음 목표대로 끝낸다. 멈춘 롤백이 없으면 None.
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

    /// 중간에 멈춘 롤백을 취소하고, 원본을 바꾸기 직전 상태로 되돌린다. 되돌리기 기록은 그대로다.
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

    /// 복원으로 바뀔 현재 상태를 저장하고, 그 상태를 담은 스냅샷과 스캔한 현재 상태를 반환한다.
    /// 수정 시각이 그대로인 변경도 저장되도록, 복원으로 바뀔 파일은 기록을 쓰지 않고 다시 읽는다.
    /// `selected` 가 있으면 그 파일만 다시 읽고 나머지는 기록을 쓴다. 선택 복원은 고른 파일만
    /// 바꾸므로 보존해야 할 내용도 그 파일뿐이다. 저장소 잠금을 잡은 채 호출하므로 반환한 현재
    /// 상태를 복원 판단에 그대로 쓴다. 스캔한 뒤 바뀐 파일은 복원할 때 수정 시각과 크기로 찾아
    /// 건드리지 않는다.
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

    /// 되돌리기: 가장 최근 롤백의 "롤백 직전 상태" 스냅샷으로 복구.
    /// pre_rollback_ref 가 우선 사용되고, 없으면 (구버전 로그 호환) autosave_id 로 폴백.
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
            // 복원 참조가 전혀 없으면 커서만 한 칸 뒤로 (안전장치)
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
        // 롤백 이후의 작업도 잃지 않도록 먼저 저장한다. 선택 복원이었으면 같은 범위에만 적용한다.
        let note = format!("되돌리기 전 자동 보존 (#{ref_id} 로 복구)");
        let selected = action.selected_paths.clone();
        self.run_restore(RestoreKind::Undo, ref_id, selected, None, note)
            .map(Some)
    }

    /// 다시하기: 되돌린 롤백을 다시 수행.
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

    /// 선택된 파일만 해당 스냅샷 상태로 복원. 나머지 파일은 그대로 유지.
    /// 자동 보존·undo 체인은 포함하지 않음(상위 wrapper 가 담당).
    pub fn rollback_selected(&self, snapshot_id: u64, paths: &[String]) -> Result<usize> {
        self.rollback_paths(snapshot_id, Some(paths))
    }

    /// rollback / rollback_selected 공통 코어. `selected = None` 이면 전체 롤백,
    /// `Some(paths)` 면 그 파일 경로들에만 적용 (추가·수정·삭제 모두 범위 내로 제한).
    /// 보호(guard) 등록된 경로는 selected 포함 여부와 무관하게 항상 **건너뜀**.
    /// 지금 제외했거나 스냅샷을 저장할 때 제외했던 경로. 복원할 때 쓰지도 지우지도 않는다.
    fn restore_exclusions(&self, snap: &Snapshot) -> Result<RestoreExclusions> {
        // 두 목록의 예외가 서로의 제외를 풀지 않도록 따로 검사한다.
        Ok(RestoreExclusions(self.policy()?.filter(), PathFilter::new(&snap.excluded)))
    }

    fn rollback_paths(&self, snapshot_id: u64, selected: Option<&[String]>) -> Result<usize> {
        // 자동 보존 없이 바꾸므로 지금 상태를 정확히 읽어 비교한다.
        self.exclusive(|| self.rollback_paths_locked(snapshot_id, selected, None))?
            .into_result()
    }

    /// `saved` 는 방금 저장한 현재 상태의 스냅샷과 그때 스캔한 현재 상태다. 없으면 지금 모든
    /// 파일을 읽어 현재 상태를 만든다.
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

    /// 바꿀 파일과 백업 데이터를 모두 검사한 뒤에만 디스크를 바꾼다.
    /// `saved` 를 받으면 바뀔 파일이 그 스냅샷으로 되살릴 수 있는 상태인지도 확인한다.
    /// `current` 는 판단에 쓰는 현재 상태다. 파일을 쓰거나 지우기 직전에 수정 시각과 크기가
    /// `current` 를 스캔할 때와 같은지 확인하고, 다르면 그 파일은 건드리지 않고 실패로 남긴다.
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
            // 보호 경로는 어떤 경우에도 건드리지 않음 — 선택 복원에서 명시적으로 체크됐어도 제외.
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
        // 이미 같은 파일은 쓰지 않는다. 다른 프로그램이 사용 중이어도 복원이 실패하지 않는다.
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
            // 되돌릴 때 다시 만들 수 있는 폴더만 지운다.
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
                // 확인한 뒤 바뀐 파일은 지우지 않는다. 이미 없으면 지울 것도 없다.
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
                // 비어 있는 폴더만 지워진다. 확인한 뒤 파일이 생긴 폴더는 그대로 둔다.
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
            // 복사를 시작하기 전에도 확인해, 바뀐 파일 때문에 큰 데이터를 헛되이 복사하지 않는다.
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
                    // 공간이 부족한데 계속하면 나머지 원본까지 빈 파일이 될 수 있다.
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

        // 미러 재구성은 전체 롤백에서만. 선택 복원은 디스크 상태 ≠ snap 이라 미러를 그대로 두고,
        // 다음 번 통상 스냅샷이 쌓일 때 자연스럽게 갱신됨.
        if selected.is_none() && result.failed.is_empty() {
            let _ = self.sync_latest_mirror(snap);
        }

        Ok(result)
    }

    /// 복원에 쓸 백업 데이터를 모두 검사한다. 하나라도 없거나 손상됐으면 실패한다.
    pub(crate) fn verify_objects(&self, files: &[(&str, &str)]) -> Result<()> {
        self.verify_objects_into(files, &mut BTreeMap::new())
    }

    /// `verify_objects` 와 같고, 검사한 해시와 결과를 `checked` 에 남긴다. 이미 있는 해시는 다시
    /// 읽지 않는다.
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

    /// 바뀔 파일의 현재 내용이 `saved` 에 정확히 저장돼 있는지 확인한다.
    /// 백업 데이터가 손상됐으면 정상인 현재 파일로 다시 저장한다. `verified` 에서 정상으로 확인된
    /// 해시는 다시 읽지 않는다.
    fn ensure_recoverable<'a>(
        &self,
        changed: impl Iterator<Item = &'a str>,
        current: &BTreeMap<String, String>,
        saved: &Snapshot,
        verified: &BTreeMap<String, bool>,
    ) -> Result<()> {
        // 윈도우에서는 대소문자만 다른 이름이 같은 파일을 가리킨다.
        let known: HashSet<String> = current.keys().map(|rel| rel.to_lowercase()).collect();
        let mut unsaved = Vec::new();
        for rel in changed {
            let path = checked_target(&self.root, rel)?;
            let Some(hash) = current.get(rel) else {
                // 백업에서 제외된 기존 파일은 저장돼 있지 않으므로 덮어쓰면 되살릴 수 없다.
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
                // 지금 파일이 저장한 내용 그대로일 때만 그 파일로 백업 데이터를 고친다.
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

    // ───────── 중앙 저장소 전환/복구 ─────────

    /// 기존 `.foldersvn/` 저장소 내용을 중앙 저장소의 새 UUID 디렉터리로 옮기고
    /// 프로젝트 루트에 `.foldersvn-link` 를 남긴다. 스냅샷·오브젝트 전부 그대로 보존.
    /// 반환값은 새로 부여된 project_id.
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
            // UUID v4 충돌은 사실상 불가능하지만 혹시 모를 상황 대비.
            return Err(anyhow!("{}", crate::tr!("대상 디렉터리가 이미 존재합니다: {dest:?}", "The target folder already exists: {dest:?}")));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        // 옮기는 동안 같은 저장소를 바꾸는 작업이 없게 한다. 같은 볼륨이면 이름만 바꾸고, 아니면
        // 모든 파일을 복사해 원본과 비교한 뒤 디스크에 기록한다. 메타와 연결 파일까지 쓴 뒤에만
        // 원본을 지우므로, 중간에 실패하면 원본 저장소가 그대로 남는다.
        //
        // 윈도우에서는 안의 파일이 열려 있는 폴더의 이름을 바꿀 수 없으므로, 이 프로세스 안의 잠금만
        // 잡고 먼저 이름을 바꿔 본다. 다른 프로세스가 저장소를 쓰는 중이면 이름 바꾸기가 실패하고,
        // 그때는 잠금 파일까지 잡아 그 작업이 끝나기를 기다린 뒤 복사한다.
        let key = fs::canonicalize(&foldersvn).unwrap_or_else(|_| foldersvn.clone());
        let gate = gate_for(&STORAGE_LOCKS, &key);
        // 이 스레드가 이미 잠금을 잡고 있으면 다시 잡지 않는다. 다시 잡으면 끝나지 않고 기다린다.
        let nested = HELD_LOCKS.with(|held| held.borrow().contains(&key));
        // 잠금 파일은 원본을 지우기 전에 닫아야 하지만, 이 프로세스 안의 잠금은 지울 때까지 유지해
        // 오래 열린 다른 Repo 가 지우는 중인 폴더에 회차를 쓰지 않게 한다.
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
                    // 이름을 되돌리지 못하면 데이터가 중앙 저장소 쪽에 남으므로 지우지 않는다.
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

        // 잠금 파일을 닫은 뒤에 지운다. 연결 파일이 이미 중앙 저장소를 가리키므로 이후에는 원본을
        // 쓰지 않는다.
        if copied && let Err(e) = fs::remove_dir_all(&foldersvn) {
            bail!("{}", crate::tr!(
                "중앙 저장소로 옮겼지만 기존 저장소 폴더를 지우지 못했습니다. 프로젝트는 중앙 저장소를 씁니다. 사용 중인 프로그램을 닫고 직접 지우세요: {foldersvn:?} ({e})", "Moved to the central storage, but could not delete the old storage folder. The project uses the central storage. Close programs using it and delete it yourself: {foldersvn:?} ({e})"
            ));
        }
        Ok(project_id)
    }

    /// 중앙 저장소에 새 프로젝트를 만든다. 레거시 `.foldersvn/` 와 공존하지 않는다는 가정.
    /// 초기 스냅샷은 만들지 않는다 (호출자가 책임).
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

    /// 저장소를 새로 시작할 때 이어받을 설정. 기존 설정을 읽을 수 없으면 무엇을 제외해야 할지
    /// 알 수 없으므로 확정 전 상태로 시작한다.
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

    /// 기존 저장소는 그대로 두고 `central_root` 에서 첫 스냅샷부터 새로 시작한다.
    /// 링크는 첫 스냅샷이 저장된 뒤에 바꾸므로, 중간에 실패하면 기존 연결이 유지된다.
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

    /// 재해 복구: 중앙 저장소의 project_id 를 dest_path 로 복원한다. dest_path 가
    /// 없으면 생성한다. 기존 파일을 지우거나 덮어쓰지 않도록 빈 폴더에만 복원하고,
    /// 모든 파일을 복원한 뒤에 `.foldersvn-link` 를 쓴다.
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
                // 등록된 다른 프로젝트와 보관소 안에는 조립하지 않는다.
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

/// `base` 이후 달라진 파일과 폴더. 제외 대상에 새로 추가된 항목과 산출물은 `base` 에 있더라도
/// 삭제된 것으로 세지 않는다. 어느 한쪽이 폴더를 기록하지 않았으면 폴더는 비교하지 않는다.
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

/// 같은 저장소의 작업을 한 번에 하나씩 실행한다. 같은 스레드의 중첩 호출은 허용한다.
pub(crate) fn with_storage_lock<T>(storage_root: &Path, work: impl FnOnce() -> T) -> T {
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            HELD_LOCKS.with(|held| held.borrow_mut().pop());
        }
    }

    // 링크와 설정에 적힌 경로의 표기가 달라도 같은 잠금을 쓰게 한다.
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

/// 다른 프로세스와 함께 쓰는 잠금 파일을 열고 잠근다. 닫으면 풀린다. 읽기 전용 매체처럼 잠금
/// 파일을 쓸 수 없는 곳에서는 None 이며, 그때는 프로세스 안에서만 잠근다.
fn lock_file(storage_root: &Path) -> Option<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(storage_root.join(LOCK_FILE))
        .ok()
        .filter(|file| file.lock().is_ok())
}

/// 백업 데이터가 손상됐거나 없는 파일을 찾는다. `files` 는 (경로, 해시) 목록이다.
pub(crate) fn find_damaged(objects: &ObjectStore, files: &[(&str, &str)]) -> Vec<String> {
    find_damaged_with(objects, files, &mut BTreeMap::new())
}

/// `find_damaged` 와 같고, 검사한 결과를 `checked` 에 남긴다. 이미 있는 해시는 다시 읽지 않는다.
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
        // 같은 데이터를 여러 파일이 함께 쓰면 한 번만 검사한다.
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

/// 스냅샷에 기록된 상대 경로가 `base` 밖을 가리키지 않는지 확인하고 전체 경로를 만든다.
/// 중간 폴더나 대상이 링크(정션 포함)이면 실제로는 `base` 밖이 바뀔 수 있으므로 거부한다.
pub(crate) fn checked_target(base: &Path, rel: &str) -> Result<PathBuf> {
    let parts = Path::new(rel)
        .components()
        .map(|part| match part {
            // `:` 는 윈도우에서 파일의 대체 데이터 스트림을 가리킨다.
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

/// `dest` 와 같은 폴더의 임시 파일 경로.
pub(crate) fn temp_path(dest: &Path) -> PathBuf {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let n = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dest.with_file_name(format!(".{name}.{}-{n}{TEMP_SUFFIX}", std::process::id()))
}

/// `base` 아래의 폴더만 만든다. `base` 가 없으면 만들지 않고 실패한다.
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

/// `latest/` 에 실제로 있는 파일 목록을 만든다. 빈 폴더는 새 파일의 이름과 겹칠 수 있어 지운다.
fn list_mirror_files(latest_dir: &Path) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    for entry in WalkDir::new(latest_dir).min_depth(1).contents_first(true) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            // 비어 있지 않은 폴더는 지워지지 않는다.
            let _ = fs::remove_dir(entry.path());
        } else if entry.file_type().is_file() {
            let rel = entry.path().strip_prefix(latest_dir)?;
            files.insert(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(files)
}

/// 과거 aisvn 이름의 흔적(`.aisvn/`, `.aisvn-link`)이 남아있으면 새 이름으로 1회 자동 rename.
/// 이미 새 이름 파일이 있거나 rename 실패 시 조용히 넘김 — 사용자 데이터 유실 방지가 우선.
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

/// 디렉터리 재귀 복사. `fs::rename` 이 볼륨 경계를 넘어 실패한 경우 쓴다. 복사한 파일마다 크기와
/// 해시를 원본과 비교하고, 파일과 폴더를 디스크에 기록한 뒤 반환한다. 파일도 폴더도 아닌 항목
/// (링크 등)은 옮기면 잃을 수 있으므로 실패한다. `skip` 은 `src` 바로 아래에서 복사하지 않을 이름이다.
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

/// 파일을 새로 만들어 복사하고 디스크에 기록한 뒤, 다시 읽어 크기와 해시를 원본과 비교한다.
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

/// 폴더의 항목 변경을 디스크에 기록한다. 지원하지 않는 파일 시스템에서는 건너뛴다.
fn sync_dir(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // 폴더를 열려면 백업 의미 체계 플래그가 필요하다.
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

/// `from` 의 상위 폴더 중 비어 있고 `keep` 에 없는 것을 아래에서부터 지운다.
fn remove_empty_parent_dirs(root: &Path, from: &Path, keep: &BTreeSet<String>) {
    for dir in from.ancestors().skip(1) {
        let Ok(rel) = dir.strip_prefix(root) else {
            break;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // 비어 있지 않은 폴더는 지워지지 않는다.
        if rel.is_empty() || keep.contains(&rel) || fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

/// 복원할 때 건드리지 않는 경로: 지금 제외 목록이나 회차를 저장할 때의 제외 목록 중 하나라도
/// 제외하면 제외한다.
struct RestoreExclusions(PathFilter, PathFilter);

impl RestoreExclusions {
    fn matches(&self, rel: &str) -> bool {
        self.0.matches(rel) || self.1.matches(rel)
    }
}
