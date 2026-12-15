// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! File and folder notes, snapshot notes, important marks.
//!
//! Shared notes are stored in `.foldersvn-notes.json` in the folder containing the noted item. When the folder
//! is zipped or copied, the notes go with it and are saved in snapshots too. A folder's own note is
//! the `.` entry of the note file inside it. Personal notes, snapshot notes and important marks live only in the storage folder.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

use crate::repo::Repo;

/// Shared note file kept in each folder.
pub const NOTES_FILE: &str = ".foldersvn-notes.json";
/// Maximum number of characters in one note.
pub const MAX_NOTE_CHARS: usize = 2000;
const SELF_KEY: &str = ".";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteBody {
    pub text: String,
    #[serde(default)]
    pub author: String,
    pub updated: DateTime<Local>,
}

/// A note as shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    /// Path relative to the project.
    pub path: String,
    pub is_folder: bool,
    /// If true, stored inside the folder so whoever receives the folder also sees it.
    pub shared: bool,
    pub text: String,
    pub author: String,
    pub updated: DateTime<Local>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SharedFile {
    #[serde(default = "version")]
    version: u32,
    /// Name within the same folder (the folder itself is ".") → note.
    #[serde(default)]
    notes: BTreeMap<String, NoteBody>,
}

fn version() -> u32 {
    1
}

/// Personal notes, important marks and snapshot notes kept in the storage folder. Keys are relative paths; folders end with `/`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct PrivateFile {
    #[serde(default)]
    notes: BTreeMap<String, NoteBody>,
    #[serde(default)]
    marks: BTreeMap<String, DateTime<Local>>,
    #[serde(default)]
    snapshots: BTreeMap<u64, NoteBody>,
    /// 2026-12-03: Date notes. Keys are `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    days: BTreeMap<String, NoteBody>,
}

/// Important marks. A mark on a folder applies to everything inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mark {
    pub path: String,
    pub is_folder: bool,
}

/// Author of the note: the Windows user name.
pub fn current_author() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

fn key(path: &str, is_folder: bool) -> String {
    if is_folder { format!("{path}/") } else { path.to_string() }
}

/// Validates a relative path from the UI. It cannot point outside the project or to another drive.
fn checked_rel(path: &str) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(name) if !name.to_string_lossy().contains(':') => {
                parts.push(name.to_string_lossy().into_owned());
            }
            _ => bail!("{}", crate::tr!("메모를 달 수 없는 경로입니다: {path:?}", "Cannot attach a note to this path: {path:?}")),
        }
    }
    if parts.is_empty() {
        bail!("{}", crate::tr!("메모를 달 수 없는 경로입니다: {path:?}", "Cannot attach a note to this path: {path:?}"));
    }
    Ok(parts)
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| crate::tr!("메모 파일을 읽을 수 없습니다: {path:?}", "Cannot read the note file: {path:?}")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("read {path:?}")),
    }
}

/// Writes everything to `tmp`, flushes to disk, then swaps it in. Removes `tmp` on failure.
fn write_durable(path: &Path, tmp: &Path, bytes: &[u8]) -> Result<()> {
    let write = || -> Result<()> {
        let mut file = fs::File::create(tmp).with_context(|| format!("create {tmp:?}"))?;
        file.write_all(bytes).with_context(|| format!("write {tmp:?}"))?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path).with_context(|| format!("rename {tmp:?}"))
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(tmp);
    })
}

/// Shared note file inside the project folder. The temporary file name uses a form excluded from snapshots and watching.
fn write_shared_json(path: &Path, value: &SharedFile) -> Result<()> {
    write_durable(path, &crate::repo::temp_path(path), &serde_json::to_vec_pretty(value)?)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// Personal notes in the storage folder. The previous content is kept as `.bak`.
fn write_private_json(path: &Path, value: &PrivateFile) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    // Replace `.bak` only when the current file is valid. Overwriting it with a corrupted file leaves no copy to recover from.
    if let Ok(current) = fs::read(path)
        && serde_json::from_slice::<PrivateFile>(&current).is_ok()
    {
        let bak = backup_path(path);
        write_durable(&bak, &bak.with_extension("bak.tmp"), &current)?;
    }
    write_durable(path, &path.with_extension("json.tmp"), &bytes)
}

