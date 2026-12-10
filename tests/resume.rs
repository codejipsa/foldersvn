// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 정전이나 강제 종료로 중간에 멈춘 작업을 이어서 하는 테스트. 멈춘 순간의 디스크 상태를 직접
//! 만들어 확인한다. 임시 폴더만 사용한다.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::assemble::{ASSEMBLY_MARKER, Archive};
use foldersvn::repo::Repo;
use foldersvn::restore::{PendingRestore, RestoreKind};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-resume-{name}-{}", std::process::id()));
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

type Tree = BTreeMap<String, Vec<u8>>;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// 파일과 폴더(빈 내용). 저장소는 뺀다.
fn tree(root: &Path) -> Tree {
    let mut out = BTreeMap::new();
    for entry in walkdir::WalkDir::new(root).min_depth(1) {
        let entry = entry.unwrap();
        let rel = entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if rel.starts_with(".foldersvn") {
            continue;
        }
        let content = if entry.file_type().is_dir() { Vec::new() } else { fs::read(entry.path()).unwrap() };
        out.insert(if entry.file_type().is_dir() { format!("{rel}/") } else { rel }, content);
    }
    out
}

fn objects(repo: &Repo) -> BTreeMap<String, std::time::SystemTime> {
    walkdir::WalkDir::new(repo.storage_root().join("objects"))
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let prefix = e.path().parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
            let name = e.file_name().to_string_lossy().into_owned();
            (prefix + &name, e.metadata().unwrap().modified().unwrap())
        })
        .collect()
}

/// #1: 파일 30개, #2: 그중 절반을 바꾸고 하나를 지우고 하나를 추가한다.
fn two_snapshots(root: &Path) -> (Repo, Tree, Tree) {
    for n in 0..30 {
        write(root, &format!("dir{}/f{n}.txt", n % 3), &format!("v1 {n}"));
    }
    let repo = Repo::init(root).unwrap();
    repo.create_snapshot("1").unwrap();
    let first = tree(root);
    for n in (0..30).step_by(2) {
        write(root, &format!("dir{}/f{n}.txt", n % 3), &format!("v2 {n}"));
    }
    fs::remove_file(root.join("dir1/f1.txt")).unwrap();
    write(root, "added/new.txt", "new");
    repo.create_snapshot("2").unwrap();
    (repo, first, tree(root))
}

/// 롤백이 #1 로 가는 도중에 멈춘 상태를 만든다. 진행 기록과 반쯤 바뀐 파일, 임시 파일이 남는다.
fn interrupted_rollback(root: &Path, repo: &Repo, kind: RestoreKind) {
    PendingRestore {
        kind,
        target_id: 1,
        selected: None,
        saved_id: 2,
        started: chrono::Local::now(),
    }
    .save(repo.storage_root())
    .unwrap();
    write(root, "dir0/f0.txt", "v1 0");
    fs::remove_file(root.join("added/new.txt")).unwrap();
    write(root, "dir2/.f2.txt.123-0.foldersvn-tmp", "v1");
}

