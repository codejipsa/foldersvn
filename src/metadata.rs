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
    /// Serializing it even when empty would change the checksum of existing snapshots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders_created: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders_deleted: Vec<String>,
}

impl FileChanges {
    /// Number of changed files and folders.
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
    /// Paths excluded from backup at save time. This snapshot does not know their state, so restore
    /// leaves them alone. Serializing it even when empty would change the checksum of existing snapshots.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub excluded: BTreeSet<String>,
    /// Folders that contain no saved file or folder. Other folders are implied by file paths.
    /// None means the snapshot does not record folders, so which folders existed is unknown.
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

    /// All folders, including empty ones. None if the snapshot does not record folders.
    pub fn folders(&self) -> Option<BTreeSet<String>> {
        let empty = self.empty_folders.as_ref()?;
        Some(all_folders(self.files.keys(), empty))
    }
}

/// Collects the parent folders of files, the empty folders, and all their parents.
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
            // Parents are inserted along with each folder, so an existing entry means the rest is already present.
            if !folders.insert(folder) {
                break;
            }
        }
    }
    folders
}

/// Selects the entries of `folders` that contain no file or other folder.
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

/// Result of reading a snapshot file.
pub enum Loaded {
    Valid(Box<Snapshot>),
    /// State and cause when neither the main file nor `.bak` can be used.
    Damaged(String),
}

pub struct SnapshotStore {
    root: PathBuf,
}

/// First two bytes of a gzip file. JSON cannot start with these bytes.
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// On-disk format (gzip-compressed JSON; older versions use uncompressed JSON). Wrapper holding the checksum field and the actual Snapshot.
/// load also accepts the flat Snapshot JSON as a fallback for compatibility with the older format.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotFile {
    checksum: String,
    snapshot: Snapshot,
}

fn compute_checksum(snap: &Snapshot) -> Result<String> {
    // Serialize the Snapshot itself as sorted JSON and hash it with SHA-256. To stay stable across field order changes,
    // BTreeMap<String,String>(files) is already sorted and the rest is a fixed structure, so pretty serialization is sufficient.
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

        // Replace only after everything is on disk so that either the main file or `.bak` survives a power loss.
        write_durable(&path, &path.with_extension("tmp"), &bytes)?;
        // The main file is already saved, so failing to write `.bak` is not treated as an error.
        let _ = write_durable(&bak, &bak.with_extension("bak.tmp"), &bytes);
        Ok(())
    }

    /// Saves a new snapshot. Does not overwrite an existing snapshot even if the number was chosen
    /// incorrectly while the storage folder connection was briefly lost.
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

    /// Reads a snapshot, distinguishing corrupted snapshots from ones that are temporarily unreadable. Returns an
    /// error when a retry may succeed, such as when the file is locked or the connection is lost.
    pub fn try_load(&self, id: u64) -> Result<Loaded> {
        let path = self.path_for(id);
        let bak = self.bak_path_for(id);
        let main_error = match try_load_verified(&path, id) {
            Ok(snap) => return Ok(Loaded::Valid(Box::new(snap))),
            Err(e) => e,
        };
        match try_load_verified(&bak, id) {
            Ok(snap) => {
                // A main file that was temporarily unreadable may be intact, so rewrite it only when corrupted.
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

    /// Stored snapshot numbers. Includes snapshots with only a `.bak` and no main file, since those are readable.
    /// Returns an error if the folder is missing so that numbering does not restart from the first snapshot.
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

    /// Checks that the snapshot folder contains only the file for `id` and its `.bak`.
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

    /// Sizes of the main file and `.bak`.
    pub(crate) fn size(&self, id: u64) -> u64 {
        [self.path_for(id), self.bak_path_for(id)]
            .iter()
            .filter_map(|path| fs::metadata(path).ok())
            .map(|md| md.len())
            .sum()
    }

    /// Deletes both the main file and `.bak`. If interrupted and one remains, it is still recognized as a snapshot.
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

    /// Most recent snapshot that is not corrupted. None if there is none.
    pub fn latest(&self) -> Result<Option<Snapshot>> {
        self.latest_among(self.list()?)
    }

    /// Most recent non-corrupted snapshot older than `id`.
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

/// Checks whether the error persists across rereads. Unknown I/O errors are treated as temporary so that
/// intact files are not treated as corrupted.
fn is_damage(error: &anyhow::Error) -> bool {
    // Windows errors: bad CRC, device I/O error, corrupted file or directory.
    const DISK_ERRORS: [i32; 3] = [23, 1117, 1392];
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .is_none_or(|e| {
            e.kind() == io::ErrorKind::NotFound
                || (cfg!(windows) && e.raw_os_error().is_some_and(|c| DISK_ERRORS.contains(&c)))
        })
}

/// Reads a single JSON file and parses it as a wrapper or the older flat format. Verifies the checksum for a wrapper.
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
        // Failure to decompress means the file is corrupted, so it is not passed on as an I/O error.
        GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut json)
            .map_err(|e| anyhow!("{}", crate::tr!("압축 해제 실패: {path:?} ({e})", "Decompression failed: {path:?} ({e})")))?;
        bytes = json;
    }

    // 1) Try the current wrapper format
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

    // 2) Fallback to the older flat format — no checksum. Kept for compatibility.
    let snap: Snapshot = serde_json::from_slice(&bytes)
        .with_context(|| crate::tr!("JSON 파싱 실패: {path:?}", "JSON parse failed: {path:?}"))?;
    Ok(snap)
}
