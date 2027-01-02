//! External `codex` CLI adapter (`codex exec --json`) (`T3.7`).

use crate::cli_runner::{prompt_with_attachments, CliHarnessKind, CliParseState};
use crate::error::Result;
use crate::models::cli_model_args;
use crate::runner::{
    activity_kind_for_tool, extract_tool_result_text, format_tool_call_detail, summarize_tool_call,
    HarnessEvent, TurnRequest,
};
use bs_mcp::{ENV_MCP_SOCK, ENV_MCP_TOKEN};
use bs_proto::{ActivityKind, TokenUsage};
use serde_json::Value;
use std::path::Path;

/// Name of the Core MCP server in codex's `mcp_servers` table.
const MCP_SERVER_NAME: &str = "bot-swarm";
/// Codex stops waiting for an MCP tool after 60 s by default. `subagent.spawn` waits for the
/// subagent's answer and `access.request` waits for the user, so allow much longer.
const MCP_TOOL_TIMEOUT_SECS: u32 = 3600;

/// `-c` overrides that register the Core MCP server (`bot-swarm internal-mcp-stdio`) for one
/// `codex exec` run.
///
/// Verified with codex-cli 0.170.0: `-c mcp_servers.<name>.<key>=<toml>` adds a stdio server
/// for the run without touching `$CODEX_HOME/config.toml`, and `env_vars` forwards the named
/// variables from codex's own environment to the server (other variables are not forwarded).
/// The per-session `BS_MCP_TOKEN` therefore stays in the environment and never appears in
/// argv or in a shared file.
pub fn codex_mcp_overrides(bot_swarm_bin: &Path) -> Vec<String> {
    // A JSON string literal is also a valid TOML basic string.
    let command = serde_json::to_string(&bot_swarm_bin.to_string_lossy())
        .unwrap_or_else(|_| "\"bot-swarm\"".to_owned());
    let env_vars = format!(r#"["{ENV_MCP_SOCK}","{ENV_MCP_TOKEN}"]"#);
    [
        format!("mcp_servers.{MCP_SERVER_NAME}.command={command}"),
        format!(r#"mcp_servers.{MCP_SERVER_NAME}.args=["internal-mcp-stdio"]"#),
        format!("mcp_servers.{MCP_SERVER_NAME}.env_vars={env_vars}"),
        format!("mcp_servers.{MCP_SERVER_NAME}.tool_timeout_sec={MCP_TOOL_TIMEOUT_SECS}"),
    ]
    .into_iter()
    .flat_map(|value| ["-c".to_owned(), value])
    .collect()
}

/// Builds the CLI arguments for non-interactive `codex exec --json` invocation.
///
/// When the turn has a Core MCP socket, the server is registered with
/// [`codex_mcp_overrides`]; `bot_swarm_bin` is the bridge binary.
pub fn build_codex_args(req: &TurnRequest, bot_swarm_bin: &Path) -> Vec<String> {
    let mut args = vec![
        "exec".to_owned(),
        "--json".to_owned(),
        "-C".to_owned(),
        req.workspace_root.to_string_lossy().into_owned(),
    ];

    // Exec-level options must come before the `resume` subcommand.
    if req.mcp_sock_path.is_some() && req.mcp_token.is_some() {
        args.extend(codex_mcp_overrides(bot_swarm_bin));
    }

    // Full access inside the kernel sandbox. `codex exec` never asks for approval, but its own
    // sandbox (`sandbox-exec` on macOS, Landlock on Linux) cannot nest inside nono/Seatbelt, so
    // every shell command would fail; the outer kernel sandbox is the boundary instead. This
    // flag disables both codex's approvals and its inner sandbox ("intended solely for running
    // in environments that are externally sandboxed").
    if req.skip_permission_prompts {
        args.push("--dangerously-bypass-approvals-and-sandbox".to_owned());
    }

    // The Bot's model and reasoning level (exec-level options, so before `resume`). Verified
    // with codex-cli 0.170.0: `-m <model>` and `-c model_reasoning_effort="<level>"`.
    let chosen = cli_model_args(CliHarnessKind::Codex, req.model.as_deref(), req.effort);
    if let Some(model) = chosen.model {
        args.push("-m".to_owned());
        args.push(model);
    }
    if let Some(effort) = chosen.effort {
        args.push("-c".to_owned());
        args.push(format!("model_reasoning_effort=\"{}\"", effort.as_str()));
    }

    let resume_id = req
        .external_session_id
        .as_ref()
        .filter(|id| !id.trim().is_empty());
    if resume_id.is_some() {
        args.push("resume".to_owned());
    }
    // Attached images go to the model with `--image` (an option of `exec` and of
    // `exec resume`, verified with codex-cli 0.170.0). The option takes several values, so
    // `--` ends the options before the positional session id and prompt.
    let images: Vec<String> = req
        .attachments
        .iter()
        .map(|a| format!("--image={}", a.path.to_string_lossy()))
        .collect();
    let has_images = !images.is_empty();
    args.extend(images);
    if has_images {
        args.push("--".to_owned());
    }
    if let Some(ext_id) = resume_id {
        args.push(ext_id.clone());
    }

    let prompt = prompt_with_attachments(&req.prompt, &req.attachments, true);
    let combined_prompt = if req.system_preamble.trim().is_empty() {
        prompt
    } else {
        format!("{}\n\n{}", req.system_preamble, prompt)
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
                        let summary = summarize_tool_call("exec", Some(&args_val));
                        let detail = format_tool_call_detail(Some(&args_val));
                        state.tool_calls_executed += 1;
                        state
                            .active_tools
                            .insert(item_id.clone(), "command_execution".to_owned());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: item_id,
                            tool_name: "command_execution".to_owned(),
                            activity_kind: activity,
                            summary,
                            detail,
                        });
                    }
                    "file_change" => {
                        let detail = format_tool_call_detail(item.get("changes"));
                        state.tool_calls_executed += 1;
                        state
                            .active_tools
                            .insert(item_id.clone(), "file_change".to_owned());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: item_id,
                            tool_name: "file_change".to_owned(),
                            activity_kind: ActivityKind::Editing,
                            summary: "file_change".to_owned(),
                            detail,
                        });
                    }
                    "mcp_tool_call" => {
                        let tool_name = item
                            .get("tool")
                            .and_then(|v| v.as_str())
                            .unwrap_or("mcp_tool")
                            .to_owned();
                        let args = item.get("arguments");
                        let activity = activity_kind_for_tool(&tool_name, args);
                        let summary = summarize_tool_call(&tool_name, args);
                        let detail = format_tool_call_detail(args);
                        state.tool_calls_executed += 1;
                        state
                            .active_tools
                            .insert(item_id.clone(), tool_name.clone());
                        events.push(HarnessEvent::ToolStarted {
                            call_id: item_id,
                            tool_name,
                            activity_kind: activity,
                            summary,
                            detail,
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
                        let output = match item_type {
                            "command_execution" => extract_tool_result_text(
                                item.get("aggregated_output").or_else(|| item.get("output")),
                            ),
                            "file_change" => extract_tool_result_text(item.get("changes")),
                            "mcp_tool_call" => extract_tool_result_text(
                                item.get("error")
                                    .filter(|e| !e.is_null())
                                    .or_else(|| item.get("result")),
                            ),
                            _ => None,
                        };
                        events.push(HarnessEvent::ToolFinished {
                            call_id: item_id,
                            tool_name,
                            is_error,
                            output,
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
            subagent_id: None,
            coordinator: false,
        };
        let mut req = TurnRequest::new(principal, "cli:codex", "/tmp/ws", "hello");
        req.skip_permission_prompts = skip_permission_prompts;
        req.external_session_id = resume.map(ToOwned::to_owned);
        req
    }

    fn image(label: &str, path: &str) -> crate::runner::TurnAttachment {
        crate::runner::TurnAttachment {
            label: label.to_owned(),
            mime: "image/png".to_owned(),
            size: 2048,
            path: path.into(),
        }
    }

    #[test]
    fn attached_images_use_codex_image_option_before_the_positionals() {
        let mcp = Path::new("/tmp/m.json");
        let mut req = request(true, None);
        req.attachments = vec![image("image 1", "/s/a.png"), image("image 2", "/s/b.png")];
        let args = build_codex_args(&req, mcp);
        let n = args.len();
        assert_eq!(
            &args[n - 4..n - 1],
            ["--image=/s/a.png", "--image=/s/b.png", "--"]
        );
        let prompt = &args[n - 1];
        assert!(
            prompt.starts_with("hello\n\nAttached files:\n[image 1] /s/a.png (image/png, 2 KB)\n")
        );
        assert!(prompt
            .ends_with("The images are attached to this message; the files are at these paths."));

        // Resumed: `exec … resume --image=… -- <thread> <prompt>`.
        let mut req = request(true, Some("thread_1"));
        req.attachments = vec![image("image 1", "/s/a.png")];
        let args = build_codex_args(&req, mcp);
        let n = args.len();
        assert_eq!(
            &args[n - 5..n - 1],
            ["resume", "--image=/s/a.png", "--", "thread_1"]
        );

        // Without images nothing changes.
        let args = build_codex_args(&request(true, Some("thread_1")), mcp);
        let n = args.len();
        assert_eq!(&args[n - 3..], ["resume", "thread_1", "hello"]);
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

    #[test]
    fn core_mcp_server_is_registered_with_config_overrides_and_no_token_in_argv() {
        let bin = Path::new("/opt/Bot Swarm/bot-swarm");
        let mut req = request(true, Some("thread_1"));
        // No socket: no MCP server.
        assert!(!build_codex_args(&req, bin)
            .iter()
            .any(|a| a.starts_with("mcp_servers.")));

        req.mcp_sock_path = Some("/run/bs/mcp.sock".into());
        req.mcp_token = Some("secret-token-123".to_owned());
        let args = build_codex_args(&req, bin);
        let overrides: Vec<&str> = args
            .windows(2)
            .filter(|w| w[0] == "-c")
            .map(|w| w[1].as_str())
            .collect();
        assert!(overrides.contains(&r#"mcp_servers.bot-swarm.command="/opt/Bot Swarm/bot-swarm""#));
        assert!(overrides.contains(&r#"mcp_servers.bot-swarm.args=["internal-mcp-stdio"]"#));
        assert!(
            overrides.contains(&r#"mcp_servers.bot-swarm.env_vars=["BS_MCP_SOCK","BS_MCP_TOKEN"]"#)
        );
        assert!(!args.iter().any(|a| a.contains("secret-token-123")));
        // Overrides are exec-level options: before `resume`.
        let last_c = args.iter().rposition(|a| a == "-c");
        let resume = args.iter().position(|a| a == "resume");
        assert!(last_c.is_some() && last_c < resume);
    }
}
