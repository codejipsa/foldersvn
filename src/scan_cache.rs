// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 파일별 (수정 시각, 크기, 해시) 기록을 보관소에 저장한다.
//!
//! 앱을 다시 켜도 수정 시각과 크기가 그대로인 파일은 다시 읽지 않는다. 기록은 회차를 저장하면서
//! 백업 데이터에 넣은 해시만 담는다. 회차를 지워 백업 데이터가 바뀌면(`objects_generation`) 쓰지
//! 않으며, 파일이 깨졌거나 형식이 다르면 없는 것으로 보고 전체를 다시 확인한다.
//!
//! 변경 개수를 셀 때 쓰는 기록(`STATUS_FILE_NAME`)은 내용 해시만 담고 백업 데이터가 있다는 뜻은
//! 없으므로, 백업 데이터가 지워져도 그대로 쓴다.
//!
//! 보관소를 다른 위치로 옮기거나 복사하면 일부 백업 데이터가 빠졌을 수 있다. 기록을 쓰면 빠진
//! 데이터를 다시 채우지 못하므로, 기록을 저장한 위치와 지금 위치가 다르면 쓰지 않는다.

use anyhow::{Context, Result};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub type FileMeta = (i64, u64, String);

/// 보관소 안의 기록 파일 이름. 다시 만들 수 있으므로 보관소 백업에는 넣지 않는다.
pub const FILE_NAME: &str = "scan_cache.gz";
/// 변경 개수를 셀 때 쓰는 기록. 해시가 백업 데이터에 있다는 보장이 없어 회차에는 쓰지 않는다.
/// 다시 만들 수 있으므로 보관소 백업에는 넣지 않는다.
pub const STATUS_FILE_NAME: &str = "status_cache.gz";
const STATUS_FILE: &str = STATUS_FILE_NAME;
const VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    /// 기록을 저장한 보관소 위치.
    location: String,
    generation: u64,
    files: BTreeMap<String, FileMeta>,
}

fn location(storage_root: &Path) -> String {
    fs::canonicalize(storage_root)
        .unwrap_or_else(|_| storage_root.to_path_buf())
        .display()
        .to_string()
        .to_lowercase()
}

pub fn path_in(storage_root: &Path) -> PathBuf {
    storage_root.join(FILE_NAME)
}

/// 저장된 기록. 없거나 쓸 수 없으면 None.
pub fn load(storage_root: &Path, generation: u64) -> Option<BTreeMap<String, FileMeta>> {
    load_file(storage_root, FILE_NAME, Some(generation))
}

pub fn save(storage_root: &Path, generation: u64, files: &BTreeMap<String, FileMeta>) -> Result<()> {
    save_file(storage_root, FILE_NAME, generation, files)
}

/// 내용 해시만 쓰므로 `generation` 이 달라도 버리지 않는다. 위치와 형식은 확인한다.
pub fn load_status(storage_root: &Path, _generation: u64) -> Option<BTreeMap<String, FileMeta>> {
    load_file(storage_root, STATUS_FILE, None)
}

pub fn save_status(storage_root: &Path, generation: u64, files: &BTreeMap<String, FileMeta>) -> Result<()> {
    save_file(storage_root, STATUS_FILE, generation, files)
}

/// `generation` 이 None 이면 백업 데이터 세대를 확인하지 않는다.
fn load_file(storage_root: &Path, name: &str, generation: Option<u64>) -> Option<BTreeMap<String, FileMeta>> {
    let bytes = fs::read(storage_root.join(name)).ok()?;
    let mut json = Vec::new();
    GzDecoder::new(bytes.as_slice()).read_to_end(&mut json).ok()?;
    let stored: Stored = serde_json::from_slice(&json).ok()?;
    let same_place = stored.location == location(storage_root);
    let same_generation = generation.is_none_or(|g| stored.generation == g);
    (stored.version == VERSION && same_place && same_generation).then_some(stored.files)
}

fn save_file(storage_root: &Path, name: &str, generation: u64, files: &BTreeMap<String, FileMeta>) -> Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let stored = Stored { version: VERSION, location: location(storage_root), generation, files: files.clone() };
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&serde_json::to_vec(&stored)?)?;
    let bytes = encoder.finish()?;
    let path = storage_root.join(name);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = storage_root.join(format!(".{name}.{}-{n}.tmp", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("write {tmp:?}"))?;
    fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    }).with_context(|| format!("rename {tmp:?}"))
}

/// 기록을 지운다. 다음에는 모든 파일을 다시 읽는다.
pub fn remove(storage_root: &Path) {
    let _ = fs::remove_file(path_in(storage_root));
    let _ = fs::remove_file(storage_root.join(STATUS_FILE));
}
