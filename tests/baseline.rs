// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 최초 확정과 백업 제외 테스트. 임시 폴더만 사용한다.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use foldersvn::central::ProjectLink;
use foldersvn::policy::{BackupPolicy, normalize_excluded};
use foldersvn::repo::Repo;
use foldersvn::snapshot::ObjectStore;
use foldersvn::watcher::{WatchEvent, watch_with_events};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-baseline-{name}-{}", std::process::id()));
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

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

fn paths(list: &[&str]) -> Vec<String> {
    list.iter().map(|p| p.to_string()).collect()
}

fn blob(repo: &Repo, text: &str) -> PathBuf {
    let hash = ObjectStore::hash_of(text.as_bytes());
    repo.storage_root()
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..])
}

const BIG: &str = "big backup archive";
const SHARED: &str = "shared content";

/// 확정 전 프로젝트. `_backup` 에는 혼자 쓰는 데이터와 `keep.txt` 와 함께 쓰는 데이터가 있다.
fn awaiting_project(root: &Path) -> Repo {
    write(root, "src/main.txt", "main v1");
    write(root, "keep.txt", SHARED);
    write(root, "_backup/big.zip", BIG);
    write(root, "_backup/same.txt", SHARED);
    write(root, "_backup2/other.txt", "other");
    let repo = Repo::init(root).unwrap();
    repo.begin_baseline().unwrap();
    assert_eq!(repo.create_auto_snapshot("first").unwrap(), Some(1));
    repo
}

fn confirm(repo: &Repo, excluded: &[&str]) {
    let plan = repo.plan_baseline(&paths(excluded)).unwrap();
    let outcome = repo.confirm_baseline(&plan, false).unwrap();
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(outcome.freed_bytes, plan.freed_bytes);
}

#[test]
fn auto_snapshot_starts_only_after_confirmation() {
    let w = Workdir::new("gate");
    let repo = awaiting_project(&w.0);
    write(&w.0, "src/main.txt", "main v2");
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), None);
    // 앱을 다시 켠 것과 같은 상태.
    let reopened = Repo::open(&w.0).unwrap();
    assert_eq!(reopened.create_auto_snapshot("auto").unwrap(), None);
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);

    // 확정 전에 열어둔 `Repo` 에도 바로 반영되어야 한다.
    confirm(&Repo::open(&w.0).unwrap(), &[]);
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), Some(2));
    assert!(repo.plan_baseline(&[]).is_err());
}

#[test]
fn running_watcher_starts_saving_after_confirmation() {
    let w = Workdir::new("watcher");
    let repo = awaiting_project(&w.0);
    let stop = Arc::new(AtomicBool::new(false));
    let check = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let watcher = {
        let (root, stop, check) = (w.0.clone(), stop.clone(), check.clone());
        thread::spawn(move || {
            let repo = Repo::open(root).unwrap();
            watch_with_events(&repo, 1, &stop, &check, move |event| {
                let _ = tx.send(event);
            })
        })
    };
    thread::sleep(Duration::from_millis(500));
    write(&w.0, "src/main.txt", "main v2");
    let event = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(event, WatchEvent::Unchanged);
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);

    confirm(&repo, &["_backup"]);
    check.store(true, Ordering::Relaxed);
    let saved = loop {
        if let WatchEvent::Saved(id) = rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            break id;
        }
    };
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
    let snap = repo.snapshots.load(saved).unwrap();
    assert_eq!(snap.changes.modified, vec!["src/main.txt"]);
    assert!(snap.changes.deleted.is_empty());
    assert!(!snap.files.contains_key("_backup/big.zip"));
}

