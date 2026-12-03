//! The handoff artifact: structure, rendering, and round-tripping.
//!
//! Two sources feed one document. Facts come from `git` and the session log,
//! because an agent recalling its own diff from memory gets it wrong. Judgment
//! -- decisions, failed attempts, next steps -- comes from the agent that is
//! still running, because its context holds reasoning that was never written
//! to disk. Neither source is allowed to supply the other's half.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};

use crate::agent::Agent;
use crate::git::GitState;
use crate::session::{self, Session};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackMode {
    /// The running agent wrote the narrative.
    InSession,
    /// Reconstructed from logs after the fact.
    Cold,
    /// Cold extraction, then summarized by a model subprocess.
    ColdLlm,
    /// Hand-edited by the user.
    Manual,
}

impl PackMode {
    pub fn label(self) -> &'static str {
        match self {
            PackMode::InSession => "in-session",
            PackMode::Cold => "cold (log extraction)",
            PackMode::ColdLlm => "cold (log extraction + llm)",
            PackMode::Manual => "manual",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Handoff {
    pub title: String,
    pub from: Option<Agent>,
    pub from_model: Option<String>,
    pub to: Option<Agent>,
    pub session_id: Option<String>,
    pub note: Option<String>,
    pub goal: Option<String>,
    /// Rendered "Current state" lines. Always regenerated from git, never
    /// carried over from a previous pack -- a stale diff is worse than none.
    pub state: Option<GitState>,
    pub decisions: Vec<String>,
    pub failed: Vec<String>,
    pub next_steps: Vec<String>,
    pub verify: Vec<String>,
    pub open_questions: Vec<String>,
    /// Optional inline diff, capped by the caller.
    pub diff: Option<String>,
    /// How this brief was produced, shown in the header so a reader knows
    /// whether the narrative came from a live agent or from log archaeology.
    pub mode: Option<PackMode>,
}

impl Handoff {
    /// Deterministic reconstruction from whatever the logs hold. This is the
    /// cold path: no model involved, no network, no API key.
    pub fn from_session(session: Option<&Session>, state: Option<GitState>, turns: usize) -> Self {
        let mut h = Handoff {
            state,
            from: session.map(|s| s.agent),
            from_model: session.and_then(|s| s.model.clone()),
            session_id: session.map(|s| s.id.clone()),
            ..Default::default()
        };
        let Some(session) = session else {
            return h;
        };

        let recent = session.recent_turns(turns);
        // The first prompt of the window is the closest thing a log has to a
        // stated goal. Only its opening paragraph: a long prompt carries
        // specs, constraints and asides, and pasting all of it under "Goal"
        // buries the one sentence a reader needs.
        if let Some(first) = recent.first().and_then(|t| t.prompt.as_ref()) {
            let lead = first
                .split("\n\n")
                .next()
                .unwrap_or(first)
                .trim()
                .to_string();
            h.goal = Some(session::truncate_chars(&lead, 400));
        }
        for turn in &recent {
            if let Some(c) = &turn.conclusion {
                h.decisions.push(session::truncate_chars(c, 600));
            }
        }
        // Dedupe by headline: one broken command retried five times is one
        // failed attempt, not five.
        let mut seen = Vec::new();
        for err in session.tool_errors() {
            if seen.contains(&err.headline) {
                continue;
            }
            seen.push(err.headline.clone());
            h.failed
                .push(format!("`{}` failed: {}", err.tool, err.headline));
        }
        h
    }

    /// Overlay agent-authored narrative onto extracted facts. Only the
    /// judgment sections are taken from the agent; `state` stays as collected.
    pub fn merge_narrative(&mut self, other: Handoff) {
        if !other.title.is_empty() {
            self.title = other.title;
        }
        for (mine, theirs) in [(&mut self.goal, other.goal), (&mut self.note, other.note)] {
            if theirs.is_some() {
                *mine = theirs;
            }
        }
        for (mine, theirs) in [
            (&mut self.decisions, other.decisions),
            (&mut self.failed, other.failed),
            (&mut self.next_steps, other.next_steps),
            (&mut self.verify, other.verify),
            (&mut self.open_questions, other.open_questions),
        ] {
            if !theirs.is_empty() {
                *mine = theirs;
            }
        }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let title = if self.title.is_empty() {
            "Handoff"
        } else {
            &self.title
        };
        let _ = writeln!(out, "# Handoff: {title}");

        let from = match (&self.from, &self.from_model) {
            (Some(a), Some(m)) => format!("{a} ({m})"),
            (Some(a), None) => a.to_string(),
            _ => "unknown".to_string(),
        };
        let to = self
            .to
            .map(|a| a.to_string())
            .unwrap_or_else(|| "(unsent)".to_string());
        let _ = writeln!(
            out,
            "from {from} \u{2192} {to}  \u{b7}  {}  \u{b7}  pack: {}",
            Local::now().format("%Y-%m-%d %H:%M"),
            self.pack_mode_label()
        );

        if let Some(note) = &self.note {
            let _ = writeln!(out, "\n> {}", note.replace('\n', " "));
        }

        section(&mut out, "Goal", self.goal.as_deref());

        if let Some(state) = &self.state {
            let _ = writeln!(out, "\n## Current state");
            let _ = writeln!(out, "{}", render_state(state));
        }

        // Cold extraction cannot tell a decision from a status report -- it
        // is reading the last message of each turn. Say which it is rather
        // than labelling a summary as a decision the agent never made.
        let decisions_heading = match self.mode {
            Some(PackMode::Cold) => "Recent conclusions (extracted, unreviewed)",
            _ => "Decisions",
        };
        list(&mut out, decisions_heading, &self.decisions, Bullet::Dash);
        list(
            &mut out,
            "Failed attempts (don't repeat)",
            &self.failed,
            Bullet::Number,
        );
        list(&mut out, "Next steps", &self.next_steps, Bullet::Checkbox);
        list(&mut out, "Verify", &self.verify, Bullet::Dash);
        list(
            &mut out,
            "Open questions",
            &self.open_questions,
            Bullet::Dash,
        );

        if let Some(diff) = &self.diff {
            let _ = writeln!(out, "\n## Diff\n\n```diff\n{}\n```", diff.trim_end());
        }

        if let Some(id) = &self.session_id {
            if !id.is_empty() {
                let _ = writeln!(
                    out,
                    "\n<!-- baton: source session {id} ({}) -->",
                    self.from.map(|a| a.label()).unwrap_or("unknown")
                );
            }
        }
        out
    }

    fn pack_mode_label(&self) -> &'static str {
        self.mode.unwrap_or(PackMode::Cold).label()
    }

    /// Parse the subset of the template an agent is asked to produce. Headings
    /// are matched case-insensitively on their first word so that a model
    /// writing "## Next Steps" or "## Next steps (remaining)" still lands in
    /// the right bucket -- strict matching here would silently drop content.
    pub fn parse_markdown(text: &str) -> Handoff {
        let mut h = Handoff::default();
        let mut current = String::new();
        let mut buffer: Vec<String> = Vec::new();

        let flush = |h: &mut Handoff, key: &str, buf: &mut Vec<String>| {
            let body = buf.join("\n").trim().to_string();
            buf.clear();
            if body.is_empty() {
                return;
            }
            match key {
                "goal" => h.goal = Some(body),
                "note" => h.note = Some(body),
                "decisions" => h.decisions = split_items(&body),
                "failed" => h.failed = split_items(&body),
                "next" => h.next_steps = split_items(&body),
                "verify" => h.verify = split_items(&body),
                "open" => h.open_questions = split_items(&body),
                _ => {}
            }
        };

        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("# ") {
                flush(&mut h, &current, &mut buffer);
                current.clear();
                h.title = rest.trim_start_matches("Handoff:").trim().to_string();
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("## ") {
                flush(&mut h, &current, &mut buffer);
                current = heading_key(rest);
                continue;
            }
            buffer.push(line.to_string());
        }
        flush(&mut h, &current, &mut buffer);
        h
    }

    /// Write to the repo artifact path and drop a timestamped copy into the
    /// central history. The in-repo file is what agents read; the history is
    /// what lets you recover the brief you packed two switches ago.
    pub fn write(&self, root: &Path, in_repo: bool) -> Result<WriteResult> {
        let body = self.render();
        let state = crate::paths::state_dir(root)?;
        std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
        let archived = state.join(format!(
            "handoff-{}.md",
            Utc::now().format("%Y%m%dT%H%M%SZ")
        ));
        std::fs::write(&archived, &body)?;

        let artifact = if in_repo {
            let dir = root.join(crate::paths::ARTIFACT_DIR);
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            let path = dir.join(crate::paths::ARTIFACT_NAME);
            std::fs::write(&path, &body)?;
            path
        } else {
            let path = state.join(crate::paths::ARTIFACT_NAME);
            std::fs::write(&path, &body)?;
            path
        };
        Ok(WriteResult { artifact, archived })
    }
}

#[derive(Debug)]
pub struct WriteResult {
    pub artifact: PathBuf,
    pub archived: PathBuf,
}

/// Normalize a heading to the bucket it feeds.
fn heading_key(heading: &str) -> String {
    let lower = heading.trim().to_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    match first {
        "goal" | "objective" => "goal",
        "note" | "handoff" => "note",
        "decisions" | "decision" => "decisions",
        "failed" | "failures" | "dead" => "failed",
        "next" | "todo" | "remaining" => "next",
        "verify" | "verification" | "testing" => "verify",
        "open" | "questions" | "unknowns" => "open",
        _ => "",
    }
    .to_string()
}

/// Split a section body into items, accepting `-`, `*`, `1.` and checkbox
/// forms, and treating a bare paragraph as a single item.
fn split_items(body: &str) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let stripped = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .map(str::to_string)
            .or_else(|| {
                // `1.` / `2)` ordered items. Byte indexing is safe because
                // the prefix matched here is ASCII digits only.
                let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
                if digits == 0 {
                    return None;
                }
                let rest = t[digits..].trim_start_matches(['.', ')']);
                if rest.len() == t.len() - digits {
                    return None; // a bare number, not a list marker
                }
                Some(rest.trim_start().to_string())
            });
        match stripped {
            Some(s) => {
                let s = s
                    .trim_start_matches("[ ]")
                    .trim_start_matches("[x]")
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    items.push(s);
                }
            }
            // Continuation of the previous bullet keeps its indentation
            // meaning rather than becoming a separate item.
            None => match items.last_mut() {
                Some(last) => {
                    last.push(' ');
                    last.push_str(t);
                }
                None => items.push(t.to_string()),
            },
        }
    }
    items
}

