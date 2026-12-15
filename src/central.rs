// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! Central storage layout.
//!
//! Legacy mode: all storage contents live in `.foldersvn/` under the project root.
//! Central mode: snapshots and objects of every project are kept in one shared folder
//! (`central_root`, e.g. an external disk or NAS), isolated per UUID directory. The project root
//! holds only the `.foldersvn-link` pointer file.
//!
//! Layout:
//! ```text
//! {central_root}/
//!   central.json              # { "version": 1, "created_at": "..." }
//!   projects/
//!     {uuid}/
//!       meta.json             # project metadata (display name, original path, ...)
//!       objects/              # blob store
//!       snapshots/            # snapshot metadata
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

/// Shared helpers that write settings files safely and fall back to a copy when the file is damaged.
#[path = "durable.rs"]
pub mod durable;

pub const CENTRAL_META_FILE: &str = "central.json";
pub const PROJECTS_SUBDIR: &str = "projects";
pub const PROJECT_META_FILE: &str = "meta.json";
pub const LINK_FILE: &str = ".foldersvn-link";
pub const CENTRAL_LAYOUT_VERSION: u32 = 1;

// ---------- Global settings (%APPDATA%/foldersvn/config.json) ----------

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
        // Backward compatibility: an old "aisvn" folder is moved to "foldersvn" once, automatically.
        // Failure is not fatal, so it is ignored (falls back to an empty config).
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
        // Reading a damaged file as defaults would silently drop the storage location, so read the copy or fail.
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

// ---------- Pointer file .foldersvn-link in the project root ----------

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
        // 2026-12-10: Renaming over a file with hidden/system attributes can be refused, so clear them first.
        if path.exists() {
            let _ = set_link_hidden(&path, false);
        }
        // Inside the project folder, so use a temp name that snapshots and the watcher skip.
        durable::write_with_tmp(&path, &crate::repo::temp_path(&path), &serde_json::to_vec_pretty(self)?)?;
        let _ = set_link_hidden(&path, true);
        Ok(())
    }

    /// 2026-12-10: Sets hidden and system attributes on the link file. Does nothing if already set.
    pub fn hide(project_root: &Path) {
        let _ = set_link_hidden(&Self::path_in(project_root), true);
    }
}

