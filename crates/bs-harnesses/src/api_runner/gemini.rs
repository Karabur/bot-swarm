//! Google Gemini Generative Language API adapter (`api:gemini/<model>`) (`T3.6`).

use crate::api_runner::{ApiProviderResponse, ApiToolCall, ApiTurnMessage};
use crate::error::{HarnessError, Result};
use bs_mcp::McpToolDefinition;
use bs_vault::OutgoingHttpRequest;
use reqwest::Method;
use serde_json::{json, Value};

const DEFAULT_GEMINI_BASE: &str = "https://generativelanguage.googleapis.com";

/// Builds an [`OutgoingHttpRequest`] for Gemini `generateContent` with `x-goog-api-key` lease.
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
    let url = format!("{base}/v1beta/models/{model}:generateContent");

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
            ApiTurnMessage::User(text) => {
                if !pending_fn_responses.is_empty() {
                    contents.push(json!({
                        "role": "user",
                        "parts": std::mem::take(&mut pending_fn_responses),
                    }));
                }
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": text }],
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

/// Parses either a standard JSON or SSE `data:` Gemini `generateContent` response.
pub fn parse_response(body: &[u8]) -> Result<ApiProviderResponse> {
    let raw = std::str::from_utf8(body)
        .map_err(|err| HarnessError::Http(format!("non-UTF-8 Gemini response: {err}")))?;
    let trimmed = raw.trim();

    if trimmed.starts_with("data:") {
        let mut combined = ApiProviderResponse::default();
        for line in trimmed.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = data.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            let chunk: Value = serde_json::from_str(payload).map_err(|err| {
                HarnessError::Http(format!("invalid Gemini SSE JSON chunk: {err}"))
            })?;
            append_candidate_parts(&chunk, &mut combined)?;
        }
        return Ok(combined);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|err| HarnessError::Http(format!("invalid Gemini JSON response: {err}")))?;
    let mut response = ApiProviderResponse::default();
    append_candidate_parts(&value, &mut response)?;
    Ok(response)
}

fn append_candidate_parts(value: &Value, response: &mut ApiProviderResponse) -> Result<()> {
    let Some(parts) = value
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
            if is_thought {
                if !text.is_empty() {
                    response.thinking.push(text.to_owned());
                }
            } else {
                response.text.push_str(text);
            }
        }

        if let Some(fc) = part.get("functionCall") {
            let name = fc
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HarnessError::Http("Gemini functionCall missing name".to_owned()))?
                .to_owned();
            let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
            let id = format!("gemini_call_{}", response.tool_calls.len() + 1);
            response.tool_calls.push(ApiToolCall {
                id,
                name,
                arguments,
            });
        }
    }

    Ok(())
}
