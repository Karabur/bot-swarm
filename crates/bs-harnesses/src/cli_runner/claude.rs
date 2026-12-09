//! External `claude` CLI adapter (`--output-format stream-json`, `--mcp-config`, `--resume`) (`T3.7`).

use crate::cli_runner::{prompt_with_attachments, CliHarnessKind, CliParseState};
use crate::error::Result;
use crate::models::cli_model_args;
use crate::runner::{activity_kind_for_tool, HarnessEvent, TurnRequest};
use bs_proto::{ActivityKind, SessionState, SubagentId, TokenUsage, WorldSubagent};
use serde_json::Value;
use std::path::Path;

/// Builds the CLI arguments for non-interactive `claude` execution.
pub fn build_claude_args(req: &TurnRequest, mcp_config_path: &Path) -> Vec<String> {
    let mut args = vec![
        "-p".to_owned(),
        "--verbose".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--mcp-config".to_owned(),
        mcp_config_path.to_string_lossy().into_owned(),
    ];

    // Headless turns cannot answer permission prompts; the kernel sandbox is the boundary.
    if req.skip_permission_prompts {
        args.push("--permission-mode".to_owned());
        args.push("bypassPermissions".to_owned());
    }

    // The Bot's model and reasoning level. Without them the CLI uses its own defaults.
    let chosen = cli_model_args(CliHarnessKind::Claude, req.model.as_deref(), req.effort);
    if let Some(model) = chosen.model {
        args.push("--model".to_owned());
        args.push(model);
    }
    if let Some(effort) = chosen.effort {
        args.push("--effort".to_owned());
        args.push(effort.as_str().to_owned());
    }

    if !req.system_preamble.trim().is_empty() {
        args.push("--append-system-prompt".to_owned());
        args.push(req.system_preamble.clone());
    }

    if let Some(ref ext_id) = req.external_session_id {
        if !ext_id.trim().is_empty() {
            args.push("--resume".to_owned());
            args.push(ext_id.clone());
        }
    }

    // The CLI reads attached images itself, from the paths listed after the prompt.
    args.push(prompt_with_attachments(
        &req.prompt,
        &req.attachments,
        false,
    ));
    args
}

/// Parses a single scrubbed NDJSON line emitted by `claude --output-format stream-json`.
pub fn parse_ndjson_line(
    line: &str,
    req: &TurnRequest,
    state: &mut CliParseState,
) -> Result<Vec<HarnessEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        tracing::debug!(line = %trimmed, "ignoring non-JSON claude stdout line");
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    match val.get("type").and_then(|v| v.as_str()) {
        Some("system") => {
            if let Some(model) = val.get("model").and_then(|v| v.as_str()) {
                if !model.is_empty() {
                    state.model = Some(model.to_owned());
                }
            }
            if let Some(session_id) = val.get("session_id").and_then(|v| v.as_str()) {
                if state.external_session_id.as_deref() != Some(session_id) {
                    state.external_session_id = Some(session_id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(session_id.to_owned()));
                }
            }
        }
        Some("assistant") => {
            if let Some(session_id) = val.get("session_id").and_then(|v| v.as_str()) {
                if state.external_session_id.is_none() {
                    state.external_session_id = Some(session_id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(session_id.to_owned()));
                }
            }

            let content = val
                .get("message")
                .and_then(|m| m.get("content"))
                .or_else(|| val.get("content"))
                .and_then(|c| c.as_array());

            if let Some(blocks) = content {
                for block in blocks {
                    parse_assistant_block(block, req, state, &mut events);
                }
            }
        }
        Some("user") => {
            let content = val
                .get("message")
                .and_then(|m| m.get("content"))
                .or_else(|| val.get("content"))
                .and_then(|c| c.as_array());

            if let Some(blocks) = content {
                for block in blocks {
                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                        let call_id = block
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_owned();
                        let is_error = block
                            .get("is_error")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let tool_name = state
                            .active_tools
                            .remove(&call_id)
                            .unwrap_or_else(|| "unknown".to_owned());

                        events.push(HarnessEvent::ToolFinished {
                            call_id: call_id.clone(),
                            tool_name,
                            is_error,
                        });

                        if let Some(sub_id) = state.active_subagents.remove(&call_id) {
                            events.push(HarnessEvent::SubagentFinished {
                                subagent_id: sub_id,
                                status: if is_error {
                                    SessionState::Failed
                                } else {
                                    SessionState::Completed
                                },
                            });
                        }
                    }
                }
            }
        }
        Some("result") => {
            if let Some(session_id) = val.get("session_id").and_then(|v| v.as_str()) {
                if state.external_session_id.as_deref() != Some(session_id) {
                    state.external_session_id = Some(session_id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(session_id.to_owned()));
                }
            }
            // Tokens are used even when the run failed, so report them first.
            events.extend(result_usage_events(&val, state));
            let is_error = val.get("is_error").and_then(|v| v.as_bool()) == Some(true)
                || val
                    .get("subtype")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.starts_with("error"));
            if is_error {
                let detail = val
                    .get("result")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "claude reported `{}`",
                            val.get("subtype")
                                .and_then(|v| v.as_str())
                                .unwrap_or("error")
                        )
                    });
                state.result_error = Some(detail);
                return Ok(events);
            }
            if let Some(result_text) = val.get("result").and_then(|v| v.as_str()) {
                state.final_message = Some(result_text.to_owned());
                if !result_text.is_empty() && result_text != state.last_assistant_text {
                    state.last_assistant_text = result_text.to_owned();
                    events.push(HarnessEvent::AssistantMessage(result_text.to_owned()));
                }
            }
        }
        _ => {}
    }

    Ok(events)
}

