// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 파일·폴더 메모, 회차 메모, 중요 표시.
//!
//! 공유 메모는 메모가 달린 항목이 들어 있는 폴더의 `.foldersvn-notes.json` 에 저장한다. 폴더를
//! 압축하거나 복사해 넘기면 메모도 함께 가고, 회차에도 함께 저장된다. 폴더 자신의 메모는 그
//! 폴더 안 메모 파일의 `.` 항목에 둔다. 개인 메모와 회차 메모, 중요 표시는 보관소에만 둔다.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

use crate::repo::Repo;

/// 폴더마다 두는 공유 메모 파일.
pub const NOTES_FILE: &str = ".foldersvn-notes.json";
/// 메모 하나의 최대 글자 수.
pub const MAX_NOTE_CHARS: usize = 2000;
const SELF_KEY: &str = ".";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteBody {
    pub text: String,
    #[serde(default)]
    pub author: String,
    pub updated: DateTime<Local>,
}

/// 화면에 보여줄 메모.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    /// 프로젝트 기준 상대 경로.
    pub path: String,
    pub is_folder: bool,
    /// true 면 폴더 안에 저장돼 폴더를 넘겨받은 사람도 본다.
    pub shared: bool,
    pub text: String,
    pub author: String,
    pub updated: DateTime<Local>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SharedFile {
    #[serde(default = "version")]
    version: u32,
    /// 같은 폴더 안의 이름(폴더 자신은 ".") → 메모.
    #[serde(default)]
    notes: BTreeMap<String, NoteBody>,
}

fn version() -> u32 {
    1
}

/// 보관소에 두는 개인 메모와 중요 표시, 회차 메모. 키는 상대 경로이며 폴더는 끝에 `/` 를 붙인다.
#[derive(Debug, Default, Serialize, Deserialize)]
struct PrivateFile {
    #[serde(default)]
    notes: BTreeMap<String, NoteBody>,
    #[serde(default)]
    marks: BTreeMap<String, DateTime<Local>>,
    #[serde(default)]
    snapshots: BTreeMap<u64, NoteBody>,
    /// 2026-12-03: 날짜 메모. 키는 `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    days: BTreeMap<String, NoteBody>,
}

/// 중요 표시. 폴더에 표시하면 그 안의 항목 모두에 해당한다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mark {
    pub path: String,
    pub is_folder: bool,
}

/// 메모를 쓴 사람. 윈도우 사용자 이름을 쓴다.
pub fn current_author() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
}

fn key(path: &str, is_folder: bool) -> String {
    if is_folder { format!("{path}/") } else { path.to_string() }
}

/// 화면에서 받은 상대 경로를 확인한다. 프로젝트 밖이나 다른 드라이브를 가리킬 수 없다.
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

/// `tmp` 에 모두 쓰고 디스크에 내린 뒤 바꿔치기한다. 실패하면 `tmp` 를 지운다.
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

/// 프로젝트 폴더 안의 공유 메모 파일. 임시 파일 이름은 스냅샷과 감시에서 빠지는 형식을 쓴다.
fn write_shared_json(path: &Path, value: &SharedFile) -> Result<()> {
    write_durable(path, &crate::repo::temp_path(path), &serde_json::to_vec_pretty(value)?)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// 보관소의 개인 메모. 바꾸기 전 내용을 `.bak` 으로 남긴다.
fn write_private_json(path: &Path, value: &PrivateFile) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    // 지금 파일이 정상일 때만 `.bak` 을 바꾼다. 손상된 파일로 덮으면 되살릴 사본이 없어진다.
    if let Ok(current) = fs::read(path)
        && serde_json::from_slice::<PrivateFile>(&current).is_ok()
    {
        let bak = backup_path(path);
        write_durable(&bak, &bak.with_extension("bak.tmp"), &current)?;
    }
    write_durable(path, &path.with_extension("json.tmp"), &bytes)
}

/// 개인 메모를 읽는다. 파일이 없거나 손상됐으면 `.bak` 을 읽는다.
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
        // 보관소가 옮겨졌을 때 예전 위치에 만들지 않도록 저장소가 있는지부터 확인한다.
        self.policy()?;
        write_private_json(&self.private_path(), file)
    }

    /// 공유 메모와 개인 메모를 모두 읽는다. 백업하지 않거나 제외한 폴더는 보지 않는다.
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
            // 손상된 메모 파일이 있어도 나머지 메모는 보여준다.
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

    /// 메모를 쓰거나 고친다. `text` 가 비어 있으면 지운다. 공유와 개인 중 다른 쪽의 같은 메모는 지운다.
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
                // 제외하거나 백업하지 않는 폴더의 메모 파일은 목록에 보이지 않는다.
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

    /// 공유 메모 파일 하나를 고친다. 메모가 모두 없어지면 파일을 지운다.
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
            // 손상된 메모 파일은 목록에 보이지 않으므로 지울 메모도 없다. 파일은 그대로 둔다.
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
        // 프로젝트 폴더를 바꾸므로, 멈춘 롤백이 있으면 이어서 하거나 되돌릴 때 결과가 달라진다.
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

    /// 삭제한 회차의 메모를 지운다. 회차 삭제가 이미 프로젝트 잠금을 잡고 부른다.
    pub(crate) fn forget_snapshot_notes(&self, ids: &BTreeSet<u64>) -> Result<()> {
        let mut private = self.load_private()?;
        let before = private.snapshots.len();
        private.snapshots.retain(|id, _| !ids.contains(id));
        if private.snapshots.len() != before {
            self.save_private(&private)?;
        }
        Ok(())
    }

    /// `ids` 회차의 설명과 메모를 JSON 으로 만든다. 회차를 지우기 전에 따로 보관할 때 쓴다.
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

    /// 회차 메모를 쓰거나 지운다. 회차 파일은 바꾸지 않는다.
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

    /// 2026-12-03: 날짜 메모 전체. 키는 `YYYY-MM-DD`.
    pub fn day_notes(&self) -> Result<BTreeMap<String, NoteBody>> {
        Ok(self.load_private()?.days)
    }

    /// 2026-12-03: 날짜 메모를 쓰거나 지운다. `text` 가 비어 있으면 지운다.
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

/// 2026-12-03: 화면에서 받은 날짜를 `YYYY-MM-DD` 로 맞춘다. 다른 형식은 거부한다.
fn checked_date(date: &str) -> Result<String> {
    let parsed = chrono::NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d")
        .with_context(|| crate::tr!("날짜 형식이 올바르지 않습니다: {date:?}", "Invalid date format: {date:?}"))?;
    Ok(parsed.format("%Y-%m-%d").to_string())
}
