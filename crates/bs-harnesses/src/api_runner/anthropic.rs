//! Anthropic Messages API adapter (`api:anthropic/<model>`) (`T3.6`).

use crate::api_runner::{ApiProviderResponse, ApiToolCall, ApiTurnMessage};
use crate::error::{HarnessError, Result};
use bs_mcp::McpToolDefinition;
use bs_vault::OutgoingHttpRequest;
use reqwest::Method;
use serde_json::{json, Value};

const DEFAULT_ANTHROPIC_BASE: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Builds an [`OutgoingHttpRequest`] targeting Anthropic `/v1/messages` with `{{BS_SECRET:...}}` auth.
pub fn build_request(
    model: &str,
    base_url: Option<&str>,
    secret_lease: Option<&str>,
    system_preamble: &str,
    messages: &[ApiTurnMessage],
    tools: &[McpToolDefinition],
) -> Result<OutgoingHttpRequest> {
    let base = base_url
        .unwrap_or(DEFAULT_ANTHROPIC_BASE)
        .trim_end_matches('/');
    let url = format!("{base}/v1/messages");

    let mut api_messages: Vec<Value> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();

    for msg in messages {
        match msg {
            ApiTurnMessage::ToolResult {
                tool_call_id,
                content,
                is_error,
                ..
            } => {
                pending_tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": tool_call_id,
                    "content": content,
                    "is_error": is_error,
                }));
            }
            ApiTurnMessage::User(text) => {
                if !pending_tool_results.is_empty() {
                    api_messages.push(json!({
                        "role": "user",
                        "content": std::mem::take(&mut pending_tool_results),
                    }));
                }
                api_messages.push(json!({
                    "role": "user",
                    "content": text,
                }));
            }
            ApiTurnMessage::Assistant { text, tool_calls } => {
                if !pending_tool_results.is_empty() {
                    api_messages.push(json!({
                        "role": "user",
                        "content": std::mem::take(&mut pending_tool_results),
                    }));
                }
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                for call in tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": call.arguments,
                    }));
                }
                api_messages.push(json!({
                    "role": "assistant",
                    "content": blocks,
                }));
            }
        }
    }

    if !pending_tool_results.is_empty() {
        api_messages.push(json!({
            "role": "user",
            "content": pending_tool_results,
        }));
    }

    let api_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema,
            })
        })
        .collect();

    let mut body_obj = serde_json::Map::new();
    body_obj.insert("model".to_owned(), json!(model));
    body_obj.insert("max_tokens".to_owned(), json!(4096));
    if !system_preamble.is_empty() {
        body_obj.insert("system".to_owned(), json!(system_preamble));
    }
    body_obj.insert("messages".to_owned(), Value::Array(api_messages));
    if !api_tools.is_empty() {
        body_obj.insert("tools".to_owned(), Value::Array(api_tools));
    }

    let body_bytes = serde_json::to_vec(&Value::Object(body_obj))?;

    let mut req = OutgoingHttpRequest::new(Method::POST, url)
        .with_header("content-type", "application/json")
        .with_header("anthropic-version", ANTHROPIC_VERSION)
        .with_body(body_bytes);

    if let Some(lease) = secret_lease {
        req = req.with_header("x-api-key", lease);
    }

    Ok(req)
}

/// Parses either a standard JSON or SSE `text/event-stream` Anthropic `/v1/messages` response.
pub fn parse_response(body: &[u8]) -> Result<ApiProviderResponse> {
    let raw = std::str::from_utf8(body)
        .map_err(|err| HarnessError::Http(format!("non-UTF-8 Anthropic response: {err}")))?;
    let trimmed = raw.trim();

    if trimmed.starts_with("event:") || trimmed.starts_with("data:") {
        return parse_sse_response(trimmed);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| HarnessError::Http(format!("invalid Anthropic JSON response: {err}")))?;

    let mut response = ApiProviderResponse::default();
    if let Some(blocks) = value.get("content").and_then(|c| c.as_array()) {
        for block in blocks {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("thinking") => {
                    if let Some(thinking) = block.get("thinking").and_then(|t| t.as_str()) {
                        if !thinking.is_empty() {
                            response.thinking.push(thinking.to_owned());
                        }
                    }
                }
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                        response.text.push_str(text);
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("call_1")
                        .to_owned();
                    let name = block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            HarnessError::Http("Anthropic tool_use block missing name".to_owned())
                        })?
                        .to_owned();
                    let arguments = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    response.tool_calls.push(ApiToolCall {
                        id,
                        name,
                        arguments,
                    });
                }
                _ => {}
            }
        }
    }

    Ok(response)
}

fn parse_sse_response(sse: &str) -> Result<ApiProviderResponse> {
    #[derive(Default)]
    struct SseBlock {
        kind: String,
        id: String,
        name: String,
        text_buf: String,
        json_buf: String,
    }

    let mut blocks: Vec<SseBlock> = Vec::new();
    let mut response = ApiProviderResponse::default();

    for line in sse.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let event: Value = serde_json::from_str(payload).map_err(|err| {
            HarnessError::Http(format!("invalid Anthropic SSE JSON chunk: {err}"))
        })?;

        match event.get("type").and_then(|t| t.as_str()) {
            Some("content_block_start") => {
                let idx = event
                    .get("index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(blocks.len() as u64) as usize;
                while blocks.len() <= idx {
                    blocks.push(SseBlock::default());
                }
                if let Some(cb) = event.get("content_block") {
                    let block = &mut blocks[idx];
                    block.kind = cb
                        .get("type")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    block.id = cb
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    block.name = cb
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    if let Some(txt) = cb.get("text").and_then(|v| v.as_str()) {
                        block.text_buf.push_str(txt);
                    }
                    if let Some(input) = cb.get("input") {
                        if input.is_object() && !input.as_object().is_some_and(|o| o.is_empty()) {
                            block.json_buf = input.to_string();
                        }
                    }
                }
            }
            Some("content_block_delta") => {
                let idx = event.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if let (Some(block), Some(delta)) = (blocks.get_mut(idx), event.get("delta")) {
                    match delta.get("type").and_then(|t| t.as_str()) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                block.text_buf.push_str(t);
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(|v| v.as_str()) {
                                block.text_buf.push_str(t);
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(p) = delta.get("partial_json").and_then(|v| v.as_str()) {
                                block.json_buf.push_str(p);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    for block in blocks {
        match block.kind.as_str() {
            "thinking" if !block.text_buf.is_empty() => response.thinking.push(block.text_buf),
            "text" => response.text.push_str(&block.text_buf),
            "tool_use" => {
                let arguments = if block.json_buf.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&block.json_buf)?
                };
                response.tool_calls.push(ApiToolCall {
                    id: if block.id.is_empty() {
                        "call_1".to_owned()
                    } else {
                        block.id
                    },
                    name: block.name,
                    arguments,
                });
            }
            _ => {}
        }
    }

    Ok(response)
}
