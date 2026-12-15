// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: Windows notifications for snapshot saves, failures and scheduled storage backup results.
//!
//! An app run without an installer must register the app name shown in notifications in the registry.
//! Registration is per-user (HKCU) only.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// App identifier shown in notifications.
const APP_ID: &str = "FolderSVN.FolderSVN";

/// 2026-12-03: Which automatic snapshots trigger a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotNotify {
    /// 2026-12-03: Every snapshot save. Saves in quick succession are grouped into one.
    #[default]
    Always,
    /// 2026-12-03: Only when the check is slow.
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

    /// Writes to a temporary file, then replaces. A crash mid-write never leaves a half-written settings file.
    pub fn save(&self) -> Result<()> {
        super::write_replacing(&Self::path()?, &serde_json::to_vec_pretty(self)?)
    }
}

/// Shows a notification if enabled in settings. Failure to show it does not affect the operation.
pub fn show(title: &str, body: &str) {
    if NotifySettings::load().enabled {
        show_anyway(title, body);
    }
}

/// Shows a notification regardless of settings. Used to test that notifications appear.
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
    // Run on a separate thread so the UI thread is not blocked.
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
    // Returns an error if the thread is already initialized, but it is still usable.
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

/// Registers per-user so notifications show the name "FolderSVN".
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
