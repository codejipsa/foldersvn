// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Tests for notes, snapshot notes and important marks. Uses temp folders only.

use std::fs;
use std::path::{Path, PathBuf};

use foldersvn::notes::{MAX_NOTE_CHARS, NOTES_FILE};
use foldersvn::repo::Repo;

struct Workdir(PathBuf);

impl Workdir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("foldersvn-notes-{name}-{}", std::process::id()));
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

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".foldersvn" {
            continue;
        }
        let dest = to.join(&name);
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn project(w: &Workdir) -> (PathBuf, Repo) {
    let root = w.dir("project");
    write(&root, "README.md", "readme");
    write(&root, "docs/report.docx", "report");
    write(&root, "docs/old/a.txt", "a");
    let repo = Repo::init(&root).unwrap();
    (root, repo)
}

fn summary(repo: &Repo) -> Vec<(String, bool, bool, String)> {
    repo.list_notes()
        .unwrap()
        .into_iter()
        .map(|n| (n.path, n.is_folder, n.shared, n.text))
        .collect()
}

#[test]
fn shared_notes_travel_with_the_folder() {
    let w = Workdir::new("travel");
    let (root, repo) = project(&w);
    repo.set_note("docs/report.docx", false, true, "  저작권 표시 필요  ").unwrap();
    repo.set_note("docs/old", true, true, "예전 자료").unwrap();
    repo.set_note("README.md", false, true, "맨 위 파일").unwrap();
    repo.set_note("docs", true, false, "내부 사정").unwrap();

    // Note files are created only in folders that contain annotated entries.
    assert!(root.join(NOTES_FILE).exists());
    assert!(root.join("docs").join(NOTES_FILE).exists());
    assert!(root.join("docs/old").join(NOTES_FILE).exists());
    let note = &repo.list_notes().unwrap()[3];
    assert_eq!((note.text.as_str(), note.author.is_empty()), ("저작권 표시 필요", false));
    assert_eq!(
        summary(&repo),
        [
            ("README.md".into(), false, true, "맨 위 파일".into()),
            ("docs".into(), true, false, "내부 사정".into()),
            ("docs/old".into(), true, true, "예전 자료".into()),
            ("docs/report.docx".into(), false, true, "저작권 표시 필요".into()),
        ]
    );

    // Receiver of the whole folder: only shared notes are visible.
    let copy = w.0.join("received");
    copy_dir(&root, &copy);
    let other = Repo::init(&copy).unwrap();
    let shared: Vec<_> = summary(&repo).into_iter().filter(|n| n.2).collect();
    assert_eq!(summary(&other), shared);

    // Notes inside the docs folder travel with it even when only that folder is handed over.
    let part = w.0.join("only-docs");
    copy_dir(&root.join("docs"), &part);
    let other = Repo::init(&part).unwrap();
    assert_eq!(
        summary(&other),
        [("old".into(), true, true, "예전 자료".into()), ("report.docx".into(), false, true, "저작권 표시 필요".into())]
    );
}

#[test]
fn notes_move_between_shared_and_private_and_are_removed() {
    let w = Workdir::new("switch");
    let (root, repo) = project(&w);
    repo.set_note("docs/report.docx", false, true, "공유").unwrap();
    repo.set_note("docs/report.docx", false, false, "이제 개인").unwrap();
    assert!(!root.join("docs").join(NOTES_FILE).exists());
    assert_eq!(summary(&repo), [("docs/report.docx".into(), false, false, "이제 개인".into())]);

    repo.set_note("docs/report.docx", false, true, "다시 공유").unwrap();
    repo.set_note("docs/old/a.txt", false, true, "a").unwrap();
    repo.set_note("docs/report.docx", false, true, "   ").unwrap();
    assert_eq!(summary(&repo), [("docs/old/a.txt".into(), false, true, "a".into())]);
    assert!(!root.join("docs").join(NOTES_FILE).exists());
    repo.set_note("docs/old/a.txt", false, true, "").unwrap();
    assert!(summary(&repo).is_empty());
    assert!(!root.join("docs/old").join(NOTES_FILE).exists());
}

