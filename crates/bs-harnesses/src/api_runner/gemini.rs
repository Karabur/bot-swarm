//! Google Gemini Generative Language API adapter (`api:gemini/<model>`) (`T3.6`).

use crate::api_runner::streaming::{parse_sse_text, u64_field, ProviderStream, StreamDelta};
use crate::api_runner::{ApiProviderResponse, ApiToolCall, ApiTurnMessage};
use crate::error::{HarnessError, Result};
use bs_mcp::McpToolDefinition;
use bs_proto::TokenUsage;
use bs_vault::OutgoingHttpRequest;
use reqwest::Method;
use serde_json::{json, Value};

const DEFAULT_GEMINI_BASE: &str = "https://generativelanguage.googleapis.com";

/// Builds an [`OutgoingHttpRequest`] for Gemini `streamGenerateContent` (SSE) with an
/// `x-goog-api-key` lease.
pub fn build_request(
    model: &str,
    base_url: Option<&str>,
    secret_lease: Option<&str>,
    system_preamble: &str,
    messages: &[ApiTurnMessage],
    tools: &[McpToolDefinition],
) -> Result<OutgoingHttpRequest> {
    let base = base_url
        .unwrap_or(DEFAULT_GEMINI_BASE)
        .trim_end_matches('/');
    let url = format!("{base}/v1beta/models/{model}:streamGenerateContent?alt=sse");

    let mut contents = Vec::new();
    let mut pending_fn_responses: Vec<Value> = Vec::new();

    for msg in messages {
        match msg {
            ApiTurnMessage::ToolResult {
                tool_name, content, ..
            } => {
                let parsed_content = serde_json::from_str::<Value>(content)
                    .unwrap_or_else(|_| json!({ "output": content }));
                pending_fn_responses.push(json!({
                    "functionResponse": {
                        "name": tool_name,
                        "response": { "result": parsed_content },
                    }
                }));
            }
            ApiTurnMessage::User { text, images } => {
                if !pending_fn_responses.is_empty() {
                    contents.push(json!({
                        "role": "user",
                        "parts": std::mem::take(&mut pending_fn_responses),
                    }));
                }
                let mut parts = Vec::new();
                if !text.is_empty() || images.is_empty() {
                    parts.push(json!({ "text": text }));
                }
                parts.extend(images.iter().map(|image| {
                    json!({ "inline_data": { "mime_type": image.mime, "data": image.data_base64 } })
                }));
                contents.push(json!({
                    "role": "user",
                    "parts": parts,
                }));
            }
            ApiTurnMessage::Assistant { text, tool_calls } => {
                if !pending_fn_responses.is_empty() {
                    contents.push(json!({
                        "role": "user",
                        "parts": std::mem::take(&mut pending_fn_responses),
                    }));
                }
                let mut parts = Vec::new();
                if !text.is_empty() {
                    parts.push(json!({ "text": text }));
                }
                for call in tool_calls {
                    parts.push(json!({
                        "functionCall": {
                            "name": call.name,
                            "args": call.arguments,
                        }
                    }));
                }
                contents.push(json!({
                    "role": "model",
                    "parts": parts,
                }));
            }
        }
    }

    if !pending_fn_responses.is_empty() {
        contents.push(json!({
            "role": "user",
            "parts": pending_fn_responses,
        }));
    }

    let mut body_obj = serde_json::Map::new();
    if !system_preamble.is_empty() {
        body_obj.insert(
            "systemInstruction".to_owned(),
            json!({ "parts": [{ "text": system_preamble }] }),
        );
    }
    body_obj.insert("contents".to_owned(), Value::Array(contents));

    if !tools.is_empty() {
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                })
            })
            .collect();
        body_obj.insert(
            "tools".to_owned(),
            json!([{ "functionDeclarations": decls }]),
        );
    }

    let body_bytes = serde_json::to_vec(&Value::Object(body_obj))?;

    let mut req = OutgoingHttpRequest::new(Method::POST, url)
        .with_header("content-type", "application/json")
        .with_body(body_bytes);

    if let Some(lease) = secret_lease {
        req = req.with_header("x-goog-api-key", lease);
    }

    Ok(req)
}

