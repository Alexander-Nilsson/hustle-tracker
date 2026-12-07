//! Zero-subprocess process & git context inspection.
//!
//! Invoked ONLY once on window switch (never polled):
//! - Reads `/proc/<pid>/cwd` (and deepest active child shell/editor process)
//! - Walks up parent directories reading `.git/HEAD` directly to extract
//!   `git_repo` and `git_branch` without ever spawning `git`.
//! - Extracts normalized `browser_domain` from URLs or window titles.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DevContext {
    pub cwd: Option<String>,
    pub git_repo: Option<String>,
    pub git_branch: Option<String>,
}

/// Inspect a window's PID (and its active child processes) to extract working
/// directory and git repository/branch. Strictly non-forking (`/proc` + fs only).
pub fn inspect_pid_context(pid: u64) -> DevContext {
    #[cfg(target_os = "linux")]
    {
        let deepest = find_deepest_child_pid(pid).unwrap_or(pid);
        let cwd_path = read_proc_cwd(deepest).or_else(|| read_proc_cwd(pid));

        let Some(path) = cwd_path else {
            return DevContext::default();
        };

        let (git_repo, git_branch) = find_git_repo_and_branch(&path);
        DevContext {
            cwd: Some(path.to_string_lossy().to_string()),
            git_repo,
            git_branch,
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        DevContext::default()
    }
}

#[cfg(target_os = "linux")]
fn read_proc_cwd(pid: u64) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{}/cwd", pid)).ok()
}

#[cfg(target_os = "linux")]
fn find_deepest_child_pid(root_pid: u64) -> Option<u64> {
    let mut current = root_pid;
    for _ in 0..6 {
        let children_path = format!("/proc/{}/task/{}/children", current, current);
        let Ok(content) = fs::read_to_string(&children_path) else {
            break;
        };
        let next = content
            .split_whitespace()
            .filter_map(|s| s.parse::<u64>().ok())
            .last();
        match next {
            Some(child) if child != current => current = child,
            _ => break,
        }
    }
    if current == root_pid {
        None
    } else {
        Some(current)
    }
}

/// Walk up from `start` looking for a `.git` directory or file (worktree/submodule)
/// and read `HEAD` directly to extract `(repo_name, branch_name)`.
pub fn find_git_repo_and_branch(start: &Path) -> (Option<String>, Option<String>) {
    let mut cur = Some(start);
    let mut depth = 0;

    while let Some(dir) = cur {
        if depth > 12 {
            break;
        }
        depth += 1;

        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            let repo_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string());
            let branch = read_git_head(&dot_git.join("HEAD"));
            return (repo_name, branch);
        } else if dot_git.is_file() {
            // Worktree or submodule: `.git` contains `gitdir: <path>`
            let repo_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string());
            if let Ok(content) = fs::read_to_string(&dot_git) {
                if let Some(rel) = content.trim().strip_prefix("gitdir:") {
                    let gitdir = dir.join(rel.trim());
                    let branch = read_git_head(&gitdir.join("HEAD"));
                    return (repo_name, branch);
                }
            }
            return (repo_name, None);
        }

        cur = dir.parent();
    }

    (None, None)
}

fn read_git_head(head_path: &Path) -> Option<String> {
    let content = fs::read_to_string(head_path).ok()?;
    let trimmed = content.trim();
    if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
        Some(branch.to_string())
    } else if let Some(rest) = trimmed.strip_prefix("ref: ") {
        Some(rest.to_string())
    } else if trimmed.len() >= 7 {
        Some(trimmed[..7].to_string()) // detached HEAD short SHA
    } else {
        None
    }
}

/// Extract a clean domain name from a URL or well-known browser window title.
pub fn extract_browser_domain(url: Option<&str>, window_title: Option<&str>) -> Option<String> {
    if let Some(u) = url {
        if let Some(host) = parse_host_from_url(u) {
            return Some(host);
        }
    }

    let title = window_title?.to_lowercase();
    let known: &[(&str, &str)] = &[
        ("github", "github.com"),
        ("gitlab", "gitlab.com"),
        ("youtube", "youtube.com"),
        ("stack overflow", "stackoverflow.com"),
        ("reddit", "reddit.com"),
        ("x.com", "x.com"),
        ("twitter", "x.com"),
        ("gmail", "mail.google.com"),
        ("google docs", "docs.google.com"),
        ("google sheets", "sheets.google.com"),
        ("google drive", "drive.google.com"),
        ("google search", "google.com"),
        ("chatgpt", "chatgpt.com"),
        ("claude", "claude.ai"),
        ("gemini", "gemini.google.com"),
        ("notion", "notion.so"),
        ("figma", "figma.com"),
        ("linear", "linear.app"),
        ("slack", "slack.com"),
        ("discord", "discord.com"),
        ("twitch", "twitch.tv"),
        ("hacker news", "news.ycombinator.com"),
        ("crates.io", "crates.io"),
        ("docs.rs", "docs.rs"),
        ("localhost", "localhost"),
        ("127.0.0.1", "localhost"),
    ];
    for (needle, domain) in known {
        if title.contains(needle) {
            return Some((*domain).to_string());
        }
    }

    None
}

pub fn parse_host_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_port = without_scheme.split('/').next()?;
    let host = host_port.split(':').next()?;
    let clean = host.strip_prefix("www.").unwrap_or(host).to_lowercase();
    if clean.is_empty() || !clean.contains('.') && clean != "localhost" {
        return None;
    }
    Some(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_url_domains() {
        assert_eq!(
            parse_host_from_url("https://www.github.com/rust-lang/rust"),
            Some("github.com".to_string())
        );
        assert_eq!(
            parse_host_from_url("http://localhost:3000/dashboard"),
            Some("localhost".to_string())
        );
    }

    #[test]
    fn infers_domain_from_window_title() {
        assert_eq!(
            extract_browser_domain(None, Some("Pull requests · rust-lang/rust - GitHub — Zen Browser")),
            Some("github.com".to_string())
        );
    }

    #[test]
    fn detects_current_git_repo() {
        let cwd = std::env::current_dir().unwrap();
        let (repo, branch) = find_git_repo_and_branch(&cwd);
        assert!(repo.is_some());
        assert!(branch.is_some());
    }
}