#[test]
fn shared_notes_follow_snapshots_and_rollback() {
    let w = Workdir::new("rollback");
    let (root, repo) = project(&w);
    repo.set_note("docs/report.docx", false, true, "3차 때 메모").unwrap();
    repo.create_snapshot("1").unwrap();
    repo.set_note("docs/report.docx", false, true, "고친 메모").unwrap();
    repo.create_snapshot("2").unwrap();
    let changes = repo.compare_snapshots(2, None).unwrap().changes;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, format!("docs/{NOTES_FILE}"));

    repo.rollback_with_autosave(1).unwrap();
    assert_eq!(summary(&repo)[0].3, "3차 때 메모");
    repo.undo_restore().unwrap().unwrap();
    assert_eq!(summary(&repo)[0].3, "고친 메모");
    assert!(root.join("docs").join(NOTES_FILE).exists());
}

#[test]
fn unsafe_or_invalid_notes_are_refused() {
    let w = Workdir::new("refuse");
    let (root, repo) = project(&w);
    for path in ["../outside.txt", "C:/Windows/x", "docs/../../x", "", "a:b"] {
        assert!(repo.set_note(path, false, true, "x").is_err(), "{path}");
        assert!(repo.set_mark(path, false, true).is_err(), "{path}");
    }
    assert!(!w.0.join(NOTES_FILE).exists() && !w.0.join("outside.txt").exists());
    let long = "가".repeat(MAX_NOTE_CHARS + 1);
    assert!(repo.set_note("README.md", false, true, &long).is_err());
    assert!(repo.set_note("README.md", false, true, &"가".repeat(MAX_NOTE_CHARS)).is_ok());

    // Entries not in the folder now can only have private notes.
    assert!(repo.set_note("gone/file.txt", false, true, "x").is_err());
    assert!(!root.join("gone").exists());
    repo.set_note("gone/file.txt", false, false, "지워진 파일 메모").unwrap();

    // Other notes stay visible even if one note file is damaged.
    fs::write(root.join("docs").join(NOTES_FILE), "{broken").unwrap();
    let notes = summary(&repo);
    assert!(notes.iter().any(|n| n.0 == "README.md") && notes.iter().any(|n| n.0 == "gone/file.txt"));
}

#[test]
fn marks_and_snapshot_notes_are_private() {
    let w = Workdir::new("marks");
    let (root, repo) = project(&w);
    repo.set_mark("docs", true, true).unwrap();
    repo.set_mark("README.md", false, true).unwrap();
    let marks: Vec<_> = repo.list_marks().unwrap().into_iter().map(|m| (m.path, m.is_folder)).collect();
    assert_eq!(marks, [("README.md".into(), false), ("docs".into(), true)]);
    repo.set_mark("README.md", false, false).unwrap();
    assert_eq!(repo.list_marks().unwrap().len(), 1);

    repo.create_snapshot("1").unwrap();
    assert!(repo.set_snapshot_note(9, "없는 회차").is_err());
    repo.set_snapshot_note(1, "배포 버전").unwrap();
    assert_eq!(repo.snapshot_notes().unwrap()[&1].text, "배포 버전");
    // Snapshot notes and important marks change neither snapshot files nor the project folder.
    assert_eq!(repo.create_auto_snapshot("same").unwrap(), None);
    assert!(!root.join(NOTES_FILE).exists());
    repo.set_snapshot_note(1, "").unwrap();
    assert!(repo.snapshot_notes().unwrap().is_empty());
}

/// Shared notes are not written in excluded or non-backed-up folders, and note files there are not listed.
#[test]
fn shared_notes_skip_excluded_and_ignored_folders() {
    let w = Workdir::new("excluded");
    let (root, repo) = project(&w);
    write(&root, "node_modules/pkg/index.js", "js");
    repo.set_note("docs/old/a.txt", false, true, "예전 파일").unwrap();
    repo.set_note("README.md", false, true, "설명").unwrap();

    repo.set_excluded(&["docs/old".into()]).unwrap();
    assert_eq!(summary(&repo), [("README.md".into(), false, true, "설명".into())]);

    for (path, is_folder) in [("docs/old/a.txt", false), ("Docs/Old", true), ("node_modules/pkg/index.js", false), ("node_modules", true)] {
        let err = repo.set_note(path, is_folder, true, "공유").unwrap_err();
        assert!(format!("{err:#}").contains("개인 메모"), "{path}: {err:#}");
    }
    assert!(!root.join("node_modules").join(NOTES_FILE).exists());
    assert!(!root.join("node_modules/pkg").join(NOTES_FILE).exists());

    // Private notes still work.
    repo.set_note("node_modules", true, false, "개인").unwrap();
    assert!(summary(&repo).contains(&("node_modules".into(), true, false, "개인".into())));
}