/// Reads personal notes. Reads `.bak` if the file is missing or corrupted.
fn read_private_json(path: &Path) -> Result<PrivateFile> {
    let main = read_json::<PrivateFile>(path);
    let missing = matches!(fs::metadata(path), Err(e) if e.kind() == ErrorKind::NotFound);
    match main {
        Ok(file) if !missing => Ok(file),
        result => {
            let bak = backup_path(path);
            if bak.exists() {
                read_json(&bak).or(result)
            } else {
                result
            }
        }
    }
}

impl Repo {
    fn private_path(&self) -> PathBuf {
        self.storage_root().join("notes.json")
    }

    fn load_private(&self) -> Result<PrivateFile> {
        read_private_json(&self.private_path())
    }

    fn save_private(&self, file: &PrivateFile) -> Result<()> {
        // Check that the storage exists first, so a moved storage folder is not recreated at the old location.
        self.policy()?;
        write_private_json(&self.private_path(), file)
    }

    /// Reads both shared and personal notes. Folders not backed up or excluded are skipped.
    pub fn list_notes(&self) -> Result<Vec<Note>> {
        let excluded = self.policy()?.filter();
        let mut found = Vec::new();
        for entry in self.walk(&excluded) {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() || entry.file_name() != NOTES_FILE {
                continue;
            }
            let dir = entry.path().parent().unwrap_or(&self.root);
            let dir_rel = self.relative(dir).unwrap_or_default();
            // Show the remaining notes even if a note file is corrupted.
            let Ok(file) = read_json::<SharedFile>(entry.path()) else { continue };
            for (name, body) in file.notes {
                let (path, is_folder) = if name == SELF_KEY {
                    if dir_rel.is_empty() {
                        continue;
                    }
                    (dir_rel.clone(), true)
                } else if dir_rel.is_empty() {
                    (name.clone(), dir.join(&name).is_dir())
                } else {
                    (format!("{dir_rel}/{name}"), dir.join(&name).is_dir())
                };
                if excluded.matches(&path) || self.is_ignored_path(Path::new(&path)) {
                    continue;
                }
                found.push(Note { path, is_folder, shared: true, text: body.text, author: body.author, updated: body.updated });
            }
        }
        for (key, body) in self.load_private()?.notes {
            let (path, is_folder) = match key.strip_suffix('/') {
                Some(path) => (path.to_string(), true),
                None => (key, false),
            };
            found.push(Note { path, is_folder, shared: false, text: body.text, author: body.author, updated: body.updated });
        }
        found.sort_by(|a, b| a.path.cmp(&b.path).then(a.shared.cmp(&b.shared)));
        Ok(found)
    }

    /// Writes or edits a note. An empty `text` deletes it. The same note on the other side (shared or personal) is deleted.
    pub fn set_note(&self, path: &str, is_folder: bool, shared: bool, text: &str) -> Result<()> {
        let parts = checked_rel(path)?;
        let text = text.trim();
        if text.chars().count() > MAX_NOTE_CHARS {
            bail!("{}", crate::tr!("메모는 {MAX_NOTE_CHARS}자까지 쓸 수 있습니다.", "A note can be up to {MAX_NOTE_CHARS} characters."));
        }
        let body = (!text.is_empty()).then(|| NoteBody {
            text: text.to_string(),
            author: current_author(),
            updated: Local::now(),
        });
        let rel = parts.join("/");
        self.exclusive(|| {
            if shared && body.is_some() {
                // Note files in excluded or non-backed-up folders do not appear in the list.
                let excluded = self.policy()?.filter();
                if excluded.matches(&rel) || self.is_ignored_path(Path::new(&rel)) {
                    bail!("{}", crate::tr!("백업하지 않는 항목에는 공유 메모를 달 수 없습니다. 개인 메모로 쓰세요.", "Items that are not backed up cannot have a shared note. Use a personal note."));
                }
            }
            let shared_body = if shared { body.clone() } else { None };
            self.write_shared(&parts, is_folder, shared_body)?;
            let mut private = self.load_private()?;
            match (shared, body) {
                (false, Some(body)) => {
                    private.notes.insert(key(&rel, is_folder), body);
                }
                _ => {
                    private.notes.remove(&key(&rel, is_folder));
                }
            }
            self.save_private(&private)
        })
    }

