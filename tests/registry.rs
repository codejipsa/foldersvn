// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Registry tests. The home folder is redirected to a temporary folder so the real registry is untouched. Environment
//! variables are modified, so this file holds only one test.

use std::fs;
use std::path::PathBuf;

use foldersvn::registry::Registry;

struct Workdir(PathBuf);

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn registry_removes_missing_folders_and_refuses_corrupt_files() {
    let path = std::env::temp_dir().join(format!("foldersvn-registry-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    let w = Workdir(fs::canonicalize(&path).unwrap());
    let home = w.0.join("home");
    fs::create_dir_all(&home).unwrap();
    // SAFETY: This test binary has only one test, so no other thread reads environment variables.
    unsafe {
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("HOME", &home);
    }

    let a = path.join("ProjectA");
    let b = path.join("ProjectB");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    let mut reg = Registry::load().unwrap();
    assert!(reg.add(&a).unwrap());
    assert!(reg.add(&b).unwrap());

    // After the folder is deleted it can still be removed by the entered path, even with different case and separators.
    fs::remove_dir_all(&a).unwrap();
    let typed = a.to_string_lossy().to_uppercase().replace('\\', "/");
    assert!(reg.remove(&typed).unwrap());
    assert_eq!(Registry::load().unwrap().projects.len(), 1);
    assert!(reg.remove(&typed).is_err(), "없는 항목은 오류");

    // A renamed folder can still be removed by its registered path.
    let stored = reg.projects[0].clone();
    fs::rename(&b, path.join("Renamed")).unwrap();
    assert!(reg.remove(&stored).unwrap());
    assert!(Registry::load().unwrap().projects.is_empty());

    // 2026-12-04: Reordering must receive every registered path exactly once, case-insensitively.
    let x = path.join("OrderX");
    let y = path.join("OrderY");
    fs::create_dir_all(&x).unwrap();
    fs::create_dir_all(&y).unwrap();
    assert!(reg.add(&x).unwrap());
    assert!(reg.add(&y).unwrap());
    let (sx, sy) = (reg.projects[0].clone(), reg.projects[1].clone());
    reg.reorder(&[PathBuf::from(sy.to_string_lossy().to_uppercase()), sx.clone()]).unwrap();
    assert_eq!(Registry::load().unwrap().projects, vec![sy.clone(), sx.clone()]);
    assert!(reg.reorder(std::slice::from_ref(&sx)).is_err(), "빠진 항목은 오류");
    assert!(reg.reorder(&[sx.clone(), sx.clone()]).is_err(), "겹친 항목은 오류");
    assert_eq!(Registry::load().unwrap().projects, vec![sy.clone(), sx.clone()]);
    assert!(reg.remove(&sx).unwrap());
    assert!(reg.remove(&sy).unwrap());

    // A corrupted registry is not read as empty. The last saved copy is read if present.
    let c = path.join("ProjectC");
    fs::create_dir_all(&c).unwrap();
    assert!(reg.add(&c).unwrap());
    let file = home.join(".foldersvn").join("registry.json");
    let bak = home.join(".foldersvn").join("registry.json.bak");
    assert!(bak.is_file());
    assert!(foldersvn::central::durable::take_recovered().is_empty());
    fs::write(&file, "{\"projects\": [").unwrap();
    assert_eq!(Registry::load().unwrap().projects, vec![fs::canonicalize(&c).unwrap()]);
    assert_eq!(foldersvn::central::durable::take_recovered(), vec![file.clone()]);

    // If the copy is also corrupted, the error names the file and states that deleting it resets the registry.
    fs::write(&bak, "").unwrap();
    let error = format!("{:#}", Registry::load().unwrap_err());
    assert!(error.contains("registry.json") && error.contains("지우면"), "{error}");

    // If the main file is deleted to reset, it is not restored from the copy.
    fs::remove_file(&file).unwrap();
    assert!(Registry::load().unwrap().projects.is_empty());
}
