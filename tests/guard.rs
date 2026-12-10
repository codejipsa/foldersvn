// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 복원 방지(guard) 기능 테스트.
//! 보호 등록된 파일·폴더는 전체 롤백·선택 복원 어느 쪽에서도 건드리지 않아야 한다.

use std::fs;
use std::path::Path;

use foldersvn::guard::GuardList;
use foldersvn::repo::Repo;

struct Workdir(std::path::PathBuf);
impl Workdir {
    fn new(name: &str) -> Self {
        let mut p = std::env::temp_dir();
        p.push(format!("foldersvn-guard-{}-{}", name, std::process::id()));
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

/// 파일 단위 보호: 다른 파일은 롤백되지만 보호 파일은 현재 상태 유지.
#[test]
fn guard_file_blocks_full_rollback() {
    let wd = Workdir::new("file-full");
    let root = wd.path();

    fs::write(root.join("app.rs"), "v1").unwrap();
    fs::write(root.join(".env"), "SECRET=v1").unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();

    fs::write(root.join("app.rs"), "v2").unwrap();
    fs::write(root.join(".env"), "SECRET=v2").unwrap();
    repo.create_snapshot("v2").unwrap();

    // .env 를 보호 등록
    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file(".env".to_string(), Some("운영 비밀".into()));
    guard.save(repo.storage_root()).unwrap();

    // snap 1 으로 전체 롤백
    repo.rollback(1).unwrap();

    assert_eq!(fs::read_to_string(root.join("app.rs")).unwrap(), "v1");
    assert_eq!(
        fs::read_to_string(root.join(".env")).unwrap(),
        "SECRET=v2",
        "보호 파일은 현재 상태 유지"
    );
}

/// 폴더 단위 보호: 폴더 자체와 하위 모든 파일 보호.
#[test]
fn guard_folder_blocks_rollback_recursively() {
    let wd = Workdir::new("folder-recursive");
    let root = wd.path();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("legal/sub")).unwrap();
    fs::write(root.join("src/lib.rs"), "v1").unwrap();
    fs::write(root.join("legal/license.md"), "LIC v1").unwrap();
    fs::write(root.join("legal/sub/contract.pdf"), "CON v1").unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();

    fs::write(root.join("src/lib.rs"), "v2").unwrap();
    fs::write(root.join("legal/license.md"), "LIC v2").unwrap();
    fs::write(root.join("legal/sub/contract.pdf"), "CON v2").unwrap();
    repo.create_snapshot("v2").unwrap();

    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_folder("legal".to_string(), Some("법무 승인본".into()));
    guard.save(repo.storage_root()).unwrap();

    repo.rollback(1).unwrap();

    assert_eq!(fs::read_to_string(root.join("src/lib.rs")).unwrap(), "v1");
    assert_eq!(
        fs::read_to_string(root.join("legal/license.md")).unwrap(),
        "LIC v2",
        "폴더 하위 파일도 보호"
    );
    assert_eq!(
        fs::read_to_string(root.join("legal/sub/contract.pdf")).unwrap(),
        "CON v2",
        "폴더 중첩 하위도 보호"
    );
}

/// 선택 복원에서 보호 파일을 명시적으로 선택해도 보호가 우선 — 건드리지 않음.
#[test]
fn guard_overrides_explicit_selection() {
    let wd = Workdir::new("selected-override");
    let root = wd.path();

    fs::write(root.join("a.txt"), "v1").unwrap();
    fs::write(root.join(".env"), "SECRET=v1").unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();

    fs::write(root.join("a.txt"), "v2").unwrap();
    fs::write(root.join(".env"), "SECRET=v2").unwrap();
    repo.create_snapshot("v2").unwrap();

    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file(".env".to_string(), None);
    guard.save(repo.storage_root()).unwrap();

    // 사용자가 .env 도 체크하고 선택 복원했지만 보호가 우선
    let paths = vec!["a.txt".to_string(), ".env".to_string()];
    repo.rollback_selected(1, &paths).unwrap();

    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "v1");
    assert_eq!(
        fs::read_to_string(root.join(".env")).unwrap(),
        "SECRET=v2",
        "명시적 선택도 보호 앞에서는 무효"
    );
}

