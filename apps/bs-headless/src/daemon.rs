//! Core runtime orchestration for the UI-less `bot-swarm-daemon` (`T8.2`, `T8.3`, `T8.6`).

use crate::admin::{bind_admin_uds_listener, handle_admin_stream};
use anyhow::{Context, Result};
use bs_core::{
    parse_mentions, AllowAllV1PolicyGate, ApprovalGate, BoxFuture, CancellationToken,
    SessionScheduler, SystemClock, TriggerScheduler, WorldHub,
};
use bs_federation::{
    accept_mtls_tcp, compute_change_request_payload_sha256, CausalSyncEngine, DeviceIdentity,
    PairedPeersRegistry, PairedPeersStore, PairingTicket, PairingTicketStore, PeerConnection,
    PeerHello, PeerRole, PeerRpcMessage, SignedApprovalVerifier, WsPeerConnection,
};
use bs_plugins::{find_workflow_in_dirs, register_workflows_catalog, ExtensionRegistry, OverlayResolver};
use bs_proto::{
    ActivityKind, BotId, FlowEdge, FlowKind, NodeId, PolicyGate, ProjectId,
    RemoteCatalogDescriptor, RemoteCatalogItem, RemoteCatalogWithItems, RemoteNodeStatus,
    RemotePendingApprovalsBundle, RemotePendingChangeRequest, RemoteSessionControlAction,
    SessionId, SessionKind, SessionState, VaultLockState, WorkflowRunId, WorldSession,
};
use bs_runtime::{
    AgentRuntime, ApiHarnessDeps, RuntimeConfig, RuntimeDeps, SandboxChoice, ScrubberProvider,
};
use bs_sandbox::WorktreeManager;
use bs_storage::{
    AppPaths, ChangeRequestStatus, GroupMessageRecord, NewSessionEvent, SessionRecord, StorageDb,
};
use bs_vault::{
    EncryptedFileVault, ReqwestTransport, SecretLeaseManager, SecretScrubber, SecretStore,
    VaultHttpClient,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use ulid::Ulid;

/// Summary status returned by `bot-swarm-daemon status` and local admin IPC.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeStatusReport {
    pub node_id: NodeId,
    pub vault_state: VaultLockState,
    pub paired_peer_count: usize,
    pub active_session_count: usize,
    pub paused: bool,
    pub daemon_running: bool,
}

/// Builds the production agent runtime for a headless node: CLI harnesses in the kernel
/// sandbox (Landlock / nono, fail closed if absent), API harnesses with vault-backed key leases,
/// and the Core MCP server at `~/.bot-swarm/run/mcp.sock`.
fn build_headless_agent_runtime(
    paths: &AppPaths,
    node_id: &NodeId,
    db: &StorageDb,
    world_hub: &Arc<WorldHub>,
    policy_gate: &Arc<dyn PolicyGate>,
    vault: &Arc<EncryptedFileVault>,
) -> AgentRuntime {
    let scrub_vault = Arc::clone(vault);
    let scrubber: ScrubberProvider = Arc::new(move || {
        // Rebuilt per turn so newly unlocked/added secrets are scrubbed; empty while locked.
        Arc::new(
            SecretScrubber::from_store(scrub_vault.as_ref())
                .unwrap_or_else(|_| SecretScrubber::empty()),
        )
    });
    let api = ReqwestTransport::new().ok().map(|transport| {
        let store: Arc<dyn SecretStore> = Arc::clone(vault) as Arc<dyn SecretStore>;
        let leases = Arc::new(SecretLeaseManager::new(store));
        ApiHarnessDeps {
            http_client: Arc::new(VaultHttpClient::new(
                Arc::clone(&leases),
                scrubber(),
                Arc::new(transport),
            )),
            leases,
        }
    });
    AgentRuntime::new(
        RuntimeConfig::for_app_paths(paths),
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(world_hub),
            policy_gate: Arc::clone(policy_gate),
            scrubber,
            sandbox: SandboxChoice::AutoDetect,
            api,
            runner_override: None,
        },
    )
}

/// Complete in-process runtime for a headless Bot Swarm node.
pub struct HeadlessNodeRuntime {
    paths: AppPaths,
    db: StorageDb,
    identity: DeviceIdentity,
    vault: Arc<EncryptedFileVault>,
    world_hub: Arc<WorldHub>,
    approval_gate: Arc<ApprovalGate>,
    approval_verifier: Arc<SignedApprovalVerifier>,
    peers_store: PairedPeersStore,
    peers_registry: Arc<PairedPeersRegistry>,
    ticket_store: Arc<PairingTicketStore>,
    causal_sync: Arc<CausalSyncEngine>,
    session_scheduler: Arc<SessionScheduler>,
    trigger_scheduler: Arc<TriggerScheduler>,
    extension_registry: Arc<ExtensionRegistry>,
    paused: Arc<AtomicBool>,
    shutdown: CancellationToken,
}

