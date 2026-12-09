//! Anthropic Messages API adapter (`api:anthropic/<model>`) (`T3.6`).
//!
//! Requests set `stream: true`; [`AnthropicStream`] decodes the event stream.

use crate::api_runner::streaming::{parse_sse_text, u64_field, ProviderStream, StreamDelta};
use crate::api_runner::{ApiProviderResponse, ApiToolCall, ApiTurnMessage};
use crate::error::{HarnessError, Result};
use bs_mcp::McpToolDefinition;
use bs_proto::TokenUsage;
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
            ApiTurnMessage::User { text, images } => {
                if !pending_tool_results.is_empty() {
                    api_messages.push(json!({
                        "role": "user",
                        "content": std::mem::take(&mut pending_tool_results),
                    }));
                }
                let content = if images.is_empty() {
                    json!(text)
                } else {
                    // Images first, then the text that refers to them.
                    let mut blocks: Vec<Value> = images
                        .iter()
                        .map(|image| {
                            json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": image.mime,
                                    "data": image.data_base64,
                                },
                            })
                        })
                        .collect();
                    if !text.is_empty() {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                    Value::Array(blocks)
                };
                api_messages.push(json!({
                    "role": "user",
                    "content": content,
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
    body_obj.insert("stream".to_owned(), json!(true));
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
        .with_header("accept", "text/event-stream")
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
    merge_usage(&mut response.usage, value.get("usage"));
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
    parse_sse_text(sse, ProviderStream::Anthropic(AnthropicStream::default()))
}

/// Reads Anthropic `usage` (from `message_start.message.usage`, `message_delta.usage`, or a
/// whole JSON reply) into `usage`. Anthropic reports cumulative counts, so present fields
/// overwrite earlier values.
fn merge_usage(usage: &mut Option<TokenUsage>, value: Option<&Value>) {
    let Some(value) = value.filter(|v| v.is_object()) else {
        return;
    };
    let current = usage.get_or_insert_with(TokenUsage::default);
    if let Some(n) = u64_field(value, "input_tokens") {
        current.input_tokens = n;
    }
    if let Some(n) = u64_field(value, "output_tokens") {
        current.output_tokens = n;
    }
    if let Some(n) = u64_field(value, "cache_read_input_tokens") {
        current.cache_read_tokens = n;
    }
    if let Some(n) = u64_field(value, "cache_creation_input_tokens") {
        current.cache_write_tokens = n;
    }
}

#[derive(Default)]
struct SseBlock {
    kind: String,
    id: String,
    name: String,
    text_buf: String,
    json_buf: String,
}

/// Incremental state for an Anthropic `stream: true` Messages reply.
#[derive(Default)]
pub struct AnthropicStream {
    blocks: Vec<SseBlock>,
    usage: Option<TokenUsage>,
}

impl AnthropicStream {
    pub(crate) fn on_event(&mut self, payload: &str, out: &mut Vec<StreamDelta>) -> Result<()> {
        let event: Value = serde_json::from_str(payload).map_err(|err| {
            HarnessError::Http(format!("invalid Anthropic SSE JSON chunk: {err}"))
        })?;

        match event.get("type").and_then(|t| t.as_str()) {
            Some("message_start") => {
                merge_usage(
                    &mut self.usage,
                    event.get("message").and_then(|m| m.get("usage")),
                );
            }
            Some("message_delta") => merge_usage(&mut self.usage, event.get("usage")),
            Some("error") => {
                let err = event.get("error").unwrap_or(&Value::Null);
                let kind = err.get("type").and_then(|v| v.as_str()).unwrap_or("error");
                let message = err.get("message").and_then(|v| v.as_str()).unwrap_or("");
                return Err(HarnessError::Http(format!(
                    "Anthropic stream error `{kind}`: {message}"
                )));
            }
            Some("content_block_start") => {
                let idx = event
                    .get("index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.blocks.len() as u64) as usize;
                while self.blocks.len() <= idx {
                    self.blocks.push(SseBlock::default());
                }
                if let Some(cb) = event.get("content_block") {
                    let block = &mut self.blocks[idx];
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
                    let initial = cb
                        .get("text")
                        .or_else(|| cb.get("thinking"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    if !initial.is_empty() {
                        block.text_buf.push_str(initial);
                        match block.kind.as_str() {
                            "text" => out.push(StreamDelta::Text(initial.to_owned())),
                            "thinking" => out.push(StreamDelta::Thinking(initial.to_owned())),
                            _ => {}
                        }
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
                if let (Some(block), Some(delta)) = (self.blocks.get_mut(idx), event.get("delta")) {
                    match delta.get("type").and_then(|t| t.as_str()) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                                block.text_buf.push_str(t);
                                out.push(StreamDelta::Text(t.to_owned()));
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = delta.get("thinking").and_then(|v| v.as_str()) {
                                block.text_buf.push_str(t);
                                out.push(StreamDelta::Thinking(t.to_owned()));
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
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<ApiProviderResponse> {
        let mut response = ApiProviderResponse {
            usage: self.usage,
            ..ApiProviderResponse::default()
        };
        for block in self.blocks {
            match block.kind.as_str() {
                "thinking" if !block.text_buf.is_empty() => response.thinking.push(block.text_buf),
                "text" => response.text.push_str(&block.text_buf),
                "tool_use" => {
                    let arguments = if block.json_buf.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&block.json_buf).map_err(|err| {
                            HarnessError::Http(format!(
                                "invalid Anthropic tool input JSON for `{}`: {err}",
                                block.name
                            ))
                        })?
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
}
