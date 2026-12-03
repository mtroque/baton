//! Where baton reads harness state from, and where it writes handoffs to.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// In-repo artifact directory. Lives next to the code so a seeded agent can
/// be pointed at a relative path it has every reason to trust.
pub const ARTIFACT_DIR: &str = ".baton";
pub const ARTIFACT_NAME: &str = "handoff.md";

pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set, so harness session logs cannot be located")
}

pub fn claude_projects() -> Result<PathBuf> {
    Ok(home()?.join(".claude/projects"))
}

pub fn codex_sessions() -> Result<PathBuf> {
    Ok(home()?.join(".codex/sessions"))
}

/// The Antigravity *CLI* state root. `~/.config/Antigravity` is the editor
/// fork's state and a different product; do not read it here.
pub fn agy_root() -> Result<PathBuf> {
    Ok(home()?.join(".gemini/antigravity-cli"))
}

/// Claude Code encodes the session's cwd into a directory name by replacing
/// every path separator and dot with `-`: `/home/u/my.app` becomes
/// `-home-u-my-app`. The encoding is lossy (both `a.b` and `a-b` collapse to
/// `a-b`), so callers treat a hit here as a candidate and confirm against the
/// `cwd` field recorded inside the file.
pub fn claude_project_dir_name(cwd: &Path) -> String {
    let mut out = String::new();
    for ch in cwd.to_string_lossy().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    out
}

/// Central history directory, keyed by a hash of the repo path. Also the only
/// home a handoff gets when the working directory is not a git repo.
pub fn state_dir(root: &Path) -> Result<PathBuf> {
    Ok(home()?.join(".local/state/baton").join(repo_key(root)))
}

/// A stable, readable key for a path: last component plus a short hash, so
/// `~/.local/state/baton` stays browsable by eye.
pub fn repo_key(root: &Path) -> String {
    let leaf = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "root".to_string());
    let mut leaf: String = leaf
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    leaf.truncate(40);
    format!("{leaf}-{:016x}", fnv1a(root.to_string_lossy().as_bytes()))
}

/// FNV-1a, hand-rolled on purpose: `DefaultHasher` makes no stability promise
/// across toolchain versions, and a key that moves would orphan a user's
/// handoff history on a rustc bump.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_claude_project_dir() {
        assert_eq!(
            claude_project_dir_name(Path::new("/home/mtroque/baton")),
            "-home-mtroque-baton"
        );
        // Observed on disk: dots collapse to dashes like separators do.
        assert_eq!(
            claude_project_dir_name(Path::new("/home/mtroque/mtroque.dev")),
            "-home-mtroque-mtroque-dev"
        );
    }

    #[test]
    fn repo_key_is_stable_and_path_sensitive() {
        let a = repo_key(Path::new("/home/u/proj"));
        assert_eq!(a, repo_key(Path::new("/home/u/proj")));
        assert_ne!(a, repo_key(Path::new("/home/u/other")));
        assert!(a.starts_with("proj-"));
    }
}
