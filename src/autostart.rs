// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Start at Windows sign-in (current user only, no administrator rights needed).
//!
//! The state is read directly from the registry rather than a separate settings file, so
//! changes made under "Startup apps" in Task Manager are reflected as they are.

use anyhow::{Context, Result, anyhow};
use std::io::{self, ErrorKind};
use std::path::Path;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

/// Argument marking an autostart launch. Starts in the tray without showing the window.
pub const HIDDEN_ARG: &str = "--hidden";

const VALUE_NAME: &str = "FolderSVN";
const CURRENT_VERSION: &str = r"Software\Microsoft\Windows\CurrentVersion";

pub struct Autostart {
    run_key: String,
    /// Key where Task Manager records whether each startup program is enabled.
    approved_key: String,
}

impl Default for Autostart {
    fn default() -> Self {
        Self::with_base(CURRENT_VERSION)
    }
}

impl Autostart {
    /// `base` is a path under HKCU. Kept separate so tests do not touch the real autostart setting.
    #[doc(hidden)]
    pub fn with_base(base: &str) -> Self {
        Self {
            run_key: format!(r"{base}\Run"),
            approved_key: format!(r"{base}\Explorer\StartupApproved\Run"),
        }
    }

    /// True if `exe` is registered to start automatically and is not disabled in Task Manager.
    pub fn is_enabled(&self, exe: &Path) -> Result<bool> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let registered = optional(
            hkcu.open_subkey(&self.run_key)
                .and_then(|key| key.get_value::<String, _>(VALUE_NAME)),
        )
        .context(crate::lang::pick("자동 실행 설정을 읽지 못했습니다", "Could not read the auto-start setting"))?;
        let expected = command(exe)?;
        if !registered.is_some_and(|value| value.eq_ignore_ascii_case(&expected)) {
            return Ok(false);
        }

        let approved = optional(
            hkcu.open_subkey(&self.approved_key)
                .and_then(|key| key.get_raw_value(VALUE_NAME)),
        )
        .context(crate::lang::pick("시작 프로그램 상태를 읽지 못했습니다", "Could not read the startup app status"))?;
        // An odd first byte means the entry was disabled in Task Manager.
        let disabled = approved.is_some_and(|v| v.bytes.first().is_some_and(|b| b & 1 == 1));
        Ok(!disabled)
    }

    pub fn set_enabled(&self, exe: &Path, enabled: bool) -> Result<()> {
        if enabled {
            let value = command(exe)?;
            RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(&self.run_key)
                .and_then(|(key, _)| key.set_value(VALUE_NAME, &value))
                .context(crate::lang::pick("자동 실행을 등록하지 못했습니다", "Could not register auto-start"))?;
        } else {
            delete_value(&self.run_key).context(crate::lang::pick("자동 실행을 해제하지 못했습니다", "Could not turn off auto-start"))?;
        }
        // Keeps a leftover "disabled" record in Task Manager from blocking the new setting.
        delete_value(&self.approved_key).context(crate::lang::pick("시작 프로그램 상태를 정리하지 못했습니다", "Could not clean up the startup app status"))
    }
}

/// Quotes the path so it is treated as a single argument even if it contains spaces.
fn command(exe: &Path) -> Result<String> {
    let exe = exe
        .to_str()
        .ok_or_else(|| anyhow!("{}", crate::tr!("실행 파일 경로를 처리할 수 없습니다: {}", "Cannot handle the executable path: {}", exe.display())))?;
    Ok(format!("\"{exe}\" {HIDDEN_ARG}"))
}

fn delete_value(path: &str) -> io::Result<()> {
    optional(
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(path, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(VALUE_NAME)),
    )
    .map(|_| ())
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
