// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Stores per-file (modification time, size, hash) records in the storage.
//!
//! After a restart, files with unchanged modification time and size are not read again. The record holds
//! only hashes stored in the backup data while saving snapshots. It is not used once deleting snapshots changes
//! the backup data (`objects_generation`); a damaged file or a different format is treated as absent and everything is rechecked.
//!
//! The record used for counting changes (`STATUS_FILE_NAME`) holds only content hashes and does not imply
//! the backup data exists, so it stays valid when backup data is deleted.
//!
//! When the storage is moved or copied elsewhere, some backup data may be missing. Using the record would
//! prevent refilling missing data, so it is not used when the saved location differs from the current one.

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

/// Name of the record file in the storage. It can be rebuilt, so it is not included in storage backups.
pub const FILE_NAME: &str = "scan_cache.gz";
/// Record used for counting changes. Its hashes are not guaranteed to be in the backup data, so snapshots do not use it.
/// It can be rebuilt, so it is not included in storage backups.
pub const STATUS_FILE_NAME: &str = "status_cache.gz";
const STATUS_FILE: &str = STATUS_FILE_NAME;
const VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    /// Storage location where the record was saved.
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

/// The saved record. None if missing or unusable.
pub fn load(storage_root: &Path, generation: u64) -> Option<BTreeMap<String, FileMeta>> {
    load_file(storage_root, FILE_NAME, Some(generation))
}

pub fn save(storage_root: &Path, generation: u64, files: &BTreeMap<String, FileMeta>) -> Result<()> {
    save_file(storage_root, FILE_NAME, generation, files)
}

/// Uses content hashes only, so a different `generation` does not discard it. Location and format are checked.
pub fn load_status(storage_root: &Path, _generation: u64) -> Option<BTreeMap<String, FileMeta>> {
    load_file(storage_root, STATUS_FILE, None)
}

pub fn save_status(storage_root: &Path, generation: u64, files: &BTreeMap<String, FileMeta>) -> Result<()> {
    save_file(storage_root, STATUS_FILE, generation, files)
}

/// If `generation` is None, the backup data generation is not checked.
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

/// Deletes the record. The next scan reads every file again.
pub fn remove(storage_root: &Path) {
    let _ = fs::remove_file(path_in(storage_root));
    let _ = fs::remove_file(storage_root.join(STATUS_FILE));
}
