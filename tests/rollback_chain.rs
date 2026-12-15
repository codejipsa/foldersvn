// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use std::fs;
use std::path::Path;

use foldersvn::repo::Repo;

/// Temporary test work folder. Cleaned up on drop.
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

/// Core scenario guarding against rollback accidents:
///   1. Modify three files, building up three snapshots
///   2. preview_rollback -> the preview returns exact create/modify/delete lists
///   3. rollback_with_autosave -> an autosave snapshot is made and files are rolled back
///   4. undo_restore -> restore from the autosave snapshot (undo the rollback)
///   5. redo_restore -> back to the rolled-back state
///   6. New rollback -> redo chain is discarded
#[test]
fn rollback_preview_autosave_undo_redo_chain() {
    let wd = Workdir::new("chain");
    let root = wd.path();

    // ── Initial state: start with two files, a and b
    write(root, "a.txt", "A v1\n");
    write(root, "b.txt", "B v1\n");
    let repo = Repo::init(root).expect("init");

    // ── snap #1 (initial state)
    let s1 = repo.create_snapshot("초기 스냅샷").expect("snap1");
    assert_eq!(s1, 1, "첫 스냅샷 id=1");

    // ── modify + add -> snap #2
    write(root, "a.txt", "A v2\n");
    write(root, "c.txt", "C new\n");
    let s2 = repo.create_snapshot("v2").expect("snap2");
    assert_eq!(s2, 2);

    // ── modify again + delete b -> snap #3
    write(root, "a.txt", "A v3\n");
    fs::remove_file(root.join("b.txt")).unwrap();
    let s3 = repo.create_snapshot("v3").expect("snap3");
    assert_eq!(s3, 3);

    // ── Rollback preview (expect restore to #1)
    //   current: a.txt(v3), c.txt
    //   #1:   a.txt(v1), b.txt
    //   expected: to_create=b, to_modify=a, to_delete=c
    let preview = repo.preview_rollback(1).expect("preview");
    assert_eq!(preview.to_create, vec!["b.txt".to_string()], "b 생성 예상");
    assert_eq!(preview.to_modify, vec!["a.txt".to_string()], "a 수정 예상");
    assert_eq!(preview.to_delete, vec!["c.txt".to_string()], "c 삭제 예상");

    // ── Run rollback (save autosave or the then-latest snapshot as reference + restore to #1)
    let outcome = repo.rollback_with_autosave(1).expect("rollback1");
    // If the disk state equals snap #3, the autosave may be skipped;
    // undo then restores using the then-latest snapshot (= #3) as pre_rollback_ref.
    let _ = outcome.autosave_id; // either Some or None is OK

    // Files match #1
    assert_eq!(read(root, "a.txt"), "A v1\n");
    assert_eq!(read(root, "b.txt"), "B v1\n");
    assert!(!root.join("c.txt").exists(), "c.txt 는 롤백으로 삭제됨");

    // Restore status: undo must be possible
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "롤백 직후 되돌리기 가능해야 함");
    assert!(!status.can_redo, "아직 되돌리기 안 했으므로 다시하기 불가");

    // ── Undo: restore to the state just before rollback (#3)
    let _undo = repo.undo_restore().expect("undo").expect("undo 결과 Some");

    // Files match the state just before rollback (= snap #3)
    assert_eq!(read(root, "a.txt"), "A v3\n");
    assert!(!root.join("b.txt").exists(), "b.txt 는 #3 에서 없었음");
    assert_eq!(read(root, "c.txt"), "C new\n");

    // Restore status: redo possible, undo not
    let status = repo.restore_status().expect("status");
    assert!(!status.can_undo, "더 되돌릴 액션 없음");
    assert!(status.can_redo, "다시하기 가능해야 함");

    // ── Redo: back to #1
    let redo = repo.redo_restore().expect("redo").expect("redo 결과 Some");
    assert!(redo.restored > 0);

    assert_eq!(read(root, "a.txt"), "A v1\n");
    assert_eq!(read(root, "b.txt"), "B v1\n");
    assert!(!root.join("c.txt").exists());

    // Restore status flips again
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo);
    assert!(!status.can_redo);

    // ── Undo to the end -> nothing left to undo
    repo.undo_restore().expect("undo2");
    let out = repo.undo_restore().expect("undo3");
    assert!(out.is_none(), "체인 끝에서 None 반환해야 함");

    // ── New rollback -> redo chain is discarded
    //   cursor is now -1 (everything undone). A new rollback must drop the redo chain
    repo.rollback_with_autosave(2).expect("new rollback #2");
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo);
    assert!(
        !status.can_redo,
        "새 롤백 후엔 redo 체인이 폐기되어야 함"
    );
}

/// `{storage_root}/latest/` must keep the original file tree of the latest snapshot as is.
/// (The "plain source backup" safeguard that allows restoring with Explorer even without foldersvn.)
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

    // Modify, then new snapshot -> mirror is updated too
    write(root, "a.txt", "A v2\n");
    write(root, "c.txt", "C new\n");
    let _ = repo.create_snapshot("v2").expect("snap2");
    assert_eq!(fs::read_to_string(mirror.join("a.txt")).unwrap(), "A v2\n");
    assert!(mirror.join("c.txt").exists());

    // Rollback -> mirror returns to that point too
    repo.rollback(1).expect("rollback to v1");
    assert_eq!(fs::read_to_string(mirror.join("a.txt")).unwrap(), "A v1\n");
    assert!(
        !mirror.join("c.txt").exists(),
        "v1 에 없던 c.txt 는 미러에서도 사라져야 함"
    );
}

