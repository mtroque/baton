//! One normalized shape for three very different session logs.
//!
//! The three harnesses disagree about almost everything, including whether
//! model reasoning is even readable (codex encrypts it). Extraction therefore
//! promises only what all three can actually supply: user prompts, the final
//! assistant message of each turn, and tool failures.

use chrono::{DateTime, Utc};

use crate::agent::Agent;

#[derive(Debug, Clone)]
pub struct Session {
    pub agent: Agent,
    /// Session/thread/conversation id, as the harness spells it. Carried so a
    /// handoff can say where it came from and `--resume` is possible by hand.
    pub id: String,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub started: Option<DateTime<Utc>>,
    pub updated: Option<DateTime<Utc>>,
    pub turns: Vec<Turn>,
    pub usage: Option<crate::usage::ContextUsage>,
    /// Path the data was read from, so `baton pack --explain` can show it.
    pub source: String,
}

#[derive(Debug, Clone, Default)]
pub struct Turn {
    pub at: Option<DateTime<Utc>>,
    /// What the human asked. Harness-injected pseudo-user text (environment
    /// blocks, command stdout, tool results) is dropped during extraction.
    pub prompt: Option<String>,
    /// The last assistant message of the turn -- the closest thing any of
    /// these logs has to a stated conclusion.
    pub conclusion: Option<String>,
    pub tool_errors: Vec<ToolError>,
}

#[derive(Debug, Clone)]
pub struct ToolError {
    pub tool: String,
    /// First meaningful line of the failure, for the summary list.
    pub headline: String,
    /// Bounded excerpt, for the failed-attempts section.
    pub excerpt: String,
}

impl Session {
    /// Most recent turns first-to-last, limited to `n`, skipping turns that
    /// carry nothing worth transferring.
    pub fn recent_turns(&self, n: usize) -> Vec<&Turn> {
        let mut interesting: Vec<&Turn> = self
            .turns
            .iter()
            .filter(|t| t.prompt.is_some() || t.conclusion.is_some() || !t.tool_errors.is_empty())
            .collect();
        if interesting.len() > n {
            interesting.drain(..interesting.len() - n);
        }
        interesting
    }

    pub fn tool_errors(&self) -> impl Iterator<Item = &ToolError> {
        self.turns.iter().flat_map(|t| t.tool_errors.iter())
    }
}

/// Text the harness writes into the user role that the user never typed.
/// Including it would put `<environment_context>` blocks and command output
/// into the "recent decisions" section of every handoff.
pub fn is_synthetic_prompt(text: &str) -> bool {
    let t = text.trim_start();
    t.is_empty()
        || t.starts_with("<environment_context")
        || t.starts_with("<user_instructions")
        || t.starts_with("<system-reminder")
        || t.starts_with("<local-command-")
        || t.starts_with("<command-name")
        || t.starts_with("<command-message")
        || t.starts_with("<model_switch")
        || t.starts_with("<USER_SETTINGS_CHANGE")
        || t.starts_with("Caveat:")
        // The reminder the baton hook itself injects, which must never be
        // mistaken for a decision the user stated.
        || t.starts_with("<baton")
}

/// Collapse whitespace and cap length, so one runaway paste cannot blow up
/// the brief.
pub fn condense(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut blank = 0usize;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    let out = out.trim().to_string();
    truncate_chars(&out, max_chars)
}

/// Truncate on a character boundary, marking the cut so a reader knows the
/// text is partial rather than the thought being unfinished.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars).collect();
    let cut = kept
        .rfind(char::is_whitespace)
        .map(|i| &kept[..i])
        .unwrap_or(&kept);
    format!("{}  [...truncated]", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_harness_injected_user_text() {
        assert!(is_synthetic_prompt(
            "<environment_context>\n  <cwd>/x</cwd>"
        ));
        assert!(is_synthetic_prompt("<system-reminder>hi</system-reminder>"));
        assert!(is_synthetic_prompt(
            "Caveat: The messages below were generated"
        ));
        assert!(is_synthetic_prompt("   "));
        assert!(!is_synthetic_prompt("fix the codex parser"));
    }

    #[test]
    fn truncate_marks_the_cut_and_respects_char_boundaries() {
        let t = truncate_chars("héllo wörld this is long", 10);
        assert!(t.ends_with("[...truncated]"));
        assert!(t.chars().count() < 30);
        assert_eq!(truncate_chars("short", 10), "short");
    }

    #[test]
    fn condense_collapses_blank_runs() {
        assert_eq!(condense("a\n\n\n\nb", 100), "a\n\nb");
    }

    #[test]
    fn recent_turns_drops_empty_turns_and_keeps_the_tail() {
        let mut s = Session {
            agent: Agent::Claude,
            id: "x".into(),
            cwd: None,
            model: None,
            started: None,
            updated: None,
            turns: vec![],
            usage: None,
            source: String::new(),
        };
        for i in 0..5 {
            s.turns.push(Turn {
                prompt: Some(format!("p{i}")),
                ..Default::default()
            });
        }
        s.turns.push(Turn::default());
        let got: Vec<_> = s
            .recent_turns(2)
            .iter()
            .map(|t| t.prompt.clone().unwrap())
            .collect();
        assert_eq!(got, vec!["p3".to_string(), "p4".to_string()]);
    }
}
