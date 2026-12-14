//! Command-line surface. Kept thin over `baton-core::ops` so the CLI and
//! `baton mcp` share one implementation.

use std::path::PathBuf;

use baton_core::Agent;
use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "baton",
    version,
    about = "Hand working context between claude, codex, and agy",
    long_about = "Pack the current workspace and conversation into \
                  .baton/handoff.md, then launch another coding agent seeded \
                  with it."
)]
pub struct Cli {
    /// Operate on this directory instead of the current one.
    #[arg(long, short = 'C', global = true, value_name = "DIR")]
    pub dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Write or refresh the handoff brief.
    #[command(alias = "save")]
    Pack(PackArgs),

    /// Pack if needed, then launch the target agent seeded with the brief.
    To {
        /// claude, codex, or agy.
        agent: Agent,
        /// Extra instruction passed to the target agent verbatim.
        note: Vec<String>,
        /// Reuse the existing brief even if it is stale.
        #[arg(long, conflicts_with = "force_pack")]
        no_pack: bool,
        /// Always re-pack before launching, even if a fresh brief exists.
        #[arg(long)]
        force_pack: bool,
        /// Print the command instead of running it.
        #[arg(long)]
        dry_run: bool,
    },

    /// Print the current brief (or an archived one from `baton log`).
    Show {
        /// Print the artifact's path instead of its contents.
        #[arg(long)]
        path: bool,
        /// Read an archived brief by 1-based index (from `baton log`) or filename prefix.
        #[arg(long, value_name = "INDEX_OR_NAME")]
        archive: Option<String>,
    },

    /// Open the brief in $EDITOR.
    Edit,

    /// List archived briefs for this repo, newest first.
    Log {
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },

    /// Register the /baton command and PreCompact hooks in each harness.
    Install,

    /// Remove the /baton skills and PreCompact hooks installed by baton.
    Uninstall,

    /// Report context pressure for the active session in this directory.
    Watch {
        /// Warn at this percentage of the model's context window.
        #[arg(long, default_value_t = 90)]
        threshold: u8,
        /// Seconds between checks. Omit to check once and exit.
        #[arg(long, value_name = "SECONDS")]
        interval: Option<u64>,
    },

    /// Hook entry point: print the handoff reminder. Always exits 0.
    Remind {
        #[arg(long)]
        harness: Option<Agent>,
    },

    /// Run an MCP (Model Context Protocol) stdio server over JSON-RPC 2.0.
    Mcp,
}

#[derive(Args, Debug)]
pub struct PackArgs {
    /// Read agent-authored narrative sections from this file, or `-` for
    /// stdin. This is the in-session path and produces the best brief.
    #[arg(long, value_name = "FILE")]
    pub from_agent: Option<PathBuf>,

    /// Summarize the cold extraction through an agent subprocess, reusing
    /// that agent's existing auth. Defaults to the harness the session came
    /// from.
    #[arg(long, value_name = "AGENT", num_args = 0..=1, default_missing_value = "auto")]
    pub llm: Option<String>,

    /// How many recent turns to consider on the cold path.
    #[arg(long, default_value_t = 8)]
    pub turns: usize,

    /// Embed the diff in the brief, truncated to this many lines.
    #[arg(long, value_name = "LINES", num_args = 0..=1, default_missing_value = "400")]
    pub with_diff: Option<usize>,

    /// Title for the brief.
    #[arg(long)]
    pub title: Option<String>,

    /// Note carried into the brief header.
    #[arg(long)]
    pub note: Option<String>,

    /// Record an intended recipient in the header.
    #[arg(long, value_name = "AGENT")]
    pub to: Option<Agent>,

    /// Print the brief instead of writing it.
    #[arg(long)]
    pub stdout: bool,

    /// Print the git root, session log path, and pack mode used.
    #[arg(long)]
    pub explain: bool,
}
