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

/// A .json.bak copy must be created right after saving.
#[test]
fn bak_copy_is_written_alongside_main() {
    let wd = Workdir::new("bak");
    fs::write(wd.path().join("a.txt"), "hello").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    assert!(snap_path(&repo, id).exists(), "메인 JSON 존재");
    assert!(snap_bak_path(&repo, id).exists(), ".bak 사본 존재");
}

/// If the main JSON is broken, it must be recovered from .bak automatically.
#[test]
fn corrupt_main_falls_back_to_bak() {
    let wd = Workdir::new("corrupt");
    fs::write(wd.path().join("a.txt"), "payload").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    // Overwrite the main file with garbage bytes (simulates ransomware / disk damage)
    fs::write(snap_path(&repo, id), b"\x00\x01\x02 corrupted trash !!!").unwrap();

    // load must succeed by falling back to .bak
    let loaded = repo.snapshots.load(id).expect("fallback to .bak");
    assert_eq!(loaded.id, id);
    assert_eq!(loaded.note, "v1");
    assert_eq!(loaded.files.len(), 1);

    // Recovery must overwrite the main file with the .bak content
    let reloaded = repo.snapshots.load(id).expect("main restored");
    assert_eq!(reloaded.note, "v1");
}

/// If both main and .bak are broken, it must fail (silently returning wrong data is not allowed).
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

/// A tampered checksum (file content changed) must also be detected as damage.
#[test]
fn modified_content_fails_checksum() {
    let wd = Workdir::new("tamper");
    fs::write(wd.path().join("a.txt"), "payload").unwrap();
    let repo = Repo::init(wd.path()).unwrap();
    let id = repo.create_snapshot("v1").unwrap();

    // Replace the note inside the main file by hand, without recomputing the checksum
    let mut raw = String::new();
    let file = fs::File::open(snap_path(&repo, id)).unwrap();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(file), &mut raw).unwrap();
    assert!(raw.contains("\"v1\""));
    let tampered = raw.replace("\"v1\"", "\"TAMPERED\"");
    fs::write(snap_path(&repo, id), tampered).unwrap();

    // .bak is unchanged, so recovery from .bak must bring back note = "v1"
    let loaded = repo.snapshots.load(id).unwrap();
    assert_eq!(loaded.note, "v1", "조작된 내용이 아니라 백업 쪽이 돌아와야 함");
}
