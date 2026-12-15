// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Autostart setting tests. Uses a temporary key under HKCU instead of the real autostart key.
#![cfg(windows)]

use std::path::Path;

use foldersvn::autostart::Autostart;
use winreg::enums::{HKEY_CURRENT_USER, RegType};
use winreg::{RegKey, RegValue};

struct TempKey(String);

impl TempKey {
    fn new(name: &str) -> Self {
        Self(format!(
            r"Software\FolderSVN-test-{name}-{}",
            std::process::id()
        ))
    }
}

impl Drop for TempKey {
    fn drop(&mut self) {
        let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
    }
}

#[test]
fn default_is_off_and_toggle_is_idempotent() {
    let temp = TempKey::new("toggle");
    let autostart = Autostart::with_base(&temp.0);
    let exe = Path::new(r"C:\Program Files\FolderSVN\foldersvn-gui.exe");

    assert!(!autostart.is_enabled(exe).unwrap());
    autostart.set_enabled(exe, false).unwrap();

    autostart.set_enabled(exe, true).unwrap();
    autostart.set_enabled(exe, true).unwrap();
    assert!(autostart.is_enabled(exe).unwrap());
    let value: String = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(format!(r"{}\Run", temp.0))
        .unwrap()
        .get_value("FolderSVN")
        .unwrap();
    assert_eq!(
        value,
        r#""C:\Program Files\FolderSVN\foldersvn-gui.exe" --hidden"#
    );
    // An executable registered from another location does not count as enabled.
    assert!(!autostart.is_enabled(Path::new(r"D:\other.exe")).unwrap());

    autostart.set_enabled(exe, false).unwrap();
    assert!(!autostart.is_enabled(exe).unwrap());
}

#[test]
fn task_manager_state_is_respected_until_user_enables_again() {
    let temp = TempKey::new("approved");
    let autostart = Autostart::with_base(&temp.0);
    let exe = Path::new(r"C:\FolderSVN\foldersvn-gui.exe");
    autostart.set_enabled(exe, true).unwrap();

    let (approved, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(format!(r"{}\Explorer\StartupApproved\Run", temp.0))
        .unwrap();
    for (first_byte, expected) in [(2u8, true), (3u8, false)] {
        let mut bytes = vec![0u8; 12];
        bytes[0] = first_byte;
        approved
            .set_raw_value(
                "FolderSVN",
                &RegValue {
                    bytes: bytes.into(),
                    vtype: RegType::REG_BINARY,
                },
            )
            .unwrap();
        assert_eq!(autostart.is_enabled(exe).unwrap(), expected);
    }

    autostart.set_enabled(exe, true).unwrap();
    assert!(autostart.is_enabled(exe).unwrap());
}
