// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-10: Office lock and temporary files are left out of snapshots; backup files are included.

use std::fs;

use foldersvn::repo::{Repo, is_office_temp};

#[test]
fn office_temp_names() {
    for name in ["~$보고서.xlsx", "~$기획안.docx", "~$발표.pptx", "~WRL0001.tmp", "~WRD0000.TMP", "ppt1A2B.tmp", "PPT9F.TMP", ".~lock.보고서.xlsx#"] {
        assert!(is_office_temp(name), "{name}");
    }
    for name in ["보고서.xlsx", "보고서.xlsx.bak", "~backup.xlsx", "20261210", "A1B2C3D4", "report.tmp", "ppt.pptx", "data.tmp.txt"] {
        assert!(!is_office_temp(name), "{name}");
    }
}

#[test]
fn snapshot_skips_office_temp_files() {
    let dir = std::env::temp_dir().join(format!("foldersvn-office-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("보고서.xlsx"), "data").unwrap();
    fs::write(dir.join("보고서.xlsx.bak"), "old").unwrap();
    fs::write(dir.join("~$보고서.xlsx"), "owner").unwrap();
    fs::write(dir.join("sub").join("~WRL0001.tmp"), "tmp").unwrap();
    fs::write(dir.join("sub").join("ppt1A2B.tmp"), "tmp").unwrap();
    let repo = Repo::init(&dir).unwrap();
    let id = repo.create_snapshot("v1").unwrap();
    let files: Vec<String> = repo.snapshots.load(id).unwrap().files.keys().cloned().collect();
    drop(repo);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(files, vec!["보고서.xlsx".to_string(), "보고서.xlsx.bak".to_string()]);
}
