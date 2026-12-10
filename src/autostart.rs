// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Windows 로그인 시 자동 실행 (현재 사용자 전용, 관리자 권한 불필요).
//!
//! 상태를 별도 설정 파일에 저장하지 않고 레지스트리에서 직접 읽는다. 작업 관리자의
//! "시작 프로그램"에서 바꾼 상태도 그대로 반영하기 위해서다.

use anyhow::{Context, Result, anyhow};
use std::io::{self, ErrorKind};
use std::path::Path;
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};

/// 자동 실행으로 시작됐음을 나타내는 인자. 창을 띄우지 않고 트레이에서 시작한다.
pub const HIDDEN_ARG: &str = "--hidden";

const VALUE_NAME: &str = "FolderSVN";
const CURRENT_VERSION: &str = r"Software\Microsoft\Windows\CurrentVersion";

pub struct Autostart {
    run_key: String,
    /// 작업 관리자가 시작 프로그램의 사용 여부를 기록하는 키.
    approved_key: String,
}

impl Default for Autostart {
    fn default() -> Self {
        Self::with_base(CURRENT_VERSION)
    }
}

impl Autostart {
    /// `base` 는 HKCU 아래의 경로. 테스트에서 실제 자동 실행 설정을 건드리지 않기 위해 분리했다.
    #[doc(hidden)]
    pub fn with_base(base: &str) -> Self {
        Self {
            run_key: format!(r"{base}\Run"),
            approved_key: format!(r"{base}\Explorer\StartupApproved\Run"),
        }
    }

    /// `exe` 가 자동 실행되도록 등록되어 있고 작업 관리자에서 꺼지지 않았으면 true.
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
        // 첫 바이트가 홀수이면 작업 관리자에서 사용 안 함으로 바꾼 상태다.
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
        // 작업 관리자에 남은 "사용 안 함" 기록이 새 설정을 막지 않게 한다.
        delete_value(&self.approved_key).context(crate::lang::pick("시작 프로그램 상태를 정리하지 못했습니다", "Could not clean up the startup app status"))
    }
}

/// 경로에 공백이 있어도 하나의 인자로 처리되도록 따옴표로 감싼다.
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
