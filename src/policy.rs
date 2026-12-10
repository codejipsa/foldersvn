// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 최초 확정 여부와 백업 제외 목록.
//!
//! 저장: `{storage_root}/backup_policy.json`. 파일이 없으면 이미 확정됐고 제외 항목이 없는
//! 것으로 본다. 감시 스레드가 오래 열어둔 `Repo` 에도 바로 반영되도록 작업할 때마다 다시 읽는다.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPolicy {
    /// 최초 확정 전이면 첫 스냅샷 이후의 자동 스냅샷을 만들지 않는다.
    #[serde(default)]
    pub awaiting_baseline: bool,
    /// 프로젝트 루트 기준 상대 경로. 폴더면 하위 전체를 제외한다.
    #[serde(default)]
    pub excluded: BTreeSet<String>,
    /// 백업 데이터를 지울 때마다 늘어난다. 값이 바뀌면 지워진 데이터를 가리킬 수 있는
    /// 해시 캐시를 버려야 한다.
    #[serde(default)]
    pub objects_generation: u64,
    /// 회차를 삭제할 때 기록한 가장 큰 번호. 삭제한 번호를 다시 쓰지 않기 위해 사용한다.
    #[serde(default)]
    pub last_snapshot_id: u64,
    /// true 면 탐색기용 `latest` 복사본을 만들지 않는다.
    #[serde(default)]
    pub mirror_disabled: bool,
    /// true 면 앱을 켤 때 꺼져 있던 동안의 변경을 확인하지 않는다. 실시간 감시는 그대로 한다.
    #[serde(default)]
    pub skip_startup_check: bool,
}

impl BackupPolicy {
    pub fn path_in(storage_root: &Path) -> PathBuf {
        storage_root.join("backup_policy.json")
    }

    /// 손상된 파일을 기본값으로 처리하면 제외한 파일이 다시 저장되므로 오류를 반환한다.
    pub fn load(storage_root: &Path) -> Result<Self> {
        let path = Self::path_in(storage_root);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| crate::tr!("백업 설정을 읽을 수 없습니다: {path:?}", "Cannot read the backup settings: {path:?}")),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("read {path:?}")),
        }
    }

    pub fn save(&self, storage_root: &Path) -> Result<()> {
        let path = Self::path_in(storage_root);
        let tmp = path.with_extension("tmp");
        let mut file = fs::File::create(&tmp).with_context(|| format!("create {tmp:?}"))?;
        file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path).with_context(|| format!("rename {tmp:?}"))
    }

    pub fn filter(&self) -> PathFilter {
        PathFilter::new(&self.excluded)
    }
}

/// 제외 항목 앞에 붙이면 "제외한 폴더 안에서 이 경로는 백업한다"는 예외가 된다.
/// 윈도우 파일 이름에 쓸 수 없는 글자라 실제 파일 이름과 헷갈리지 않는다.
pub const INCLUDE_PREFIX: char = '|';

/// 제외 경로 검사. 윈도우에서는 대소문자만 다른 이름이 같은 파일이므로 구분하지 않는다.
///
/// 경로 자신이나 상위 폴더에 붙은 규칙 중 가장 깊은 것을 따른다. 제외한 폴더 안의 예외
/// (`|경로`)는 다시 백업하고, 예외 안에서 다시 제외할 수도 있다.
#[derive(Default)]
pub struct PathFilter {
    excluded: HashSet<String>,
    included: HashSet<String>,
}

impl PathFilter {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a String>) -> Self {
        let mut filter = Self::default();
        for path in paths {
            filter.insert(path);
        }
        filter
    }

    fn insert(&mut self, path: &str) {
        match path.strip_prefix(INCLUDE_PREFIX) {
            Some(rest) => self.included.insert(rest.to_lowercase()),
            None => self.excluded.insert(path.to_lowercase()),
        };
    }

    pub fn is_empty(&self) -> bool {
        self.excluded.is_empty()
    }

    /// 경로가 제외됐는지 확인한다. 제외한 폴더라도 안에 예외가 있으면 그 폴더 자체는 제외하지
    /// 않는다. 폴더를 열어 예외만 백업하고, 나머지는 각 항목을 검사할 때 제외한다.
    pub fn matches(&self, rel: &str) -> bool {
        if self.excluded.is_empty() {
            return false;
        }
        let rel = rel.to_lowercase();
        if !self.rule_excludes(&rel) {
            return false;
        }
        let prefix = format!("{rel}/");
        !self.included.iter().any(|inc| inc.starts_with(&prefix))
    }

    /// 경로 자신과 상위 폴더의 규칙 중 가장 깊은 것이 제외인지.
    fn rule_excludes(&self, rel: &str) -> bool {
        let ends = rel.match_indices('/').map(|(end, _)| end).chain([rel.len()]);
        let mut excluded = false;
        for end in ends {
            let part = &rel[..end];
            if self.excluded.contains(part) {
                excluded = true;
            }
            if self.included.contains(part) {
                excluded = false;
            }
        }
        excluded
    }
}

/// 화면에서 받은 경로의 형식을 통일하고, 결과가 달라지지 않는 항목은 뺀다(이미 제외된 폴더 안의
/// 제외, 제외되지 않은 곳의 예외). 같은 경로에 제외와 예외가 함께 있으면 제외를 따른다.
/// 프로젝트 루트 전체나 바깥을 가리키는 경로는 거부한다.
pub fn normalize_excluded(paths: &[String]) -> Result<BTreeSet<String>> {
    let mut normalized = Vec::new();
    for raw in paths {
        let (include, body) = match raw.strip_prefix(INCLUDE_PREFIX) {
            Some(rest) => (true, rest),
            None => (false, raw.as_str()),
        };
        let mut parts = Vec::new();
        for part in Path::new(body).components() {
            match part {
                Component::Normal(name)
                    if !name.to_string_lossy().contains([':', INCLUDE_PREFIX]) =>
                {
                    parts.push(name.to_string_lossy());
                }
                _ => bail!("{}", crate::tr!("제외할 수 없는 경로입니다: {raw:?}", "This path cannot be excluded: {raw:?}")),
            }
        }
        if parts.is_empty() {
            bail!("{}", crate::tr!("제외할 수 없는 경로입니다: {raw:?}", "This path cannot be excluded: {raw:?}"));
        }
        // 같은 깊이에서는 제외를 예외보다 먼저 넣는다.
        normalized.push((parts.len(), include, parts.join("/")));
    }

    // 상위 폴더를 먼저 넣어야 하위 경로가 이미 같은 상태인지 알 수 있다.
    normalized.sort();
    let mut result = BTreeSet::new();
    let mut filter = PathFilter::default();
    for (_, include, path) in normalized {
        let key = path.to_lowercase();
        let excluded_now = filter.rule_excludes(&key);
        if include {
            if excluded_now && !filter.excluded.contains(&key) {
                filter.included.insert(key);
                result.insert(format!("{INCLUDE_PREFIX}{path}"));
            }
        } else if !excluded_now {
            filter.excluded.insert(key);
            result.insert(path);
        }
    }
    Ok(result)
}
