// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 설정 파일 사본(.bak)으로 읽기, 손상된 공유 메모 파일, 등록 위치 확인, CLI 롤백·등록 해제 테스트.
//! 임시 폴더만 사용한다. CLI 는 홈 폴더를 임시 폴더로 바꾼 자식 프로세스로 실행한다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use foldersvn::central::durable::{bak_path, load_json_with_backup, save_json_with_backup};
use foldersvn::central::{CentralConfig, check_project_location_with, ensure_central_initialized};
use foldersvn::guard::GuardList;
use foldersvn::repo::Repo;
use foldersvn::restore::{PendingRestore, RestoreKind, RestoreLog};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join(format!("foldersvn-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn project(w: &Workdir) -> (PathBuf, Repo) {
    let root = w.dir("project");
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/a.txt"), "v1").unwrap();
    fs::write(root.join("b.txt"), "v1").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("b.txt"), "v2").unwrap();
    repo.create_snapshot("2").unwrap();
    (root, repo)
}

/// 보관소 위치 설정과 같은 형식의 파일을 사본으로 읽는다. 둘 다 손상되면 파일 이름과 안내를 담아 실패한다.
#[test]
fn central_config_format_falls_back_to_backup() {
    let w = Workdir::new("config");
    let path = w.0.join("config.json");
    assert!(load_json_with_backup::<CentralConfig>(&path, "보관소 위치 설정").unwrap().is_none());

    let cfg = CentralConfig { central_root: Some(w.0.join("room")) };
    save_json_with_backup(&path, &cfg).unwrap();
    assert!(bak_path(&path).is_file());
    fs::write(&path, "{\"central_root\": ").unwrap();
    let loaded: CentralConfig = load_json_with_backup(&path, "보관소 위치 설정").unwrap().unwrap();
    assert_eq!(loaded.central_root, cfg.central_root);

    fs::write(bak_path(&path), "x").unwrap();
    let error = format!("{:#}", load_json_with_backup::<CentralConfig>(&path, "보관소 위치 설정").unwrap_err());
    assert!(error.contains("config.json") && error.contains("지우면"), "{error}");
}

/// 복원 방지 목록이 손상돼도 사본으로 읽어 멈춘 롤백을 되돌릴 수 있다.
#[test]
fn corrupt_guard_list_uses_backup_and_pending_restore_can_be_cancelled() {
    let w = Workdir::new("guard");
    let (root, repo) = project(&w);
    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file("docs/a.txt".into(), None);
    guard.save(repo.storage_root()).unwrap();

    PendingRestore {
        kind: RestoreKind::Rollback,
        target_id: 1,
        selected: None,
        saved_id: 2,
        started: chrono::Local::now(),
    }
    .save(repo.storage_root())
    .unwrap();
    fs::write(GuardList::path_in(repo.storage_root()), "{\"entries\": [").unwrap();

    let loaded = GuardList::load(repo.storage_root()).unwrap();
    assert!(loaded.is_protected("docs/a.txt"));
    repo.cancel_restore().unwrap();
    assert!(repo.restore_status().unwrap().pending.is_none());
    assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "v2");

    // 사본까지 손상되면 오류를 내고 어떤 파일인지 알린다.
    let guard_file = GuardList::path_in(repo.storage_root());
    fs::write(bak_path(&guard_file), "").unwrap();
    let error = format!("{:#}", GuardList::load(repo.storage_root()).unwrap_err());
    assert!(error.contains("guard.json") && error.contains("지우면"), "{error}");
}

