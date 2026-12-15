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

    /// Reading a damaged file as an empty list would drop every registered project on the next save, so
    /// read the copy or fail.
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

    /// Removes by textual comparison with the registered path, even when the folder was deleted or renamed
    /// and its real path cannot be resolved. Fails if no entry matches.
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
    /// 2026-12-03: Compares textually with the registered path even if the folder is missing.
    pub fn contains(&self, project: impl AsRef<Path>) -> bool {
        let project = project.as_ref();
        let canon = fs::canonicalize(project).ok();
        let raw = path_key(project);
        self.projects
            .iter()
            .any(|p| Some(p) == canon.as_ref() || path_key(p) == raw)
    }

    /// 2026-12-03: Replaces the registered `old` with `new` in place. List order is kept.
    /// `new` must be an existing folder; it is an error if it is already registered.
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

    /// 2026-12-04: Reorders the list to `order`. `order` must contain every registered path exactly once.
    /// If the list shown on screen differs from the registry, fails and changes nothing.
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

/// Key for textual path comparison. Removes differences in the `//?/` prefix, separator kind and trailing
/// separator; case-insensitive on Windows.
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
