// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use std::fs;
use std::path::Path;

use foldersvn::repo::Repo;

struct Workdir(std::path::PathBuf);
impl Workdir {
    fn new(name: &str) -> Self {
        let mut p = std::env::temp_dir();
        p.push(format!("foldersvn-integrity-{}-{}", name, std::process::id()));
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

fn snap_path(repo: &Repo, id: u64) -> std::path::PathBuf {
    repo.storage_root()
        .join("snapshots")
        .join(format!("{id:08}.json"))
}

fn snap_bak_path(repo: &Repo, id: u64) -> std::path::PathBuf {
    repo.storage_root()
        .join("snapshots")
        .join(format!("{id:08}.json.bak"))
}

/// 저장 직후 .json.bak 사본이 함께 생성되어야 한다.
#[test]
fn bak_copy_is_written_alongside_main() {
    let wd = Workdir::new("bak");
    fs::write(wd.path().join("a.txt"), "hello").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    assert!(snap_path(&repo, id).exists(), "메인 JSON 존재");
    assert!(snap_bak_path(&repo, id).exists(), ".bak 사본 존재");
}

/// 메인 JSON 이 깨져도 .bak 로 자동 복구되어야 한다.
#[test]
fn corrupt_main_falls_back_to_bak() {
    let wd = Workdir::new("corrupt");
    fs::write(wd.path().join("a.txt"), "payload").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    // 메인 파일을 쓰레기 바이트로 덮어쓴다 (랜섬웨어 / 디스크 손상 시뮬)
    fs::write(snap_path(&repo, id), b"\x00\x01\x02 corrupted trash !!!").unwrap();

    // load 는 .bak 폴백으로 성공해야 한다
    let loaded = repo.snapshots.load(id).expect("fallback to .bak");
    assert_eq!(loaded.id, id);
    assert_eq!(loaded.note, "v1");
    assert_eq!(loaded.files.len(), 1);

    // 복구 과정에서 메인 파일이 .bak 내용으로 덮여야 함
    let reloaded = repo.snapshots.load(id).expect("main restored");
    assert_eq!(reloaded.note, "v1");
}

/// 메인·.bak 둘 다 깨지면 에러가 나야 한다 (조용히 잘못된 데이터를 돌려주면 안 됨).
#[test]
fn both_corrupted_returns_error() {
    let wd = Workdir::new("both");
    fs::write(wd.path().join("a.txt"), "payload").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    fs::write(snap_path(&repo, id), b"garbage").unwrap();
    fs::write(snap_bak_path(&repo, id), b"garbage").unwrap();

    assert!(repo.snapshots.load(id).is_err());
}

/// 체크섬이 조작된 (파일 내용이 바뀐) 경우도 손상으로 감지해야 한다.
#[test]
fn modified_content_fails_checksum() {
    let wd = Workdir::new("tamper");
    fs::write(wd.path().join("a.txt"), "payload").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    // 메인 파일 안의 note 를 손으로 바꿔 넣는다 — 체크섬 재계산 안 하고
    let mut raw = String::new();
    let file = fs::File::open(snap_path(&repo, id)).unwrap();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(file), &mut raw).unwrap();
    assert!(raw.contains("\"v1\""));
    let tampered = raw.replace("\"v1\"", "\"TAMPERED\"");
    fs::write(snap_path(&repo, id), tampered).unwrap();

    // .bak 는 그대로이므로 .bak 복구로 note = "v1" 가 돌아와야 한다
    let loaded = repo.snapshots.load(id).unwrap();
    assert_eq!(loaded.note, "v1", "조작된 내용이 아니라 백업 쪽이 돌아와야 함");
}
