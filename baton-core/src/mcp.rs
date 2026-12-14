//! Minimal MCP (Model Context Protocol) stdio server over JSON-RPC 2.0.
//!
//! Exposes `baton-core::ops` directly so an agent harness with MCP support can
//! pack, read, list, and watch handoff briefs without writing temporary files
//! or shelling out. Zero extra crate dependencies: uses `serde_json` directly
//! over newline-delimited JSON on stdin/stdout.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{json, Value};

use crate::agent::Agent;
use crate::handoff::PackMode;
use crate::ops::{self, PackOptions};

const PROTOCOL_VERSION: &str = "2024-11-05";

/// Run the MCP stdio loop until EOF on `reader`.
pub fn serve<R: BufRead, W: Write>(default_cwd: &Path, reader: R, mut writer: W) -> Result<()> {
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                write_msg(
                    &mut writer,
                    &error_response(Value::Null, -32700, &format!("parse error: {err}")),
                )?;
                continue;
            }
        };
        if let Some(resp) = handle_request(default_cwd, &req) {
            write_msg(&mut writer, &resp)?;
        }
    }
    Ok(())
}

fn write_msg<W: Write>(writer: &mut W, msg: &Value) -> Result<()> {
    serde_json::to_writer(&mut *writer, msg)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

/// Handle one JSON-RPC message. Returns `None` for notifications (no `id`),
/// which JSON-RPC 2.0 forbids replying to.
pub fn handle_request(default_cwd: &Path, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications carry no `id` and must not receive a response.
    let id = id?;

    let resp = match method {
        "initialize" => ok_response(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "baton",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        ),
        "ping" => ok_response(id, json!({})),
        "tools/list" => ok_response(id, json!({ "tools": tool_definitions() })),
        "tools/call" => handle_tool_call(default_cwd, id, &params),
        _ => error_response(id, -32601, &format!("method not found: {method}")),
    };
    Some(resp)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "baton_pack",
            "description": "Pack a cross-agent handoff brief at .baton/handoff.md. Facts (branch, diff stat, changed files, recent commits) are always collected from git. Pass `narrative` markdown with judgment sections (`## Goal`, `## Decisions`, `## Failed attempts (don't repeat)`, `## Next steps`, `## Verify`, `## Open questions`) to write an in-session brief directly without a temporary file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": {
                        "type": "string",
                        "description": "Workspace directory (defaults to server cwd)."
                    },
                    "narrative": {
                        "type": "string",
                        "description": "Agent-authored narrative markdown. Only judgment sections are merged; git facts are never taken from the narrative."
                    },
                    "turns": {
                        "type": "integer",
                        "description": "Recent turns to consider on the cold path (default: 8)."
                    },
                    "with_diff": {
                        "type": "integer",
                        "description": "Embed the git diff, truncated to this many lines."
                    },
                    "title": {
                        "type": "string",
                        "description": "Override the brief's title."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional note carried into the brief header."
                    },
                    "to": {
                        "type": "string",
                        "enum": ["claude", "codex", "agy"],
                        "description": "Intended recipient agent recorded in the header."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "If true, render and return the brief without writing files."
                    }
                }
            }
        },
        {
            "name": "baton_show",
            "description": "Read the current handoff brief for a workspace, or an archived brief selected by 1-based index or filename.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": {
                        "type": "string",
                        "description": "Workspace directory (defaults to server cwd)."
                    },
                    "archive": {
                        "type": "string",
                        "description": "Optional 1-based archive index (1 = newest) or filename prefix from baton_log."
                    }
                }
            }
        },
        {
            "name": "baton_log",
            "description": "List archived handoff briefs for a workspace, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": {
                        "type": "string",
                        "description": "Workspace directory (defaults to server cwd)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of entries to return (default: 10)."
                    }
                }
            }
        },
        {
            "name": "baton_watch",
            "description": "Report context-window pressure for the active session in a workspace. Reports only context tokens from on-disk logs; plan/quota usage is not on disk and is never estimated.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dir": {
                        "type": "string",
                        "description": "Workspace directory (defaults to server cwd)."
                    },
                    "threshold": {
                        "type": "integer",
                        "description": "Warn threshold as a percentage of the context window (default: 90)."
                    }
                }
            }
        }
    ])
}

fn handle_tool_call(default_cwd: &Path, id: Value, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return error_response(id, -32602, "missing tool `name`");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let cwd = match resolve_dir(default_cwd, args.get("dir").and_then(Value::as_str)) {
        Ok(p) => p,
        Err(err) => return tool_error(id, &format!("{err:#}")),
    };

    let result = match name {
        "baton_pack" => call_pack(&cwd, &args),
        "baton_show" => call_show(&cwd, &args),
        "baton_log" => call_log(&cwd, &args),
        "baton_watch" => call_watch(&cwd, &args),
        other => return error_response(id, -32601, &format!("unknown tool: {other}")),
    };

    match result {
        Ok(text) => ok_response(
            id,
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }),
        ),
        Err(err) => tool_error(id, &format!("{err:#}")),
    }
}

