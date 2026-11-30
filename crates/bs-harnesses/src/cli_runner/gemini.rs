//! External `gemini` CLI adapter (`gemini -p ... --output-format stream-json`) (`T3.7`).

use crate::cli_runner::CliParseState;
use crate::error::Result;
use crate::runner::{activity_kind_for_tool, HarnessEvent, TurnRequest};
use serde_json::Value;
use std::path::Path;

/// Builds the CLI arguments for non-interactive `gemini` execution.
pub fn build_gemini_args(req: &TurnRequest, _mcp_config_path: &Path) -> Vec<String> {
    let combined_prompt = if req.system_preamble.trim().is_empty() {
        req.prompt.clone()
    } else {
        format!("{}\n\n{}", req.system_preamble, req.prompt)
    };

    let mut args = vec![
        "-p".to_owned(),
        combined_prompt,
        "--output-format".to_owned(),
        "stream-json".to_owned(),
    ];

    if let Some(ref ext_id) = req.external_session_id {
        if !ext_id.trim().is_empty() {
            args.push("--resume".to_owned());
            args.push(ext_id.clone());
        }
    }

    args
}

/// Parses a single scrubbed NDJSON line emitted by `gemini --output-format stream-json`.
pub fn parse_ndjson_line(line: &str, state: &mut CliParseState) -> Result<Vec<HarnessEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        tracing::debug!(line = %trimmed, "ignoring non-JSON gemini stdout line");
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    match val.get("type").and_then(|v| v.as_str()) {
        Some("init") => {
            if let Some(session_id) = val.get("session_id").and_then(|v| v.as_str()) {
                state.external_session_id = Some(session_id.to_owned());
                events.push(HarnessEvent::ExternalSessionId(session_id.to_owned()));
            }
        }
        Some("message") => {
            let role = val.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role == "assistant" {
                if let Some(content) = val.get("content").and_then(|v| v.as_str()) {
                    if !content.is_empty() {
                        state.last_assistant_text = content.to_owned();
                        events.push(HarnessEvent::AssistantMessage(content.to_owned()));
                    }
                }
            }
        }
        Some("thought") => {
            if let Some(content) = val.get("content").and_then(|v| v.as_str()) {
                if !content.is_empty() {
                    events.push(HarnessEvent::ThinkingDelta(content.to_owned()));
                }
            }
        }
        Some("tool_use") => {
            let call_id = val
                .get("tool_id")
                .or_else(|| val.get("id"))
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("gemini_call_{}", state.tool_calls_executed + 1));
            let name = val
                .get("tool_name")
                .or_else(|| val.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            let args = val.get("parameters").or_else(|| val.get("input"));
            let activity = activity_kind_for_tool(&name, args);

            state.tool_calls_executed += 1;
            state.active_tools.insert(call_id.clone(), name.clone());
            events.push(HarnessEvent::ToolStarted {
                call_id,
                tool_name: name.clone(),
                activity_kind: activity,
                summary: name,
            });
        }
        Some("tool_result") => {
            let call_id = val
                .get("tool_id")
                .or_else(|| val.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let tool_name = state
                .active_tools
                .remove(&call_id)
                .unwrap_or_else(|| "unknown".to_owned());
            let is_error = val.get("status").and_then(|v| v.as_str()) == Some("error");
            events.push(HarnessEvent::ToolFinished {
                call_id,
                tool_name,
                is_error,
            });
        }
        Some("result") => {
            if let Some(resp) = val
                .get("response")
                .or_else(|| val.get("result"))
                .and_then(|v| v.as_str())
            {
                state.final_message = Some(resp.to_owned());
                if !resp.is_empty() && resp != state.last_assistant_text {
                    state.last_assistant_text = resp.to_owned();
                    events.push(HarnessEvent::AssistantMessage(resp.to_owned()));
                }
            }
        }
        _ => {}
    }

    Ok(events)
}
