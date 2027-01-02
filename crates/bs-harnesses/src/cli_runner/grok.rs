//! External xAI Grok Build `grok` CLI adapter (`grok -p ... --output-format streaming-messages-json`).
//!
//! `grok --output-format streaming-messages-json` emits NDJSON in the Messages API `stream-json`
//! wire format (`system`/`init`, `assistant`, `user`, `result`, and optional `stream_event`
//! deltas when `--include-partial-messages` is enabled).

use crate::cli_runner::{prompt_with_attachments, CliHarnessKind, CliParseState};
use crate::error::Result;
use crate::models::cli_model_args;
use crate::runner::{
    activity_kind_for_tool, extract_tool_result_text, format_tool_call_detail, summarize_tool_call,
    HarnessEvent, TurnRequest,
};
use bs_mcp::ENV_MCP_SOCK;
use bs_proto::{ActivityKind, SessionState, SubagentId, TokenUsage, WorldSubagent};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Name of the Core MCP server in grok's `config.toml` `[mcp_servers]` table.
const MCP_SERVER_NAME: &str = "bot-swarm";
/// Allow long-running MCP tools such as `subagent.spawn` and `access.request`.
const MCP_TOOL_TIMEOUT_SECS: i64 = 3600;

/// Path of grok's user configuration under `$GROK_HOME`.
pub fn grok_mcp_config_path(grok_home: &Path) -> PathBuf {
    grok_home.join("config.toml")
}

/// Registers the Core MCP server in grok's `$GROK_HOME/config.toml` under its app-owned
/// `GROK_HOME`. Other servers and keys in the file are kept.
///
/// Verified with `grok 1.0.70`: `grok mcp add` writes `$GROK_HOME/config.toml` under
/// `[mcp_servers.<name>]` (`command`, `args`, `enabled`, `tool_timeout_sec`, `env`), and there
/// is no per-run MCP flag. Because `$GROK_HOME` is shared across grok turns on the node, the
/// entry holds only `BS_MCP_SOCK` and never the per-session `BS_MCP_TOKEN`, which stays in the
/// grok process environment inherited by stdio MCP servers.
///
/// Concurrency and safety follow the same rules as `write_agy_mcp_config`:
/// - the read-modify-write runs under an exclusive lock on `.config.toml.lock`;
/// - a turn without a Core MCP socket (`mcp_sock_path = None`) leaves the file alone;
/// - a file that is not valid TOML is not replaced.
pub fn write_grok_mcp_config(
    grok_home: &Path,
    bot_swarm_bin: &Path,
    mcp_sock_path: Option<&Path>,
) -> std::io::Result<()> {
    let Some(sock) = mcp_sock_path else {
        return Ok(());
    };
    let path = grok_mcp_config_path(grok_home);
    let dir = path.parent().unwrap_or(grok_home);
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".config.toml.lock"))?;
    lock.lock()?;

    let mut root = match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => toml::Table::new(),
        Ok(text) => text.parse::<toml::Table>().map_err(|err| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{} is not valid TOML; not changing it: {err}",
                    path.display()
                ),
            )
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(err) => return Err(err),
    };

    let servers_val = root
        .entry("mcp_servers".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(servers) = servers_val.as_table_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("`mcp_servers` in {} is not a table", path.display()),
        ));
    };

    let mut env_table = toml::Table::new();
    env_table.insert(
        ENV_MCP_SOCK.to_owned(),
        toml::Value::String(sock.to_string_lossy().into_owned()),
    );

    let mut entry = toml::Table::new();
    entry.insert(
        "command".to_owned(),
        toml::Value::String(bot_swarm_bin.to_string_lossy().into_owned()),
    );
    entry.insert(
        "args".to_owned(),
        toml::Value::Array(vec![toml::Value::String("internal-mcp-stdio".to_owned())]),
    );
    entry.insert("enabled".to_owned(), toml::Value::Boolean(true));
    entry.insert(
        "tool_timeout_sec".to_owned(),
        toml::Value::Integer(MCP_TOOL_TIMEOUT_SECS),
    );
    entry.insert("env".to_owned(), toml::Value::Table(env_table));

    let entry_val = toml::Value::Table(entry);
    if servers.get(MCP_SERVER_NAME) == Some(&entry_val) {
        return Ok(());
    }
    servers.insert(MCP_SERVER_NAME.to_owned(), entry_val);

    let serialized = toml::to_string_pretty(&root).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!(".config.toml.{}", ulid::Ulid::new()));
    std::fs::write(&tmp, serialized)?;
    let renamed = std::fs::rename(&tmp, &path);
    if renamed.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    drop(lock);
    renamed
}

