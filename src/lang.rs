// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-08: 화면·알림·오류 문구의 언어. 기본은 한국어이고, 프로그램이 시작할 때 정한다.

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// 2026-12-08: 지원하는 언어 코드.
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

/// 2026-12-08: 현재 언어에 맞는 쪽을 고른다.
pub fn pick<'a>(ko: &'a str, en: &'a str) -> &'a str {
    if is_en() { en } else { ko }
}

/// 2026-12-08: 윈도우 표시 언어가 한국어이면 "ko", 아니면 "en".
pub fn system_default() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: 인자 없이 현재 사용자의 UI 언어 ID 를 반환한다.
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        // 2026-12-08: 하위 10비트가 주 언어 ID. LANG_KOREAN = 0x12.
        if id & 0x3ff == 0x12 { KO } else { EN }
    }
    #[cfg(not(windows))]
    {
        let lang = std::env::var("LANG").unwrap_or_default();
        if lang.starts_with("ko") { KO } else { EN }
    }
}

/// 2026-12-08: 언어별 format!. `tr!("{n}개 저장", "Saved {n}")` 처럼 두 문구에 같은 인자를 쓴다.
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
