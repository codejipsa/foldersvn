// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
//! 2026-12-03: Performance benchmark. Measures the time taken by snapshots and change checks.
//!
//! Measures initial snapshot / snapshot after one file edit / no-change check times per scenario.
//! Run with `cargo test --test perf --release -- --nocapture` to see println output.
//! Debug builds are more than 10x slower, so always use --release.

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

/// Creates `count` files spread over a 3-level tree under `root`. Each file is about size_each bytes.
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

    // Edit one file → second snapshot (the cost paid on every save)
    fs::write(root.join("mod0/sub0/f0.txt"), b"MODIFIED content\n").unwrap();
    let t_second = Instant::now();
    let _ = repo.create_snapshot("두번째").expect("second snap");
    let second_dur = t_second.elapsed();

    // No-change check (called whenever the watcher receives an event)
    let t_nochange = Instant::now();
    let _ = repo
        .create_snapshot_if_changed("no-change")
        .expect("no-change");
    let nochange_dur = t_nochange.elapsed();

    // Disk usage for reference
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

/// Small folder: a typical Rust/Node repository
#[test]
fn perf_small_100_files_500b() {
    run_scenario("small (100 files, 500 B each)", 100, 500);
}

/// Medium: a mid-sized Rails/Spring project
#[test]
fn perf_medium_1000_files_2kb() {
    run_scenario("medium (1,000 files, 2 KB each)", 1_000, 2_000);
}

/// Large: monorepo scale (10,000 files)
#[test]
fn perf_large_10000_files_500b() {
    run_scenario("large (10,000 files, 500 B each)", 10_000, 500);
}
