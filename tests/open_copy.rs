// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-10: 회차의 파일을 원래 이름의 읽기 전용 사본으로 꺼내고, 원본은 바꾸지 않는다.

use std::fs;

use foldersvn::repo::Repo;

#[test]
fn extract_snapshot_file_makes_read_only_copy() {
    let base = std::env::temp_dir().join(format!("foldersvn-open-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dir = base.join("proj");
    let out = base.join("out");
    fs::create_dir_all(dir.join("docs")).unwrap();
    let v1: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    fs::write(dir.join("docs").join("보고서.xlsx"), &v1).unwrap();
    let repo = Repo::init(&dir).unwrap();
    let first = repo.create_snapshot("v1").unwrap();
    fs::write(dir.join("docs").join("보고서.xlsx"), b"v2").unwrap();
    repo.create_snapshot("v2").unwrap();

    let copy = repo.extract_snapshot_file(first, "docs/보고서.xlsx", &out).unwrap();
    assert_eq!(copy.file_name().unwrap(), "보고서.xlsx");
    assert!(copy.starts_with(&out));
    assert_eq!(fs::read(&copy).unwrap(), v1, "바이트 그대로");
    assert!(fs::metadata(&copy).unwrap().permissions().readonly());
    assert_eq!(fs::read(dir.join("docs").join("보고서.xlsx")).unwrap(), b"v2", "원본은 그대로");

    // 같은 파일을 다시 열어도 다른 폴더에 꺼낸다.
    let again = repo.extract_snapshot_file(first, "docs/보고서.xlsx", &out).unwrap();
    assert_ne!(copy, again);
    assert!(repo.extract_snapshot_file(first, "docs/없음.xlsx", &out).is_err());
    drop(repo);

    for p in [&copy, &again] {
        let mut perms = fs::metadata(p).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(p, perms).unwrap();
    }
    let _ = fs::remove_dir_all(&base);
}