#[test]
fn snapshot_reuses_data_saved_before_interruption() {
    let w = Workdir::new("snapshot");
    let root = w.dir("project");
    for n in 0..40 {
        write(&root, &format!("f{n}.txt"), &format!("content {n}"));
    }
    let repo = Repo::init(&root).unwrap();
    // 회차 목록을 저장하기 전에 멈춰, 조각 절반과 쓰다 만 임시 파일만 남은 상태.
    for n in 0..20 {
        repo.objects.save(format!("content {n}").as_bytes()).unwrap();
    }
    let before = objects(&repo);
    let (name, _) = before.iter().next().unwrap();
    let stray = repo.storage_root().join("objects").join(&name[..2]).join(format!("{}.99-1.tmp", &name[2..]));
    fs::write(&stray, "partial").unwrap();
    assert!(repo.snapshots.list().unwrap().is_empty());

    assert_eq!(Repo::open(&root).unwrap().create_snapshot("1").unwrap(), 1);
    let after = objects(&repo);
    // 이미 저장한 조각은 다시 쓰지 않는다.
    for (name, time) in &before {
        assert_eq!(after.get(name), Some(time), "{name}");
    }
    // 새로 저장한 조각 20개와, 지우기 전의 임시 파일 1개.
    assert_eq!(after.len() - before.len(), 20 + 1);
    let store = Archive::open(repo.storage_root()).unwrap();
    let dest = w.0.join("dest");
    store.assemble(&store.plan_assembly(1).unwrap(), &dest, false, &[]).unwrap();
    assert_eq!(tree(&dest), tree(&root));

    // 쓰다 만 임시 파일은 정리할 때 지운다.
    let plan = repo.plan_delete(&[]).unwrap();
    assert_eq!(plan.freed_bytes, 7);
    repo.delete_snapshots(&plan, false).unwrap();
    assert!(!stray.exists());
}

#[test]
fn interrupted_rollback_can_be_finished() {
    let w = Workdir::new("finish");
    let root = w.dir("project");
    let (repo, first, second) = two_snapshots(&root);
    interrupted_rollback(&root, &repo, RestoreKind::Rollback);

    let status = repo.restore_status().unwrap();
    assert!(status.pending.is_some() && !status.can_undo && !status.can_redo);
    // 멈춘 롤백을 해결하기 전에는 다른 롤백과 삭제를 하지 않는다.
    assert!(repo.rollback_with_autosave(2).is_err());
    assert!(repo.plan_delete(&[1]).is_err());

    let outcome = Repo::open(&root).unwrap().resume_restore().unwrap().unwrap();
    assert!(outcome.failed.is_empty());
    assert_eq!(tree(&root), first);
    let status = repo.restore_status().unwrap();
    assert!(status.pending.is_none() && status.can_undo);
    // 되돌리면 멈추기 전이 아니라 처음 롤백하기 직전 상태로 돌아간다.
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(tree(&root), second);
    assert!(repo.resume_restore().unwrap().is_none());
}

#[test]
fn interrupted_rollback_can_be_cancelled() {
    let w = Workdir::new("cancel");
    let root = w.dir("project");
    let (repo, _, second) = two_snapshots(&root);
    interrupted_rollback(&root, &repo, RestoreKind::Rollback);

    repo.cancel_restore().unwrap().unwrap();
    assert_eq!(tree(&root), second);
    let status = repo.restore_status().unwrap();
    assert!(status.pending.is_none() && !status.can_undo);
    assert!(repo.cancel_restore().unwrap().is_none());
    repo.rollback_with_autosave(1).unwrap();
}

#[test]
fn interrupted_undo_keeps_history_consistent() {
    let w = Workdir::new("undo");
    let root = w.dir("project");
    let (repo, first, second) = two_snapshots(&root);
    repo.rollback_with_autosave(1).unwrap();
    // 되돌리기가 #2 로 가는 도중에 멈춘 상태.
    PendingRestore {
        kind: RestoreKind::Undo,
        target_id: 2,
        selected: None,
        saved_id: repo.snapshots.latest().unwrap().unwrap().id,
        started: chrono::Local::now(),
    }
    .save(repo.storage_root())
    .unwrap();
    write(&root, "added/new.txt", "new");

    repo.resume_restore().unwrap().unwrap();
    assert_eq!(tree(&root), second);
    let status = repo.restore_status().unwrap();
    assert!(!status.can_undo && status.can_redo);
    repo.redo_restore().unwrap().unwrap();
    assert_eq!(tree(&root), first);
}