    /// Edits one shared note file. Deletes the file when no notes remain.
    fn write_shared(&self, parts: &[String], is_folder: bool, body: Option<NoteBody>) -> Result<()> {
        let (dir, name) = if is_folder {
            (parts.to_vec(), SELF_KEY.to_string())
        } else {
            (parts[..parts.len() - 1].to_vec(), parts[parts.len() - 1].clone())
        };
        let mut dir_path = self.root.clone();
        for part in &dir {
            dir_path.push(part);
            if fs::symlink_metadata(&dir_path).is_ok_and(|md| md.file_type().is_symlink()) {
                bail!("{}", crate::tr!("링크된 폴더에는 메모를 저장할 수 없습니다: {dir_path:?}", "Notes cannot be saved in a linked folder: {dir_path:?}"));
            }
        }
        let file_path = dir_path.join(NOTES_FILE);
        if !dir_path.is_dir() {
            if body.is_some() {
                bail!("{}", crate::tr!("지금 폴더에 없는 항목에는 공유 메모를 달 수 없습니다. 개인 메모로 쓰세요.", "Items that are not in the folder now cannot have a shared note. Use a personal note."));
            }
            return Ok(());
        }
        let mut file: SharedFile = match read_json(&file_path) {
            Ok(file) => file,
            // A corrupted note file does not appear in the list, so there is no note to delete. The file is left as is.
            Err(_) if body.is_none() => return Ok(()),
            Err(e) => return Err(e),
        };
        file.version = version();
        match body {
            Some(body) => {
                file.notes.insert(name, body);
            }
            None => {
                if file.notes.remove(&name).is_none() {
                    return Ok(());
                }
            }
        }
        // This modifies the project folder, so with a stalled rollback, resuming or reverting it would give a different result.
        crate::guard::ensure_no_pending_restore(self.storage_root())?;
        if file.notes.is_empty() {
            match fs::remove_file(&file_path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => return Ok(()),
            }
        }
        write_shared_json(&file_path, &file)
    }

    pub fn list_marks(&self) -> Result<Vec<Mark>> {
        Ok(self
            .load_private()?
            .marks
            .into_keys()
            .map(|key| match key.strip_suffix('/') {
                Some(path) => Mark { path: path.to_string(), is_folder: true },
                None => Mark { path: key, is_folder: false },
            })
            .collect())
    }

    pub fn set_mark(&self, path: &str, is_folder: bool, marked: bool) -> Result<()> {
        let rel = checked_rel(path)?.join("/");
        self.exclusive(|| {
            let mut private = self.load_private()?;
            if marked {
                private.marks.insert(key(&rel, is_folder), Local::now());
            } else {
                private.marks.remove(&key(&rel, is_folder));
            }
            self.save_private(&private)
        })
    }

    pub fn snapshot_notes(&self) -> Result<BTreeMap<u64, NoteBody>> {
        Ok(self.load_private()?.snapshots)
    }

