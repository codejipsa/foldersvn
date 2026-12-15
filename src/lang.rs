// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-08: Language of UI, notification and error messages. Korean by default, chosen at program start.

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// 2026-12-08: Supported language codes.
pub const KO: &str = "ko";
pub const EN: &str = "en";

pub fn is_en() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

pub fn set(code: &str) {
    ENGLISH.store(code == EN, Ordering::Relaxed);
}

pub fn code() -> &'static str {
    if is_en() { EN } else { KO }
}

/// 2026-12-08: Picks the variant for the current language.
pub fn pick<'a>(ko: &'a str, en: &'a str) -> &'a str {
    if is_en() { en } else { ko }
}

/// 2026-12-08: "ko" if the Windows display language is Korean, otherwise "en".
pub fn system_default() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: takes no arguments and returns the current user's UI language ID.
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        // 2026-12-08: The low 10 bits are the primary language ID. LANG_KOREAN = 0x12.
        if id & 0x3ff == 0x12 { KO } else { EN }
    }
    #[cfg(not(windows))]
    {
        let lang = std::env::var("LANG").unwrap_or_default();
        if lang.starts_with("ko") { KO } else { EN }
    }
}

/// 2026-12-08: Per-language format!. Both strings take the same arguments, as in `tr!("{n}개 저장", "Saved {n}")`.
#[macro_export]
macro_rules! tr {
    ($ko:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::lang::is_en() { format!($en $(, $arg)*) } else { format!($ko $(, $arg)*) }
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn tr_captures_names() {
        let n = 3;
        super::set(super::EN);
        assert_eq!(tr!("{n}개", "{n} items"), "3 items");
        super::set(super::KO);
        assert_eq!(tr!("{n}개", "{n} items"), "3개");
        assert_eq!(super::pick("가", "a"), "가");
    }
}
