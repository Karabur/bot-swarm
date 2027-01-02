//! Native API runners (review-3 OPS-TESTS-A): request building per provider, stream and body
//! parsing, tool-call round trips and error mapping. The round trips use the production
//! `ReqwestTransport` against a mock provider on `127.0.0.1`; nothing leaves the machine.

use super::{anthropic, gemini, openai_compat, ApiAgentRunner, ApiToolCall, ApiTurnMessage};
use crate::error::HarnessError;
use crate::runner::{AgentRunner, CancellationToken, HarnessEvent, TurnOutcome, TurnRequest};
use crate::tests::{test_principal, AllowAllPolicy, MockMcpBackend};
use anyhow::{anyhow, Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bs_mcp::McpToolDefinition;
use bs_proto::{SessionKind, TokenUsage};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_vault::{
    InMemorySecretStore, OutgoingHttpRequest, ReqwestTransport, SecretLeaseManager, SecretScrubber,
    SecretSinkPolicy, SecretStore, VaultHttpClient, VaultHttpClientConfig,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn header_of<'a>(req: &'a OutgoingHttpRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn body_of(req: &OutgoingHttpRequest) -> Result<Value> {
    let bytes = req.body.as_deref().context("request has no body")?;
    Ok(serde_json::from_slice(bytes)?)
}

fn read_tool() -> McpToolDefinition {
    McpToolDefinition {
        name: "fs_read".to_owned(),
        description: "Read a file".to_owned(),
        input_schema: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
    }
}

/// A user prompt, an assistant turn with text and two tool calls, both results (the second
/// failed), and a follow-up prompt.
fn conversation() -> Vec<ApiTurnMessage> {
    vec![
        ApiTurnMessage::user("hi"),
        ApiTurnMessage::Assistant {
            text: "Checking".to_owned(),
            tool_calls: vec![
                ApiToolCall {
                    id: "c1".to_owned(),
                    name: "fs_read".to_owned(),
                    arguments: json!({ "path": "a.txt" }),
                },
                ApiToolCall {
                    id: "c2".to_owned(),
                    name: "glob".to_owned(),
                    arguments: json!({ "pattern": "*" }),
                },
            ],
        },
        ApiTurnMessage::ToolResult {
            tool_call_id: "c1".to_owned(),
            tool_name: "fs_read".to_owned(),
            content: r#"{"content":"A"}"#.to_owned(),
            is_error: false,
        },
        ApiTurnMessage::ToolResult {
            tool_call_id: "c2".to_owned(),
            tool_name: "glob".to_owned(),
            content: "no such dir".to_owned(),
            is_error: true,
        },
        ApiTurnMessage::user("next"),
    ]
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn anthropic_sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| {
            let name = e.get("type").and_then(Value::as_str).unwrap_or("message");
            format!("event: {name}\ndata: {e}\n\n")
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Request building
// ---------------------------------------------------------------------------

/// A user message with an attached image (and one with an image and no text).
fn image_messages() -> Vec<ApiTurnMessage> {
    let image = super::ApiImage {
        mime: "image/png".to_owned(),
        data_base64: "iVBORw0KGgo=".to_owned(),
    };
    vec![
        ApiTurnMessage::user("earlier"),
        ApiTurnMessage::Assistant {
            text: "ok".to_owned(),
            tool_calls: Vec::new(),
        },
        ApiTurnMessage::User {
            text: "What is in [image 1]?".to_owned(),
            images: vec![image.clone()],
        },
        ApiTurnMessage::Assistant {
            text: "A cat".to_owned(),
            tool_calls: Vec::new(),
        },
        ApiTurnMessage::User {
            text: String::new(),
            images: vec![image],
        },
    ]
}

#[test]
fn attached_images_are_native_image_parts_for_each_provider() -> Result<()> {
    let messages = image_messages();
    let anthropic_body = body_of(&anthropic::build_request(
        "claude-x",
        None,
        None,
        "",
        &messages,
        &[],
    )?)?;
    assert_eq!(
        anthropic_body["messages"],
        json!([
            { "role": "user", "content": "earlier" },
            { "role": "assistant", "content": [{ "type": "text", "text": "ok" }] },
            { "role": "user", "content": [
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } },
                { "type": "text", "text": "What is in [image 1]?" }
            ]},
            { "role": "assistant", "content": [{ "type": "text", "text": "A cat" }] },
            { "role": "user", "content": [
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } }
            ]}
        ])
    );

    let openai_body = body_of(&openai_compat::build_request(
        "gpt-x",
        None,
        false,
        None,
        "",
        &messages,
        &[],
    )?)?;
    assert_eq!(
        openai_body["messages"][2],
        json!({ "role": "user", "content": [
            { "type": "text", "text": "What is in [image 1]?" },
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } }
        ]})
    );
    assert_eq!(
        openai_body["messages"][4],
        json!({ "role": "user", "content": [
            { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } }
        ]})
    );
    assert_eq!(
        openai_body["messages"][0],
        json!({ "role": "user", "content": "earlier" })
    );

    let gemini_body = body_of(&gemini::build_request(
        "gemini-x",
        None,
        None,
        "",
        &messages,
        &[],
    )?)?;
    assert_eq!(
        gemini_body["contents"][2],
        json!({ "role": "user", "parts": [
            { "text": "What is in [image 1]?" },
            { "inline_data": { "mime_type": "image/png", "data": "iVBORw0KGgo=" } }
        ]})
    );
    assert_eq!(
        gemini_body["contents"][4],
        json!({ "role": "user", "parts": [
            { "inline_data": { "mime_type": "image/png", "data": "iVBORw0KGgo=" } }
        ]})
    );
    assert_eq!(
        gemini_body["contents"][0],
        json!({ "role": "user", "parts": [{ "text": "earlier" }] })
    );
    Ok(())
}

