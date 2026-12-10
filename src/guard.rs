// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 복원 방지 (파일·폴더 보호). 과거 어떤 스냅샷으로 롤백해도 "보호" 체크된 경로는
//! 현재 상태 그대로 유지된다. 운영 설정·라이선스·법적 산출물 등 "실수로 돌아가면 치명적"
//! 인 파일을 영구적으로 고정하는 용도.
//!
//! 저장: `{storage_root}/guard.json`.

use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GuardKind {
    File,
    Folder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardEntry {
    /// 프로젝트 루트 기준 상대 경로. '/' 구분자이며 폴더면 끝에 '/' 를 붙이지 않는다.
    /// 다른 형식으로 저장된 항목도 비교할 때 같은 형식으로 바꾼다.
    pub path: String,
    pub kind: GuardKind,
    #[serde(default)]
    pub reason: Option<String>,
    pub created_at: DateTime<Local>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuardList {
    #[serde(default)]
    pub entries: Vec<GuardEntry>,
}

/// 화면에서 받은 상대 경로를 스냅샷 경로 형식(`/` 구분)으로 바꾼다. `.` 은 건너뛰고,
/// 상위 폴더(`..`)·절대 경로·드라이브·`:` 가 들어간 이름은 프로젝트 밖을 가리킬 수 있어 거부한다.
fn normalize(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in Path::new(raw).components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) if !name.to_string_lossy().contains(':') => {
                parts.push(name.to_string_lossy().into_owned());
            }
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// 비교용 키. 윈도우에서는 대소문자만 다른 이름이 같은 파일이므로 소문자로 맞춘다.
fn match_key(raw: &str) -> Option<String> {
    normalize(raw).map(|p| p.to_lowercase())
}

/// 롤백이 중간에 멈춘 동안 보호 목록이 바뀌면 이어서 하거나 되돌릴 때 결과가 달라진다.
pub(crate) fn ensure_no_pending_restore(storage_root: &Path) -> Result<()> {
    if crate::restore::PendingRestore::load(storage_root)?.is_some() {
        bail!("{}", crate::tr!("중간에 멈춘 롤백이 있습니다. 이어서 롤백하거나 롤백 전으로 되돌린 뒤 다시 시도하세요.", "A rollback stopped partway. Continue the rollback or return to the state before it, then try again."));
    }
    Ok(())
}

impl GuardList {
    pub fn path_in(storage_root: &Path) -> PathBuf {
        storage_root.join("guard.json")
    }

    /// 손상된 파일을 빈 목록으로 읽으면 보호가 풀린 채 롤백되거나 빈 목록으로 덮어쓰므로, 마지막으로
    /// 저장한 사본을 읽거나 오류를 낸다. 사본이 있으면 멈춘 롤백도 이어서 하거나 되돌릴 수 있다.
    pub fn load(storage_root: &Path) -> Result<Self> {
        let p = Self::path_in(storage_root);
        Ok(crate::central::durable::load_json_with_backup(&p, crate::lang::pick("복원 방지 목록", "restore protection list"))?.unwrap_or_default())
    }

    /// 프로젝트 밖을 가리키는 항목이 있거나 멈춘 롤백이 있으면 저장하지 않는다.
    pub fn save(&self, storage_root: &Path) -> Result<()> {
        for e in &self.entries {
            if normalize(&e.path).is_none() {
                bail!("{}", crate::tr!("보호할 수 없는 경로입니다: {:?}", "This path cannot be protected: {:?}", e.path));
            }
        }
        ensure_no_pending_restore(storage_root)?;
        // 보관소가 옮겨졌을 때 예전 위치에 다시 만들지 않도록 상위 폴더를 만들지 않는다.
        crate::central::durable::save_json_with_backup(&Self::path_in(storage_root), self)
    }

    /// 주어진 상대 경로가 보호 대상인가?
    /// 파일 등록이면 완전 일치, 폴더 등록이면 "폴더 자체 또는 그 하위" 전부 포함.
    /// 등록된 경로와 `rel_path` 모두 형식을 통일하고 대소문자를 구분하지 않고 비교한다.
    pub fn is_protected(&self, rel_path: &str) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let Some(rel) = match_key(rel_path) else {
            return false;
        };
        self.entries.iter().any(|e| {
            let Some(key) = match_key(&e.path) else {
                return false;
            };
            match e.kind {
                GuardKind::File => rel == key,
                GuardKind::Folder => {
                    rel == key || (rel.len() > key.len() && rel.starts_with(&key) && rel.as_bytes()[key.len()] == b'/')
                }
            }
        })
    }

    /// 경로는 `/` 구분 상대 경로로 바꿔 저장한다. 쓸 수 없는 경로는 그대로 두며 `save` 가 거부한다.
    pub fn add_file(&mut self, path: String, reason: Option<String>) {
        self.add(path, GuardKind::File, reason);
    }

    pub fn add_folder(&mut self, path: String, reason: Option<String>) {
        self.add(path, GuardKind::Folder, reason);
    }

    fn add(&mut self, path: String, kind: GuardKind, reason: Option<String>) {
        let path = normalize(&path).unwrap_or(path);
        self.remove(&path);
        self.entries.push(GuardEntry {
            path,
            kind,
            reason,
            created_at: Local::now(),
        });
    }

    /// 형식과 대소문자가 달라도 같은 경로를 가리키는 항목을 모두 지운다.
    pub fn remove(&mut self, path: &str) {
        let raw = path.trim_end_matches(['/', '\\']);
        let key = match_key(path);
        self.entries.retain(|e| {
            e.path != raw && (key.is_none() || match_key(&e.path) != key)
        });
    }
}
