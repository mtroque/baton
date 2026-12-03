//! Subcommand implementations. Thin: everything reusable lives in
//! `baton-core` so a future `baton mcp` exposes the same behaviour.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use baton_core::agent::Agent;
use baton_core::handoff::{Handoff, PackMode};
use baton_core::{extract, git, handoff, install, paths};

use crate::cli::{Cli, Command as Cmd, PackArgs};

pub fn run(cli: Cli) -> Result<()> {
    let cwd = match cli.dir {
        Some(d) => d
            .canonicalize()
            .with_context(|| format!("{}", d.display()))?,
        None => std::env::current_dir()?,
    };
    match cli.command {
        Cmd::Pack(args) => pack(&cwd, args).map(|_| ()),
        Cmd::To {
            agent,
            note,
            no_pack,
            dry_run,
        } => handoff_to(&cwd, agent, note.join(" "), no_pack, dry_run),
        Cmd::Show { path } => show(&cwd, path),
        Cmd::Edit => edit(&cwd),
        Cmd::Log { limit } => log(&cwd, limit),
        Cmd::Install { threshold } => do_install(threshold),
        Cmd::Watch {
            threshold,
            interval,
        } => watch(&cwd, threshold, interval),
        Cmd::Remind { harness } => remind(&cwd, harness),
    }
}

/// Repo root if we are in one, else the directory itself. Not being in a git
/// repo is a supported state: there is still a conversation to summarize.
fn context_root(cwd: &Path) -> (PathBuf, bool) {
    match git::repo_root(cwd) {
        Some(root) => (root, true),
        None => (cwd.to_path_buf(), false),
    }
}

fn pack(cwd: &Path, args: PackArgs) -> Result<PathBuf> {
    let (root, in_repo) = context_root(cwd);
    let state = if in_repo {
        git::collect(&root).ok()
    } else {
        None
    };
    let session = extract::detect(cwd).unwrap_or(None);

    let mut brief = Handoff::from_session(session.as_ref(), state, args.turns);
    brief.mode = Some(PackMode::Cold);
    brief.to = args.to;

    if let Some(src) = &args.from_agent {
        let text = read_input(src)?;
        if text.trim().is_empty() {
            bail!("--from-agent input was empty; nothing to merge");
        }
        brief.merge_narrative(Handoff::parse_markdown(&text));
        brief.mode = Some(PackMode::InSession);
    } else if let Some(which) = &args.llm {
        // Cold path, borrowing an agent's auth rather than an API key.
        let agent = resolve_llm_agent(which, session.as_ref().map(|s| s.agent))?;
        match summarize_with(agent, &brief) {
            Ok(narrative) => {
                brief.merge_narrative(Handoff::parse_markdown(&narrative));
                brief.mode = Some(PackMode::ColdLlm);
            }
            // A failed summarizer must not lose the deterministic brief --
            // that is the half that is always available.
            Err(err) => eprintln!("baton: --llm failed ({err:#}); kept the deterministic brief"),
        }
    }

    if let Some(title) = args.title {
        brief.title = title;
    }
    if brief.title.is_empty() {
        brief.title = root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "working session".into());
    }
    if let Some(note) = args.note {
        brief.note = Some(note);
    }
    if let Some(limit) = args.with_diff {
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

    if args.stdout {
        print!("{}", brief.render());
        return Ok(PathBuf::new());
    }

    if in_repo {
        match git::ensure_excluded(&root) {
            Ok(true) => eprintln!("baton: added /.baton/ to .git/info/exclude"),
            Ok(false) => {}
            Err(err) => eprintln!("baton: could not update .git/info/exclude: {err:#}"),
        }
    }
    let written = brief.write(&root, in_repo)?;
    eprintln!(
        "baton: wrote {} ({}){}",
        written.artifact.display(),
        brief.mode.unwrap_or(PackMode::Cold).label(),
        match &session {
            Some(s) => format!(" from {} session {}", s.agent, short(&s.id)),
            None => " with no session log found".into(),
        }
    );
    Ok(written.artifact)
}

fn handoff_to(cwd: &Path, agent: Agent, note: String, no_pack: bool, dry_run: bool) -> Result<()> {
    let (root, in_repo) = context_root(cwd);
    let artifact = artifact_path(&root, in_repo)?;

    if !no_pack || !artifact.exists() {
        pack(
            cwd,
            PackArgs {
                from_agent: None,
                llm: None,
                turns: 8,
                with_diff: None,
                title: None,
                note: None,
                to: Some(agent),
                stdout: false,
            },
        )?;
    }
    if !artifact.exists() {
        bail!("no handoff brief at {}", artifact.display());
    }

    // Relative when it is inside the repo: the target agent is launched in
    // this directory, and a relative path is one it can trust on sight.
    let reference = artifact
        .strip_prefix(&root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| artifact.display().to_string());
    let seed = install::seed_prompt(
        &reference,
        agent,
        Some(note.as_str()).filter(|n| !n.is_empty()),
    );
    let argv = agent.interactive_argv(&seed);

    if dry_run {
        println!(
            "{} {}",
            agent.program(),
            argv.iter()
                .map(|a| format!("{:?}", a.to_string_lossy()))
                .collect::<Vec<_>>()
                .join(" ")
        );
        return Ok(());
    }

    if which(agent.program()).is_none() {
        bail!(
            "`{}` is not on PATH, so there is nothing to hand off to",
            agent.program()
        );
    }
    eprintln!("baton: launching {} with {}", agent, reference);
    exec_replacing(agent.program(), &argv, cwd)
}

