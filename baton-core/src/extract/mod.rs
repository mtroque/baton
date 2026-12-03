//! Per-harness session-log readers.
//!
//! Each module answers one question: given a working directory, what is the
//! most recent session this harness ran there, and what happened in it.

pub mod agy;
pub mod claude;
pub mod codex;

use std::path::Path;

use anyhow::Result;

use crate::agent::Agent;
use crate::session::Session;

/// Read the newest session `agent` ran in `cwd`, if there is one.
pub fn latest(agent: Agent, cwd: &Path) -> Result<Option<Session>> {
    match agent {
        Agent::Claude => claude::latest(cwd),
        Agent::Codex => codex::latest(cwd),
        Agent::Agy => agy::latest(cwd),
    }
}

/// The newest session in `cwd` across all three harnesses, which is baton's
/// best guess at "the harness I am being run from".
///
/// `BATON_HARNESS` overrides it: a hook knows exactly which harness invoked
/// it, and that beats a timestamp race between two agents in one repo.
pub fn detect(cwd: &Path) -> Result<Option<Session>> {
    if let Some(forced) = std::env::var("BATON_HARNESS")
        .ok()
        .filter(|s| !s.is_empty())
    {
        if let Ok(agent) = forced.parse::<Agent>() {
            return latest(agent, cwd);
        }
    }
    let mut best: Option<Session> = None;
    for agent in Agent::ALL {
        // One unreadable harness must not sink the whole pack: a missing
        // ~/.codex is the normal state for someone who only uses claude.
        let Ok(Some(session)) = latest(agent, cwd) else {
            continue;
        };
        let newer = best
            .as_ref()
            .map(|b| session.updated > b.updated)
            .unwrap_or(true);
        if newer {
            best = Some(session);
        }
    }
    Ok(best)
}

/// Newest-first list of files under `dir` matching `ext`, recursively.
pub(crate) fn files_by_mtime(dir: &Path, ext: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    walk(dir, ext, &mut found, 0);
    found.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    found.into_iter().map(|(_, p)| p).collect()
}

fn walk(
    dir: &Path,
    ext: &str,
    out: &mut Vec<(std::time::SystemTime, std::path::PathBuf)>,
    depth: usize,
) {
    // Codex nests sessions as YYYY/MM/DD; the cap keeps a surprise symlink
    // loop from turning `pack` into a filesystem crawl.
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            walk(&path, ext, out, depth + 1);
        } else if path.extension().is_some_and(|e| e == ext) {
            out.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), path));
        }
    }
}

pub(crate) fn read_lines(path: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(path)?;
    Ok(text.lines().map(str::to_string).collect())
}

/// Parse an RFC3339 timestamp, tolerating the trailing-`Z` and offset forms
/// all three harnesses mix.
pub(crate) fn parse_ts(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&chrono::Utc))
}

/// Does a tool result look like a failure? The three harnesses flag errors
/// inconsistently (claude has `is_error`, codex embeds an `exit_code` in JSON
/// text, agy carries a status), so the textual fallback has to be shared.
pub(crate) fn looks_like_failure(text: &str) -> bool {
    let head: String = text.chars().take(600).collect::<String>().to_lowercase();
    head.contains("\"exit_code\":1")
        || head.contains("\"exit_code\": 1")
        || head.contains("command not found")
        || head.contains("no such file or directory")
        || head.contains("permission denied")
        || head.contains("error[e")
        || head.contains("traceback (most recent call last)")
        || head.contains("fatal:")
        || head.contains("panicked at")
        || head.contains("test result: failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_heuristic_matches_real_shapes() {
        assert!(looks_like_failure("bash: cargo: command not found"));
        assert!(looks_like_failure("{\"exit_code\":1,\"out\":\"\"}"));
        assert!(looks_like_failure("error[E0433]: failed to resolve"));
        assert!(looks_like_failure("fatal: not a git repository"));
        assert!(!looks_like_failure("test result: ok. 12 passed"));
    }

    #[test]
    fn parses_both_timestamp_forms() {
        assert!(parse_ts("2026-12-03T14:28:39.468Z").is_some());
        assert!(parse_ts("2026-12-03T20:57:34+08:00").is_some());
        assert!(parse_ts("not a date").is_none());
    }
}
