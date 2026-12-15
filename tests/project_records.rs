// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-04: Tests for saving maintenance periods and handover records. Uses only temporary folders.

use std::fs;
use std::path::PathBuf;

use foldersvn::repo::{Handover, Maintenance, Repo};

struct Workdir(PathBuf);

impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn records_survive_reopen_and_dates_keep_them() {
    let path = std::env::temp_dir().join(format!("foldersvn-records-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    let w = Workdir(fs::canonicalize(&path).unwrap());
    let (project, central) = (w.0.join("p"), w.0.join("central"));
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&central).unwrap();
    fs::write(project.join("a.txt"), "a").unwrap();

    let mut repo = Repo::init_central(&project, &central, "p").unwrap();
    assert!(repo.config.maintenance.is_none() && repo.config.handovers.is_empty());
    let maintenance = Maintenance { start: None, end: Some("2027-06-30".into()) };
    let handover = Handover {
        kind: "take".into(),
        date: Some("2026-12-04".into()),
        from: "담당자".into(),
        to: "인수자".into(),
        note: String::new(),
    };
    repo.update_records(Some(maintenance.clone()), vec![handover.clone()]).unwrap();
    // 2026-12-04: Changing only the development period keeps the maintenance and handover records.
    repo.update_dates(Some("2026-01-01".into()), Some("2026-06-30".into())).unwrap();

    let reopened = Repo::open(&project).unwrap();
    assert_eq!(reopened.config.maintenance, Some(maintenance));
    assert_eq!(reopened.config.handovers, vec![handover]);
    assert_eq!(reopened.config.end_date.as_deref(), Some("2026-06-30"));
}