/// 되돌리기 기록이 손상되면 빈 기록으로 읽지 않고 사본을 읽는다.
#[test]
fn corrupt_restore_log_uses_backup() {
    let w = Workdir::new("restore-log");
    let (_root, repo) = project(&w);
    let dir = repo.storage_root();
    let mut log = RestoreLog::default();
    log.push_rollback(1, Some(3), Some(3), None, None);
    log.save(dir).unwrap();

    let path = RestoreLog::path_in(dir);
    fs::write(&path, "garbage").unwrap();
    let loaded = RestoreLog::load(dir).unwrap();
    assert_eq!(loaded.actions.len(), 1);
    assert!(loaded.can_undo());

    fs::write(bak_path(&path), "garbage").unwrap();
    let error = format!("{:#}", RestoreLog::load(dir).unwrap_err());
    assert!(error.contains("restore_log.json") && error.contains("지우면"), "{error}");

    fs::remove_file(&path).unwrap();
    assert!(RestoreLog::load(dir).unwrap().actions.is_empty());
}

/// 같은 폴더의 공유 메모 파일이 손상돼도 개인 메모는 쓰고 지울 수 있고, 손상된 파일은 그대로 둔다.
#[test]
fn private_notes_work_beside_corrupt_shared_notes() {
    let w = Workdir::new("notes");
    let (root, repo) = project(&w);
    let shared = root.join("docs").join(foldersvn::notes::NOTES_FILE);
    fs::write(&shared, "{\"notes\": ").unwrap();

    repo.set_note("docs/a.txt", false, false, "개인 메모").unwrap();
    let notes = repo.list_notes().unwrap();
    assert!(notes.iter().any(|n| n.path == "docs/a.txt" && !n.shared && n.text == "개인 메모"));
    repo.set_note("docs/a.txt", false, false, "").unwrap();
    assert!(repo.list_notes().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&shared).unwrap(), "{\"notes\": ");

    // 공유 메모를 새로 쓰려면 손상된 파일을 읽어야 하므로 덮어쓰지 않고 실패한다.
    assert!(repo.set_note("docs/a.txt", false, true, "공유").is_err());
    assert_eq!(fs::read_to_string(&shared).unwrap(), "{\"notes\": ");
}

/// 보관소를 품은 폴더와 보관소 안의 폴더는 프로젝트로 등록할 수 없다.
#[test]
fn project_location_check_refuses_storage_overlap() {
    let w = Workdir::new("location");
    let room = w.0.join("outer").join("room");
    ensure_central_initialized(&room).unwrap();
    let room = fs::canonicalize(room).unwrap();
    let outer = fs::canonicalize(w.0.join("outer")).unwrap();
    let inside = room.join("projects").join("x");
    fs::create_dir_all(&inside).unwrap();
    let other = w.dir("other");

    assert!(check_project_location_with(&outer, Some(&room)).is_err());
    assert!(check_project_location_with(&room, Some(&room)).is_err());
    assert!(check_project_location_with(&inside, Some(&room)).is_err());
    // 설정과 무관하게 다른 보관소의 데이터 폴더 안과 보관소 폴더 자체도 거부한다.
    assert!(check_project_location_with(&inside, None).is_err());
    assert!(check_project_location_with(&room, None).is_err());
    assert!(check_project_location_with(&other, Some(&room)).is_ok());
    assert!(check_project_location_with(&outer, None).is_ok());
}

fn cli(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_foldersvn-cli"))
        .args(args)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .output()
        .unwrap()
}

/// CLI 롤백은 바꾸기 전 상태를 회차로 남기고 되돌리기 기록을 쌓는다. 등록되지 않은 폴더의 등록 해제는 실패한다.
#[test]
fn cli_rollback_saves_current_state_and_unregister_reports_missing() {
    let w = Workdir::new("cli");
    let (root, repo) = project(&w);
    let home = w.dir("home");
    fs::write(root.join("b.txt"), "v3").unwrap();

    let out = cli(&home, &["rollback", "1", &root.to_string_lossy()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout} {}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("스냅샷 #3 로 저장했습니다"), "{stdout}");
    assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "v1");
    assert_eq!(repo.snapshots.list().unwrap(), vec![1, 2, 3]);
    assert!(repo.restore_status().unwrap().can_undo);

    let out = cli(&home, &["unregister", &w.0.join("nowhere").to_string_lossy()]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("등록된 프로젝트가 아니어서"));
    assert!(!home.join(".foldersvn").join("registry.json").exists());
}