/// Shared note temp files use a name skipped by snapshots; a broken private note file falls back to `.bak`.
#[test]
fn note_files_are_written_safely() {
    let w = Workdir::new("durable");
    let (root, repo) = project(&w);
    repo.set_note("docs/report.docx", false, true, "공유").unwrap();
    assert!(root.join("docs").join(NOTES_FILE).exists());
    let leftovers: Vec<_> = fs::read_dir(root.join("docs"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(repo.is_ignored_name(".foldersvn-notes.json.1-0.foldersvn-tmp"));

    repo.set_note("README.md", false, false, "첫째").unwrap();
    repo.set_note("docs", true, false, "둘째").unwrap();
    let private = repo.storage_root().join("notes.json");
    assert!(repo.storage_root().join("notes.json.bak").exists());
    fs::write(&private, "{ broken").unwrap();
    let notes = summary(&repo);
    assert!(notes.contains(&("README.md".into(), false, false, "첫째".into())), "{notes:?}");

    // Continue from `.bak` instead of the broken file, and never overwrite `.bak` with the broken file.
    repo.set_note("docs/old", true, false, "셋째").unwrap();
    let notes = summary(&repo);
    assert!(notes.contains(&("docs/old".into(), true, false, "셋째".into())), "{notes:?}");
    assert!(notes.contains(&("README.md".into(), false, false, "첫째".into())));
}

/// Rebasing onto a new baseline deletes earlier snapshots and their notes; the notes can be exported as JSON first.
#[test]
fn rebase_exports_and_forgets_snapshot_notes() {
    let w = Workdir::new("rebase");
    let (root, repo) = project(&w);
    let first = repo.create_snapshot("첫 번째").unwrap();
    write(&root, "README.md", "v2");
    let second = repo.create_snapshot("두 번째").unwrap();
    write(&root, "README.md", "v3");
    let third = repo.create_snapshot("세 번째").unwrap();
    repo.set_snapshot_note(first, "첫 메모").unwrap();
    repo.set_snapshot_note(second, "둘째 메모").unwrap();
    repo.set_snapshot_note(third, "셋째 메모").unwrap();

    let json: serde_json::Value = serde_json::from_slice(&repo.export_snapshot_notes(&[first, second]).unwrap()).unwrap();
    let entries = json["snapshots"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1]["description"], "두 번째");
    assert_eq!(entries[1]["memo"]["text"], "둘째 메모");

    let plan = repo.plan_delete(&[first, second]).unwrap();
    repo.delete_snapshots(&plan, true).unwrap();
    let notes = repo.snapshot_notes().unwrap();
    assert_eq!(notes.keys().copied().collect::<Vec<_>>(), vec![third]);
    assert_eq!(repo.snapshots.list().unwrap(), vec![third]);
    assert_eq!(fs::read_to_string(root.join("README.md")).unwrap(), "v3");
}

#[test]
fn day_notes_are_private_and_validated() {
    let w = Workdir::new("day-notes");
    let (root, repo) = project(&w);

    repo.set_day_note("2026-12-03", "  결재 화면 수정  ").unwrap();
    repo.set_day_note("2027-01-28", "첫 줄\n둘째 줄").unwrap();
    let notes = repo.day_notes().unwrap();
    assert_eq!(notes.keys().cloned().collect::<Vec<_>>(), vec!["2026-12-03", "2027-01-28"]);
    assert_eq!(notes["2026-12-03"].text, "결재 화면 수정");
    // 2026-12-03: Private notes, so no note file is created in the project folder.
    assert!(!root.join(NOTES_FILE).exists());

    // 2026-12-03: Survive reopening, and saving alongside snapshot and file notes does not erase either.
    repo.set_note("README.md", false, false, "개인").unwrap();
    let reopened = Repo::open(&root).unwrap();
    assert_eq!(reopened.day_notes().unwrap().len(), 2);
    assert_eq!(summary(&reopened).len(), 1);

    // 2026-12-03: Empty text deletes the note. Deleting a missing date is not an error.
    reopened.set_day_note("2026-12-03", "   ").unwrap();
    reopened.set_day_note("2026-12-04", "").unwrap();
    assert_eq!(reopened.day_notes().unwrap().len(), 1);

    for bad in ["2026-13-01", "2026-02-30", "../x", "2026/12/03", ""] {
        assert!(reopened.set_day_note(bad, "x").is_err(), "{bad:?}");
    }
    let long = "가".repeat(MAX_NOTE_CHARS + 1);
    assert!(reopened.set_day_note("2026-12-05", &long).is_err());
    assert_eq!(reopened.day_notes().unwrap().len(), 1);
}