#[test]
fn confirmation_frees_only_unused_data_and_keeps_originals() {
    let w = Workdir::new("cleanup");
    let repo = awaiting_project(&w.0);
    let latest = repo.storage_root().join("latest");

    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    assert_eq!((plan.kept_files, plan.removed_files), (3, 2));
    assert!(plan.missing_originals.is_empty());
    // 백업 데이터는 혼자 쓰던 것만, `latest` 복사본은 둘 다 지운다.
    assert_eq!(plan.freed_bytes as usize, BIG.len() * 2 + SHARED.len());
    // 계산만으로는 아무것도 바뀌지 않는다.
    assert!(blob(&repo, BIG).exists());
    assert_eq!(repo.snapshots.load(1).unwrap().files.len(), 5);
    assert!(repo.policy().unwrap().awaiting_baseline);

    confirm(&repo, &["_backup"]);
    assert!(!blob(&repo, BIG).exists());
    assert!(blob(&repo, SHARED).exists());
    assert!(!latest.join("_backup").exists());
    assert_eq!(read(&latest, "keep.txt"), SHARED);
    assert_eq!(read(&w.0, "_backup/big.zip"), BIG);
    assert_eq!(read(&w.0, "_backup/same.txt"), SHARED);

    let first = repo.snapshots.load(1).unwrap();
    assert_eq!(
        first.files.keys().collect::<Vec<_>>(),
        vec!["_backup2/other.txt", "keep.txt", "src/main.txt"]
    );
    assert_eq!(first.changes.created.len(), 3);
    for hash in first.files.values() {
        repo.objects.verify(hash).unwrap();
    }

    // 제외한 파일이 바뀌어도 2차에 들어가지 않는다.
    write(&w.0, "_backup/new.zip", "new archive");
    assert_eq!(repo.pending_change_count().unwrap(), 0);
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), None);
    write(&w.0, "src/main.txt", "main v2");
    assert_eq!(repo.create_auto_snapshot("auto").unwrap(), Some(2));
    let second = repo.snapshots.load(2).unwrap();
    assert_eq!(second.changes.total(), 1);
    assert_eq!(second.files.len(), 3);
    assert!(!latest.join("_backup").exists());
}

#[test]
fn rollback_never_touches_excluded_files() {
    let w = Workdir::new("rollback");
    let repo = awaiting_project(&w.0);
    confirm(&repo, &["_BACKUP"]); // 윈도우처럼 대소문자를 구분하지 않는다.
    write(&w.0, "_backup/big.zip", "changed archive");
    write(&w.0, "_backup/new.zip", "new archive");
    write(&w.0, "src/main.txt", "main v2");
    repo.create_auto_snapshot("second").unwrap();

    let preview = repo.preview_rollback(1).unwrap();
    assert_eq!(preview.to_modify, vec!["src/main.txt"]);
    assert!(preview.to_create.is_empty() && preview.to_delete.is_empty());
    repo.rollback_with_autosave(1).unwrap();
    repo.undo_restore().unwrap().unwrap();
    repo.redo_restore().unwrap().unwrap();
    repo.rollback_selected_with_autosave(1, paths(&["_backup/big.zip", "_backup/new.zip"]))
        .unwrap();
    assert_eq!(read(&w.0, "src/main.txt"), "main v1");
    assert_eq!(read(&w.0, "_backup/big.zip"), "changed archive");
    assert_eq!(read(&w.0, "_backup/new.zip"), "new archive");
}

/// 확정 후 제외를 바꿔도, 예전 스냅샷에 있거나 없다는 이유로 원본이 바뀌면 안 된다.
#[test]
fn changing_exclusions_after_confirmation_is_safe() {
    let w = Workdir::new("change");
    let repo = awaiting_project(&w.0);
    assert!(repo.set_excluded(&paths(&["_backup"])).is_err());
    confirm(&repo, &["_backup"]);

    // 제외를 풀면 다음 스냅샷부터 저장하고, 그 전 회차로 롤백해도 지우지 않는다.
    repo.set_excluded(&[]).unwrap();
    let id = repo.create_auto_snapshot("included").unwrap().unwrap();
    let snap = repo.snapshots.load(id).unwrap();
    assert_eq!(repo.objects.load(&snap.files["_backup/big.zip"]).unwrap(), BIG.as_bytes());
    assert!(repo.preview_rollback(1).unwrap().to_delete.is_empty());
    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(read(&w.0, "_backup/big.zip"), BIG);

    // 새로 제외하면 백업 데이터는 남기고, 예전 내용으로 덮어쓰지 않는다.
    repo.set_excluded(&paths(&["keep.txt"])).unwrap();
    write(&w.0, "keep.txt", "current");
    assert_eq!(repo.create_auto_snapshot("none").unwrap(), None);
    repo.rollback_with_autosave(id).unwrap();
    assert_eq!(read(&w.0, "keep.txt"), "current");
    assert!(blob(&repo, SHARED).exists());
}

