// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Local};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileChanges {
    #[serde(default)]
    pub created: Vec<String>,
    #[serde(default)]
    pub modified: Vec<String>,
    #[serde(default)]
    pub deleted: Vec<String>,
    /// 비어 있을 때도 직렬화하면 기존 스냅샷의 체크섬이 달라진다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders_created: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders_deleted: Vec<String>,
}

impl FileChanges {
    /// 달라진 파일과 폴더 수.
    pub fn total(&self) -> usize {
        self.created.len()
            + self.modified.len()
            + self.deleted.len()
            + self.folders_created.len()
            + self.folders_deleted.len()
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }

    pub fn compute(
        prev: Option<&BTreeMap<String, String>>,
        curr: &BTreeMap<String, String>,
    ) -> Self {
        let mut changes = Self::default();
        match prev {
            None => {
                changes.created = curr.keys().cloned().collect();
            }
            Some(prev_map) => {
                for (path, hash) in curr {
                    match prev_map.get(path) {
                        None => changes.created.push(path.clone()),
                        Some(prev_hash) if prev_hash != hash => {
                            changes.modified.push(path.clone())
                        }
                        _ => {}
                    }
                }
                for path in prev_map.keys() {
                    if !curr.contains_key(path) {
                        changes.deleted.push(path.clone());
                    }
                }
            }
        }
        changes
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: u64,
    pub timestamp: DateTime<Local>,
    pub note: String,
    pub files: BTreeMap<String, String>,
    pub parent: Option<u64>,
    #[serde(default)]
    pub changes: FileChanges,
    /// 저장할 때 백업에서 제외했던 경로. 이 스냅샷은 해당 파일의 상태를 모르므로 복원할 때
    /// 건드리지 않는다. 비어 있을 때도 직렬화하면 기존 스냅샷의 체크섬이 달라진다.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<String>,
    /// 저장한 파일이나 폴더가 들어 있지 않은 폴더. 나머지 폴더는 파일 경로로 알 수 있다.
    /// None 이면 폴더를 기록하지 않은 스냅샷이라 어떤 폴더가 있었는지 모른다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_folders: Option<BTreeSet<String>>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub tokens_in: Option<u64>,
    #[serde(default)]
    pub tokens_out: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

impl Snapshot {
    pub fn new(id: u64, parent: Option<u64>, note: impl Into<String>) -> Self {
        Self {
            id,
            timestamp: Local::now(),
            note: note.into(),
            files: BTreeMap::new(),
            parent,
            changes: FileChanges::default(),
            excluded: BTreeSet::new(),
            empty_folders: None,
            agent: None,
            tokens_in: None,
            tokens_out: None,
            cost_usd: None,
        }
    }

    /// 빈 폴더를 포함한 모든 폴더. 폴더를 기록하지 않은 스냅샷이면 None.
    pub fn folders(&self) -> Option<BTreeSet<String>> {
        let empty = self.empty_folders.as_ref()?;
        Some(all_folders(self.files.keys(), empty))
    }
}

/// 파일의 상위 폴더와 빈 폴더, 그 상위 폴더를 모두 모은다.
pub(crate) fn all_folders<'a>(
    files: impl IntoIterator<Item = &'a String>,
    empty_folders: &BTreeSet<String>,
) -> BTreeSet<String> {
    let parent = |path: &str| path.rsplit_once('/').map(|(parent, _)| parent.to_string());
    let mut folders = BTreeSet::new();
    let starts = files.into_iter().filter_map(|path| parent(path));
    for start in starts.chain(empty_folders.iter().cloned()) {
        let mut next = Some(start);
        while let Some(folder) = next {
            next = parent(&folder);
            // 폴더를 넣을 때 상위 폴더도 함께 넣으므로 이미 있으면 더 볼 필요가 없다.
            if !folders.insert(folder) {
                break;
            }
        }
    }
    folders
}

/// `folders` 중 파일이나 다른 폴더가 들어 있지 않은 폴더만 고른다.
pub(crate) fn empty_folders<'a>(
    files: impl IntoIterator<Item = &'a String>,
    folders: &'a BTreeSet<String>,
) -> BTreeSet<String> {
    let parents: BTreeSet<&str> = files
        .into_iter()
        .chain(folders)
        .filter_map(|path| path.rsplit_once('/'))
        .map(|(parent, _)| parent)
        .collect();
    folders
        .iter()
        .filter(|path| !parents.contains(path.as_str()))
        .cloned()
        .collect()
}

/// 스냅샷 파일을 읽은 결과.
pub enum Loaded {
    Valid(Box<Snapshot>),
    /// 본 파일과 `.bak` 을 모두 쓸 수 없는 상태와 원인.
    Damaged(String),
}

pub struct SnapshotStore {
    root: PathBuf,
}

/// gzip 파일의 첫 두 바이트. JSON 은 이 값으로 시작할 수 없다.
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// 디스크 저장 포맷(gzip 으로 압축한 JSON, 이전 버전은 압축하지 않은 JSON). 체크섬 필드 + 실제 Snapshot 을 감싸는 wrapper.
/// 기존 평면 Snapshot JSON 도 load 시 fallback 으로 받아들여 구버전과 호환.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotFile {
    checksum: String,
    snapshot: Snapshot,
}

