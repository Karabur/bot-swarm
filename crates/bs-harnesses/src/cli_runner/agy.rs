//! External Antigravity `agy` CLI adapter (`agy -p ... --output-format stream-json`) (`T3.7`).
//!
//! `agy` emits one NDJSON object per line, keyed by `event`:
//! - `{"event":"init","conversation_id":"…"}` — conversation ID used with `--conversation` to resume.
//! - `{"event":"step_update","step_update":{"step_index":N,"state":"ACTIVE"|"DONE"|…,"step_type":…}}`
//!   where `step_type` is `agent_response` (streams `text_delta` / `thinking_delta` chunks) or
//!   `tool` (`tool_name` + `tool_info.parameters`, then the same `step_index` reaches `DONE`).
//! - `{"event":"result","result":{"status":"SUCCESS"|…,"response":"…"}}` — final outcome.

use crate::cli_runner::CliParseState;
use crate::error::Result;
use crate::runner::{activity_kind_for_tool, HarnessEvent, TurnRequest};
use bs_mcp::ENV_MCP_SOCK;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Name of the Core MCP server in agy's `mcp_config.json`.
const MCP_SERVER_NAME: &str = "bot-swarm";

/// Path of agy's global MCP server list under its `HOME`.
pub fn agy_mcp_config_path(agy_home: &Path) -> PathBuf {
    agy_home
        .join(".gemini")
        .join("config")
        .join("mcp_config.json")
}

/// Registers (or with `mcp_sock_path = None`, removes) the Core MCP server in agy's global
/// `mcp_config.json` under its app-owned `HOME`. Other servers in the file are kept.
///
/// Verified with agy 1.5.21: `agy mcp add` writes `$HOME/.gemini/config/mcp_config.json`
/// (`{"mcpServers":{"<name>":{"command","args","env"}}}`), `agy mcp list` reads it, and
/// `--settings` rejects `mcpServers`, so there is no per-run flag. The `HOME` is shared by every
/// agy turn on the node, so the entry is the same for every session and holds no token: the
/// per-session `BS_MCP_TOKEN` is only in the agy process environment, which the server process
/// inherits (agy documents the entry's `env` as variables injected into that process).
pub fn write_agy_mcp_config(
    agy_home: &Path,
    bot_swarm_bin: &Path,
    mcp_sock_path: Option<&Path>,
) -> std::io::Result<()> {
    let path = agy_mcp_config_path(agy_home);
    let mut root = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({})),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(err) => return Err(err),
    };
    if !root.is_object() {
        root = json!({});
    }
    let servers = root
        .as_object_mut()
        .map(|obj| obj.entry("mcpServers").or_insert_with(|| json!({})))
        .filter(|v| v.is_object());
    let Some(servers) = servers.and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let entry = mcp_sock_path.map(|sock| {
        json!({
            "command": bot_swarm_bin.to_string_lossy(),
            "args": ["internal-mcp-stdio"],
            "env": { ENV_MCP_SOCK: sock.to_string_lossy() },
        })
    });
    let changed = match entry {
        Some(entry) => servers.insert(MCP_SERVER_NAME.to_owned(), entry.clone()) != Some(entry),
        None => servers.remove(MCP_SERVER_NAME).is_some(),
    };
    if !changed {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(agy_home);
    std::fs::create_dir_all(dir)?;
    // Concurrent turns write the same content; a rename keeps every reader on a whole file.
    let tmp = dir.join(format!(".mcp_config.json.{}", ulid::Ulid::new()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&root)?)?;
    std::fs::rename(&tmp, &path)
}

