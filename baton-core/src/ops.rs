//! Reusable high-level operations shared by the CLI and `baton mcp`.
//!
//! Keeping these here rather than in the `baton` binary crate ensures that
//! both the CLI and the MCP stdio server run the exact same logic for packing,
//! freshness checks, reading briefs, listing history, and watching context
//! pressure.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context, Result};

use crate::agent::Agent;
use crate::handoff::{Handoff, PackMode};
use crate::usage::ContextUsage;
use crate::{extract, git, paths};

/// Grace window during which an in-session or hand-edited brief is reused by
/// `baton to` rather than overwritten with a cold log dump.
///
/// When an agent runs `/baton`, it writes `.baton/handoff.md` and then emits
/// its final reply a few seconds later (updating the session log). Re-packing
/// cold on `baton to` would silently destroy the richer agent-authored brief.
const WARM_FRESH_SECS: u64 = 10 * 60;

/// Shorter grace window for cold-extracted briefs so a rapid `baton pack`
/// followed by `baton to` avoids redundant work without hiding newer changes.
const COLD_FRESH_SECS: u64 = 60;

/// Options for [`pack`].
#[derive(Debug, Clone)]
pub struct PackOptions {
    /// Agent-authored narrative markdown (the in-session path).
    pub narrative: Option<String>,
    /// Summarize the cold extraction through an agent CLI (`"auto"` or an
    /// agent name). Ignored when `narrative` is provided.
    pub llm: Option<String>,
    /// Number of recent turns to consider on the cold path.
    pub turns: usize,
    /// Embed the git diff, truncated to this many lines.
    pub with_diff: Option<usize>,
    /// Override the brief's title.
    pub title: Option<String>,
    /// Optional note carried into the header.
    pub note: Option<String>,
    /// Intended recipient recorded in the header.
    pub to: Option<Agent>,
    /// Render the brief without writing files or touching `.git/info/exclude`.
    pub dry_run: bool,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            narrative: None,
            llm: None,
            turns: 8,
            with_diff: None,
            title: None,
            note: None,
            to: None,
            dry_run: false,
        }
    }
}

/// Result of [`pack`], carrying both the rendered brief and provenance
/// metadata for CLI output, `--explain`, and MCP responses.
#[derive(Debug)]
pub struct PackOutcome {
    pub handoff: Handoff,
    pub rendered: String,
    pub artifact: Option<PathBuf>,
    pub archived: Option<PathBuf>,
    pub excluded_added: bool,
    pub exclude_error: Option<String>,
    pub llm_error: Option<String>,
    pub root: PathBuf,
    pub in_repo: bool,
    pub session_agent: Option<Agent>,
    pub session_id: Option<String>,
    pub session_source: Option<String>,
}

/// Repo root if we are in one, else the directory itself. Not being in a git
/// repo is a supported state: there is still a conversation to summarize.
pub fn context_root(cwd: &Path) -> (PathBuf, bool) {
    match git::repo_root(cwd) {
        Some(root) => (root, true),
        None => (cwd.to_path_buf(), false),
    }
}

/// Where the live handoff brief lives for `root`.
pub fn artifact_path(root: &Path, in_repo: bool) -> Result<PathBuf> {
    Ok(if in_repo {
        root.join(paths::ARTIFACT_DIR).join(paths::ARTIFACT_NAME)
    } else {
        paths::state_dir(root)?.join(paths::ARTIFACT_NAME)
    })
}

