//! Codex CLI: `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl`.
//!
//! Two things make this harder than Claude's format. Rollouts are *not*
//! partitioned by working directory, so finding this repo's session means
//! reading each file's `session_meta` and filtering on `cwd`. And model
//! reasoning is encrypted (`encrypted_content`), so the only readable
//! statement of intent is the assistant message itself -- in exchange,
//! `event_msg/task_complete` hands over `last_agent_message`, which is
//! precisely the end-of-turn conclusion a handoff wants.
//!
//! Newer builds also keep an index at `~/.codex/state_5.sqlite` (`threads`
//! with `rollout_path`, `cwd`, `git_sha`). It is empty on this machine and
//! would add a sqlite dependency, so the JSONL remains the source of truth.

use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::agent::Agent;
use crate::session::{self, Session, Turn};
use crate::usage::ContextUsage;

use super::{files_by_mtime, looks_like_failure, parse_ts, read_lines};

pub fn latest(cwd: &Path) -> Result<Option<Session>> {
    let Ok(root) = crate::paths::codex_sessions() else {
        return Ok(None);
    };
    // Newest first, and stop at the first cwd match: scanning every rollout
    // on a machine with years of history would make `pack` feel broken.
    for path in files_by_mtime(&root, "jsonl") {
        if let Ok(Some(session)) = parse_file(&path, cwd) {
            return Ok(Some(session));
        }
    }
    Ok(None)
}

fn parse_file(path: &Path, want_cwd: &Path) -> Result<Option<Session>> {
    let lines = read_lines(path)?;
    let mut session: Option<Session> = None;
    let mut turn = Turn::default();
    let mut last_call: Option<String> = None;

    for line in &lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        let ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts);

        if kind == "session_meta" {
            let cwd = payload.get("cwd").and_then(Value::as_str).unwrap_or("");
            if Path::new(cwd) != want_cwd {
                return Ok(None);
            }
            session = Some(Session {
                agent: Agent::Codex,
                id: payload
                    .get("session_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                cwd: Some(cwd.to_string()),
                model: payload
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                started: ts,
                updated: ts,
                turns: Vec::new(),
                usage: None,
                source: path.display().to_string(),
            });
            continue;
        }

        let Some(s) = session.as_mut() else {
            // Every rollout opens with session_meta; anything before it means
            // this is not a file we can attribute to a directory.
            continue;
        };
        if ts.is_some() {
            s.updated = ts;
        }

        match (kind, payload.get("type").and_then(Value::as_str)) {
            ("response_item", Some("message")) => {
                let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                let text = collect_text(payload.get("content"));
                if text.trim().is_empty() {
                    continue;
                }
                match role {
                    "user" if !session::is_synthetic_prompt(&text) => {
                        if turn.prompt.is_some() || turn.conclusion.is_some() {
                            s.turns.push(std::mem::take(&mut turn));
                        }
                        turn.at = ts;
                        turn.prompt = Some(session::condense(&text, 2000));
                    }
                    "assistant" => turn.conclusion = Some(session::condense(&text, 2500)),
                    _ => {}
                }
            }
            ("response_item", Some("custom_tool_call")) => {
                last_call = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            ("response_item", Some("custom_tool_call_output")) => {
                let text = collect_text(payload.get("output"));
                if looks_like_failure(&text) {
                    let tool = last_call.clone().unwrap_or_else(|| "exec".to_string());
                    turn.tool_errors
                        .push(super::claude::error_from(&tool, &text));
                }
            }
            ("event_msg", Some("task_started")) => {
                // The only place any of the three harnesses states the
                // model's context window on disk.
                if let Some(w) = payload.get("model_context_window").and_then(Value::as_u64) {
                    let used = s.usage.map(|u| u.used_tokens).unwrap_or(0);
                    s.usage = Some(ContextUsage {
                        used_tokens: used,
                        window: Some(w),
                    });
                }
            }
            ("event_msg", Some("task_complete")) => {
                if let Some(msg) = payload.get("last_agent_message").and_then(Value::as_str) {
                    if !msg.trim().is_empty() {
                        turn.conclusion = Some(session::condense(msg, 2500));
                    }
                }
            }
            ("event_msg", Some("token_count")) | ("token_usage_record", _) => {
                if let Some(total) = payload
                    .get("info")
                    .and_then(|i| i.get("total_token_usage"))
                    .or_else(|| payload.get("total_token_usage"))
                {
                    let used = total
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let window = s.usage.and_then(|u| u.window);
                    s.usage = Some(ContextUsage {
                        used_tokens: used,
                        window,
                    });
                }
            }
            _ => {}
        }
    }

    if let Some(mut s) = session {
        if turn.prompt.is_some() || turn.conclusion.is_some() || !turn.tool_errors.is_empty() {
            s.turns.push(turn);
        }
        return Ok(Some(s));
    }
    Ok(None)
}

