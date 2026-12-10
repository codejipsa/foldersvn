// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: 윈도우 알림. 스냅샷 저장, 실패, 일정에 따른 보관소 백업 결과에 쓴다.
//!
//! 설치 프로그램 없이 실행하는 앱은 알림에 표시할 앱 이름을 레지스트리에 등록해야 한다.
//! 현재 사용자 범위(HKCU)에만 등록한다.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// 알림에 표시할 앱 식별자.
const APP_ID: &str = "FolderSVN.FolderSVN";

/// 2026-12-03: 자동 스냅샷을 알리는 범위.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotNotify {
    /// 2026-12-03: 회차를 저장할 때마다. 짧은 사이에 이어진 저장은 하나로 묶는다.
    #[default]
    Always,
    /// 2026-12-03: 확인이 오래 걸릴 때만.
    Slow,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifySettings {
    pub enabled: bool,
    #[serde(default)]
    pub snapshot: SnapshotNotify,
}

impl Default for NotifySettings {
    fn default() -> Self {
        Self { enabled: true, snapshot: SnapshotNotify::default() }
    }
}

impl NotifySettings {
    fn path() -> Result<PathBuf> {
        Ok(foldersvn::central::CentralConfig::appdata_dir()?.join("notify.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| Ok(fs::read(path)?))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// 임시 파일에 쓴 뒤 교체한다. 쓰는 도중 꺼져도 설정 파일이 반쯤 쓰인 채 남지 않는다.
    pub fn save(&self) -> Result<()> {
        super::write_replacing(&Self::path()?, &serde_json::to_vec_pretty(self)?)
    }
}

/// 설정에서 켜져 있으면 알림을 띄운다. 알림을 띄우지 못해도 작업에는 영향을 주지 않는다.
pub fn show(title: &str, body: &str) {
    if NotifySettings::load().enabled {
        show_anyway(title, body);
    }
}

/// 설정과 관계없이 알림을 띄운다. 알림이 뜨는지 시험할 때 쓴다.
pub fn test() -> Result<()> {
    show_now(
        foldersvn::lang::pick("FolderSVN 알림 시험", "FolderSVN test notification"),
        foldersvn::lang::pick(
            "이 알림이 보이면 윈도우 알림이 정상입니다.",
            "If you can see this, Windows notifications are working.",
        ),
    )
}

fn show_anyway(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    // 화면 스레드를 막지 않도록 따로 실행한다.
    std::thread::spawn(move || {
        if let Err(e) = show_now(&title, &body) {
            eprintln!("[foldersvn] 알림 실패: {e:#}");
        }
    });
}

#[cfg(windows)]
fn show_now(title: &str, body: &str) -> Result<()> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows::core::HSTRING;

    register_app()?;
    // 이미 초기화된 스레드면 오류를 돌려주지만 그대로 쓸 수 있다.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escape(title),
        escape(body)
    );
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)?;
    Ok(())
}

#[cfg(not(windows))]
fn show_now(_title: &str, _body: &str) -> Result<()> {
    Ok(())
}

/// 알림에 "FolderSVN" 이라는 이름이 나오도록 현재 사용자 범위에 등록한다.
#[cfg(windows)]
fn register_app() -> Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?;
    key.set_value("DisplayName", &"FolderSVN")?;
    Ok(())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