/// Parses a buffered Gemini reply: SSE text, one JSON response, or a JSON array of responses.
pub fn parse_response(body: &[u8]) -> Result<ApiProviderResponse> {
    let raw = std::str::from_utf8(body)
        .map_err(|err| HarnessError::Http(format!("non-UTF-8 Gemini response: {err}")))?;
    let trimmed = raw.trim();

    if trimmed.starts_with("data:") {
        return parse_sse_text(trimmed, ProviderStream::Gemini(GeminiStream::default()));
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| HarnessError::Http(format!("invalid Gemini JSON response: {err}")))?;
    let mut stream = GeminiStream::default();
    let mut sink = Vec::new();
    match &value {
        Value::Array(items) => {
            for item in items {
                stream.apply(item, &mut sink)?;
            }
        }
        other => stream.apply(other, &mut sink)?,
    }
    stream.finish()
}

/// Reads Gemini `usageMetadata`. `promptTokenCount` includes cached tokens and
/// `candidatesTokenCount` excludes thinking tokens; see [`TokenUsage`] for the normalized form.
fn parse_usage(value: Option<&Value>) -> Option<TokenUsage> {
    let value = value.filter(|v| v.is_object())?;
    let prompt = u64_field(value, "promptTokenCount").unwrap_or(0);
    let cached = u64_field(value, "cachedContentTokenCount").unwrap_or(0);
    let thoughts = u64_field(value, "thoughtsTokenCount").unwrap_or(0);
    let candidates = u64_field(value, "candidatesTokenCount").unwrap_or(0);
    Some(TokenUsage {
        input_tokens: prompt.saturating_sub(cached),
        output_tokens: candidates.saturating_add(thoughts),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: thoughts,
    })
}

/// Incremental state for a Gemini `streamGenerateContent?alt=sse` reply.
#[derive(Default)]
pub struct GeminiStream {
    text: String,
    thinking: String,
    tool_calls: Vec<ApiToolCall>,
    usage: Option<TokenUsage>,
}

impl GeminiStream {
    pub(crate) fn on_event(&mut self, payload: &str, out: &mut Vec<StreamDelta>) -> Result<()> {
        let chunk: Value = serde_json::from_str(payload)
            .map_err(|err| HarnessError::Http(format!("invalid Gemini SSE JSON chunk: {err}")))?;
        self.apply(&chunk, out)
    }

    fn apply(&mut self, chunk: &Value, out: &mut Vec<StreamDelta>) -> Result<()> {
        if let Some(err) = chunk.get("error").filter(|e| !e.is_null()) {
            let message = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| err.to_string());
            return Err(HarnessError::Http(format!(
                "Gemini stream error: {message}"
            )));
        }
        // Each chunk repeats the running totals; the last one wins.
        if let Some(usage) = parse_usage(chunk.get("usageMetadata")) {
            self.usage = Some(usage);
        }

        let Some(parts) = chunk
            .get("candidates")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("content"))
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
        else {
            return Ok(());
        };

        for part in parts {
            let is_thought = part
                .get("thought")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    if is_thought {
                        self.thinking.push_str(text);
                        out.push(StreamDelta::Thinking(text.to_owned()));
                    } else {
                        self.text.push_str(text);
                        out.push(StreamDelta::Text(text.to_owned()));
                    }
                }
            }

            if let Some(fc) = part.get("functionCall") {
                let name = fc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        HarnessError::Http("Gemini functionCall missing name".to_owned())
                    })?
                    .to_owned();
                let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let id = format!("gemini_call_{}", self.tool_calls.len() + 1);
                self.tool_calls.push(ApiToolCall {
                    id,
                    name,
                    arguments,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<ApiProviderResponse> {
        let mut response = ApiProviderResponse {
            text: self.text,
            tool_calls: self.tool_calls,
            usage: self.usage,
            ..ApiProviderResponse::default()
        };
        if !self.thinking.is_empty() {
            response.thinking.push(self.thinking);
        }
        Ok(response)
    }
}
