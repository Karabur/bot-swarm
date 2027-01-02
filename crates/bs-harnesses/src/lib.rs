//! Agent runner traits, recursive subagent manager, native LLM API loop, and external CLI adapters (`T3.5`, `T3.6`, `T3.7`).

pub mod api_runner;
pub mod cli_runner;
pub mod error;
pub mod models;
pub mod runner;
pub mod subagents;

pub use api_runner::builtin_tools::{
    builtin_tool_definitions, execute_builtin_tool, is_builtin_tool, resolve_contained_path,
    BuiltinToolContext, SecretScrubberAdapter, BUILTIN_EXEC, BUILTIN_FS_EDIT, BUILTIN_FS_READ,
    BUILTIN_GLOB, BUILTIN_GREP,
};
pub use api_runner::{parse_api_harness_spec, ApiAgentRunner, ApiProviderKind};
pub use cli_runner::{
    build_mcp_config_json, parse_cli_harness_spec, prompt_with_attachments, CliHarnessConfig,
    CliHarnessKind, CliHarnessRunner, CliParseState,
};
pub use error::{HarnessError, Result};
pub use models::{
    active_cli_models, builtin_cli_models, clear_live_cli_models, cli_model_args,
    cli_model_args_in, cli_models, default_cli_effort, default_cli_effort_in, default_cli_model,
    find_cli_model, find_cli_model_in, set_live_cli_models, validate_model_id, CliModel,
    CliModelArgs, CliModelEntry, LOW_TO_MAX, MAX_MODEL_ID_LEN,
};
pub use runner::{
    activity_kind_for_tool, extract_tool_result_text, format_tool_call_detail,
    format_tool_call_output, normalize_tool_name, summarize_tool_call, AgentRunner, BoxFuture,
    CancellationToken, ChatMessage, ChatRole, HarnessEvent, TurnAttachment, TurnOutcome,
    TurnRequest,
};
pub use subagents::{
    SpawnedSubagent, SubagentCancel, SubagentExecutor, SubagentManager, SubagentSnapshot,
    DEFAULT_MAX_SUBAGENT_DEPTH,
};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use anyhow::Result;
    use bs_mcp::{
        AppRequestChangeParams, CallToolResult, ContextListMountsParams, ContextReadParams,
        ContextSearchParams, CoreMcpBackend, GroupChatAckParams, GroupChatPostParams,
        GroupChatReadParams, ListBotsParams, McpSessionPrincipal, MemoryAppendParams,
        MemorySearchParams, SessionCancelParams, SessionListParams, SessionSteerParams,
        SpawnTaskParams, SubagentCancelParams, SubagentSpawnParams, SubagentStatusParams,
        WorkflowDefineParams, WorkflowListParams, WorkflowRunParams, WriteProjectNoteParams,
    };
    use bs_proto::{
        ActivityKind, BotId, NodeId, PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate,
        ProjectId, SessionId, SessionKind, SessionState, TriggerProvenance, WorldSubagent,
    };
    use bs_sandbox::{DirectUnsandboxedTestRunner, SandboxRunner};
    use bs_vault::{
        HttpBoxFuture, HttpExchangeTransport, InMemorySecretStore, RawHttpResponse,
        RawHttpStreamResponse, ResolvedHttpRequest, SecretLeaseManager, SecretScrubber,
        SecretSinkPolicy, SecretStore, VaultError, VaultHttpClient,
    };
    use bytes::Bytes;
    use http::StatusCode;
    use serde_json::{json, Value};
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    pub(crate) struct AllowAllPolicy;
    impl PolicyGate for AllowAllPolicy {
        fn check(&self, _ctx: &PolicyCheckContext, _action: &PolicyAction) -> PolicyDecision {
            PolicyDecision::Allow
        }
    }

    struct DenySubagentAtDepthGate {
        deny_depth: u8,
    }
    impl PolicyGate for DenySubagentAtDepthGate {
        fn check(&self, _ctx: &PolicyCheckContext, action: &PolicyAction) -> PolicyDecision {
            if let PolicyAction::SubagentSpawn { depth, .. } = action {
                if *depth == self.deny_depth {
                    return PolicyDecision::Deny {
                        reason: format!("depth {depth} denied"),
                    };
                }
            }
            PolicyDecision::Allow
        }
    }

    pub(crate) fn test_principal(kind: SessionKind) -> McpSessionPrincipal {
        McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: Some(ProjectId::new("proj_test")),
            bot_id: Some(BotId::new("bot_main")),
            session_id: SessionId::new_ulid(),
            session_kind: kind,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        }
    }

    #[derive(Default)]
    pub(crate) struct MockMcpBackend {
        posted_messages: Mutex<Vec<(String, String)>>,
    }

    impl CoreMcpBackend for MockMcpBackend {
        fn environment_info<'a>(
            &'a self,
            principal: &'a McpSessionPrincipal,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "node": principal.node_id })) })
        }
        fn list_bots<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: ListBotsParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "bots": [] })) })
        }
        fn group_chat_read<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: GroupChatReadParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "messages": [] })) })
        }
        fn group_chat_post<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            a: GroupChatPostParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move {
                self.posted_messages
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((a.channel_id.clone(), a.body.clone()));
                CallToolResult::json(&json!({ "posted": true, "channel_id": a.channel_id }))
            })
        }
        fn group_chat_ack_no_reply<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: GroupChatAckParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "acked": true })) })
        }
        fn session_spawn_task<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SpawnTaskParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "spawned": true })) })
        }
        fn session_list<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SessionListParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "sessions": [] })) })
        }
        fn session_steer<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SessionSteerParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "steered": true })) })
        }
        fn session_cancel<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SessionCancelParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "cancelled": true })) })
        }
        fn subagent_spawn<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SubagentSpawnParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "ok": true })) })
        }
        fn subagent_status<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SubagentStatusParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "subagents": [] })) })
        }
        fn subagent_cancel<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: SubagentCancelParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "cancelled": true })) })
        }
        fn memory_append<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: MemoryAppendParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "appended": true })) })
        }
        fn memory_search<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: MemorySearchParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "hits": [] })) })
        }
        fn context_list_mounts<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: ContextListMountsParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "mounts": [] })) })
        }
        fn context_search<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: ContextSearchParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "results": [] })) })
        }
        fn context_read<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: ContextReadParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "content": "" })) })
        }
        fn context_write_project_note<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: WriteProjectNoteParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "written": true })) })
        }
        fn workflow_define<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: WorkflowDefineParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "defined": true })) })
        }
        fn workflow_list<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: WorkflowListParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "workflows": [] })) })
        }
        fn workflow_run<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: WorkflowRunParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "started": true })) })
        }
        fn app_request_change<'a>(
            &'a self,
            _p: &'a McpSessionPrincipal,
            _a: AppRequestChangeParams,
        ) -> bs_mcp::BoxFuture<'a, bs_mcp::Result<CallToolResult>> {
            Box::pin(async move { CallToolResult::json(&json!({ "submitted": true })) })
        }
    }

    // -----------------------------------------------------------------------
    // T3.5 Tests: Recursive subagent depth limits & root cancellation <50ms
    // -----------------------------------------------------------------------

    struct EchoSubagentExecutor;
    impl SubagentExecutor for EchoSubagentExecutor {
        fn execute<'a>(
            &'a self,
            subagent: &'a WorldSubagent,
            prompt: &'a str,
            _events_tx: mpsc::Sender<HarnessEvent>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, crate::Result<String>> {
            Box::pin(async move { Ok(format!("{}:{prompt}", subagent.role)) })
        }
    }

    struct HangingSubagentExecutor;
    impl SubagentExecutor for HangingSubagentExecutor {
        fn execute<'a>(
            &'a self,
            _subagent: &'a WorldSubagent,
            _prompt: &'a str,
            _events_tx: mpsc::Sender<HarnessEvent>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, crate::Result<String>> {
            Box::pin(async move {
                cancel.cancelled().await;
                Err(HarnessError::Cancelled)
            })
        }
    }

    #[tokio::test]
    async fn subagent_depth_limit_and_root_cancellation_under_50ms() -> Result<()> {
        let principal = test_principal(SessionKind::Task);
        let root_cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(64);

        // 1. Test depth 1 -> 2 -> 3 -> 4 succeed, depth 5 fails with MaxSubagentDepthExceeded
        let mgr = Arc::new(SubagentManager::new(
            Arc::new(AllowAllPolicy),
            Arc::new(EchoSubagentExecutor),
        ));

        let s1 = mgr
            .spawn_async(&principal, None, "d1", "p1", &root_cancel, tx.clone())
            .await?;
        assert_eq!(s1.depth, 1);
        let s2 = mgr
            .spawn_async(
                &principal,
                Some(s1.subagent_id.clone()),
                "d2",
                "p2",
                &root_cancel,
                tx.clone(),
            )
            .await?;
        assert_eq!(s2.depth, 2);
        let s3 = mgr
            .spawn_async(
                &principal,
                Some(s2.subagent_id.clone()),
                "d3",
                "p3",
                &root_cancel,
                tx.clone(),
            )
            .await?;
        assert_eq!(s3.depth, 3);
        let s4 = mgr
            .spawn_async(
                &principal,
                Some(s3.subagent_id.clone()),
                "d4",
                "p4",
                &root_cancel,
                tx.clone(),
            )
            .await?;
        assert_eq!(s4.depth, 4);

        let err5 = mgr
            .spawn_async(
                &principal,
                Some(s4.subagent_id.clone()),
                "d5",
                "p5",
                &root_cancel,
                tx.clone(),
            )
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("depth 5 must fail"))?;
        assert!(matches!(
            err5,
            HarnessError::MaxSubagentDepthExceeded {
                depth: 5,
                max_depth: 4
            }
        ));

        assert_eq!(s1.handle.await??, "d1:p1");
        assert_eq!(s2.handle.await??, "d2:p2");
        assert_eq!(s3.handle.await??, "d3:p3");
        assert_eq!(s4.handle.await??, "d4:p4");

        // 2. PolicyGate denial check on SubagentSpawn
        let gated_mgr = SubagentManager::new(
            Arc::new(DenySubagentAtDepthGate { deny_depth: 1 }),
            Arc::new(EchoSubagentExecutor),
        );
        let policy_err = gated_mgr
            .spawn_async(&principal, None, "blocked", "p", &root_cancel, tx.clone())
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("expected PolicyDenied"))?;
        assert!(matches!(policy_err, HarnessError::PolicyDenied(_)));

        // 3. Cancelling root token aborts nested hanging subagents within 50ms
        let hang_mgr = Arc::new(SubagentManager::new(
            Arc::new(AllowAllPolicy),
            Arc::new(HangingSubagentExecutor),
        ));
        let hang_root = CancellationToken::new();
        let h1 = hang_mgr
            .spawn_async(&principal, None, "h1", "wait", &hang_root, tx.clone())
            .await?;
        let h2 = hang_mgr
            .spawn_async(
                &principal,
                Some(h1.subagent_id.clone()),
                "h2",
                "wait",
                &hang_root,
                tx.clone(),
            )
            .await?;
        let h3 = hang_mgr
            .spawn_async(
                &principal,
                Some(h2.subagent_id.clone()),
                "h3",
                "wait",
                &hang_root,
                tx.clone(),
            )
            .await?;
        let h4 = hang_mgr
            .spawn_async(
                &principal,
                Some(h3.subagent_id.clone()),
                "h4",
                "wait",
                &hang_root,
                tx.clone(),
            )
            .await?;

        hang_root.cancel();
        let joined = tokio::time::timeout(Duration::from_millis(50), async move {
            let r1 = h1.handle.await;
            let r2 = h2.handle.await;
            let r3 = h3.handle.await;
            let r4 = h4.handle.await;
            (r1, r2, r3, r4)
        })
        .await?;

        assert!(matches!(joined.0?, Err(HarnessError::Cancelled)));
        assert!(matches!(joined.1?, Err(HarnessError::Cancelled)));
        assert!(matches!(joined.2?, Err(HarnessError::Cancelled)));
        assert!(matches!(joined.3?, Err(HarnessError::Cancelled)));

        drop(tx);
        let mut saw_cancelled_finish = 0;
        while let Some(ev) = rx.recv().await {
            if matches!(
                ev,
                HarnessEvent::SubagentFinished {
                    status: SessionState::Cancelled,
                    ..
                }
            ) {
                saw_cancelled_finish += 1;
            }
        }
        assert_eq!(saw_cancelled_finish, 4);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // T3.6 Tests: ApiAgentRunner offline tool loops + path containment + scrubbing
    // -----------------------------------------------------------------------

    #[derive(Debug, Clone)]
    struct RecordedHttpCall {
        url: String,
        headers: Vec<(String, String)>,
        body: Value,
    }

    struct ScriptedTransport {
        responses: Mutex<VecDeque<RawHttpResponse>>,
        recorded: Mutex<Vec<RecordedHttpCall>>,
    }

    impl ScriptedTransport {
        fn new(responses: Vec<RawHttpResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                recorded: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<RecordedHttpCall> {
            self.recorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    impl HttpExchangeTransport for ScriptedTransport {
        fn execute<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            Box::pin(async move {
                let body_val = req
                    .body
                    .as_ref()
                    .and_then(|b| serde_json::from_slice::<Value>(b.as_slice()).ok())
                    .unwrap_or(Value::Null);
                let headers = req
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_str().to_owned()))
                    .collect();
                self.recorded
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(RecordedHttpCall {
                        url: req.url.as_str().to_owned(),
                        headers,
                        body: body_val,
                    });

                self.responses
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front()
                    .ok_or_else(|| {
                        VaultError::HttpTransport("no scripted response left".to_owned())
                    })
            })
        }
    }

    fn json_ok_response(payload: Value) -> RawHttpResponse {
        RawHttpResponse {
            status: StatusCode::OK,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: serde_json::to_vec(&payload).unwrap_or_default(),
        }
    }

    #[tokio::test]
    async fn api_runner_anthropic_tool_loop_path_containment_and_scrubbed_exec() -> Result<()> {
        let workspace = TempDir::new()?;
        std::fs::create_dir_all(workspace.path().join("src"))?;
        std::fs::write(
            workspace.path().join("src/lib.rs"),
            "pub fn tax_rate() -> i32 { 10 }\n",
        )?;

        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret(
            "anthropic_api",
            "sk-ant-real-secret-key-999".to_owned().into(),
        )?;
        store.put_secret("db_pass", "super_secret_pw_42".to_owned().into())?;

        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
        let principal = test_principal(SessionKind::Chat);

        let lease = leases.mint_lease(
            &principal.session_id,
            "anthropic_api",
            SecretSinkPolicy {
                allowed_domains: vec!["api.anthropic.com".to_owned()],
                allow_sudo_askpass: false,
                allow_ssh_key: false,
                require_per_use_approval: false,
            },
            Duration::from_secs(60),
        )?;

        let transport = Arc::new(ScriptedTransport::new(vec![
            // Turn 1: thinking + fs_read + glob
            json_ok_response(json!({
                "content": [
                    { "type": "thinking", "thinking": "Inspecting workspace" },
                    { "type": "tool_use", "id": "t1", "name": "fs_read", "input": { "path": "src/lib.rs" } },
                    { "type": "tool_use", "id": "t2", "name": "glob", "input": { "pattern": "**/*.rs" } }
                ]
            })),
            // Turn 2: fs_edit + grep
            json_ok_response(json!({
                "content": [
                    { "type": "tool_use", "id": "t3", "name": "fs_edit", "input": {
                        "path": "src/lib.rs",
                        "target": "10",
                        "replacement": "15"
                    }},
                    { "type": "tool_use", "id": "t4", "name": "grep", "input": { "pattern": "tax_rate" } }
                ]
            })),
            // Turn 3: exec (prints secret that MUST be scrubbed) + MCP group_chat.post
            json_ok_response(json!({
                "content": [
                    { "type": "tool_use", "id": "t5", "name": "exec", "input": {
                        "program": "sh",
                        "args": ["-c", "printf 'db=%s\n' \"$DB_PASS\""]
                    }},
                    { "type": "tool_use", "id": "t6", "name": "group_chat.post", "input": {
                        "channel_id": "proj:proj_test:general",
                        "body": "Updated tax_rate to 15"
                    }}
                ]
            })),
            // Turn 4: final answer
            json_ok_response(json!({
                "content": [
                    { "type": "text", "text": "Updated tax_rate to 15 and posted summary." }
                ]
            })),
        ]));

        let vault_http = Arc::new(VaultHttpClient::new(
            leases,
            scrubber.clone(),
            transport.clone(),
        ));
        let mcp_backend = Arc::new(MockMcpBackend::default());
        let sandbox: Arc<dyn SandboxRunner> =
            Arc::new(DirectUnsandboxedTestRunner::new_for_tests());

        let runner = ApiAgentRunner::new(
            vault_http,
            Arc::new(AllowAllPolicy),
            sandbox,
            Arc::clone(&scrubber),
            mcp_backend.clone(),
        );

        let mut req = TurnRequest::new(
            principal.clone(),
            "api:anthropic/claude-sonnet-4-5",
            workspace.path(),
            "Raise tax_rate to 15",
        );
        req.system_preamble = "You are main bot.".to_owned();
        req.api_secret_lease = Some(lease.as_str().to_owned());
        req.extra_env
            .insert("DB_PASS".to_owned(), "super_secret_pw_42".to_owned());

        let (tx, mut rx) = mpsc::channel(64);
        let outcome = runner.run_turn(req, tx, CancellationToken::new()).await?;

        assert_eq!(
            outcome.final_message,
            "Updated tax_rate to 15 and posted summary."
        );
        assert_eq!(outcome.tool_calls_executed, 6);
        assert!(!outcome.cancelled);

        // File was edited on disk
        let edited = std::fs::read_to_string(workspace.path().join("src/lib.rs"))?;
        assert!(edited.contains("15"));

        // MCP group_chat.post executed
        assert_eq!(
            mcp_backend
                .posted_messages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_slice(),
            &[(
                "proj:proj_test:general".to_owned(),
                "Updated tax_rate to 15".to_owned()
            )]
        );

        // VaultHttpClient resolved lease header only at transport boundary, and scrubbed exec stdout
        let http_calls = transport.calls();
        assert_eq!(http_calls.len(), 4);
        assert_eq!(http_calls[0].url, "https://api.anthropic.com/v1/messages");
        assert!(http_calls[0]
            .headers
            .iter()
            .any(|(k, v)| k == "x-api-key" && v == "sk-ant-real-secret-key-999"));
        let turn4_json = http_calls[3].body.to_string();
        assert!(
            !turn4_json.contains("super_secret_pw_42"),
            "raw secret leaked into LLM history: {turn4_json}"
        );
        assert!(turn4_json.contains("<REDACTED:db_pass>"));

        // Verify ActivityKind telemetry events
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ThinkingDelta(t) if t == "Inspecting workspace")));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolStarted {
                tool_name,
                activity_kind: ActivityKind::Reading,
                ..
            } if tool_name == "fs_read"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolStarted {
                tool_name,
                activity_kind: ActivityKind::Editing,
                ..
            } if tool_name == "fs_edit"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolStarted {
                tool_name,
                activity_kind: ActivityKind::RunningCli,
                ..
            } if tool_name == "exec"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolStarted {
                tool_name,
                activity_kind: ActivityKind::Chatting,
                ..
            } if tool_name == "group_chat.post"
        )));

        // Path traversal block checks
        let trav1 = resolve_contained_path(workspace.path(), "../../etc/passwd");
        assert!(matches!(trav1, Err(HarnessError::PathTraversalDenied(_))));
        let trav2 = resolve_contained_path(workspace.path(), "/etc/passwd");
        assert!(matches!(trav2, Err(HarnessError::PathTraversalDenied(_))));

        Ok(())
    }

    /// S-H5: the built-in `exec` tool starts from an empty environment. A secret in the
    /// daemon's own environment never reaches the command; the session's planned variables do.
    #[tokio::test]
    async fn builtin_exec_does_not_inherit_the_daemon_environment() -> Result<()> {
        const DAEMON_VAR: &str = "BS_TEST_DAEMON_SECRET_S_H5";
        const DAEMON_VALUE: &str = "daemon-only-secret-value-s-h5";
        std::env::set_var(DAEMON_VAR, DAEMON_VALUE);

        let workspace = TempDir::new()?;
        let store = InMemorySecretStore::new();
        let scrubber = Arc::new(SecretScrubber::from_store(&store)?);
        let principal = test_principal(SessionKind::Chat);
        let runner = DirectUnsandboxedTestRunner::new_for_tests();
        let mut extra_env = std::collections::HashMap::new();
        extra_env.insert("BS_SESSION_MARKER".to_owned(), "planned".to_owned());
        extra_env.insert("GH_TOKEN".to_owned(), "gateway-placeholder".to_owned());
        let ctx = BuiltinToolContext {
            workspace_root: workspace.path(),
            principal: &principal,
            policy_gate: &AllowAllPolicy,
            sandbox_runner: &runner,
            scrubber: &scrubber,
            denied_paths: &[],
            extra_env: &extra_env,
            allow_network: false,
            cancel: CancellationToken::new(),
        };
        let result =
            execute_builtin_tool(&ctx, BUILTIN_EXEC, json!({ "program": "/usr/bin/env" })).await;
        std::env::remove_var(DAEMON_VAR);
        let text = serde_json::to_string(&result?)?;
        assert!(
            !text.contains(DAEMON_VALUE),
            "daemon environment leaked into exec: {text}"
        );
        assert!(text.contains("BS_SESSION_MARKER=planned"), "{text}");
        assert!(text.contains("GH_TOKEN=gateway-placeholder"), "{text}");
        assert!(text.contains("PATH=/usr/bin:/bin"), "{text}");
        Ok(())
    }

    /// R1: a cancelled turn whose `exec` tool would run forever ends promptly, and the command's
    /// whole process group is killed.
    #[tokio::test]
    async fn api_runner_cancel_kills_a_hung_exec_and_its_descendants() -> Result<()> {
        let workspace = TempDir::new()?;
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("anthropic_api", "sk-ant-cancel-test".to_owned().into())?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
        let principal = test_principal(SessionKind::Task);
        let lease = leases.mint_lease(
            &principal.session_id,
            "anthropic_api",
            SecretSinkPolicy {
                allowed_domains: vec!["api.anthropic.com".to_owned()],
                allow_sudo_askpass: false,
                allow_ssh_key: false,
                require_per_use_approval: false,
            },
            Duration::from_secs(60),
        )?;
        let transport = Arc::new(ScriptedTransport::new(vec![json_ok_response(json!({
            "content": [
                { "type": "tool_use", "id": "t1", "name": "exec", "input": {
                    "program": "sh",
                    "args": ["-c", "sleep 1000 & echo $! > sleep.pid; wait"]
                }}
            ]
        }))]));
        let runner = ApiAgentRunner::new(
            Arc::new(VaultHttpClient::new(leases, scrubber.clone(), transport)),
            Arc::new(AllowAllPolicy),
            Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            scrubber,
            Arc::new(MockMcpBackend::default()),
        );
        let mut req = TurnRequest::new(
            principal,
            "api:anthropic/claude-sonnet-4-5",
            workspace.path(),
            "run it",
        );
        req.api_secret_lease = Some(lease.as_str().to_owned());

        let cancel = CancellationToken::new();
        let (tx, _rx) = mpsc::channel(64);
        let turn = tokio::spawn({
            let cancel = cancel.clone();
            async move { runner.run_turn(req, tx, cancel).await }
        });

        let pid_file = workspace.path().join("sleep.pid");
        let mut sleep_pid = None;
        for _ in 0..250 {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                sleep_pid = Some(pid);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let sleep_pid = sleep_pid.ok_or_else(|| anyhow::anyhow!("exec never started"))?;

        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), turn).await??;
        assert!(matches!(result, Err(HarnessError::Cancelled)), "{result:?}");

        let mut gone = false;
        for _ in 0..250 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &sleep_pid.to_string()])
                .stderr(std::process::Stdio::null())
                .status()?
                .success();
            if !alive {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            gone,
            "the exec's background sleep {sleep_pid} survived the cancel"
        );
        Ok(())
    }

    #[tokio::test]
    async fn api_runner_supports_openai_ollama_and_gemini_formats() -> Result<()> {
        let workspace = TempDir::new()?;
        std::fs::write(workspace.path().join("note.txt"), "hello world")?;

        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("llm_key", "tok-secret-123456".to_owned().into())?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
        let principal = test_principal(SessionKind::Task);
        let lease = leases.mint_lease(
            &principal.session_id,
            "llm_key",
            SecretSinkPolicy {
                allowed_domains: vec![
                    "api.openai.com".to_owned(),
                    "generativelanguage.googleapis.com".to_owned(),
                ],
                allow_sudo_askpass: false,
                allow_ssh_key: false,
                require_per_use_approval: false,
            },
            Duration::from_secs(60),
        )?;

        // 1. OpenAI SSE + tool call -> final answer
        let openai_transport = Arc::new(ScriptedTransport::new(vec![
            RawHttpResponse {
                status: StatusCode::OK,
                headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
                body: concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"fs_read\",\"arguments\":\"{\\\"path\\\":\\\"note.txt\\\"}\"}}]}}]}\n\n",
                    "data: [DONE]\n\n"
                )
                .as_bytes()
                .to_vec(),
            },
            json_ok_response(json!({
                "choices": [{
                    "message": { "role": "assistant", "content": "Read hello world via OpenAI" }
                }]
            })),
        ]));

        let openai_runner = ApiAgentRunner::new(
            Arc::new(VaultHttpClient::new(
                Arc::clone(&leases),
                scrubber.clone(),
                openai_transport.clone(),
            )),
            Arc::new(AllowAllPolicy),
            Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            Arc::clone(&scrubber),
            Arc::new(MockMcpBackend::default()),
        );
        let mut req_openai = TurnRequest::new(
            principal.clone(),
            "api:openai/gpt-4o",
            workspace.path(),
            "Read note.txt",
        );
        req_openai.api_secret_lease = Some(lease.as_str().to_owned());
        let (tx, _rx) = mpsc::channel(16);
        let out_openai = openai_runner
            .run_turn(req_openai, tx, CancellationToken::new())
            .await?;
        assert_eq!(out_openai.final_message, "Read hello world via OpenAI");
        assert_eq!(
            openai_transport.calls()[0].url,
            "https://api.openai.com/v1/chat/completions"
        );

        // 2. Gemini JSON tool call -> final answer
        let gemini_transport = Arc::new(ScriptedTransport::new(vec![
            json_ok_response(json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "thought": true, "text": "Checking note" },
                            { "functionCall": { "name": "fs_read", "args": { "path": "note.txt" } } }
                        ]
                    }
                }]
            })),
            json_ok_response(json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "text": "Read hello world via Gemini" }]
                    }
                }]
            })),
        ]));
        let gemini_runner = ApiAgentRunner::new(
            Arc::new(VaultHttpClient::new(
                leases,
                scrubber.clone(),
                gemini_transport.clone(),
            )),
            Arc::new(AllowAllPolicy),
            Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            scrubber,
            Arc::new(MockMcpBackend::default()),
        );
        let mut req_gemini = TurnRequest::new(
            principal,
            "api:gemini/gemini-2.5-pro",
            workspace.path(),
            "Read note.txt",
        );
        req_gemini.api_secret_lease = Some(lease.as_str().to_owned());
        let (tx2, mut rx2) = mpsc::channel(16);
        let out_gemini = gemini_runner
            .run_turn(req_gemini, tx2, CancellationToken::new())
            .await?;
        assert_eq!(out_gemini.final_message, "Read hello world via Gemini");
        assert_eq!(
            gemini_transport.calls()[0].url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        let mut saw_thought = false;
        while let Ok(ev) = rx2.try_recv() {
            if matches!(ev, HarnessEvent::ThinkingDelta(t) if t == "Checking note") {
                saw_thought = true;
            }
        }
        assert!(saw_thought);

        Ok(())
    }

    // -----------------------------------------------------------------------
    // T3.6 streaming: SSE bodies split at odd byte boundaries
    // -----------------------------------------------------------------------

    /// Serves scripted SSE bodies as streams cut into chunks of `chunk_size` bytes.
    struct ChunkedSseTransport {
        bodies: Mutex<VecDeque<String>>,
        chunk_size: usize,
        recorded: Mutex<Vec<Value>>,
    }

    impl ChunkedSseTransport {
        fn new(bodies: Vec<String>, chunk_size: usize) -> Self {
            Self {
                bodies: Mutex::new(bodies.into()),
                chunk_size,
                recorded: Mutex::new(Vec::new()),
            }
        }

        fn request_bodies(&self) -> Vec<Value> {
            self.recorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    impl HttpExchangeTransport for ChunkedSseTransport {
        fn execute<'a>(
            &'a self,
            _req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            Box::pin(async {
                Err(VaultError::HttpTransport(
                    "API runner must use the streaming path".to_owned(),
                ))
            })
        }

        fn execute_streaming<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpStreamResponse, VaultError>> {
            Box::pin(async move {
                let body_val = req
                    .body
                    .as_ref()
                    .and_then(|b| serde_json::from_slice::<Value>(b.as_slice()).ok())
                    .unwrap_or(Value::Null);
                self.recorded
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(body_val);
                let body = self
                    .bodies
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front()
                    .ok_or_else(|| VaultError::HttpTransport("no scripted body left".to_owned()))?;
                let chunks: Vec<std::result::Result<Bytes, VaultError>> = body
                    .as_bytes()
                    .chunks(self.chunk_size)
                    .map(|c| Ok(Bytes::copy_from_slice(c)))
                    .collect();
                Ok(RawHttpStreamResponse {
                    status: StatusCode::OK,
                    headers: vec![(
                        "content-type".to_owned(),
                        "text/event-stream; charset=utf-8".to_owned(),
                    )],
                    body: Box::pin(futures_util::stream::iter(chunks)),
                })
            })
        }
    }

    fn sse(events: &[(&str, Value)]) -> String {
        events
            .iter()
            .map(|(name, data)| {
                if name.is_empty() {
                    format!("data: {data}\n\n")
                } else {
                    format!("event: {name}\r\ndata: {data}\r\n\r\n")
                }
            })
            .collect()
    }

    struct StreamFixture {
        workspace: TempDir,
        leases: Arc<SecretLeaseManager>,
        scrubber: Arc<SecretScrubber>,
        principal: McpSessionPrincipal,
        lease: String,
    }

    const STREAM_SECRET: &str = "tok-stream-secret-0987654321";

    fn stream_fixture(domain: &str) -> Result<StreamFixture> {
        let workspace = TempDir::new()?;
        std::fs::write(workspace.path().join("note.txt"), "hello world")?;
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("llm_key", STREAM_SECRET.to_owned().into())?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
        let principal = test_principal(SessionKind::Chat);
        let lease = leases.mint_lease(
            &principal.session_id,
            "llm_key",
            SecretSinkPolicy {
                allowed_domains: vec![domain.to_owned()],
                allow_sudo_askpass: false,
                allow_ssh_key: false,
                require_per_use_approval: false,
            },
            Duration::from_secs(60),
        )?;
        Ok(StreamFixture {
            workspace,
            leases,
            scrubber,
            principal,
            lease: lease.into_inner(),
        })
    }

    async fn run_streamed_turn(
        fx: &StreamFixture,
        harness: &str,
        transport: Arc<dyn HttpExchangeTransport>,
    ) -> Result<(TurnOutcome, Vec<HarnessEvent>)> {
        let runner = ApiAgentRunner::new(
            Arc::new(VaultHttpClient::new(
                Arc::clone(&fx.leases),
                fx.scrubber.clone(),
                transport,
            )),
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
        req.api_secret_lease = Some(fx.lease.clone());
        let (tx, mut rx) = mpsc::channel(4096);
        let outcome = runner.run_turn(req, tx, CancellationToken::new()).await?;
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        Ok((outcome, events))
    }

    /// Joins the text deltas that follow the last non-delta event before the final message.
    fn deltas_since_last_tool(events: &[HarnessEvent]) -> (String, usize) {
        let start = events
            .iter()
            .rposition(|e| matches!(e, HarnessEvent::ToolFinished { .. }))
            .map(|i| i + 1)
            .unwrap_or(0);
        let mut text = String::new();
        let mut count = 0;
        for ev in &events[start..] {
            if let HarnessEvent::AssistantTextDelta(t) = ev {
                text.push_str(t);
                count += 1;
            }
        }
        (text, count)
    }

    fn usage_events(events: &[HarnessEvent]) -> Vec<(Option<String>, bs_proto::TokenUsage)> {
        events
            .iter()
            .filter_map(|e| match e {
                HarnessEvent::TokenUsage { model, usage } => Some((model.clone(), *usage)),
                _ => None,
            })
            .collect()
    }

    fn anthropic_stream_bodies() -> Vec<String> {
        let turn1 = sse(&[
            (
                "message_start",
                json!({"type":"message_start","message":{"id":"m1","model":"claude-x","usage":{"input_tokens":12,"cache_read_input_tokens":3,"cache_creation_input_tokens":2,"output_tokens":1}}}),
            ),
            ("ping", json!({"type":"ping"})),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Plan"}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"ning read"}}),
            ),
            (
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Let me "}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"read it."}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"tu_1","name":"fs_read","input":{}}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"pa"}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"th\": \"note.txt\"}"}}),
            ),
            (
                "content_block_stop",
                json!({"type":"content_block_stop","index":2}),
            ),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        let turn2 = sse(&[
            (
                "message_start",
                json!({"type":"message_start","message":{"usage":{"input_tokens":40,"output_tokens":1}}}),
            ),
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Héllo wörld — key tok-stream-"}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"secret-0987654321 "}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done ✅"}}),
            ),
            (
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
            (
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":21}}),
            ),
            ("message_stop", json!({"type":"message_stop"})),
        ]);
        vec![turn1, turn2]
    }

    #[tokio::test]
    async fn api_runner_streams_anthropic_sse_split_at_odd_boundaries() -> Result<()> {
        let fx = stream_fixture("api.anthropic.com")?;
        for chunk_size in [1usize, 2, 3, 5, 7, 11, 64, 4096] {
            let transport = Arc::new(ChunkedSseTransport::new(
                anthropic_stream_bodies(),
                chunk_size,
            ));
            let (outcome, events) =
                run_streamed_turn(&fx, "api:anthropic/claude-x", transport.clone()).await?;

            let expected_final = "Héllo wörld — key <REDACTED:llm_key> done ✅";
            assert_eq!(outcome.final_message, expected_final, "chunk {chunk_size}");
            assert_eq!(outcome.tool_calls_executed, 1);

            for body in transport.request_bodies() {
                assert_eq!(body["stream"], json!(true));
            }

            // Thinking streamed as deltas that join to the whole block.
            let thinking: String = events
                .iter()
                .filter_map(|e| match e {
                    HarnessEvent::ThinkingTextDelta(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(thinking, "Planning read", "chunk {chunk_size}");

            // Intermediate text streamed before the tool call started.
            let tool_idx = events
                .iter()
                .position(|e| matches!(e, HarnessEvent::ToolStarted { tool_name, summary, .. } if tool_name == "fs_read" && summary == "fs_read(note.txt)"))
                .ok_or_else(|| anyhow::anyhow!("fs_read not started (chunk {chunk_size})"))?;
            let before: String = events[..tool_idx]
                .iter()
                .filter_map(|e| match e {
                    HarnessEvent::AssistantTextDelta(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(before, "Let me read it.");

            // Final text: deltas join to the final message and come before it.
            let (streamed, count) = deltas_since_last_tool(&events);
            assert_eq!(streamed, expected_final, "chunk {chunk_size}");
            assert!(count >= 1);
            if chunk_size <= 7 {
                assert!(count > 1, "small chunks must stream several deltas");
            }
            assert!(matches!(
                events.last(),
                Some(HarnessEvent::AssistantMessage(m)) if m == expected_final
            ));
            for ev in &events {
                let text = format!("{ev:?}");
                assert!(!text.contains(STREAM_SECRET), "secret leaked: {text}");
            }

            assert_eq!(
                usage_events(&events),
                vec![
                    (
                        Some("claude-x".to_owned()),
                        bs_proto::TokenUsage {
                            input_tokens: 12,
                            output_tokens: 9,
                            cache_read_tokens: 3,
                            cache_write_tokens: 2,
                            reasoning_tokens: 0,
                        }
                    ),
                    (
                        Some("claude-x".to_owned()),
                        bs_proto::TokenUsage {
                            input_tokens: 40,
                            output_tokens: 21,
                            ..Default::default()
                        }
                    ),
                ],
                "chunk {chunk_size}"
            );
        }
        Ok(())
    }

    fn openai_stream_bodies() -> Vec<String> {
        let turn1 = sse(&[
            (
                "",
                json!({"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Need "}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"reasoning_content":"the file"}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"fs_read","arguments":""}}]}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\""}}]}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"glob","arguments":"{\"pattern\":"}}]}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":": \"note.txt\"}"}}]}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"*.txt\"}"}}]}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
            ),
            (
                "",
                json!({"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":30,"total_tokens":130,"prompt_tokens_details":{"cached_tokens":60},"completion_tokens_details":{"reasoning_tokens":12}}}),
            ),
        ]) + "data: [DONE]\n\n";
        let turn2 = sse(&[
            (
                "",
                json!({"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"content":"Note says "}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{"content":"héllo wörld"}}]}),
            ),
            (
                "",
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
            ),
            (
                "",
                json!({"choices":[],"usage":{"prompt_tokens":150,"completion_tokens":5}}),
            ),
        ]) + "data: [DONE]\n\n";
        vec![turn1, turn2]
    }

    #[tokio::test]
    async fn api_runner_streams_openai_sse_split_at_odd_boundaries() -> Result<()> {
        let fx = stream_fixture("api.openai.com")?;
        for chunk_size in [1usize, 2, 3, 5, 7, 13, 4096] {
            let transport = Arc::new(ChunkedSseTransport::new(openai_stream_bodies(), chunk_size));
            let (outcome, events) =
                run_streamed_turn(&fx, "api:openai/gpt-x", transport.clone()).await?;
            assert_eq!(outcome.final_message, "Note says héllo wörld");
            assert_eq!(outcome.tool_calls_executed, 2, "chunk {chunk_size}");

            let bodies = transport.request_bodies();
            assert_eq!(bodies[0]["stream"], json!(true));
            assert_eq!(bodies[0]["stream_options"]["include_usage"], json!(true));
            // The second request replays both assembled tool calls.
            let replayed = &bodies[1]["messages"];
            let calls = replayed
                .as_array()
                .and_then(|m| m.iter().find(|msg| msg["role"] == "assistant"))
                .map(|msg| msg["tool_calls"].clone())
                .unwrap_or(Value::Null);
            assert_eq!(calls[0]["function"]["name"], "fs_read");
            assert_eq!(
                calls[0]["function"]["arguments"],
                json!("{\"path\":\"note.txt\"}")
            );
            assert_eq!(calls[1]["function"]["name"], "glob");
            assert_eq!(
                calls[1]["function"]["arguments"],
                json!("{\"pattern\":\"*.txt\"}")
            );

            let thinking: String = events
                .iter()
                .filter_map(|e| match e {
                    HarnessEvent::ThinkingTextDelta(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(thinking, "Need the file");
            let (streamed, _) = deltas_since_last_tool(&events);
            assert_eq!(streamed, "Note says héllo wörld", "chunk {chunk_size}");

            assert_eq!(
                usage_events(&events),
                vec![
                    (
                        Some("gpt-x".to_owned()),
                        bs_proto::TokenUsage {
                            input_tokens: 40,
                            output_tokens: 30,
                            cache_read_tokens: 60,
                            cache_write_tokens: 0,
                            reasoning_tokens: 12,
                        }
                    ),
                    (
                        Some("gpt-x".to_owned()),
                        bs_proto::TokenUsage {
                            input_tokens: 150,
                            output_tokens: 5,
                            ..Default::default()
                        }
                    ),
                ]
            );
        }
        Ok(())
    }

    /// Delivers body chunks only when the test pushes them, to prove deltas leave before the
    /// reply ends.
    struct GatedSseTransport {
        rx: Mutex<Option<mpsc::UnboundedReceiver<Bytes>>>,
    }

    impl HttpExchangeTransport for GatedSseTransport {
        fn execute<'a>(
            &'a self,
            _req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            Box::pin(async { Err(VaultError::HttpTransport("unused".to_owned())) })
        }

        fn execute_streaming<'a>(
            &'a self,
            _req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpStreamResponse, VaultError>> {
            let rx = self.rx.lock().unwrap_or_else(|e| e.into_inner()).take();
            Box::pin(async move {
                let rx = rx.ok_or_else(|| VaultError::HttpTransport("one call only".to_owned()))?;
                let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|b| (Ok(b), rx))
                });
                Ok(RawHttpStreamResponse {
                    status: StatusCode::OK,
                    headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
                    body: Box::pin(stream),
                })
            })
        }
    }

    #[tokio::test]
    async fn api_runner_emits_deltas_before_the_reply_ends() -> Result<()> {
        let fx = stream_fixture("api.anthropic.com")?;
        let (body_tx, body_rx) = mpsc::unbounded_channel::<Bytes>();
        let transport = Arc::new(GatedSseTransport {
            rx: Mutex::new(Some(body_rx)),
        });
        let runner = ApiAgentRunner::new(
            Arc::new(VaultHttpClient::new(
                Arc::clone(&fx.leases),
                fx.scrubber.clone(),
                transport,
            )),
            Arc::new(AllowAllPolicy),
            Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            Arc::clone(&fx.scrubber),
            Arc::new(MockMcpBackend::default()),
        );
        let mut req = TurnRequest::new(
            fx.principal.clone(),
            "api:anthropic/claude-x",
            fx.workspace.path(),
            "Say hi",
        );
        req.api_secret_lease = Some(fx.lease.clone());
        let (tx, mut rx) = mpsc::channel(256);
        let handle =
            tokio::spawn(async move { runner.run_turn(req, tx, CancellationToken::new()).await });

        // A first text delta longer than the scrubber's hold-back window.
        let first = sse(&[
            (
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ),
            (
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi there! This first sentence arrives well before the reply ends."}}),
            ),
        ]);
        let (a, b) = first.split_at(first.len() / 2 + 3);
        body_tx.send(Bytes::copy_from_slice(a.as_bytes()))?;
        body_tx.send(Bytes::copy_from_slice(b.as_bytes()))?;

        let early = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await?
            .ok_or_else(|| anyhow::anyhow!("channel closed"))?;
        assert!(
            matches!(&early, HarnessEvent::AssistantTextDelta(t) if t.starts_with("Hi there!")),
            "got {early:?}"
        );
        assert!(!handle.is_finished(), "turn must still be running");

        body_tx.send(Bytes::from(sse(&[
            ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" Bye."}})),
            ("message_stop", json!({"type":"message_stop"})),
        ])))?;
        drop(body_tx);
        let outcome = handle.await??;
        assert_eq!(
            outcome.final_message,
            "Hi there! This first sentence arrives well before the reply ends. Bye."
        );
        Ok(())
    }

    #[tokio::test]
    async fn api_runner_reports_scrubbed_stream_error_event() -> Result<()> {
        let fx = stream_fixture("api.anthropic.com")?;
        let body = sse(&[(
            "error",
            json!({"type":"error","error":{"type":"overloaded_error","message":format!("busy, key {STREAM_SECRET}")}}),
        )]);
        let transport = Arc::new(ChunkedSseTransport::new(vec![body], 3));
        let err = run_streamed_turn(&fx, "api:anthropic/claude-x", transport)
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("overloaded_error"), "{err}");
        assert!(err.contains("<REDACTED:llm_key>"), "{err}");
        assert!(!err.contains(STREAM_SECRET), "{err}");
        Ok(())
    }

    #[test]
    fn cli_parsers_report_token_usage() -> Result<()> {
        let req = TurnRequest::new(test_principal(SessionKind::Chat), "cli:claude", ".", "hi");

        // claude: per-model `modelUsage` wins over the top-level `usage`.
        let mut state = CliParseState::default();
        cli_runner::claude::parse_ndjson_line(
            r#"{"type":"system","subtype":"init","session_id":"s1","model":"claude-sonnet-x"}"#,
            &req,
            &mut state,
        )?;
        let events = cli_runner::claude::parse_ndjson_line(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s1","usage":{"input_tokens":1,"output_tokens":1},"modelUsage":{"claude-sonnet-x":{"inputTokens":10,"outputTokens":20,"cacheReadInputTokens":30,"cacheCreationInputTokens":40,"costUSD":0.1},"claude-haiku-x":{"inputTokens":5,"outputTokens":6,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}}"#,
            &req,
            &mut state,
        )?;
        let usage = usage_events(&events);
        assert_eq!(
            usage,
            vec![
                (
                    Some("claude-haiku-x".to_owned()),
                    bs_proto::TokenUsage {
                        input_tokens: 5,
                        output_tokens: 6,
                        ..Default::default()
                    }
                ),
                (
                    Some("claude-sonnet-x".to_owned()),
                    bs_proto::TokenUsage {
                        input_tokens: 10,
                        output_tokens: 20,
                        cache_read_tokens: 30,
                        cache_write_tokens: 40,
                        reasoning_tokens: 0,
                    }
                ),
            ]
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, HarnessEvent::AssistantMessage(m) if m == "ok")));

        // claude: only `usage` (and a failed run still reports its tokens).
        let mut state = CliParseState::default();
        cli_runner::claude::parse_ndjson_line(
            r#"{"type":"system","subtype":"init","session_id":"s2","model":"claude-opus-x"}"#,
            &req,
            &mut state,
        )?;
        let events = cli_runner::claude::parse_ndjson_line(
            r#"{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"s2","usage":{"input_tokens":7,"cache_read_input_tokens":8,"cache_creation_input_tokens":9,"output_tokens":10}}"#,
            &req,
            &mut state,
        )?;
        assert_eq!(
            usage_events(&events),
            vec![(
                Some("claude-opus-x".to_owned()),
                bs_proto::TokenUsage {
                    input_tokens: 7,
                    output_tokens: 10,
                    cache_read_tokens: 8,
                    cache_write_tokens: 9,
                    reasoning_tokens: 0,
                }
            )]
        );
        assert!(state.result_error.is_some());

        // codex: `turn.completed` usage; input includes cached tokens.
        let mut state = CliParseState::default();
        let events = cli_runner::codex::parse_ndjson_line(
            r#"{"type":"turn.completed","usage":{"input_tokens":24763,"cached_input_tokens":24448,"output_tokens":122,"reasoning_output_tokens":64}}"#,
            &mut state,
        )?;
        assert_eq!(
            usage_events(&events),
            vec![(
                None,
                bs_proto::TokenUsage {
                    input_tokens: 315,
                    output_tokens: 122,
                    cache_read_tokens: 24448,
                    cache_write_tokens: 0,
                    reasoning_tokens: 64,
                }
            )]
        );
        Ok(())
    }

    // -----------------------------------------------------------------------
    // T3.7 Tests: CliHarnessRunner with fake-claude script, --resume, & cancel
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn cli_runner_fake_claude_ndjson_resume_and_cancellation() -> Result<()> {
        let dir = TempDir::new()?;
        let workspace = dir.path().join("workspace");
        let mcp_dir = dir.path().join("mcp");
        std::fs::create_dir_all(&workspace)?;
        std::fs::create_dir_all(&mcp_dir)?;

        let argv_log = dir.path().join("argv.log");
        let fake_claude = dir.path().join("fake-claude");
        let script = format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "{}"
if [ "${{FAKE_CLAUDE_SLEEP:-0}}" = "1" ]; then
  sleep 30
  exit 0
fi
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"claude_sess_xyz"}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"thinking","thinking":"Planning edit"}},{{"type":"tool_use","id":"tu_1","name":"Edit","input":{{"file_path":"src/main.rs"}}}},{{"type":"tool_use","id":"tu_2","name":"Task","input":{{"subagent_type":"Explore","description":"check tests"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"tu_1","is_error":false}},{{"type":"tool_result","tool_use_id":"tu_2","is_error":false}}]}}}}'
printf '%s\n' '{{"type":"result","session_id":"claude_sess_xyz","result":"Completed edit cleanly"}}'
"#,
            argv_log.display()
        );
        std::fs::write(&fake_claude, script)?;
        std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755))?;

        let config = CliHarnessConfig {
            bot_swarm_bin: dir.path().join("bot-swarm"),
            claude_bin: fake_claude,
            codex_bin: dir.path().join("fake-codex"),
            agy_bin: dir.path().join("fake-agy"),
            grok_bin: dir.path().join("fake-grok"),
            mcp_config_dir: mcp_dir.clone(),
            agy_home: None,
            grok_home: None,
        };

        let runner = CliHarnessRunner::new(
            config,
            Arc::new(AllowAllPolicy),
            Arc::new(DirectUnsandboxedTestRunner::new_for_tests()),
            Arc::new(SecretScrubber::empty()),
        );

        let principal = test_principal(SessionKind::Chat);

        // Turn 1
        let mut req1 =
            TurnRequest::new(principal.clone(), "cli:claude", &workspace, "Edit main.rs");
        req1.system_preamble = "Follow project rules".to_owned();
        req1.mcp_sock_path = Some(dir.path().join("mcp.sock"));
        req1.mcp_token = Some("tok_test".to_owned());

        let (tx1, mut rx1) = mpsc::channel(32);
        let out1 = runner.run_turn(req1, tx1, CancellationToken::new()).await?;

        assert_eq!(out1.final_message, "Completed edit cleanly");
        assert_eq!(out1.external_session_id.as_deref(), Some("claude_sess_xyz"));
        assert_eq!(out1.tool_calls_executed, 2);

        let mut events = Vec::new();
        while let Ok(ev) = rx1.try_recv() {
            events.push(ev);
        }
        assert!(events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ExternalSessionId(id) if id == "claude_sess_xyz")));
        assert!(events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ThinkingDelta(t) if t == "Planning edit")));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::ToolStarted {
                tool_name,
                activity_kind: ActivityKind::Editing,
                ..
            } if tool_name == "Edit"
        )));
        assert!(events
            .iter()
            .any(|e| matches!(e, HarnessEvent::SubagentSpawned(sub) if sub.role == "Explore")));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::SubagentFinished {
                status: SessionState::Completed,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            HarnessEvent::AssistantMessage(msg) if msg == "Completed edit cleanly"
        )));

        // Ephemeral mcp.json was cleaned up
        assert_eq!(std::fs::read_dir(&mcp_dir)?.count(), 0);

        // Turn 2: pass external_session_id -> verify --resume flag passed
        let mut req2 = TurnRequest::new(principal.clone(), "cli:claude", &workspace, "Continue");
        req2.external_session_id = out1.external_session_id;
        let (tx2, _rx2) = mpsc::channel(16);
        let _out2 = runner.run_turn(req2, tx2, CancellationToken::new()).await?;

        let logged = std::fs::read_to_string(&argv_log)?;
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("--output-format stream-json"));
        assert!(lines[0].contains("--mcp-config"));
        assert!(lines[0].contains("--append-system-prompt"));
        assert!(!lines[0].contains("--resume"));
        assert!(lines[1].contains("--resume claude_sess_xyz"));

        // Turn 3: mid-run cancellation kills sleeping child quickly
        let mut req3 = TurnRequest::new(principal, "cli:claude", &workspace, "Hang");
        req3.extra_env
            .insert("FAKE_CLAUDE_SLEEP".to_owned(), "1".to_owned());
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            cancel_trigger.cancel();
        });

        let (tx3, _rx3) = mpsc::channel(16);
        let cancel_res = tokio::time::timeout(
            Duration::from_millis(500),
            runner.run_turn(req3, tx3, cancel),
        )
        .await?;
        assert!(matches!(cancel_res, Err(HarnessError::Cancelled)));

        Ok(())
    }

    #[test]
    fn codex_and_agy_cli_parsers_normalize_events() -> Result<()> {
        let req = TurnRequest::new(
            test_principal(SessionKind::Automation),
            "cli:codex",
            ".",
            "Run tests",
        );

        let mut codex_state = CliParseState::default();
        let ev1 = cli_runner::codex::parse_ndjson_line(
            r#"{"type":"thread.started","thread_id":"th_123"}"#,
            &mut codex_state,
        )?;
        let ev2 = cli_runner::codex::parse_ndjson_line(
            r#"{"type":"item.started","item":{"id":"i1","type":"command_execution","command":"cargo test"}}"#,
            &mut codex_state,
        )?;
        let ev3 = cli_runner::codex::parse_ndjson_line(
            r#"{"type":"item.completed","item":{"id":"i1","type":"command_execution","exit_code":0}}"#,
            &mut codex_state,
        )?;
        let ev4 = cli_runner::codex::parse_ndjson_line(
            r#"{"type":"item.completed","item":{"id":"i2","type":"agent_message","text":"All green"}}"#,
            &mut codex_state,
        )?;
        assert_eq!(
            ev1,
            vec![HarnessEvent::ExternalSessionId("th_123".to_owned())]
        );
        assert!(matches!(
            ev2.first(),
            Some(HarnessEvent::ToolStarted {
                activity_kind: ActivityKind::Testing,
                ..
            })
        ));
        assert!(matches!(
            ev3.first(),
            Some(HarnessEvent::ToolFinished {
                is_error: false,
                ..
            })
        ));
        assert_eq!(
            ev4,
            vec![HarnessEvent::AssistantMessage("All green".to_owned())]
        );

        // Real `agy --output-format stream-json` lines (captured from agy, trimmed).
        let mut agy_state = CliParseState::default();
        let agy_lines = [
            r#"{"event":"init","conversation_id":"conv_789","init":{"cwd":"/w","permission_mode":"request-review"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv_789","step_index":0,"state":"DONE","step_type":"user_input"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv_789","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.txt"}}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv_789","step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/a.txt"},"output":"1 lines, 6 bytes"}}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv_789","step_index":3,"state":"ACTIVE","step_type":"agent_response","text_delta":"hel"}}"#,
            r#"{"event":"step_update","step_update":{"conversation_id":"conv_789","step_index":3,"state":"DONE","step_type":"agent_response","text_delta":"lo"}}"#,
            r#"{"event":"result","result":{"conversation_id":"conv_789","status":"SUCCESS","response":"hello","num_turns":1}}"#,
        ];
        let mut agy_events = Vec::new();
        for line in agy_lines {
            agy_events.extend(cli_runner::agy::parse_ndjson_line(line, &mut agy_state)?);
        }
        assert_eq!(
            agy_events,
            vec![
                HarnessEvent::ExternalSessionId("conv_789".to_owned()),
                HarnessEvent::ToolStarted {
                    call_id: "agy_step_2".to_owned(),
                    tool_name: "read_file".to_owned(),
                    activity_kind: ActivityKind::Reading,
                    summary: "read_file".to_owned(),
                    detail: Some("/w/a.txt".to_owned()),
                },
                HarnessEvent::ToolFinished {
                    call_id: "agy_step_2".to_owned(),
                    tool_name: "read_file".to_owned(),
                    is_error: false,
                    output: Some("1 lines, 6 bytes".to_owned()),
                },
                HarnessEvent::AssistantMessage("hel".to_owned()),
                HarnessEvent::AssistantMessage("lo".to_owned()),
            ]
        );
        assert_eq!(agy_state.final_message.as_deref(), Some("hello"));
        assert!(agy_state.result_error.is_none());

        // Non-streamed response is emitted once from the result; failures surface as errors.
        let mut agy_state = CliParseState::default();
        let gev = cli_runner::agy::parse_ndjson_line(
            r#"{"event":"result","result":{"status":"SUCCESS","response":"Done via agy"}}"#,
            &mut agy_state,
        )?;
        assert_eq!(
            gev,
            vec![HarnessEvent::AssistantMessage("Done via agy".to_owned())]
        );
        let mut agy_state = CliParseState::default();
        cli_runner::agy::parse_ndjson_line(
            r#"{"event":"result","result":{"status":"ERROR","error":"quota exhausted"}}"#,
            &mut agy_state,
        )?;
        assert_eq!(agy_state.result_error.as_deref(), Some("quota exhausted"));

        let mut resume_req = req.clone();
        resume_req.external_session_id = Some("conv_789".to_owned());
        let agy_args =
            cli_runner::agy::build_agy_args(&resume_req, std::path::Path::new("/tmp/m.json"));
        assert!(agy_args
            .windows(2)
            .any(|w| w == ["--output-format", "stream-json"]));
        assert!(agy_args
            .windows(2)
            .any(|w| w == ["--conversation", "conv_789"]));

        let mcp_json = build_mcp_config_json(
            std::path::Path::new("/usr/local/bin/bot-swarm"),
            Some(std::path::Path::new("/tmp/mcp.sock")),
            Some("tok_abc"),
        );
        assert_eq!(
            mcp_json["mcpServers"]["bot-swarm"]["args"],
            json!(["internal-mcp-stdio"])
        );
        assert_eq!(
            mcp_json["mcpServers"]["bot-swarm"]["env"]["BS_MCP_TOKEN"],
            "tok_abc"
        );
        let _ = cli_runner::codex::build_codex_args(&req, std::path::Path::new("/tmp/m.json"));
        Ok(())
    }

    #[test]
    fn classifies_wait_tools_and_formats_mcp_and_shell_summaries() {
        assert_eq!(
            activity_kind_for_tool("Bash", Some(&json!({ "command": "sleep 420" }))),
            ActivityKind::Waiting
        );
        assert_eq!(
            activity_kind_for_tool("exec", Some(&json!({ "command": "wait $PID" }))),
            ActivityKind::Waiting
        );
        assert_eq!(
            activity_kind_for_tool(
                "mcp__bot-swarm__mcp_call",
                Some(&json!({ "server": "higgsfield", "action": "sandbox_exec" }))
            ),
            ActivityKind::Waiting
        );
        assert_eq!(
            activity_kind_for_tool("mcp__bot-swarm__context_write_project_note", None),
            ActivityKind::Editing
        );
        assert_eq!(
            activity_kind_for_tool("mcp__bot-swarm__context_read", None),
            ActivityKind::Reading
        );
        assert_eq!(
            activity_kind_for_tool("mcp__bot-swarm__access_request", None),
            ActivityKind::WaitingHuman
        );
        assert_eq!(
            activity_kind_for_tool("mcp__bot-swarm__browser_request_takeover", None),
            ActivityKind::WaitingHuman
        );
        assert_eq!(
            summarize_tool_call(
                "mcp__bot-swarm__mcp_call",
                Some(&json!({ "server": "higgsfield", "action": "sandbox_exec" }))
            ),
            "higgsfield:sandbox_exec"
        );
        assert_eq!(
            summarize_tool_call("Bash", Some(&json!({ "command": "sleep 420" }))),
            "Bash(sleep 420)"
        );
        assert_eq!(
            summarize_tool_call(
                "mcp__bot-swarm__context_write_project_note",
                Some(&json!({ "relative_path": "art/crash-site-style-test.md" }))
            ),
            "context.write_project_note(art/crash-site-style-test.md)"
        );
    }

    #[test]
    fn formats_full_tool_call_detail_and_output_without_truncating_normal_commands() {
        let long_cmd = "export TMPPREFIX=$TMPDIR/zsh; cd /Users/ant/work/super-game; mkdir -p $TMPDIR/scene && sed -n '/\\[display\\]/,/^\\[[a-ce-z]/p' project.godot";
        assert_eq!(
            format_tool_call_detail(Some(&json!({ "command": long_cmd }))),
            Some(long_cmd.to_owned())
        );

        let mcp_args = json!({
            "server": "higgsfield",
            "action": "media_upload",
            "arguments": { "path": "/tmp/render.png" }
        });
        let detail = format_tool_call_detail(Some(&mcp_args)).expect("detail present");
        assert!(detail.contains("server: higgsfield"));
        assert!(detail.contains("action: media_upload"));
        assert!(detail.contains("\"/tmp/render.png\""));

        let blocks = json!([
            { "type": "text", "text": "line 1" },
            { "type": "text", "text": "line 2" }
        ]);
        assert_eq!(
            extract_tool_result_text(Some(&blocks)),
            Some("line 1\nline 2".to_owned())
        );
        assert_eq!(format_tool_call_detail(Some(&json!({}))), None);
        assert_eq!(format_tool_call_output("   \n"), None);
    }
}
