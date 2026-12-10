// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use std::fs;
use std::path::Path;

use foldersvn::repo::Repo;

/// 임시 테스트 작업 폴더. drop 시 자동 정리.
struct Workdir(std::path::PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let mut p = std::env::temp_dir();
        p.push(format!("foldersvn-test-{}-{}", name, std::process::id()));
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
        }
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(dir: &Path, name: &str, content: &str) {
    fs::write(dir.join(name), content).unwrap();
}
fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).unwrap_or_default()
}

/// 롤백 사고 재발 방지 핵심 시나리오:
///   1. 파일 3개 수정하며 스냅샷 3장 쌓기
///   2. preview_rollback → 미리보기가 정확한 생성/수정/삭제 리스트를 돌려주는지
///   3. rollback_with_autosave → 자동 보존 스냅샷이 생기고 파일은 롤백됨
///   4. undo_restore → 자동 보존 스냅샷으로 복구 (롤백 사고 되돌리기)
///   5. redo_restore → 다시 롤백 상태로
///   6. 새 롤백 → redo 체인 폐기 확인
#[test]
fn rollback_preview_autosave_undo_redo_chain() {
    let wd = Workdir::new("chain");
    let root = wd.path();

    // ── 초기 상태: a, b 두 파일로 시작
    write(root, "a.txt", "A v1\n");
    write(root, "b.txt", "B v1\n");
    let repo = Repo::init(root).expect("init");

    // ── snap #1 (초기 상태)
    let s1 = repo.create_snapshot("초기 스냅샷").expect("snap1");
    assert_eq!(s1, 1, "첫 스냅샷 id=1");

    // ── 수정 + 신규 → snap #2
    write(root, "a.txt", "A v2\n");
    write(root, "c.txt", "C new\n");
    let s2 = repo.create_snapshot("v2").expect("snap2");
    assert_eq!(s2, 2);

    // ── 또 수정 + b 삭제 → snap #3
    write(root, "a.txt", "A v3\n");
    fs::remove_file(root.join("b.txt")).unwrap();
    let s3 = repo.create_snapshot("v3").expect("snap3");
    assert_eq!(s3, 3);

    // ── 롤백 미리보기 (#1 로 복구 예상)
    //   현재: a.txt(v3), c.txt
    //   #1:   a.txt(v1), b.txt
    //   예상: to_create=b, to_modify=a, to_delete=c
    let preview = repo.preview_rollback(1).expect("preview");
    assert_eq!(preview.to_create, vec!["b.txt".to_string()], "b 생성 예상");
    assert_eq!(preview.to_modify, vec!["a.txt".to_string()], "a 수정 예상");
    assert_eq!(preview.to_delete, vec!["c.txt".to_string()], "c 삭제 예상");

    // ── 롤백 실행 (자동 보존 또는 당시 최신 스냅샷을 참조로 저장 + #1 로 복구)
    let outcome = repo.rollback_with_autosave(1).expect("rollback1");
    // 디스크 상태가 snap #3 과 동일하면 자동 보존은 생략될 수 있음 —
    // 이 경우 undo 는 당시 최신 스냅샷(= #3) 을 pre_rollback_ref 로 사용해 복원함.
    let _ = outcome.autosave_id; // Some 이든 None 이든 OK

    // 파일 상태가 #1 과 일치
    assert_eq!(read(root, "a.txt"), "A v1\n");
    assert_eq!(read(root, "b.txt"), "B v1\n");
    assert!(!root.join("c.txt").exists(), "c.txt 는 롤백으로 삭제됨");

    // 복원 상태: 되돌리기 가능해야 함
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "롤백 직후 되돌리기 가능해야 함");
    assert!(!status.can_redo, "아직 되돌리기 안 했으므로 다시하기 불가");

    // ── 되돌리기 (undo): 롤백 직전 상태(#3) 로 복구
    let _undo = repo.undo_restore().expect("undo").expect("undo 결과 Some");

    // 파일 상태가 롤백 직전(= snap #3 상태) 과 일치
    assert_eq!(read(root, "a.txt"), "A v3\n");
    assert!(!root.join("b.txt").exists(), "b.txt 는 #3 에서 없었음");
    assert_eq!(read(root, "c.txt"), "C new\n");

    // 복원 상태: 다시하기 가능, 되돌리기 불가
    let status = repo.restore_status().expect("status");
    assert!(!status.can_undo, "더 되돌릴 액션 없음");
    assert!(status.can_redo, "다시하기 가능해야 함");

    // ── 다시하기 (redo): 다시 #1 상태로
    let redo = repo.redo_restore().expect("redo").expect("redo 결과 Some");
    assert!(redo.restored > 0);

    assert_eq!(read(root, "a.txt"), "A v1\n");
    assert_eq!(read(root, "b.txt"), "B v1\n");
    assert!(!root.join("c.txt").exists());

    // 복원 상태 다시 뒤집힘
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo);
    assert!(!status.can_redo);

    // ── 되돌리기 끝까지 → 더 되돌릴 거 없음
    repo.undo_restore().expect("undo2");
    let out = repo.undo_restore().expect("undo3");
    assert!(out.is_none(), "체인 끝에서 None 반환해야 함");

    // ── 새 롤백 → redo 체인 폐기 확인
    //   현재 커서는 -1 (모두 undo 됨). 새 롤백 하면 redo 체인은 날아가야 함
    repo.rollback_with_autosave(2).expect("new rollback #2");
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo);
    assert!(
        !status.can_redo,
        "새 롤백 후엔 redo 체인이 폐기되어야 함"
    );
}