enum Bullet {
    Dash,
    Number,
    Checkbox,
}

fn section(out: &mut String, heading: &str, body: Option<&str>) {
    let Some(body) = body.map(str::trim).filter(|b| !b.is_empty()) else {
        return;
    };
    let _ = writeln!(out, "\n## {heading}\n{body}");
}

fn list(out: &mut String, heading: &str, items: &[String], bullet: Bullet) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n## {heading}");
    for (i, item) in items.iter().enumerate() {
        let item = item.trim();
        match bullet {
            Bullet::Dash => {
                let _ = writeln!(out, "- {item}");
            }
            Bullet::Number => {
                let _ = writeln!(out, "{}. {item}", i + 1);
            }
            Bullet::Checkbox => {
                let _ = writeln!(out, "{}. [ ] {item}", i + 1);
            }
        }
    }
}

/// `branch @ sha`, a counted summary, and one line per changed file.
pub fn render_state(state: &GitState) -> String {
    let mut out = String::new();
    let branch = state.branch.as_deref().unwrap_or("(detached)");
    match &state.head {
        Some(head) => {
            let _ = write!(out, "branch `{branch}` @ {head}");
        }
        None => {
            let _ = write!(out, "branch `{branch}` (no commits yet)");
        }
    }
    let _ = writeln!(
        out,
        " \u{b7} {} file{} changed, +{} \u{2212}{}",
        state.files.len(),
        if state.files.len() == 1 { "" } else { "s" },
        state.insertions,
        state.deletions
    );
    for f in &state.files {
        let counts = match (f.insertions, f.deletions) {
            (Some(a), Some(d)) => format!("(+{a} \u{2212}{d})"),
            // Untracked files never appear in numstat; say so instead of
            // implying a zero-line change.
            _ if f.kind() == '?' => "(untracked)".to_string(),
            _ => String::new(),
        };
        let _ = writeln!(out, "- {} {} {}", f.kind(), f.path, counts);
    }
    if !state.recent_commits.is_empty() {
        let _ = writeln!(out, "\nrecent commits:");
        for c in &state.recent_commits {
            let _ = writeln!(out, "- {c}");
        }
    }
    out.trim_end().to_string()
}

