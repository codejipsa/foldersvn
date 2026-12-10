// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 오래 걸리는 작업의 진행 상황 보고.
//!
//! 보고 함수는 스레드별로 등록한다. 등록하지 않은 스레드(자동 감시, CLI)에서는 아무 일도
//! 하지 않으므로 여러 단계의 함수에 콜백을 일일이 넘길 필요가 없다.

use std::cell::RefCell;
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// 파일 수와 용량을 세는 중. 전체 값은 아직 0이다.
    Count,
    /// 저장된 회차 목록을 읽는 중. 파일 수 대신 회차 수를 센다.
    Check,
    /// 파일을 확인하고, 스냅샷이면 새 내용을 저장한다.
    Scan,
    /// 탐색기로 볼 수 있는 `latest/` 복사본을 갱신한다.
    Mirror,
    /// 원본을 바꾸기 전에 백업 데이터를 검사한다.
    Verify,
    Restore,
    /// 선택한 스냅샷의 파일을 빈 폴더에 조립한다.
    Assemble,
    /// 쓰지 않는 백업 데이터를 지운다.
    Clean,
    /// 보관소 데이터 이동.
    Move,
    /// 보관소를 다른 폴더에 복사한다.
    Backup,
    /// 2026-12-03: 원본소스를 다른 볼륨으로 옮긴 뒤 옛 폴더를 지운다.
    Tidy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Amount {
    pub files: u64,
    pub total_files: u64,
    pub bytes: u64,
    /// 전체 용량을 미리 알 수 없는 단계에서는 0이다.
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub amount: Amount,
    /// 방금 처리했거나 처리 중인 파일. 단계의 시작과 끝에서는 비어 있다.
    pub file: String,
}

type Reporter = Rc<dyn Fn(Progress)>;

thread_local! {
    static REPORTER: RefCell<Option<Reporter>> = const { RefCell::new(None) };
}

/// `work` 가 실행되는 동안 현재 스레드의 진행 상황을 `reporter` 로 보낸다.
pub fn with_reporter<T>(reporter: impl Fn(Progress) + 'static, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Reporter>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REPORTER.with(|r| *r.borrow_mut() = self.0.take());
        }
    }

    let previous = REPORTER.with(|r| r.borrow_mut().replace(Rc::new(reporter)));
    let _restore = Restore(previous);
    work()
}

pub(crate) fn is_active() -> bool {
    REPORTER.with(|r| r.borrow().is_some())
}

pub(crate) fn report(phase: Phase, amount: &Amount, file: &str) {
    let reporter = REPORTER.with(|r| r.borrow().clone());
    if let Some(reporter) = reporter {
        reporter(Progress {
            phase,
            amount: amount.clone(),
            file: file.to_string(),
        });
    }
}
