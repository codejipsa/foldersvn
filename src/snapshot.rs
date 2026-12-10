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

/// 같은 내용의 파일을 여러 스레드가 동시에 저장해도 임시 파일이 겹치지 않게 하는 번호.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub struct ObjectStore {
    root: PathBuf,
}

/// 파일을 저장하지 못한 원인. 원본을 읽지 못한 것과 보관소에 쓰지 못한 것을 구분한다.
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

/// 파일을 메모리에 모두 올리지 않고 해시와 크기를 계산한다.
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

    /// 해시는 스냅샷 파일에서 읽은 값이므로 경로로 쓰기 전에 형식을 확인한다.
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

    /// 어떤 스냅샷도 쓰지 않는 데이터에만 호출해야 한다.
    pub(crate) fn remove(&self, hash: &str) -> Result<()> {
        let path = self.checked_path(hash)?;
        fs::remove_file(&path).with_context(|| format!("remove {path:?}"))
    }

    /// `used` 에 없는 데이터와 쓰다가 중단된 임시 파일을 크기와 함께 반환한다. 이 저장소가 만든
    /// 이름이 아닌 파일은 넣지 않는다. 쓰는 중인 파일이 없도록 저장소 잠금 안에서 호출해야 한다.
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
                // 임시 파일은 `{해시}.tmp` 또는 `{해시}.{번호}.tmp` 이다.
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

    /// 크기가 다른 기존 데이터는 손상된 것으로 보고 다시 쓴다.
    /// 저장할 때마다 내용까지 읽으면 느려지므로 해시는 복원 전에 검사한다.
    pub fn save(&self, bytes: &[u8]) -> Result<String> {
        let hash = Self::hash_of(bytes);
        let same_size = fs::metadata(self.path_for(&hash))
            .is_ok_and(|md| md.is_file() && md.len() == bytes.len() as u64);
        if !same_size {
            self.write(&hash, bytes)?;
        }
        Ok(hash)
    }

    /// 기존 데이터의 해시까지 검사하고, 없거나 손상됐으면 다시 쓴다.
    pub fn save_verified(&self, bytes: &[u8]) -> Result<String> {
        let hash = Self::hash_of(bytes);
        if self.verify(&hash).is_err() {
            self.write(&hash, bytes)?;
            self.verify(&hash)?;
        }
        Ok(hash)
    }

    /// 파일을 저장하고 해시를 반환한다. `size` 는 스캔할 때 확인한 크기다.
    /// `crate::parallel::STREAM_THRESHOLD` 보다 큰 파일은 메모리에 모두 올리지 않는다. 먼저 해시만
    /// 계산해 같은 데이터가 있으면 쓰지 않고, 없으면 읽으면서 임시 파일에 쓴 뒤 바꿔치기한다.
    /// 저장한 데이터와 이름은 `save` 와 같다.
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

    /// 파일을 나눠 읽으며 저장하고, 저장한 데이터의 해시까지 검사한다. 기존 데이터가 손상됐으면
    /// 다시 쓴다.
    pub fn save_file_verified(&self, path: &Path) -> Result<String> {
        let hash = Self::hash_file(path)?;
        if self.verify(&hash).is_ok() {
            return Ok(hash);
        }
        let stored = self.write_from(path, &hash).map_err(SaveFileError::into_inner)?;
        self.verify(&stored)?;
        Ok(stored)
    }

    /// `path` 를 읽으면서 임시 파일에 쓰고, 디스크에 기록한 뒤 해시 이름으로 바꿔치기한다.
    /// `expected` 는 미리 계산한 해시다. 그 사이 파일이 바뀌었으면 실제로 쓴 내용의 해시로 저장한다.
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

    /// 저장소가 옮겨졌을 때 예전 위치에 다시 만들지 않도록 한 단계만 만든다.
    fn make_parent(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && let Err(e) = fs::create_dir(parent)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(e).with_context(|| format!("mkdir {parent:?}"));
        }
        Ok(())
    }

    /// `hash` 데이터를 쓸 임시 파일 경로. 상위 폴더를 만든다.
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

    /// 데이터를 메모리에 모두 올리지 않고 `dest` 에 새 파일로 복사한다. 기존 파일은 덮어쓰지
    /// 않으며, 복사하지 못했거나 해시가 다르면 만든 파일을 지운다. `on_copied` 에는 지금까지
    /// 복사한 크기를 넘긴다.
    pub(crate) fn copy_to(
        &self,
        hash: &str,
        dest: &Path,
        on_copied: impl FnMut(u64),
    ) -> Result<u64> {
        self.copy_to_durable(hash, dest, false, on_copied)
    }

    /// `copy_to` 와 같고, `durable` 이면 해시를 확인한 뒤 디스크에 기록될 때까지 기다린다.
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

    /// 파일을 메모리에 모두 올리지 않고 해시를 계산한다.
    pub fn hash_file(path: &Path) -> Result<String> {
        hash_reader(path).map(|(hash, _)| hash)
    }

    /// 데이터를 메모리에 모두 올리지 않고 해시를 검사한다. 정상이면 크기를 반환한다.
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
