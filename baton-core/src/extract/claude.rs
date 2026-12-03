//! Claude Code: `~/.claude/projects/<encoded-cwd>/<session-uuid>.jsonl`.
//!
//! The friendliest of the three formats. Every line carries `cwd`,
//! `gitBranch`, `sessionId` and `timestamp`, and tool results come back as
//! `type:"user"` lines that pair a `tool_result` block with an already-parsed
//! `toolUseResult` object.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use crate::agent::Agent;
use crate::session::{self, Session, ToolError, Turn};
use crate::usage::ContextUsage;

use super::{files_by_mtime, looks_like_failure, parse_ts, read_lines};

pub fn latest(cwd: &Path) -> Result<Option<Session>> {
    let Ok(root) = crate::paths::claude_projects() else {
        return Ok(None);
    };
    for path in candidate_files(&root, cwd) {
        match parse_file(&path, cwd) {
            // A session whose cwd does not match is a hash collision from the
            // lossy directory encoding, not an error.
            Ok(Some(session)) => return Ok(Some(session)),
            _ => continue,
        }
    }
    Ok(None)
}

/// Newest-first candidates: the encoded directory for `cwd` is checked first,
/// and only if it yields nothing do we fall back to scanning every project
/// directory (which covers the encoding being lossy).
fn candidate_files(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let direct = root.join(crate::paths::claude_project_dir_name(cwd));
    let mut files = files_by_mtime(&direct, "jsonl");
    if files.is_empty() {
        files = files_by_mtime(root, "jsonl");
    }
    files
}

