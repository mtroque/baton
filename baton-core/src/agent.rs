//! The three agent CLIs baton hands off between, and how to launch each one.
//!
//! Every flag here was read off `--help` on this machine; the comments record
//! the ones that are counter-intuitive, because getting them wrong silently
//! degrades a handoff into a one-shot print instead of a live session.

use std::ffi::OsString;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    /// Claude Code, `claude`.
    Claude,
    /// OpenAI Codex CLI, `codex`.
    Codex,
    /// Google Antigravity CLI, `agy`. Not the Antigravity editor, which
    /// happens to share the `agy` alias.
    Agy,
}

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Agy];

    /// The executable name, looked up on `PATH`.
    pub fn program(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "agy",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "agy",
        }
    }

    /// Argv that starts an *interactive* session with `seed` already
    /// submitted as the first prompt.
    ///
    /// claude and codex take the prompt positionally. `agy` does not: its
    /// `--prompt` is an alias for `--print` (one-shot, exits), so seeding an
    /// interactive session requires `-i` / `--prompt-interactive`. Using
    /// `--prompt` there would drop you back at a shell after one turn.
    pub fn interactive_argv(self, seed: &str) -> Vec<OsString> {
        match self {
            Agent::Claude | Agent::Codex => vec![seed.into()],
            Agent::Agy => vec!["--prompt-interactive".into(), seed.into()],
        }
    }

    /// Argv for a non-interactive single turn, used by `pack --llm` to borrow
    /// an agent's existing auth instead of asking for an API key.
    pub fn print_argv(self, prompt: &str) -> Vec<OsString> {
        match self {
            Agent::Claude => vec!["-p".into(), prompt.into()],
            // `exec` is codex's non-interactive mode; bare `codex <prompt>`
            // would open the TUI and block forever under a pipe.
            Agent::Codex => vec!["exec".into(), prompt.into()],
            Agent::Agy => vec!["--print".into(), prompt.into()],
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for Agent {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "cc" => Ok(Agent::Claude),
            "codex" | "openai" => Ok(Agent::Codex),
            "agy" | "antigravity" | "gemini" => Ok(Agent::Agy),
            other => Err(format!(
                "unknown agent `{other}` (expected claude, codex, or agy)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_seeds_interactively_not_via_print_alias() {
        let argv = Agent::Agy.interactive_argv("read .baton/handoff.md");
        assert_eq!(argv[0], OsString::from("--prompt-interactive"));
        assert!(!argv.contains(&OsString::from("--prompt")));
    }

    #[test]
    fn positional_seed_for_claude_and_codex() {
        assert_eq!(
            Agent::Claude.interactive_argv("go"),
            vec![OsString::from("go")]
        );
        assert_eq!(
            Agent::Codex.interactive_argv("go"),
            vec![OsString::from("go")]
        );
    }

    #[test]
    fn codex_print_uses_exec() {
        assert_eq!(Agent::Codex.print_argv("x")[0], OsString::from("exec"));
    }

    #[test]
    fn parses_aliases() {
        assert_eq!("CLAUDE".parse::<Agent>().unwrap(), Agent::Claude);
        assert_eq!("antigravity".parse::<Agent>().unwrap(), Agent::Agy);
        assert!("cursor".parse::<Agent>().is_err());
    }
}
