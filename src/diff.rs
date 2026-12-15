// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
use anyhow::Result;
use similar::{ChangeTag, TextDiff};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HunkKind {
    Context,
    Insert,
    Delete,
}

#[derive(Debug, Clone)]
pub struct DiffHunk {
    pub kind: HunkKind,
    pub text: String,
    pub line_before: Option<usize>,
    pub line_after: Option<usize>,
}

fn load_text(objects: &crate::snapshot::ObjectStore, hash: &str) -> Result<String> {
    let bytes = objects.load(hash)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn push_lines(
    out: &mut Vec<DiffHunk>,
    kind: HunkKind,
    text: &str,
    before: &mut usize,
    after: &mut usize,
) {
    // text is one line (may include a newline); push it as is and assign line numbers only
    let (lb, la) = match kind {
        HunkKind::Context => {
            let b = Some(*before);
            let a = Some(*after);
            *before += 1;
            *after += 1;
            (b, a)
        }
        HunkKind::Insert => {
            let a = Some(*after);
            *after += 1;
            (None, a)
        }
        HunkKind::Delete => {
            let b = Some(*before);
            *before += 1;
            (b, None)
        }
    };
    out.push(DiffHunk {
        kind,
        text: text.to_string(),
        line_before: lb,
        line_after: la,
    });
}

pub fn file_diff(
    objects: &crate::snapshot::ObjectStore,
    before_hash: Option<&str>,
    after_hash: Option<&str>,
) -> Result<Vec<DiffHunk>> {
    match (before_hash, after_hash) {
        (None, None) => Ok(vec![]),
        (None, Some(after)) => {
            let text = load_text(objects, after)?;
            let mut out = Vec::new();
            let mut before_line = 1usize;
            let mut after_line = 1usize;
            for line in text.split_inclusive('\n') {
                push_lines(
                    &mut out,
                    HunkKind::Insert,
                    line,
                    &mut before_line,
                    &mut after_line,
                );
            }
            Ok(out)
        }
        (Some(before), None) => {
            let text = load_text(objects, before)?;
            let mut out = Vec::new();
            let mut before_line = 1usize;
            let mut after_line = 1usize;
            for line in text.split_inclusive('\n') {
                push_lines(
                    &mut out,
                    HunkKind::Delete,
                    line,
                    &mut before_line,
                    &mut after_line,
                );
            }
            Ok(out)
        }
        (Some(before), Some(after)) => {
            if before == after {
                // Same blob: no change
                return Ok(vec![]);
            }
            let before_text = load_text(objects, before)?;
            let after_text = load_text(objects, after)?;
            let diff = TextDiff::from_lines(&before_text, &after_text);
            let mut out = Vec::new();
            let mut before_line = 1usize;
            let mut after_line = 1usize;
            for change in diff.iter_all_changes() {
                let kind = match change.tag() {
                    ChangeTag::Equal => HunkKind::Context,
                    ChangeTag::Insert => HunkKind::Insert,
                    ChangeTag::Delete => HunkKind::Delete,
                };
                let text = change.to_string();
                push_lines(&mut out, kind, &text, &mut before_line, &mut after_line);
            }
            Ok(out)
        }
    }
}

/// File path -> Prism.js / syntect compatible language token.
/// Unknown extensions return "plaintext".
pub fn detect_language(file_path: &str) -> &'static str {
    let path = Path::new(file_path);

    // Special-case file names (no extension)
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "dockerfile" => return "docker",
            "makefile" | "gnumakefile" => return "makefile",
            "cmakelists.txt" => return "cmake",
            ".gitignore" | ".dockerignore" | ".npmignore" => return "plaintext",
            _ => {}
        }
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("rs") => "rust",
        Some("py" | "pyw") => "python",
        Some("js" | "mjs" | "cjs") => "javascript",
        Some("jsx") => "jsx",
        Some("ts") => "typescript",
        Some("tsx") => "tsx",
        Some("json") => "json",
        Some("jsonc") => "json",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("xml") => "xml",
        Some("html" | "htm") => "html",
        Some("css") => "css",
        Some("scss") => "scss",
        Some("sass") => "sass",
        Some("less") => "less",
        Some("md" | "markdown") => "markdown",
        Some("sh" | "bash" | "zsh") => "bash",
        Some("ps1" | "psm1") => "powershell",
        Some("bat" | "cmd") => "batch",
        Some("sql") => "sql",
        Some("c" | "h") => "c",
        Some("cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx") => "cpp",
        Some("cs") => "csharp",
        Some("java") => "java",
        Some("kt" | "kts") => "kotlin",
        Some("go") => "go",
        Some("rb") => "ruby",
        Some("php") => "php",
        Some("swift") => "swift",
        Some("scala") => "scala",
        Some("lua") => "lua",
        Some("r") => "r",
        Some("dart") => "dart",
        Some("vue") => "vue",
        Some("svelte") => "svelte",
        Some("dockerfile") => "docker",
        Some("tf") => "hcl",
        Some("ini" | "cfg" | "conf") => "ini",
        Some("env") => "bash",
        Some("txt" | "log") => "plaintext",
        _ => "plaintext",
    }
}