/// Builds the CLI arguments for non-interactive `grok` execution.
///
/// Verified with `grok 1.0.70`:
/// - `-p <prompt>` runs a single turn and exits;
/// - `--output-format streaming-messages-json` streams NDJSON in the Messages API wire format;
/// - `--permission-mode bypassPermissions` skips interactive tool approval prompts inside the
///   kernel sandbox (never combined with `--sandbox`, which would nest sandboxes);
/// - `--model <id>` and `--reasoning-effort <level>` select the model and reasoning tier;
/// - `--rules <text>` appends the Bot's system preamble;
/// - `--resume=<session_id>` continues a prior session without ambiguity in optional-value parsing.
pub fn build_grok_args(req: &TurnRequest, _mcp_config_path: &Path) -> Vec<String> {
    let mut args = vec![
        "--output-format".to_owned(),
        "streaming-messages-json".to_owned(),
        "--cwd".to_owned(),
        req.workspace_root.to_string_lossy().into_owned(),
    ];

    if req.skip_permission_prompts {
        args.push("--permission-mode".to_owned());
        args.push("bypassPermissions".to_owned());
    }

    let chosen = cli_model_args(CliHarnessKind::Grok, req.model.as_deref(), req.effort);
    if let Some(model) = chosen.model {
        args.push("--model".to_owned());
        args.push(model);
    }
    if let Some(effort) = chosen.effort {
        args.push("--reasoning-effort".to_owned());
        args.push(effort.as_str().to_owned());
    }

    if !req.system_preamble.trim().is_empty() {
        args.push("--rules".to_owned());
        args.push(req.system_preamble.clone());
    }

    if let Some(ref ext_id) = req.external_session_id {
        let trimmed = ext_id.trim();
        if !trimmed.is_empty() {
            args.push(format!("--resume={trimmed}"));
        }
    }

    // The CLI reads attached images itself from the paths listed after the prompt.
    args.push("-p".to_owned());
    args.push(prompt_with_attachments(
        &req.prompt,
        &req.attachments,
        false,
    ));
    args
}

