// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! App screen lock. Locks the FolderSVN window with a 4-digit PIN.
//!
//! Only the window is locked; the storage folder and project files stay reachable from Explorer. The PIN
//! is stored only as a salted, iterated hash. 4 digits give few combinations, so this only stops casual access.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Number of hash iterations. Slows down brute-force guessing of the PIN.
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
    /// Lock after this many minutes of inactivity. 0 disables auto-lock.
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

/// Checks that the PIN is exactly 4 digits.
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

    /// No file means no lock. A corrupt file is treated as locked and returns an error.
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

    /// Stores a new PIN. If a PIN already exists, `current` must match to change it.
    pub fn set_pin(&mut self, current: Option<&str>, pin: &str) -> Result<()> {
        self.require_current(current)?;
        check_pin(pin)?;
        self.salt = uuid::Uuid::new_v4().simple().to_string();
        self.iterations = ITERATIONS;
        self.hash = hash_pin(&self.salt, pin, ITERATIONS);
        Ok(())
    }

    /// Enables or disables the lock or changes the auto-lock time. If a PIN exists, `current` must match.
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
