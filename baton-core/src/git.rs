//! Working-state facts baton verifies itself.
//!
//! Everything in a handoff that an agent could get wrong from memory -- which
//! files changed, what the diff is, which commits landed -- comes from here
//! rather than from the agent's narrative.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

#[derive(Debug, Clone, Default)]
pub struct GitState {
    pub root: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub files: Vec<FileChange>,
    pub insertions: u32,
    pub deletions: u32,
    pub recent_commits: Vec<String>,
    pub untracked: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FileChange {
    /// Porcelain status code, e.g. `M `, `??`, `A `.
    pub status: String,
    pub path: String,
    pub insertions: Option<u32>,
    pub deletions: Option<u32>,
}

impl FileChange {
    /// `M`, `A`, `D`, `?` -- the first non-space character of the code.
    pub fn kind(&self) -> char {
        self.status
            .chars()
            .find(|c| !c.is_whitespace())
            .unwrap_or('?')
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .with_context(|| format!("failed to run `git {}`", args.join(" ")))?;
    if !out.status.success() {
        anyhow::bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// The repository root containing `start`, or `None` when outside a repo.
/// A missing repo is a supported state, not an error: baton still has a
/// conversation to summarize and a central state dir to write to.
pub fn repo_root(start: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(start)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

pub fn collect(root: &Path) -> Result<GitState> {
    let mut state = GitState {
        root: root.to_path_buf(),
        ..Default::default()
    };

    // A fresh repo with no commits has no HEAD, which is not a failure --
    // `baton pack` on the first session of a new project must still work.
    state.branch = git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    state.head = git(root, &["rev-parse", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    for line in git(root, &["status", "--porcelain=v1"])?.lines() {
        if line.len() < 4 {
            continue;
        }
        let (status, path) = line.split_at(2);
        let path = path.trim().to_string();
        if status == "??" {
            state.untracked.push(path.clone());
        }
        state.files.push(FileChange {
            status: status.to_string(),
            path,
            insertions: None,
            deletions: None,
        });
    }

    // Line counts for tracked changes. Untracked files are absent from
    // numstat by design; they stay listed with no counts rather than being
    // reported as empty.
    for line in git(root, &["diff", "HEAD", "--numstat"])
        .or_else(|_| git(root, &["diff", "--numstat"]))
        .unwrap_or_default()
        .lines()
    {
        let mut cols = line.split('\t');
        let (add, del, path) = match (cols.next(), cols.next(), cols.next()) {
            (Some(a), Some(d), Some(p)) => (a, d, p),
            _ => continue,
        };
        let add = add.parse::<u32>().ok();
        let del = del.parse::<u32>().ok();
        state.insertions += add.unwrap_or(0);
        state.deletions += del.unwrap_or(0);
        if let Some(f) = state.files.iter_mut().find(|f| f.path == path) {
            f.insertions = add;
            f.deletions = del;
        }
    }

    state.recent_commits = git(root, &["log", "-5", "--pretty=%h %s"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();

    Ok(state)
}

/// The full diff, for `--with-diff`. Capped by the caller: a 40k-line diff
/// pasted into a handoff defeats the purpose of handing off.
pub fn diff(root: &Path) -> Result<String> {
    git(root, &["diff", "HEAD"]).or_else(|_| git(root, &["diff"]))
}

/// Add `.baton/` to `.git/info/exclude` so the artifact never dirties
/// `git status`. info/exclude rather than `.gitignore`: the ignore rule is
/// this machine's business, not something to commit into a shared repo.
pub fn ensure_excluded(root: &Path) -> Result<bool> {
    let git_dir = git(root, &["rev-parse", "--git-dir"])?.trim().to_string();
    let git_dir = {
        let p = PathBuf::from(&git_dir);
        if p.is_absolute() {
            p
        } else {
            root.join(p)
        }
    };
    let info = git_dir.join("info");
    std::fs::create_dir_all(&info).with_context(|| format!("creating {}", info.display()))?;
    let exclude = info.join("exclude");
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    let entry = format!("/{}/", crate::paths::ARTIFACT_DIR);
    if current
        .lines()
        .any(|l| l.trim() == entry || l.trim() == ".baton" || l.trim() == ".baton/")
    {
        return Ok(false);
    }
    let mut next = current;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str("# baton handoff artifacts (added by `baton pack`)\n");
    next.push_str(&entry);
    next.push('\n');
    std::fs::write(&exclude, next).with_context(|| format!("writing {}", exclude.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_change_kind_reads_first_code_char() {
        let f = |s: &str| FileChange {
            status: s.to_string(),
            path: "x".into(),
            insertions: None,
            deletions: None,
        };
        assert_eq!(f("M ").kind(), 'M');
        assert_eq!(f(" M").kind(), 'M');
        assert_eq!(f("??").kind(), '?');
        assert_eq!(f("A ").kind(), 'A');
    }

    #[test]
    fn repo_root_is_none_outside_a_repo() {
        // /proc is never a git repo and always exists on Linux.
        assert!(repo_root(Path::new("/proc")).is_none());
    }
}