/// Build, render, and (unless `dry_run`) write a handoff brief for `cwd`.
pub fn pack(cwd: &Path, opts: PackOptions) -> Result<PackOutcome> {
    let (root, in_repo) = context_root(cwd);
    let state = if in_repo {
        git::collect(&root).ok()
    } else {
        None
    };
    let session = extract::detect(cwd).unwrap_or(None);

    let mut brief = Handoff::from_session(session.as_ref(), state, opts.turns);
    brief.mode = Some(PackMode::Cold);
    brief.to = opts.to;

    let mut llm_error = None;
    if let Some(text) = opts.narrative {
        if text.trim().is_empty() {
            bail!("agent narrative input was empty; nothing to merge");
        }
        brief.merge_narrative(Handoff::parse_markdown(&text));
        brief.mode = Some(PackMode::InSession);
    } else if let Some(which) = opts.llm {
        // Cold path, borrowing an agent's auth rather than an API key.
        let agent = resolve_llm_agent(&which, session.as_ref().map(|s| s.agent))?;
        match summarize_with(agent, &brief) {
            Ok(narrative) => {
                brief.merge_narrative(Handoff::parse_markdown(&narrative));
                brief.mode = Some(PackMode::ColdLlm);
            }
            // A failed summarizer must not lose the deterministic brief --
            // that is the half that is always available.
            Err(err) => llm_error = Some(format!("{err:#}")),
        }
    }

    if let Some(title) = opts.title {
        brief.title = title;
    }
    if brief.title.is_empty() {
        brief.title = root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "working session".into());
    }
    if let Some(note) = opts.note {
        brief.note = Some(note);
    }
    if let Some(limit) = opts.with_diff {
        if in_repo {
            if let Ok(text) = git::diff(&root) {
                let mut lines: Vec<&str> = text.lines().collect();
                let total = lines.len();
                lines.truncate(limit);
                let mut body = lines.join("\n");
                if total > limit {
                    body.push_str(&format!("\n... {} more lines", total - limit));
                }
                brief.diff = Some(body);
            }
        }
    }

    let rendered = brief.render();
    let mut excluded_added = false;
    let mut exclude_error = None;
    let mut artifact = None;
    let mut archived = None;

    if !opts.dry_run {
        if in_repo {
            match git::ensure_excluded(&root) {
                Ok(added) => excluded_added = added,
                Err(err) => exclude_error = Some(format!("{err:#}")),
            }
        }
        let written = brief.write(&root, in_repo)?;
        artifact = Some(written.artifact);
        archived = Some(written.archived);
    }

    Ok(PackOutcome {
        handoff: brief,
        rendered,
        artifact,
        archived,
        excluded_added,
        exclude_error,
        llm_error,
        root,
        in_repo,
        session_agent: session.as_ref().map(|s| s.agent),
        session_id: session.as_ref().map(|s| s.id.clone()),
        session_source: session.map(|s| s.source),
    })
}

/// Detect the [`PackMode`] recorded in a rendered brief's header line.
pub fn brief_mode(text: &str) -> Option<PackMode> {
    let header = text.lines().nth(1)?;
    let (_, rest) = header.split_once("pack:")?;
    let label = rest.trim();
    if label == PackMode::InSession.label() {
        Some(PackMode::InSession)
    } else if label == PackMode::ColdLlm.label() {
        Some(PackMode::ColdLlm)
    } else if label == PackMode::Cold.label() {
        Some(PackMode::Cold)
    } else if label == PackMode::Manual.label() {
        Some(PackMode::Manual)
    } else {
        None
    }
}

/// Whether an existing brief at `artifact` is recent enough that `baton to`
/// should reuse it rather than overwriting it with a cold pack.
pub fn brief_is_fresh(artifact: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(artifact) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return false;
    };
    let age = SystemTime::now()
        .duration_since(mtime)
        .unwrap_or(Duration::ZERO);
    let mode = std::fs::read_to_string(artifact)
        .ok()
        .and_then(|text| brief_mode(&text));
    let max_age = match mode {
        Some(PackMode::InSession) | Some(PackMode::Manual) => Duration::from_secs(WARM_FRESH_SECS),
        Some(PackMode::Cold) | Some(PackMode::ColdLlm) | None => {
            Duration::from_secs(COLD_FRESH_SECS)
        }
    };
    age <= max_age
}

/// One entry from `~/.local/state/baton/<repo-key>/`.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub filename: String,
    pub path: PathBuf,
    pub title: String,
}

/// List archived briefs for `cwd`, newest first.
pub fn list_log(cwd: &Path, limit: usize) -> Result<Vec<LogEntry>> {
    let (root, _) = context_root(cwd);
    let dir = paths::state_dir(&root)?;
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .with_context(|| format!("no handoff history at {}", dir.display()))?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("handoff-"))
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    Ok(entries
        .into_iter()
        .take(limit)
        .map(|entry| {
            let path = entry.path();
            let filename = entry.file_name().to_string_lossy().to_string();
            let title = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| {
                    t.lines()
                        .next()
                        .map(|l| l.trim_start_matches("# ").to_string())
                })
                .unwrap_or_default();
            LogEntry {
                filename,
                path,
                title,
            }
        })
        .collect())
}

/// Read either the active brief or an archived brief selected by 1-based index
/// (from `baton log`, newest = `1`) or filename / prefix.
pub fn read_brief(cwd: &Path, archive: Option<&str>) -> Result<(PathBuf, String)> {
    let (root, in_repo) = context_root(cwd);
    let path = match archive {
        None => artifact_path(&root, in_repo)?,
        Some(selector) => resolve_archive(&root, selector)?,
    };
    let body = std::fs::read_to_string(&path)
        .with_context(|| format!("no brief at {} -- run `baton pack` first", path.display()))?;
    Ok((path, body))
}