/// `{storage_root}/latest/` 에 최신 스냅샷의 원본 파일 구조가 그대로 유지돼야 한다.
/// (foldersvn 이 없어도 탐색기로 복원 가능하게 하는 "통소스 백업" 안전장치)
#[test]
fn latest_mirror_reflects_current_and_rollback() {
    let wd = Workdir::new("mirror");
    let root = wd.path();

    write(root, "a.txt", "A v1\n");
    fs::create_dir_all(root.join("sub")).unwrap();
    write(&root.join("sub"), "b.txt", "B v1\n");
    let repo = foldersvn::repo::Repo::init(root).expect("init");

    let _ = repo.create_snapshot("v1").expect("snap1");

    let mirror = repo.storage_root().join("latest");
    assert!(mirror.join("a.txt").exists(), "latest 에 a.txt 가 미러돼야 함");
    assert!(
        mirror.join("sub").join("b.txt").exists(),
        "latest 에 하위 폴더 파일까지 미러돼야 함"
    );
    assert_eq!(fs::read_to_string(mirror.join("a.txt")).unwrap(), "A v1\n");

    // 수정 후 새 스냅샷 → 미러도 갱신됨
    write(root, "a.txt", "A v2\n");
    write(root, "c.txt", "C new\n");
    let _ = repo.create_snapshot("v2").expect("snap2");
    assert_eq!(fs::read_to_string(mirror.join("a.txt")).unwrap(), "A v2\n");
    assert!(mirror.join("c.txt").exists());

    // 롤백 → 미러도 그 시점으로 복귀
    repo.rollback(1).expect("rollback to v1");
    assert_eq!(fs::read_to_string(mirror.join("a.txt")).unwrap(), "A v1\n");
    assert!(
        !mirror.join("c.txt").exists(),
        "v1 에 없던 c.txt 는 미러에서도 사라져야 함"
    );
}

/// 변경 없이 롤백할 때 자동 보존 스냅샷은 생략되고 autosave_id = None.
/// 그래도 undo 는 안전하게 가능 (단, 복원할 게 없어서 restored = 0).
#[test]
fn rollback_without_changes_produces_no_autosave() {
    let wd = Workdir::new("noop");
    let root = wd.path();

    write(root, "a.txt", "A\n");
    let repo = Repo::init(root).expect("init");
    let s1 = repo.create_snapshot("init").expect("snap1");

    // 파일 전혀 안 바꾸고 바로 같은 스냅샷으로 롤백
    let outcome = repo.rollback_with_autosave(s1).expect("rollback");
    assert_eq!(outcome.autosave_id, None, "변경 없음 → 자동 보존 생략");

    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "액션 자체는 기록돼야 함");

    let undo = repo.undo_restore().expect("undo");
    assert!(undo.is_some());
    // 디스크 상태는 바뀌지 않음 (이미 동일했으므로)
    assert_eq!(read(root, "a.txt"), "A\n");
}

