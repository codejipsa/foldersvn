// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Writes settings files so they survive power loss, and reads a copy when they are damaged.
//!
//! Write: write everything to a temp file, flush it to disk, rename it, then flush the parent folder.
//! Copy: every save also writes the same content to `<file>.bak`. If the main file is unreadable the copy
//! is read, and [`take_recovered`] reports it so the screen can show it.

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Files read from the copy because the main file was damaged. Cleared when the screen takes them.
static RECOVERED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Takes and clears the list of files read from the `.bak` copy because the main file was damaged.
pub fn take_recovered() -> Vec<PathBuf> {
    std::mem::take(&mut *RECOVERED.lock().unwrap_or_else(|e| e.into_inner()))
}

fn note_recovered(path: &Path) {
    let mut list = RECOVERED.lock().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|p| p == path) {
        list.push(path.to_path_buf());
    }
}

/// `<file>.bak`. Appended without replacing the extension.
pub fn bak_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn default_tmp(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Flushes the contents of an already written file to disk. On Windows the handle must be opened for writing.
pub fn sync_file(path: &Path) -> Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.sync_all())
        .with_context(|| format!("sync {path:?}"))
}

/// Flushes a folder's name list (renames, new files) to disk. Failures are ignored because some file
/// systems do not support it. NTFS journals renames.
pub fn sync_dir(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS: required to open a folder handle.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        if let Ok(f) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
        {
            let _ = f.sync_all();
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(f) = fs::File::open(dir) {
            let _ = f.sync_all();
        }
    }
}

/// Flushes every folder under a folder to disk, deepest first.
pub fn sync_tree_dirs(root: &Path) {
    for entry in walkdir::WalkDir::new(root).contents_first(true).into_iter().flatten() {
        if entry.file_type().is_dir() {
            sync_dir(entry.path());
        }
    }
}

/// Writes everything to `tmp`, flushes it, renames it to `path` and flushes the parent folder.
/// Deletes `tmp` on failure. Does not create the parent folder.
pub fn write_with_tmp(path: &Path, tmp: &Path, bytes: &[u8]) -> Result<()> {
    let write = || -> Result<()> {
        let mut file = fs::File::create(tmp).with_context(|| format!("create {tmp:?}"))?;
        file.write_all(bytes).with_context(|| format!("write {tmp:?}"))?;
        file.sync_all().with_context(|| format!("sync {tmp:?}"))?;
        drop(file);
        fs::rename(tmp, path).with_context(|| format!("rename {tmp:?}"))
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(tmp);
    })?;
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// Writes safely through `<file>.tmp`.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    write_with_tmp(path, &default_tmp(path), bytes)
}

/// Saves as JSON and also writes the same content to `.bak`. The main file is written first, so the copy
/// is never ahead of it. If the copy cannot be written, the main file is still saved.
pub fn save_json_with_backup<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_file(path, &bytes)?;
    let bak = bak_path(path);
    // The main file is already saved, so a copy failure is not reported as a save failure. The next save retries it.
    if let Err(e) = write_file(&bak, &bytes) {
        eprintln!("{}", crate::tr!("사본을 저장하지 못했습니다: {bak:?}: {e:#}", "Could not save the backup copy: {bak:?}: {e:#}"));
    }
    Ok(())
}

/// Reads the main file, or `.bak` if it is damaged. None if the main file does not exist. A main file
/// deleted by the user to reset is not restored from the copy. If neither can be read, returns an error
/// naming the file and stating that deleting it resets it.
pub fn load_json_with_backup<T: DeserializeOwned>(path: &Path, what: &str) -> Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| crate::tr!("{what} 파일을 읽을 수 없습니다: {path:?}", "Cannot read the {what} file: {path:?}")),
    };
    let main_err = match serde_json::from_slice::<T>(&bytes) {
        Ok(value) => return Ok(Some(value)),
        Err(e) => e,
    };
    let bak = bak_path(path);
    match fs::read(&bak).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<T>(&b)?)) {
        Ok(value) => {
            eprintln!("{}", crate::tr!("{what} 파일이 손상돼 마지막으로 저장한 사본으로 읽었습니다: {path:?}", "The {what} file is damaged, so the last saved copy was read: {path:?}"));
            note_recovered(path);
            Ok(Some(value))
        }
        Err(_) => Err(anyhow::Error::from(main_err)).with_context(|| {
            crate::tr!(
                "{what} 파일이 손상돼 읽을 수 없고 사본({bak:?})도 쓸 수 없습니다: {path:?}. \
                 이 파일을 지우면 {what}이(가) 처음 상태로 돌아갑니다.", "The {what} file is damaged and cannot be read, and its copy ({bak:?}) cannot be used either: {path:?}. Deleting this file resets the {what} to its initial state."
            )
        }),
    }
}
