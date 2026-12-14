//! Subcommand implementations. Thin shell over `baton-core::ops`.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use baton_core::agent::Agent;
use baton_core::handoff::PackMode;
use baton_core::ops::{self, PackOptions};
use baton_core::{extract, install, mcp};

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
            force_pack,
            dry_run,
        } => handoff_to(&cwd, agent, note.join(" "), no_pack, force_pack, dry_run),
        Cmd::Show { path, archive } => show(&cwd, path, archive.as_deref()),
        Cmd::Edit => edit(&cwd),
        Cmd::Log { limit } => log(&cwd, limit),
        Cmd::Install => do_install(),
        Cmd::Uninstall => do_uninstall(),
        Cmd::Watch {
            threshold,
            interval,
        } => watch(&cwd, threshold, interval),
        Cmd::Remind { harness } => remind(&cwd, harness),
        Cmd::Mcp => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            mcp::serve(&cwd, stdin.lock(), stdout.lock())
        }
    }
}

fn pack(cwd: &Path, args: PackArgs) -> Result<PathBuf> {
    let narrative = match &args.from_agent {
        Some(src) => Some(read_input(src)?),
        None => None,
    };
    let outcome = ops::pack(
        cwd,
        PackOptions {
            narrative,
            llm: args.llm,
            turns: args.turns,
            with_diff: args.with_diff,
            title: args.title,
            note: args.note,
            to: args.to,
            dry_run: args.stdout,
        },
    )?;

    if let Some(err) = &outcome.llm_error {
        eprintln!("baton: --llm failed ({err}); kept the deterministic brief");
    }
    if outcome.excluded_added {
        eprintln!("baton: added /.baton/ to .git/info/exclude");
    }
    if let Some(err) = &outcome.exclude_error {
        eprintln!("baton: could not update .git/info/exclude: {err}");
    }
    if args.explain {
        eprintln!(
            "baton: root={} (git={}) mode={} session={}",
            outcome.root.display(),
            outcome.in_repo,
            outcome.handoff.mode.unwrap_or(PackMode::Cold).label(),
            outcome.session_source.as_deref().unwrap_or("(none)")
        );
    }

    if args.stdout {
        print!("{}", outcome.rendered);
        return Ok(PathBuf::new());
    }

    let artifact = outcome.artifact.unwrap_or_default();
    eprintln!(
        "baton: wrote {} ({}){}",
        artifact.display(),
        outcome.handoff.mode.unwrap_or(PackMode::Cold).label(),
        match (&outcome.session_agent, &outcome.session_id) {
            (Some(agent), Some(id)) => format!(" from {agent} session {}", short(id)),
            _ => " with no session log found".into(),
        }
    );
    Ok(artifact)
}

fn handoff_to(
    cwd: &Path,
    agent: Agent,
    note: String,
    no_pack: bool,
    force_pack: bool,
    dry_run: bool,
) -> Result<()> {
    let (root, in_repo) = ops::context_root(cwd);
    let artifact = ops::artifact_path(&root, in_repo)?;

    let should_pack = if force_pack || !artifact.exists() {
        true
    } else if no_pack {
        false
    } else if ops::brief_is_fresh(&artifact) {
        eprintln!(
            "baton: reusing fresh brief at {} (pass --force-pack to overwrite)",
            artifact.display()
        );
        false
    } else {
        true
    };

    if should_pack {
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
                explain: false,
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

    if ops::which(agent.program()).is_none() {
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

fn show(cwd: &Path, path_only: bool, archive: Option<&str>) -> Result<()> {
    if path_only && archive.is_none() {
        let (root, in_repo) = ops::context_root(cwd);
        let artifact = ops::artifact_path(&root, in_repo)?;
        println!("{}", artifact.display());
        return Ok(());
    }
    let (path, body) = ops::read_brief(cwd, archive)?;
    if path_only {
        println!("{}", path.display());
    } else {
        print!("{body}");
    }
    Ok(())
}

fn edit(cwd: &Path) -> Result<()> {
    let (root, in_repo) = ops::context_root(cwd);
    let artifact = ops::artifact_path(&root, in_repo)?;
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
                explain: false,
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
    let entries = ops::list_log(cwd, limit)?;
    for (i, entry) in entries.iter().enumerate() {
        println!("{:>2}  {}  {}", i + 1, entry.filename, entry.title);
    }
    Ok(())
}

fn do_install() -> Result<()> {
    for done in install::install_all()? {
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

fn do_uninstall() -> Result<()> {
    for done in install::uninstall_all()? {
        println!(
            "{:<20} {} {}",
            done.target,
            if done.changed { "removed" } else { "absent" },
            done.path.display()
        );
    }
    Ok(())
}

fn watch(cwd: &Path, threshold: u8, interval: Option<u64>) -> Result<()> {
    loop {
        let status = ops::watch_once(cwd, threshold)?;
        match (status.agent, status.usage) {
            (Some(agent), Some(usage)) => {
                println!(
                    "{} {} {}",
                    agent,
                    usage.describe(),
                    if status.over_threshold {
                        "-- pack now (`/baton`)"
                    } else {
                        ""
                    }
                );
                // Quota is deliberately absent: see baton_core::usage.
                if status.over_threshold && interval.is_some() {
                    println!("baton: context is nearly spent; run /baton in that session");
                }
            }
            (Some(agent), None) => println!("{agent}: no token accounting in this session's log"),
            (None, _) => println!("no session found for {}", cwd.display()),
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

fn read_input(src: &Path) -> Result<String> {
    if src.as_os_str() == "-" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        return Ok(buf);
    }
    std::fs::read_to_string(src).with_context(|| format!("reading {}", src.display()))
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}