/// Token usage from a claude `result` event.
///
/// `modelUsage` gives one entry per model the run used (for example a small model for
/// background work). Without it, the top-level `usage` is labeled with the model from the
/// `system` init event.
fn result_usage_events(val: &Value, state: &CliParseState) -> Vec<HarnessEvent> {
    let field = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64).unwrap_or(0);
    if let Some(per_model) = val.get("modelUsage").and_then(Value::as_object) {
        let mut models: Vec<(&String, &Value)> = per_model.iter().collect();
        models.sort_by(|a, b| a.0.cmp(b.0));
        let events: Vec<HarnessEvent> = models
            .into_iter()
            .map(|(model, u)| HarnessEvent::TokenUsage {
                model: Some(model.clone()),
                usage: TokenUsage {
                    input_tokens: field(u, "inputTokens"),
                    output_tokens: field(u, "outputTokens"),
                    cache_read_tokens: field(u, "cacheReadInputTokens"),
                    cache_write_tokens: field(u, "cacheCreationInputTokens"),
                    reasoning_tokens: 0,
                },
            })
            .filter(|ev| !matches!(ev, HarnessEvent::TokenUsage { usage, .. } if usage.is_empty()))
            .collect();
        if !events.is_empty() {
            return events;
        }
    }
    let Some(u) = val.get("usage").filter(|u| u.is_object()) else {
        return Vec::new();
    };
    let usage = TokenUsage {
        input_tokens: field(u, "input_tokens"),
        output_tokens: field(u, "output_tokens"),
        cache_read_tokens: field(u, "cache_read_input_tokens"),
        cache_write_tokens: field(u, "cache_creation_input_tokens"),
        reasoning_tokens: 0,
    };
    if usage.is_empty() {
        return Vec::new();
    }
    vec![HarnessEvent::TokenUsage {
        model: state.model.clone(),
        usage,
    }]
}

fn parse_assistant_block(
    block: &Value,
    req: &TurnRequest,
    state: &mut CliParseState,
    events: &mut Vec<HarnessEvent>,
) {
    match block.get("type").and_then(|v| v.as_str()) {
        Some("thinking") => {
            if let Some(thinking) = block.get("thinking").and_then(|v| v.as_str()) {
                if !thinking.is_empty() {
                    events.push(HarnessEvent::ThinkingDelta(thinking.to_owned()));
                }
            }
        }
        Some("text") => {
            if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    state.last_assistant_text = text.to_owned();
                    events.push(HarnessEvent::AssistantMessage(text.to_owned()));
                }
            }
        }
        Some("tool_use") => {
            let call_id = block
                .get("id")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("claude_call_{}", state.tool_calls_executed + 1));
            let name = block
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            let input = block.get("input");

            state.tool_calls_executed += 1;
            state.active_tools.insert(call_id.clone(), name.clone());

            if name == "Task" {
                let subagent_id = SubagentId::new_ulid();
                let role = input
                    .and_then(|i| {
                        i.get("subagent_type")
                            .or_else(|| i.get("description"))
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("subagent")
                    .to_owned();
                let world_sub = WorldSubagent {
                    id: subagent_id.clone(),
                    session_id: req.principal.session_id.clone(),
                    parent_subagent_id: None,
                    role: role.clone(),
                    state: SessionState::Acting,
                    activity: ActivityKind::Thinking,
                };
                state.active_subagents.insert(call_id.clone(), subagent_id);
                events.push(HarnessEvent::SubagentSpawned(world_sub));
                events.push(HarnessEvent::ToolStarted {
                    call_id,
                    tool_name: name,
                    activity_kind: ActivityKind::Thinking,
                    summary: format!("Task({role})"),
                });
            } else {
                let activity_kind = activity_kind_for_tool(&name, input);
                let summary = summarize_claude_tool(&name, input);
                events.push(HarnessEvent::ToolStarted {
                    call_id,
                    tool_name: name,
                    activity_kind,
                    summary,
                });
            }
        }
        _ => {}
    }
}

fn summarize_claude_tool(name: &str, input: Option<&Value>) -> String {
    let target = input.and_then(|i| {
        i.get("file_path")
            .or_else(|| i.get("path"))
            .or_else(|| i.get("command"))
            .or_else(|| i.get("pattern"))
            .and_then(|v| v.as_str())
    });
    match target {
        Some(t) => format!("{name}({t})"),
        None => name.to_owned(),
    }
}
