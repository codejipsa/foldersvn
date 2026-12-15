// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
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
    foldersvn::lang::set(foldersvn::lang::system_default());
    let cli = Cli::parse();
    match cli.command {
        Commands::Init { path } => {
            let repo = Repo::init(&path)?;
            println!("{}", foldersvn::tr!("초기화 완료: {:?}", "Initialized: {:?}", repo.root.join(repo::FOLDERSVN_DIR)));
        }
        Commands::Snap { note, path } => {
            let repo = Repo::open(&path)?;
            let id = repo.create_snapshot(&note)?;
            println!("{}", foldersvn::tr!("스냅샷 #{id} 저장", "Saved snapshot #{id}"));
        }
        Commands::Watch { debounce, path } => {
            let repo = Repo::open(&path)?;
            watcher::watch(repo, debounce)?;
        }
        Commands::List { path } => {
            let repo = Repo::open(&path)?;
            let ids = repo.snapshots.list()?;
            if ids.is_empty() {
                println!("{}", foldersvn::tr!("스냅샷 없음. 'foldersvn snap' 으로 첫 스냅샷을 만드세요.", "No snapshots. Create the first one with 'foldersvn snap'."));
                return Ok(());
            }
            for id in ids {
                let snap = match repo.snapshots.try_load(id)? {
                    Loaded::Valid(snap) => snap,
                    Loaded::Damaged(_) => {
                        println!("{}", foldersvn::tr!("#{id:<4}  손상된 스냅샷", "#{id:<4}  damaged snapshot"));
                        continue;
                    }
                };
                println!("{}", foldersvn::tr!(
                    "#{:<4}  {}  {:>4}개 파일  {}", "#{:<4}  {}  {:>4} files  {}",
                    snap.id,
                    snap.timestamp.format("%Y-%m-%d %H:%M:%S"),
                    snap.files.len(),
                    snap.note
                ));
            }
        }
        Commands::Rollback { id, path } => {
            let repo = Repo::open(&path)?;
            // As in the UI, save the state before the change as a snapshot and push an undo record.
            let outcome = repo.rollback_with_autosave(id)?;
            match outcome.autosave_id {
                Some(saved) => println!("{}", foldersvn::tr!("롤백 전 상태를 스냅샷 #{saved} 로 저장했습니다.", "Saved the state before the rollback as snapshot #{saved}.")),
                None => println!("{}", foldersvn::tr!("롤백 전 상태가 마지막 스냅샷과 같아 따로 저장하지 않았습니다.", "The state before the rollback matched the last snapshot, so it was not saved separately.")),
            }
            if let Some(notice) = &outcome.notice {
                println!("{notice}");
            }
            if outcome.failed.is_empty() {
                println!("{}", foldersvn::tr!(
                    "스냅샷 #{id} 로 복구했습니다 (쓴 파일 {}개, 지운 파일 {}개).", "Restored to snapshot #{id} ({} files written, {} files deleted).",
                    outcome.restored, outcome.deleted
                ));
            } else {
                eprintln!("{}", foldersvn::tr!(
                    "스냅샷 #{id} 로 일부만 복구했습니다 (쓴 파일 {}개, 지운 파일 {}개, 실패 {}개).", "Partially restored to snapshot #{id} ({} files written, {} files deleted, {} failed).",
                    outcome.restored,
                    outcome.deleted,
                    outcome.failed.len()
                ));
                for line in &outcome.failed {
                    eprintln!("  {line}");
                }
                std::process::exit(1);
            }
        }
        Commands::Show { id, path } => {
            let repo = Repo::open(&path)?;
            let snap = repo.snapshots.load(id)?;
            println!("{}", foldersvn::tr!("스냅샷 #{}", "Snapshot #{}", snap.id));
            println!("{}", foldersvn::tr!("시각  : {}", "Time  : {}", snap.timestamp.format("%Y-%m-%d %H:%M:%S")));
            println!("{}", foldersvn::tr!("설명  : {}", "Note  : {}", snap.note));
            println!("{}", foldersvn::tr!("부모  : {:?}", "Parent: {:?}", snap.parent));
            println!("{}", foldersvn::tr!("파일 수: {}", "Files : {}", snap.files.len()));
            if let Some(agent) = &snap.agent {
                println!("{}", foldersvn::tr!("에이전트: {agent}", "Agent : {agent}"));
            }
            if let Some(cost) = snap.cost_usd {
                println!("{}", foldersvn::tr!("비용  : ${cost:.4}", "Cost  : ${cost:.4}"));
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
                println!("{}", foldersvn::tr!("저장소 자동 초기화: {canon:?}", "Storage initialized automatically: {canon:?}"));
            }
            let mut reg = Registry::load()?;
            if reg.add(&canon)? {
                println!("{}", foldersvn::tr!("등록됨: {canon:?}", "Registered: {canon:?}"));
            } else {
                println!("{}", foldersvn::tr!("이미 등록된 프로젝트: {canon:?}", "Already registered: {canon:?}"));
            }
        }
        Commands::Unregister { path } => {
            let mut reg = Registry::load()?;
            let registered = reg.projects.len();
            match reg.remove(&path) {
                Ok(_) => println!("{}", foldersvn::tr!("등록을 해제했습니다: {}", "Unregistered: {}", path.display())),
                Err(e) if reg.projects.len() == registered => {
                    eprintln!("{}", foldersvn::tr!("등록된 프로젝트가 아니어서 해제하지 않았습니다: {}", "Not a registered project, so nothing was unregistered: {}", path.display()));
                    eprintln!("{}", foldersvn::tr!("등록된 목록은 'foldersvn projects' 로 확인하세요. ({e:#})", "See registered projects with 'foldersvn projects'. ({e:#})"));
                    std::process::exit(1);
                }
                Err(e) => return Err(e),
            }
        }
        Commands::Projects => {
            let reg = Registry::load()?;
            if reg.projects.is_empty() {
                println!("{}", foldersvn::tr!("등록된 프로젝트 없음. 'foldersvn register <path>' 로 추가하세요.", "No registered projects. Add one with 'foldersvn register <path>'."));
                return Ok(());
            }
            for (i, p) in reg.projects.iter().enumerate() {
                println!("{:>2}. {}", i + 1, p.display());
            }
        }
    }
    Ok(())
}