/// 데이터를 지우기 전에 파일을 확인했던 `Repo` 가 없는 데이터를 참조하면 안 된다.
#[test]
fn cached_repo_saves_removed_data_again() {
    let w = Workdir::new("cache");
    let cached = awaiting_project(&w.0); // 첫 스냅샷을 만들면서 해시 캐시가 채워진다.
    let other = Repo::open(&w.0).unwrap();
    confirm(&other, &["_backup"]);
    other.set_excluded(&[]).unwrap();

    let id = cached.create_auto_snapshot("included").unwrap().unwrap();
    for (path, hash) in &cached.snapshots.load(id).unwrap().files {
        assert!(cached.objects.verify(hash).is_ok(), "{path}");
    }
}

#[test]
fn missing_originals_need_separate_consent() {
    let w = Workdir::new("missing");
    let repo = awaiting_project(&w.0);
    fs::remove_file(w.0.join("_backup/big.zip")).unwrap();
    let listed = repo.list_backup_files().unwrap();
    let big = listed.iter().find(|f| f.path == "_backup/big.zip").unwrap();
    assert_eq!((big.missing, big.size as usize), (true, BIG.len()));

    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    assert_eq!(plan.missing_originals, vec!["_backup/big.zip"]);
    assert!(repo.confirm_baseline(&plan, false).is_err());
    assert!(blob(&repo, BIG).exists());
    assert!(repo.policy().unwrap().awaiting_baseline);

    repo.confirm_baseline(&plan, true).unwrap();
    assert!(!blob(&repo, BIG).exists());
}

/// 확인한 뒤 원본이 사라졌다면, 동의 여부와 관계없이 다시 확인받아야 한다.
#[test]
fn outdated_approval_changes_nothing() {
    let w = Workdir::new("outdated");
    let repo = awaiting_project(&w.0);
    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    fs::remove_file(w.0.join("_backup/big.zip")).unwrap();
    assert!(repo.confirm_baseline(&plan, true).is_err());
    assert!(blob(&repo, BIG).exists());
    assert_eq!(repo.snapshots.load(1).unwrap().files.len(), 5);
    assert_eq!(repo.policy().unwrap().excluded, BTreeSet::new());
    assert!(repo.policy().unwrap().awaiting_baseline);
}

#[test]
fn damaged_remaining_data_blocks_cleanup() {
    let w = Workdir::new("damaged");
    let repo = awaiting_project(&w.0);
    fs::write(blob(&repo, "main v1"), "MAIN V1").unwrap();
    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    let error = format!("{:#}", repo.confirm_baseline(&plan, true).unwrap_err());
    assert!(error.contains("src/main.txt"), "{error}");
    assert!(blob(&repo, BIG).exists());
    assert!(repo.policy().unwrap().awaiting_baseline);
}

/// 2차 이후의 스냅샷이나 정체를 알 수 없는 파일이 있으면 데이터를 지우지 않는다.
#[test]
fn cleanup_runs_only_when_first_snapshot_is_alone() {
    for case in ["second", "orphan-bak"] {
        let w = Workdir::new(case);
        let repo = awaiting_project(&w.0);
        if case == "second" {
            write(&w.0, "src/main.txt", "main v2");
            repo.rollback_with_autosave(1).unwrap(); // 복원 전 자동 저장으로 2차가 생긴다.
            assert_eq!(repo.snapshots.list().unwrap(), vec![1, 2]);
        } else {
            let dir = repo.storage_root().join("snapshots");
            fs::copy(dir.join("00000001.json"), dir.join("00000002.json.bak")).unwrap();
        }
        let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
        assert_eq!((plan.snapshot_id, plan.removed_files, plan.freed_bytes), (None, 0, 0));
        repo.confirm_baseline(&plan, false).unwrap();
        assert!(blob(&repo, BIG).exists(), "{case}");
        assert!(repo.snapshots.load(1).unwrap().files.contains_key("_backup/big.zip"));
        assert!(!repo.policy().unwrap().awaiting_baseline);
        assert!(repo.policy().unwrap().filter().matches("_backup/big.zip"));
    }
}

