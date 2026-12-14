//! Harness-agnostic core for `baton`: read working state and a coding agent's
//! own session log, and serialize both into one handoff brief.
//!
//! Both the `baton` CLI and `baton mcp` stdio server call into `ops` so they
//! share one implementation.

pub mod agent;
pub mod extract;
pub mod git;
pub mod handoff;
pub mod install;
pub mod mcp;
pub mod ops;
pub mod paths;
pub mod session;
pub mod usage;

pub use agent::Agent;
pub use handoff::Handoff;
pub use session::Session;