/// preview 응답에서 보호 파일은 protected 로만 분리되고 to_modify/create/delete 에서 빠진다.
#[test]
fn preview_separates_protected_entries() {
    let wd = Workdir::new("preview");
    let root = wd.path();

    fs::write(root.join("app.rs"), "v1").unwrap();
    fs::write(root.join(".env"), "SECRET=v1").unwrap();
    fs::write(root.join("README.md"), "docs v1").unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();

    fs::write(root.join("app.rs"), "v2").unwrap();
    fs::write(root.join(".env"), "SECRET=v2").unwrap();
    fs::remove_file(root.join("README.md")).unwrap();
    fs::write(root.join("new.rs"), "new").unwrap();
    repo.create_snapshot("v2").unwrap();

    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file(".env".to_string(), None);
    guard.save(repo.storage_root()).unwrap();

    let preview = repo.preview_rollback(1).unwrap();

    assert_eq!(
        preview.to_modify,
        vec!["app.rs".to_string()],
        "app.rs 는 수정 대상"
    );
    assert_eq!(
        preview.to_create,
        vec!["README.md".to_string()],
        "README 는 재생성 대상"
    );
    assert_eq!(
        preview.to_delete,
        vec!["new.rs".to_string()],
        "new.rs 는 삭제 대상"
    );
    assert!(
        preview.protected.contains(&".env".to_string()),
        ".env 는 protected 에"
    );
    assert!(
        !preview.to_modify.contains(&".env".to_string()),
        ".env 는 수정 대상에서 빠짐"
    );
}

/// 보호 해제하면 다시 정상 롤백 대상에 포함된다.
#[test]
fn guard_remove_restores_rollback_scope() {
    let wd = Workdir::new("remove");
    let root = wd.path();

    fs::write(root.join(".env"), "v1").unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();
    fs::write(root.join(".env"), "v2").unwrap();
    repo.create_snapshot("v2").unwrap();

    // 보호 등록 → 롤백해도 v2 유지
    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file(".env".to_string(), None);
    guard.save(repo.storage_root()).unwrap();
    repo.rollback(1).unwrap();
    assert_eq!(fs::read_to_string(root.join(".env")).unwrap(), "v2");

    // 보호 해제 후 다시 롤백 → v1 로 복원
    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.remove(".env");
    guard.save(repo.storage_root()).unwrap();
    repo.rollback(1).unwrap();
    assert_eq!(fs::read_to_string(root.join(".env")).unwrap(), "v1");
}

/// 보호 등록 저장·로드가 정확히 왕복한다.
#[test]
fn guard_save_load_roundtrip() {
    let wd = Workdir::new("roundtrip");
    let root = wd.path();
    fs::write(root.join("f"), "x").unwrap();
    let repo = Repo::init(root).unwrap();

    let mut g = GuardList::load(repo.storage_root()).unwrap();
    g.add_file("config/app.yml".to_string(), Some("핫픽스 이후 고정".into()));
    g.add_folder("legal/".to_string(), None); // trailing slash 정규화 테스트
    g.save(repo.storage_root()).unwrap();

    let loaded = GuardList::load(repo.storage_root()).unwrap();
    assert_eq!(loaded.entries.len(), 2);
    assert!(loaded.is_protected("config/app.yml"));
    assert!(loaded.is_protected("legal"), "trailing slash 없이도 매칭");
    assert!(loaded.is_protected("legal/anything.pdf"), "하위도 매칭");
    assert!(!loaded.is_protected("legalother"), "접두사만 같은 건 매칭 X");
}

