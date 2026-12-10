// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 앱을 다시 켠 뒤에도 바뀐 파일만 읽는지 확인한다. 임시 폴더만 사용한다.
//!
//! 크기와 수정 시각을 그대로 두고 내용만 바꾼 파일은 기록을 쓰면 읽지 않으므로, 그 파일이
//! 바뀐 것으로 나오는지로 기록을 썼는지 구분한다.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::repo::Repo;
use foldersvn::scan_cache;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("foldersvn-scancache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 크기와 수정 시각은 그대로 두고 내용만 바꾼다.
fn swap_content_silently(path: &Path, text: &str) {
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), text.len() as u64);
    fs::write(path, text).unwrap();
    fs::File::options().write(true).open(path).unwrap().set_modified(before.modified().unwrap()).unwrap();
}

fn changed_paths(repo: &Repo, id: u64) -> Vec<String> {
    repo.compare_snapshots(id, None).unwrap().changes.into_iter().map(|c| c.path).collect()
}

#[test]
fn restart_reads_only_changed_files() {
    let w = Workdir::new("restart");
    let root = w.0.join("project");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    fs::write(root.join("src/b.txt"), "bbbb").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    let storage = repo.storage_root().to_path_buf();
    assert!(scan_cache::path_in(&storage).exists());
    drop(repo);

    // 다시 켠 것과 같은 상태: 새로 연 Repo 는 메모리 기록이 비어 있다.
    swap_content_silently(&root.join("src/b.txt"), "BBBB");
    fs::write(root.join("a.txt"), "changed a").unwrap();
    let repo = Repo::open(&root).unwrap();
    assert_eq!(repo.pending_change_count().unwrap(), 1);
    let id = repo.create_auto_snapshot("2").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["a.txt"]);
    drop(repo);

    // 기록이 깨졌으면 모든 파일을 다시 읽는다.
    fs::write(scan_cache::path_in(&storage), "broken").unwrap();
    let repo = Repo::open(&root).unwrap();
    let id = repo.create_auto_snapshot("3").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["src/b.txt"]);
}

#[test]
fn deleting_snapshots_invalidates_the_record() {
    let w = Workdir::new("generation");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    fs::write(root.join("b.txt"), "b1").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("b.txt"), "b2").unwrap();
    repo.create_snapshot("2").unwrap();
    let plan = repo.plan_delete(&[1]).unwrap();
    repo.delete_snapshots(&plan, false).unwrap();
    drop(repo);

    swap_content_silently(&root.join("a.txt"), "AAAA");
    let repo = Repo::open(&root).unwrap();
    let id = repo.create_auto_snapshot("3").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["a.txt"]);
}

#[test]
fn rollback_autosave_still_reads_everything() {
    let w = Workdir::new("rollback");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("a.txt"), "a222").unwrap();
    repo.create_snapshot("2").unwrap();
    drop(repo);

    // 롤백 직전 보존은 기록을 믿지 않고 모두 읽어, 조용히 바뀐 내용도 남긴다.
    swap_content_silently(&root.join("a.txt"), "a333");
    let repo = Repo::open(&root).unwrap();
    let out = repo.rollback_with_autosave(1).unwrap();
    let saved = out.autosave_id.expect("조용히 바뀐 내용도 보존");
    assert_eq!(changed_paths(&repo, saved), ["a.txt"]);
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "aaaa");
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "a333");
}

#[test]
fn precise_check_and_startup_setting() {
    let w = Workdir::new("precise");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    assert!(!repo.policy().unwrap().skip_startup_check);
    repo.set_startup_check(false).unwrap();
    assert!(repo.policy().unwrap().skip_startup_check);
    repo.set_startup_check(true).unwrap();
    assert!(!repo.policy().unwrap().skip_startup_check);

    // 기록을 쓰면 놓치는 변경도 정밀 검사는 잡는다.
    swap_content_silently(&root.join("a.txt"), "AAAA");
    assert_eq!(repo.create_auto_snapshot("x").unwrap(), None);
    repo.forget_scan_cache();
    assert!(!scan_cache::path_in(repo.storage_root()).exists());
    let id = repo.create_auto_snapshot("정밀").unwrap().unwrap();
    assert_eq!(changed_paths(&repo, id), ["a.txt"]);
    assert!(scan_cache::path_in(repo.storage_root()).exists());
}