/// 선택 복원: a.txt 만 과거 상태로 돌리고 b, c 는 현재 상태 유지.
/// undo/redo 도 동일 범위에만 적용되는지 확인.
#[test]
fn rollback_selected_restores_only_chosen_files() {
    let wd = Workdir::new("selected");
    let root = wd.path();

    // ── 초기: a, b 두 파일로 시작
    write(root, "a.txt", "A v1\n");
    write(root, "b.txt", "B v1\n");
    let repo = Repo::init(root).expect("init");
    let _s1 = repo.create_snapshot("초기").expect("snap1");

    // ── a 수정 + c 추가
    write(root, "a.txt", "A v2\n");
    write(root, "c.txt", "C\n");
    let _s2 = repo.create_snapshot("v2").expect("snap2");

    // ── a 다시 수정 + b 삭제
    write(root, "a.txt", "A v3\n");
    fs::remove_file(root.join("b.txt")).unwrap();
    let _s3 = repo.create_snapshot("v3").expect("snap3");

    // 현재: a=v3, c 존재, b 없음
    // snap1 에서 "a 만" 선택 복원 → a=v1 로만, b 는 그대로 없음, c 는 그대로 존재
    let paths = vec!["a.txt".to_string()];
    let outcome = repo
        .rollback_selected_with_autosave(1, paths)
        .expect("selected rollback");
    assert_eq!(outcome.restored, 1, "선택한 1개만 복원");

    assert_eq!(read(root, "a.txt"), "A v1\n", "a 는 v1 로 복원");
    assert!(!root.join("b.txt").exists(), "b 는 선택 밖이라 복원 안 됨");
    assert_eq!(read(root, "c.txt"), "C\n", "c 는 선택 밖이라 유지");

    // 상태: undo 가능
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "선택 복원도 undo 가능해야 함");

    // undo → a 만 v3 로 되돌아감. b, c 는 그대로.
    let _undo = repo.undo_restore().expect("undo").expect("some");
    assert_eq!(read(root, "a.txt"), "A v3\n", "undo 로 a 가 v3 복귀");
    assert!(!root.join("b.txt").exists(), "b 는 원래 없었음 (변화 없음)");
    assert_eq!(read(root, "c.txt"), "C\n", "c 는 그대로");

    // redo → 다시 a 만 v1 로
    let _redo = repo.redo_restore().expect("redo").expect("some");
    assert_eq!(read(root, "a.txt"), "A v1\n");
    assert!(!root.join("b.txt").exists());
    assert_eq!(read(root, "c.txt"), "C\n");
}

/// 선택 복원: 삭제·생성도 선택 범위에만 적용되는지.
#[test]
fn rollback_selected_scopes_deletes_and_creates() {
    let wd = Workdir::new("selected-scope");
    let root = wd.path();

    // ── 초기: a, b
    write(root, "a.txt", "A v1\n");
    write(root, "b.txt", "B v1\n");
    let repo = Repo::init(root).expect("init");
    let _s1 = repo.create_snapshot("초기").expect("snap1");

    // ── b 삭제 + c 추가
    fs::remove_file(root.join("b.txt")).unwrap();
    write(root, "c.txt", "C\n");
    let _s2 = repo.create_snapshot("v2").expect("snap2");

    // snap1 에서 "b.txt 만" 선택 복원 → b 재생성, c 는 그대로.
    let paths = vec!["b.txt".to_string()];
    let outcome = repo
        .rollback_selected_with_autosave(1, paths)
        .expect("rb b");
    assert_eq!(outcome.restored, 1);
    assert_eq!(read(root, "b.txt"), "B v1\n", "b 재생성");
    assert_eq!(read(root, "c.txt"), "C\n", "c 는 선택 밖 → 유지");

    // 이어서 snap1 에서 "c.txt 만" 선택 복원 → snap1 에 없음 + 선택 범위라 c 삭제.
    let paths = vec!["c.txt".to_string()];
    let outcome = repo
        .rollback_selected_with_autosave(1, paths)
        .expect("rb c");
    // snap1 에 c 가 없으므로 복원 파일 수는 0, 대신 현재 c 가 삭제됨.
    assert_eq!(outcome.restored, 0);
    assert!(!root.join("c.txt").exists(), "c 는 삭제됨");
    assert_eq!(read(root, "b.txt"), "B v1\n", "b 는 여전히 있음");
    assert_eq!(read(root, "a.txt"), "A v1\n", "a 는 그대로");
}