/// 화면에서 받은 경로 형식이나 대소문자가 스냅샷 경로와 달라도 보호된다. 예전 형식으로 저장된
/// 항목도 같다.
#[test]
fn guard_paths_match_regardless_of_format_and_case() {
    let wd = Workdir::new("format");
    let root = wd.path();
    for dir in ["config", "Docs/sub", "data", "src"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let files = ["config/app.json", "Docs/sub/a.md", "data/x.txt", "src/main.rs"];
    for f in files {
        fs::write(root.join(f), "v1").unwrap();
    }
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();
    for f in files {
        fs::write(root.join(f), "v2").unwrap();
    }
    repo.create_snapshot("v2").unwrap();

    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file(r"Config\App.json".to_string(), None);
    guard.add_folder("./docs/".to_string(), None);
    guard.save(repo.storage_root()).unwrap();
    let saved: Vec<_> = GuardList::load(repo.storage_root()).unwrap().entries.into_iter().map(|e| e.path).collect();
    assert_eq!(saved, ["Config/App.json", "docs"]);

    // 예전에 입력한 그대로 저장된 항목.
    let mut raw: serde_json::Value =
        serde_json::from_slice(&fs::read(GuardList::path_in(repo.storage_root())).unwrap()).unwrap();
    raw["entries"].as_array_mut().unwrap().push(serde_json::json!({
        "path": r".\DATA\x.txt", "kind": "file", "created_at": chrono::Local::now()
    }));
    fs::write(GuardList::path_in(repo.storage_root()), raw.to_string()).unwrap();

    let preview = repo.preview_rollback(1).unwrap();
    assert_eq!(preview.protected, ["Docs/sub/a.md", "config/app.json", "data/x.txt"]);
    repo.rollback(1).unwrap();
    for f in ["config/app.json", "Docs/sub/a.md", "data/x.txt"] {
        assert_eq!(fs::read_to_string(root.join(f)).unwrap(), "v2", "{f} 는 보호");
    }
    assert_eq!(fs::read_to_string(root.join("src/main.rs")).unwrap(), "v1");

    // 다른 형식으로 지워도 같은 항목이 지워진다.
    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.remove("config/app.json");
    guard.remove("data/X.txt");
    guard.save(repo.storage_root()).unwrap();
    assert!(!guard.is_protected("config/app.json") && !guard.is_protected("data/x.txt"));
    assert!(guard.is_protected("docs/sub/a.md"));
    assert!(!guard.is_protected("docsx/a.md"));
}

#[test]
fn guard_paths_outside_project_are_refused() {
    let wd = Workdir::new("outside");
    let root = wd.path();
    fs::write(root.join("a.txt"), "a").unwrap();
    let repo = Repo::init(root).unwrap();
    for bad in ["../a.txt", r"C:\a.txt", "/a.txt", "a:b", "", "."] {
        let mut guard = GuardList::default();
        guard.add_file(bad.to_string(), None);
        assert!(guard.save(repo.storage_root()).is_err(), "{bad:?} 거부");
    }
    assert!(!GuardList::path_in(repo.storage_root()).exists());
}

/// 손상된 목록을 빈 목록으로 읽으면 보호 없이 롤백되므로 오류를 낸다.
#[test]
fn corrupt_guard_list_is_an_error() {
    let wd = Workdir::new("corrupt");
    let root = wd.path();
    fs::write(root.join("a.txt"), "v1").unwrap();
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("v1").unwrap();
    fs::write(root.join("a.txt"), "v2").unwrap();
    fs::write(GuardList::path_in(repo.storage_root()), "{\"entries\": [").unwrap();
    assert!(GuardList::load(repo.storage_root()).is_err());
    assert!(repo.preview_rollback(1).is_err());
    assert!(repo.rollback(1).is_err());
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "v2");

    // 일정 목록도 손상되면 오류를 낸다. 파일이 없으면 빈 목록이다.
    let events = foldersvn::events::EventStore::path_for(root);
    assert!(foldersvn::events::EventStore::load(root).unwrap().events.is_empty());
    fs::write(&events, "not json").unwrap();
    assert!(foldersvn::events::EventStore::load(root).is_err());
}

/// 멈춘 롤백이 있는 동안에는 복원 범위나 프로젝트 폴더를 바꾸는 설정을 거부한다.
#[test]
fn settings_are_refused_while_rollback_is_pending() {
    use foldersvn::restore::{PendingRestore, RestoreKind};
    let wd = Workdir::new("pending");
    let root = fs::canonicalize(wd.path()).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/a.txt"), "v1").unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    fs::write(root.join("docs/a.txt"), "v2").unwrap();
    repo.create_snapshot("2").unwrap();
    repo.ensure_no_pending_restore().unwrap();

    PendingRestore {
        kind: RestoreKind::Rollback,
        target_id: 1,
        selected: None,
        saved_id: 2,
        started: chrono::Local::now(),
    }
    .save(repo.storage_root())
    .unwrap();

    let msg = "중간에 멈춘 롤백이 있습니다. 이어서 롤백하거나 롤백 전으로 되돌린 뒤 다시 시도하세요.";
    assert_eq!(repo.ensure_no_pending_restore().unwrap_err().to_string(), msg);
    let mut guard = GuardList::load(repo.storage_root()).unwrap();
    guard.add_file("docs/a.txt".into(), None);
    assert_eq!(format!("{:#}", guard.save(repo.storage_root()).unwrap_err()), msg);
    assert!(format!("{:#}", repo.set_excluded(&["docs".into()]).unwrap_err()).contains(msg));
    assert!(format!("{:#}", repo.set_note("docs/a.txt", false, true, "공유").unwrap_err()).contains(msg));
    assert!(!root.join("docs").join(foldersvn::notes::NOTES_FILE).exists());
    // 보관소에만 저장하는 개인 메모는 쓸 수 있다.
    repo.set_note("docs/a.txt", false, false, "개인").unwrap();
    assert!(repo.policy().unwrap().excluded.is_empty());

    repo.cancel_restore().unwrap();
    guard.save(repo.storage_root()).unwrap();
    repo.set_excluded(&["docs".into()]).unwrap();
}
