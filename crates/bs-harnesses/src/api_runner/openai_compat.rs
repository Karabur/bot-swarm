//! OpenAI-compatible Chat Completions adapter (`api:openai/<model>` & `api:ollama/<model>`) (`T3.6`).
//!
//! Requests set `stream: true` with `stream_options.include_usage`; [`OpenAiStream`] decodes
//! the event stream and assembles tool calls from their argument fragments.

use crate::api_runner::streaming::{parse_sse_text, u64_field, ProviderStream, StreamDelta};
use crate::api_runner::{ApiProviderResponse, ApiToolCall, ApiTurnMessage};
use crate::error::{HarnessError, Result};
use bs_mcp::McpToolDefinition;
use bs_proto::TokenUsage;
use bs_vault::OutgoingHttpRequest;
use reqwest::Method;
use serde_json::{json, Value};

const DEFAULT_OPENAI_BASE: &str = "https://api.openai.com";
const DEFAULT_OLLAMA_BASE: &str = "http://localhost:11434";
/// Default base URL for the xAI (Grok) OpenAI-compatible Chat Completions API.
pub const DEFAULT_XAI_BASE: &str = "https://api.x.ai";

/// Builds an [`OutgoingHttpRequest`] for OpenAI or Ollama `/v1/chat/completions`.
pub fn build_request(
    model: &str,
    base_url: Option<&str>,
    is_ollama: bool,
    secret_lease: Option<&str>,
    system_preamble: &str,
    messages: &[ApiTurnMessage],
    tools: &[McpToolDefinition],
) -> Result<OutgoingHttpRequest> {
    let default_base = if is_ollama {
        DEFAULT_OLLAMA_BASE
    } else {
        DEFAULT_OPENAI_BASE
    };
    build_request_with_default_base(
        model,
        base_url,
        default_base,
        secret_lease,
        system_preamble,
        messages,
        tools,
    )
}

/// Builds an [`OutgoingHttpRequest`] for any OpenAI-compatible `/v1/chat/completions` endpoint
/// (OpenAI, Ollama, xAI Grok) using `default_base` when `base_url` is `None`.
pub fn build_request_with_default_base(
    model: &str,
    base_url: Option<&str>,
    default_base: &str,
    secret_lease: Option<&str>,
    system_preamble: &str,
    messages: &[ApiTurnMessage],
    tools: &[McpToolDefinition],
) -> Result<OutgoingHttpRequest> {
    let base = base_url.unwrap_or(default_base).trim_end_matches('/');
    let url = format!("{base}/v1/chat/completions");

    let mut api_messages = Vec::new();
    if !system_preamble.is_empty() {
        api_messages.push(json!({
            "role": "system",
            "content": system_preamble,
        }));
    }

    for msg in messages {
        match msg {
            ApiTurnMessage::User { text, images } => {
                let content = if images.is_empty() {
                    json!(text)
                } else {
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({ "type": "text", "text": text }));
                    }
                    parts.extend(images.iter().map(|image| {
                        json!({ "type": "image_url", "image_url": { "url": image.data_url() } })
                    }));
                    Value::Array(parts)
                };
                api_messages.push(json!({
                    "role": "user",
                    "content": content,
                }));
            }
            ApiTurnMessage::Assistant { text, tool_calls } => {
                let mut obj = serde_json::Map::new();
                obj.insert("role".to_owned(), json!("assistant"));
                obj.insert(
                    "content".to_owned(),
                    if text.is_empty() && !tool_calls.is_empty() {
                        Value::Null
                    } else {
                        json!(text)
                    },
                );
                if !tool_calls.is_empty() {
                    let calls: Vec<Value> = tool_calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": {
                                    "name": c.name,
                                    "arguments": c.arguments.to_string(),
                                }
                            })
                        })
                        .collect();
                    obj.insert("tool_calls".to_owned(), Value::Array(calls));
                }
                api_messages.push(Value::Object(obj));
            }
            ApiTurnMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } => {
                api_messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": content,
                }));
            }
        }
    }

    let api_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        })
        .collect();

    let mut body_obj = serde_json::Map::new();
    body_obj.insert("model".to_owned(), json!(model));
    body_obj.insert("messages".to_owned(), Value::Array(api_messages));
    if !api_tools.is_empty() {
        body_obj.insert("tools".to_owned(), Value::Array(api_tools));
    }
    body_obj.insert("stream".to_owned(), json!(true));
    body_obj.insert(
        "stream_options".to_owned(),
        json!({ "include_usage": true }),
    );

    let body_bytes = serde_json::to_vec(&Value::Object(body_obj))?;

    let mut req = OutgoingHttpRequest::new(Method::POST, url)
        .with_header("content-type", "application/json")
        .with_header("accept", "text/event-stream")
        .with_body(body_bytes);

    if let Some(lease) = secret_lease {
        req = req.with_header("authorization", format!("Bearer {lease}"));
    }

    Ok(req)
}