/// Rolling back without changes skips the autosave snapshot and gives autosave_id = None.
/// Undo is still safe (with nothing to restore, restored = 0).
#[test]
fn rollback_without_changes_produces_no_autosave() {
    let wd = Workdir::new("noop");
    let root = wd.path();

    write(root, "a.txt", "A\n");
    let repo = Repo::init(root).expect("init");
    let s1 = repo.create_snapshot("init").expect("snap1");

    // Roll back to the same snapshot without changing any file
    let outcome = repo.rollback_with_autosave(s1).expect("rollback");
    assert_eq!(outcome.autosave_id, None, "변경 없음 → 자동 보존 생략");

    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "액션 자체는 기록돼야 함");

    let undo = repo.undo_restore().expect("undo");
    assert!(undo.is_some());
    // Disk state does not change (it was already identical)
    assert_eq!(read(root, "a.txt"), "A\n");
}

/// Selective restore: only a.txt goes back to its past state; b and c keep their current state.
/// Checks that undo/redo apply to the same scope.
#[test]
fn rollback_selected_restores_only_chosen_files() {
    let wd = Workdir::new("selected");
    let root = wd.path();

    // ── Initial: start with two files, a and b
    write(root, "a.txt", "A v1\n");
    write(root, "b.txt", "B v1\n");
    let repo = Repo::init(root).expect("init");
    let _s1 = repo.create_snapshot("초기").expect("snap1");

    // ── modify a + add c
    write(root, "a.txt", "A v2\n");
    write(root, "c.txt", "C\n");
    let _s2 = repo.create_snapshot("v2").expect("snap2");

    // ── modify a again + delete b
    write(root, "a.txt", "A v3\n");
    fs::remove_file(root.join("b.txt")).unwrap();
    let _s3 = repo.create_snapshot("v3").expect("snap3");

    // current: a=v3, c exists, b missing
    // selectively restore "a only" from snap1 -> only a=v1, b stays missing, c stays present
    let paths = vec!["a.txt".to_string()];
    let outcome = repo
        .rollback_selected_with_autosave(1, paths)
        .expect("selected rollback");
    assert_eq!(outcome.restored, 1, "선택한 1개만 복원");

    assert_eq!(read(root, "a.txt"), "A v1\n", "a 는 v1 로 복원");
    assert!(!root.join("b.txt").exists(), "b 는 선택 밖이라 복원 안 됨");
    assert_eq!(read(root, "c.txt"), "C\n", "c 는 선택 밖이라 유지");

    // state: undo possible
    let status = repo.restore_status().expect("status");
    assert!(status.can_undo, "선택 복원도 undo 가능해야 함");

    // undo -> only a goes back to v3. b and c unchanged.
    let _undo = repo.undo_restore().expect("undo").expect("some");
    assert_eq!(read(root, "a.txt"), "A v3\n", "undo 로 a 가 v3 복귀");
    assert!(!root.join("b.txt").exists(), "b 는 원래 없었음 (변화 없음)");
    assert_eq!(read(root, "c.txt"), "C\n", "c 는 그대로");

    // redo -> again only a to v1
    let _redo = repo.redo_restore().expect("redo").expect("some");
    assert_eq!(read(root, "a.txt"), "A v1\n");
    assert!(!root.join("b.txt").exists());
    assert_eq!(read(root, "c.txt"), "C\n");
}

/// Selective restore: deletions and creations also apply only within the selection.
#[test]
fn rollback_selected_scopes_deletes_and_creates() {
    let wd = Workdir::new("selected-scope");
    let root = wd.path();

    // ── Initial: a, b
    write(root, "a.txt", "A v1\n");
    write(root, "b.txt", "B v1\n");
    let repo = Repo::init(root).expect("init");
    let _s1 = repo.create_snapshot("초기").expect("snap1");

    // ── delete b + add c
    fs::remove_file(root.join("b.txt")).unwrap();
    write(root, "c.txt", "C\n");
    let _s2 = repo.create_snapshot("v2").expect("snap2");

    // selectively restore "b.txt only" from snap1 -> b recreated, c unchanged.
    let paths = vec!["b.txt".to_string()];
    let outcome = repo
        .rollback_selected_with_autosave(1, paths)
        .expect("rb b");
    assert_eq!(outcome.restored, 1);
    assert_eq!(read(root, "b.txt"), "B v1\n", "b 재생성");
    assert_eq!(read(root, "c.txt"), "C\n", "c 는 선택 밖 → 유지");

    // then selectively restore "c.txt only" from snap1 -> absent in snap1 + in selection, so c is deleted.
    let paths = vec!["c.txt".to_string()];
    let outcome = repo
        .rollback_selected_with_autosave(1, paths)
        .expect("rb c");
    // c is absent in snap1, so 0 files are restored; the current c is deleted instead.
    assert_eq!(outcome.restored, 0);
    assert!(!root.join("c.txt").exists(), "c 는 삭제됨");
    assert_eq!(read(root, "b.txt"), "B v1\n", "b 는 여전히 있음");
    assert_eq!(read(root, "a.txt"), "A v1\n", "a 는 그대로");
}
