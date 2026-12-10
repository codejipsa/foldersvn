// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 등록 목록 테스트. 홈 폴더를 임시 폴더로 바꿔 실제 목록은 건드리지 않는다. 환경 변수를 바꾸므로
//! 이 파일에는 테스트를 하나만 둔다.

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
    // SAFETY: 이 테스트 바이너리에는 테스트가 하나뿐이라 다른 스레드가 환경 변수를 읽지 않는다.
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

    // 폴더를 지운 뒤에도 입력한 경로로 지울 수 있다. 대소문자와 구분자가 달라도 된다.
    fs::remove_dir_all(&a).unwrap();
    let typed = a.to_string_lossy().to_uppercase().replace('\\', "/");
    assert!(reg.remove(&typed).unwrap());
    assert_eq!(Registry::load().unwrap().projects.len(), 1);
    assert!(reg.remove(&typed).is_err(), "없는 항목은 오류");

    // 이름이 바뀐 폴더도 등록된 경로 그대로 지울 수 있다.
    let stored = reg.projects[0].clone();
    fs::rename(&b, path.join("Renamed")).unwrap();
    assert!(reg.remove(&stored).unwrap());
    assert!(Registry::load().unwrap().projects.is_empty());

    // 2026-12-04: 순서 바꾸기는 등록된 경로를 빠짐없이 한 번씩 받아야 한다. 대소문자가 달라도 된다.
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

    // 손상된 목록은 빈 목록으로 읽지 않는다. 마지막으로 저장한 사본이 있으면 그것을 읽는다.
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

    // 사본도 손상됐으면 어떤 파일인지와 지우면 초기화된다는 안내를 담은 오류를 낸다.
    fs::write(&bak, "").unwrap();
    let error = format!("{:#}", Registry::load().unwrap_err());
    assert!(error.contains("registry.json") && error.contains("지우면"), "{error}");

    // 사용자가 본 파일을 지워 초기화하면 사본으로 되살리지 않는다.
    fs::remove_file(&file).unwrap();
    assert!(Registry::load().unwrap().projects.is_empty());
}
