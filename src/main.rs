// Copyright 2026 코드집사 (codejipsa)
// SPDX-License-Identifier: Apache-2.0
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

use foldersvn::central::check_project_location;
use foldersvn::metadata::Loaded;
use foldersvn::registry::Registry;
use foldersvn::repo::{self, Repo};
use foldersvn::watcher;

#[derive(Parser)]
#[command(name = "foldersvn", about = "폴더 자동 백업·복구", version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 지정 폴더(기본: 현재)를 foldersvn 저장소로 초기화
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 수동 스냅샷 생성
    Snap {
        #[arg(short, long, default_value = "수동 스냅샷")]
        note: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 파일 변경 자동 감시 + 스냅샷 (단일 프로젝트)
    Watch {
        /// 디바운스 초. 변경 후 이 시간만큼 조용하면 스냅샷 생성
        #[arg(short, long, default_value_t = 3)]
        debounce: u64,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 스냅샷 목록 보기
    List {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 특정 스냅샷 상태로 복구
    Rollback {
        id: u64,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 스냅샷 상세 보기
    Show {
        id: u64,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 전역 레지스트리에 프로젝트 등록 (필요 시 자동 init)
    Register {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 전역 레지스트리에서 프로젝트 제거 (저장소는 유지)
    Unregister {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// 등록된 프로젝트 목록
    Projects,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Init { path } => {
            let repo = Repo::init(&path)?;
            println!("초기화 완료: {:?}", repo.root.join(repo::FOLDERSVN_DIR));
        }
        Commands::Snap { note, path } => {
            let repo = Repo::open(&path)?;
            let id = repo.create_snapshot(&note)?;
            println!("스냅샷 #{id} 저장");
        }
        Commands::Watch { debounce, path } => {
            let repo = Repo::open(&path)?;
            watcher::watch(repo, debounce)?;
        }
        Commands::List { path } => {
            let repo = Repo::open(&path)?;
            let ids = repo.snapshots.list()?;
            if ids.is_empty() {
                println!("스냅샷 없음. 'foldersvn snap' 으로 첫 스냅샷을 만드세요.");
                return Ok(());
            }
            for id in ids {
                let snap = match repo.snapshots.try_load(id)? {
                    Loaded::Valid(snap) => snap,
                    Loaded::Damaged(_) => {
                        println!("#{id:<4}  손상된 스냅샷");
                        continue;
                    }
                };
                println!(
                    "#{:<4}  {}  {:>4}개 파일  {}",
                    snap.id,
                    snap.timestamp.format("%Y-%m-%d %H:%M:%S"),
                    snap.files.len(),
                    snap.note
                );
            }
        }
        Commands::Rollback { id, path } => {
            let repo = Repo::open(&path)?;
            // 화면과 같이 바꾸기 전 상태를 회차로 남기고 되돌리기 기록을 쌓는다.
            let outcome = repo.rollback_with_autosave(id)?;
            match outcome.autosave_id {
                Some(saved) => println!("롤백 전 상태를 스냅샷 #{saved} 로 저장했습니다."),
                None => println!("롤백 전 상태가 마지막 스냅샷과 같아 따로 저장하지 않았습니다."),
            }
            if let Some(notice) = &outcome.notice {
                println!("{notice}");
            }
            if outcome.failed.is_empty() {
                println!(
                    "스냅샷 #{id} 로 복구했습니다 (쓴 파일 {}개, 지운 파일 {}개).",
                    outcome.restored, outcome.deleted
                );
            } else {
                eprintln!(
                    "스냅샷 #{id} 로 일부만 복구했습니다 (쓴 파일 {}개, 지운 파일 {}개, 실패 {}개).",
                    outcome.restored,
                    outcome.deleted,
                    outcome.failed.len()
                );
                for line in &outcome.failed {
                    eprintln!("  {line}");
                }
                std::process::exit(1);
            }
        }
        Commands::Show { id, path } => {
            let repo = Repo::open(&path)?;
            let snap = repo.snapshots.load(id)?;
            println!("스냅샷 #{}", snap.id);
            println!("시각  : {}", snap.timestamp.format("%Y-%m-%d %H:%M:%S"));
            println!("설명  : {}", snap.note);
            println!("부모  : {:?}", snap.parent);
            println!("파일 수: {}", snap.files.len());
            if let Some(agent) = &snap.agent {
                println!("에이전트: {agent}");
            }
            if let Some(cost) = snap.cost_usd {
                println!("비용  : ${cost:.4}");
            }
            println!();
            for (rel, hash) in &snap.files {
                println!("  {}  {}", &hash[..12], rel);
            }
        }
        Commands::Register { path } => {
            let canon = std::fs::canonicalize(&path)?;
            if let Err(e) = check_project_location(&canon) {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
            if !canon.join(repo::FOLDERSVN_DIR).exists() {
                Repo::init(&canon)?;
                println!("저장소 자동 초기화: {canon:?}");
            }
            let mut reg = Registry::load()?;
            if reg.add(&canon)? {
                println!("등록됨: {canon:?}");
            } else {
                println!("이미 등록된 프로젝트: {canon:?}");
            }
        }
        Commands::Unregister { path } => {
            let mut reg = Registry::load()?;
            let registered = reg.projects.len();
            match reg.remove(&path) {
                Ok(_) => println!("등록을 해제했습니다: {}", path.display()),
                Err(e) if reg.projects.len() == registered => {
                    eprintln!("등록된 프로젝트가 아니어서 해제하지 않았습니다: {}", path.display());
                    eprintln!("등록된 목록은 'foldersvn projects' 로 확인하세요. ({e:#})");
                    std::process::exit(1);
                }
                Err(e) => return Err(e),
            }
        }
        Commands::Projects => {
            let reg = Registry::load()?;
            if reg.projects.is_empty() {
                println!("등록된 프로젝트 없음. 'foldersvn register <path>' 로 추가하세요.");
                return Ok(());
            }
            for (i, p) in reg.projects.iter().enumerate() {
                println!("{:>2}. {}", i + 1, p.display());
            }
        }
    }
    Ok(())
}
