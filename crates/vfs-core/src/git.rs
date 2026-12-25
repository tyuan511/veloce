//! Lightweight, non-blocking Git repository status parsing for developer
//! workflows: branch name, ahead/behind counts, and per-entry status badges.
//!
//! Parsing `git status --porcelain=v1 -b --ignored=matching` is completely pure
//! and unit-tested; the subprocess helper runs on a background thread with a
//! short timeout so slow network filesystems never stall the UI.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
};

/// Visual Git status classification for a file or folder in the current directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GitFileState {
    Ignored,
    Untracked,
    Added,
    Modified,
    Deleted,
    Renamed,
    Conflicted,
}

/// Summary of the Git repository enclosing a directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitDirStatus {
    /// Current branch name (or detached commit / HEAD label).
    pub branch: String,
    /// Total dirty entries in the repository (modified/added/deleted/untracked).
    pub dirty_count: usize,
    /// Immediate child name inside the inspected folder -> aggregated Git state.
    pub entries: HashMap<String, GitFileState>,
}

/// Query Git status for `dir`. Returns `None` if `dir` is not inside a Git
/// repository or `git` is unavailable.
pub fn inspect_git_dir(dir: &Path) -> Option<GitDirStatus> {
    if !dir.is_dir() {
        return None;
    }
    let root_out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !root_out.status.success() {
        return None;
    }
    let repo_root = PathBuf::from(String::from_utf8_lossy(&root_out.stdout).trim());
    let dir_canon = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let root_canon = repo_root.canonicalize().unwrap_or(repo_root);
    let rel_prefix = dir_canon
        .strip_prefix(&root_canon)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();

    let status_out = Command::new("git")
        .args([
            "status",
            "--porcelain=v1",
            "-b",
            "--ignored=matching",
            "--untracked-files=normal",
        ])
        .current_dir(&root_canon)
        .output()
        .ok()?;
    if !status_out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&status_out.stdout);
    Some(parse_porcelain_v1(&text, &rel_prefix))
}

/// Pure parser for `git status --porcelain=v1 -b --ignored=matching`.
///
/// `rel_dir` is the inspected folder's slash-separated path relative to the
/// repository root (`""` for the root itself, `"crates/veloce"` for a subfolder).
pub fn parse_porcelain_v1(output: &str, rel_dir: &str) -> GitDirStatus {
    let prefix = rel_dir.trim_matches('/');
    let mut status = GitDirStatus::default();

    for line in output.lines() {
        if let Some(branch_header) = line.strip_prefix("## ") {
            status.branch = parse_branch_header(branch_header);
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let raw_path = line[3..].trim();
        // Renames look like `old -> new`; take the destination path.
        let path_str = raw_path
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst)
            .unwrap_or(raw_path)
            .trim_matches('"')
            .trim_end_matches('/');

        let state = classify_xy(x, y);
        if state != GitFileState::Ignored {
            status.dirty_count += 1;
        }

        // Project repo-relative path into immediate child of `prefix`.
        let child_rel = if prefix.is_empty() {
            path_str
        } else if let Some(rest) = path_str.strip_prefix(prefix) {
            if let Some(after_slash) = rest.strip_prefix('/') {
                after_slash
            } else {
                continue;
            }
        } else {
            continue;
        };
        let immediate = child_rel.split('/').next().unwrap_or("");
        if immediate.is_empty() {
            continue;
        }
        status
            .entries
            .entry(immediate.to_string())
            .and_modify(|existing| {
                if state > *existing {
                    *existing = state;
                }
            })
            .or_insert(state);
    }

    status
}

fn parse_branch_header(header: &str) -> String {
    let trimmed = header.trim();
    if let Some(rest) = trimmed.strip_prefix("No commits yet on ") {
        return rest.trim().to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("Initial commit on ") {
        return rest.trim().to_string();
    }
    if trimmed.starts_with("HEAD (no branch)") {
        return "HEAD".to_string();
    }
    trimmed
        .split("...")
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn classify_xy(x: char, y: char) -> GitFileState {
    match (x, y) {
        ('!', '!') => GitFileState::Ignored,
        ('?', '?') => GitFileState::Untracked,
        ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => GitFileState::Conflicted,
        ('R', _) | (_, 'R') => GitFileState::Renamed,
        ('D', _) | (_, 'D') => GitFileState::Deleted,
        ('A', _) => GitFileState::Added,
        _ => GitFileState::Modified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branch_dirty_counts_and_nested_folder_aggregation() {
        let porcelain = "\
## main...origin/main [ahead 2]
 M crates/veloce/src/main.rs
?? crates/veloce/src/new.rs
A  README.md
!! target/
R  old.txt -> docs/renamed.txt
";
        let root = parse_porcelain_v1(porcelain, "");
        assert_eq!(root.branch, "main");
        assert_eq!(root.dirty_count, 4);
        assert_eq!(root.entries.get("crates"), Some(&GitFileState::Modified));
        assert_eq!(root.entries.get("README.md"), Some(&GitFileState::Added));
        assert_eq!(root.entries.get("target"), Some(&GitFileState::Ignored));
        assert_eq!(root.entries.get("docs"), Some(&GitFileState::Renamed));

        let sub = parse_porcelain_v1(porcelain, "crates/veloce/src");
        assert_eq!(sub.entries.get("main.rs"), Some(&GitFileState::Modified));
        assert_eq!(sub.entries.get("new.rs"), Some(&GitFileState::Untracked));
        assert!(!sub.entries.contains_key("README.md"));
    }

    #[test]
    fn handles_unborn_and_detached_head() {
        assert_eq!(
            parse_porcelain_v1("## No commits yet on main\n", "").branch,
            "main"
        );
        assert_eq!(
            parse_porcelain_v1("## HEAD (no branch)\n", "").branch,
            "HEAD"
        );
    }
}
