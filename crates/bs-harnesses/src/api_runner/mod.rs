//! Native LLM API streaming tool-calling agent loop (`T3.6`, `FR-S7`, `SEC-U3`, `SEC-U4`).

pub mod anthropic;
pub mod builtin_tools;
pub mod gemini;
pub mod openai_compat;
pub mod streaming;

#[cfg(test)]
mod tests;

use crate::api_runner::builtin_tools::{
    builtin_tool_definitions, execute_builtin_tool, is_builtin_tool, BuiltinToolContext,
};
use crate::error::{HarnessError, Result};
use crate::runner::{
    activity_kind_for_tool, format_tool_call_detail, format_tool_call_output, summarize_tool_call,
    AgentRunner, BoxFuture, CancellationToken, ChatRole, HarnessEvent, TurnOutcome, TurnRequest,
};
use crate::subagents::SubagentManager;
use bs_mcp::{
    dispatch_tool_call, list_tools_for_principal, CallToolParams, CallToolResult, CoreMcpBackend,
    McpContent, McpSessionPrincipal, McpToolDefinition, TOOL_SUBAGENT_CANCEL, TOOL_SUBAGENT_SPAWN,
    TOOL_SUBAGENT_STATUS,
};
use bs_proto::{PolicyAction, PolicyDecision, PolicyGate, SubagentId, TokenUsage};
use bs_sandbox::SandboxRunner;
use bs_vault::{SecretScrubber, VaultHttpClient};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Parsed provider and model extracted from `"api:<provider>/<model>"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiProviderKind {
    Anthropic { model: String },
    OpenAi { model: String },
    Gemini { model: String },
    Xai { model: String },
    Ollama { model: String },
}

/// Parses `"api:anthropic/<model>"`, `"api:openai/<model>"`, `"api:gemini/<model>"`,
/// `"api:xai/<model>"` (or `"api:grok/<model>"`), or `"api:ollama/<model>"`.
pub fn parse_api_harness_spec(spec: &str) -> Result<ApiProviderKind> {
    let rest = spec.strip_prefix("api:").ok_or_else(|| {
        HarnessError::InvalidHarnessSpec(format!(
            "API harness spec must start with `api:`, got `{spec}`"
        ))
    })?;
    let (provider, model) = rest.split_once('/').ok_or_else(|| {
        HarnessError::InvalidHarnessSpec(format!(
            "API harness spec must be `api:<provider>/<model>`, got `{spec}`"
        ))
    })?;
    if model.trim().is_empty() {
        return Err(HarnessError::InvalidHarnessSpec(format!(
            "API harness spec missing model name: `{spec}`"
        )));
    }
    match provider {
        "anthropic" => Ok(ApiProviderKind::Anthropic {
            model: model.to_owned(),
        }),
        "openai" => Ok(ApiProviderKind::OpenAi {
            model: model.to_owned(),
        }),
        "gemini" => Ok(ApiProviderKind::Gemini {
            model: model.to_owned(),
        }),
        "xai" | "grok" => Ok(ApiProviderKind::Xai {
            model: model.to_owned(),
        }),
        "ollama" => Ok(ApiProviderKind::Ollama {
            model: model.to_owned(),
        }),
        other => Err(HarnessError::InvalidHarnessSpec(format!(
            "unsupported API provider `{other}` in `{spec}`"
        ))),
    }
}

/// An image sent with a user message (a file the user attached to it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiImage {
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub mime: String,
    /// The file's bytes, standard base64.
    pub data_base64: String,
}

impl ApiImage {
    /// `data:<mime>;base64,<data>` (the OpenAI-compatible `image_url` form).
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.data_base64)
    }
}

/// Normalized conversation item exchanged with provider adapters.
#[derive(Debug, Clone)]
pub enum ApiTurnMessage {
    /// A user message: its text and the images attached to it. A provider adapter leaves an
    /// empty text out when there are images.
    User { text: String, images: Vec<ApiImage> },
    Assistant {
        text: String,
        tool_calls: Vec<ApiToolCall>,
    },
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        content: String,
        is_error: bool,
    },
}

impl ApiTurnMessage {
    /// A user message with text only.
    pub fn user(text: impl Into<String>) -> Self {
        Self::User {
            text: text.into(),
            images: Vec::new(),
        }
    }
}

/// Reads the files attached to the turn's prompt for an API request. Each must still be an
/// allowed image no larger than the limit: the host checked it when the user sent it, and the
/// type is checked again from the bytes.
async fn load_turn_images(req: &TurnRequest) -> Result<Vec<ApiImage>> {
    use base64::Engine as _;
    let mut images = Vec::with_capacity(req.attachments.len());
    for att in &req.attachments {
        let bytes = tokio::fs::read(&att.path).await.map_err(|e| {
            HarnessError::ToolExecution(format!(
                "attached file [{}] cannot be read: {e}",
                att.label
            ))
        })?;
        if bytes.len() > bs_proto::MAX_CHAT_ATTACHMENT_BYTES
            || bs_proto::sniff_image_mime(&bytes) != Some(att.mime.as_str())
        {
            return Err(HarnessError::ToolExecution(format!(
                "attached file [{}] is not a {} image of at most {} bytes",
                att.label,
                att.mime,
                bs_proto::MAX_CHAT_ATTACHMENT_BYTES
            )));
        }
        images.push(ApiImage {
            mime: att.mime.clone(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        });
    }
    Ok(images)
}

/// Normalized tool invocation requested by an LLM provider.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Normalized parsed completion from an LLM provider turn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ApiProviderResponse {
    pub thinking: Vec<String>,
    pub text: String,
    pub tool_calls: Vec<ApiToolCall>,
    /// Tokens the request used, when the provider reported them.
    pub usage: Option<TokenUsage>,
}

impl ApiProviderKind {
    /// Model name from the harness spec.
    pub fn model(&self) -> &str {
        match self {
            Self::Anthropic { model }
            | Self::OpenAi { model }
            | Self::Gemini { model }
            | Self::Xai { model }
            | Self::Ollama { model } => model,
        }
    }

    /// Canonical API provider identifier (`anthropic`, `openai`, `gemini`, `xai`, `ollama`).
    pub const fn provider_name(&self) -> &'static str {
        match self {
            Self::Anthropic { .. } => "anthropic",
            Self::OpenAi { .. } => "openai",
            Self::Gemini { .. } => "gemini",
            Self::Xai { .. } => "xai",
            Self::Ollama { .. } => "ollama",
        }
    }
}

/// Native HTTP/SSE tool-calling [`AgentRunner`] backed by [`VaultHttpClient`],
/// [`SandboxRunner`], [`SecretScrubber`], and [`CoreMcpBackend`].
pub struct ApiAgentRunner {
    http_client: Arc<VaultHttpClient>,
    policy_gate: Arc<dyn PolicyGate>,
    sandbox_runner: Arc<dyn SandboxRunner>,
    scrubber: Arc<SecretScrubber>,
    mcp_backend: Arc<dyn CoreMcpBackend>,
    subagent_manager: Option<Arc<SubagentManager>>,
}

impl ApiAgentRunner {
    /// Creates a new [`ApiAgentRunner`] without an optional direct [`SubagentManager`].
    pub fn new(
        http_client: Arc<VaultHttpClient>,
        policy_gate: Arc<dyn PolicyGate>,
        sandbox_runner: Arc<dyn SandboxRunner>,
        scrubber: Arc<SecretScrubber>,
        mcp_backend: Arc<dyn CoreMcpBackend>,
    ) -> Self {
        Self {
            http_client,
            policy_gate,
            sandbox_runner,
            scrubber,
            mcp_backend,
            subagent_manager: None,
        }
    }

    /// Attaches a [`SubagentManager`] to handle `subagent.*` tool calls directly.
    pub fn with_subagent_manager(mut self, subagents: Arc<SubagentManager>) -> Self {
        self.subagent_manager = Some(subagents);
        self
    }

    async fn execute_tool(
        &self,
        req: &TurnRequest,
        call: &ApiToolCall,
        events_tx: &mpsc::Sender<HarnessEvent>,
        cancel: &CancellationToken,
    ) -> Result<CallToolResult> {
        if is_builtin_tool(&call.name) {
            let ctx = BuiltinToolContext {
                workspace_root: &req.workspace_root,
                principal: &req.principal,
                policy_gate: self.policy_gate.as_ref(),
                sandbox_runner: self.sandbox_runner.as_ref(),
                scrubber: &self.scrubber,
                denied_paths: &req.denied_paths,
                extra_env: &req.extra_env,
                allow_network: req.allow_network_in_sandbox,
                cancel: cancel.clone(),
            };
            return execute_builtin_tool(&ctx, &call.name, call.arguments.clone()).await;
        }

        if let Some(ref mgr) = self.subagent_manager {
            if matches!(
                call.name.as_str(),
                TOOL_SUBAGENT_SPAWN | TOOL_SUBAGENT_STATUS | TOOL_SUBAGENT_CANCEL
            ) {
                return self
                    .execute_subagent_tool(mgr, &req.principal, call, events_tx, cancel)
                    .await;
            }
        }

        let res = dispatch_tool_call(
            self.mcp_backend.as_ref(),
            self.policy_gate.as_ref(),
            &req.principal,
            CallToolParams {
                name: call.name.clone(),
                arguments: call.arguments.clone(),
                meta: None,
            },
        )
        .await?;
        Ok(res)
    }

    async fn execute_subagent_tool(
        &self,
        mgr: &SubagentManager,
        principal: &McpSessionPrincipal,
        call: &ApiToolCall,
        events_tx: &mpsc::Sender<HarnessEvent>,
        cancel: &CancellationToken,
    ) -> Result<CallToolResult> {
        match self.policy_gate.check(
            &principal.to_policy_context(),
            &PolicyAction::ToolCall {
                tool_name: call.name.clone(),
            },
        ) {
            PolicyDecision::Allow => {}
            PolicyDecision::Deny { reason } => return Err(HarnessError::PolicyDenied(reason)),
            PolicyDecision::RequireUserApproval { prompt } => {
                return Err(HarnessError::PolicyDenied(format!(
                    "user approval required: {prompt}"
                )));
            }
        }

        #[derive(Deserialize)]
        struct SpawnArgs {
            role: String,
            prompt: String,
            #[serde(default)]
            parent_subagent_id: Option<SubagentId>,
        }
        #[derive(Deserialize)]
        struct StatusArgs {
            #[serde(default)]
            subagent_id: Option<SubagentId>,
        }
        #[derive(Deserialize)]
        struct CancelArgs {
            subagent_id: SubagentId,
        }

        match call.name.as_str() {
            TOOL_SUBAGENT_SPAWN => {
                let args: SpawnArgs = serde_json::from_value(call.arguments.clone())?;
                let (id, output) = mgr
                    .spawn_and_await(
                        principal,
                        args.parent_subagent_id,
                        args.role,
                        args.prompt,
                        cancel,
                        events_tx.clone(),
                    )
                    .await?;
                Ok(CallToolResult::json(&json!({
                    "subagent_id": id,
                    "output": output,
                }))?)
            }
            TOOL_SUBAGENT_STATUS => {
                let args: StatusArgs = if call.arguments.is_null() {
                    StatusArgs { subagent_id: None }
                } else {
                    serde_json::from_value(call.arguments.clone())?
                };
                let items = mgr.status_in_session(&principal.session_id, args.subagent_id.as_ref());
                Ok(CallToolResult::json(&json!({ "subagents": items }))?)
            }
            TOOL_SUBAGENT_CANCEL => {
                let args: CancelArgs = serde_json::from_value(call.arguments.clone())?;
                let answer = mgr
                    .cancel_in_session(&principal.session_id, &args.subagent_id)
                    .map_or_else(
                        || json!({ "cancelled": false }),
                        |outcome| outcome.to_json(&args.subagent_id),
                    );
                Ok(CallToolResult::json(&answer)?)
            }
            other => Err(HarnessError::ToolExecution(format!(
                "unsupported subagent tool `{other}`"
            ))),
        }
    }
}

impl AgentRunner for ApiAgentRunner {
    fn run_turn<'a>(
        &'a self,
        req: TurnRequest,
        events_tx: mpsc::Sender<HarnessEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<TurnOutcome>> {
        Box::pin(async move {
            let provider = parse_api_harness_spec(&req.harness)?;
            let mut tools: Vec<McpToolDefinition> = builtin_tool_definitions();
            tools.extend(list_tools_for_principal(
                self.mcp_backend.as_ref(),
                &req.principal,
            ));

            let mut messages: Vec<ApiTurnMessage> = req
                .history
                .iter()
                .map(|m| match m.role {
                    ChatRole::User => ApiTurnMessage::user(m.content.clone()),
                    ChatRole::Assistant => ApiTurnMessage::Assistant {
                        text: m.content.clone(),
                        tool_calls: Vec::new(),
                    },
                })
                .collect();
            // Images go with the current prompt only; earlier messages keep a text note.
            messages.push(ApiTurnMessage::User {
                text: req.prompt.clone(),
                images: load_turn_images(&req).await?,
            });

            let max_turns = req.max_tool_turns.max(1);
            let mut tool_calls_executed = 0usize;

            for _turn_idx in 0..max_turns {
                if cancel.is_cancelled() {
                    return Err(HarnessError::Cancelled);
                }

                let http_req = match &provider {
                    ApiProviderKind::Anthropic { model } => anthropic::build_request(
                        model,
                        req.api_base_url.as_deref(),
                        req.api_secret_lease.as_deref(),
                        &req.system_preamble,
                        &messages,
                        &tools,
                    )?,
                    ApiProviderKind::OpenAi { model } => openai_compat::build_request(
                        model,
                        req.api_base_url.as_deref(),
                        false,
                        req.api_secret_lease.as_deref(),
                        &req.system_preamble,
                        &messages,
                        &tools,
                    )?,
                    ApiProviderKind::Ollama { model } => openai_compat::build_request(
                        model,
                        req.api_base_url.as_deref(),
                        true,
                        req.api_secret_lease.as_deref(),
                        &req.system_preamble,
                        &messages,
                        &tools,
                    )?,
                    ApiProviderKind::Gemini { model } => gemini::build_request(
                        model,
                        req.api_base_url.as_deref(),
                        req.api_secret_lease.as_deref(),
                        &req.system_preamble,
                        &messages,
                        &tools,
                    )?,
                    ApiProviderKind::Xai { model } => {
                        openai_compat::build_request_with_default_base(
                            model,
                            req.api_base_url.as_deref(),
                            openai_compat::DEFAULT_XAI_BASE,
                            req.api_secret_lease.as_deref(),
                            &req.system_preamble,
                            &messages,
                            &tools,
                        )?
                    }
                };

                let resp = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(HarnessError::Cancelled),
                    sent = self.http_client.send_streaming(&req.principal.session_id, http_req) => sent?,
                };

                if !resp.status.is_success() {
                    let status = resp.status;
                    let body = resp.collect_body().await.unwrap_or_default();
                    let body_err = self.scrubber.scrub_str(&String::from_utf8_lossy(&body));
                    return Err(HarnessError::Http(format!(
                        "provider returned HTTP {status}: {body_err}"
                    )));
                }

                // Streams text and thinking deltas to `events_tx` while the reply arrives.
                let parsed = streaming::read_provider_response(
                    &provider,
                    resp,
                    &self.scrubber,
                    &events_tx,
                    &cancel,
                )
                .await
                .map_err(|err| match err {
                    HarnessError::Http(msg) => HarnessError::Http(self.scrubber.scrub_str(&msg)),
                    other => other,
                })?;

                if let Some(usage) = parsed.usage {
                    let _ = events_tx
                        .send(HarnessEvent::TokenUsage {
                            model: Some(provider.model().to_owned()),
                            usage,
                        })
                        .await;
                }

                if parsed.tool_calls.is_empty() {
                    let final_text = self.scrubber.scrub_str(&parsed.text);
                    let _ = events_tx
                        .send(HarnessEvent::AssistantMessage(final_text.clone()))
                        .await;
                    return Ok(TurnOutcome {
                        final_message: final_text,
                        external_session_id: None,
                        tool_calls_executed,
                        cancelled: false,
                    });
                }

                messages.push(ApiTurnMessage::Assistant {
                    text: parsed.text.clone(),
                    tool_calls: parsed.tool_calls.clone(),
                });

                for call in &parsed.tool_calls {
                    if cancel.is_cancelled() {
                        return Err(HarnessError::Cancelled);
                    }

                    let activity_kind = activity_kind_for_tool(&call.name, Some(&call.arguments));
                    let summary = summarize_tool_call(&call.name, Some(&call.arguments));
                    let detail = format_tool_call_detail(Some(&call.arguments))
                        .map(|d| self.scrubber.scrub_str(&d));
                    let _ = events_tx
                        .send(HarnessEvent::ToolStarted {
                            call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            activity_kind,
                            summary,
                            detail,
                        })
                        .await;

                    // A tool that ignores cancellation (an MCP call, a hung `exec`) must not
                    // keep the turn alive: the tool future is dropped on cancel.
                    let tool_cancel = cancel.clone();
                    let outcome = tokio::select! {
                        biased;
                        () = tool_cancel.cancelled() => Err(HarnessError::Cancelled),
                        outcome = self.execute_tool(&req, call, &events_tx, &cancel) => outcome,
                    };
                    tool_calls_executed += 1;

                    let (content, is_error) = match outcome {
                        Ok(res) => {
                            let text = flatten_call_result(&res);
                            (self.scrubber.scrub_str(&text), res.is_error)
                        }
                        Err(HarnessError::Cancelled) => return Err(HarnessError::Cancelled),
                        Err(err) => (self.scrubber.scrub_str(&err.to_string()), true),
                    };

                    let output = format_tool_call_output(&content);
                    let _ = events_tx
                        .send(HarnessEvent::ToolFinished {
                            call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            is_error,
                            output,
                        })
                        .await;

                    messages.push(ApiTurnMessage::ToolResult {
                        tool_call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        content,
                        is_error,
                    });
                }
            }

            Err(HarnessError::ToolExecution(format!(
                "exceeded max_tool_turns ({max_turns}) without final assistant response"
            )))
        })
    }
}

fn flatten_call_result(res: &CallToolResult) -> String {
    res.content
        .iter()
        .map(|McpContent::Text { text }| text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