/// Codex content is an array of `{type: input_text|output_text, text}`.
fn collect_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keyed by test name as well as pid: cargo runs tests in threads, and
    /// two tests sharing one temp path raced each other into a flake.
    fn write(name: &str, lines: &[Value]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("baton-cx-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("rollout.jsonl");
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(&f, body.join("\n")).unwrap();
        f
    }

    #[test]
    fn task_complete_supplies_the_conclusion_and_window_is_read() {
        let f = write(
            "complete",
            &[
                serde_json::json!({"type":"session_meta","timestamp":"2026-09-25T02:16:06Z",
                "payload":{"type":"session_meta","session_id":"sid","cwd":"/w"}}),
                serde_json::json!({"type":"event_msg","timestamp":"2026-09-25T02:16:06Z",
                "payload":{"type":"task_started","model_context_window":258400}}),
                serde_json::json!({"type":"response_item","timestamp":"2026-09-25T02:16:07Z",
                "payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":"<environment_context><cwd>/w</cwd>"}]}}),
                serde_json::json!({"type":"response_item","timestamp":"2026-09-25T02:16:08Z",
                "payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":"generate the artwork"}]}}),
                serde_json::json!({"type":"response_item","timestamp":"2026-09-25T02:16:09Z",
                "payload":{"type":"custom_tool_call","name":"exec","input":"ffmpeg"}}),
                serde_json::json!({"type":"response_item","timestamp":"2026-09-25T02:16:10Z",
                "payload":{"type":"custom_tool_call_output",
                "output":[{"type":"input_text","text":"{\"exit_code\":1}\nffmpeg: command not found"}]}}),
                serde_json::json!({"type":"event_msg","timestamp":"2026-09-25T02:16:11Z",
                "payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":18907}}}}),
                serde_json::json!({"type":"event_msg","timestamp":"2026-09-25T02:19:02Z",
                "payload":{"type":"task_complete","last_agent_message":"Created 25 artwork files."}}),
            ],
        );
        let s = parse_file(&f, Path::new("/w")).unwrap().unwrap();
        assert_eq!(s.id, "sid");
        assert_eq!(s.turns.len(), 1);
        assert_eq!(s.turns[0].prompt.as_deref(), Some("generate the artwork"));
        assert_eq!(
            s.turns[0].conclusion.as_deref(),
            Some("Created 25 artwork files.")
        );
        assert_eq!(s.turns[0].tool_errors.len(), 1);
        assert_eq!(s.turns[0].tool_errors[0].tool, "exec");
        let u = s.usage.unwrap();
        assert_eq!(u.used_tokens, 18907);
        assert_eq!(u.window, Some(258400));
        std::fs::remove_file(&f).ok();
    }

    #[test]
    fn rollouts_are_filtered_by_cwd_not_by_path() {
        let f = write(
            "cwd",
            &[serde_json::json!({"type":"session_meta",
            "payload":{"type":"session_meta","session_id":"x","cwd":"/elsewhere"}})],
        );
        assert!(parse_file(&f, Path::new("/w")).unwrap().is_none());
        std::fs::remove_file(&f).ok();
    }
}
