// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 앱 화면 잠금. 숫자 4자리로 FolderSVN 화면을 잠근다.
//!
//! 화면만 잠그며, 보관소와 프로젝트 파일은 탐색기로 열 수 있다. 번호는 무작위 값을 섞어 여러 번
//! 해시한 값만 저장한다. 4자리는 경우의 수가 적으므로 지나가는 사람을 막는 정도의 잠금이다.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// 해시를 반복하는 횟수. 잘못된 번호를 빠르게 대입하기 어렵게 한다.
const ITERATIONS: u32 = 200_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockSettings {
    pub enabled: bool,
    #[serde(default)]
    salt: String,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    iterations: u32,
    /// 사용하지 않은 지 이 시간(분)이 지나면 잠근다. 0 이면 자동으로 잠그지 않는다.
    #[serde(default)]
    pub idle_minutes: u32,
}

fn hash_pin(salt: &str, pin: &str, iterations: u32) -> String {
    let mut digest = Sha256::digest(format!("{salt}:{pin}").as_bytes());
    for _ in 1..iterations {
        digest = Sha256::digest(digest);
    }
    hex::encode(digest)
}

/// 숫자 4자리인지 확인한다.
pub fn check_pin(pin: &str) -> Result<()> {
    if pin.len() != 4 || !pin.bytes().all(|b| b.is_ascii_digit()) {
        bail!("{}", crate::tr!("잠금 번호는 숫자 4자리로 입력하세요.", "Enter a 4-digit number for the lock PIN."));
    }
    Ok(())
}

impl LockSettings {
    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join("lock.json")
    }

    /// 파일이 없으면 잠그지 않는다. 손상됐으면 잠긴 상태로 보고 오류를 반환한다.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = Self::path_in(dir);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| crate::tr!("잠금 설정을 읽을 수 없습니다: {path:?}", "Cannot read the lock settings: {path:?}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("read {path:?}")),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        crate::central::durable::write_file(&Self::path_in(dir), &serde_json::to_vec_pretty(self)?)
    }

    pub fn has_pin(&self) -> bool {
        !self.hash.is_empty()
    }

    pub fn verify(&self, pin: &str) -> bool {
        self.has_pin() && hash_pin(&self.salt, pin, self.iterations.max(1)) == self.hash
    }

    /// 새 번호를 저장한다. 이미 번호가 있으면 `current` 가 맞아야 바꿀 수 있다.
    pub fn set_pin(&mut self, current: Option<&str>, pin: &str) -> Result<()> {
        self.require_current(current)?;
        check_pin(pin)?;
        self.salt = uuid::Uuid::new_v4().simple().to_string();
        self.iterations = ITERATIONS;
        self.hash = hash_pin(&self.salt, pin, ITERATIONS);
        Ok(())
    }

    /// 잠금을 켜거나 끄거나 자동 잠금 시간을 바꾼다. 번호가 있으면 `current` 가 맞아야 한다.
    pub fn change(&mut self, current: Option<&str>, enabled: bool, idle_minutes: u32) -> Result<()> {
        if enabled && !self.has_pin() {
            bail!("{}", crate::tr!("잠금 번호를 먼저 정하세요.", "Set a lock PIN first."));
        }
        self.require_current(current)?;
        self.enabled = enabled;
        self.idle_minutes = idle_minutes.min(24 * 60);
        Ok(())
    }

    fn require_current(&self, current: Option<&str>) -> Result<()> {
        if self.has_pin() && !current.is_some_and(|pin| self.verify(pin)) {
            bail!("{}", crate::tr!("지금 잠금 번호가 맞지 않습니다.", "The current lock PIN is incorrect."));
        }
        Ok(())
    }
}