fn resolve_archive(root: &Path, selector: &str) -> Result<PathBuf> {
    let entries = list_log(root, usize::MAX)?;
    if entries.is_empty() {
        bail!("no archived briefs found for {}", root.display());
    }
    if let Ok(index) = selector.parse::<usize>() {
        if index >= 1 && index <= entries.len() {
            return Ok(entries[index - 1].path.clone());
        }
        bail!("archive index {index} out of range (1..={})", entries.len());
    }
    if let Some(found) = entries
        .iter()
        .find(|e| e.filename == selector || e.filename.starts_with(selector))
    {
        return Ok(found.path.clone());
    }
    bail!("no archived brief matching `{selector}`")
}

/// Snapshot of context-window pressure for `baton watch` and `baton_watch`.
#[derive(Debug, Clone)]
pub struct WatchStatus {
    pub agent: Option<Agent>,
    pub session_id: Option<String>,
    pub source: Option<String>,
    pub usage: Option<ContextUsage>,
    pub over_threshold: bool,
    pub threshold_pct: u8,
}

/// Read current context-window pressure for the active session in `cwd`.
pub fn watch_once(cwd: &Path, threshold_pct: u8) -> Result<WatchStatus> {
    let threshold = f64::from(threshold_pct.min(100)) / 100.0;
    match extract::detect(cwd)? {
        Some(session) => {
            let over = session.usage.is_some_and(|u| u.over(threshold));
            Ok(WatchStatus {
                agent: Some(session.agent),
                session_id: Some(session.id),
                source: Some(session.source),
                usage: session.usage,
                over_threshold: over,
                threshold_pct,
            })
        }
        None => Ok(WatchStatus {
            agent: None,
            session_id: None,
            source: None,
            usage: None,
            over_threshold: false,
            threshold_pct,
        }),
    }
}

/// Look up `program` on `PATH`.
pub fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

fn which_installed(agent: Agent) -> bool {
    which(agent.program()).is_some()
}

fn resolve_llm_agent(which_agent: &str, from: Option<Agent>) -> Result<Agent> {
    if which_agent != "auto" {
        return which_agent.parse::<Agent>().map_err(anyhow::Error::msg);
    }
    // Prefer the harness that produced the session, then anything installed.
    if let Some(a) = from.filter(|a| which_installed(*a)) {
        return Ok(a);
    }
    Agent::ALL
        .into_iter()
        .find(|a| which_installed(*a))
        .context("no agent CLI found on PATH to summarize with")
}

/// Ask an already-authenticated agent CLI to turn the deterministic brief
/// into narrative sections. No API key: it reuses that CLI's own login.
fn summarize_with(agent: Agent, brief: &Handoff) -> Result<String> {
    let prompt = format!(
        "Below is a mechanically extracted record of a coding session. Rewrite \
         it as a handoff brief for another coding agent, using exactly these \
         markdown headings and omitting any you cannot fill honestly: \
         `## Goal`, `## Decisions`, `## Failed attempts (don't repeat)`, \
         `## Next steps`, `## Verify`, `## Open questions`. Do not invent \
         facts, do not restate the diff, and output only the markdown.\n\n\
         ---\n{}",
        brief.render()
    );
    let out = Command::new(agent.program())
        .args(agent.print_argv(&prompt))
        .output()
        .with_context(|| format!("running {}", agent.program()))?;
    if !out.status.success() {
        bail!(
            "{} exited with {}: {}",
            agent.program(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_mode_round_trips_all_variants() {
        for mode in [
            PackMode::InSession,
            PackMode::Cold,
            PackMode::ColdLlm,
            PackMode::Manual,
        ] {
            let h = Handoff {
                title: "test".into(),
                mode: Some(mode),
                ..Default::default()
            };
            assert_eq!(brief_mode(&h.render()), Some(mode));
        }
    }

    #[test]
    fn fresh_in_session_brief_is_detected_as_fresh() {
        let dir = std::env::temp_dir().join(format!("baton-ops-{}-fresh", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("handoff.md");
        let h = Handoff {
            title: "t".into(),
            mode: Some(PackMode::InSession),
            ..Default::default()
        };
        std::fs::write(&f, h.render()).unwrap();
        assert!(brief_is_fresh(&f));
        assert!(!brief_is_fresh(&dir.join("missing.md")));
        std::fs::remove_dir_all(&dir).ok();
    }
}