/// 사용 중인 파일 때문에 일부만 되돌렸으면, 원인을 해결한 뒤 이어서 할 수 있다.
#[cfg(windows)]
#[test]
fn partly_failed_rollback_is_resumable() {
    use std::os::windows::fs::OpenOptionsExt;
    let w = Workdir::new("partial");
    let root = w.dir("project");
    let (repo, first, _) = two_snapshots(&root);
    // 읽기는 허용하고 바꿔치기만 막는다.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(root.join("dir0/f6.txt"))
        .unwrap();
    let outcome = repo.rollback_with_autosave(1).unwrap();
    assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
    assert!(repo.restore_status().unwrap().pending.is_some());
    drop(lock);

    repo.resume_restore().unwrap().unwrap();
    assert_eq!(tree(&root), first);
    assert!(repo.restore_status().unwrap().pending.is_none());
}

#[test]
fn interrupted_assembly_continues_in_the_same_folder() {
    let w = Workdir::new("assemble");
    let root = w.dir("project");
    for n in 0..30 {
        write(&root, &format!("d{}/f{n}.txt", n % 3), &format!("content {n}"));
    }
    fs::create_dir_all(root.join("empty")).unwrap();
    let repo = Repo::init(&root).unwrap();
    repo.create_snapshot("1").unwrap();
    let store = Archive::open(repo.storage_root()).unwrap();
    let plan = store.plan_assembly(1).unwrap();

    // 조각 하나를 읽지 못해 멈춘 조립. 진행 기록이 남는다.
    let hash = repo.snapshots.load(1).unwrap().files["d2/f29.txt"].clone();
    let blob = repo.storage_root().join("objects").join(&hash[..2]).join(&hash[2..]);
    let saved = fs::read(&blob).unwrap();
    fs::remove_file(&blob).unwrap();
    let dest = w.0.join("dest");
    let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
    assert_eq!(outcome.failed.len(), 1);
    assert!(dest.join(ASSEMBLY_MARKER).exists());

    // 멈춘 사이에 같은 이름으로 다른 내용이 생긴 파일과, 쓰다 만 임시 파일이 남은 상태를 만든다.
    write(&dest, "d0/f0.txt", "cont");
    write(&dest, "d1/.f1.txt.5-5.foldersvn-tmp", "content");
    fs::write(&blob, saved).unwrap();

    // 다른 회차나 다른 저장소의 조립은 이 폴더에서 이어서 하지 않는다.
    let other = Workdir::new("assemble-other");
    let other_root = other.dir("project");
    write(&other_root, "x.txt", "x");
    let other_repo = Repo::init(&other_root).unwrap();
    other_repo.create_snapshot("1").unwrap();
    let other_store = Archive::open(other_repo.storage_root()).unwrap();
    assert!(other_store.assemble(&other_store.plan_assembly(1).unwrap(), &dest, false, &[]).is_err());

    // 조립이 쓰지 않은 내용의 파일은 덮어쓰지 않고 빠진 항목으로 알린다. 나머지는 이어서 만든다.
    let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
    assert!(outcome.resumed);
    assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
    assert!(outcome.failed[0].starts_with("d0/f0.txt: ") && outcome.failed[0].contains("덮어쓰지 않았습니다"));
    assert_eq!(fs::read_to_string(dest.join("d0/f0.txt")).unwrap(), "cont");
    assert!(dest.join("d2/f29.txt").is_file());
    assert!(dest.join(ASSEMBLY_MARKER).exists());

    // 그 파일을 옮기면 빠진 파일만 만들고 끝난다.
    fs::rename(dest.join("d0/f0.txt"), w.0.join("moved.txt")).unwrap();
    let outcome = store.assemble(&plan, &dest, false, &[]).unwrap();
    assert!(outcome.resumed && outcome.failed.is_empty());
    assert_eq!((outcome.written, outcome.reused), (30, 29));
    assert_eq!(tree(&dest), tree(&root));
    assert!(!dest.join(ASSEMBLY_MARKER).exists());

    // 끝난 폴더에 다시 조립하지는 않는다.
    assert!(store.assemble(&plan, &dest, false, &[]).is_err());
}