/// Parses a single scrubbed NDJSON line emitted by
/// `grok --output-format streaming-messages-json`.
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
        tracing::debug!(line = %trimmed, "ignoring non-JSON grok stdout line");
        return Ok(Vec::new());
    };

    let mut events = Vec::new();
    match val.get("type").and_then(|v| v.as_str()) {
        Some("system") => {
            if let Some(model) = val.get("model").and_then(|v| v.as_str()) {
                if !model.is_empty() && model != "unknown" {
                    state.model = Some(model.to_owned());
                }
            }
            if let Some(session_id) = val.get("session_id").and_then(|v| v.as_str()) {
                if !session_id.is_empty()
                    && state.external_session_id.as_deref() != Some(session_id)
                {
                    state.external_session_id = Some(session_id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(session_id.to_owned()));
                }
            }
        }
        Some("stream_event") => {
            if let Some(delta) = val.get("event").and_then(|e| e.get("delta")) {
                match delta.get("type").and_then(|t| t.as_str()) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(|v| v.as_str()) {
                            if !text.is_empty() {
                                events.push(HarnessEvent::AssistantTextDelta(text.to_owned()));
                            }
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(|v| v.as_str()) {
                            if !thinking.is_empty() {
                                events.push(HarnessEvent::ThinkingTextDelta(thinking.to_owned()));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Some("assistant") => {
            if let Some(session_id) = val.get("session_id").and_then(|v| v.as_str()) {
                if !session_id.is_empty() && state.external_session_id.is_none() {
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

                        let output = extract_tool_result_text(block.get("content"));

                        events.push(HarnessEvent::ToolFinished {
                            call_id: call_id.clone(),
                            tool_name,
                            is_error,
                            output,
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
                if !session_id.is_empty()
                    && state.external_session_id.as_deref() != Some(session_id)
                {
                    state.external_session_id = Some(session_id.to_owned());
                    events.push(HarnessEvent::ExternalSessionId(session_id.to_owned()));
                }
            }
            events.extend(result_usage_events(&val, state));
            let is_error = val.get("is_error").and_then(|v| v.as_bool()) == Some(true)
                || val
                    .get("subtype")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.starts_with("error"));
            if is_error {
                let errors_joined = val
                    .get("errors")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .filter(|s| !s.is_empty());
                let detail = val
                    .get("result")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToOwned::to_owned)
                    .or(errors_joined)
                    .unwrap_or_else(|| {
                        format!(
                            "grok reported `{}`",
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
                    reasoning_tokens: field(u, "reasoningTokens"),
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
        reasoning_tokens: field(u, "reasoning_tokens"),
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
                .unwrap_or_else(|| format!("grok_call_{}", state.tool_calls_executed + 1));
            let name = block
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_owned();
            let input = block.get("input");

            state.tool_calls_executed += 1;
            state.active_tools.insert(call_id.clone(), name.clone());

            if matches!(name.as_str(), "task" | "Task") {
                let subagent_id = SubagentId::new_ulid();
                let role = input
                    .and_then(|i| {
                        i.get("subagent_type")
                            .or_else(|| i.get("role"))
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
                let detail = format_tool_call_detail(input);
                state.active_subagents.insert(call_id.clone(), subagent_id);
                events.push(HarnessEvent::SubagentSpawned(world_sub));
                events.push(HarnessEvent::ToolStarted {
                    call_id,
                    tool_name: name,
                    activity_kind: ActivityKind::Thinking,
                    summary: format!("task({role})"),
                    detail,
                });
            } else {
                let activity_kind = activity_kind_for_tool(&name, input);
                let summary = summarize_tool_call(&name, input);
                let detail = format_tool_call_detail(input);
                events.push(HarnessEvent::ToolStarted {
                    call_id,
                    tool_name: name,
                    activity_kind,
                    summary,
                    detail,
                });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_mcp::McpSessionPrincipal;
    use bs_proto::{NodeId, ReasoningEffort, SessionId, SessionKind, TriggerProvenance};

    fn request(skip_permission_prompts: bool, resume: Option<&str>) -> TurnRequest {
        let principal = McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: None,
            bot_id: None,
            session_id: SessionId::new_ulid(),
            session_kind: SessionKind::Chat,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        };
        let mut req = TurnRequest::new(principal, "cli:grok", "/tmp/ws", "hello");
        req.skip_permission_prompts = skip_permission_prompts;
        req.external_session_id = resume.map(ToOwned::to_owned);
        req
    }

    #[test]
    fn grok_args_include_format_permissions_model_effort_rules_and_resume() {
        let mcp = Path::new("/tmp/m.json");
        let mut req = request(true, Some("sess-uuid-1"));
        req.model = Some("grok-4.6".to_owned());
        req.effort = Some(ReasoningEffort::High);
        req.system_preamble = "Be concise.".to_owned();

        let args = build_grok_args(&req, mcp);
        assert!(args
            .windows(2)
            .any(|w| w == ["--output-format", "streaming-messages-json"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--permission-mode", "bypassPermissions"]));
        assert!(!args.iter().any(|a| a == "--sandbox"));
        assert!(args.windows(2).any(|w| w == ["--model", "grok-4.6"]));
        assert!(args.windows(2).any(|w| w == ["--reasoning-effort", "high"]));
        assert!(args.windows(2).any(|w| w == ["--rules", "Be concise."]));
        assert!(args.iter().any(|a| a == "--resume=sess-uuid-1"));
        assert_eq!(&args[args.len() - 2..], ["-p", "hello"]);

        let default_mode = build_grok_args(&request(false, None), mcp);
        assert!(!default_mode.iter().any(|a| a == "--permission-mode"));
    }

    #[test]
    fn grok_ndjson_parses_init_tools_usage_and_errors_array() -> anyhow::Result<()> {
        let req = request(true, None);
        let mut state = CliParseState::default();

        let init = r#"{"type":"system","subtype":"init","session_id":"grok_s1","model":"grok-4.6","cwd":"/tmp/ws"}"#;
        let evs = parse_ndjson_line(init, &req, &mut state)?;
        assert_eq!(
            evs,
            vec![HarnessEvent::ExternalSessionId("grok_s1".to_owned())]
        );
        assert_eq!(state.model.as_deref(), Some("grok-4.6"));

        let assistant = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Checking files"},{"type":"text","text":"Reading now."},{"type":"tool_use","id":"call_1","name":"read_file","input":{"path":"Cargo.toml"}}]},"session_id":"grok_s1"}"#;
        let evs = parse_ndjson_line(assistant, &req, &mut state)?;
        assert!(evs
            .iter()
            .any(|e| matches!(e, HarnessEvent::ThinkingDelta(t) if t == "Checking files")));
        assert!(evs
            .iter()
            .any(|e| matches!(e, HarnessEvent::AssistantMessage(t) if t == "Reading now.")));
        assert!(evs.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolStarted {
                call_id,
                tool_name,
                activity_kind: ActivityKind::Reading,
                ..
            } if call_id == "call_1" && tool_name == "read_file"
        )));

        let user = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"[package]","is_error":false}]},"session_id":"grok_s1"}"#;
        let evs = parse_ndjson_line(user, &req, &mut state)?;
        assert!(evs.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolFinished {
                call_id,
                tool_name,
                is_error: false,
                ..
            } if call_id == "call_1" && tool_name == "read_file"
        )));

        let done = r#"{"type":"result","subtype":"success","is_error":false,"result":"All done.","usage":{"input_tokens":812,"output_tokens":210,"cache_read_input_tokens":100,"cache_creation_input_tokens":0},"modelUsage":{},"session_id":"grok_s1"}"#;
        let evs = parse_ndjson_line(done, &req, &mut state)?;
        assert!(evs.iter().any(|e| matches!(
            e,
            HarnessEvent::TokenUsage {
                model: Some(m),
                usage
            } if m == "grok-4.6" && usage.input_tokens == 812 && usage.output_tokens == 210 && usage.cache_read_tokens == 100
        )));
        assert_eq!(state.final_message.as_deref(), Some("All done."));

        // Error result with `errors` array (observed from `grok 1.0.70` when not signed in).
        let mut err_state = CliParseState::default();
        let err_line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Not signed in."],"session_id":""}"#;
        let _ = parse_ndjson_line(err_line, &req, &mut err_state)?;
        assert_eq!(err_state.result_error.as_deref(), Some("Not signed in."));
        assert_eq!(err_state.external_session_id, None);
        Ok(())
    }

    #[test]
    fn core_mcp_server_is_merged_into_grok_config_without_a_token() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let path = grok_mcp_config_path(home.path());
        std::fs::write(
            &path,
            "[cli]\nauto_update = false\n\n[mcp_servers.other]\ncommand = \"/bin/other\"\n",
        )?;
        let bin = Path::new("/opt/bs/bot-swarm");
        let sock = Path::new("/run/bs/mcp.sock");
        write_grok_mcp_config(home.path(), bin, Some(sock))?;

        let written: toml::Table = std::fs::read_to_string(&path)?.parse()?;
        assert_eq!(written["cli"]["auto_update"].as_bool(), Some(false));
        assert_eq!(
            written["mcp_servers"]["other"]["command"].as_str(),
            Some("/bin/other")
        );
        let entry = &written["mcp_servers"]["bot-swarm"];
        assert_eq!(entry["command"].as_str(), Some("/opt/bs/bot-swarm"));
        assert_eq!(
            entry["args"].as_array().and_then(|a| a[0].as_str()),
            Some("internal-mcp-stdio")
        );
        assert_eq!(entry["enabled"].as_bool(), Some(true));
        assert_eq!(
            entry["env"]["BS_MCP_SOCK"].as_str(),
            Some("/run/bs/mcp.sock")
        );
        assert!(entry["env"].get("BS_MCP_TOKEN").is_none());

        // Invalid TOML is preserved untouched.
        std::fs::write(&path, "[not valid toml")?;
        assert!(write_grok_mcp_config(home.path(), bin, Some(sock)).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "[not valid toml");
        Ok(())
    }
}
