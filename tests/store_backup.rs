// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Storage backup tests. The global settings file is not used; only temporary folders.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use chrono::NaiveDate;
use foldersvn::assemble::Archive;
use foldersvn::central::{ProjectLink, project_dir};
use foldersvn::repo::Repo;
use foldersvn::store_backup::{
    BACKUP_DIR, BackupMode, BackupSettings, COMPLETE_FILE, Decision, Repeat, VERIFIED_FILE,
    run_backup, run_backup_with,
};

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("foldersvn-backup-{name}-{}", std::process::id()));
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

fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let rel = e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            (rel, fs::read(e.path()).unwrap())
        })
        .collect()
}

/// Files in the storage folder that belong in the copy. latest and lock files are left out.
fn expected(central: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut all = files(central);
    all.retain(|rel, _| {
        !rel.contains("/latest/")
            && !rel.ends_with("storage.lock")
            && !rel.ends_with("latest_state.json")
            && !rel.ends_with("scan_cache.gz")
    });
    all
}

fn copy_of(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut all = files(folder);
    assert!(all.remove(COMPLETE_FILE).is_some(), "{folder:?}");
    all.remove(VERIFIED_FILE);
    all
}

/// Storage folder with 2 projects.
fn store(w: &Workdir) -> (PathBuf, Vec<(PathBuf, Repo)>) {
    let central = w.dir("central");
    let mut projects = Vec::new();
    for name in ["a", "b"] {
        let root = w.dir(name);
        for n in 0..40 {
            fs::write(root.join(format!("{name}{n}.txt")), format!("{name} {n}")).unwrap();
        }
        let repo = Repo::init_central(&root, &central, name).unwrap();
        repo.create_snapshot("1").unwrap();
        projects.push((root, repo));
    }
    (central, projects)
}

fn settings(dest: &Path, mode: BackupMode) -> BackupSettings {
    BackupSettings { dest: Some(dest.to_path_buf()), mode, ..Default::default() }
}

#[test]
fn copy_is_complete_and_usable() {
    let w = Workdir::new("usable");
    let (central, projects) = store(&w);
    let dest = w.dir("dest");
    let report = run_backup(&central, &settings(&dest, BackupMode::Replace), &[], &AtomicBool::new(false)).unwrap();
    let folder = dest.join(BACKUP_DIR);
    assert_eq!(report.folder, folder);
    assert_eq!(copy_of(&folder), expected(&central));
    assert_eq!(report.total_files, report.copied_files);

    // Snapshots can be assembled from the copy alone.
    let (root, _) = &projects[0];
    let id = ProjectLink::load(root).unwrap().unwrap().project_id;
    let archive = Archive::open(&project_dir(&folder, &id)).unwrap();
    let out = w.0.join("restored");
    archive.assemble(&archive.plan_assembly(1).unwrap(), &out, false, &[]).unwrap();
    let mut original = files(root);
    original.remove(".foldersvn-link");
    assert_eq!(files(&out), original);
}

#[test]
fn replace_keeps_old_copy_until_new_one_is_verified() {
    let w = Workdir::new("replace");
    let (central, projects) = store(&w);
    let dest = w.dir("dest");
    let settings = settings(&dest, BackupMode::Replace);
    run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    let folder = dest.join(BACKUP_DIR);
    let first = copy_of(&folder);

    // On cancel the existing copy remains, and the next run resumes copying.
    let (root, repo) = &projects[0];
    fs::write(root.join("new.txt"), "new").unwrap();
    repo.create_snapshot("2").unwrap();
    assert!(run_backup(&central, &settings, &[], &AtomicBool::new(true)).is_err());
    assert_eq!(copy_of(&folder), first);

    // Snapshots deleted in between do not remain in the new copy.
    let plan = repo.plan_delete(&[1]).unwrap();
    repo.delete_snapshots(&plan, true).unwrap();
    // Files copied before the stop are not copied again.
    let partial = dest.join(format!("{BACKUP_DIR}.partial"));
    fs::copy(central.join("central.json"), partial.join("central.json")).unwrap();
    let report = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    assert_eq!(copy_of(&folder), expected(&central));
    assert_eq!(report.copied_files + 1, report.total_files);
    let names: Vec<_> = fs::read_dir(&dest).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [BACKUP_DIR]);
}