fn parse_file(path: &Path, want_cwd: &Path) -> Result<Option<Session>> {
    let lines = read_lines(path)?;
    let mut session: Option<Session> = None;
    let mut turn = Turn::default();
    let mut pending_tools: Vec<(String, String)> = Vec::new();

    for line in &lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");

        if session.is_none() {
            let Some(cwd) = v.get("cwd").and_then(Value::as_str) else {
                continue;
            };
            if Path::new(cwd) != want_cwd {
                return Ok(None);
            }
            session = Some(Session {
                agent: Agent::Claude,
                id: v
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                cwd: Some(cwd.to_string()),
                model: None,
                started: v
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(parse_ts),
                updated: None,
                turns: Vec::new(),
                usage: None,
                source: path.display().to_string(),
            });
        }
        let s = session.as_mut().expect("session initialized above");
        if let Some(ts) = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts)
        {
            s.updated = Some(ts);
        }

        match kind {
            "user" => {
                // `isMeta` marks harness bookkeeping rather than a typed prompt.
                let meta = v.get("isMeta").and_then(Value::as_bool).unwrap_or(false);
                let content = v.get("message").and_then(|m| m.get("content"));
                match content {
                    Some(Value::String(text)) if !meta && !session::is_synthetic_prompt(text) => {
                        // A new prompt closes the previous turn.
                        if turn.prompt.is_some() || turn.conclusion.is_some() {
                            s.turns.push(std::mem::take(&mut turn));
                        }
                        turn.at = v
                            .get("timestamp")
                            .and_then(Value::as_str)
                            .and_then(parse_ts);
                        turn.prompt = Some(session::condense(text, 2000));
                    }
                    Some(Value::Array(blocks)) => {
                        for b in blocks {
                            if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                                continue;
                            }
                            let is_error =
                                b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            let parsed = v.get("toolUseResult");
                            let text = tool_result_text(b, parsed);
                            // `is_error` is authoritative here: Claude records
                            // no exit code, and a command that *succeeded*
                            // while printing the word "error" (grepping a log,
                            // say) must not be filed as a failed attempt.
                            // The text heuristic therefore only gets to look
                            // at stderr, never at stdout.
                            if is_error || looks_like_failure(&stderr_only(parsed)) {
                                let id = b
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let tool = pending_tools
                                    .iter()
                                    .find(|(tid, _)| *tid == id)
                                    .map(|(_, name)| name.clone())
                                    .unwrap_or_else(|| "tool".to_string());
                                turn.tool_errors.push(error_from(&tool, &text));
                            }
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let Some(blocks) = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(Value::as_str) {
                                if !t.trim().is_empty() {
                                    // Later text replaces earlier: the final
                                    // message of a turn is the conclusion.
                                    turn.conclusion = Some(session::condense(t, 2500));
                                }
                            }
                        }
                        Some("tool_use") => {
                            if let (Some(id), Some(name)) = (
                                b.get("id").and_then(Value::as_str),
                                b.get("name").and_then(Value::as_str),
                            ) {
                                pending_tools.push((id.to_string(), name.to_string()));
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(u) = v.get("message").and_then(|m| m.get("usage")) {
                    s.usage = Some(usage_from(u));
                }
                if s.model.is_none() {
                    s.model = v
                        .get("message")
                        .and_then(|m| m.get("model"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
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

/// Prefer the structured `toolUseResult` (which separates stdout from stderr)
/// and fall back to the raw block content.
fn tool_result_text(block: &Value, parsed: Option<&Value>) -> String {
    if let Some(p) = parsed {
        let mut parts = Vec::new();
        for key in ["stderr", "stdout", "error"] {
            if let Some(t) = p.get(key).and_then(Value::as_str) {
                if !t.trim().is_empty() {
                    parts.push(t.to_string());
                }
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    match block.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Just the stderr stream, for failure sniffing. Empty when the structured
/// result is absent -- in which case only `is_error` decides.
fn stderr_only(parsed: Option<&Value>) -> String {
    parsed
        .and_then(|p| p.get("stderr"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn usage_from(u: &Value) -> ContextUsage {
    let field = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    ContextUsage {
        // Cache reads occupy the window exactly like fresh input does;
        // leaving them out understates pressure by most of the context.
        used_tokens: field("input_tokens")
            + field("cache_read_input_tokens")
            + field("cache_creation_input_tokens")
            + field("output_tokens"),
        window: None,
    }
}

pub(crate) fn error_from(tool: &str, text: &str) -> ToolError {
    // Prefer the line that actually carries the failure. Taking the first
    // non-empty line instead produces headlines like "=== PWD ===" -- the
    // banner a script printed before the thing that broke.
    let headline = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && super::looks_like_failure(l))
        .or_else(|| text.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("(no output)")
        .to_string();
    ToolError {
        tool: tool.to_string(),
        headline: session::truncate_chars(&headline, 160),
        excerpt: session::condense(text, 700),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headline_picks_the_failing_line_not_the_banner() {
        let e = error_from(
            "Bash",
            "=== PWD ===\n/home/u\nbash: cargo: command not found\n",
        );
        assert!(e.headline.contains("command not found"));
    }

    #[test]
    fn stdout_mentioning_error_is_not_a_failure() {
        let parsed =
            serde_json::json!({"stdout": "error[E0308] appears in this log", "stderr": ""});
        assert!(!looks_like_failure(&stderr_only(Some(&parsed))));
    }

    #[test]
    fn counts_cache_reads_toward_context() {
        let u = serde_json::json!({
            "input_tokens": 100,
            "cache_read_input_tokens": 50_000,
            "output_tokens": 200
        });
        assert_eq!(usage_from(&u).used_tokens, 50_300);
    }

    #[test]
    fn tool_result_prefers_structured_stderr() {
        let block = serde_json::json!({"content": "raw"});
        let parsed = serde_json::json!({"stdout": "", "stderr": "boom"});
        assert_eq!(tool_result_text(&block, Some(&parsed)), "boom");
        assert_eq!(tool_result_text(&block, None), "raw");
    }

    #[test]
    fn parses_a_minimal_transcript() {
        let dir = std::env::temp_dir().join(format!("baton-cl-{}-minimal", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.jsonl");
        let lines = [
            serde_json::json!({"type":"user","cwd":"/w","sessionId":"abc",
                "timestamp":"2026-12-03T10:00:00Z","isMeta":true,
                "message":{"role":"user","content":"<system-reminder>x</system-reminder>"}}),
            serde_json::json!({"type":"user","cwd":"/w","sessionId":"abc",
                "timestamp":"2026-12-03T10:01:00Z",
                "message":{"role":"user","content":"make the parser work"}}),
            serde_json::json!({"type":"assistant","cwd":"/w","sessionId":"abc",
                "timestamp":"2026-12-03T10:02:00Z","message":{"model":"opus",
                "usage":{"input_tokens":10,"output_tokens":5},
                "content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}),
            serde_json::json!({"type":"user","cwd":"/w","sessionId":"abc",
                "timestamp":"2026-12-03T10:03:00Z","toolUseResult":{"stderr":"cargo: command not found"},
                "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"x"}]}}),
            serde_json::json!({"type":"assistant","cwd":"/w","sessionId":"abc",
                "timestamp":"2026-12-03T10:04:00Z","message":{"model":"opus",
                "content":[{"type":"text","text":"Needs nix develop."}]}}),
        ];
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(&f, body.join("\n")).unwrap();

        let s = parse_file(&f, Path::new("/w")).unwrap().unwrap();
        assert_eq!(s.id, "abc");
        assert_eq!(s.model.as_deref(), Some("opus"));
        assert_eq!(s.turns.len(), 1);
        let t = &s.turns[0];
        assert_eq!(t.prompt.as_deref(), Some("make the parser work"));
        assert_eq!(t.conclusion.as_deref(), Some("Needs nix develop."));
        assert_eq!(t.tool_errors.len(), 1);
        assert_eq!(t.tool_errors[0].tool, "Bash");
        assert!(t.tool_errors[0].headline.contains("command not found"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_a_file_from_another_cwd() {
        let dir = std::env::temp_dir().join(format!("baton-cl-{}-othercwd", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.jsonl");
        std::fs::write(
            &f,
            serde_json::json!({"type":"user","cwd":"/other","sessionId":"z",
                "message":{"role":"user","content":"hi"}})
            .to_string(),
        )
        .unwrap();
        assert!(parse_file(&f, Path::new("/w")).unwrap().is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
