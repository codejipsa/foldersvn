// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 설정 파일을 정전에도 깨지지 않게 쓰고, 손상됐을 때 사본으로 읽는다.
//!
//! 쓰기: 임시 파일에 모두 쓰고 디스크에 내린 뒤 이름을 바꾸고, 상위 폴더도 디스크에 내린다.
//! 사본: 저장할 때마다 같은 내용을 `<파일>.bak` 에도 쓴다. 본 파일을 읽을 수 없으면 사본을 읽고,
//! 그 사실을 [`take_recovered`] 로 알려 화면에 표시할 수 있게 한다.

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 본 파일이 손상돼 사본으로 읽은 파일. 화면이 가져가면 비운다.
static RECOVERED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// 본 파일이 손상돼 `.bak` 사본으로 읽은 파일 목록을 가져오고 비운다.
pub fn take_recovered() -> Vec<PathBuf> {
    std::mem::take(&mut *RECOVERED.lock().unwrap_or_else(|e| e.into_inner()))
}

fn note_recovered(path: &Path) {
    let mut list = RECOVERED.lock().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|p| p == path) {
        list.push(path.to_path_buf());
    }
}

/// `<파일>.bak`. 확장자를 바꾸지 않고 덧붙인다.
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

/// 이미 쓴 파일의 내용을 디스크에 내린다. 윈도우는 쓰기 권한으로 연 핸들이어야 한다.
pub fn sync_file(path: &Path) -> Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.sync_all())
        .with_context(|| format!("sync {path:?}"))
}

/// 폴더의 이름 목록(이름 바꾸기·새 파일)을 디스크에 내린다. 지원하지 않는 파일 시스템이 있어
/// 실패는 무시한다. NTFS 는 이름 변경을 저널에 기록한다.
pub fn sync_dir(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS: 폴더 핸들을 열 때 필요하다.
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

/// 폴더 아래의 모든 폴더를 디스크에 내린다. 아래쪽 폴더부터 처리한다.
pub fn sync_tree_dirs(root: &Path) {
    for entry in walkdir::WalkDir::new(root).contents_first(true).into_iter().flatten() {
        if entry.file_type().is_dir() {
            sync_dir(entry.path());
        }
    }
}

/// `tmp` 에 모두 쓰고 디스크에 내린 뒤 `path` 로 이름을 바꾸고 상위 폴더도 내린다.
/// 실패하면 `tmp` 를 지운다. 상위 폴더는 만들지 않는다.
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

/// `<파일>.tmp` 를 거쳐 안전하게 쓴다.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    write_with_tmp(path, &default_tmp(path), bytes)
}

/// JSON 으로 저장하고 같은 내용을 `.bak` 에도 남긴다. 본 파일을 먼저 쓰므로 사본이 본 파일보다
/// 앞선 내용을 갖는 일은 없다. 사본을 쓰지 못해도 본 파일은 저장된 상태다.
pub fn save_json_with_backup<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_file(path, &bytes)?;
    let bak = bak_path(path);
    // 본 파일은 이미 저장됐으므로 사본 실패를 저장 실패로 알리지 않는다. 다음 저장 때 다시 쓴다.
    if let Err(e) = write_file(&bak, &bytes) {
        eprintln!("{}", crate::tr!("사본을 저장하지 못했습니다: {bak:?}: {e:#}", "Could not save the backup copy: {bak:?}: {e:#}"));
    }
    Ok(())
}

/// 본 파일을 읽고, 손상됐으면 `.bak` 을 읽는다. 본 파일이 없으면 None 이다. 사용자가 본 파일을
/// 지워 초기화한 경우 사본으로 되살리지 않는다. 둘 다 읽을 수 없으면 어떤 파일인지와 지우면
/// 초기화된다는 안내를 담은 오류를 반환한다.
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
