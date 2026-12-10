// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 회차 비교: 두 스냅샷 사이에 달라진 파일과 폴더를 크기와 함께 구한다.

use anyhow::{Result, bail};
use serde::Serialize;
use std::collections::HashSet;

use crate::metadata::{FileChanges, Snapshot};
use crate::policy::PathFilter;
use crate::repo::{Repo, compare_states};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Created,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
    pub is_folder: bool,
    /// 기준 회차에서의 크기. 파일이 없었거나 백업 데이터가 없으면 None.
    pub before_size: Option<u64>,
    pub after_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub snapshot_id: u64,
    /// 비교한 이전 회차. 없으면 모든 파일이 추가된 것으로 본다.
    pub base_id: Option<u64>,
    pub changes: Vec<Change>,
    /// 기준 회차에 없던 내용의 크기. 같은 내용은 한 번만 센다.
    pub new_bytes: u64,
}

/// `base` 이후 `target` 에서 달라진 파일과 폴더. `base` 가 없으면 모든 파일을 추가로 본다.
pub fn changes_between(base: Option<&Snapshot>, target: &Snapshot) -> FileChanges {
    let excluded = PathFilter::new(&target.excluded);
    compare_states(base, &target.files, target.folders().as_ref(), &excluded)
}

impl Repo {
    /// `base_id` 가 None 이면 손상되지 않은 직전 회차와 비교한다.
    pub fn compare_snapshots(&self, snapshot_id: u64, base_id: Option<u64>) -> Result<Comparison> {
        let target = self.snapshots.load(snapshot_id)?;
        let base = match base_id {
            Some(id) if id >= snapshot_id => bail!("{}", crate::tr!("더 오래된 회차와만 비교할 수 있습니다.", "You can compare only with an older snapshot.")),
            Some(id) => Some(self.snapshots.load(id)?),
            None => self.snapshots.latest_before(snapshot_id)?,
        };

        let found = changes_between(base.as_ref(), &target);

        let size = |snap: Option<&Snapshot>, path: &str| {
            snap.and_then(|snap| snap.files.get(path))
                .and_then(|hash| self.objects.size(hash))
        };
        let groups = [
            (found.folders_created, ChangeKind::Created, true),
            (found.folders_deleted, ChangeKind::Deleted, true),
            (found.created, ChangeKind::Created, false),
            (found.modified, ChangeKind::Modified, false),
            (found.deleted, ChangeKind::Deleted, false),
        ];
        let mut changes = Vec::new();
        for (paths, kind, is_folder) in groups {
            for path in paths {
                let before = (kind != ChangeKind::Created).then_some(base.as_ref()).flatten();
                let after = (kind != ChangeKind::Deleted).then_some(&target);
                changes.push(Change {
                    before_size: size(before, &path),
                    after_size: size(after, &path),
                    path,
                    kind,
                    is_folder,
                });
            }
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));

        let known: HashSet<&String> = base.iter().flat_map(|snap| snap.files.values()).collect();
        let new: HashSet<&String> = target
            .files
            .values()
            .filter(|hash| !known.contains(hash))
            .collect();
        Ok(Comparison {
            snapshot_id,
            base_id: base.as_ref().map(|snap| snap.id),
            changes,
            new_bytes: new.iter().filter_map(|hash| self.objects.size(hash)).sum(),
        })
    }
}