fn resolve_dir(default_cwd: &Path, dir: Option<&str>) -> Result<PathBuf> {
    match dir {
        Some(d) if !d.trim().is_empty() => Ok(PathBuf::from(d).canonicalize()?),
        _ => Ok(default_cwd.to_path_buf()),
    }
}

fn call_pack(cwd: &Path, args: &Value) -> Result<String> {
    let to = match args.get("to").and_then(Value::as_str) {
        Some(s) => Some(s.parse::<Agent>().map_err(anyhow::Error::msg)?),
        None => None,
    };
    let opts = PackOptions {
        narrative: args
            .get("narrative")
            .and_then(Value::as_str)
            .map(str::to_string),
        llm: None,
        turns: args
            .get("turns")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(8),
        with_diff: args
            .get("with_diff")
            .and_then(Value::as_u64)
            .map(|n| n as usize),
        title: args
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
        note: args.get("note").and_then(Value::as_str).map(str::to_string),
        to,
        dry_run: args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let outcome = ops::pack(cwd, opts)?;
    if let Some(path) = outcome.artifact {
        Ok(format!(
            "wrote {} ({})\n\n{}",
            path.display(),
            outcome.handoff.mode.unwrap_or(PackMode::Cold).label(),
            outcome.rendered
        ))
    } else {
        Ok(outcome.rendered)
    }
}

fn call_show(cwd: &Path, args: &Value) -> Result<String> {
    let archive = args.get("archive").and_then(Value::as_str);
    let (_path, body) = ops::read_brief(cwd, archive)?;
    Ok(body)
}

fn call_log(cwd: &Path, args: &Value) -> Result<String> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(10);
    let entries = ops::list_log(cwd, limit)?;
    if entries.is_empty() {
        return Ok("no archived briefs".into());
    }
    let lines: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| format!("{:>2}  {}  {}", i + 1, e.filename, e.title))
        .collect();
    Ok(lines.join("\n"))
}

fn call_watch(cwd: &Path, args: &Value) -> Result<String> {
    let threshold = args
        .get("threshold")
        .and_then(Value::as_u64)
        .map(|n| n.min(100) as u8)
        .unwrap_or(90);
    let status = ops::watch_once(cwd, threshold)?;
    let line = match (status.agent, status.usage) {
        (Some(agent), Some(usage)) => format!(
            "{} {}{}",
            agent,
            usage.describe(),
            if status.over_threshold {
                " -- pack now (`/baton`)"
            } else {
                ""
            }
        ),
        (Some(agent), None) => format!("{agent}: no token accounting in this session's log"),
        (None, _) => format!("no session found for {}", cwd.display()),
    };
    Ok(format!(
        "{line}\n(context-window pressure only; plan/quota usage is not recorded on disk)"
    ))
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn error_response(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn tool_error(id: Value, message: &str) -> Value {
    ok_response(
        id,
        json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn initialize_and_list_tools_over_stdio() {
        let input = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}).to_string(),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string(),
            json!({"jsonrpc":"2.0","id":3,"method":"ping"}).to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve(Path::new("/tmp"), Cursor::new(input), &mut out).unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // Notification must not produce a response, so 4 inputs -> 3 outputs.
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "baton");
        let tools = lines[1]["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            vec!["baton_pack", "baton_show", "baton_log", "baton_watch"]
        );
        assert_eq!(lines[2]["id"], 3);
        assert_eq!(lines[2]["result"], json!({}));
    }

    #[test]
    fn pack_dry_run_merges_narrative_over_mcp() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "baton_pack",
                "arguments": {
                    "dir": "/tmp",
                    "dry_run": true,
                    "narrative": "# MCP test\n\n## Goal\nVerify MCP pack.\n\n## Next steps\n1. Ship it\n"
                }
            }
        });
        let resp = handle_request(Path::new("/tmp"), &req).unwrap();
        assert_eq!(resp["id"], 7);
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("# Handoff: MCP test"));
        assert!(text.contains("Verify MCP pack."));
        assert!(text.contains("pack: in-session"));
    }

    #[test]
    fn unknown_tool_returns_method_not_found() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "nonexistent", "arguments": {} }
        });
        let resp = handle_request(Path::new("/tmp"), &req).unwrap();
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[test]
    fn invalid_json_returns_parse_error_and_keeps_serving() {
        let input = "not-json\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        let mut out = Vec::new();
        serve(Path::new("/tmp"), Cursor::new(input), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["error"]["code"], -32700);
        assert_eq!(lines[1]["id"], 1);
    }
}