/// Replace this process with the agent so it owns the terminal outright and
/// baton leaves no parent hanging around to confuse job control.
fn exec_replacing(program: &str, argv: &[std::ffi::OsString], cwd: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new(program).args(argv).current_dir(cwd).exec();
        Err(anyhow::Error::new(err).context(format!("exec {program}")))
    }
    #[cfg(not(unix))]
    {
        let status = Command::new(program).args(argv).current_dir(cwd).status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

fn show(cwd: &Path, path_only: bool) -> Result<()> {
    let (root, in_repo) = context_root(cwd);
    let artifact = artifact_path(&root, in_repo)?;
    if path_only {
        println!("{}", artifact.display());
        return Ok(());
    }
    let body = std::fs::read_to_string(&artifact).with_context(|| {
        format!(
            "no brief at {} -- run `baton pack` first",
            artifact.display()
        )
    })?;
    print!("{body}");
    Ok(())
}

fn edit(cwd: &Path) -> Result<()> {
    let (root, in_repo) = context_root(cwd);
    let artifact = artifact_path(&root, in_repo)?;
    if !artifact.exists() {
        pack(
            cwd,
            PackArgs {
                from_agent: None,
                llm: None,
                turns: 8,
                with_diff: None,
                title: None,
                note: None,
                to: None,
                stdout: false,
            },
        )?;
    }
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    // Through a shell so `EDITOR="code -w"` works as the user wrote it.
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&artifact)
        .status()
        .with_context(|| format!("launching {editor}"))?;
    if !status.success() {
        bail!("{editor} exited with {}", status);
    }
    Ok(())
}

fn log(cwd: &Path, limit: usize) -> Result<()> {
    let (root, _) = context_root(cwd);
    let dir = paths::state_dir(&root)?;
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .with_context(|| format!("no handoff history at {}", dir.display()))?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("handoff-"))
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    for entry in entries.into_iter().take(limit) {
        let path = entry.path();
        let title = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| {
                t.lines()
                    .next()
                    .map(|l| l.trim_start_matches("# ").to_string())
            })
            .unwrap_or_default();
        println!("{}  {}", entry.file_name().to_string_lossy(), title);
    }
    Ok(())
}

fn do_install(threshold: u8) -> Result<()> {
    for done in install::install_all(threshold)? {
        println!(
            "{:<20} {} {}",
            done.target,
            if done.changed {
                "installed"
            } else {
                "unchanged"
            },
            done.path.display()
        );
    }
    println!(
        "\n/baton is now a skill in all three harnesses. PreCompact hooks \
         reach claude and codex only -- agy exposes no hook surface, so there \
         the trigger is you running /baton."
    );
    println!(
        "PreCompact fires when context is nearly spent. No harness exposes \
         plan or quota usage on disk, so neither the hook nor `baton watch` \
         can warn you about a rate limit -- run /baton when the harness itself \
         tells you you are close."
    );
    Ok(())
}

fn watch(cwd: &Path, threshold: u8, interval: Option<u64>) -> Result<()> {
    let threshold = f64::from(threshold.min(100)) / 100.0;
    loop {
        match extract::detect(cwd)? {
            Some(session) => match session.usage {
                Some(usage) => {
                    let over = usage.over(threshold);
                    println!(
                        "{} {} {}",
                        session.agent,
                        usage.describe(),
                        if over { "-- pack now (`/baton`)" } else { "" }
                    );
                    // Quota is deliberately absent: see baton_core::usage.
                    if over && interval.is_some() {
                        println!("baton: context is nearly spent; run /baton in that session");
                    }
                }
                None => println!(
                    "{}: no token accounting in this session's log",
                    session.agent
                ),
            },
            None => println!("no session found for {}", cwd.display()),
        }
        match interval {
            Some(secs) => std::thread::sleep(std::time::Duration::from_secs(secs.max(5))),
            None => return Ok(()),
        }
    }
}

/// Hook entry point. Exits 0 unconditionally: a hook that fails the
/// compaction it was observing would be worse than no hook.
fn remind(cwd: &Path, harness: Option<Agent>) -> Result<()> {
    let session = match harness {
        Some(a) => extract::latest(a, cwd).unwrap_or(None),
        None => extract::detect(cwd).unwrap_or(None),
    };
    let pressure = session
        .as_ref()
        .and_then(|s| s.usage)
        .map(|u| format!(" ({})", u.describe()))
        .unwrap_or_default();
    println!(
        "<baton>Context is about to be compacted{pressure}. If this session \
         holds reasoning worth keeping -- decisions, failed attempts, the next \
         step -- run the `baton` skill now to write .baton/handoff.md before \
         that context is discarded. This is a context-window warning only; it \
         says nothing about plan usage.</baton>"
    );
    Ok(())
}

fn artifact_path(root: &Path, in_repo: bool) -> Result<PathBuf> {
    Ok(if in_repo {
        root.join(paths::ARTIFACT_DIR).join(paths::ARTIFACT_NAME)
    } else {
        paths::state_dir(root)?.join(paths::ARTIFACT_NAME)
    })
}

fn read_input(src: &Path) -> Result<String> {
    if src.as_os_str() == "-" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        return Ok(buf);
    }
    std::fs::read_to_string(src).with_context(|| format!("reading {}", src.display()))
}

fn resolve_llm_agent(which: &str, from: Option<Agent>) -> Result<Agent> {
    if which != "auto" {
        return which.parse::<Agent>().map_err(anyhow::Error::msg);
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

fn which_installed(agent: Agent) -> bool {
    which(agent.program()).is_some()
}

fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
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

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// Keep the module's dependency on handoff explicit for readers; the re-export
/// is what `baton mcp` will call.
#[allow(unused_imports)]
use handoff as _handoff;
