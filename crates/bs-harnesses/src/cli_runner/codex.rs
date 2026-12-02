//! External `codex` CLI adapter (`codex exec --json`) (`T3.7`).

use crate::cli_runner::CliParseState;
use crate::error::Result;
use crate::runner::{activity_kind_for_tool, HarnessEvent, TurnRequest};
use bs_proto::{ActivityKind, TokenUsage};
use serde_json::Value;
use std::path::Path;

/// Builds the CLI arguments for non-interactive `codex exec --json` invocation.
pub fn build_codex_args(req: &TurnRequest, _mcp_config_path: &Path) -> Vec<String> {
    let mut args = vec![
        "exec".to_owned(),
        "--json".to_owned(),
        "-C".to_owned(),
        req.workspace_root.to_string_lossy().into_owned(),
    ];

    // Full access inside the kernel sandbox. `codex exec` never asks for approval, but its own
    // sandbox (`sandbox-exec` on macOS, Landlock on Linux) cannot nest inside nono/Seatbelt, so
    // every shell command would fail; the outer kernel sandbox is the boundary instead. This
    // flag disables both codex's approvals and its inner sandbox ("intended solely for running
    // in environments that are externally sandboxed").
    if req.skip_permission_prompts {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_owned());
    }

    if let Some(ref ext_id) = req.external_session_id {
        if !ext_id.trim().is_empty() {
            args.push("resume".to_owned());
            args.push(ext_id.clone());
        }
    }

    let combined_prompt = if req.system_preamble.trim().is_empty() {
        req.prompt.clone()
    } else {
        format!("{}\n\n{}", req.system_preamble, req.prompt)
    };
    args.push(combined_prompt);
    args
}

/// Parses a single scrubbed JSONL event emitted by `codex exec --json`.
pub fn parse_ndjson_line(line: &str, state: &mut CliParseState) -> Result<Vec<HarnessEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        tracing::debug!(line = %trimmed, "ignoring non-JSON codex stdout line");
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    match val.get("type").and_then(|v| v.as_str()) {
        Some("turn.completed") => {
            // `input_tokens` includes `cached_input_tokens`; see `TokenUsage` for the
            // normalized form.
            if let Some(u) = val.get("usage").filter(|u| u.is_object()) {
                let field = |key: &str| u.get(key).and_then(Value::as_u64).unwrap_or(0);
                let cached = field("cached_input_tokens");
                let usage = TokenUsage {
                    input_tokens: field("input_tokens").saturating_sub(cached),
                    output_tokens: field("output_tokens"),
                    cache_read_tokens: cached,
                    cache_write_tokens: 0,
                    reasoning_tokens: field("reasoning_output_tokens"),
                };
                if !usage.is_empty() {
                    events.push(HarnessEvent::TokenUsage {
                        model: state.model.clone(),
                        usage,
                    });
                }
            }
        }
        Some("thread.started") => {
            if let Some(thread_id) = val.get("thread_id").and_then(|v| v.as_str()) {
                state.external_session_id = Some(thread_id.to_owned());
                events.push(HarnessEvent::ExternalSessionId(thread_id.to_owned()));
            }
        }
        Some("item.started") => {
            if let Some(item) = val.get("item") {
                let item_id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("codex_item_{}", state.tool_calls_executed + 1));
                let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match item_type {
                    "command_execution" => {
                        let cmd = item
                            .get("command")
                            .and_then(|v| v.as_str())
                            .unwrap_or("command");
                        let args_val = serde_json::json!({ "command": cmd });
                        let activity = activity_kind_for_tool("command_execution", Some(&args_val));
                        state.tool_calls_executed += 1;
                        state
                            .active_tools
                            .insert(item_id.clone(), "command_execution".to_owned());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: item_id,
                            tool_name: "command_execution".to_owned(),
                            activity_kind: activity,
                            summary: format!("exec({cmd})"),
                        });
                    }
                    "file_change" => {
                        state.tool_calls_executed += 1;
                        state
                            .active_tools
                            .insert(item_id.clone(), "file_change".to_owned());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: item_id,
                            tool_name: "file_change".to_owned(),
                            activity_kind: ActivityKind::Editing,
                            summary: "file_change".to_owned(),
                        });
                    }
                    "mcp_tool_call" => {
                        let tool_name = item
                            .get("tool")
                            .and_then(|v| v.as_str())
                            .unwrap_or("mcp_tool")
                            .to_owned();
                        let activity = activity_kind_for_tool(&tool_name, item.get("arguments"));
                        state.tool_calls_executed += 1;
                        state
                            .active_tools
                            .insert(item_id.clone(), tool_name.clone());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: item_id,
                            tool_name: tool_name.clone(),
                            activity_kind: activity,
                            summary: tool_name,
                        });
                    }
                    _ => {}
                }
            }
        }
        Some("item.completed") => {
            if let Some(item) = val.get("item") {
                let item_id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match item_type {
                    "reasoning" => {
                        if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                            if !text.is_empty() {
                                events.push(HarnessEvent::ThinkingDelta(text.to_owned()));
                            }
                        }
                    }
                    "agent_message" => {
                        if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                            state.final_message = Some(text.to_owned());
                            state.last_assistant_text = text.to_owned();
                            events.push(HarnessEvent::AssistantMessage(text.to_owned()));
                        }
                    }
                    "command_execution" | "file_change" | "mcp_tool_call" => {
                        let tool_name = state
                            .active_tools
                            .remove(&item_id)
                            .unwrap_or_else(|| item_type.to_owned());
                        let is_error = item
                            .get("exit_code")
                            .and_then(|v| v.as_i64())
                            .is_some_and(|code| code != 0)
                            || item.get("status").and_then(|v| v.as_str()) == Some("failed");
                        events.push(HarnessEvent::ToolFinished {
                            call_id: item_id,
                            tool_name,
                            is_error,
                        });
                    }
                    _ => {}
                }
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
        };
        let mut req = TurnRequest::new(principal, "cli:codex", "/tmp/ws", "hello");
        req.skip_permission_prompts = skip_permission_prompts;
        req.external_session_id = resume.map(ToOwned::to_owned);
        req
    }

    #[test]
    fn full_access_bypasses_codex_approvals_and_inner_sandbox_only_when_requested() {
        const FLAG: &str = "--dangerously-bypass-approvals-and-sandbox";
        let mcp = Path::new("/tmp/m.json");

        let full = build_codex_args(&request(true, None), mcp);
        assert_eq!(&full[..2], ["exec", "--json"]);
        assert!(full.iter().any(|a| a == FLAG));
        // Never combined with codex's own sandbox selection.
        assert!(!full.iter().any(|a| a == "--sandbox" || a == "-s"));
        assert_eq!(full.last().map(String::as_str), Some("hello"));

        // Exec-level flags must come before the `resume` subcommand.
        let resumed = build_codex_args(&request(true, Some("thread_1")), mcp);
        let flag_pos = resumed.iter().position(|a| a == FLAG);
        let resume_pos = resumed.iter().position(|a| a == "resume");
        assert!(flag_pos.is_some() && flag_pos < resume_pos);

        let default_mode = build_codex_args(&request(false, None), mcp);
        assert!(!default_mode.iter().any(|a| a == FLAG));
    }
}