impl std::fmt::Debug for HeadlessNodeRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessNodeRuntime")
            .field("home_dir", &self.paths.home_dir())
            .field("node_id", self.identity.peer_id())
            .field("paused", &self.paused.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl HeadlessNodeRuntime {
    /// Boots the headless runtime at `home_dir`, consulting `CREDENTIALS_DIRECTORY` if set.
    pub async fn boot(home_dir: impl Into<PathBuf>) -> Result<Self> {
        let env_cred_dir = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
        Self::boot_with_systemd_cred_dir(home_dir, env_cred_dir.as_deref()).await
    }

    /// Boots the headless runtime at `home_dir` with an explicit optional `systemd-creds` directory.
    pub async fn boot_with_systemd_cred_dir(
        home_dir: impl Into<PathBuf>,
        systemd_cred_dir: Option<&Path>,
    ) -> Result<Self> {
        let paths = AppPaths::new(home_dir);
        paths
            .ensure_base_dirs()
            .await
            .context("failed to initialize bot-swarm directories")?;

        let db = StorageDb::open_and_migrate(paths.state_db_path())
            .await
            .context("failed to open and migrate state.db")?;

        let node_json = paths.node_json_path();
        let identity = if node_json.exists() {
            DeviceIdentity::load_from_file(&node_json)
                .with_context(|| format!("failed to load {}", node_json.display()))?
        } else {
            let generated = DeviceIdentity::generate(NodeId::new_ulid(), PeerRole::PeerNode)
                .context("failed to generate node DeviceIdentity")?;
            generated
                .save_to_0600_file(&node_json)
                .with_context(|| format!("failed to persist {}", node_json.display()))?;
            generated
        };

        let node_id = identity.peer_id().clone();
        let vault = Arc::new(
            EncryptedFileVault::open_with_systemd_cred_dir(paths.vault_dir(), systemd_cred_dir)
                .context("failed to open EncryptedFileVault")?,
        );

        let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        world_hub
            .hydrate_from_storage(&db)
            .await
            .context("failed to hydrate WorldHub from storage")?;

        let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let agent_runtime =
            build_headless_agent_runtime(&paths, &node_id, &db, &world_hub, &policy_gate, &vault);
        let session_scheduler = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&policy_gate),
            agent_runtime.executor(),
            Arc::new(WorktreeManager::new()),
        ));
        // Binds the Core MCP socket and requeues/fails sessions interrupted by the last stop.
        agent_runtime
            .start(&session_scheduler, None, None)
            .await
            .context("failed to start agent runtime")?;

        let paused = Arc::new(AtomicBool::new(false));
        let trigger_scheduler = Arc::new(TriggerScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&session_scheduler),
            Arc::clone(&policy_gate),
            Arc::new(SystemClock::new()),
            Arc::clone(&paused),
        ));

        let overlay = OverlayResolver::from_app_paths(&paths);
        let approval_gate = Arc::new(ApprovalGate::new(
            db.clone(),
            Arc::clone(&world_hub),
            overlay,
        ));
        agent_runtime.attach_approval_gate(Arc::clone(&approval_gate));
        let approval_verifier = Arc::new(SignedApprovalVerifier::new(node_id.clone(), db.clone()));
        approval_verifier
            .ensure_table()
            .await
            .context("failed to initialize consumed_signed_approvals table")?;

        let peers_store = PairedPeersStore::new(db.clone());
        peers_store
            .ensure_table()
            .await
            .context("failed to initialize paired_peers table")?;
        let peers_registry = Arc::new(
            PairedPeersRegistry::load_from_store(peers_store.clone())
                .await
                .context("failed to load paired_peers registry")?,
        );
        let ticket_store = Arc::new(PairingTicketStore::new());
        let causal_sync = Arc::new(CausalSyncEngine::new(node_id, db.clone()));

        let workflows_dir = paths.home_dir().join("workflows");
        tokio::fs::create_dir_all(&workflows_dir)
            .await
            .context("failed to initialize workflows directory")?;
        let extension_registry = Arc::new(ExtensionRegistry::new());
        register_workflows_catalog(&extension_registry, vec![workflows_dir])
            .context("failed to register built-in workflows catalog")?;

        Ok(Self {
            paths,
            db,
            identity,
            vault,
            world_hub,
            approval_gate,
            approval_verifier,
            peers_store,
            peers_registry,
            ticket_store,
            causal_sync,
            session_scheduler,
            trigger_scheduler,
            extension_registry,
            paused,
            shutdown: CancellationToken::new(),
        })
    }

    /// Returns the resolved [`AppPaths`] for this runtime.
    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// Returns the central [`StorageDb`] handle.
    pub fn db(&self) -> &StorageDb {
        &self.db
    }

    /// Returns the node's cryptographic [`DeviceIdentity`].
    pub fn identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    /// Returns the encrypted disk vault handle.
    pub fn vault(&self) -> &Arc<EncryptedFileVault> {
        &self.vault
    }

    /// Returns the live [`WorldHub`].
    pub fn world_hub(&self) -> &Arc<WorldHub> {
        &self.world_hub
    }

    /// Returns the deterministic [`ApprovalGate`].
    pub fn approval_gate(&self) -> &Arc<ApprovalGate> {
        &self.approval_gate
    }

    /// Returns the [`SignedApprovalVerifier`].
    pub fn approval_verifier(&self) -> &Arc<SignedApprovalVerifier> {
        &self.approval_verifier
    }

    /// Returns the [`PairedPeersStore`].
    pub fn peers_store(&self) -> &PairedPeersStore {
        &self.peers_store
    }

    /// Returns the cached [`PairedPeersRegistry`].
    pub fn peers_registry(&self) -> &Arc<PairedPeersRegistry> {
        &self.peers_registry
    }

    /// Returns the single-use [`PairingTicketStore`].
    pub fn ticket_store(&self) -> &Arc<PairingTicketStore> {
        &self.ticket_store
    }

    /// Returns the [`CausalSyncEngine`].
    pub fn causal_sync(&self) -> &Arc<CausalSyncEngine> {
        &self.causal_sync
    }

    /// Returns the [`SessionScheduler`].
    pub fn session_scheduler(&self) -> &Arc<SessionScheduler> {
        &self.session_scheduler
    }

    /// Returns the [`TriggerScheduler`].
    pub fn trigger_scheduler(&self) -> &Arc<TriggerScheduler> {
        &self.trigger_scheduler
    }

    /// Returns the dynamic plugin/workflow [`ExtensionRegistry`].
    pub fn extension_registry(&self) -> &Arc<ExtensionRegistry> {
        &self.extension_registry
    }

    /// Returns the runtime [`CancellationToken`] controlling graceful shutdown.
    pub fn shutdown_token(&self) -> &CancellationToken {
        &self.shutdown
    }

    /// Toggles the global *Pause All Bots & Triggers* flag (`FR-U14`).
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        self.trigger_scheduler.set_paused(paused);
    }

    /// Returns `true` if triggers and bots are globally paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Issues and registers a 5-minute single-use [`PairingTicket`].
    pub fn issue_pairing_ticket(&self, host: &str, port: u16) -> PairingTicket {
        self.ticket_store
            .issue(host, port, &self.identity, current_unix_ms())
    }

    /// Collects a point-in-time [`NodeStatusReport`] for CLI and admin IPC callers.
    pub async fn status_report(&self) -> Result<NodeStatusReport> {
        let vault_state = self
            .vault
            .lock_state()
            .context("failed to read vault lock state")?;
        let paired_peer_count = self
            .peers_store
            .list_peers()
            .await
            .context("failed to list paired_peers")?
            .len();
        let active_session_count = self
            .world_hub
            .snapshot()
            .sessions
            .iter()
            .filter(|s| {
                matches!(
                    s.state,
                    SessionState::Queued
                        | SessionState::Thinking
                        | SessionState::Acting
                        | SessionState::WaitingInput
                )
            })
            .count();
        Ok(NodeStatusReport {
            node_id: self.identity.peer_id().clone(),
            vault_state,
            paired_peer_count,
            active_session_count,
            paused: self.is_paused(),
            daemon_running: true,
        })
    }

    /// Dispatches a single authenticated [`PeerRpcMessage`] from a paired peer.
    pub async fn handle_peer_rpc_message(
        &self,
        msg: PeerRpcMessage,
        now_ms: i64,
    ) -> Result<Option<PeerRpcMessage>> {
        match msg {
            PeerRpcMessage::VaultUnsealReq { passphrase } => {
                let res = self.vault.unseal(&passphrase);
                let lock_state = self
                    .vault
                    .lock_state()
                    .unwrap_or(VaultLockState::Locked);
                match res {
                    Ok(()) => {
                        info!(node_id = %self.identity.peer_id(), "remote unseal succeeded");
                        Ok(Some(PeerRpcMessage::VaultUnsealResp {
                            ok: true,
                            lock_state,
                            error: None,
                        }))
                    }
                    Err(err) => {
                        warn!(node_id = %self.identity.peer_id(), error = %err, "remote unseal rejected");
                        Ok(Some(PeerRpcMessage::VaultUnsealResp {
                            ok: false,
                            lock_state,
                            error: Some(err.to_string()),
                        }))
                    }
                }
            }
            PeerRpcMessage::SignedApprovalSubmit(envelope) => {
                let req_id = envelope.req_id.clone();
                match self
                    .approval_verifier
                    .verify_and_apply_change_request(&envelope, &self.approval_gate, now_ms)
                    .await
                {
                    Ok(resolution) => {
                        info!(
                            req_id = %resolution.req_id,
                            approved = resolution.approved,
                            "applied remote signed approval"
                        );
                        Ok(Some(PeerRpcMessage::SignedApprovalResp {
                            req_id: resolution.req_id,
                            accepted: true,
                            error: None,
                        }))
                    }
                    Err(err) => {
                        warn!(req_id = %req_id, error = %err, "rejected remote signed approval");
                        Ok(Some(PeerRpcMessage::SignedApprovalResp {
                            req_id,
                            accepted: false,
                            error: Some(err.to_string()),
                        }))
                    }
                }
            }
            PeerRpcMessage::WorldSubscribe { .. } => {
                let snapshot = self.world_hub.snapshot();
                Ok(Some(PeerRpcMessage::WorldSnapshot {
                    node_id: self.identity.peer_id().clone(),
                    snapshot,
                }))
            }
            PeerRpcMessage::SyncGroupMessagesReq {
                channel_id,
                since_hlc,
                limit,
                ..
            } => {
                let resp = self
                    .causal_sync
                    .handle_sync_request(&channel_id, since_hlc.as_ref(), limit)
                    .await?;
                Ok(Some(resp))
            }
            PeerRpcMessage::ShareContextSnippet(handoff) => {
                let ack = self
                    .causal_sync
                    .handle_share_context_snippet(handoff, now_ms.max(0) as u64)
                    .await?;
                Ok(Some(ack))
            }
            PeerRpcMessage::NodeStatusReq => {
                let report = self.status_report().await?;
                let pending_approval_count = self
                    .db
                    .packages()
                    .list_change_requests(Some(ChangeRequestStatus::Pending))
                    .await?
                    .len();
                Ok(Some(PeerRpcMessage::NodeStatusResp(RemoteNodeStatus {
                    node_id: report.node_id,
                    vault_state: report.vault_state,
                    active_session_count: report.active_session_count,
                    paused: report.paused,
                    pending_approval_count,
                })))
            }
            PeerRpcMessage::NodeSetPausedReq { paused } => {
                self.set_paused(paused);
                Ok(Some(PeerRpcMessage::NodeSetPausedResp { paused }))
            }
            PeerRpcMessage::PendingApprovalsReq => {
                let pending_reqs = self
                    .db
                    .packages()
                    .list_change_requests(Some(ChangeRequestStatus::Pending))
                    .await?;
                let mut change_requests = Vec::with_capacity(pending_reqs.len());
                for req in pending_reqs {
                    let payload_sha256 = compute_change_request_payload_sha256(&req)?;
                    change_requests.push(RemotePendingChangeRequest {
                        req_id: req.req_id,
                        target_package_id: req.target_package_id,
                        rationale: req.rationale,
                        diff_text: req.diff_text,
                        permission_delta: req.permission_delta,
                        payload_sha256,
                        created_at_ms: req.created_at_ms,
                    });
                }
                Ok(Some(PeerRpcMessage::PendingApprovalsResp(
                    RemotePendingApprovalsBundle {
                        node_id: self.identity.peer_id().clone(),
                        change_requests,
                        untrusted_configs: Vec::new(),
                        askpass_prompts: Vec::new(),
                    },
                )))
            }
            PeerRpcMessage::SendChatReq {
                channel_id,
                project_id,
                bot_id,
                body,
                mentions,
            } => {
                let msg_id = format!("msg_{}", Ulid::new().to_string().to_lowercase());
                let now_u64 = now_ms.max(0) as u64;
                let hlc = self.causal_sync.tick_hlc(now_u64);
                let resolved_mentions = if mentions.is_empty() {
                    parse_mentions(&body)
                } else {
                    mentions
                };
                let record = GroupMessageRecord {
                    msg_id: msg_id.clone(),
                    channel_id: channel_id.clone(),
                    project_id,
                    hlc: hlc.clone(),
                    origin_node_id: self.identity.peer_id().clone(),
                    sender_kind: "user".to_owned(),
                    sender_id: "mobile_admin".to_owned(),
                    body: body.clone(),
                    mentions: resolved_mentions,
                    reply_to_msg_id: None,
                    created_at_ms: now_ms,
                };
                self.db
                    .group_chat()
                    .insert_group_message_idempotent(&record)
                    .await?;

                let to_id = bot_id
                    .as_ref()
                    .map(|b| b.as_str().to_owned())
                    .unwrap_or(channel_id);
                self.world_hub.emit_flow(FlowEdge {
                    id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                    timestamp_ms: now_u64,
                    from_id: self.identity.peer_id().as_str().to_owned(),
                    to_id,
                    kind: FlowKind::GroupMessage,
                    summary: body.chars().take(120).collect(),
                });

                Ok(Some(PeerRpcMessage::SendChatResp { msg_id, hlc }))
            }
            PeerRpcMessage::SpinOffTaskReq {
                project_id,
                bot_id,
                origin_session_id,
                title,
                prompt,
                use_worktree,
            } => {
                let session_id = SessionId::new_ulid();
                let now_u64 = now_ms.max(0) as u64;
                let worktree_branch = if use_worktree {
                    Some(format!("task/{}", session_id.as_str()))
                } else {
                    None
                };

                self.db
                    .sessions()
                    .upsert_session(&SessionRecord {
                        session_id: session_id.clone(),
                        project_id: project_id.clone(),
                        bot_id: Some(bot_id.clone()),
                        kind: SessionKind::Task,
                        channel_key: None,
                        origin_session_id: origin_session_id.clone(),
                        title: title.clone(),
                        state: SessionState::Acting,
                        worktree_path: None,
                        worktree_branch: worktree_branch.clone(),
                        trigger_provenance: None,
                        created_at_ms: now_ms,
                        updated_at_ms: now_ms,
                    })
                    .await?;

                if !prompt.trim().is_empty() {
                    self.db
                        .sessions()
                        .append_session_event(&NewSessionEvent {
                            session_id: session_id.clone(),
                            seq: Some(1),
                            role: "user".to_owned(),
                            payload: serde_json::json!({ "prompt": prompt }),
                            created_at_ms: now_ms,
                        })
                        .await?;
                }

                self.world_hub.upsert_session(WorldSession {
                    id: session_id.clone(),
                    kind: SessionKind::Task,
                    node_id: self.identity.peer_id().clone(),
                    project_id,
                    bot_id: Some(bot_id.clone()),
                    origin_session_id,
                    title: title.clone(),
                    state: SessionState::Acting,
                    activity: ActivityKind::Thinking,
                    worktree_branch,
                    progress: Some(0.0),
                    complexity: None,
                    dag_steps: Vec::new(),
                    created_at_ms: now_u64,
                    updated_at_ms: now_u64,
                });

                self.world_hub.emit_flow(FlowEdge {
                    id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                    timestamp_ms: now_u64,
                    from_id: self.identity.peer_id().as_str().to_owned(),
                    to_id: bot_id.as_str().to_owned(),
                    kind: FlowKind::TaskSpawned,
                    summary: title,
                });

                Ok(Some(PeerRpcMessage::SpinOffTaskResp { session_id }))
            }
            PeerRpcMessage::SessionControlReq { session_id, action } => {
                let now_u64 = now_ms.max(0) as u64;
                let existing = self
                    .world_hub
                    .snapshot()
                    .sessions
                    .into_iter()
                    .find(|s| s.id == session_id);
                let Some(mut sess) = existing else {
                    return Ok(Some(PeerRpcMessage::SessionControlResp {
                        session_id,
                        ok: false,
                        detail: Some("session not found".to_owned()),
                    }));
                };

                let detail = match action {
                    RemoteSessionControlAction::Cancel => {
                        sess.state = SessionState::Cancelled;
                        sess.activity = ActivityKind::Idle;
                        sess.updated_at_ms = now_u64;
                        self.world_hub.upsert_session(sess);
                        let _ = self
                            .db
                            .sessions()
                            .update_session_state(&session_id, SessionState::Cancelled, now_ms)
                            .await;
                        Some("Session cancelled".to_owned())
                    }
                    RemoteSessionControlAction::Steer { message } => {
                        sess.updated_at_ms = now_u64;
                        self.world_hub.upsert_session(sess);
                        self.world_hub.emit_flow(FlowEdge {
                            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                            timestamp_ms: now_u64,
                            from_id: self.identity.peer_id().as_str().to_owned(),
                            to_id: session_id.as_str().to_owned(),
                            kind: FlowKind::TaskCallback,
                            summary: format!("Steer: {message}"),
                        });
                        Some(format!("Steered: {message}"))
                    }
                    RemoteSessionControlAction::MergeWorktree => {
                        sess.worktree_branch = None;
                        sess.state = SessionState::Completed;
                        sess.activity = ActivityKind::Idle;
                        sess.progress = Some(1.0);
                        sess.updated_at_ms = now_u64;
                        self.world_hub.upsert_session(sess);
                        let _ = self
                            .db
                            .sessions()
                            .update_session_state(&session_id, SessionState::Completed, now_ms)
                            .await;
                        self.world_hub.emit_flow(FlowEdge {
                            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                            timestamp_ms: now_u64,
                            from_id: session_id.as_str().to_owned(),
                            to_id: self.identity.peer_id().as_str().to_owned(),
                            kind: FlowKind::TaskCallback,
                            summary: "Merged worktree branch".to_owned(),
                        });
                        Some("Merged worktree branch".to_owned())
                    }
                };

                Ok(Some(PeerRpcMessage::SessionControlResp {
                    session_id,
                    ok: true,
                    detail,
                }))
            }
            PeerRpcMessage::CatalogListReq { .. } => {
                let descriptors = self
                    .extension_registry
                    .list_catalogs()
                    .map_err(|err| anyhow::anyhow!("failed to list catalogs: {err}"))?;
                let mut catalogs = Vec::with_capacity(descriptors.len());
                for desc in descriptors {
                    let items = self
                        .extension_registry
                        .list_catalog_items(&desc.catalog_id)
                        .await
                        .map_err(|err| {
                            anyhow::anyhow!(
                                "failed to list items for catalog `{}`: {err}",
                                desc.catalog_id
                            )
                        })?;
                    let remote_desc: RemoteCatalogDescriptor =
                        serde_json::from_value(serde_json::to_value(&desc)?)?;
                    let remote_items: Vec<RemoteCatalogItem> =
                        serde_json::from_value(serde_json::to_value(&items)?)?;
                    catalogs.push(RemoteCatalogWithItems {
                        descriptor: remote_desc,
                        items: remote_items,
                    });
                }
                Ok(Some(PeerRpcMessage::CatalogListResp {
                    node_id: self.identity.peer_id().clone(),
                    catalogs,
                }))
            }
            PeerRpcMessage::CatalogLaunchReq {
                catalog_id,
                item_id,
                project_id,
                bot_id,
                params,
            } => {
                let now_u64 = now_ms.max(0) as u64;
                let (title, dag_steps) = if catalog_id == "workflows" {
                    let workflows_dir = self.paths.home_dir().join("workflows");
                    let spec = find_workflow_in_dirs(&[workflows_dir], &item_id)
                        .map_err(|err| anyhow::anyhow!("workflow `{item_id}` error: {err}"))?;
                    let steps = spec.to_dag_steps(&BTreeMap::new());
                    (format!("Workflow: {}", spec.name), steps)
                } else {
                    let items = self
                        .extension_registry
                        .list_catalog_items(&catalog_id)
                        .await
                        .map_err(|err| anyhow::anyhow!("catalog `{catalog_id}` error: {err}"))?;
                    let item = items
                        .into_iter()
                        .find(|i| i.id == item_id)
                        .with_context(|| {
                            format!("catalog item `{item_id}` not found in `{catalog_id}`")
                        })?;
                    (item.title, Vec::new())
                };

                let resolved_project_id = project_id.or_else(|| {
                    params
                        .get("project_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(ProjectId::new)
                });
                let resolved_bot_id = bot_id.or_else(|| {
                    params
                        .get("bot_id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(BotId::new)
                });
                let use_worktree = params
                    .get("isolate_worktree")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let session_id = SessionId::new_ulid();
                let workflow_run_id = Some(WorkflowRunId::new_ulid());
                let worktree_branch = if use_worktree {
                    Some(format!("task/{}", session_id.as_str()))
                } else {
                    None
                };

                self.db
                    .sessions()
                    .upsert_session(&SessionRecord {
                        session_id: session_id.clone(),
                        project_id: resolved_project_id.clone(),
                        bot_id: resolved_bot_id.clone(),
                        kind: SessionKind::Task,
                        channel_key: None,
                        origin_session_id: None,
                        title: title.clone(),
                        state: SessionState::Acting,
                        worktree_path: None,
                        worktree_branch: worktree_branch.clone(),
                        trigger_provenance: None,
                        created_at_ms: now_ms,
                        updated_at_ms: now_ms,
                    })
                    .await?;

                self.world_hub.upsert_session(WorldSession {
                    id: session_id.clone(),
                    kind: SessionKind::Task,
                    node_id: self.identity.peer_id().clone(),
                    project_id: resolved_project_id,
                    bot_id: resolved_bot_id.clone(),
                    origin_session_id: None,
                    title: title.clone(),
                    state: SessionState::Acting,
                    activity: ActivityKind::Thinking,
                    worktree_branch,
                    progress: Some(0.0),
                    complexity: None,
                    dag_steps,
                    created_at_ms: now_u64,
                    updated_at_ms: now_u64,
                });

                self.world_hub.emit_flow(FlowEdge {
                    id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                    timestamp_ms: now_u64,
                    from_id: self.identity.peer_id().as_str().to_owned(),
                    to_id: resolved_bot_id
                        .map(|b| b.into_inner())
                        .unwrap_or_else(|| session_id.as_str().to_owned()),
                    kind: FlowKind::TaskSpawned,
                    summary: title,
                });

                Ok(Some(PeerRpcMessage::CatalogLaunchResp {
                    session_id,
                    workflow_run_id,
                }))
            }
            PeerRpcMessage::ContextSearchReq {
                project_id,
                query,
                limit,
            } => {
                let base_dir = self
                    .world_hub
                    .snapshot()
                    .projects
                    .into_iter()
                    .find(|p| p.id == project_id)
                    .and_then(|p| p.anchor_path)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        self.paths
                            .home_dir()
                            .join("projects")
                            .join(project_id.as_str())
                    });
                let cap = limit.unwrap_or(20).min(200);
                let items =
                    tokio::task::spawn_blocking(move || search_project_files(&base_dir, &query, cap))
                        .await?;
                Ok(Some(PeerRpcMessage::ContextSearchResp { items }))
            }
            PeerRpcMessage::Hello { .. } => Ok(None),
            other => {
                debug!(msg = ?other, "ignoring non-request peer RPC message");
                Ok(None)
            }
        }
    }

    /// Serves an authenticated [`PeerConnection`] until EOF or runtime shutdown.
    ///
    /// Exchanges `Hello` (`wire_version = 1`), handles incoming RPC requests,
    /// and streams live `WorldDelta`s once subscribed.
    pub async fn serve_peer_connection<S>(&self, conn: &mut PeerConnection<S>) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        self.serve_peer_transport(conn).await
    }

    /// Serves an authenticated mTLS WebSocket [`WsPeerConnection`] until EOF or runtime shutdown.
    ///
    /// Exchanges `Hello` (`wire_version = 1`), handles incoming RPC requests,
    /// and streams live `WorldDelta`s once subscribed.
    pub async fn serve_peer_ws_connection<S>(&self, conn: &mut WsPeerConnection<S>) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        self.serve_peer_transport(conn).await
    }

    async fn serve_peer_transport<T: PeerRpcTransport>(&self, conn: &mut T) -> Result<()> {
        conn.negotiate_hello(self.identity.peer_id(), self.identity.role())
            .await?;

        let mut world_rx: Option<broadcast::Receiver<bs_proto::WorldDelta>> = None;

        loop {
            if let Some(ref mut rx) = world_rx {
                tokio::select! {
                    _ = self.shutdown.cancelled() => break,
                    incoming = conn.recv() => {
                        let Some(msg) = incoming? else {
                            break;
                        };
                        if matches!(msg, PeerRpcMessage::WorldSubscribe { .. }) {
                            let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                            *rx = sub_rx;
                            conn.send(&PeerRpcMessage::WorldSnapshot {
                                node_id: self.identity.peer_id().clone(),
                                snapshot,
                            }).await?;
                        } else if let Some(resp) = self.handle_peer_rpc_message(msg, current_unix_ms()).await? {
                            conn.send(&resp).await?;
                        }
                    }
                    delta_res = rx.recv() => {
                        match delta_res {
                            Ok(delta) => {
                                conn.send(&PeerRpcMessage::WorldDelta {
                                    node_id: self.identity.peer_id().clone(),
                                    delta,
                                }).await?;
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let snapshot = self.world_hub.snapshot();
                                conn.send(&PeerRpcMessage::WorldSnapshot {
                                    node_id: self.identity.peer_id().clone(),
                                    snapshot,
                                }).await?;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            } else {
                tokio::select! {
                    _ = self.shutdown.cancelled() => break,
                    incoming = conn.recv() => {
                        let Some(msg) = incoming? else {
                            break;
                        };
                        if matches!(msg, PeerRpcMessage::WorldSubscribe { .. }) {
                            let (snapshot, sub_rx) = self.world_hub.snapshot_and_subscribe();
                            world_rx = Some(sub_rx);
                            conn.send(&PeerRpcMessage::WorldSnapshot {
                                node_id: self.identity.peer_id().clone(),
                                snapshot,
                            }).await?;
                        } else if let Some(resp) = self.handle_peer_rpc_message(msg, current_unix_ms()).await? {
                            conn.send(&resp).await?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Runs the headless daemon loop (trigger scheduler ticks, optional `0600` admin UDS listener,
    /// and optional mTLS TCP peer listener) until `shutdown_token().cancel()` is triggered.
    pub async fn run_until_shutdown(
        self: &Arc<Self>,
        admin_socket_path: Option<&Path>,
        peer_listen_addr: Option<&str>,
    ) -> Result<()> {
        let admin_listener = match admin_socket_path {
            Some(path) => Some(bind_admin_uds_listener(path)?),
            None => None,
        };

        let peer_listener = match peer_listen_addr {
            Some(addr) => Some(
                TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("failed to bind peer mTLS listener on {addr}"))?,
            ),
            None => None,
        };

        info!(
            node_id = %self.identity.peer_id(),
            vault_locked = self.vault.is_locked(),
            "bot-swarm headless daemon started"
        );

        let mut tick_interval = tokio::time::interval(Duration::from_secs(1));
        tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => {
                    info!(node_id = %self.identity.peer_id(), "shutdown signal received; stopping daemon");
                    break;
                }
                _ = tick_interval.tick() => {
                    if !self.vault.is_locked() {
                        if let Err(err) = self.trigger_scheduler.tick().await {
                            warn!(error = %err, "trigger scheduler tick failed");
                        }
                    }
                }
                accept_admin = async {
                    match &admin_listener {
                        Some(listener) => listener.accept().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match accept_admin {
                        Ok((stream, _)) => {
                            let rt = Arc::clone(self);
                            tokio::spawn(async move {
                                if let Err(err) = handle_admin_stream(stream, &rt).await {
                                    warn!(error = %err, "admin IPC handler error");
                                }
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "admin UDS accept error");
                        }
                    }
                }
                accept_peer = async {
                    match &peer_listener {
                        Some(listener) => accept_mtls_tcp(listener, &self.identity, Arc::clone(&self.peers_registry)).await,
                        None => std::future::pending().await,
                    }
                } => {
                    match accept_peer {
                        Ok((mut conn, addr)) => {
                            debug!(peer_id = %conn.peer().peer_id, remote = %addr, "accepted mTLS peer");
                            let rt = Arc::clone(self);
                            tokio::spawn(async move {
                                if let Err(err) = rt.serve_peer_connection(&mut conn).await {
                                    debug!(error = %err, "peer RPC session ended");
                                }
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "mTLS peer accept failed");
                        }
                    }
                }
            }
        }

        if let Some(path) = admin_socket_path {
            let _ = std::fs::remove_file(path);
        }

        Ok(())
    }
}

/// Inspects on-disk status when the daemon process is not currently running.
pub async fn read_offline_status(home_dir: &Path) -> Result<NodeStatusReport> {
    let paths = AppPaths::new(home_dir);
    let node_id = if paths.node_json_path().exists() {
        DeviceIdentity::load_from_file(&paths.node_json_path())?
            .peer_id()
            .clone()
    } else {
        NodeId::new("node_uninitialized")
    };
    let vault = EncryptedFileVault::open_with_systemd_cred_dir(paths.vault_dir(), None)?;
    let vault_state = vault.lock_state()?;
    let paired_peer_count = if paths.state_db_path().exists() {
        let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
        let store = PairedPeersStore::new(db);
        store.list_peers().await?.len()
    } else {
        0
    };

    Ok(NodeStatusReport {
        node_id,
        vault_state,
        paired_peer_count,
        active_session_count: 0,
        paused: false,
        daemon_running: false,
    })
}

trait PeerRpcTransport {
    fn negotiate_hello<'a>(
        &'a mut self,
        local_id: &'a NodeId,
        local_role: PeerRole,
    ) -> BoxFuture<'a, bs_federation::Result<PeerHello>>;
    fn recv(&mut self) -> BoxFuture<'_, bs_federation::Result<Option<PeerRpcMessage>>>;
    fn send<'a>(&'a mut self, msg: &'a PeerRpcMessage) -> BoxFuture<'a, bs_federation::Result<()>>;
}

impl<S> PeerRpcTransport for PeerConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn negotiate_hello<'a>(
        &'a mut self,
        local_id: &'a NodeId,
        local_role: PeerRole,
    ) -> BoxFuture<'a, bs_federation::Result<PeerHello>> {
        Box::pin(PeerConnection::negotiate_hello(self, local_id, local_role))
    }

    fn recv(&mut self) -> BoxFuture<'_, bs_federation::Result<Option<PeerRpcMessage>>> {
        Box::pin(PeerConnection::recv(self))
    }

    fn send<'a>(&'a mut self, msg: &'a PeerRpcMessage) -> BoxFuture<'a, bs_federation::Result<()>> {
        Box::pin(PeerConnection::send(self, msg))
    }
}

impl<S> PeerRpcTransport for WsPeerConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn negotiate_hello<'a>(
        &'a mut self,
        local_id: &'a NodeId,
        local_role: PeerRole,
    ) -> BoxFuture<'a, bs_federation::Result<PeerHello>> {
        Box::pin(WsPeerConnection::negotiate_hello(self, local_id, local_role))
    }

    fn recv(&mut self) -> BoxFuture<'_, bs_federation::Result<Option<PeerRpcMessage>>> {
        Box::pin(WsPeerConnection::recv(self))
    }

    fn send<'a>(&'a mut self, msg: &'a PeerRpcMessage) -> BoxFuture<'a, bs_federation::Result<()>> {
        Box::pin(WsPeerConnection::send(self, msg))
    }
}

fn search_project_files(base_dir: &Path, query: &str, limit: usize) -> Vec<String> {
    if !base_dir.is_dir() || limit == 0 {
        return Vec::new();
    }
    let q = query.trim().to_ascii_lowercase();
    let mut results = Vec::new();
    let mut stack = vec![base_dir.to_path_buf()];
    let mut visited = 0usize;
    const MAX_WALK_ENTRIES: usize = 4_000;

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_WALK_ENTRIES {
                results.sort();
                results.truncate(limit);
                return results;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == ".git" || name_str == "node_modules" || name_str == "target" {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(base_dir)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if q.is_empty() || rel.to_ascii_lowercase().contains(&q) {
                    results.push(rel);
                    if results.len() >= limit * 4 {
                        break;
                    }
                }
            }
        }
    }

    results.sort();
    results.truncate(limit);
    results
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
