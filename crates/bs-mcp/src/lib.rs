//! Embedded local Core MCP server (`JSON-RPC 2.0` over Unix domain socket / stdio bridge).

pub mod client;
pub mod error;
pub mod protocol;
pub mod stdio_bridge;
pub mod tools;
pub mod uds_server;

pub use client::{
    parse_www_authenticate_resource_metadata, validate_http_mcp_url, ClientResult,
    ExternalMcpCapabilities, ExternalMcpClient, HttpClientConfig, HttpMcpClient, McpActionsList,
    McpClientError, StdioClientConfig, StdioMcpClient,
};

pub use error::{
    McpError, Result, JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, MCP_ERR_INVALID_SESSION_KIND,
    MCP_ERR_POLICY_DENIED, MCP_ERR_UNAUTHORIZED,
};
pub use protocol::{
    extract_meta_auth_token, AuthenticateParams, AuthenticateResult, CallToolParams,
    CallToolResult, InitializeParams, InitializeResult, JsonRpcError, JsonRpcRequest,
    JsonRpcResponse, McpContent, McpPromptArgument, McpPromptDefinition, McpResourceDefinition,
    McpToolDefinition, PromptsListResult, ResourcesListResult, ServerCapabilities, ServerInfo,
    ToolsCapability, ToolsListResult, MCP_PROTOCOL_VERSION, METHOD_AUTHENTICATE, METHOD_INITIALIZE,
    METHOD_NOTIFICATIONS_INITIALIZED, METHOD_PING, METHOD_PROMPTS_GET, METHOD_PROMPTS_LIST,
    METHOD_RESOURCES_LIST, METHOD_RESOURCES_READ, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
    SERVER_NAME, SERVER_VERSION,
};
pub use stdio_bridge::{
    bridge_stdio_with_stream, run_stdio_to_uds_bridge, run_stdio_to_uds_bridge_from_env,
};
pub use tools::{
    canonical_tool_definitions, dispatch_tool_call, is_reserved_tool_name,
    list_tools_for_principal, AppRequestChangeParams, BotCreateParams, BotDelegateTaskParams,
    BoxFuture, ContextDeleteParams, ContextListMountsParams, ContextListParams, ContextReadParams,
    ContextSearchParams, CoreMcpBackend, GroupChatAckParams, GroupChatListChannelsParams,
    GroupChatPostParams, GroupChatReadParams, ListBotsParams, McpSessionPrincipal,
    MemoryAppendParams, MemoryDeleteParams, MemorySearchParams, OptionalPatch, PackageListParams,
    ProjectGetSettingsParams, ProjectListParams, ProjectUpdateSettingsParams, SessionCancelParams,
    SessionGetParams, SessionListParams, SessionSteerParams, SpawnTaskParams, SubagentCancelParams,
    SubagentSpawnParams, SubagentStatusParams, WorkflowDefineParams, WorkflowDeleteParams,
    WorkflowGetParams, WorkflowListParams, WorkflowRunParams, WorkflowRunStatusParams,
    WriteProjectNoteParams, CANONICAL_CORE_TOOL_NAMES, TOOL_APP_REQUEST_CHANGE, TOOL_BOT_CREATE,
    TOOL_BOT_DELEGATE_TASK, TOOL_BROWSER_ACT, TOOL_BROWSER_CAPTURE_SESSION, TOOL_BROWSER_CLOSE_TAB,
    TOOL_BROWSER_CREATE_AND_FILL_LOGIN, TOOL_BROWSER_FILL_CREDENTIAL,
    TOOL_BROWSER_LIST_CREDENTIALS, TOOL_BROWSER_LIST_DOWNLOADS, TOOL_BROWSER_NAVIGATE,
    TOOL_BROWSER_OPEN, TOOL_BROWSER_REQUEST_TAKEOVER, TOOL_BROWSER_SAVE_DOWNLOAD,
    TOOL_BROWSER_SCREENSHOT, TOOL_BROWSER_SNAPSHOT, TOOL_BROWSER_STOP, TOOL_BROWSER_TABS,
    TOOL_BROWSER_UPLOAD_FILE, TOOL_CONTEXT_DELETE, TOOL_CONTEXT_LIST, TOOL_CONTEXT_LIST_MOUNTS,
    TOOL_CONTEXT_READ, TOOL_CONTEXT_SEARCH, TOOL_CONTEXT_WRITE_PROJECT_NOTE,
    TOOL_GROUP_CHAT_ACK_NO_REPLY, TOOL_GROUP_CHAT_LIST_CHANNELS, TOOL_GROUP_CHAT_POST,
    TOOL_GROUP_CHAT_READ, TOOL_MCP_AUTHORIZE, TOOL_MCP_CALL, TOOL_MCP_CREATE_SERVER,
    TOOL_MCP_DELETE_SERVER, TOOL_MCP_LIST_ACTIONS, TOOL_MCP_LIST_SERVERS, TOOL_MCP_REQUEST_STATUS,
    TOOL_MCP_REVOKE_AUTH, TOOL_MCP_SET_ENABLED, TOOL_MCP_UPDATE_SERVER, TOOL_MEMORY_APPEND,
    TOOL_MEMORY_DELETE, TOOL_MEMORY_SEARCH, TOOL_PACKAGE_LIST, TOOL_PROJECT_GET_SETTINGS,
    TOOL_PROJECT_LIST, TOOL_PROJECT_UPDATE_SETTINGS, TOOL_SESSION_CANCEL, TOOL_SESSION_GET,
    TOOL_SESSION_LIST, TOOL_SESSION_SPAWN_TASK, TOOL_SESSION_STEER, TOOL_SUBAGENT_CANCEL,
    TOOL_SUBAGENT_SPAWN, TOOL_SUBAGENT_STATUS, TOOL_SWARM_ENVIRONMENT_INFO, TOOL_SWARM_LIST_BOTS,
    TOOL_WORKFLOW_DEFINE, TOOL_WORKFLOW_DELETE, TOOL_WORKFLOW_GET, TOOL_WORKFLOW_LIST,
    TOOL_WORKFLOW_RUN, TOOL_WORKFLOW_RUN_STATUS,
};
pub use uds_server::{serve_mcp_stream, McpServer, UdsMcpServer, ENV_MCP_SOCK, ENV_MCP_TOKEN};

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_proto::{
        BotId, NodeId, PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate, ProjectId,
        SessionId, SessionKind, TriggerProvenance,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[derive(Default)]
    struct MockBackendState {
        calls: Vec<(String, SessionId, serde_json::Value)>,
        extra_tools: Vec<McpToolDefinition>,
    }

    struct MockBackend {
        state: Mutex<MockBackendState>,
    }

    impl MockBackend {
        fn new(extra_tools: Vec<McpToolDefinition>) -> Self {
            Self {
                state: Mutex::new(MockBackendState {
                    calls: Vec::new(),
                    extra_tools,
                }),
            }
        }

        fn record(&self, tool: &str, principal: &McpSessionPrincipal, payload: serde_json::Value) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .calls
                .push((tool.to_owned(), principal.session_id.clone(), payload));
        }

        fn recorded_calls(&self) -> Vec<(String, SessionId, serde_json::Value)> {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.calls.clone()
        }
    }

    impl CoreMcpBackend for MockBackend {
        fn bot_create<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: BotCreateParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_BOT_CREATE,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "bot_id": "bot_helper" }))
            })
        }

        fn bot_delegate_task<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: BotDelegateTaskParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_BOT_DELEGATE_TASK,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "task_session_id": "sess_task" }))
            })
        }

        fn environment_info<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(TOOL_SWARM_ENVIRONMENT_INFO, principal, json!({}));
                CallToolResult::json(&json!({
                    "node_id": principal.node_id,
                    "session_id": principal.session_id,
                    "session_kind": principal.session_kind,
                }))
            })
        }

        fn list_bots<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ListBotsParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SWARM_LIST_BOTS,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "bots": [] }))
            })
        }

        fn project_list<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ProjectListParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_PROJECT_LIST,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "projects": [] }))
            })
        }

        fn project_get_settings<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ProjectGetSettingsParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_PROJECT_GET_SETTINGS,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({
                    "project_id": params.project_id.or_else(|| principal.project_id.clone()),
                    "name": "Acme",
                    "icon": null,
                    "bots": [],
                    "pending_config_trust": false,
                }))
            })
        }

        fn project_update_settings<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ProjectUpdateSettingsParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_PROJECT_UPDATE_SETTINGS,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({
                    "project_id": params.project_id.or_else(|| principal.project_id.clone()),
                    "name": params.name.unwrap_or_else(|| "Acme".to_owned()),
                    "icon": match params.icon {
                        OptionalPatch::Unchanged => None,
                        OptionalPatch::Set(v) => v,
                    },
                    "bots": [],
                    "pending_config_trust": false,
                }))
            })
        }

        fn group_chat_read<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: GroupChatReadParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_GROUP_CHAT_READ,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "messages": [] }))
            })
        }

        fn group_chat_post<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: GroupChatPostParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_GROUP_CHAT_POST,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({
                    "posted": true,
                    "channel_id": params.channel_id,
                    "body": params.body,
                }))
            })
        }

        fn group_chat_ack_no_reply<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: GroupChatAckParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_GROUP_CHAT_ACK_NO_REPLY,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "acked": true }))
            })
        }

        fn session_spawn_task<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SpawnTaskParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SESSION_SPAWN_TASK,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({
                    "spawned_session_id": "sess_01j9x9a1b2c3d4e5f6g7h8j9kz",
                    "bot_id": principal.bot_id,
                    "title": params.title,
                }))
            })
        }

        fn session_list<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SessionListParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SESSION_LIST,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "sessions": [] }))
            })
        }

        fn session_steer<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SessionSteerParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SESSION_STEER,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "steered": true }))
            })
        }

        fn session_cancel<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SessionCancelParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SESSION_CANCEL,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "cancelled": true }))
            })
        }

        fn subagent_spawn<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SubagentSpawnParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SUBAGENT_SPAWN,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "subagent_id": "sub_01j9x9c3d4e5f6g7h8j9k0m1n2" }))
            })
        }

        fn subagent_status<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SubagentStatusParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SUBAGENT_STATUS,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "subagents": [] }))
            })
        }

        fn subagent_cancel<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: SubagentCancelParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_SUBAGENT_CANCEL,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "cancelled": true }))
            })
        }

        fn memory_append<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: MemoryAppendParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_MEMORY_APPEND,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "appended": true, "content": params.content }))
            })
        }

        fn memory_search<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: MemorySearchParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_MEMORY_SEARCH,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "hits": [] }))
            })
        }

        fn context_list_mounts<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ContextListMountsParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_CONTEXT_LIST_MOUNTS,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "mounts": [] }))
            })
        }

        fn context_search<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ContextSearchParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_CONTEXT_SEARCH,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "results": [] }))
            })
        }

        fn context_read<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: ContextReadParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_CONTEXT_READ,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "content": "" }))
            })
        }

        fn context_write_project_note<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: WriteProjectNoteParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_CONTEXT_WRITE_PROJECT_NOTE,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "written": true }))
            })
        }

        fn workflow_define<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: WorkflowDefineParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_WORKFLOW_DEFINE,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "defined": params.id }))
            })
        }

        fn workflow_list<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: WorkflowListParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_WORKFLOW_LIST,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({ "workflows": [] }))
            })
        }

        fn workflow_run<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: WorkflowRunParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_WORKFLOW_RUN,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(
                    &json!({ "workflow_run_id": "wfr_01j9x9f5g6h7j8k9m0n1p2q3r4" }),
                )
            })
        }

        fn app_request_change<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            params: AppRequestChangeParams,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(
                    TOOL_APP_REQUEST_CHANGE,
                    principal,
                    serde_json::to_value(&params).unwrap_or_default(),
                );
                CallToolResult::json(&json!({
                    "change_req_id": "chg_01j9x9h7j8k9m0n1p2q3r4s5t6",
                    "status": "awaiting_user_approval",
                }))
            })
        }

        fn extra_tools(&self) -> Vec<McpToolDefinition> {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.extra_tools.clone()
        }

        fn call_extra_tool<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
            name: &'a str,
            arguments: serde_json::Value,
        ) -> BoxFuture<'a, crate::Result<CallToolResult>> {
            Box::pin(async move {
                self.record(name, principal, arguments.clone());
                CallToolResult::json(&json!({
                    "plugin_tool": name,
                    "echo": arguments,
                }))
            })
        }
    }

    struct ConfigurablePolicyGate {
        denied_tools: Vec<String>,
        approval_tools: Vec<String>,
        observed: Mutex<Vec<(PolicyCheckContext, PolicyAction)>>,
    }

    impl ConfigurablePolicyGate {
        fn allow_all() -> Self {
            Self {
                denied_tools: Vec::new(),
                approval_tools: Vec::new(),
                observed: Mutex::new(Vec::new()),
            }
        }
    }

    impl PolicyGate for ConfigurablePolicyGate {
        fn check(&self, ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision {
            self.observed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((ctx.clone(), action.clone()));

            if let PolicyAction::ToolCall { tool_name } = action {
                if self.denied_tools.iter().any(|d| d == tool_name) {
                    return PolicyDecision::Deny {
                        reason: format!("tool `{tool_name}` blocked by policy"),
                    };
                }
                if self.approval_tools.iter().any(|a| a == tool_name) {
                    return PolicyDecision::RequireUserApproval {
                        prompt: format!("Approve `{tool_name}`?"),
                    };
                }
            }
            PolicyDecision::Allow
        }
    }

    fn make_principal(kind: SessionKind, bot_id: Option<&str>) -> McpSessionPrincipal {
        McpSessionPrincipal {
            node_id: NodeId::new("node_local_mac"),
            project_id: Some(ProjectId::new("proj_acme")),
            bot_id: bot_id.map(BotId::new),
            session_id: SessionId::new_ulid(),
            session_kind: kind,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        }
    }

    async fn send_req(writer: &mut tokio::io::DuplexStream, req: &serde_json::Value) -> Result<()> {
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        writer.write_all(&line).await?;
        writer.flush().await?;
        Ok(())
    }

    async fn read_resp(reader: &mut BufReader<tokio::io::DuplexStream>) -> Result<JsonRpcResponse> {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        anyhow::ensure!(n > 0, "unexpected EOF waiting for JSON-RPC response");
        Ok(serde_json::from_str(line.trim())?)
    }

    #[tokio::test]
    async fn stdio_bridge_full_mcp_flow_and_bot_namespace() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend.clone(), gate.clone()));

        let chat_principal = make_principal(SessionKind::Chat, Some("bot_main"));
        let token = server.register_session_token(chat_principal.clone());

        let (client_to_bridge, bridge_stdin) = tokio::io::duplex(64 * 1024);
        let (bridge_stdout, bridge_to_client) = tokio::io::duplex(64 * 1024);
        let (bridge_stream, server_stream) = tokio::io::duplex(64 * 1024);

        let (srv_r, srv_w) = tokio::io::split(server_stream);
        let srv_handle = tokio::spawn(serve_mcp_stream(Arc::clone(&server), srv_r, srv_w));

        let token_clone = token.clone();
        let bridge_handle = tokio::spawn(async move {
            bridge_stdio_with_stream(bridge_stdin, bridge_stdout, bridge_stream, &token_clone).await
        });

        let mut client_w = client_to_bridge;
        let mut client_r = BufReader::new(bridge_to_client);

        // 1. initialize
        send_req(
            &mut client_w,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }),
        )
        .await?;
        let init_resp = read_resp(&mut client_r).await?;
        assert!(init_resp.error.is_none());
        let init_res = init_resp
            .result
            .ok_or_else(|| anyhow::anyhow!("missing result"))?;
        assert_eq!(init_res["serverInfo"]["name"], "bot-swarm-core-mcp");
        assert_eq!(init_res["serverInfo"]["version"], "0.1.0");
        assert!(init_res["capabilities"]["tools"].is_object());

        // 2. notifications/initialized (no response expected) + ping
        send_req(
            &mut client_w,
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await?;
        send_req(
            &mut client_w,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
        )
        .await?;
        let ping_resp = read_resp(&mut client_r).await?;
        assert_eq!(ping_resp.id, json!(2));
        assert_eq!(ping_resp.result, Some(json!({})));

        // 3. tools/list -> every canonical tool but the coordinator's, and no other `bot.*` (FR-U2)
        send_req(
            &mut client_w,
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        )
        .await?;
        let list_resp = read_resp(&mut client_r).await?;
        let list_result: ToolsListResult =
            serde_json::from_value(list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        let tool_names: Vec<&str> = list_result.tools.iter().map(|t| t.name.as_str()).collect();
        let coordinator_only = [
            TOOL_BOT_DELEGATE_TASK,
            TOOL_MCP_UPDATE_SERVER,
            TOOL_MCP_SET_ENABLED,
            TOOL_MCP_DELETE_SERVER,
            TOOL_MCP_REVOKE_AUTH,
        ];
        for canonical in CANONICAL_CORE_TOOL_NAMES
            .iter()
            .filter(|name| !coordinator_only.contains(name))
        {
            assert!(
                tool_names.contains(canonical),
                "missing canonical tool {canonical}"
            );
        }
        for restricted in coordinator_only {
            assert!(
                !tool_names.contains(&restricted),
                "only the coordinator may see `{restricted}`"
            );
        }
        assert_eq!(
            tool_names
                .iter()
                .filter(|n| n.starts_with("bot."))
                .collect::<Vec<_>>(),
            vec![&TOOL_BOT_CREATE]
        );

        // 4. Call group_chat.post, memory.append, session.spawn_task, app.request_change
        send_req(
            &mut client_w,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "group_chat.post",
                    "arguments": { "channel_id": "proj:proj_acme:general", "body": "@reviewer check PR" }
                }
            }),
        )
        .await?;
        let post_resp = read_resp(&mut client_r).await?;
        assert!(post_resp.error.is_none());

        send_req(
            &mut client_w,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "memory.append",
                    "arguments": { "content": "Remember to keep billing invariants", "tags": ["billing"] }
                }
            }),
        )
        .await?;
        let mem_resp = read_resp(&mut client_r).await?;
        assert!(mem_resp.error.is_none());

        send_req(
            &mut client_w,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "session.spawn_task",
                    "arguments": {
                        "title": "Fix tax rounding",
                        "distilled_brief": "Fix edge case in tax.rs",
                        "isolate_worktree": true
                    }
                }
            }),
        )
        .await?;
        let spawn_resp = read_resp(&mut client_r).await?;
        assert!(
            spawn_resp.error.is_none(),
            "unexpected error: {:?}",
            spawn_resp.error
        );

        send_req(
            &mut client_w,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "app.request_change",
                    "arguments": {
                        "target_package_id": "bundled.skin-iron-hud",
                        "unified_diff_or_files": { "style.css": "color: cyan;" },
                        "rationale": "Improve HUD eye contrast"
                    }
                }
            }),
        )
        .await?;
        let chg_resp = read_resp(&mut client_r).await?;
        assert!(chg_resp.error.is_none());

        drop(client_w);
        bridge_handle.await??;
        srv_handle.await??;

        let calls = backend.recorded_calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, TOOL_GROUP_CHAT_POST);
        assert_eq!(calls[1].0, TOOL_MEMORY_APPEND);
        assert_eq!(calls[2].0, TOOL_SESSION_SPAWN_TASK);
        assert_eq!(calls[3].0, TOOL_APP_REQUEST_CHANGE);

        Ok(())
    }

    #[tokio::test]
    async fn session_spawn_task_restricted_to_chat_with_bot_id() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend.clone(), gate));

        for (kind, bot_id) in [
            (SessionKind::Task, Some("bot_main")),
            (SessionKind::Automation, Some("bot_main")),
            (SessionKind::Chat, None),
        ] {
            let principal = make_principal(kind, bot_id);
            let mut auth_tok = Some(server.register_session_token(principal.clone()));

            // Omitted from tools/list
            let list_resp = server
                .handle_request(
                    &mut auth_tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(1)),
                        method: METHOD_TOOLS_LIST.to_owned(),
                        params: None,
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing tools/list response"))?;
            let list_result: ToolsListResult = serde_json::from_value(
                list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?,
            )?;
            assert!(
                !list_result
                    .tools
                    .iter()
                    .any(|t| t.name == TOOL_SESSION_SPAWN_TASK),
                "session.spawn_task must be omitted for kind={kind}, bot_id={bot_id:?}"
            );

            // Rejected on tools/call with InvalidSessionKind (-32003)
            let call_resp = server
                .handle_request(
                    &mut auth_tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(2)),
                        method: METHOD_TOOLS_CALL.to_owned(),
                        params: Some(json!({
                            "name": "session.spawn_task",
                            "arguments": {
                                "title": "Should fail",
                                "distilled_brief": "Not allowed"
                            }
                        })),
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing tools/call response"))?;

            let err = call_resp
                .error
                .ok_or_else(|| anyhow::anyhow!("expected InvalidSessionKind error"))?;
            assert_eq!(err.code, MCP_ERR_INVALID_SESSION_KIND);
        }

        assert!(
            backend.recorded_calls().is_empty(),
            "rejected session.spawn_task calls must never reach backend"
        );
        Ok(())
    }

    #[tokio::test]
    async fn policy_gate_denial_blocks_tool_call_before_backend() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate {
            denied_tools: vec![TOOL_GROUP_CHAT_POST.to_owned()],
            approval_tools: vec![TOOL_APP_REQUEST_CHANGE.to_owned()],
            observed: Mutex::new(Vec::new()),
        });
        let server = Arc::new(McpServer::new(backend.clone(), gate.clone()));

        let principal = make_principal(SessionKind::Chat, Some("bot_main"));
        let mut auth_tok = Some(server.register_session_token(principal.clone()));

        // Deny -> -32002
        let deny_resp = server
            .handle_request(
                &mut auth_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(10)),
                    method: METHOD_TOOLS_CALL.to_owned(),
                    params: Some(json!({
                        "name": "group_chat.post",
                        "arguments": { "channel_id": "global:general", "body": "blocked" }
                    })),
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        let deny_err = deny_resp
            .error
            .ok_or_else(|| anyhow::anyhow!("expected PolicyDenied"))?;
        assert_eq!(deny_err.code, MCP_ERR_POLICY_DENIED);
        assert!(deny_err.message.contains("blocked by policy"));

        // RequireUserApproval -> -32002
        let approve_resp = server
            .handle_request(
                &mut auth_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(11)),
                    method: METHOD_TOOLS_CALL.to_owned(),
                    params: Some(json!({
                        "name": "app.request_change",
                        "arguments": {
                            "target_package_id": "bundled.skin-iron-hud",
                            "unified_diff_or_files": {},
                            "rationale": "tweak"
                        }
                    })),
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        let approve_err = approve_resp
            .error
            .ok_or_else(|| anyhow::anyhow!("expected PolicyDenied for RequireUserApproval"))?;
        assert_eq!(approve_err.code, MCP_ERR_POLICY_DENIED);

        assert!(backend.recorded_calls().is_empty());

        let observed = gate.observed.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(observed.len(), 2);
        assert_eq!(observed[0].0.session_id, Some(principal.session_id));
        assert_eq!(
            observed[0].1,
            PolicyAction::ToolCall {
                tool_name: TOOL_GROUP_CHAT_POST.to_owned()
            }
        );

        Ok(())
    }

    #[tokio::test]
    async fn invalid_and_revoked_tokens_rejected_with_unauthorized() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend, gate));

        // 1. Invalid token fails stdio bridge handshake with Unauthorized
        let (_c_in, bridge_stdin) = tokio::io::duplex(4096);
        let (bridge_stdout, _c_out) = tokio::io::duplex(4096);
        let (bridge_stream, server_stream) = tokio::io::duplex(4096);
        let (srv_r, srv_w) = tokio::io::split(server_stream);
        let srv_handle = tokio::spawn(serve_mcp_stream(Arc::clone(&server), srv_r, srv_w));

        let err = bridge_stdio_with_stream(
            bridge_stdin,
            bridge_stdout,
            bridge_stream,
            "bs_mcp_bogus_token",
        )
        .await
        .expect_err("bogus token must be rejected");
        assert!(matches!(err, McpError::Unauthorized(_)));
        assert_eq!(err.code(), MCP_ERR_UNAUTHORIZED);
        srv_handle.await??;

        // 2. Missing auth on direct request returns -32001
        let mut no_auth: Option<String> = None;
        let unauth_resp = server
            .handle_request(
                &mut no_auth,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(1)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        assert_eq!(
            unauth_resp.error.as_ref().map(|e| e.code),
            Some(MCP_ERR_UNAUTHORIZED)
        );

        // 3. _meta.auth_token authenticates, and revoking session_id invalidates it immediately
        let principal = make_principal(SessionKind::Chat, Some("bot_main"));
        let token = server.register_session_token(principal.clone());
        let mut meta_auth: Option<String> = None;

        let ok_resp = server
            .handle_request(
                &mut meta_auth,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(2)),
                    method: METHOD_PING.to_owned(),
                    params: Some(json!({ "_meta": { "auth_token": token } })),
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        assert!(ok_resp.error.is_none());

        assert!(server.revoke_session_token(&principal.session_id));

        let revoked_resp = server
            .handle_request(
                &mut meta_auth,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(3)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        assert_eq!(
            revoked_resp.error.as_ref().map(|e| e.code),
            Some(MCP_ERR_UNAUTHORIZED)
        );

        Ok(())
    }

    /// `bot.create` is for sessions of a Bot; `bot.delegate_task` only for chats of the
    /// coordinator. The dispatcher refuses the others before the backend sees the call.
    #[tokio::test]
    async fn bot_tools_follow_the_principal() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend.clone(), gate));

        async fn names_and_call(
            server: &McpServer,
            principal: McpSessionPrincipal,
            tool: &str,
            arguments: serde_json::Value,
        ) -> Result<(Vec<String>, Option<i64>)> {
            let mut tok = Some(server.register_session_token(principal));
            let list = server
                .handle_request(
                    &mut tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(1)),
                        method: METHOD_TOOLS_LIST.to_owned(),
                        params: None,
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing response"))?;
            let list: ToolsListResult =
                serde_json::from_value(list.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
            let call = server
                .handle_request(
                    &mut tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(2)),
                        method: METHOD_TOOLS_CALL.to_owned(),
                        params: Some(json!({ "name": tool, "arguments": arguments })),
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing response"))?;
            Ok((
                list.tools.into_iter().map(|t| t.name).collect(),
                call.error.map(|e| e.code),
            ))
        }
        let delegate = json!({ "bot_id": "bot_docs", "title": "t", "brief": "b" });

        // A Bot's task session may create Bots but not delegate.
        let task = make_principal(SessionKind::Task, Some("bot_main"));
        let (names, err) = names_and_call(
            &server,
            task.clone(),
            TOOL_BOT_CREATE,
            json!({ "name": "Helper" }),
        )
        .await?;
        assert!(names.iter().any(|n| n == TOOL_BOT_CREATE));
        assert!(!names.iter().any(|n| n == TOOL_BOT_DELEGATE_TASK));
        assert_eq!(err, None);
        let (_, err) =
            names_and_call(&server, task, TOOL_BOT_DELEGATE_TASK, delegate.clone()).await?;
        assert!(err.is_some(), "a non-coordinator cannot delegate");

        // A session without a Bot gets neither.
        let (names, err) = names_and_call(
            &server,
            make_principal(SessionKind::Task, None),
            TOOL_BOT_CREATE,
            json!({ "name": "Helper" }),
        )
        .await?;
        assert!(!names.iter().any(|n| n.starts_with("bot.")));
        assert!(err.is_some());

        // The coordinator's task session cannot delegate (callbacks need a chat) ...
        let coordinator_task = McpSessionPrincipal {
            coordinator: true,
            ..make_principal(SessionKind::Task, Some("bot_crewmate"))
        };
        let (names, err) = names_and_call(
            &server,
            coordinator_task,
            TOOL_BOT_DELEGATE_TASK,
            delegate.clone(),
        )
        .await?;
        assert!(!names.iter().any(|n| n == TOOL_BOT_DELEGATE_TASK));
        assert!(err.is_some());

        // ... its chat can.
        let coordinator_chat = McpSessionPrincipal {
            coordinator: true,
            ..make_principal(SessionKind::Chat, Some("bot_crewmate"))
        };
        let (names, err) =
            names_and_call(&server, coordinator_chat, TOOL_BOT_DELEGATE_TASK, delegate).await?;
        assert!(names.iter().any(|n| n == TOOL_BOT_DELEGATE_TASK));
        assert_eq!(err, None);

        let calls: Vec<String> = backend.recorded_calls().into_iter().map(|c| c.0).collect();
        assert_eq!(calls, vec![TOOL_BOT_CREATE, TOOL_BOT_DELEGATE_TASK]);
        Ok(())
    }

    #[tokio::test]
    async fn extra_plugin_tools_merge_and_filter_forbidden_names() -> Result<()> {
        let extra = vec![
            McpToolDefinition {
                name: "checks.ping".to_owned(),
                description: "Custom plugin ping tool".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "target": { "type": "string" } },
                    "required": ["target"]
                }),
            },
            // Attempt to smuggle a forbidden bot-spawning tool via plugin hook
            McpToolDefinition {
                name: "bot.spawn".to_owned(),
                description: "Forbidden tool".to_owned(),
                input_schema: json!({ "type": "object" }),
            },
        ];
        let backend = Arc::new(MockBackend::new(extra));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend.clone(), gate));

        let principal = make_principal(SessionKind::Task, Some("bot_main"));
        let mut auth_tok = Some(server.register_session_token(principal));

        let list_resp = server
            .handle_request(
                &mut auth_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(1)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        let list_res: ToolsListResult =
            serde_json::from_value(list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        let names: Vec<&str> = list_res.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"checks.ping"));
        assert!(!names.contains(&"bot.spawn"));

        // Invoke checks.ping -> routed to call_extra_tool
        let call_resp = server
            .handle_request(
                &mut auth_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(2)),
                    method: METHOD_TOOLS_CALL.to_owned(),
                    params: Some(json!({
                        "name": "checks.ping",
                        "arguments": { "target": "staging" }
                    })),
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        assert!(call_resp.error.is_none());
        let call_res: CallToolResult =
            serde_json::from_value(call_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        let McpContent::Text { text } = &call_res.content[0];
        let parsed: serde_json::Value = serde_json::from_str(text)?;
        assert_eq!(parsed["plugin_tool"], "checks.ping");
        assert_eq!(parsed["echo"]["target"], "staging");

        // Attempting to call forbidden bot.spawn returns -32601 and never hits backend
        let forbidden_resp = server
            .handle_request(
                &mut auth_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(3)),
                    method: METHOD_TOOLS_CALL.to_owned(),
                    params: Some(json!({
                        "name": "bot.spawn",
                        "arguments": {}
                    })),
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing response"))?;
        assert_eq!(
            forbidden_resp.error.as_ref().map(|e| e.code),
            Some(JSONRPC_METHOD_NOT_FOUND)
        );

        let calls = backend.recorded_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "checks.ping");

        Ok(())
    }

    #[tokio::test]
    async fn json_rpc_error_codes_for_malformed_requests_and_params() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend, gate));
        let principal = make_principal(SessionKind::Chat, Some("bot_main"));
        let token = server.register_session_token(principal);

        let (mut client_w, srv_r) = tokio::io::duplex(8192);
        let (srv_w, client_r) = tokio::io::duplex(8192);
        let srv_handle = tokio::spawn(serve_mcp_stream(Arc::clone(&server), srv_r, srv_w));
        let mut reader = BufReader::new(client_r);

        // 1. Parse error (-32700)
        client_w.write_all(b"{not valid json\n").await?;
        client_w.flush().await?;
        let resp = read_resp(&mut reader).await?;
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(JSONRPC_PARSE_ERROR)
        );

        // 2. Invalid request (-32600)
        send_req(
            &mut client_w,
            &json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
        )
        .await?;
        let resp = read_resp(&mut reader).await?;
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(JSONRPC_INVALID_REQUEST)
        );

        // Authenticate
        send_req(
            &mut client_w,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "bs/authenticate", "params": { "token": token } }),
        )
        .await?;
        let auth_resp = read_resp(&mut reader).await?;
        assert!(auth_resp.error.is_none());

        // 3. Method not found (-32601)
        send_req(
            &mut client_w,
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "nonexistent/method" }),
        )
        .await?;
        let resp = read_resp(&mut reader).await?;
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(JSONRPC_METHOD_NOT_FOUND)
        );

        // 4. Invalid params (-32602)
        send_req(
            &mut client_w,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "group_chat.post",
                    "arguments": { "channel_id": 123 }
                }
            }),
        )
        .await?;
        let resp = read_resp(&mut reader).await?;
        assert_eq!(
            resp.error.as_ref().map(|e| e.code),
            Some(JSONRPC_INVALID_PARAMS)
        );

        drop(client_w);
        srv_handle.await??;
        Ok(())
    }

    // ---- MCP boundary over a real Unix socket (review-3 OPS tests) ----

    const IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    struct UdsClient {
        reader: BufReader<tokio::net::unix::OwnedReadHalf>,
        writer: tokio::net::unix::OwnedWriteHalf,
    }

    impl UdsClient {
        async fn connect(path: &std::path::Path) -> Result<Self> {
            let stream = tokio::net::UnixStream::connect(path).await?;
            let (r, w) = stream.into_split();
            Ok(Self {
                reader: BufReader::new(r),
                writer: w,
            })
        }

        async fn send_raw(&mut self, bytes: &[u8]) -> Result<()> {
            self.writer.write_all(bytes).await?;
            self.writer.flush().await?;
            Ok(())
        }

        async fn send(&mut self, req: &serde_json::Value) -> Result<()> {
            let mut line = serde_json::to_vec(req)?;
            line.push(b'\n');
            self.send_raw(&line).await
        }

        /// Reads one response line; `None` on EOF.
        async fn recv(&mut self) -> Result<Option<JsonRpcResponse>> {
            let mut line = String::new();
            let n = tokio::time::timeout(IO_TIMEOUT, self.reader.read_line(&mut line)).await??;
            if n == 0 {
                return Ok(None);
            }
            Ok(Some(serde_json::from_str(line.trim())?))
        }

        async fn call(&mut self, req: serde_json::Value) -> Result<JsonRpcResponse> {
            self.send(&req).await?;
            self.recv()
                .await?
                .ok_or_else(|| anyhow::anyhow!("server closed the connection"))
        }
    }

    fn error_code(resp: &JsonRpcResponse) -> Option<i64> {
        resp.error.as_ref().map(|e| e.code)
    }

    fn new_server(backend: Arc<MockBackend>) -> Arc<McpServer> {
        Arc::new(McpServer::new(
            backend,
            Arc::new(ConfigurablePolicyGate::allow_all()),
        ))
    }

    #[tokio::test]
    async fn uds_server_is_private_and_serves_only_authenticated_sessions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir()?;
        let sock = tmp.path().join("run/mcp.sock");
        let backend = Arc::new(MockBackend::new(vec![]));
        let server = new_server(backend.clone());
        let principal = make_principal(SessionKind::Chat, Some("bot_main"));
        let token = server.register_session_token(principal.clone());
        let uds = UdsMcpServer::bind(&sock, Arc::clone(&server))?;
        assert_eq!(uds.socket_path(), sock.as_path());
        let mode = std::fs::metadata(&sock)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket mode {mode:o}");

        let mut client = UdsClient::connect(&sock).await?;

        // Requests before authentication are refused and reach no tool.
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .await?;
        assert_eq!(resp.id, json!(1));
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "swarm.environment_info", "arguments": {} }
            }))
            .await?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));

        // A wrong token does not authenticate.
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 3, "method": "bs/authenticate",
                "params": { "token": "bs_mcp_wrong" }
            }))
            .await?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }))
            .await?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));
        assert!(backend.recorded_calls().is_empty());

        // The right token does, and names the session.
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": "auth", "method": "bs/authenticate",
                "params": { "token": token }
            }))
            .await?;
        assert_eq!(resp.id, json!("auth"));
        let auth: AuthenticateResult = serde_json::from_value(
            resp.result
                .ok_or_else(|| anyhow::anyhow!("no auth result: {:?}", resp.error))?,
        )?;
        assert!(auth.authenticated);
        assert_eq!(auth.session_id, principal.session_id);
        assert_eq!(auth.session_kind, SessionKind::Chat);

        // initialize
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 5, "method": "initialize",
                "params": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }
            }))
            .await?;
        let init: InitializeResult = serde_json::from_value(
            resp.result
                .ok_or_else(|| anyhow::anyhow!("no init result"))?,
        )?;
        assert_eq!(init, InitializeResult::core_default());

        // initialize with params of the wrong shape is invalid params.
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 6, "method": "initialize",
                "params": { "protocolVersion": 7 }
            }))
            .await?;
        assert_eq!(error_code(&resp), Some(JSONRPC_INVALID_PARAMS));

        // Notifications get no reply, known or not; the next reply is for the next request.
        client
            .send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await?;
        client
            .send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {} }))
            .await?;
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" }))
            .await?;
        assert_eq!(resp.id, json!(7));
        assert_eq!(resp.result, Some(json!({})));

        // An explicit `"id": null` is a request, not a notification.
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": null, "method": "ping" }))
            .await?;
        assert_eq!(resp.id, serde_json::Value::Null);
        assert_eq!(resp.result, Some(json!({})));

        // A known tool runs for this session.
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "swarm.environment_info", "arguments": {} }
            }))
            .await?;
        let result: CallToolResult = serde_json::from_value(
            resp.result
                .ok_or_else(|| anyhow::anyhow!("no tool result: {:?}", resp.error))?,
        )?;
        assert!(!result.is_error);
        let McpContent::Text { text } = &result.content[0];
        let info: serde_json::Value = serde_json::from_str(text)?;
        assert_eq!(info["session_id"], json!(principal.session_id));

        // Unknown tools and methods are method-not-found; tools/call needs params.
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "no.such_tool", "arguments": {} }
            }))
            .await?;
        assert_eq!(error_code(&resp), Some(JSONRPC_METHOD_NOT_FOUND));
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": 10, "method": "resources/list" }))
            .await?;
        assert_eq!(error_code(&resp), Some(JSONRPC_METHOD_NOT_FOUND));
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/call" }))
            .await?;
        assert_eq!(error_code(&resp), Some(JSONRPC_INVALID_PARAMS));
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": { "arguments": {} }
            }))
            .await?;
        assert_eq!(error_code(&resp), Some(JSONRPC_INVALID_PARAMS));

        let calls = backend.recorded_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, TOOL_SWARM_ENVIRONMENT_INFO);
        assert_eq!(calls[0].1, principal.session_id);

        // A second connection does not inherit the first one's authentication.
        let mut other = UdsClient::connect(&sock).await?;
        let resp = other
            .call(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .await?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));

        // Revoking the session ends access on the open connection.
        assert!(server.revoke_session_token(&principal.session_id));
        let resp = client
            .call(json!({ "jsonrpc": "2.0", "id": 13, "method": "ping" }))
            .await?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));

        uds.shutdown().await;
        assert!(!sock.exists(), "shutdown removes the socket file");
        Ok(())
    }

    #[tokio::test]
    async fn authentication_params_and_reauthentication() -> Result<()> {
        let server = new_server(Arc::new(MockBackend::new(vec![])));
        let principal = make_principal(SessionKind::Task, Some("bot_main"));
        let token_a = server.register_session_token(principal.clone());
        let token_b = server.register_session_token(principal.clone());
        let req = |id: i64, method: &str, params: Option<serde_json::Value>| JsonRpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: Some(json!(id)),
            method: method.to_owned(),
            params,
        };
        let mut auth: Option<String> = None;

        // Missing or malformed params are invalid params, not a login.
        for params in [None, Some(json!({})), Some(json!({ "token": 42 }))] {
            let resp = server
                .handle_request(&mut auth, req(1, METHOD_AUTHENTICATE, params))
                .await
                .ok_or_else(|| anyhow::anyhow!("no response"))?;
            assert_eq!(error_code(&resp), Some(JSONRPC_INVALID_PARAMS));
            assert!(auth.is_none());
        }

        let resp = server
            .handle_request(
                &mut auth,
                req(2, METHOD_AUTHENTICATE, Some(json!({ "token": token_a }))),
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("no response"))?;
        assert!(resp.error.is_none());
        assert_eq!(auth.as_deref(), Some(token_a.as_str()));

        // A failed re-authentication drops the earlier login.
        let resp = server
            .handle_request(
                &mut auth,
                req(
                    3,
                    METHOD_AUTHENTICATE,
                    Some(json!({ "token": "bs_mcp_bad" })),
                ),
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("no response"))?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));
        assert!(auth.is_none());
        let resp = server
            .handle_request(&mut auth, req(4, METHOD_PING, None))
            .await
            .ok_or_else(|| anyhow::anyhow!("no response"))?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));

        // A bad `_meta.auth_token` is refused even on an authenticated stream.
        let mut auth = Some(token_a.clone());
        let resp = server
            .handle_request(
                &mut auth,
                req(
                    5,
                    METHOD_PING,
                    Some(json!({ "_meta": { "auth_token": "bs_mcp_bad" } })),
                ),
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("no response"))?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));

        // Revoking one token leaves the session's other token working.
        assert!(server.revoke_token(&token_a));
        assert!(!server.revoke_token(&token_a));
        assert!(server.resolve_token(&token_a).is_none());
        let resp = server
            .handle_request(&mut auth, req(6, METHOD_PING, None))
            .await
            .ok_or_else(|| anyhow::anyhow!("no response"))?;
        assert_eq!(error_code(&resp), Some(MCP_ERR_UNAUTHORIZED));
        let mut auth_b = Some(token_b.clone());
        let resp = server
            .handle_request(&mut auth_b, req(7, METHOD_PING, None))
            .await
            .ok_or_else(|| anyhow::anyhow!("no response"))?;
        assert!(resp.error.is_none());
        assert!(server.revoke_session_token(&principal.session_id));
        assert!(!server.revoke_session_token(&principal.session_id));
        Ok(())
    }

    #[tokio::test]
    async fn notifications_never_get_a_reply() -> Result<()> {
        let server = new_server(Arc::new(MockBackend::new(vec![])));
        let token = server.register_session_token(make_principal(SessionKind::Chat, None));
        let note = |jsonrpc: &str, method: &str| JsonRpcRequest {
            jsonrpc: jsonrpc.to_owned(),
            id: None,
            method: method.to_owned(),
            params: None,
        };
        let mut none: Option<String> = None;
        // Unauthenticated, wrong version, unknown method: all silent.
        assert!(server
            .handle_request(&mut none, note("2.0", METHOD_TOOLS_LIST))
            .await
            .is_none());
        assert!(server
            .handle_request(&mut none, note("1.0", METHOD_PING))
            .await
            .is_none());
        let mut auth = Some(token);
        assert!(server
            .handle_request(&mut auth, note("2.0", "no/such_method"))
            .await
            .is_none());
        assert!(server
            .handle_request(&mut auth, note("2.0", METHOD_TOOLS_LIST))
            .await
            .is_none());
        Ok(())
    }

    #[tokio::test]
    async fn uds_bind_refuses_a_live_socket_and_replaces_a_stale_one() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let sock = tmp.path().join("mcp.sock");
        let server = new_server(Arc::new(MockBackend::new(vec![])));
        let token = server.register_session_token(make_principal(SessionKind::Chat, None));

        // A stale socket file (no listener) is replaced.
        drop(std::os::unix::net::UnixListener::bind(&sock)?);
        assert!(sock.exists());
        let first = UdsMcpServer::bind(&sock, Arc::clone(&server))?;

        // A live one is not: the second bind fails and the first keeps serving.
        let err = UdsMcpServer::bind(&sock, Arc::clone(&server))
            .err()
            .ok_or_else(|| anyhow::anyhow!("second bind on a live socket succeeded"))?;
        assert!(
            matches!(&err, McpError::Io(io) if io.kind() == std::io::ErrorKind::AddrInUse),
            "{err}"
        );
        let mut client = UdsClient::connect(&sock).await?;
        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 1, "method": "ping",
                "params": { "_meta": { "auth_token": token } }
            }))
            .await?;
        assert!(resp.error.is_none(), "{:?}", resp.error);

        drop(first);
        assert!(
            !sock.exists(),
            "dropping the server removes the socket file"
        );
        Ok(())
    }

    #[tokio::test]
    async fn stream_survives_malformed_frames() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let sock = tmp.path().join("mcp.sock");
        let server = new_server(Arc::new(MockBackend::new(vec![])));
        let token = server.register_session_token(make_principal(SessionKind::Chat, None));
        let _uds = UdsMcpServer::bind(&sock, Arc::clone(&server))?;
        let mut client = UdsClient::connect(&sock).await?;

        // Each bad frame gets a parse error with a null id; the connection stays open.
        for bad in [
            &b"\xff\xfe not utf-8\n"[..],
            b"{\"jsonrpc\":\"2.0\",\"id\":1\n",
            b"[1,2,3]\n",
            b"\"just a string\"\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":1}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":42}\n",
        ] {
            client.send_raw(bad).await?;
            let resp = client
                .recv()
                .await?
                .ok_or_else(|| anyhow::anyhow!("connection closed after a bad frame"))?;
            assert_eq!(resp.id, serde_json::Value::Null);
            assert_eq!(
                error_code(&resp),
                Some(JSONRPC_PARSE_ERROR),
                "frame {:?}",
                String::from_utf8_lossy(bad)
            );
        }

        // Blank lines are skipped without a reply; a missing `jsonrpc` is invalid.
        client.send_raw(b"\n   \r\n").await?;
        let resp = client
            .call(json!({ "jsonrpc": "2.1", "id": 2, "method": "ping" }))
            .await?;
        assert_eq!(resp.id, json!(2));
        assert_eq!(error_code(&resp), Some(JSONRPC_INVALID_REQUEST));

        let resp = client
            .call(json!({
                "jsonrpc": "2.0", "id": 3, "method": "ping",
                "params": { "_meta": { "auth_token": token } }
            }))
            .await?;
        assert!(resp.error.is_none());

        // The last frame needs no trailing newline.
        client
            .send_raw(br#"{"jsonrpc":"2.0","id":4,"method":"ping"}"#)
            .await?;
        client.writer.shutdown().await?;
        let resp = client
            .recv()
            .await?
            .ok_or_else(|| anyhow::anyhow!("no reply to the last frame"))?;
        assert_eq!(resp.id, json!(4));
        assert!(resp.error.is_none());
        assert!(client.recv().await?.is_none(), "server closes after EOF");
        Ok(())
    }

    #[tokio::test]
    async fn an_oversized_frame_ends_the_connection() -> Result<()> {
        let server = new_server(Arc::new(MockBackend::new(vec![])));
        let (mut client_w, srv_r) = tokio::io::duplex(64 * 1024);
        let (srv_w, client_r) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(serve_mcp_stream(Arc::clone(&server), srv_r, srv_w));

        // 16 MiB of one line with no newline: the server stops reading at the cap.
        let writer = tokio::spawn(async move {
            let chunk = vec![b'x'; 64 * 1024];
            for _ in 0..(16 * 16 + 1) {
                if client_w.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        });
        let res = tokio::time::timeout(IO_TIMEOUT, srv).await??;
        let err = res
            .err()
            .ok_or_else(|| anyhow::anyhow!("oversized frame was accepted"))?;
        assert_eq!(err.code(), JSONRPC_INVALID_REQUEST);
        assert!(err.to_string().contains("exceeds maximum size"), "{err}");
        writer.await?;

        // Nothing was answered.
        let mut reader = BufReader::new(client_r);
        let mut line = String::new();
        assert_eq!(reader.read_line(&mut line).await?, 0);
        Ok(())
    }

    #[tokio::test]
    async fn stdio_bridge_relays_over_a_real_unix_socket() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let sock = tmp.path().join("mcp.sock");
        let backend = Arc::new(MockBackend::new(vec![]));
        let server = new_server(backend.clone());
        let token =
            server.register_session_token(make_principal(SessionKind::Chat, Some("bot_main")));
        let _uds = UdsMcpServer::bind(&sock, Arc::clone(&server))?;

        // A wrong token fails the bridge before any stdin is relayed.
        let (_in_w, bridge_in) = tokio::io::duplex(4096);
        let (bridge_out, _out_r) = tokio::io::duplex(4096);
        let stream = tokio::net::UnixStream::connect(&sock).await?;
        let err = bridge_stdio_with_stream(bridge_in, bridge_out, stream, "bs_mcp_wrong")
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("wrong token was accepted"))?;
        assert_eq!(err.code(), MCP_ERR_UNAUTHORIZED);

        // The right token: the agent's frames go through without any auth of their own.
        let (mut in_w, bridge_in) = tokio::io::duplex(64 * 1024);
        let (bridge_out, out_r) = tokio::io::duplex(64 * 1024);
        let stream = tokio::net::UnixStream::connect(&sock).await?;
        let bridge = tokio::spawn(async move {
            bridge_stdio_with_stream(bridge_in, bridge_out, stream, &token).await
        });
        let mut out = BufReader::new(out_r);
        // The bridge adds the newline a final frame lacks.
        in_w.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"swarm.environment_info","arguments":{}}}"#)
            .await?;
        in_w.write_all(b"\n").await?;
        in_w.write_all(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await?;
        in_w.write_all(b"\n").await?;
        in_w.write_all(br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
            .await?;
        drop(in_w);
        let mut line = String::new();
        tokio::time::timeout(IO_TIMEOUT, out.read_line(&mut line)).await??;
        let first: JsonRpcResponse = serde_json::from_str(line.trim())?;
        assert_eq!(first.id, json!(1));
        assert!(first.error.is_none(), "{:?}", first.error);
        line.clear();
        tokio::time::timeout(IO_TIMEOUT, out.read_line(&mut line)).await??;
        let second: JsonRpcResponse = serde_json::from_str(line.trim())?;
        assert_eq!(second.id, json!(2));
        tokio::time::timeout(IO_TIMEOUT, bridge).await???;
        assert_eq!(backend.recorded_calls().len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn mcp_management_tools_are_restricted_to_coordinator_sessions() -> Result<()> {
        let backend = Arc::new(MockBackend::new(vec![]));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend, gate));

        let mgmt_tools = [
            TOOL_MCP_UPDATE_SERVER,
            TOOL_MCP_SET_ENABLED,
            TOOL_MCP_DELETE_SERVER,
            TOOL_MCP_REVOKE_AUTH,
        ];

        // Non-coordinator bot does not see or call management tools.
        let regular = make_principal(SessionKind::Chat, Some("bot_dev"));
        let mut reg_tok = Some(server.register_session_token(regular));
        let list_resp = server
            .handle_request(
                &mut reg_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(1)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing tools/list response"))?;
        let list_result: ToolsListResult =
            serde_json::from_value(list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        for tool in mgmt_tools {
            assert!(!list_result.tools.iter().any(|t| t.name == tool));
            let call_resp = server
                .handle_request(
                    &mut reg_tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(2)),
                        method: METHOD_TOOLS_CALL.to_owned(),
                        params: Some(json!({
                            "name": tool,
                            "arguments": { "server": "linear", "reason": "test" }
                        })),
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing call response"))?;
            assert_eq!(
                call_resp.error.as_ref().map(|e| e.code),
                Some(MCP_ERR_INVALID_SESSION_KIND),
                "expected InvalidSessionKind for `{tool}`"
            );
        }

        // Coordinator sees all 4 management tools and dispatches to backend.
        let mut coord = make_principal(SessionKind::Chat, Some("bot_crewmate"));
        coord.coordinator = true;
        let mut coord_tok = Some(server.register_session_token(coord));
        let list_resp = server
            .handle_request(
                &mut coord_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(3)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing tools/list response"))?;
        let list_result: ToolsListResult =
            serde_json::from_value(list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        for tool in mgmt_tools {
            assert!(
                list_result.tools.iter().any(|t| t.name == tool),
                "coordinator missing `{tool}`"
            );
            let call_resp = server
                .handle_request(
                    &mut coord_tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(4)),
                        method: METHOD_TOOLS_CALL.to_owned(),
                        params: Some(json!({
                            "name": tool,
                            "arguments": { "server": "linear", "reason": "test" }
                        })),
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing call response"))?;
            assert!(
                call_resp.error.is_none(),
                "coordinator should dispatch `{tool}`, got {:?}",
                call_resp.error
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn project_tools_visibility_gating_and_schema_enforcement() -> Result<()> {
        let extra = vec![McpToolDefinition {
            name: "project.delete".to_owned(),
            description: "Attempted plugin smuggling in reserved project.* namespace".to_owned(),
            input_schema: json!({ "type": "object" }),
        }];
        let backend = Arc::new(MockBackend::new(extra));
        let gate = Arc::new(ConfigurablePolicyGate::allow_all());
        let server = Arc::new(McpServer::new(backend.clone(), gate));

        // 1. Regular Bot outside a Project: sees project.list & project.get_settings,
        //    NOT project.update_settings (and never plugin-smuggled project.delete).
        let mut outside_bot = make_principal(SessionKind::Chat, Some("bot_main"));
        outside_bot.project_id = None;
        let mut tok = Some(server.register_session_token(outside_bot));
        let list_resp = server
            .handle_request(
                &mut tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(1)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing tools/list response"))?;
        let list_res: ToolsListResult =
            serde_json::from_value(list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        let names: Vec<&str> = list_res.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&TOOL_PROJECT_LIST));
        assert!(names.contains(&TOOL_PROJECT_GET_SETTINGS));
        assert!(!names.contains(&TOOL_PROJECT_UPDATE_SETTINGS));
        assert!(!names.contains(&"project.delete"));

        let call_resp = server
            .handle_request(
                &mut tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(2)),
                    method: METHOD_TOOLS_CALL.to_owned(),
                    params: Some(json!({
                        "name": TOOL_PROJECT_UPDATE_SETTINGS,
                        "arguments": { "project_id": "proj_acme", "name": "Nope" }
                    })),
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing call response"))?;
        assert_eq!(
            call_resp.error.as_ref().map(|e| e.code),
            Some(MCP_ERR_INVALID_SESSION_KIND)
        );

        // 2. Coordinator outside a Project: sees project.update_settings, rejects security fields
        //    (`bots`, `context`), and preserves tri-state `icon` (omitted vs null vs value).
        let mut coord = make_principal(SessionKind::Chat, Some("bot_crewmate"));
        coord.project_id = None;
        coord.coordinator = true;
        let mut coord_tok = Some(server.register_session_token(coord));
        let list_resp = server
            .handle_request(
                &mut coord_tok,
                JsonRpcRequest {
                    jsonrpc: "2.0".to_owned(),
                    id: Some(json!(3)),
                    method: METHOD_TOOLS_LIST.to_owned(),
                    params: None,
                },
            )
            .await
            .ok_or_else(|| anyhow::anyhow!("missing tools/list response"))?;
        let list_res: ToolsListResult =
            serde_json::from_value(list_resp.result.ok_or_else(|| anyhow::anyhow!("missing"))?)?;
        assert!(list_res
            .tools
            .iter()
            .any(|t| t.name == TOOL_PROJECT_UPDATE_SETTINGS));

        // Security-boundary fields are rejected at schema parse time (`deny_unknown_fields`).
        for bad_args in [
            json!({ "project_id": "proj_acme", "bots": ["bot_crewmate"] }),
            json!({ "project_id": "proj_acme", "context": [] }),
        ] {
            let resp = server
                .handle_request(
                    &mut coord_tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(4)),
                        method: METHOD_TOOLS_CALL.to_owned(),
                        params: Some(json!({
                            "name": TOOL_PROJECT_UPDATE_SETTINGS,
                            "arguments": bad_args
                        })),
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing call response"))?;
            assert_eq!(
                resp.error.as_ref().map(|e| e.code),
                Some(JSONRPC_INVALID_PARAMS)
            );
        }

        // Valid calls: name-only (icon omitted -> Unchanged), icon clear (icon: null -> Set(None)),
        // icon set (icon: "rocket" -> Set(Some("rocket"))).
        for (id, args) in [
            (5, json!({ "project_id": "proj_acme", "name": "Renamed" })),
            (6, json!({ "project_id": "proj_acme", "icon": null })),
            (7, json!({ "project_id": "proj_acme", "icon": "rocket" })),
        ] {
            let resp = server
                .handle_request(
                    &mut coord_tok,
                    JsonRpcRequest {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(json!(id)),
                        method: METHOD_TOOLS_CALL.to_owned(),
                        params: Some(json!({
                            "name": TOOL_PROJECT_UPDATE_SETTINGS,
                            "arguments": args
                        })),
                    },
                )
                .await
                .ok_or_else(|| anyhow::anyhow!("missing call response"))?;
            assert!(resp.error.is_none(), "unexpected error: {:?}", resp.error);
        }

        let calls = backend.recorded_calls();
        assert_eq!(calls.len(), 3);
        assert!(
            calls[0].2.get("icon").is_none(),
            "omitted icon stays absent: {:?}",
            calls[0].2
        );
        assert_eq!(calls[1].2.get("icon"), Some(&json!(null)));
        assert_eq!(calls[2].2.get("icon"), Some(&json!("rocket")));
        Ok(())
    }
}