    /// Deletes notes of deleted snapshots. Called by snapshot deletion, which already holds the project lock.
    pub(crate) fn forget_snapshot_notes(&self, ids: &BTreeSet<u64>) -> Result<()> {
        let mut private = self.load_private()?;
        let before = private.snapshots.len();
        private.snapshots.retain(|id, _| !ids.contains(id));
        if private.snapshots.len() != before {
            self.save_private(&private)?;
        }
        Ok(())
    }

    /// Builds JSON of the descriptions and notes of snapshots `ids`. Used to keep them separately before deleting snapshots.
    pub fn export_snapshot_notes(&self, ids: &[u64]) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Entry {
            id: u64,
            time: String,
            description: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            memo: Option<NoteBody>,
        }
        #[derive(Serialize)]
        struct Export {
            project: String,
            path: String,
            exported_at: String,
            snapshots: Vec<Entry>,
        }
        let mut memos = self.snapshot_notes()?;
        let mut snapshots = Vec::new();
        for &id in ids {
            let Ok(snap) = self.snapshots.load(id) else { continue };
            snapshots.push(Entry {
                id,
                time: snap.timestamp.format("%Y-%m-%d %H:%M:%S").to_string(),
                description: snap.note.clone(),
                memo: memos.remove(&id),
            });
        }
        let export = Export {
            project: self.config.display_name.clone().unwrap_or_else(|| self.config.project_name.clone()),
            path: self.root.display().to_string(),
            exported_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            snapshots,
        };
        Ok(serde_json::to_vec_pretty(&export)?)
    }

    /// Writes or deletes a snapshot note. Snapshot files are not modified.
    pub fn set_snapshot_note(&self, id: u64, text: &str) -> Result<()> {
        let text = text.trim();
        if text.chars().count() > MAX_NOTE_CHARS {
            bail!("{}", crate::tr!("메모는 {MAX_NOTE_CHARS}자까지 쓸 수 있습니다.", "A note can be up to {MAX_NOTE_CHARS} characters."));
        }
        self.exclusive(|| {
            if !self.snapshots.list()?.contains(&id) {
                bail!("{}", crate::tr!("회차 #{id} 이 없습니다.", "Snapshot #{id} does not exist."));
            }
            let mut private = self.load_private()?;
            if text.is_empty() {
                private.snapshots.remove(&id);
            } else {
                private.snapshots.insert(
                    id,
                    NoteBody { text: text.to_string(), author: current_author(), updated: Local::now() },
                );
            }
            self.save_private(&private)
        })
    }

    /// 2026-12-03: All date notes. Keys are `YYYY-MM-DD`.
    pub fn day_notes(&self) -> Result<BTreeMap<String, NoteBody>> {
        Ok(self.load_private()?.days)
    }

    /// 2026-12-03: Writes or deletes a date note. An empty `text` deletes it.
    pub fn set_day_note(&self, date: &str, text: &str) -> Result<()> {
        let date = checked_date(date)?;
        let text = text.trim();
        if text.chars().count() > MAX_NOTE_CHARS {
            bail!("{}", crate::tr!("메모는 {MAX_NOTE_CHARS}자까지 쓸 수 있습니다.", "A note can be up to {MAX_NOTE_CHARS} characters."));
        }
        self.exclusive(|| {
            let mut private = self.load_private()?;
            if text.is_empty() {
                if private.days.remove(&date).is_none() {
                    return Ok(());
                }
            } else {
                private.days.insert(
                    date.clone(),
                    NoteBody { text: text.to_string(), author: current_author(), updated: Local::now() },
                );
            }
            self.save_private(&private)
        })
    }
}

/// 2026-12-03: Normalizes a date from the UI to `YYYY-MM-DD`. Other formats are refused.
fn checked_date(date: &str) -> Result<String> {
    let parsed = chrono::NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
        .with_context(|| crate::tr!("날짜 형식이 올바르지 않습니다: {date:?}", "Invalid date format: {date:?}"))?;
    Ok(parsed.format("%Y-%m-%d").to_string())
}