fn compute_checksum(snap: &Snapshot) -> Result<String> {
    // Snapshot 자체를 정렬된 JSON 으로 직렬화해서 SHA-256. 필드 순서 변동에 안정적이려면
    // BTreeMap<String,String>(files) 는 이미 정렬되고, 나머지는 고정 구조라 pretty 직렬화만으로 충분.
    let bytes = serde_json::to_vec(snap)?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex::encode(hasher.finalize()))
}

impl SnapshotStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path_for(&self, id: u64) -> PathBuf {
        self.root.join(format!("{id:08}.json"))
    }

    fn bak_path_for(&self, id: u64) -> PathBuf {
        self.root.join(format!("{id:08}.json.bak"))
    }

    pub fn save(&self, snap: &Snapshot) -> Result<()> {
        let path = self.path_for(snap.id);
        let bak = self.bak_path_for(snap.id);

        let wrapped = SnapshotFile {
            checksum: compute_checksum(snap)?,
            snapshot: snap.clone(),
        };
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&serde_json::to_vec(&wrapped)?)?;
        let bytes = encoder.finish()?;

        // 디스크에 모두 기록한 뒤 교체해야 정전이 나도 본 파일이나 `.bak` 중 하나는 남는다.
        write_durable(&path, &path.with_extension("tmp"), &bytes)?;
        // 본 파일은 이미 저장됐으므로 `.bak` 을 쓰지 못해도 실패로 처리하지 않는다.
        let _ = write_durable(&bak, &bak.with_extension("bak.tmp"), &bytes);
        Ok(())
    }

    /// 새 스냅샷을 저장한다. 보관소 연결이 잠시 끊겨 번호를 잘못 정했더라도 기존 스냅샷을
    /// 덮어쓰지 않는다.
    pub(crate) fn save_new(&self, snap: &Snapshot) -> Result<()> {
        if self.path_for(snap.id).try_exists()? || self.bak_path_for(snap.id).try_exists()? {
            return Err(anyhow!("{}", crate::tr!("스냅샷 #{} 이 이미 있어 저장하지 않았습니다.", "Snapshot #{} already exists, so it was not saved.", snap.id)));
        }
        self.save(snap)
    }

    pub fn load(&self, id: u64) -> Result<Snapshot> {
        match self.try_load(id)? {
            Loaded::Valid(snap) => Ok(*snap),
            Loaded::Damaged(reason) => Err(anyhow!("{}", crate::tr!("스냅샷 #{id} 손상: {reason}", "Snapshot #{id} is damaged: {reason}"))),
        }
    }

    /// 손상된 스냅샷과 잠시 읽지 못하는 스냅샷을 구분해서 읽는다. 파일이 잠겼거나 연결이
    /// 끊긴 경우처럼 다시 시도하면 읽을 수 있는 상태면 오류를 반환한다.
    pub fn try_load(&self, id: u64) -> Result<Loaded> {
        let path = self.path_for(id);
        let bak = self.bak_path_for(id);
        let main_error = match try_load_verified(&path, id) {
            Ok(snap) => return Ok(Loaded::Valid(Box::new(snap))),
            Err(e) => e,
        };
        match try_load_verified(&bak, id) {
            Ok(snap) => {
                // 잠시 읽지 못한 본 파일은 정상일 수 있으므로 손상됐을 때만 다시 쓴다.
                if is_damage(&main_error)
                    && let Ok(bytes) = fs::read(&bak)
                {
                    let _ = write_durable(&path, &path.with_extension("tmp"), &bytes);
                }
                Ok(Loaded::Valid(Box::new(snap)))
            }
            Err(bak_error) if is_damage(&main_error) && is_damage(&bak_error) => Ok(
                Loaded::Damaged(crate::tr!("본 파일: {main_error:#} / 사본: {bak_error:#}", "main file: {main_error:#} / copy: {bak_error:#}")),
            ),
            Err(_) if !is_damage(&main_error) => Err(main_error),
            Err(bak_error) => Err(bak_error),
        }
    }

    /// 저장된 스냅샷 번호. 본 파일 없이 `.bak` 만 남은 스냅샷도 읽을 수 있으므로 포함한다.
    /// 폴더가 없으면 첫 회차부터 다시 시작하지 않도록 오류를 반환한다.
    pub fn list(&self) -> Result<Vec<u64>> {
        let mut ids = BTreeSet::new();
        for entry in fs::read_dir(&self.root).with_context(|| format!("read {:?}", self.root))? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            let stem = name
                .strip_suffix(".json")
                .or_else(|| name.strip_suffix(".json.bak"));
            if let Some(id) = stem.and_then(|stem| stem.parse::<u64>().ok()) {
                ids.insert(id);
            }
        }
        Ok(ids.into_iter().collect())
    }

    /// 스냅샷 폴더에 `id` 의 파일과 그 `.bak` 만 있는지 확인한다.
    pub(crate) fn contains_only(&self, id: u64) -> Result<bool> {
        let allowed = [self.path_for(id), self.bak_path_for(id)];
        for entry in fs::read_dir(&self.root)? {
            if !allowed.contains(&entry?.path()) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn next_id(&self) -> Result<u64> {
        let ids = self.list()?;
        Ok(ids.last().map(|i| i + 1).unwrap_or(1))
    }

    /// 본 파일과 `.bak` 의 크기.
    pub(crate) fn size(&self, id: u64) -> u64 {
        [self.path_for(id), self.bak_path_for(id)]
            .iter()
            .filter_map(|path| fs::metadata(path).ok())
            .map(|md| md.len())
            .sum()
    }

    /// 본 파일과 `.bak` 을 모두 지운다. 중간에 중단돼도 하나가 남아 있으면 회차로 인식한다.
    pub(crate) fn remove(&self, id: u64) -> Result<()> {
        for path in [self.path_for(id), self.bak_path_for(id)] {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("remove {path:?}"));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// 손상되지 않은 스냅샷 중 가장 최근 것. 하나도 없으면 None.
    pub fn latest(&self) -> Result<Option<Snapshot>> {
        self.latest_among(self.list()?)
    }

    /// `id` 보다 오래된 스냅샷 중 손상되지 않은 가장 최근 것.
    pub fn latest_before(&self, id: u64) -> Result<Option<Snapshot>> {
        let mut ids = self.list()?;
        ids.retain(|&other| other < id);
        self.latest_among(ids)
    }

    fn latest_among(&self, ids: Vec<u64>) -> Result<Option<Snapshot>> {
        for id in ids.into_iter().rev() {
            if let Loaded::Valid(snap) = self.try_load(id)? {
                return Ok(Some(*snap));
            }
        }
        Ok(None)
    }
}

fn write_durable(path: &Path, tmp: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::File::create(tmp).with_context(|| format!("create {tmp:?}"))?;
    file.write_all(bytes)
        .with_context(|| format!("write {tmp:?}"))?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path).with_context(|| format!("rename {tmp:?}"))
}

/// 다시 읽어도 달라지지 않는 오류인지 확인한다. 알 수 없는 입출력 오류는 정상 파일을 손상된
/// 것으로 처리하지 않도록 일시적인 오류로 본다.
fn is_damage(error: &anyhow::Error) -> bool {
    // 윈도우 오류: 잘못된 CRC, 장치 입출력 오류, 손상된 파일이나 디렉터리.
    const DISK_ERRORS: [i32; 3] = [23, 1117, 1392];
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .is_none_or(|e| {
            e.kind() == io::ErrorKind::NotFound
                || (cfg!(windows) && e.raw_os_error().is_some_and(|c| DISK_ERRORS.contains(&c)))
        })
}

/// 단일 JSON 파일을 읽어 wrapper 또는 구버전 평면 포맷으로 파싱한다. wrapper 면 체크섬도 검증한다.
fn try_load_verified(path: &Path, id: u64) -> Result<Snapshot> {
    let snap = parse_verified(path)?;
    if snap.id != id {
        return Err(anyhow!("{}", crate::tr!("스냅샷 번호 불일치 (기록 #{}): {path:?}", "Snapshot number mismatch (recorded #{}): {path:?}", snap.id)));
    }
    Ok(snap)
}

fn parse_verified(path: &Path) -> Result<Snapshot> {
    let mut bytes = fs::read(path).with_context(|| format!("read {path:?}"))?;
    if bytes.starts_with(&GZIP_MAGIC) {
        let mut json = Vec::new();
        // 압축을 풀지 못한 것은 파일이 손상된 것이므로 입출력 오류로 전달하지 않는다.
        GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut json)
            .map_err(|e| anyhow!("{}", crate::tr!("압축 해제 실패: {path:?} ({e})", "Decompression failed: {path:?} ({e})")))?;
        bytes = json;
    }

    // 1) 신버전 wrapper 시도
    if let Ok(wrapped) = serde_json::from_slice::<SnapshotFile>(&bytes) {
        let actual = compute_checksum(&wrapped.snapshot)?;
        if actual != wrapped.checksum {
            return Err(anyhow!("{}", crate::tr!(
                "체크섬 불일치 — 파일 손상 의심: {path:?} (기록 {}..., 실제 {}...)", "Checksum mismatch, the file may be damaged: {path:?} (recorded {}..., actual {}...)",
                &wrapped.checksum[..8.min(wrapped.checksum.len())],
                &actual[..8.min(actual.len())]
            )));
        }
        return Ok(wrapped.snapshot);
    }

    // 2) 구버전 평면 포맷 폴백 — 체크섬 없음. 호환 유지.
    let snap: Snapshot = serde_json::from_slice(&bytes)
        .with_context(|| crate::tr!("JSON 파싱 실패: {path:?}", "JSON parse failed: {path:?}"))?;
    Ok(snap)
}
