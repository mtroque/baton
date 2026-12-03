//! Harness-agnostic core for `baton`: read working state and a coding agent's
//! own session log, and serialize both into one handoff brief.
//!
//! The binary crate is a thin shell over this so that a `baton mcp` stdio
//! server can expose the same operations later without a second
//! implementation.

pub mod agent;
pub mod extract;
pub mod git;
pub mod handoff;
pub mod install;
pub mod paths;
pub mod session;
pub mod usage;

pub use agent::Agent;
pub use handoff::Handoff;
pub use session::Session;
