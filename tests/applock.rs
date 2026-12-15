// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! App lock PIN tests. Uses temp folders only.

use std::fs;

use foldersvn::applock::{LockSettings, check_pin};

#[test]
fn pin_is_never_stored_in_plain_text_and_must_match() {
    let dir = std::env::temp_dir().join(format!("foldersvn-lock-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut lock = LockSettings::load(&dir).unwrap();
    assert!(!lock.enabled && !lock.has_pin());
    assert!(lock.change(None, true, 0).is_err(), "번호 없이 켤 수 없다");

    lock.set_pin(None, "4821").unwrap();
    lock.change(Some("4821"), true, 10).unwrap();
    lock.save(&dir).unwrap();
    let saved = fs::read_to_string(LockSettings::path_in(&dir)).unwrap();
    assert!(!saved.contains("4821"), "{saved}");

    let lock = LockSettings::load(&dir).unwrap();
    assert!(lock.enabled && lock.verify("4821") && !lock.verify("4822") && !lock.verify(""));
    assert_eq!(lock.idle_minutes, 10);

    // Changing or disabling requires the current PIN.
    let mut lock = lock;
    assert!(lock.set_pin(None, "1111").is_err());
    assert!(lock.set_pin(Some("0000"), "1111").is_err());
    assert!(lock.change(Some("0000"), false, 0).is_err());
    lock.set_pin(Some("4821"), "1111").unwrap();
    assert!(lock.verify("1111") && !lock.verify("4821"));
    lock.change(Some("1111"), false, 0).unwrap();
    assert!(!lock.enabled);

    for bad in ["123", "12345", "12a4", "", " 123", "１２３４"] {
        assert!(check_pin(bad).is_err(), "{bad}");
    }
    // The salt differs on every save, so the same PIN gives a different result.
    let (mut a, mut b) = (LockSettings::default(), LockSettings::default());
    a.set_pin(None, "4821").unwrap();
    b.set_pin(None, "4821").unwrap();
    assert_ne!(a, b);

    fs::write(LockSettings::path_in(&dir), "{broken").unwrap();
    assert!(LockSettings::load(&dir).is_err());
    let _ = fs::remove_dir_all(&dir);
}
