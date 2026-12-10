// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum EventStatus {
    Open,
    Done,
}

impl Default for EventStatus {
    fn default() -> Self {
        Self::Open
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub due_date: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: EventStatus,
    pub created_at: DateTime<Local>,
    #[serde(default)]
    pub auto_dev_requested: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EventStore {
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub events: Vec<Event>,
}

impl EventStore {
    /// 저장소의 `events.json` 경로. 프로젝트 루트에 `.foldersvn-link` 가 있으면 중앙 저장소의
    /// 해당 프로젝트 디렉터리 안으로 리다이렉트된다. 아니면 레거시의 `{root}/.foldersvn/` 안.
    pub fn path_for(repo_root: &std::path::Path) -> PathBuf {
        if let Ok(Some(link)) = crate::central::ProjectLink::load(repo_root) {
            crate::central::project_dir(&link.central_root, &link.project_id).join("events.json")
        } else {
            repo_root.join(crate::repo::FOLDERSVN_DIR).join("events.json")
        }
    }

    pub fn load(repo_root: &std::path::Path) -> Result<Self> {
        let p = Self::path_for(repo_root);
        if !p.exists() {
            return Ok(Self::default());
        }
        // 손상된 파일을 빈 목록으로 읽으면 다음 저장 때 기존 일정이 모두 사라진다.
        let bytes = fs::read(&p).with_context(|| format!("read {p:?}"))?;
        serde_json::from_slice(&bytes).with_context(|| crate::tr!("일정 파일을 읽을 수 없습니다: {p:?}", "Cannot read the schedule file: {p:?}"))
    }

    pub fn save(&self, repo_root: &std::path::Path) -> Result<()> {
        let p = Self::path_for(repo_root);
        // 보관소가 옮겨졌을 때 예전 위치에 다시 만들지 않도록 상위 폴더를 만들지 않는다.
        crate::central::durable::write_file(&p, &serde_json::to_vec_pretty(self)?)
    }

    pub fn add(&mut self, mut ev: Event) -> &Event {
        self.next_id = self.next_id.max(1).max(ev.id + 1);
        if ev.id == 0 {
            ev.id = self.next_id;
            self.next_id += 1;
        }
        self.events.push(ev);
        self.events.last().unwrap()
    }

    pub fn find_mut(&mut self, id: u64) -> Option<&mut Event> {
        self.events.iter_mut().find(|e| e.id == id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.events.len();
        self.events.retain(|e| e.id != id);
        self.events.len() != before
    }
}