/// 2026-12-10: Hidden plus system keeps it invisible even with "Show hidden items" on in Explorer.
#[cfg(windows)]
pub fn set_link_hidden(path: &Path, hidden: bool) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let flags = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
    // 2026-12-10: `wide` is a NUL-terminated UTF-16 path and outlives the call.
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Err(std::io::Error::last_os_error());
    }
    let mut next = if hidden { attrs | flags } else { attrs & !flags };
    if next == attrs {
        return Ok(());
    }
    if next == 0 {
        next = FILE_ATTRIBUTE_NORMAL;
    }
    // 2026-12-10: `wide` outlives the call, as above.
    if unsafe { SetFileAttributesW(wide.as_ptr(), next) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_link_hidden(_path: &Path, _hidden: bool) -> std::io::Result<()> {
    Ok(())
}

/// 2026-12-10: Histories in `central_root` whose original path is `project_root`, that still have data
/// and are not used by another registered folder. Newest first.
pub fn previous_histories(
    project_root: &Path,
    central_root: &Path,
    registered: &[PathBuf],
) -> Result<Vec<CentralProjectMeta>> {
    if !is_central_root(central_root) {
        return Ok(Vec::new());
    }
    let used: Vec<String> = registered
        .iter()
        .filter(|p| p.as_path() != project_root)
        .filter_map(|p| ProjectLink::load(p).ok().flatten())
        .map(|link| link.project_id)
        .collect();
    Ok(scan_central_projects(central_root)?
        .into_iter()
        .filter(|meta| {
            fs::canonicalize(&meta.source_path).is_ok_and(|p| p == project_root)
                && storage_exists(&project_dir(central_root, &meta.id))
                && !used.contains(&meta.id)
        })
        .collect())
}

/// 2026-12-10: Finds the history to recreate when a registered folder has lost its link file. Returns it
/// only when there is exactly one candidate; with several, a wrong link is possible, so none is chosen.
pub fn find_lost_link(
    project_root: &Path,
    central_root: &Path,
    registered: &[PathBuf],
) -> Result<Option<ProjectLink>> {
    let found = previous_histories(project_root, central_root, registered)?;
    let [meta] = &found[..] else {
        return Ok(None);
    };
    Ok(Some(ProjectLink {
        project_id: meta.id.clone(),
        central_root: central_root.to_path_buf(),
    }))
}

/// 2026-12-10: Recreates the link file of a registered folder from the current storage if it is missing.
/// Unregistered folders are left alone. Returns true if the file was recreated.
pub fn repair_lost_link(project_root: &Path) -> Result<bool> {
    let registered = crate::registry::Registry::load()?.projects;
    if !registered.iter().any(|p| p == project_root) {
        return Ok(false);
    }
    let Some(central_root) = CentralConfig::load()?.central_root else {
        return Ok(false);
    };
    let Some(link) = find_lost_link(project_root, &central_root, &registered)? else {
        return Ok(false);
    };
    link.save(project_root)?;
    Ok(true)
}

// ---------- Central storage metadata (central.json) ----------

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

// ---------- Per-project metadata (projects/{uuid}/meta.json) ----------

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

// ---------- Utilities ----------

pub fn new_project_id() -> String {
    Uuid::new_v4().hyphenated().to_string().to_lowercase()
}

pub fn project_dir(central_root: &Path, project_id: &str) -> PathBuf {
    central_root.join(PROJECTS_SUBDIR).join(project_id)
}

/// Checks whether the storage settings file exists. A folder alone counts as missing.
pub fn storage_exists(storage_root: &Path) -> bool {
    storage_root.join("config.json").is_file()
}

/// Checks whether the location is usable as storage. Creates nothing.
pub fn is_central_root(central_root: &Path) -> bool {
    central_root.join(CENTRAL_META_FILE).is_file() && central_root.join(PROJECTS_SUBDIR).is_dir()
}

/// Creates `{central_root}/central.json` and the `projects/` directory. Existing ones are kept.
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

/// Reads and returns all project metadata under `{central_root}/projects/`.
/// UUID directories with damaged or missing metadata are skipped.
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
        // Folders being deleted are not listed.
        if id.contains(crate::remove::DELETING_SUFFIX) {
            continue;
        }
        match CentralProjectMeta::load(central_root, &id) {
            Ok(meta) => out.push(meta),
            Err(_) => continue, // skip damaged entries, show the rest
        }
    }
    // Newest first by creation time
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

/// Rejects folders that cannot be registered as projects. Registering a folder that contains the storage
/// makes snapshots include the storage and re-detect those changes; inside its data folder, it modifies the storage itself.
/// `project` must be a normalized path.
pub fn check_project_location(project: &Path) -> Result<()> {
    let central_root = CentralConfig::load()?
        .central_root
        .and_then(|root| fs::canonicalize(root).ok());
    check_project_location_with(project, central_root.as_deref())
}

/// Same as [`check_project_location`] but takes the storage location directly instead of reading settings.
pub fn check_project_location_with(project: &Path, central_root: Option<&Path>) -> Result<()> {
    let inside_configured = central_root.is_some_and(|root| root.starts_with(project) || project.starts_with(root));
    if inside_configured || crate::relocate::is_inside_central_projects(project) || is_central_root(project) {
        anyhow::bail!("{}", crate::tr!("중앙 보관소를 포함하는 폴더나 보관소 안의 폴더는 등록할 수 없습니다.", "You cannot register a folder that contains the central snapshot storage or a folder inside it."));
    }
    Ok(())
}