#[tokio::test]
async fn turn_images_are_read_and_checked_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let png = dir.path().join("a.png");
    std::fs::write(&png, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let fake = dir.path().join("b.png");
    std::fs::write(&fake, b"<svg onload=alert(1)>")?;
    let attachment = |path: &std::path::Path| crate::runner::TurnAttachment {
        label: "image 1".to_owned(),
        mime: "image/png".to_owned(),
        size: 16,
        path: path.to_path_buf(),
    };
    let mut req = TurnRequest::new(
        test_principal(bs_proto::SessionKind::Chat),
        "api:anthropic/claude-x",
        dir.path(),
        "hi",
    );
    req.attachments = vec![attachment(&png)];
    let images = super::load_turn_images(&req).await?;
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime, "image/png");
    assert_eq!(images[0].data_base64, "iVBORw0KGgoAAAANSUhEUg==");

    req.attachments = vec![attachment(&fake)];
    let err = super::load_turn_images(&req)
        .await
        .err()
        .context("fake png")?;
    assert!(err.to_string().contains("[image 1]"), "{err}");

    req.attachments = vec![attachment(&dir.path().join("gone.png"))];
    assert!(super::load_turn_images(&req).await.is_err());
    Ok(())
}

#[test]
fn anthropic_request_groups_tool_results_into_one_user_turn() -> Result<()> {
    let req = anthropic::build_request(
        "claude-x",
        Some("http://proxy.local/"),
        Some("{{LEASE}}"),
        "Be brief.",
        &conversation(),
        &[read_tool()],
    )?;
    assert_eq!(req.url, "http://proxy.local/v1/messages");
    assert_eq!(req.method, reqwest::Method::POST);
    assert_eq!(header_of(&req, "x-api-key"), Some("{{LEASE}}"));
    assert_eq!(header_of(&req, "anthropic-version"), Some("2023-06-01"));
    assert_eq!(header_of(&req, "accept"), Some("text/event-stream"));
    assert_eq!(
        body_of(&req)?,
        json!({
            "model": "claude-x",
            "max_tokens": 4096,
            "stream": true,
            "system": "Be brief.",
            "messages": [
                { "role": "user", "content": "hi" },
                { "role": "assistant", "content": [
                    { "type": "text", "text": "Checking" },
                    { "type": "tool_use", "id": "c1", "name": "fs_read", "input": { "path": "a.txt" } },
                    { "type": "tool_use", "id": "c2", "name": "glob", "input": { "pattern": "*" } }
                ]},
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "c1", "content": "{\"content\":\"A\"}", "is_error": false },
                    { "type": "tool_result", "tool_use_id": "c2", "content": "no such dir", "is_error": true }
                ]},
                { "role": "user", "content": "next" }
            ],
            "tools": [{
                "name": "fs_read",
                "description": "Read a file",
                "input_schema": { "type": "object", "properties": { "path": { "type": "string" } } }
            }]
        })
    );

    // No preamble, no tools, no lease: those keys and the auth header are left out, and the
    // default endpoint is used. Trailing tool results still go out as a user turn.
    let bare = anthropic::build_request("claude-x", None, None, "", &conversation()[..3], &[])?;
    assert_eq!(bare.url, "https://api.anthropic.com/v1/messages");
    assert_eq!(header_of(&bare, "x-api-key"), None);
    let body = body_of(&bare)?;
    assert!(
        body.get("system").is_none() && body.get("tools").is_none(),
        "{body}"
    );
    assert_eq!(body["messages"][2]["role"], "user");
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "c1");
    Ok(())
}