/// Builds the CLI arguments for non-interactive `agy` execution.
///
/// `agy` has no system-prompt flag, so the Bot's preamble is prepended to the prompt. It has no
/// per-invocation MCP config flag either: see [`write_agy_mcp_config`].
pub fn build_agy_args(req: &TurnRequest, _mcp_config_path: &Path) -> Vec<String> {
    let combined_prompt = if req.system_preamble.trim().is_empty() {
        req.prompt.clone()
    } else {
        format!("{}\n\n{}", req.system_preamble, req.prompt)
    };

    let mut args = vec![
        "--print".to_owned(),
        combined_prompt,
        "--output-format".to_owned(),
        "stream-json".to_owned(),
    ];

    // Headless turns cannot answer permission prompts; the kernel sandbox is the boundary.
    if req.skip_permission_prompts {
        args.push("--dangerously-skip-permissions".to_owned());
    }

    if let Some(ref ext_id) = req.external_session_id {
        if !ext_id.trim().is_empty() {
            args.push("--conversation".to_owned());
            args.push(ext_id.clone());
        }
    }

    args
}

fn step_call_id(step: &Value, state: &CliParseState) -> String {
    step.get("step_index")
        .and_then(Value::as_u64)
        .map(|idx| format!("agy_step_{idx}"))
        .unwrap_or_else(|| format!("agy_call_{}", state.tool_calls_executed + 1))
}

fn is_failed_state(state: &str) -> bool {
    matches!(
        state.to_ascii_uppercase().as_str(),
        "ERROR" | "FAILED" | "CANCELED" | "CANCELLED"
    )
}

