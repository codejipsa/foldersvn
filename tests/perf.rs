// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: 성능 벤치마크. 스냅샷과 변경 확인의 소요 시간을 잰다.
//!
//! 시나리오별로 초기 스냅샷 / 1파일 수정 후 스냅샷 / 변경 없음 체크 소요 시간을 측정한다.
//! `cargo test --test perf --release -- --nocapture` 로 돌리면 println 출력됨.
//! 디버그 빌드는 10배 이상 느리므로 반드시 --release.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use foldersvn::repo::Repo;

struct Workdir(std::path::PathBuf);
impl Workdir {
    fn new(name: &str) -> Self {
        let mut p = std::env::temp_dir();
        p.push(format!("foldersvn-perf-{}-{}", name, std::process::id()));
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
        }
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Workdir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `count` 개의 파일을 `root` 아래 3층 트리로 분산 생성. 각 파일은 대략 size_each 바이트.
fn seed_files(root: &Path, count: usize, size_each: usize) -> std::io::Result<()> {
    for i in 0..count {
        let dir = root
            .join(format!("mod{}", i / 100))
            .join(format!("sub{}", (i / 10) % 10));
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("f{}.txt", i));
        let base = format!("file {} seed line\n", i);
        let repeat = (size_each / base.len()).max(1);
        let content = base.repeat(repeat);
        fs::write(&path, content.as_bytes())?;
    }
    Ok(())
}

fn ms(dur: Duration) -> String {
    format!("{:>8.1} ms", dur.as_secs_f64() * 1000.0)
}

fn run_scenario(label: &str, count: usize, size_each: usize) {
    let wd = Workdir::new(label);
    let root = wd.path();

    let t_seed = Instant::now();
    seed_files(root, count, size_each).unwrap();
    let seed_dur = t_seed.elapsed();

    let t_init = Instant::now();
    let repo = Repo::init(root).expect("init");
    let init_dur = t_init.elapsed();

    let t_first = Instant::now();
    let _ = repo.create_snapshot("초기").expect("first snap");
    let first_dur = t_first.elapsed();

    // 파일 1개만 수정 → 두 번째 스냅샷 (매 저장마다 일어나는 비용)
    fs::write(root.join("mod0/sub0/f0.txt"), b"MODIFIED content\n").unwrap();
    let t_second = Instant::now();
    let _ = repo.create_snapshot("두번째").expect("second snap");
    let second_dur = t_second.elapsed();

    // 변경 없음 체크 (watcher 가 이벤트 받고 불 때마다 호출됨)
    let t_nochange = Instant::now();
    let _ = repo
        .create_snapshot_if_changed("no-change")
        .expect("no-change");
    let nochange_dur = t_nochange.elapsed();

    // 디스크 사용량 참고치
    let foldersvn_size = dir_size(&root.join(".foldersvn")).unwrap_or(0);
    let total_input = (count * size_each) as u64;

    println!(
        "\n[PERF {label}] 파일 {count} 개, 각 ~{size_each} B (입력 총 {:.1} MB)\n\
         seed(파일 생성):   {}\n\
         init:              {}\n\
         first snapshot:    {}  <- 초기 비용\n\
         1-file change:     {}  <- 매 변경마다 비용 (가장 중요)\n\
         no-change check:   {}  <- 변경 없음 확인 비용\n\
         .foldersvn 저장 크기:  {:.1} MB",
        total_input as f64 / 1_048_576.0,
        ms(seed_dur),
        ms(init_dur),
        ms(first_dur),
        ms(second_dur),
        ms(nochange_dur),
        foldersvn_size as f64 / 1_048_576.0,
    );
}

fn dir_size(p: &Path) -> std::io::Result<u64> {
    let mut total = 0u64;
    if !p.exists() {
        return Ok(0);
    }
    for entry in fs::read_dir(p)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_dir() {
            total += dir_size(&entry.path())?;
        } else if ft.is_file() {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// 작은 폴더 — 전형적인 Rust/Node 저장소 수준
#[test]
fn perf_small_100_files_500b() {
    run_scenario("small (100 files, 500 B each)", 100, 500);
}

/// 중간 — 중형 Rails/Spring 프로젝트
#[test]
fn perf_medium_1000_files_2kb() {
    run_scenario("medium (1,000 files, 2 KB each)", 1_000, 2_000);
}

/// 큰 — 모노레포 수준 (10,000 개 파일)
#[test]
fn perf_large_10000_files_500b() {
    run_scenario("large (10,000 files, 500 B each)", 10_000, 500);
}