#[test]
fn openai_request_sends_tool_calls_as_function_json_strings() -> Result<()> {
    let req = openai_compat::build_request(
        "gpt-x",
        None,
        false,
        Some("{{LEASE}}"),
        "Be brief.",
        &conversation(),
        &[read_tool()],
    )?;
    assert_eq!(req.url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(header_of(&req, "authorization"), Some("Bearer {{LEASE}}"));
    assert_eq!(header_of(&req, "accept"), Some("text/event-stream"));
    assert_eq!(
        body_of(&req)?,
        json!({
            "model": "gpt-x",
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": [
                { "role": "system", "content": "Be brief." },
                { "role": "user", "content": "hi" },
                { "role": "assistant", "content": "Checking", "tool_calls": [
                    { "id": "c1", "type": "function", "function": { "name": "fs_read", "arguments": "{\"path\":\"a.txt\"}" } },
                    { "id": "c2", "type": "function", "function": { "name": "glob", "arguments": "{\"pattern\":\"*\"}" } }
                ]},
                { "role": "tool", "tool_call_id": "c1", "content": "{\"content\":\"A\"}" },
                { "role": "tool", "tool_call_id": "c2", "content": "no such dir" },
                { "role": "user", "content": "next" }
            ],
            "tools": [{ "type": "function", "function": {
                "name": "fs_read",
                "description": "Read a file",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } } }
            }}]
        })
    );

    // An assistant turn with only tool calls has `content: null`.
    let only_calls = vec![ApiTurnMessage::Assistant {
        text: String::new(),
        tool_calls: vec![ApiToolCall {
            id: "c9".to_owned(),
            name: "glob".to_owned(),
            arguments: json!({}),
        }],
    }];
    let body = body_of(&openai_compat::build_request(
        "gpt-x",
        None,
        false,
        None,
        "",
        &only_calls,
        &[],
    )?)?;
    assert_eq!(body["messages"][0]["content"], Value::Null);
    assert!(body.get("tools").is_none());

    // Ollama: local default endpoint, and no auth header without a lease.
    let ollama = openai_compat::build_request("llama3", None, true, None, "", &[], &[])?;
    assert_eq!(ollama.url, "http://localhost:11434/v1/chat/completions");
    assert_eq!(header_of(&ollama, "authorization"), None);

    // xAI (Grok): api.x.ai default endpoint with Bearer auth.
    let xai = openai_compat::build_request_with_default_base(
        "grok-4.6",
        None,
        openai_compat::DEFAULT_XAI_BASE,
        Some("{{LEASE}}"),
        "Be brief.",
        &conversation(),
        &[read_tool()],
    )?;
    assert_eq!(xai.url, "https://api.x.ai/v1/chat/completions");
    assert_eq!(header_of(&xai, "authorization"), Some("Bearer {{LEASE}}"));
    assert_eq!(body_of(&xai)?["model"], "grok-4.6");
    assert_eq!(
        super::parse_api_harness_spec("api:xai/grok-4.6")?,
        super::ApiProviderKind::Xai {
            model: "grok-4.6".to_owned()
        }
    );
    assert_eq!(
        super::parse_api_harness_spec("api:grok/grok-4.6")?,
        super::ApiProviderKind::Xai {
            model: "grok-4.6".to_owned()
        }
    );
    Ok(())
}

#[test]
fn gemini_request_maps_turns_to_model_parts_and_function_responses() -> Result<()> {
    let req = gemini::build_request(
        "gemini-x",
        Some("http://proxy.local"),
        Some("{{LEASE}}"),
        "Be brief.",
        &conversation(),
        &[read_tool()],
    )?;
    assert_eq!(
        req.url,
        "http://proxy.local/v1beta/models/gemini-x:streamGenerateContent?alt=sse"
    );
    assert_eq!(header_of(&req, "x-goog-api-key"), Some("{{LEASE}}"));
    assert!(
        !req.url.contains("LEASE"),
        "the key goes in a header, not the URL"
    );
    assert_eq!(
        body_of(&req)?,
        json!({
            "systemInstruction": { "parts": [{ "text": "Be brief." }] },
            "contents": [
                { "role": "user", "parts": [{ "text": "hi" }] },
                { "role": "model", "parts": [
                    { "text": "Checking" },
                    { "functionCall": { "name": "fs_read", "args": { "path": "a.txt" } } },
                    { "functionCall": { "name": "glob", "args": { "pattern": "*" } } }
                ]},
                { "role": "user", "parts": [
                    // JSON tool output is passed as JSON; plain text is wrapped.
                    { "functionResponse": { "name": "fs_read", "response": { "result": { "content": "A" } } } },
                    { "functionResponse": { "name": "glob", "response": { "result": { "output": "no such dir" } } } }
                ]},
                { "role": "user", "parts": [{ "text": "next" }] }
            ],
            "tools": [{ "functionDeclarations": [{
                "name": "fs_read",
                "description": "Read a file",
                "parameters": { "type": "object", "properties": { "path": { "type": "string" } } }
            }]}]
        })
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Parsing whole bodies and stream events
// ---------------------------------------------------------------------------

#[test]
fn anthropic_parsing_reads_blocks_and_rejects_bad_tool_input() -> Result<()> {
    let parsed = anthropic::parse_response(
        json!({
            "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "Hello " },
                { "type": "text", "text": "there" },
                { "type": "tool_use", "id": "tu_9", "name": "glob", "input": { "pattern": "*.rs" } }
            ],
            "usage": { "input_tokens": 7, "output_tokens": 3, "cache_read_input_tokens": 2 }
        })
        .to_string()
        .as_bytes(),
    )?;
    assert_eq!(parsed.thinking, vec!["hmm".to_owned()]);
    assert_eq!(parsed.text, "Hello there");
    assert_eq!(
        parsed.tool_calls,
        vec![ApiToolCall {
            id: "tu_9".to_owned(),
            name: "glob".to_owned(),
            arguments: json!({ "pattern": "*.rs" }),
        }]
    );
    assert_eq!(
        parsed.usage,
        Some(TokenUsage {
            input_tokens: 7,
            output_tokens: 3,
            cache_read_tokens: 2,
            ..TokenUsage::default()
        })
    );

    // A whole body may also be SSE text.
    let sse_body = anthropic_sse(&[
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"fs_read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"x\"}"}}),
    ]);
    let parsed = anthropic::parse_response(sse_body.as_bytes())?;
    assert_eq!(parsed.tool_calls[0].arguments, json!({ "path": "x" }));

    // Broken tool input JSON, a tool block without a name, invalid JSON, non-UTF-8.
    let broken = anthropic_sse(&[
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"fs_read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
    ]);
    let err = anthropic::parse_response(broken.as_bytes())
        .err()
        .context("broken tool input accepted")?;
    assert!(err
        .to_string()
        .contains("invalid Anthropic tool input JSON for `fs_read`"));
    let nameless = json!({ "content": [{ "type": "tool_use", "id": "t", "input": {} }] });
    assert!(anthropic::parse_response(nameless.to_string().as_bytes()).is_err());
    assert!(matches!(
        anthropic::parse_response(b"{not json"),
        Err(HarnessError::Http(_))
    ));
    assert!(matches!(
        anthropic::parse_response(&[0xff, 0xfe]),
        Err(HarnessError::Http(_))
    ));
    Ok(())
}