#[test]
fn counts_are_remembered_and_not_run_twice_at_once() {
    let w = Workdir::new("status");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    for i in 0..50 {
        fs::write(root.join(format!("f{i}.txt")), format!("{i:04}")).unwrap();
    }
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("new.txt"), "n").unwrap();

    // 동시에 여러 번 세도 결과는 같다.
    let counts: Vec<usize> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..4).map(|_| s.spawn(|| Repo::open(&root).unwrap().pending_change_count().unwrap())).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(counts, [1, 1, 1, 1]);

    // 센 기록이 보관소에 남아, 다시 켜도 바뀌지 않은 파일은 읽지 않는다.
    let storage = repo.storage_root().to_path_buf();
    assert!(storage.join("status_cache.gz").exists());
    swap_content_silently(&root.join("f7.txt"), "XXXX");
    assert_eq!(Repo::open(&root).unwrap().pending_change_count().unwrap(), 1);

    // 정밀 검사는 두 기록을 모두 버린다.
    repo.forget_scan_cache();
    assert!(!storage.join("status_cache.gz").exists() && !scan_cache::path_in(&storage).exists());
    assert_eq!(repo.pending_change_count().unwrap(), 2);
}

/// 보관소에 저장된 기록을 처음 쓸 때는 직전 회차에 있던 데이터도 실제로 있는지 확인한다.
#[test]
fn missing_data_behind_the_record_is_saved_again() {
    let w = Workdir::new("missing");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    fs::write(root.join("b.txt"), "b1").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    let hash = repo.snapshots.latest().unwrap().unwrap().files["a.txt"].clone();
    let storage = repo.storage_root().to_path_buf();
    drop(repo);

    // 보관소 사본에서 일부 데이터가 빠진 상태.
    fs::remove_file(storage.join("objects").join(&hash[..2]).join(&hash[2..])).unwrap();
    fs::write(root.join("b.txt"), "b2").unwrap();
    let repo = Repo::open(&root).unwrap();
    assert!(!repo.objects.exists(&hash));
    repo.create_snapshot("2").unwrap();
    assert!(repo.objects.exists(&hash), "빠진 데이터를 다시 저장");
    assert_eq!(repo.objects.load(&hash).unwrap(), b"aaaa");
}

/// 변경 개수 기록은 내용 해시만 담으므로 회차를 지워도 버리지 않는다.
#[test]
fn status_record_survives_snapshot_deletion() {
    let w = Workdir::new("status-generation");
    let storage = w.0.join("storage");
    fs::create_dir_all(&storage).unwrap();
    let files = std::collections::BTreeMap::from([("a.txt".to_string(), (1i64, 4u64, "h".to_string()))]);
    scan_cache::save_status(&storage, 0, &files).unwrap();
    assert_eq!(scan_cache::load_status(&storage, 3), Some(files.clone()));
    scan_cache::save(&storage, 0, &files).unwrap();
    assert_eq!(scan_cache::load(&storage, 3), None);
    assert_eq!(scan_cache::STATUS_FILE_NAME, "status_cache.gz");
}

/// 회차를 저장하며 읽은 해시로 변경 개수를 세므로, 그 직후에는 파일을 다시 읽지 않는다.
#[test]
fn count_after_snapshot_reuses_its_hashes() {
    let w = Workdir::new("feed");
    let root = w.0.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "aaaa").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    // 보관소의 기록이 없어도 메모리 기록을 쓴다.
    fs::remove_file(scan_cache::path_in(repo.storage_root())).unwrap();
    swap_content_silently(&root.join("a.txt"), "AAAA");
    assert_eq!(Repo::open(&root).unwrap().pending_change_count().unwrap(), 0);

    // 미리보기도 같은 기록을 쓰지만, 실제 롤백은 모든 파일을 다시 읽는다.
    fs::write(root.join("b.txt"), "b").unwrap();
    repo.create_snapshot("2").unwrap();
    let preview = repo.preview_rollback(1).unwrap();
    assert_eq!(preview.to_delete, ["b.txt"]);
    assert!(preview.to_modify.is_empty());
    let out = repo.rollback_with_autosave(1).unwrap();
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "aaaa");
    assert!(!root.join("b.txt").exists());
    assert!(out.autosave_id.is_some());
}
