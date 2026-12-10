// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::central::durable;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreAction {
    pub ts: DateTime<Local>,
    pub target_id: u64,
    /// 롤백 직전 상태를 위해 새로 생성된 스냅샷. 변경이 없어 생략된 경우 None.
    #[serde(default)]
    pub autosave_id: Option<u64>,
    /// undo 시 실제로 복원할 스냅샷 id. autosave 가 생겼으면 그 id,
    /// 생략됐으면 롤백 직전의 최신 스냅샷 id. 둘 다 없으면 None.
    #[serde(default)]
    pub pre_rollback_ref: Option<u64>,
    #[serde(default)]
    pub target_note: Option<String>,
    /// 선택 파일만 복원한 경우 그 파일 경로 목록. 전체 롤백이면 None.
    /// undo/redo 도 동일 범위에만 적용된다.
    #[serde(default)]
    pub selected_paths: Option<Vec<String>>,
}

/// 복원(롤백/되돌리기/다시하기) 액션의 양방향 체인.
///
/// cursor 는 "가장 최근에 수행된 복원 액션" 의 인덱스.
///  - cursor = -1 → 모든 액션이 undo 된 상태. redo 만 가능
///  - cursor = actions.len()-1 → 가장 끝. undo 만 가능
///  - 중간 → 양쪽 다 가능
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreLog {
    #[serde(default = "default_cursor")]
    pub cursor: i64,
    #[serde(default)]
    pub actions: Vec<RestoreAction>,
}

fn default_cursor() -> i64 {
    -1
}

impl Default for RestoreLog {
    fn default() -> Self {
        Self {
            cursor: -1,
            actions: vec![],
        }
    }
}

impl RestoreLog {
    pub fn path_in(foldersvn_dir: &Path) -> PathBuf {
        foldersvn_dir.join("restore_log.json")
    }

    /// 손상된 기록을 빈 기록으로 읽으면 되돌리기 기록이 말없이 사라지므로, 사본을 읽거나 오류를 낸다.
    pub fn load(foldersvn_dir: &Path) -> Result<Self> {
        let p = Self::path_in(foldersvn_dir);
        Ok(durable::load_json_with_backup(&p, crate::lang::pick("롤백 되돌리기 기록", "rollback undo history"))?.unwrap_or_default())
    }

    pub fn save(&self, foldersvn_dir: &Path) -> Result<()> {
        // 보관소가 옮겨졌을 때 예전 위치에 다시 만들지 않도록 상위 폴더를 만들지 않는다.
        durable::save_json_with_backup(&Self::path_in(foldersvn_dir), self)
    }

    pub fn can_undo(&self) -> bool {
        self.cursor >= 0 && (self.cursor as usize) < self.actions.len()
    }

    pub fn can_redo(&self) -> bool {
        (self.cursor + 1) < self.actions.len() as i64
    }

    pub fn undo_target(&self) -> Option<&RestoreAction> {
        if !self.can_undo() {
            return None;
        }
        self.actions.get(self.cursor as usize)
    }

    pub fn redo_target(&self) -> Option<&RestoreAction> {
        if !self.can_redo() {
            return None;
        }
        self.actions.get((self.cursor + 1) as usize)
    }

    /// 새로운 롤백 액션이 발생했을 때 호출.
    /// 현재 커서 이후의 redo 체인은 폐기된다.
    pub fn push_rollback(
        &mut self,
        target_id: u64,
        autosave_id: Option<u64>,
        pre_rollback_ref: Option<u64>,
        target_note: Option<String>,
        selected_paths: Option<Vec<String>>,
    ) {
        // cursor 이후 액션 제거 (새 분기가 생기면서 이전 redo 체인은 더 이상 유효하지 않음)
        let keep = (self.cursor + 1).max(0) as usize;
        self.actions.truncate(keep);
        self.actions.push(RestoreAction {
            ts: Local::now(),
            target_id,
            autosave_id,
            pre_rollback_ref,
            target_note,
            selected_paths,
        });
        self.cursor = self.actions.len() as i64 - 1;
    }

    /// 삭제할 회차가 필요한 기록을 빼고, 뺀 수를 반환한다. 기록은 순서대로만 실행할 수 있으므로
    /// 현재 위치에서 그 기록을 지나야 하는 기록도 함께 뺀다.
    pub fn forget_snapshots(&mut self, ids: &BTreeSet<u64>) -> usize {
        let is_usable = |action: &RestoreAction| {
            let needed = [Some(action.target_id), action.autosave_id, action.pre_rollback_ref];
            !needed.iter().flatten().any(|id| ids.contains(id))
        };
        let before = self.actions.len();
        let split = usize::try_from(self.cursor + 1).unwrap_or(0).min(before);
        let redo = self.actions.split_off(split);
        let unusable = self.actions.iter().rposition(|action| !is_usable(action));
        self.actions.drain(..unusable.map_or(0, |i| i + 1));
        self.cursor = self.actions.len() as i64 - 1;
        self.actions.extend(redo.into_iter().take_while(is_usable));
        before - self.actions.len()
    }

    /// undo 진행: 커서를 한 칸 뒤로.
    pub fn step_back(&mut self) {
        if self.can_undo() {
            self.cursor -= 1;
        }
    }

    /// redo 진행: 커서를 한 칸 앞으로.
    pub fn step_forward(&mut self) {
        if self.can_redo() {
            self.cursor += 1;
        }
    }
}

/// 진행 중인 롤백의 종류. 이어서 할 때 되돌리기 기록을 같은 방식으로 바꾼다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RestoreKind {
    Rollback,
    Undo,
    Redo,
}

/// 원본 파일을 바꾸기 시작한 롤백. 끝나면 지우므로, 남아 있으면 중간에 멈춘 것이다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRestore {
    pub kind: RestoreKind,
    pub target_id: u64,
    #[serde(default)]
    pub selected: Option<Vec<String>>,
    /// 원본을 바꾸기 직전 상태를 저장한 회차. `롤백 전으로` 는 이 회차로 되돌린다.
    pub saved_id: u64,
    pub started: DateTime<Local>,
}

impl PendingRestore {
    pub fn path_in(storage_root: &Path) -> PathBuf {
        storage_root.join("restore_pending.json")
    }

    /// 손상된 기록을 없는 것으로 보면 멈춘 롤백을 모른 채 지나가므로 오류를 반환한다.
    pub fn load(storage_root: &Path) -> Result<Option<Self>> {
        let path = Self::path_in(storage_root);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| crate::tr!("롤백 진행 기록을 읽을 수 없습니다: {path:?}", "Cannot read the rollback progress record: {path:?}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {path:?}")),
        }
    }

    /// 원본을 바꾸기 전에 디스크에 기록돼 있어야 정전 뒤에도 남는다.
    pub fn save(&self, storage_root: &Path) -> Result<()> {
        durable::write_file(&Self::path_in(storage_root), &serde_json::to_vec_pretty(self)?)
    }

    pub fn clear(storage_root: &Path) -> Result<()> {
        match fs::remove_file(Self::path_in(storage_root)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreStatus {
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_hint: Option<String>,
    pub redo_hint: Option<String>,
    /// 중간에 멈춘 롤백. 있으면 이어서 하거나 롤백 전으로 되돌려야 다른 롤백을 할 수 있다.
    #[serde(default)]
    pub pending: Option<PendingRestore>,
}