#[test]
fn openai_parsing_assembles_interleaved_calls_and_maps_usage() -> Result<()> {
    let body = sse(&[
        json!({"choices":[{"delta":{"content":"On it. "}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"name":"glob","arguments":"{\"pattern\":"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"fs_read","arguments":"{\"path\":\"a\"}"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"*\"}"}}]}}]}),
        json!({"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":20,
            "prompt_tokens_details":{"cached_tokens":30},
            "completion_tokens_details":{"reasoning_tokens":5}}}),
    ]) + "data: [DONE]\n\n";
    let parsed = openai_compat::parse_response(body.as_bytes())?;
    assert_eq!(parsed.text, "On it. ");
    assert_eq!(
        parsed.tool_calls,
        vec![
            ApiToolCall {
                id: "call_a".to_owned(),
                name: "fs_read".to_owned(),
                arguments: json!({ "path": "a" }),
            },
            // No id was sent for the second call; it gets one from its index.
            ApiToolCall {
                id: "call_1".to_owned(),
                name: "glob".to_owned(),
                arguments: json!({ "pattern": "*" }),
            },
        ]
    );
    assert_eq!(
        parsed.usage,
        Some(TokenUsage {
            input_tokens: 70,
            output_tokens: 20,
            cache_read_tokens: 30,
            cache_write_tokens: 0,
            reasoning_tokens: 5,
        })
    );

    // A buffered JSON reply: arguments as a string or as an object, reasoning as thinking.
    let parsed = openai_compat::parse_response(
        json!({"choices":[{"message":{
            "content": null,
            "reasoning_content": "think",
            "tool_calls": [
                { "id": "x1", "function": { "name": "fs_read", "arguments": "{\"path\":\"b\"}" } },
                { "function": { "name": "glob", "arguments": { "pattern": "*" } } },
                { "function": { "name": "grep", "arguments": "" } }
            ]
        }}]})
        .to_string()
        .as_bytes(),
    )?;
    assert_eq!(parsed.thinking, vec!["think".to_owned()]);
    assert_eq!(parsed.text, "");
    let calls: Vec<(&str, &str, Value)> = parsed
        .tool_calls
        .iter()
        .map(|c| (c.id.as_str(), c.name.as_str(), c.arguments.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![
            ("x1", "fs_read", json!({ "path": "b" })),
            ("call_1", "glob", json!({ "pattern": "*" })),
            ("call_2", "grep", json!({})),
        ]
    );

    // Errors: bad argument JSON (buffered and streamed), a stream error chunk, no name.
    let bad_args = json!({"choices":[{"message":{"tool_calls":[{"function":{"name":"glob","arguments":"{oops"}}]}}]});
    assert!(openai_compat::parse_response(bad_args.to_string().as_bytes()).is_err());
    let bad_stream = sse(&[
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"glob","arguments":"{oops"}}]}}]}),
    ]);
    let err = openai_compat::parse_response(bad_stream.as_bytes())
        .err()
        .context("bad streamed arguments accepted")?;
    assert!(err
        .to_string()
        .contains("invalid OpenAI tool arguments JSON for `glob`"));
    let error_chunk = sse(&[json!({"error":{"message":"rate limited","type":"rate_limit"}})]);
    let err = openai_compat::parse_response(error_chunk.as_bytes())
        .err()
        .context("stream error accepted")?;
    assert!(err
        .to_string()
        .contains("OpenAI stream error: rate limited"));
    let nameless =
        json!({"choices":[{"message":{"tool_calls":[{"function":{"arguments":"{}"}}]}}]});
    assert!(openai_compat::parse_response(nameless.to_string().as_bytes()).is_err());
    Ok(())
}

