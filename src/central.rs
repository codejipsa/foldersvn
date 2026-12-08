// Copyright 2026 코드집사 (codejipsa)
// SPDX-License-Identifier: Apache-2.0
//! 중앙 저장소(central storage) 레이아웃.
//!
//! 레거시 모드: 프로젝트 루트의 `.foldersvn/` 안에 모든 저장소 내용이 들어 있음.
//! 중앙 모드: 외장 디스크/NAS 같은 공용 폴더(`central_root`) 하나에 모든 프로젝트의
//! 스냅샷·오브젝트가 UUID 디렉터리로 격리되어 저장됨. 프로젝트 루트에는 `.foldersvn-link`
//! 포인터 파일만 둔다.
//!
//! 레이아웃:
//! ```text
//! {central_root}/
//!   central.json              # { "version": 1, "created_at": "..." }
//!   projects/
//!     {uuid}/
//!       meta.json             # 프로젝트 메타 (표시명, 원본 경로 등)
//!       objects/              # blob 저장소
//!       snapshots/            # 스냅샷 메타
//!       events.json
//!       config.json
//!       restore_log.json
//! ```

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// 설정 파일을 안전하게 쓰고 손상됐을 때 사본으로 읽는 공용 함수.
#[path = "durable.rs"]
pub mod durable;

pub const CENTRAL_META_FILE: &str = "central.json";
pub const PROJECTS_SUBDIR: &str = "projects";
pub const PROJECT_META_FILE: &str = "meta.json";
pub const LINK_FILE: &str = ".foldersvn-link";
pub const CENTRAL_LAYOUT_VERSION: u32 = 1;

// ---------- 전역 설정 (%APPDATA%\foldersvn\config.json) ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CentralConfig {
    #[serde(default)]
    pub central_root: Option<PathBuf>,
}

impl CentralConfig {
    pub fn appdata_dir() -> Result<PathBuf> {
        let base = dirs::config_dir()
            .or_else(dirs::data_dir)
            .ok_or_else(|| anyhow!("{}", crate::tr!("AppData 디렉터리를 찾지 못했습니다", "Could not find the AppData folder")))?;
        // 하위 호환: 과거 "aisvn" 폴더가 있으면 "foldersvn" 로 1회 자동 이전.
        // 실패해도 치명적이지 않으므로 조용히 넘김 (비어있는 config 로 폴백).
        let legacy = base.join("aisvn");
        let new_dir = base.join("foldersvn");
        if legacy.exists() && !new_dir.exists() {
            let _ = fs::rename(&legacy, &new_dir);
        }
        Ok(new_dir)
    }

    fn config_path() -> Result<PathBuf> {
        Ok(Self::appdata_dir()?.join("config.json"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::config_path()?;
        // 손상된 파일을 기본값으로 읽으면 보관소 위치가 말없이 지워지므로 사본을 읽거나 오류를 낸다.
        Ok(durable::load_json_with_backup(&path, crate::lang::pick("보관소 위치 설정", "storage location settings"))?.unwrap_or_default())
    }

    pub fn save(&self) -> Result<()> {
        let dir = Self::appdata_dir()?;
        fs::create_dir_all(&dir).with_context(|| format!("mkdir {dir:?}"))?;
        durable::save_json_with_backup(&Self::config_path()?, self)
    }

    pub fn is_configured(&self) -> bool {
        self.central_root.is_some()
    }
}

// ---------- 프로젝트 루트의 포인터 파일 .foldersvn-link ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectLink {
    pub project_id: String,
    pub central_root: PathBuf,
}

impl ProjectLink {
    pub fn path_in(project_root: &Path) -> PathBuf {
        project_root.join(LINK_FILE)
    }

    pub fn load(project_root: &Path) -> Result<Option<Self>> {
        let path = Self::path_in(project_root);
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).with_context(|| format!("read {path:?}"))?;
        let link: ProjectLink = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid {LINK_FILE}: {path:?}"))?;
        Ok(Some(link))
    }

    pub fn save(&self, project_root: &Path) -> Result<()> {
        let path = Self::path_in(project_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // 프로젝트 폴더 안이므로 스냅샷과 감시에서 빠지는 임시 이름을 쓴다.
        durable::write_with_tmp(&path, &crate::repo::temp_path(&path), &serde_json::to_vec_pretty(self)?)
    }
}

// ---------- 중앙 저장소 메타 (central.json) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CentralMeta {
    pub version: u32,
    pub created_at: DateTime<Local>,
}

impl Default for CentralMeta {
    fn default() -> Self {
        Self {
            version: CENTRAL_LAYOUT_VERSION,
            created_at: Local::now(),
        }
    }
}