/// Parses either a standard JSON or SSE `text/event-stream` OpenAI-compatible response.
pub fn parse_response(body: &[u8]) -> Result<ApiProviderResponse> {
    let raw = std::str::from_utf8(body)
        .map_err(|err| HarnessError::Http(format!("non-UTF-8 OpenAI response: {err}")))?;
    let trimmed = raw.trim();

    if trimmed.starts_with("data:") {
        return parse_sse_response(trimmed);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| HarnessError::Http(format!("invalid OpenAI JSON response: {err}")))?;

    let mut response = ApiProviderResponse {
        usage: parse_usage(value.get("usage")),
        ..ApiProviderResponse::default()
    };
    let Some(message) = value
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
    else {
        return Ok(response);
    };

    if let Some(reasoning) = message
        .get("reasoning_content")
        .or_else(|| message.get("reasoning"))
        .and_then(|v| v.as_str())
    {
        if !reasoning.is_empty() {
            response.thinking.push(reasoning.to_owned());
        }
    }

    if let Some(content) = message.get("content").and_then(|v| v.as_str()) {
        response.text.push_str(content);
    }

    if let Some(calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
        for (idx, call) in calls.iter().enumerate() {
            let id = call
                .get("id")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("call_{idx}"));
            let func = call.get("function").unwrap_or(&Value::Null);
            let name = func
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    HarnessError::Http("OpenAI tool_call missing function.name".to_owned())
                })?
                .to_owned();
            let arguments = parse_arguments_value(func.get("arguments"))?;
            response.tool_calls.push(ApiToolCall {
                id,
                name,
                arguments,
            });
        }
    }

    Ok(response)
}

fn parse_arguments_value(val: Option<&Value>) -> Result<Value> {
    match val {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(json!({})),
        Some(Value::String(s)) => serde_json::from_str(s).map_err(|err| {
            HarnessError::Http(format!("invalid OpenAI tool arguments JSON string: {err}"))
        }),
        Some(other) => Ok(other.clone()),
    }
}

fn parse_sse_response(sse: &str) -> Result<ApiProviderResponse> {
    parse_sse_text(sse, ProviderStream::OpenAi(OpenAiStream::default()))
}

/// Reads an OpenAI `usage` object. `prompt_tokens` includes cached tokens and
/// `completion_tokens` includes reasoning tokens; see [`TokenUsage`] for the normalized form.
fn parse_usage(value: Option<&Value>) -> Option<TokenUsage> {
    let value = value.filter(|v| v.is_object())?;
    let prompt = u64_field(value, "prompt_tokens").unwrap_or(0);
    let cached = value
        .get("prompt_tokens_details")
        .and_then(|d| u64_field(d, "cached_tokens"))
        .unwrap_or(0);
    let reasoning = value
        .get("completion_tokens_details")
        .and_then(|d| u64_field(d, "reasoning_tokens"))
        .unwrap_or(0);
    Some(TokenUsage {
        input_tokens: prompt.saturating_sub(cached),
        output_tokens: u64_field(value, "completion_tokens").unwrap_or(0),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: reasoning,
    })
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args_buf: String,
}

/// Incremental state for an OpenAI-compatible `stream: true` Chat Completions reply.
#[derive(Default)]
pub struct OpenAiStream {
    text: String,
    thinking: String,
    partial_calls: Vec<PartialCall>,
    usage: Option<TokenUsage>,
}

impl OpenAiStream {
    pub(crate) fn on_event(&mut self, payload: &str, out: &mut Vec<StreamDelta>) -> Result<()> {
        let chunk: Value = serde_json::from_str(payload)
            .map_err(|err| HarnessError::Http(format!("invalid OpenAI SSE JSON chunk: {err}")))?;

        if let Some(err) = chunk.get("error").filter(|e| !e.is_null()) {
            let message = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| err.to_string());
            return Err(HarnessError::Http(format!(
                "OpenAI stream error: {message}"
            )));
        }
        if let Some(usage) = parse_usage(chunk.get("usage")) {
            self.usage = Some(usage);
        }

        let Some(delta) = chunk
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("delta"))
        else {
            return Ok(());
        };

        if let Some(r) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(|v| v.as_str())
        {
            if !r.is_empty() {
                self.thinking.push_str(r);
                out.push(StreamDelta::Thinking(r.to_owned()));
            }
        }
        if let Some(c) = delta.get("content").and_then(|v| v.as_str()) {
            if !c.is_empty() {
                self.text.push_str(c);
                out.push(StreamDelta::Text(c.to_owned()));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in calls {
                let idx = tc
                    .get("index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.partial_calls.len() as u64) as usize;
                while self.partial_calls.len() <= idx {
                    self.partial_calls.push(PartialCall::default());
                }
                let entry = &mut self.partial_calls[idx];
                if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                    entry.id = id.to_owned();
                }
                if let Some(func) = tc.get("function") {
                    if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                        entry.args_buf.push_str(args);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<ApiProviderResponse> {
        let mut response = ApiProviderResponse {
            text: self.text,
            usage: self.usage,
            ..ApiProviderResponse::default()
        };
        if !self.thinking.is_empty() {
            response.thinking.push(self.thinking);
        }
        for (idx, tc) in self.partial_calls.into_iter().enumerate() {
            let arguments = if tc.args_buf.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&tc.args_buf).map_err(|err| {
                    HarnessError::Http(format!(
                        "invalid OpenAI tool arguments JSON for `{}`: {err}",
                        tc.name
                    ))
                })?
            };
            response.tool_calls.push(ApiToolCall {
                id: if tc.id.is_empty() {
                    format!("call_{idx}")
                } else {
                    tc.id
                },
                name: tc.name,
                arguments,
            });
        }
        Ok(response)
    }
}