#[test]
fn gemini_parsing_handles_arrays_thoughts_usage_and_errors() -> Result<()> {
    let parsed = gemini::parse_response(
        json!([
            { "candidates": [{ "content": { "parts": [
                { "text": "plan", "thought": true },
                { "text": "Reading " }
            ]}}], "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 1 } },
            { "candidates": [{ "content": { "parts": [
                { "text": "now." },
                { "functionCall": { "name": "fs_read", "args": { "path": "a" } } },
                { "functionCall": { "name": "glob" } }
            ]}}], "usageMetadata": {
                "promptTokenCount": 10, "cachedContentTokenCount": 4,
                "candidatesTokenCount": 6, "thoughtsTokenCount": 2
            } }
        ])
        .to_string()
        .as_bytes(),
    )?;
    assert_eq!(parsed.thinking, vec!["plan".to_owned()]);
    assert_eq!(parsed.text, "Reading now.");
    assert_eq!(
        parsed.tool_calls,
        vec![
            ApiToolCall {
                id: "gemini_call_1".to_owned(),
                name: "fs_read".to_owned(),
                arguments: json!({ "path": "a" }),
            },
            ApiToolCall {
                id: "gemini_call_2".to_owned(),
                name: "glob".to_owned(),
                arguments: json!({}),
            },
        ]
    );
    // The running totals of the last chunk win.
    assert_eq!(
        parsed.usage,
        Some(TokenUsage {
            input_tokens: 6,
            output_tokens: 8,
            cache_read_tokens: 4,
            cache_write_tokens: 0,
            reasoning_tokens: 2,
        })
    );

    let err = gemini::parse_response(
        sse(&[json!({"error":{"code":429,"message":"quota exceeded"}})]).as_bytes(),
    )
    .err()
    .context("Gemini error accepted")?;
    assert!(err
        .to_string()
        .contains("Gemini stream error: quota exceeded"));
    let nameless = json!({"candidates":[{"content":{"parts":[{"functionCall":{"args":{}}}]}}]});
    assert!(gemini::parse_response(nameless.to_string().as_bytes()).is_err());
    assert!(gemini::parse_response(b"data: {broken\n\n").is_err());
    Ok(())
}

// ---------------------------------------------------------------------------
// Mock provider on 127.0.0.1
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn sse(body: String) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body,
        }
    }

    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct ServerState {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<Seen>>,
}

struct MockProvider {
    base: String,
    state: Arc<ServerState>,
    task: tokio::task::JoinHandle<()>,
}

impl MockProvider {
    async fn start(replies: Vec<Reply>) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let state = Arc::new(ServerState {
            replies: Mutex::new(replies.into()),
            seen: Mutex::new(Vec::new()),
        });
        let app = axum::Router::new()
            .fallback(serve_reply)
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            base: format!("http://127.0.0.1:{port}"),
            state,
            task,
        })
    }

    fn seen(&self) -> Vec<Seen> {
        self.state
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_reply(
    State(state): State<Arc<ServerState>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    state
        .seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Seen {
            path: uri.to_string(),
            headers: headers
                .iter()
                .map(|(k, v)| {
                    (
                        k.as_str().to_owned(),
                        v.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect(),
            body: serde_json::from_slice(&body).unwrap_or(Value::Null),
        });
    let reply = state
        .replies
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop_front();
    let Some(reply) = reply else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "no scripted reply left").into_response();
    };
    // Small pieces, so the client reads a real chunked stream.
    let chunks: Vec<std::result::Result<Bytes, Infallible>> = reply
        .body
        .as_bytes()
        .chunks(7)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    (
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, reply.content_type)],
        Body::from_stream(futures_util::stream::iter(chunks)),
    )
        .into_response()
}

const PROVIDER_SECRET: &str = "sk-mock-provider-secret-424242";

struct Fixture {
    workspace: TempDir,
    leases: Arc<SecretLeaseManager>,
    scrubber: Arc<SecretScrubber>,
    lease: String,
    principal: bs_mcp::McpSessionPrincipal,
}