#[test]
fn generated_files_in_first_snapshot_are_cleaned_up() {
    let w = Workdir::new("generated");
    let repo = awaiting_project(&w.0);
    let mut first = repo.snapshots.load(1).unwrap();
    let hash = repo.objects.save(b"old build").unwrap();
    first.files.insert("web/.next/cache.bin".into(), hash);
    repo.snapshots.save(&first).unwrap();

    let listed = repo.list_backup_files().unwrap();
    assert!(listed.iter().all(|f| !f.path.contains(".next")));
    let plan = repo.plan_baseline(&[]).unwrap();
    assert_eq!((plan.removed_files, plan.generated_files), (1, 1));
    assert_eq!(plan.generated_folders.into_iter().collect::<Vec<_>>(), vec![("web/.next".to_string(), 1)]);
    assert!(plan.missing_originals.is_empty());
    confirm(&repo, &[]);
    assert!(!blob(&repo, "old build").exists());
}

#[cfg(windows)]
#[test]
fn locked_data_is_reported_as_warning() {
    use std::os::windows::fs::OpenOptionsExt;

    let w = Workdir::new("locked");
    let repo = awaiting_project(&w.0);
    let plan = repo.plan_baseline(&paths(&["_backup"])).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(blob(&repo, BIG))
        .unwrap();
    let outcome = repo.confirm_baseline(&plan, false).unwrap();
    assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
    assert_eq!(outcome.freed_bytes as usize, BIG.len() + SHARED.len());
    assert!(!repo.policy().unwrap().awaiting_baseline);
    drop(held);
}

#[test]
fn excluded_paths_are_normalized_and_validated() {
    let list = paths(&["a\\b", "A", "a/b/c", "x/y", "x/y/z.txt", "xy"]);
    let expected: BTreeSet<String> = paths(&["A", "x/y", "xy"]).into_iter().collect();
    assert_eq!(normalize_excluded(&list).unwrap(), expected);
    for bad in ["", ".", "..", "a/../b", "/a", "C:\\a", "a.txt:stream"] {
        assert!(normalize_excluded(&paths(&[bad])).is_err(), "{bad:?}");
    }
}

#[test]
fn damaged_policy_stops_backup_instead_of_saving_everything() {
    let w = Workdir::new("policy");
    let repo = awaiting_project(&w.0);
    confirm(&repo, &["_backup"]);
    write(&w.0, "src/main.txt", "main v2");
    fs::write(BackupPolicy::path_in(repo.storage_root()), "{").unwrap();
    assert!(repo.create_auto_snapshot("auto").is_err());
    assert!(repo.create_snapshot("manual").is_err());
    assert!(repo.rollback_with_autosave(1).is_err());
    assert_eq!(repo.snapshots.list().unwrap(), vec![1]);
    assert_eq!(read(&w.0, "src/main.txt"), "main v2");
}