/// Parses a single scrubbed NDJSON line emitted by `agy --output-format stream-json`.
pub fn parse_ndjson_line(line: &str, state: &mut CliParseState) -> Result<Vec<HarnessEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        tracing::debug!(line = %trimmed, "ignoring non-JSON agy stdout line");
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    match val.get("event").and_then(Value::as_str) {
        Some("init") => {
            if let Some(id) = val.get("conversation_id").and_then(Value::as_str) {
                if state.external_session_id.as_deref() != Some(id) {
                    state.external_session_id = Some(id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(id.to_owned()));
                }
            }
        }
        Some("step_update") => {
            let Some(step) = val.get("step_update") else {
                return Ok(events);
            };
            let step_state = step.get("state").and_then(Value::as_str).unwrap_or("");
            match step.get("step_type").and_then(Value::as_str) {
                Some("agent_response") => {
                    if let Some(thought) = step.get("thinking_delta").and_then(Value::as_str) {
                        if !thought.is_empty() {
                            events.push(HarnessEvent::ThinkingDelta(thought.to_owned()));
                        }
                    }
                    if let Some(delta) = step.get("text_delta").and_then(Value::as_str) {
                        if !delta.is_empty() {
                            state.last_assistant_text.push_str(delta);
                            events.push(HarnessEvent::AssistantMessage(delta.to_owned()));
                        }
                    }
                }
                Some("tool") => {
                    let call_id = step_call_id(step, state);
                    let name = step
                        .get("tool_name")
                        .or_else(|| step.get("tool_info").and_then(|t| t.get("name")))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned();
                    let finished =
                        step_state.eq_ignore_ascii_case("DONE") || is_failed_state(step_state);

                    if !state.active_tools.contains_key(&call_id) && !finished {
                        let params = step.get("tool_info").and_then(|t| t.get("parameters"));
                        state.tool_calls_executed += 1;
                        state.active_tools.insert(call_id.clone(), name.clone());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: call_id.clone(),
                            tool_name: name.clone(),
                            activity_kind: activity_kind_for_tool(&name, params),
                            summary: name.clone(),
                        });
                    }
                    if finished {
                        let tool_name = state.active_tools.remove(&call_id).unwrap_or(name);
                        let is_error = is_failed_state(step_state)
                            || step
                                .get("tool_info")
                                .and_then(|t| t.get("error"))
                                .is_some_and(|e| !e.is_null());
                        events.push(HarnessEvent::ToolFinished {
                            call_id,
                            tool_name,
                            is_error,
                        });
                    }
                }
                _ => {}
            }
        }
        Some("result") => {
            let result = val.get("result").unwrap_or(&val);
            if let Some(id) = result.get("conversation_id").and_then(Value::as_str) {
                if state.external_session_id.as_deref() != Some(id) {
                    state.external_session_id = Some(id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(id.to_owned()));
                }
            }
            let status = result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("SUCCESS");
            let response = result
                .get("response")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if status.eq_ignore_ascii_case("SUCCESS") {
                state.final_message = Some(response.to_owned());
                // Only emit text the stream did not already deliver as deltas.
                if !response.is_empty() && state.last_assistant_text.is_empty() {
                    state.last_assistant_text = response.to_owned();
                    events.push(HarnessEvent::AssistantMessage(response.to_owned()));
                }
            } else {
                let detail = result
                    .get("error")
                    .and_then(|e| {
                        e.as_str()
                            .map(ToOwned::to_owned)
                            .or_else(|| Some(e.to_string()))
                    })
                    .filter(|e| !e.is_empty() && e != "null")
                    .or_else(|| (!response.is_empty()).then(|| response.to_owned()))
                    .unwrap_or_else(|| format!("agy finished with status {status}"));
                state.result_error = Some(detail);
            }
        }
        _ => {}
    }

    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_mcp::McpSessionPrincipal;
    use bs_proto::{NodeId, SessionId, SessionKind, TriggerProvenance};

    fn request(skip_permission_prompts: bool, resume: Option<&str>) -> TurnRequest {
        let principal = McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: None,
            bot_id: None,
            session_id: SessionId::new_ulid(),
            session_kind: SessionKind::Chat,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
        };
        let mut req = TurnRequest::new(principal, "cli:agy", "/tmp/ws", "hello");
        req.skip_permission_prompts = skip_permission_prompts;
        req.external_session_id = resume.map(ToOwned::to_owned);
        req
    }

    #[test]
    fn full_access_skips_agy_permission_prompts_only_when_requested() {
        let mcp = Path::new("/tmp/m.json");
        let full = build_agy_args(&request(true, Some("conv_1")), mcp);
        assert!(full.iter().any(|a| a == "--dangerously-skip-permissions"));
        // agy's own terminal sandbox would nest inside the kernel sandbox; never enable it.
        assert!(!full.iter().any(|a| a == "--sandbox"));
        assert!(full.windows(2).any(|w| w == ["--conversation", "conv_1"]));

        let default_mode = build_agy_args(&request(false, None), mcp);
        assert!(!default_mode
            .iter()
            .any(|a| a == "--dangerously-skip-permissions" || a == "--sandbox"));
    }

    #[test]
    fn core_mcp_server_is_merged_into_agy_global_config_without_a_token() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let path = agy_mcp_config_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap_or(home.path()))?;
        std::fs::write(
            &path,
            r#"{"mcpServers":{"other":{"command":"/bin/other"}},"keep":1}"#,
        )?;
        let bin = Path::new("/opt/bs/bot-swarm");
        let sock = Path::new("/run/bs/mcp.sock");
        write_agy_mcp_config(home.path(), bin, Some(sock))?;

        let written: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(written["keep"], 1);
        assert_eq!(written["mcpServers"]["other"]["command"], "/bin/other");
        let entry = &written["mcpServers"]["bot-swarm"];
        assert_eq!(entry["command"], "/opt/bs/bot-swarm");
        assert_eq!(entry["args"], json!(["internal-mcp-stdio"]));
        assert_eq!(entry["env"]["BS_MCP_SOCK"], "/run/bs/mcp.sock");
        assert!(entry["env"].get("BS_MCP_TOKEN").is_none());

        // Without a Core MCP socket the entry is removed again.
        write_agy_mcp_config(home.path(), bin, None)?;
        let written: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert!(written["mcpServers"].get("bot-swarm").is_none());
        assert_eq!(written["mcpServers"]["other"]["command"], "/bin/other");
        Ok(())
    }
}
