//! Agent runner traits, recursive subagent manager, native LLM API loop, and external CLI adapters (`T3.5`, `T3.6`, `T3.7`).

pub mod api_runner;
pub mod cli_runner;
pub mod error;
pub mod runner;
pub mod subagents;

pub use api_runner::builtin_tools::{
    builtin_tool_definitions, execute_builtin_tool, is_builtin_tool, resolve_contained_path,
    BuiltinToolContext, SecretScrubberAdapter, BUILTIN_EXEC, BUILTIN_FS_EDIT, BUILTIN_FS_READ,
    BUILTIN_GLOB, BUILTIN_GREP,
};
pub use api_runner::{parse_api_harness_spec, ApiAgentRunner, ApiProviderKind};
pub use cli_runner::{
    build_mcp_config_json, parse_cli_harness_spec, CliHarnessConfig, CliHarnessKind,
    CliHarnessRunner, CliParseState,
};
pub use error::{HarnessError, Result};
pub use runner::{
    activity_kind_for_tool, AgentRunner, BoxFuture, ChatMessage, ChatRole, HarnessCancelToken,
    HarnessEvent, TurnOutcome, TurnRequest,
};
pub use subagents::{
    SpawnedSubagent, SubagentExecutor, SubagentManager, SubagentSnapshot,
    DEFAULT_MAX_SUBAGENT_DEPTH,
};

#[cfg(test)]
mod tests {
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
        ResolvedHttpRequest, SecretLeaseManager, SecretScrubber, SecretSinkPolicy, SecretStore,
        VaultError, VaultHttpClient,
    };
    use http::StatusCode;
    use serde_json::{json, Value};
    use std::collections::VecDeque;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    struct AllowAllPolicy;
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

    fn test_principal(kind: SessionKind) -> McpSessionPrincipal {
        McpSessionPrincipal {
            node_id: NodeId::new("node_test"),
            project_id: Some(ProjectId::new("proj_test")),
            bot_id: Some(BotId::new("bot_main")),
            session_id: SessionId::new_ulid(),
            session_kind: kind,
            trigger_provenance: TriggerProvenance::UserInteractive,
            subagent_id: None,
        }
    }

    #[derive(Default)]
    struct MockMcpBackend {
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
            _cancel: HarnessCancelToken,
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
            mut cancel: HarnessCancelToken,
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
        let root_cancel = HarnessCancelToken::new();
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
        let hang_root = HarnessCancelToken::new();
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
        let outcome = runner.run_turn(req, tx, HarnessCancelToken::new()).await?;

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
            .run_turn(req_openai, tx, HarnessCancelToken::new())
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
            .run_turn(req_gemini, tx2, HarnessCancelToken::new())
            .await?;
        assert_eq!(out_gemini.final_message, "Read hello world via Gemini");
        assert_eq!(
            gemini_transport.calls()[0].url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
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
            mcp_config_dir: mcp_dir.clone(),
            agy_home: None,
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
        let out1 = runner
            .run_turn(req1, tx1, HarnessCancelToken::new())
            .await?;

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
        let _out2 = runner
            .run_turn(req2, tx2, HarnessCancelToken::new())
            .await?;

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
        let cancel = HarnessCancelToken::new();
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
                },
                HarnessEvent::ToolFinished {
                    call_id: "agy_step_2".to_owned(),
                    tool_name: "read_file".to_owned(),
                    is_error: false,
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
}