/// Timestamp helper for callers that render their own headers.
pub fn local_stamp(ts: DateTime<Utc>) -> String {
    ts.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::FileChange;

    fn change(status: &str, path: &str, ins: Option<u32>, del: Option<u32>) -> FileChange {
        FileChange {
            status: status.into(),
            path: path.into(),
            insertions: ins,
            deletions: del,
        }
    }

    #[test]
    fn parses_the_template_an_agent_is_asked_to_write() {
        let text = "\
# Handoff: wire up the codex parser

## Goal
Ship pack so a handoff survives a rate limit.

## Decisions
- Read agy's transcript.jsonl, not conversations/*.db
  because the .db has no shipped schema
- Filter codex rollouts on session_meta.cwd

## Failed attempts (don't repeat)
1. Hand-rolled proto walker -- field numbers shift

## Next steps
1. [ ] implement codex task_complete mapping
2. [ ] dedupe tool-error extraction

## Verify
- `cargo test` -- 29 pass

## Open questions
- should pack redact env values?
";
        let h = Handoff::parse_markdown(text);
        assert_eq!(h.title, "wire up the codex parser");
        assert!(h.goal.unwrap().starts_with("Ship pack"));
        assert_eq!(h.decisions.len(), 2);
        // A wrapped bullet stays one item rather than splitting in two.
        assert!(h.decisions[0].contains("no shipped schema"));
        assert_eq!(h.failed.len(), 1);
        assert_eq!(h.next_steps.len(), 2);
        assert_eq!(h.next_steps[0], "implement codex task_complete mapping");
        assert_eq!(h.verify.len(), 1);
        assert_eq!(h.open_questions.len(), 1);
    }

    #[test]
    fn tolerates_heading_variations() {
        let h = Handoff::parse_markdown("## Next Steps (remaining)\n- do it\n## Objective\nwin");
        assert_eq!(h.next_steps, vec!["do it".to_string()]);
        assert_eq!(h.goal.as_deref(), Some("win"));
    }

    #[test]
    fn merge_keeps_facts_and_takes_narrative() {
        let mut base = Handoff {
            state: Some(GitState {
                insertions: 10,
                ..Default::default()
            }),
            decisions: vec!["extracted".into()],
            ..Default::default()
        };
        base.merge_narrative(Handoff {
            decisions: vec!["authored".into()],
            ..Default::default()
        });
        assert_eq!(base.decisions, vec!["authored".to_string()]);
        // git facts are never overwritten by the agent's narrative
        assert_eq!(base.state.unwrap().insertions, 10);
    }

    #[test]
    fn merge_does_not_erase_sections_the_agent_omitted() {
        let mut base = Handoff {
            failed: vec!["cargo missing".into()],
            ..Default::default()
        };
        base.merge_narrative(Handoff::default());
        assert_eq!(base.failed, vec!["cargo missing".to_string()]);
    }

    #[test]
    fn cold_mode_labels_conclusions_honestly() {
        let h = Handoff {
            mode: Some(PackMode::Cold),
            decisions: vec!["ran the tests".into()],
            ..Default::default()
        };
        assert!(h
            .render()
            .contains("Recent conclusions (extracted, unreviewed)"));
        let warm = Handoff {
            mode: Some(PackMode::InSession),
            decisions: vec!["chose jsonl".into()],
            ..Default::default()
        };
        assert!(warm.render().contains("## Decisions"));
    }

    #[test]
    fn untracked_files_are_not_rendered_as_zero_line_changes() {
        let state = GitState {
            files: vec![
                change("??", "new.rs", None, None),
                change("M ", "old.rs", Some(3), Some(1)),
            ],
            ..Default::default()
        };
        let rendered = render_state(&state);
        assert!(rendered.contains("? new.rs (untracked)"));
        assert!(rendered.contains("M old.rs (+3"));
    }

    #[test]
    fn empty_sections_are_omitted_entirely() {
        let rendered = Handoff {
            title: "x".into(),
            ..Default::default()
        }
        .render();
        assert!(!rendered.contains("## Next steps"));
        assert!(!rendered.contains("## Goal"));
    }
}