#[test]
fn replace_recovers_when_interrupted_while_swapping() {
    let w = Workdir::new("swap");
    let (central, _) = store(&w);
    let dest = w.dir("dest");
    let settings = settings(&dest, BackupMode::Replace);
    run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    // State stopped right after renaming the existing copy.
    let folder = dest.join(BACKUP_DIR);
    fs::rename(&folder, dest.join(format!("{BACKUP_DIR}.old"))).unwrap();
    run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    assert_eq!(copy_of(&folder), expected(&central));
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
}

#[test]
fn incremental_adds_new_data_and_keeps_deleted_snapshots() {
    let w = Workdir::new("incremental");
    let (central, projects) = store(&w);
    let dest = w.dir("dest");
    let settings = settings(&dest, BackupMode::Incremental);
    run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    let first = copy_of(&dest.join(BACKUP_DIR));

    let (root, repo) = &projects[1];
    fs::write(root.join("b0.txt"), "changed").unwrap();
    repo.create_snapshot("2").unwrap();
    let plan = repo.plan_delete(&[1]).unwrap();
    repo.delete_snapshots(&plan, true).unwrap();
    let report = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    assert!(report.copied_files > 0 && report.copied_files < 10, "{report:?}");
    let second = copy_of(&dest.join(BACKUP_DIR));
    // Snapshots deleted from the original, and their content, remain in the copy.
    for (rel, bytes) in &first {
        assert_eq!(second.get(rel), Some(bytes), "{rel}");
    }
    for (rel, bytes) in expected(&central) {
        assert_eq!(second.get(&rel), Some(&bytes), "{rel}");
    }
}

