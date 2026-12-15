// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const READ_BUFFER_SIZE: usize = 64 * 1024;
const COPY_BUFFER_SIZE: usize = 1024 * 1024;

/// Counter that keeps temp files distinct when several threads store files with the same content at once.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub struct ObjectStore {
    root: PathBuf,
}

/// Why a file could not be stored. Distinguishes failing to read the original from failing to write the storage.
#[derive(Debug)]
pub(crate) enum SaveFileError {
    Read(anyhow::Error),
    Store(anyhow::Error),
}

impl SaveFileError {
    pub(crate) fn into_inner(self) -> anyhow::Error {
        match self {
            Self::Read(e) | Self::Store(e) => e,
        }
    }
}

/// Computes hash and size without loading the whole file into memory.
fn hash_reader(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path).with_context(|| format!("open {path:?}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; READ_BUFFER_SIZE];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buffer)
            .with_context(|| format!("read {path:?}"))?;
        if n == 0 {
            return Ok((hex::encode(hasher.finalize()), size));
        }
        hasher.update(&buffer[..n]);
        size += n as u64;
    }
}

impl ObjectStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn hash_of(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hex::encode(hasher.finalize())
    }

    fn path_for(&self, hash: &str) -> PathBuf {
        self.root.join(&hash[..2]).join(&hash[2..])
    }

    /// The hash comes from a snapshot file, so its format is checked before using it as a path.
    fn checked_path(&self, hash: &str) -> Result<PathBuf> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("{}", crate::tr!("잘못된 백업 데이터 해시: {hash:?}", "Invalid backup data hash: {hash:?}"));
        }
        Ok(self.path_for(hash))
    }

    pub fn exists(&self, hash: &str) -> bool {
        self.checked_path(hash).is_ok_and(|path| path.exists())
    }

    pub fn size(&self, hash: &str) -> Option<u64> {
        let md = fs::metadata(self.checked_path(hash).ok()?).ok()?;
        md.is_file().then(|| md.len())
    }

    /// Call only for data that no snapshot uses.
    pub(crate) fn remove(&self, hash: &str) -> Result<()> {
        let path = self.checked_path(hash)?;
        fs::remove_file(&path).with_context(|| format!("remove {path:?}"))
    }

    /// Returns data not in `used` and temp files left by interrupted writes, with their sizes. Files not named by
    /// this storage are excluded. Call under the storage lock so that no file is being written.
    pub(crate) fn unused(&self, used: &HashSet<String>) -> Result<Vec<(PathBuf, u64)>> {
        let is_hex = |name: &str, len| {
            name.len() == len && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        let mut unused = Vec::new();
        for dir in fs::read_dir(&self.root).with_context(|| format!("read {:?}", self.root))? {
            let dir = dir?;
            let prefix = dir.file_name().to_string_lossy().into_owned();
            if !dir.file_type()?.is_dir() || !is_hex(&prefix, 2) {
                continue;
            }
            for entry in fs::read_dir(dir.path())? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                // Temp files are named `{hash}.tmp` or `{hash}.{n}.tmp`.
                let is_unused = match name.strip_suffix(".tmp") {
                    Some(rest) => is_hex(rest.split_once('.').map_or(rest, |(hash, _)| hash), 62),
                    None => is_hex(&name, 62) && !used.contains(&format!("{prefix}{name}")),
                };
                if is_unused && entry.file_type()?.is_file() {
                    unused.push((entry.path(), entry.metadata()?.len()));
                }
            }
        }
        Ok(unused)
    }

    /// Existing data of a different size is treated as damaged and rewritten.
    /// Reading the content on every save is slow, so hashes are verified before restore.
    pub fn save(&self, bytes: &[u8]) -> Result<String> {
        let hash = Self::hash_of(bytes);
        let same_size = fs::metadata(self.path_for(&hash))
            .is_ok_and(|md| md.is_file() && md.len() == bytes.len() as u64);
        if !same_size {
            self.write(&hash, bytes)?;
        }
        Ok(hash)
    }

    /// Also verifies the hash of existing data and rewrites it if missing or damaged.
    pub fn save_verified(&self, bytes: &[u8]) -> Result<String> {
        let hash = Self::hash_of(bytes);
        if self.verify(&hash).is_err() {
            self.write(&hash, bytes)?;
            self.verify(&hash)?;
        }
        Ok(hash)
    }

    /// Stores a file and returns its hash. `size` is the size seen during the scan.
    /// Files larger than `crate::parallel::STREAM_THRESHOLD` are not loaded into memory. The hash is computed
    /// first and nothing is written if the data exists; otherwise it is streamed to a temp file and swapped in.
    /// The stored data and name are the same as with `save`.
    pub(crate) fn save_file(&self, path: &Path, size: u64) -> Result<String, SaveFileError> {
        if size <= crate::parallel::STREAM_THRESHOLD {
            let bytes = fs::read(path)
                .with_context(|| format!("read {path:?}"))
                .map_err(SaveFileError::Read)?;
            return self.save(&bytes).map_err(SaveFileError::Store);
        }
        let (hash, len) = hash_reader(path).map_err(SaveFileError::Read)?;
        let same_size = fs::metadata(self.path_for(&hash))
            .is_ok_and(|md| md.is_file() && md.len() == len);
        if same_size {
            return Ok(hash);
        }
        self.write_from(path, &hash)
    }

    /// Stores a file while reading it in chunks and verifies the hash of the stored data. Rewrites existing data
    /// if it is damaged.
    pub fn save_file_verified(&self, path: &Path) -> Result<String> {
        let hash = Self::hash_file(path)?;
        if self.verify(&hash).is_ok() {
            return Ok(hash);
        }
        let stored = self.write_from(path, &hash).map_err(SaveFileError::into_inner)?;
        self.verify(&stored)?;
        Ok(stored)
    }

    /// Streams `path` into a temp file, flushes it to disk and renames it to the hash name.
    /// `expected` is the precomputed hash. If the file changed in between, it is stored under the hash of what was actually written.
    fn write_from(&self, path: &Path, expected: &str) -> Result<String, SaveFileError> {
        let tmp = self.temp_for(expected).map_err(SaveFileError::Store)?;
        let mut source = fs::File::open(path)
            .with_context(|| format!("open {path:?}"))
            .map_err(SaveFileError::Read)?;
        let mut file = fs::File::create(&tmp)
            .with_context(|| format!("create {tmp:?}"))
            .map_err(SaveFileError::Store)?;
        let copied = (|| -> Result<String, SaveFileError> {
            let mut hasher = Sha256::new();
            let mut buffer = vec![0; COPY_BUFFER_SIZE];
            let mut size = 0u64;
            loop {
                let n = source
                    .read(&mut buffer)
                    .with_context(|| format!("read {path:?}"))
                    .map_err(SaveFileError::Read)?;
                if n == 0 {
                    break;
                }
                file.write_all(&buffer[..n])
                    .with_context(|| format!("write {tmp:?}"))
                    .map_err(SaveFileError::Store)?;
                hasher.update(&buffer[..n]);
                size += n as u64;
            }
            let store = |e: std::io::Error| SaveFileError::Store(anyhow::Error::from(e));
            file.sync_all().map_err(store)?;
            let written = file.metadata().map_err(store)?.len();
            if written != size {
                return Err(SaveFileError::Store(anyhow::anyhow!("{}", crate::tr!(
                    "저장한 크기가 다릅니다: {tmp:?} ({written} / {size})", "Saved size differs: {tmp:?} ({written} / {size})"
                ))));
            }
            let hash = hex::encode(hasher.finalize());
            let dest = self.path_for(&hash);
            if hash != expected {
                self.make_parent(&dest).map_err(SaveFileError::Store)?;
            }
            Ok(hash)
        })();
        drop(file);
        let stored = copied.and_then(|hash| {
            let dest = self.path_for(&hash);
            fs::rename(&tmp, &dest)
                .with_context(|| format!("rename {tmp:?}"))
                .map_err(SaveFileError::Store)?;
            Ok(hash)
        });
        if stored.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        stored
    }

    /// Creates only one level so that a moved storage is not recreated at its old location.
    fn make_parent(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && let Err(e) = fs::create_dir(parent)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e).with_context(|| format!("mkdir {parent:?}"));
        }
        Ok(())
    }

    /// Temp file path for writing `hash` data. Creates the parent folder.
    fn temp_for(&self, hash: &str) -> Result<PathBuf> {
        let path = self.path_for(hash);
        self.make_parent(&path)?;
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        Ok(path.with_extension(format!("{}-{n}.tmp", std::process::id())))
    }

    fn write(&self, hash: &str, bytes: &[u8]) -> Result<()> {
        let path = self.path_for(hash);
        let tmp = self.temp_for(hash)?;
        let mut f = fs::File::create(&tmp).with_context(|| format!("create {tmp:?}"))?;
        f.write_all(bytes)
            .with_context(|| format!("write {tmp:?}"))?;
        let written = f.sync_all().map_err(anyhow::Error::from).and_then(|()| {
            drop(f);
            fs::rename(&tmp, &path).with_context(|| format!("rename {tmp:?}"))
        });
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    pub fn load(&self, hash: &str) -> Result<Vec<u8>> {
        let path = self.checked_path(hash)?;
        let bytes = fs::read(&path).with_context(|| format!("read {path:?}"))?;
        if Self::hash_of(&bytes) != hash {
            bail!("{}", crate::tr!("백업 데이터 손상: {path:?}", "Backup data is damaged: {path:?}"));
        }
        Ok(bytes)
    }

    /// Copies data to a new file at `dest` without loading it into memory. Never overwrites an existing
    /// file; removes the created file if the copy fails or the hash differs. `on_copied` receives the bytes
    /// copied so far.
    pub(crate) fn copy_to(
        &self,
        hash: &str,
        dest: &Path,
        on_copied: impl FnMut(u64),
    ) -> Result<u64> {
        self.copy_to_durable(hash, dest, false, on_copied)
    }

    /// Same as `copy_to`; if `durable`, waits until the data is on disk after verifying the hash.
    pub(crate) fn copy_to_durable(
        &self,
        hash: &str,
        dest: &Path,
        durable: bool,
        mut on_copied: impl FnMut(u64),
    ) -> Result<u64> {
        let path = self.checked_path(hash)?;
        let mut source = fs::File::open(&path).with_context(|| format!("open {path:?}"))?;
        let mut file =
            fs::File::create_new(dest).with_context(|| format!("create {dest:?}"))?;
        let copied = (|| -> Result<u64> {
            let mut hasher = Sha256::new();
            let mut buffer = vec![0; COPY_BUFFER_SIZE];
            let mut size = 0;
            loop {
                let n = source
                    .read(&mut buffer)
                    .with_context(|| format!("read {path:?}"))?;
                if n == 0 {
                    break;
                }
                file.write_all(&buffer[..n])
                    .with_context(|| format!("write {dest:?}"))?;
                hasher.update(&buffer[..n]);
                size += n as u64;
                on_copied(size);
            }
            if hex::encode(hasher.finalize()) != hash {
                bail!("{}", crate::tr!("백업 데이터 손상: {path:?}", "Backup data is damaged: {path:?}"));
            }
            if durable {
                file.sync_all().with_context(|| format!("sync {dest:?}"))?;
            }
            Ok(size)
        })();
        drop(file);
        if copied.is_err() {
            let _ = fs::remove_file(dest);
        }
        copied
    }

    /// Computes a hash without loading the whole file into memory.
    pub fn hash_file(path: &Path) -> Result<String> {
        hash_reader(path).map(|(hash, _)| hash)
    }

    /// Verifies the hash without loading the data into memory. Returns the size if valid.
    pub fn verify(&self, hash: &str) -> Result<u64> {
        let path = self.checked_path(hash)?;
        let mut file = fs::File::open(&path).with_context(|| format!("open {path:?}"))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; READ_BUFFER_SIZE];
        let mut size = 0;
        loop {
            let n = file
                .read(&mut buffer)
                .with_context(|| format!("read {path:?}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            size += n as u64;
        }
        if hex::encode(hasher.finalize()) != hash {
            bail!("{}", crate::tr!("백업 데이터 손상: {path:?}", "Backup data is damaged: {path:?}"));
        }
        Ok(size)
    }
}