fn fixture() -> Result<Fixture> {
    let workspace = TempDir::new()?;
    std::fs::write(workspace.path().join("note.txt"), "hello world\n")?;
    let store = Arc::new(InMemorySecretStore::new());
    store.put_secret("llm_key", PROVIDER_SECRET.to_owned().into())?;
    let leases = Arc::new(SecretLeaseManager::new(store.clone()));
    let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
    let principal = test_principal(SessionKind::Chat);
    let lease = leases.mint_lease(
        &principal.session_id,
        "llm_key",
        SecretSinkPolicy {
            allowed_domains: vec!["127.0.0.1".to_owned()],
            allow_sudo_askpass: false,
            allow_ssh_key: false,
            require_per_use_approval: false,
        },
        Duration::from_secs(60),
    )?;
    Ok(Fixture {
        workspace,
        leases,
        scrubber,
        lease: lease.into_inner(),
        principal,
    })
}

async fn run_against(
    fx: &Fixture,
    server: &MockProvider,
    harness: &str,
    with_lease: bool,
    max_tool_turns: Option<usize>,
) -> Result<(crate::Result<TurnOutcome>, Vec<HarnessEvent>)> {
    let http = VaultHttpClient::with_config(
        Arc::clone(&fx.leases),
        fx.scrubber.clone(),
        Arc::new(ReqwestTransport::new()?),
        VaultHttpClientConfig {
            allow_insecure_localhost_for_tests: true,
            ..VaultHttpClientConfig::default()
        },
    );
    let runner = ApiAgentRunner::new(
        Arc::new(http),
        Arc::new(AllowAllPolicy),
        Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
        Arc::clone(&fx.scrubber),
        Arc::new(MockMcpBackend::default()),
    );
    let mut req = TurnRequest::new(
        fx.principal.clone(),
        harness,
        fx.workspace.path(),
        "Read note.txt",
    );
    req.system_preamble = "You are a test bot.".to_owned();
    req.api_base_url = Some(server.base.clone());
    if with_lease {
        req.api_secret_lease = Some(fx.lease.clone());
    }
    if let Some(max) = max_tool_turns {
        req.max_tool_turns = max;
    }
    let (tx, mut rx) = mpsc::channel(4096);
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        runner.run_turn(req, tx, CancellationToken::new()),
    )
    .await
    .map_err(|_| anyhow!("turn timed out"))?;
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    Ok((outcome, events))
}

fn anthropic_tool_turn(id: &str, name: &str, input_json: &str) -> String {
    anthropic_sse(&[
        json!({"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input_json}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
    ])
}

fn anthropic_text_turn(text: &str) -> String {
    anthropic_sse(&[
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_stop"}),
    ])
}

fn finished_tools(events: &[HarnessEvent]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ToolFinished {
                tool_name,
                is_error,
                ..
            } => Some((tool_name.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Round trips over HTTP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn anthropic_round_trip_over_http_returns_tool_results_to_the_model() -> Result<()> {
    let fx = fixture()?;
    let server = MockProvider::start(vec![
        Reply::sse(anthropic_tool_turn(
            "tu_1",
            "fs_read",
            r#"{"path":"note.txt"}"#,
        )),
        Reply::sse(anthropic_text_turn("The note says hello world.")),
    ])
    .await?;
    let (outcome, events) = run_against(&fx, &server, "api:anthropic/claude-x", true, None).await?;
    let outcome = outcome?;
    assert_eq!(outcome.final_message, "The note says hello world.");
    assert_eq!(outcome.tool_calls_executed, 1);
    assert_eq!(finished_tools(&events), vec![("fs_read".to_owned(), false)]);

    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    for req in &seen {
        assert_eq!(req.path, "/v1/messages");
        // The lease became the real key only on the wire.
        assert_eq!(req.header("x-api-key"), Some(PROVIDER_SECRET));
        assert_eq!(req.header("anthropic-version"), Some("2023-06-01"));
        assert_eq!(req.body["system"], "You are a test bot.");
        assert_eq!(req.body["stream"], true);
        assert!(req.body["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| t["name"] == "fs_read")));
    }
    assert_eq!(
        seen[0].body["messages"],
        json!([{ "role": "user", "content": "Read note.txt" }])
    );

    // Turn 2 replays the tool call and carries its result under the same id.
    let msgs = &seen[1].body["messages"];
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(
        msgs[1]["content"],
        json!([{ "type": "tool_use", "id": "tu_1", "name": "fs_read", "input": { "path": "note.txt" } }])
    );
    assert_eq!(msgs[2]["content"][0]["tool_use_id"], "tu_1");
    assert_eq!(msgs[2]["content"][0]["is_error"], false);
    let result: Value = serde_json::from_str(
        msgs[2]["content"][0]["content"]
            .as_str()
            .context("tool result is text")?,
    )?;
    assert_eq!(result["content"], "hello world\n");

    let usage: Vec<TokenUsage> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::TokenUsage { usage, .. } => Some(*usage),
            _ => None,
        })
        .collect();
    assert_eq!(usage[0].input_tokens, 5);
    assert_eq!(usage[0].output_tokens, 4);
    Ok(())
}

#[tokio::test]
async fn openai_and_ollama_round_trips_over_http() -> Result<()> {
    let fx = fixture()?;
    let tool_turn = sse(&[
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"fs_read","arguments":""}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"note.txt\"}"}}]}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
    ]) + "data: [DONE]\n\n";
    let text_turn = sse(&[
        json!({"choices":[{"delta":{"content":"Done: "}}]}),
        json!({"choices":[{"delta":{"content":"hello world"}}]}),
    ]) + "data: [DONE]\n\n";

    for (harness, with_lease) in [("api:openai/gpt-x", true), ("api:ollama/llama3", false)] {
        let server = MockProvider::start(vec![
            Reply::sse(tool_turn.clone()),
            Reply::sse(text_turn.clone()),
        ])
        .await?;
        let (outcome, _events) = run_against(&fx, &server, harness, with_lease, None).await?;
        assert_eq!(outcome?.final_message, "Done: hello world", "{harness}");

        let seen = server.seen();
        assert_eq!(seen.len(), 2, "{harness}");
        assert_eq!(seen[0].path, "/v1/chat/completions");
        let expected_auth = with_lease.then(|| format!("Bearer {PROVIDER_SECRET}"));
        assert_eq!(
            seen[0].header("authorization").map(str::to_owned),
            expected_auth,
            "{harness}"
        );
        let msgs = &seen[1].body["messages"];
        assert_eq!(
            msgs[0],
            json!({ "role": "system", "content": "You are a test bot." })
        );
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            msgs[2]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"note.txt\"}"
        );
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "call_1");
        assert!(msgs[3]["content"]
            .as_str()
            .is_some_and(|c| c.contains("hello world")));
    }
    Ok(())
}