#[test]
fn dated_copies_keep_only_the_newest() {
    let w = Workdir::new("dated");
    let (central, _) = store(&w);
    let dest = w.dir("dest");
    let mut settings = settings(&dest, BackupMode::Dated);
    settings.keep = 2;
    let mut folders = Vec::new();
    for _ in 0..3 {
        let report = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
        folders.push(report.folder);
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    let names: Vec<_> = fs::read_dir(&dest).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(names, folders[1..]);
    for folder in &folders[1..] {
        assert_eq!(copy_of(folder), expected(&central));
    }

    // A stopped dated copy is finished on the next run.
    assert!(run_backup(&central, &settings, &[], &AtomicBool::new(true)).is_err());
    let report = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    let names: Vec<_> = fs::read_dir(&dest).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(names, [folders[2].clone(), report.folder]);
}

#[test]
fn unsafe_destinations_are_refused() {
    let w = Workdir::new("unsafe");
    let (central, projects) = store(&w);
    let keep_out = [projects[0].0.clone()];
    for dest in [central.clone(), central.join("projects"), projects[0].0.clone(), w.0.clone(), w.0.join("missing")] {
        let result = run_backup(&central, &settings(&dest, BackupMode::Replace), &keep_out, &AtomicBool::new(false));
        assert!(result.is_err(), "{dest:?}");
    }
    assert!(!central.join(BACKUP_DIR).exists() && !w.0.join(BACKUP_DIR).exists());
}

#[test]
fn schedule_runs_on_time_and_catches_up_only_when_asked() {
    let at = |d: u32, h: u32, m: u32| NaiveDate::from_ymd_opt(2026, 12, d).unwrap().and_hms_opt(h, m, 0).unwrap();
    let mut s = BackupSettings {
        repeat: Repeat::Days,
        days: [1, 3].into(), // Mon, Wed
        times: vec!["03:00".into(), "13:30".into()],
        ..Default::default()
    };
    // 2026-12-07 is a Monday.
    assert_eq!(s.next_slot(at(5, 12, 0)), Some(at(7, 3, 0)));
    assert_eq!(s.next_slot(at(7, 3, 0)), Some(at(7, 13, 30)));
    assert_eq!(s.next_slot(at(7, 14, 0)), Some(at(9, 3, 0)));
    assert_eq!(s.decide(at(7, 2, 0), at(7, 2, 59)), Decision::Wait);
    assert_eq!(s.decide(at(7, 2, 0), at(7, 3, 5)), Decision::Run(at(7, 3, 0)));
    // When started late after being off, missed times are skipped, or optionally run once.
    assert_eq!(s.decide(at(5, 0, 0), at(9, 9, 0)), Decision::Skip(at(9, 3, 0)));
    s.catch_up = true;
    assert_eq!(s.decide(at(5, 0, 0), at(9, 9, 0)), Decision::Run(at(9, 3, 0)));
    assert_eq!(s.decide(at(9, 3, 0), at(9, 9, 0)), Decision::Wait);

    s.repeat = Repeat::Daily;
    assert_eq!(s.next_slot(at(8, 14, 0)), Some(at(9, 3, 0)));
    s.repeat = Repeat::Off;
    assert_eq!(s.next_slot(at(8, 14, 0)), None);
    assert_eq!(s.decide(at(1, 0, 0), at(9, 9, 0)), Decision::Wait);

    let typed = BackupSettings { times: vec![" 3:00".into(), "03:00".into(), "23:59".into()], ..Default::default() };
    assert_eq!(typed.normalized().unwrap().times, ["03:00", "23:59"]);
    for bad in ["24:00", "3시", ""] {
        let s = BackupSettings { times: vec![bad.into()], ..Default::default() };
        assert!(s.normalized().is_err(), "{bad}");
    }
    let no_day = BackupSettings { repeat: Repeat::Days, times: vec!["03:00".into()], dest: Some("x".into()), ..Default::default() };
    assert!(no_day.normalized().is_err());
}

/// A resumed copy finds files with the same size but corrupted content and copies them again.
#[test]
fn incremental_recopies_same_size_corruption() {
    let w = Workdir::new("verify");
    let (central, _projects) = store(&w);
    let dest = w.dir("dest");
    let settings = settings(&dest, BackupMode::Incremental);
    run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    let base = dest.join(BACKUP_DIR);
    assert!(base.join(VERIFIED_FILE).is_file(), "첫 실행은 전체 확인으로 기록한다");

    // Replace one file's content in the copy with the same size. Its modification time is later than the original.
    let object = walkdir::WalkDir::new(base.join("projects"))
        .into_iter()
        .flatten()
        .find(|e| e.file_type().is_file() && e.depth() == 4 && e.path().parent().unwrap().parent().unwrap().ends_with("objects"))
        .unwrap()
        .into_path();
    let original = fs::read(&object).unwrap();
    let mut broken = original.clone();
    broken[0] ^= 0xff;
    fs::write(&object, &broken).unwrap();

    // Normally only size is checked, so it is not copied again.
    let report = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    assert_eq!(report.copied_files, 0);
    assert_eq!(fs::read(&object).unwrap(), broken);

    // A full verification finds it and copies it again.
    let report = run_backup_with(&central, &settings, &[], &AtomicBool::new(false), true).unwrap();
    assert_eq!(report.copied_files, 1);
    assert_eq!(fs::read(&object).unwrap(), original);

    // Without a full verification record, the next run verifies fully.
    fs::write(&object, &broken).unwrap();
    fs::remove_file(base.join(VERIFIED_FILE)).unwrap();
    let report = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    assert_eq!(report.copied_files, 1);
    assert_eq!(fs::read(&object).unwrap(), original);
    for (rel, bytes) in expected(&central) {
        assert_eq!(copy_of(&base).get(&rel), Some(&bytes), "{rel}");
    }
}

/// If a copy without a completion record and a previous copy both exist, neither is deleted.
#[test]
fn replace_keeps_both_copies_when_new_one_is_unconfirmed() {
    let w = Workdir::new("unconfirmed");
    let (central, _projects) = store(&w);
    let dest = w.dir("dest");
    let settings = settings(&dest, BackupMode::Replace);
    run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap();
    let base = dest.join(BACKUP_DIR);
    let old = dest.join(format!("{BACKUP_DIR}.old"));
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("keep.txt"), "old copy").unwrap();
    fs::remove_file(base.join(COMPLETE_FILE)).unwrap();

    let error = run_backup(&central, &settings, &[], &AtomicBool::new(false)).unwrap_err();
    assert!(format!("{error:#}").contains("어느 쪽도 지우지 않았습니다"), "{error:#}");
    assert_eq!(fs::read_to_string(old.join("keep.txt")).unwrap(), "old copy");
    assert!(base.is_dir());
}