#[test]
fn fresh_start_keeps_exclusions_and_disaster_restore_includes_saved_files() {
    let w = Workdir::new("central");
    let (project, old, new) = (w.dir("project"), w.dir("old"), w.dir("new"));
    write(&project, "a.txt", "a");
    write(&project, "data/big.bin", BIG);
    let repo = Repo::init_central(&project, &old, "p").unwrap();
    repo.create_snapshot("first").unwrap();
    repo.set_excluded(&paths(&["data"])).unwrap();

    // 제외하기 전에 저장된 파일은 재난 복구 때 되살린다.
    let id = ProjectLink::load(&project).unwrap().unwrap().project_id;
    let dest = w.dir("dest");
    Repo::restore_from_central(&old, &id, &dest).unwrap();
    assert_eq!(read(&dest, "data/big.bin"), BIG);

    let fresh = Repo::restart_in_central(&project, &new, "p", "first").unwrap();
    let policy = fresh.policy().unwrap();
    assert!(!policy.awaiting_baseline);
    assert!(policy.filter().matches("data/big.bin"));
    assert_eq!(
        fresh.snapshots.load(1).unwrap().files.keys().collect::<Vec<_>>(),
        vec!["a.txt"]
    );
    assert_eq!(read(&project, "data/big.bin"), BIG);

    // 기존 설정을 읽을 수 없으면 확정 전으로 시작한다.
    drop(fresh);
    fs::remove_dir_all(&new).unwrap();
    let newer = w.dir("newer");
    let fresh = Repo::restart_in_central(&project, &newer, "p", "first").unwrap();
    assert!(fresh.policy().unwrap().awaiting_baseline);
}

/// 제외한 폴더 안의 예외: 가장 깊은 규칙을 따르고, 결과가 같은 항목은 정리한다.
#[test]
fn exceptions_inside_excluded_folders() {
    use foldersvn::policy::PathFilter;
    let rules = paths(&["_backup", "|_backup/keys", "_backup/keys/old"]);
    let filter = PathFilter::new(&rules);
    assert!(filter.matches("_backup/big.zip"));
    assert!(filter.matches("_backup/new/x.txt"));
    assert!(!filter.matches("_BACKUP/Keys/k.pem"));
    assert!(filter.matches("_backup/keys/old/k.pem"));
    // 예외가 들어 있는 폴더는 열어야 하므로 폴더 자체는 제외하지 않는다.
    assert!(!filter.matches("_backup"));
    assert!(!filter.matches("_backup/keys"));
    assert!(!filter.matches("src/main.txt"));

    let list = paths(&["_backup", "|_backup/keys", "|src", "|_backup/keys/a", "x", "|x", "_backup/keys/old"]);
    let expected: BTreeSet<String> =
        paths(&["_backup", "|_backup/keys", "_backup/keys/old", "x"]).into_iter().collect();
    assert_eq!(normalize_excluded(&list).unwrap(), expected);
    for bad in ["|", "|..", r"|C:\a", "a|b"] {
        assert!(normalize_excluded(&paths(&[bad])).is_err(), "{bad:?}");
    }
}

/// 예외만 백업하고, 제외한 폴더에 새로 생긴 항목은 계속 빼며, 롤백도 같은 범위만 바꾼다.
#[test]
fn exception_is_backed_up_and_rolled_back() {
    let w = Workdir::new("exception");
    write(&w.0, "_backup/keys/k.pem", "key v1");
    let repo = awaiting_project(&w.0);
    let plan = repo.plan_baseline(&paths(&["_backup", "|_backup/keys"])).unwrap();
    assert_eq!(plan.removed_files, 2);
    repo.confirm_baseline(&plan, false).unwrap();
    let first = repo.snapshots.load(1).unwrap();
    assert!(first.files.contains_key("_backup/keys/k.pem"));
    assert!(!first.files.keys().any(|p| p.starts_with("_backup/") && !p.starts_with("_backup/keys/")));

    write(&w.0, "_backup/keys/k.pem", "key v2");
    write(&w.0, "_backup/new/x.txt", "new");
    write(&w.0, "_backup/big.zip", "changed");
    let id = repo.create_auto_snapshot("second").unwrap().unwrap();
    let second = repo.snapshots.load(id).unwrap();
    assert!(second.files.contains_key("_backup/keys/k.pem"));
    assert!(!second.files.contains_key("_backup/new/x.txt"));

    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(read(&w.0, "_backup/keys/k.pem"), "key v1");
    assert_eq!(read(&w.0, "_backup/big.zip"), "changed");
    assert_eq!(read(&w.0, "_backup/new/x.txt"), "new");
}