#[tokio::test]
async fn gemini_round_trip_over_http() -> Result<()> {
    let fx = fixture()?;
    let server = MockProvider::start(vec![
        Reply::sse(sse(&[
            json!({"candidates":[{"content":{"role":"model","parts":[
                {"functionCall":{"name":"fs_read","args":{"path":"note.txt"}}}
            ]}}]}),
        ])),
        // A proxy that ignored `alt=sse`: the buffered JSON path handles it.
        Reply::json(
            200,
            json!({"candidates":[{"content":{"parts":[{"text":"Gemini read it."}]}}]}),
        ),
    ])
    .await?;
    let (outcome, _events) = run_against(&fx, &server, "api:gemini/gemini-x", true, None).await?;
    assert_eq!(outcome?.final_message, "Gemini read it.");

    let seen = server.seen();
    assert_eq!(
        seen[0].path,
        "/v1beta/models/gemini-x:streamGenerateContent?alt=sse"
    );
    assert_eq!(seen[0].header("x-goog-api-key"), Some(PROVIDER_SECRET));
    let contents = &seen[1].body["contents"];
    assert_eq!(
        contents[1],
        json!({ "role": "model", "parts": [{ "functionCall": { "name": "fs_read", "args": { "path": "note.txt" } } }] })
    );
    let response = &contents[2]["parts"][0]["functionResponse"];
    assert_eq!(response["name"], "fs_read");
    assert_eq!(response["response"]["result"]["content"], "hello world\n");
    Ok(())
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

#[tokio::test]
async fn http_errors_map_to_scrubbed_harness_errors() -> Result<()> {
    let fx = fixture()?;
    for (status, harness) in [
        (401u16, "api:anthropic/claude-x"),
        (429, "api:openai/gpt-x"),
        (500, "api:gemini/gemini-x"),
    ] {
        // A provider that echoes the key it got must not put it in our error text.
        let server = MockProvider::start(vec![Reply::json(
            status,
            json!({ "error": { "message": format!("bad key {PROVIDER_SECRET}") } }),
        )])
        .await?;
        let (outcome, events) = run_against(&fx, &server, harness, true, None).await?;
        let err = outcome.err().context("HTTP error accepted")?;
        let text = err.to_string();
        assert!(matches!(err, HarnessError::Http(_)), "{harness}: {err:?}");
        assert!(text.contains(&format!("HTTP {status}")), "{text}");
        assert!(!text.contains(PROVIDER_SECRET), "secret leaked: {text}");
        assert!(text.contains("<REDACTED:llm_key>"), "{text}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, HarnessEvent::AssistantMessage(_))),
            "{harness}"
        );
        assert_eq!(server.seen().len(), 1, "no retry on {status}");
    }
    Ok(())
}

#[tokio::test]
async fn malformed_stream_chunks_end_the_turn_with_an_http_error() -> Result<()> {
    let fx = fixture()?;
    let server = MockProvider::start(vec![Reply::sse(
        "event: message_start\ndata: {\"type\":\"message_start\"\n\n".to_owned(),
    )])
    .await?;
    let (outcome, _) = run_against(&fx, &server, "api:anthropic/claude-x", true, None).await?;
    let err = outcome.err().context("malformed chunk accepted")?;
    assert!(
        err.to_string().contains("invalid Anthropic SSE JSON chunk"),
        "{err}"
    );

    // The provider reports an error inside an otherwise good stream.
    let server = MockProvider::start(vec![Reply::sse(anthropic_sse(&[json!({
        "type": "error",
        "error": { "type": "overloaded_error", "message": "Overloaded" }
    })]))])
    .await?;
    let (outcome, _) = run_against(&fx, &server, "api:anthropic/claude-x", true, None).await?;
    let err = outcome.err().context("stream error accepted")?;
    assert!(
        err.to_string()
            .contains("Anthropic stream error `overloaded_error`: Overloaded"),
        "{err}"
    );
    Ok(())
}

#[tokio::test]
async fn failing_tools_go_back_to_the_model_as_error_results() -> Result<()> {
    let fx = fixture()?;
    let server = MockProvider::start(vec![
        // Escapes the workspace.
        Reply::sse(anthropic_tool_turn(
            "tu_1",
            "fs_read",
            r#"{"path":"../../etc/passwd"}"#,
        )),
        // Not a tool this session has.
        Reply::sse(anthropic_tool_turn("tu_2", "no_such.tool", "{}")),
        // Bad arguments for a built-in tool.
        Reply::sse(anthropic_tool_turn(
            "tu_3",
            "fs_edit",
            r#"{"path":"note.txt"}"#,
        )),
        Reply::sse(anthropic_text_turn("Gave up politely.")),
    ])
    .await?;
    let (outcome, events) = run_against(&fx, &server, "api:anthropic/claude-x", true, None).await?;
    let outcome = outcome?;
    assert_eq!(outcome.final_message, "Gave up politely.");
    assert_eq!(outcome.tool_calls_executed, 3);
    assert_eq!(
        finished_tools(&events),
        vec![
            ("fs_read".to_owned(), true),
            ("no_such.tool".to_owned(), true),
            ("fs_edit".to_owned(), true),
        ]
    );

    let seen = server.seen();
    let result_of = |turn: usize| -> (bool, String) {
        let msgs = seen[turn].body["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let last = msgs.last().cloned().unwrap_or(Value::Null);
        (
            last["content"][0]["is_error"].as_bool().unwrap_or(false),
            last["content"][0]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let (is_err, text) = result_of(1);
    assert!(is_err && text.contains("path traversal denied"), "{text}");
    let (is_err, text) = result_of(2);
    assert!(is_err && text.contains("no_such.tool"), "{text}");
    let (is_err, text) = result_of(3);
    assert!(is_err && text.contains("invalid fs_edit args"), "{text}");
    assert_eq!(
        std::fs::read_to_string(fx.workspace.path().join("note.txt"))?,
        "hello world\n"
    );
    Ok(())
}

#[tokio::test]
async fn a_model_that_never_stops_calling_tools_hits_max_tool_turns() -> Result<()> {
    let fx = fixture()?;
    let server = MockProvider::start(vec![
        Reply::sse(anthropic_tool_turn("tu_1", "glob", r#"{"pattern":"*"}"#)),
        Reply::sse(anthropic_tool_turn("tu_2", "glob", r#"{"pattern":"*"}"#)),
        Reply::sse(anthropic_tool_turn("tu_3", "glob", r#"{"pattern":"*"}"#)),
    ])
    .await?;
    let (outcome, _) = run_against(&fx, &server, "api:anthropic/claude-x", true, Some(2)).await?;
    let err = outcome.err().context("endless tool loop accepted")?;
    assert!(
        matches!(&err, HarnessError::ToolExecution(m) if m.contains("exceeded max_tool_turns (2)")),
        "{err:?}"
    );
    assert_eq!(server.seen().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_lease_for_another_domain_is_never_sent() -> Result<()> {
    let fx = fixture()?;
    let server = MockProvider::start(vec![Reply::sse(anthropic_text_turn("unused"))]).await?;
    // `localhost` is not the lease's `127.0.0.1`.
    let base = server.base.replace("127.0.0.1", "localhost");
    let other = MockProvider {
        base,
        state: Arc::clone(&server.state),
        task: tokio::spawn(async {}),
    };
    let (outcome, _) = run_against(&fx, &other, "api:anthropic/claude-x", true, None).await?;
    let err = outcome.err().context("lease used for another host")?;
    assert!(matches!(err, HarnessError::Vault(_)), "{err:?}");
    assert!(server.seen().is_empty(), "the request left with the key");
    Ok(())
}

#[test]
fn harness_specs_are_parsed_strictly() {
    use super::{parse_api_harness_spec, ApiProviderKind};
    assert_eq!(
        parse_api_harness_spec("api:ollama/llama3:8b").ok(),
        Some(ApiProviderKind::Ollama {
            model: "llama3:8b".to_owned()
        })
    );
    for bad in [
        "anthropic/claude",
        "api:anthropic",
        "api:anthropic/ ",
        "api:mistral/large",
    ] {
        assert!(
            matches!(
                parse_api_harness_spec(bad),
                Err(HarnessError::InvalidHarnessSpec(_))
            ),
            "{bad}"
        );
    }
}