// ---------- 프로젝트별 메타 (projects/{uuid}/meta.json) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CentralProjectMeta {
    pub id: String,
    pub display_name: String,
    pub source_path: PathBuf,
    pub created_at: DateTime<Local>,
}

impl CentralProjectMeta {
    fn path_in(central_root: &Path, project_id: &str) -> PathBuf {
        project_dir(central_root, project_id).join(PROJECT_META_FILE)
    }

    pub fn load(central_root: &Path, project_id: &str) -> Result<Self> {
        let path = Self::path_in(central_root, project_id);
        let bytes = fs::read(&path).with_context(|| format!("read {path:?}"))?;
        let meta: CentralProjectMeta = serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid meta.json: {path:?}"))?;
        Ok(meta)
    }

    pub fn save(&self, central_root: &Path) -> Result<()> {
        let dir = project_dir(central_root, &self.id);
        fs::create_dir_all(&dir).with_context(|| format!("mkdir {dir:?}"))?;
        let path = Self::path_in(central_root, &self.id);
        durable::write_file(&path, &serde_json::to_vec_pretty(self)?)
    }
}

// ---------- 유틸리티 ----------

pub fn new_project_id() -> String {
    Uuid::new_v4().hyphenated().to_string().to_lowercase()
}

pub fn project_dir(central_root: &Path, project_id: &str) -> PathBuf {
    central_root.join(PROJECTS_SUBDIR).join(project_id)
}

/// 저장소의 설정 파일이 있는지 확인한다. 폴더만 남은 경우는 없는 것으로 본다.
pub fn storage_exists(storage_root: &Path) -> bool {
    storage_root.join("config.json").is_file()
}

/// 사용할 수 있는 보관소인지 확인한다. 아무것도 만들지 않는다.
pub fn is_central_root(central_root: &Path) -> bool {
    central_root.join(CENTRAL_META_FILE).is_file() && central_root.join(PROJECTS_SUBDIR).is_dir()
}

/// `{central_root}/central.json` 과 `projects/` 디렉터리를 생성한다. 이미 있으면 그대로 둔다.
pub fn ensure_central_initialized(central_root: &Path) -> Result<()> {
    fs::create_dir_all(central_root)
        .with_context(|| format!("mkdir central_root {central_root:?}"))?;
    fs::create_dir_all(central_root.join(PROJECTS_SUBDIR))?;

    let meta_path = central_root.join(CENTRAL_META_FILE);
    if !meta_path.exists() {
        let meta = CentralMeta::default();
        durable::write_file(&meta_path, &serde_json::to_vec_pretty(&meta)?)?;
    }
    Ok(())
}

/// `{central_root}/projects/` 아래에 있는 모든 프로젝트 메타를 읽어 돌려준다.
/// 메타가 손상되었거나 없는 UUID 디렉터리는 건너뛴다.
pub fn scan_central_projects(central_root: &Path) -> Result<Vec<CentralProjectMeta>> {
    let projects_dir = central_root.join(PROJECTS_SUBDIR);
    if !projects_dir.exists() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for entry in fs::read_dir(&projects_dir)
        .with_context(|| format!("read_dir {projects_dir:?}"))?
    {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        // 지우는 중이던 폴더는 목록에 넣지 않는다.
        if id.contains(crate::remove::DELETING_SUFFIX) {
            continue;
        }
        match CentralProjectMeta::load(central_root, &id) {
            Ok(meta) => out.push(meta),
            Err(_) => continue, // 손상된 항목은 건너뛰고 나머지는 보여줌
        }
    }
    // 생성일 역순 (최신 먼저)
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

/// 프로젝트로 등록할 수 없는 폴더를 거부한다. 보관소를 품은 폴더를 등록하면 스냅샷이 보관소까지
/// 저장하고 그 변경이 다시 감지되며, 보관소의 데이터 폴더 안은 보관소 자체를 바꾸게 된다.
/// `project` 는 정규화된 경로여야 한다.
pub fn check_project_location(project: &Path) -> Result<()> {
    let central_root = CentralConfig::load()?
        .central_root
        .and_then(|root| fs::canonicalize(root).ok());
    check_project_location_with(project, central_root.as_deref())
}

/// [`check_project_location`] 에서 설정 대신 보관소 위치를 직접 받는다.
pub fn check_project_location_with(project: &Path, central_root: Option<&Path>) -> Result<()> {
    let inside_configured = central_root.is_some_and(|root| root.starts_with(project) || project.starts_with(root));
    if inside_configured || crate::relocate::is_inside_central_projects(project) || is_central_root(project) {
        anyhow::bail!("{}", crate::tr!("중앙 보관소를 포함하는 폴더나 보관소 안의 폴더는 등록할 수 없습니다.", "You cannot register a folder that contains the central snapshot storage or a folder inside it."));
    }
    Ok(())
}
