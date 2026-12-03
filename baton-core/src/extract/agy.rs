//! Antigravity CLI (`agy`).
//!
//! The obvious store is the wrong one. `~/.gemini/antigravity-cli/
//! conversations/<id>.db` keeps each step as a raw protobuf blob with no
//! schema shipped alongside it, and the field numbering shifts between step
//! types -- parsing it by hand is a standing breakage risk.
//!
//! There is a plaintext mirror: `brain/<conversation-id>/.system_generated/
//! logs/transcript.jsonl`, with one JSON object per step
//! (`{step_index, source, type, status, content, thinking, tool_calls}`).
//! To map a working directory to a conversation id, `history.jsonl` records
//! `{display, timestamp, workspace, conversationId}` for every prompt typed.
//! Both are read here; the protobuf is not touched.

use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::agent::Agent;
use crate::session::{self, Session, Turn};
use crate::usage::ContextUsage;

use super::{looks_like_failure, parse_ts, read_lines};

pub fn latest(cwd: &Path) -> Result<Option<Session>> {
    let Ok(root) = crate::paths::agy_root() else {
        return Ok(None);
    };
    let Some(conversation) = newest_conversation_for(&root, cwd) else {
        return Ok(None);
    };
    let transcript = root
        .join("brain")
        .join(&conversation)
        .join(".system_generated/logs/transcript.jsonl");
    if !transcript.exists() {
        return Ok(None);
    }
    parse_transcript(&transcript, &conversation, cwd).map(Some)
}

/// Last conversation id whose `workspace` matches `cwd`, newest prompt wins.
fn newest_conversation_for(root: &Path, cwd: &Path) -> Option<String> {
    let lines = read_lines(&root.join("history.jsonl")).ok()?;
    let mut best: Option<(i64, String)> = None;
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let workspace = v.get("workspace").and_then(Value::as_str).unwrap_or("");
        if Path::new(workspace) != cwd {
            continue;
        }
        let Some(id) = v.get("conversationId").and_then(Value::as_str) else {
            continue;
        };
        // Milliseconds in this file, unlike the seconds codex uses.
        let ts = v.get("timestamp").and_then(Value::as_i64).unwrap_or(0);
        if best.as_ref().map(|(t, _)| ts >= *t).unwrap_or(true) {
            best = Some((ts, id.to_string()));
        }
    }
    best.map(|(_, id)| id)
}

fn parse_transcript(path: &Path, conversation: &str, cwd: &Path) -> Result<Session> {
    let mut s = Session {
        agent: Agent::Agy,
        id: conversation.to_string(),
        cwd: Some(cwd.display().to_string()),
        model: None,
        started: None,
        updated: None,
        turns: Vec::new(),
        usage: None,
        source: path.display().to_string(),
    };
    let mut turn = Turn::default();

    for line in read_lines(path)? {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let step_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        let content = v.get("content").and_then(Value::as_str).unwrap_or("");
        let at = v
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_ts);
        if s.started.is_none() {
            s.started = at;
        }
        if at.is_some() {
            s.updated = at;
        }
        if s.model.is_none() {
            s.model = v.get("model").and_then(Value::as_str).map(str::to_string);
        }
        if let Some(input) = v.get("input_tokens").and_then(Value::as_u64) {
            let cached = v
                .get("cache_read_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            // agy records no context window anywhere, so pressure is a raw
            // token count here rather than a percentage.
            s.usage = Some(ContextUsage {
                used_tokens: input + cached + output,
                window: None,
            });
        }

        match step_type {
            "USER_INPUT" => {
                let text = strip_user_request(content);
                if session::is_synthetic_prompt(&text) {
                    continue;
                }
                if turn.prompt.is_some() || turn.conclusion.is_some() {
                    s.turns.push(std::mem::take(&mut turn));
                }
                turn.at = at;
                turn.prompt = Some(session::condense(&text, 2000));
            }
            "PLANNER_RESPONSE" if !content.trim().is_empty() => {
                turn.conclusion = Some(session::condense(content, 2500));
            }
            // Tool output arrives as GENERIC steps; the step's own status is
            // the authoritative signal, with the text heuristic as backup.
            "GENERIC" => {
                let failed = v.get("status").and_then(Value::as_str).is_some_and(|st| {
                    st.eq_ignore_ascii_case("ERROR") || st.eq_ignore_ascii_case("FAILED")
                });
                if failed || looks_like_failure(content) {
                    let tool = v
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|c| c.get("name").and_then(Value::as_str))
                        .unwrap_or("tool");
                    turn.tool_errors
                        .push(super::claude::error_from(tool, content));
                }
            }
            _ => {}
        }
    }

    if turn.prompt.is_some() || turn.conclusion.is_some() || !turn.tool_errors.is_empty() {
        s.turns.push(turn);
    }
    Ok(s)
}

/// agy wraps the typed prompt in `<USER_REQUEST>` and appends metadata and
/// settings-change blocks. Only the request itself is the user's words.
fn strip_user_request(content: &str) -> String {
    let Some(start) = content.find("<USER_REQUEST>") else {
        // No wrapper: drop any trailing metadata block and keep the rest.
        return content
            .split("<ADDITIONAL_METADATA>")
            .next()
            .unwrap_or(content)
            .trim()
            .to_string();
    };
    let rest = &content[start + "<USER_REQUEST>".len()..];
    let body = rest.split("</USER_REQUEST>").next().unwrap_or(rest);
    body.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_the_user_request_block() {
        let raw = "<USER_REQUEST>\nPlease install qbittorrent.\n</USER_REQUEST>\n\
                   <ADDITIONAL_METADATA>\nThe current local time is: 2026-12-03\n\
                   </ADDITIONAL_METADATA>";
        assert_eq!(strip_user_request(raw), "Please install qbittorrent.");
        assert_eq!(strip_user_request("bare prompt"), "bare prompt");
        assert_eq!(
            strip_user_request("bare\n<ADDITIONAL_METADATA>junk"),
            "bare"
        );
    }

    #[test]
    fn parses_a_transcript_with_a_failed_step() {
        let dir = std::env::temp_dir().join(format!("baton-agy-{}-transcript", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("transcript.jsonl");
        let lines = [
            serde_json::json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT",
                "status":"DONE","created_at":"2026-12-03T12:57:34Z",
                "content":"<USER_REQUEST>\nfix the build\n</USER_REQUEST>"}),
            serde_json::json!({"step_index":1,"source":"MODEL","type":"GENERIC","status":"ERROR",
                "created_at":"2026-12-03T12:57:40Z","tool_calls":[{"name":"run_command"}],
                "content":"nix build failed: attribute missing"}),
            serde_json::json!({"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE",
                "status":"DONE","created_at":"2026-12-03T13:07:41Z","model":"gemini-4-neon-medium",
                "input_tokens":2333,"cache_read_tokens":43420,"output_tokens":330,
                "content":"Done - updated the flake."}),
        ];
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(&f, body.join("\n")).unwrap();

        let s = parse_transcript(&f, "conv-1", Path::new("/w")).unwrap();
        assert_eq!(s.turns.len(), 1);
        assert_eq!(s.turns[0].prompt.as_deref(), Some("fix the build"));
        assert_eq!(
            s.turns[0].conclusion.as_deref(),
            Some("Done - updated the flake.")
        );
        assert_eq!(s.turns[0].tool_errors.len(), 1);
        assert_eq!(s.turns[0].tool_errors[0].tool, "run_command");
        assert_eq!(s.model.as_deref(), Some("gemini-4-neon-medium"));
        assert_eq!(s.usage.unwrap().used_tokens, 46083);
        assert!(s.usage.unwrap().window.is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
