//! `baton` -- hand working context from one coding agent to another.

mod cli;
mod commands;

use anyhow::Result;
use clap::Parser;

fn main() -> Result<()> {
    let args = cli::Cli::parse();
    // Errors print as `baton: <chain>` rather than a Rust backtrace: this
    // runs inside other agents' hooks, where a panic is noise.
    if let Err(err) = commands::run(args) {
        eprintln!("baton: {err:#}");
        std::process::exit(1);
    }
    Ok(())
}
