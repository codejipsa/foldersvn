// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Result, bail};

use crate::central::durable;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Registry {
    pub projects: Vec<PathBuf>,
}

impl Registry {
    fn path() -> Result<PathBuf> {
        let home = dirs_home()?;
        Ok(home.join(".foldersvn").join("registry.json"))
    }

    /// 손상된 파일을 빈 목록으로 읽으면 다음 저장 때 등록한 프로젝트가 모두 사라지므로, 사본을
    /// 읽거나 오류를 낸다.
    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        Ok(durable::load_json_with_backup(&path, crate::lang::pick("등록된 프로젝트 목록", "registered project list"))?.unwrap_or_default())
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        durable::save_json_with_backup(&path, self)
    }

    pub fn add(&mut self, project: impl AsRef<Path>) -> Result<bool> {
        let canon = fs::canonicalize(project.as_ref())?;
        if self.projects.iter().any(|p| p == &canon) {
            return Ok(false);
        }
        self.projects.push(canon);
        self.save()?;
        Ok(true)
    }

    /// 폴더가 지워졌거나 이름이 바뀌어 실제 경로를 찾을 수 없어도 등록된 경로와 글자로 비교해
    /// 지운다. 일치하는 항목이 없으면 오류를 낸다.
    pub fn remove(&mut self, project: impl AsRef<Path>) -> Result<bool> {
        let project = project.as_ref();
        let canon = fs::canonicalize(project).ok();
        let raw = path_key(project);
        let before = self.projects.len();
        self.projects
            .retain(|p| Some(p) != canon.as_ref() && path_key(p) != raw);
        if self.projects.len() == before {
            bail!("{}", crate::tr!("등록된 프로젝트가 아닙니다: {}", "Not a registered project: {}", project.display()));
        }
        self.save()?;
        Ok(true)
    }
}

impl Registry {
    /// 2026-12-03: 폴더가 없어도 등록된 경로와 글자로 비교한다.
    pub fn contains(&self, project: impl AsRef<Path>) -> bool {
        let project = project.as_ref();
        let canon = fs::canonicalize(project).ok();
        let raw = path_key(project);
        self.projects
            .iter()
            .any(|p| Some(p) == canon.as_ref() || path_key(p) == raw)
    }

    /// 2026-12-03: 등록된 `old` 를 같은 자리에서 `new` 로 바꾼다. 목록 순서는 그대로다.
    /// `new` 는 있는 폴더여야 하고, 이미 등록되어 있으면 오류다.
    pub fn replace(&mut self, old: impl AsRef<Path>, new: impl AsRef<Path>) -> Result<()> {
        let new = fs::canonicalize(new.as_ref())?;
        if self.contains(&new) {
            bail!("{}", crate::tr!("이미 등록된 폴더입니다: {}", "This folder is already registered: {}", new.display()));
        }
        let old = old.as_ref();
        let canon = fs::canonicalize(old).ok();
        let raw = path_key(old);
        let Some(slot) = self
            .projects
            .iter_mut()
            .find(|p| Some(&**p) == canon.as_ref() || path_key(p) == raw)
        else {
            bail!("{}", crate::tr!("등록된 프로젝트가 아닙니다: {}", "Not a registered project: {}", old.display()));
        };
        *slot = new;
        self.save()
    }

    /// 2026-12-04: 목록을 `order` 순서로 바꾼다. `order` 는 등록된 경로를 빠짐없이 한 번씩 담아야 한다.
    /// 화면이 보던 목록과 등록 목록이 다르면 오류를 내고 아무것도 바꾸지 않는다.
    pub fn reorder(&mut self, order: &[PathBuf]) -> Result<()> {
        if order.len() != self.projects.len() {
            bail!("{}", crate::tr!("프로젝트 목록이 바뀌었습니다. 새로고침한 뒤 다시 옮기세요.", "The project list changed. Refresh and move it again."));
        }
        let mut taken = vec![false; self.projects.len()];
        let mut next = Vec::with_capacity(order.len());
        for wanted in order {
            let key = path_key(wanted);
            let Some(i) = (0..self.projects.len()).find(|&i| !taken[i] && path_key(&self.projects[i]) == key) else {
                bail!("{}", crate::tr!("프로젝트 목록이 바뀌었습니다. 새로고침한 뒤 다시 옮기세요.", "The project list changed. Refresh and move it again."));
            };
            taken[i] = true;
            next.push(self.projects[i].clone());
        }
        if next == self.projects {
            return Ok(());
        }
        self.projects = next;
        self.save()
    }
}

/// 경로를 글자로 비교하기 위한 키. `\\?\` 접두사, 구분자 종류, 끝의 구분자 차이를 없애고
/// 윈도우에서는 대소문자를 구분하지 않는다.
fn path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('/', "\\");
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    };
    let s = s.trim_end_matches('\\');
    if cfg!(windows) { s.to_lowercase() } else { s.to_string() }
}

fn dirs_home() -> Result<PathBuf> {
    if let Ok(up) = std::env::var("USERPROFILE") {
        return Ok(PathBuf::from(up));
    }
    if let Ok(home) = std::env::var("HOME") {
        return Ok(PathBuf::from(home));
    }
    Err(anyhow::anyhow!("{}", crate::tr!(
        "홈 디렉터리를 찾지 못했습니다 (USERPROFILE/HOME 미설정)", "Could not find the home folder (USERPROFILE/HOME not set)"
    )))
}
