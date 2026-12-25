//! Composition root shared by `bs-desktop` and `bs-headless`.

use crate::config::RuntimeConfig;
use crate::executor::HarnessSessionExecutor;
use crate::mcp_backend::CoreRuntimeMcpBackend;
use crate::providers::ProviderAuth;
use crate::workflows::WorkflowSessionExecutor;
use bs_core::{
    ApprovalGate, GroupChatRouter, RecoveryReport, SessionExecutor, SessionScheduler, WorldHub,
};
use bs_harnesses::{AgentRunner, SubagentManager};
use bs_mcp::{CoreMcpBackend, McpServer, UdsMcpServer};
use bs_proto::{NodeId, PolicyGate, SessionId};
use bs_sandbox::{KernelSandboxRunner, SandboxRunner};
use bs_storage::StorageDb;
use bs_vault::{SecretLeaseManager, SecretScrubber, VaultHttpClient};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};

/// Returns the scrubber to apply to child output for the next turn (it may change as the
/// vault is unlocked or secrets are added).
pub type ScrubberProvider = Arc<dyn Fn() -> Arc<SecretScrubber> + Send + Sync>;

/// Which OS sandbox runs CLI harnesses.
#[derive(Clone)]
pub enum SandboxChoice {
    /// Detect the kernel sandbox (`nono` / Seatbelt / Landlock). The kernel sandbox is the only
    /// guard: if it is not available, every CLI turn fails closed with a user-visible error.
    AutoDetect,
    /// Use this runner (tests inject `DirectUnsandboxedTestRunner` or failing runners).
    Runner(Arc<dyn SandboxRunner>),
    /// No sandbox is available, for this reason: every CLI turn fails closed.
    Unavailable(String),
}

/// Vault plumbing for `api:<provider>/<model>` harnesses.
#[derive(Clone)]
pub struct ApiHarnessDeps {
    pub http_client: Arc<VaultHttpClient>,
    pub leases: Arc<SecretLeaseManager>,
}

/// Process-wide dependencies of the runtime.
pub struct RuntimeDeps {
    pub node_id: NodeId,
    pub db: StorageDb,
    pub world_hub: Arc<WorldHub>,
    pub policy_gate: Arc<dyn PolicyGate>,
    pub scrubber: ScrubberProvider,
    pub sandbox: SandboxChoice,
    pub api: Option<ApiHarnessDeps>,
    /// Test hook: route every harness to this runner instead of the production runners.
    pub runner_override: Option<Arc<dyn AgentRunner>>,
    /// App-owned provider credentials for CLI harnesses. Without it, production CLI turns fail
    /// closed (they never fall back to the user's personal CLI login).
    pub providers: Option<Arc<ProviderAuth>>,
}

/// Late-bound Core services (created after the scheduler, which needs the executor first).
#[derive(Default)]
pub(crate) struct Services {
    pub scheduler: Option<Weak<SessionScheduler>>,
    pub group_chat: Option<Arc<GroupChatRouter>>,
    pub approval_gate: Option<Arc<ApprovalGate>>,
}

pub(crate) struct McpRuntime {
    pub server: Arc<McpServer>,
    pub socket_path: PathBuf,
    // Kept alive for the lifetime of the runtime; dropping it stops accepting connections.
    pub _listener: UdsMcpServer,
}

/// State shared by the executor and the MCP backend.
pub(crate) struct RuntimeShared {
    pub config: RuntimeConfig,
    pub node_id: NodeId,
    pub db: StorageDb,
    pub world_hub: Arc<WorldHub>,
    pub policy_gate: Arc<dyn PolicyGate>,
    pub scrubber: ScrubberProvider,
    /// Kernel sandbox, or the reason it is unavailable (fail closed).
    pub sandbox: std::result::Result<Arc<dyn SandboxRunner>, String>,
    /// The security layer: closed base profile plus sandbox extensions, applied to every CLI turn.
    pub security: Arc<bs_security::SecurityKernel>,
    /// Bot Swarm-owned SSH keys (global, per project, per Bot). `None` without a secret store.
    pub ssh_keys: Option<Arc<bs_vault::SshKeyStore>>,
    /// GitHub tokens stored for Bots (global, per project, per Bot). `None` without a secret
    /// store.
    pub github_tokens: Option<Arc<bs_vault::GithubTokenStore>>,
    /// Running CLI turns that can be restarted with new sandbox grants, keyed by session.
    pub turn_restarts: Mutex<HashMap<SessionId, tokio::sync::mpsc::UnboundedSender<String>>>,
    /// Cancel token of the running turn of each session. Access requests made during the turn
    /// stop waiting when it fires (review-3 R17).
    pub turn_cancels: Mutex<HashMap<SessionId, bs_core::CancellationToken>>,
    /// Security notices already logged, so that each one is logged once per Bot and app run.
    pub notices_logged: Mutex<std::collections::HashSet<String>>,
    /// The secret store, for secrets that the user stored for package sandbox extensions.
    pub secret_store: Option<Arc<dyn bs_vault::SecretStore>>,
    /// Lease manager for `{{BS_SECRET:…}}` placeholders (API keys and Bot secrets). `None`
    /// without a secret store.
    pub leases: Option<Arc<SecretLeaseManager>>,
    /// Identifiers of the sandbox extensions that came from packages (not the built-in ones).
    pub package_extensions: Mutex<std::collections::BTreeSet<String>>,
    /// The user's own SSH keys that Bots may use (from the settings of the security layer).
    /// The extension host reads this; the executor refreshes it before each turn.
    pub linked_ssh_keys: Arc<RwLock<Vec<bs_security::LinkedSshKey>>>,
    /// Folders that grants opened for the running turn of each session.
    pub applied_path_grants: Mutex<HashMap<SessionId, crate::session_security::AppliedPathGrants>>,
    /// Test hook: send gateway routes to this base URL (`{host}` is replaced) instead of
    /// `https://<host>`.
    pub gateway_upstream_override: Mutex<Option<String>>,
    /// How long a workflow run lease lasts without renewal (tests use a short one).
    pub workflow_lease_ttl: Mutex<std::time::Duration>,
    pub api: Option<ApiHarnessDeps>,
    pub runner_override: Option<Arc<dyn AgentRunner>>,
    pub providers: Option<Arc<ProviderAuth>>,
    pub services: RwLock<Services>,
    pub mcp: Mutex<Option<McpRuntime>>,
    /// External CLI session IDs (`claude --resume`) keyed by Bot Swarm session.
    pub external_sessions: Mutex<HashMap<SessionId, (String, String)>>,
    /// Recursive ad-hoc subagents of every session (`T3.5`): depth limit, `PolicyGate`
    /// `SubagentSpawn` checks, cancellation with the parent turn.
    pub subagents: Arc<SubagentManager>,
    /// The running turn attempt of each session, which its subagents run with.
    pub active_turns: Mutex<HashMap<SessionId, crate::subagents::ActiveTurn>>,
    /// Project context mounts of trusted Projects (`context.*` tools).
    pub context: crate::project_context::ProjectContextService,
    /// Logic plugins of the installed packages and their MCP tools.
    pub logic_plugins: Arc<crate::logic_plugins::LogicPluginHost>,
    /// Self-update: builds and installs a Bot's commit of Bot Swarm after the user approves.
    pub self_update: Arc<crate::self_update::SelfUpdateService>,
    /// OS-sandboxed Chromium manager (`Plan 13`). `None` without a secret store.
    pub browser: Option<Arc<bs_browser::BrowserManager>>,
    /// Extendable browser secret provider registry (native vault + 1Password).
    pub browser_secret_providers: Option<Arc<bs_vault::BrowserSecretProviderRegistry>>,
    /// Managed external MCP servers (global, per-project, per-bot) and bot approval requests.
    pub mcp_servers: Arc<crate::mcp_servers::McpServerManager>,
    /// Build ID of the running app, if the app named it ([`AgentRuntime::set_build_id`]).
    pub build_id: RwLock<Option<String>>,
}

impl RuntimeShared {
    pub fn scheduler(&self) -> Option<Arc<SessionScheduler>> {
        self.services
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .scheduler
            .as_ref()
            .and_then(Weak::upgrade)
    }

    pub fn group_chat(&self) -> Option<Arc<GroupChatRouter>> {
        self.services
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .group_chat
            .clone()
    }

    pub fn approval_gate(&self) -> Option<Arc<ApprovalGate>> {
        self.services
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .approval_gate
            .clone()
    }

    /// A fresh MCP backend bound (weakly) to this runtime.
    pub fn mcp_backend(self: &Arc<Self>) -> Arc<dyn CoreMcpBackend> {
        Arc::new(CoreRuntimeMcpBackend::new(Arc::downgrade(self)))
    }

    pub fn mcp_server(&self) -> Option<(Arc<McpServer>, PathBuf)> {
        self.mcp
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|m| (Arc::clone(&m.server), m.socket_path.clone()))
    }
}

/// The production agent runtime: a [`SessionExecutor`] that runs real harnesses, the embedded
/// Core MCP server, and startup recovery.
///
/// Wiring order (the scheduler needs the executor, the MCP backend needs the scheduler):
/// 1. [`AgentRuntime::new`] → [`AgentRuntime::executor`] → build `SessionScheduler`.
/// 2. Register Bots/Projects with the scheduler.
/// 3. [`AgentRuntime::start`] binds the MCP socket, attaches Core services, and recovers
///    sessions interrupted by the previous shutdown.
pub struct AgentRuntime {
    shared: Arc<RuntimeShared>,
    executor: Arc<WorkflowSessionExecutor>,
}

impl std::fmt::Debug for AgentRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentRuntime")
            .field("node_id", &self.shared.node_id)
            .field("sandbox", &self.sandbox_status())
            .finish_non_exhaustive()
    }
}

/// File that records the process groups of running agents (`<home>/run/agent-process-groups.json`).
pub fn agent_process_journal(bot_swarm_home: &Path) -> PathBuf {
    bot_swarm_home.join("run").join("agent-process-groups.json")
}

/// Shutdown drain for an app or daemon: cancels running turns, waits up to `timeout` for them
/// to return, then kills every agent process group that is still alive.
pub async fn shutdown_agents(scheduler: &SessionScheduler, timeout: std::time::Duration) {
    let still_running = scheduler.drain(timeout).await;
    let killed = bs_sandbox::kill_all_process_groups();
    // The next start reads that this run ended cleanly (restart notice).
    crate::boot_state::mark_clean_shutdown();
    tracing::info!(still_running, killed, "agent shutdown drain finished");
}

impl AgentRuntime {
    /// Builds the runtime. Never fails: a missing kernel sandbox is recorded and reported on
    /// every CLI turn instead (fail closed).
    pub fn new(config: RuntimeConfig, deps: RuntimeDeps) -> Self {
        let sandbox: std::result::Result<Arc<dyn SandboxRunner>, String> = match deps.sandbox {
            SandboxChoice::Runner(runner) => Ok(runner),
            SandboxChoice::Unavailable(reason) => Err(reason),
            SandboxChoice::AutoDetect => match KernelSandboxRunner::auto_detect() {
                Ok(runner) => Ok(Arc::new(runner.with_nono_profile_dir(
                    crate::sandbox_policy::nono_profile_dir(&config.bot_swarm_home),
                ))),
                Err(err) => {
                    tracing::error!(error = %err, "no OS kernel sandbox available; CLI agent runs are blocked");
                    Err(err.to_string())
                }
            },
        };

        // Bot Swarm-owned SSH keys live in the same secret store as the provider credentials.
        let ssh_keys = deps
            .providers
            .as_ref()
            .map(|providers| Arc::new(bs_vault::SshKeyStore::new(Arc::clone(providers.store()))));
        let github_tokens = deps.providers.as_ref().map(|providers| {
            Arc::new(bs_vault::GithubTokenStore::new(Arc::clone(
                providers.store(),
            )))
        });
        let secret_store = deps
            .providers
            .as_ref()
            .map(|providers| Arc::clone(providers.store()));
        // One lease manager for API keys and Bot secrets, so one revocation ends them all.
        let leases = deps
            .api
            .as_ref()
            .map(|api| Arc::clone(&api.leases))
            .or_else(|| {
                secret_store
                    .as_ref()
                    .map(|store| Arc::new(SecretLeaseManager::new(Arc::clone(store))))
            });
        let linked_ssh_keys: Arc<RwLock<Vec<bs_security::LinkedSshKey>>> = Arc::default();
        let security = Arc::new(bs_security::SecurityKernel::with_builtin_extensions(
            Arc::new(crate::security_host::RuntimeExtensionHost::new(
                config.search_path.clone(),
                ssh_keys.clone(),
                github_tokens.clone(),
                config.user_home.as_deref(),
                Arc::clone(&linked_ssh_keys),
                secret_store.clone(),
            )),
        ));

        let logic_plugins = Arc::new(crate::logic_plugins::LogicPluginHost::new(
            deps.db.clone(),
            deps.api.as_ref().map(|api| Arc::clone(&api.http_client)),
        ));
        let context = crate::project_context::ProjectContextService::new(
            deps.db.clone(),
            Arc::clone(&deps.policy_gate),
        );
        let self_update = crate::self_update::SelfUpdateService::new(
            &config,
            &sandbox,
            deps.db.clone(),
            Arc::clone(&deps.world_hub),
        );
        let browser_secret_providers = secret_store.as_ref().map(|store| {
            Arc::new(bs_vault::BrowserSecretProviderRegistry::with_builtin(
                Arc::clone(store),
            ))
        });
        let browser = match (&secret_store, &browser_secret_providers) {
            (Some(store), Some(providers)) => Some(Arc::new(bs_browser::BrowserManager::new(
                config.bot_swarm_home.join("browsers"),
                deps.db.clone(),
                Arc::clone(store),
                Arc::clone(providers),
            ))),
            _ => None,
        };
        let mcp_servers = Arc::new(crate::mcp_servers::McpServerManager::new(
            deps.db.clone(),
            secret_store.clone(),
        ));
        let shared = Arc::new_cyclic(|weak: &Weak<RuntimeShared>| RuntimeShared {
            self_update,
            browser,
            browser_secret_providers,
            mcp_servers,
            subagents: Arc::new(SubagentManager::new(
                Arc::clone(&deps.policy_gate),
                Arc::new(crate::subagents::RuntimeSubagentExecutor::new(weak.clone())),
            )),
            active_turns: Mutex::new(HashMap::new()),
            config,
            context,
            logic_plugins,
            security,
            ssh_keys,
            github_tokens,
            turn_restarts: Mutex::new(HashMap::new()),
            turn_cancels: Mutex::new(HashMap::new()),
            notices_logged: Mutex::new(std::collections::HashSet::new()),
            linked_ssh_keys,
            secret_store,
            leases,
            package_extensions: Mutex::new(std::collections::BTreeSet::new()),
            applied_path_grants: Mutex::new(HashMap::new()),
            gateway_upstream_override: Mutex::new(None),
            workflow_lease_ttl: Mutex::new(bs_plugins::DEFAULT_RUN_LEASE_TTL),
            node_id: deps.node_id,
            db: deps.db,
            world_hub: deps.world_hub,
            policy_gate: deps.policy_gate,
            scrubber: deps.scrubber,
            sandbox,
            api: deps.api,
            runner_override: deps.runner_override,
            providers: deps.providers,
            services: RwLock::new(Services::default()),
            mcp: Mutex::new(None),
            external_sessions: Mutex::new(HashMap::new()),
            build_id: RwLock::new(None),
        });
        // `bs.secrets.lease` of logic plugins: Bot secret records, PolicyGate, lease manager.
        shared.logic_plugins.set_secret_leaser(Arc::new(
            crate::bot_secrets::PluginSecretBroker::new(Arc::downgrade(&shared)),
        ));
        let harness = Arc::new(HarnessSessionExecutor::new(Arc::clone(&shared)));
        // Sessions bound to a workflow run the workflow engine; all others one harness turn.
        let executor = Arc::new(WorkflowSessionExecutor::new(Arc::clone(&shared), harness));
        Self { shared, executor }
    }

    /// The production [`SessionExecutor`] to hand to `SessionScheduler::new`.
    pub fn executor(&self) -> Arc<dyn SessionExecutor> {
        Arc::clone(&self.executor) as Arc<dyn SessionExecutor>
    }

    /// `Ok(backend name)` or the reason the kernel sandbox is unavailable.
    pub fn sandbox_status(&self) -> std::result::Result<&'static str, String> {
        match &self.shared.sandbox {
            Ok(runner) => Ok(runner.name()),
            Err(reason) => Err(reason.clone()),
        }
    }

    /// A Core MCP backend bound to this runtime (for in-process tool dispatch).
    pub fn mcp_backend(&self) -> Arc<dyn CoreMcpBackend> {
        self.shared.mcp_backend()
    }

    /// The vault HTTP client and its lease manager (`None` when API harnesses are off), for
    /// Core services that call outside APIs with vault secrets (Slack Socket Mode).
    pub fn vault_http(&self) -> Option<(Arc<VaultHttpClient>, Arc<SecretLeaseManager>)> {
        self.shared
            .api
            .as_ref()
            .map(|api| (Arc::clone(&api.http_client), Arc::clone(&api.leases)))
    }

    /// Provider sign-in manager, if configured.
    pub fn providers(&self) -> Option<Arc<ProviderAuth>> {
        self.shared.providers.clone()
    }

    /// Bot Swarm-owned SSH keys (global, per project, per Bot), for the trusted SSH Keys window
    /// and the headless commands. `None` when no secret store is configured.
    pub fn ssh_keys(&self) -> Option<Arc<bs_vault::SshKeyStore>> {
        self.shared.ssh_keys.clone()
    }

    /// GitHub tokens stored for Bots (global, per project, per Bot), for the trusted windows
    /// and the headless commands. `None` when no secret store is configured.
    pub fn github_tokens(&self) -> Option<Arc<bs_vault::GithubTokenStore>> {
        self.shared.github_tokens.clone()
    }

    /// Test hook: how long a workflow run lease lasts without renewal. After a crash, another
    /// executor can take the run once the lease expired.
    #[doc(hidden)]
    pub fn set_workflow_lease_ttl_for_tests(&self, ttl: std::time::Duration) {
        *self
            .shared
            .workflow_lease_ttl
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = ttl;
    }

    /// Test hook: sends every gateway route to `base` (`{host}` is replaced by the route's
    /// host) instead of `https://<host>`.
    #[doc(hidden)]
    pub fn set_gateway_upstream_for_tests(&self, base: Option<String>) {
        *self
            .shared
            .gateway_upstream_override
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = base;
    }

    /// Project context of trusted Projects, for callers outside the Core MCP server (the
    /// paired-device context search).
    pub fn project_context(&self) -> crate::project_context::ProjectContext {
        crate::project_context::ProjectContext::new(Arc::clone(&self.shared))
    }

    /// Test hook: remote context mounts use these transports instead of HTTPS and the
    /// system `ssh` (credentials are still resolved and checked as in production).
    #[doc(hidden)]
    pub fn set_context_transports_for_tests(
        &self,
        http: Option<Arc<dyn bs_vault::HttpExchangeTransport>>,
        ssh: Option<Arc<dyn bs_core::SshTransport>>,
    ) {
        self.shared.context.set_test_transports(http, ssh);
    }

    /// The self-update service of this node.
    pub fn self_update(&self) -> Arc<crate::self_update::SelfUpdateService> {
        Arc::clone(&self.shared.self_update)
    }

    /// Names the build of the running app. Call before [`AgentRuntime::start`]: the restart
    /// notice names the build change, and tells a self-update restart from another one.
    pub fn set_build_id(&self, build_id: impl Into<String>) {
        let build_id = build_id.into();
        *self
            .shared
            .build_id
            .write()
            .unwrap_or_else(|p| p.into_inner()) = (!build_id.trim().is_empty()).then_some(build_id);
    }

    /// Declares this boot to the scheduler's restart notices and records it for the next
    /// start (`<home>/run/boot-state.json`).
    fn declare_boot(&self, scheduler: &SessionScheduler) {
        let booted_at_ms = chrono::Utc::now().timestamp_millis();
        let build_id = self
            .shared
            .build_id
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .or_else(|| {
                self.shared
                    .self_update
                    .host()
                    .map(|host| host.running_build_id)
            });
        let previous = crate::boot_state::begin_run(
            &crate::boot_state::boot_state_path(&self.shared.config.bot_swarm_home),
            build_id.clone(),
            booted_at_ms,
        );
        let reason = build_id
            .as_deref()
            .and_then(|build| self.shared.self_update.restart_reason(build))
            .unwrap_or(bs_core::RestartReason::Restart {
                clean_shutdown: previous
                    .as_ref()
                    .map(|run| run.clean_shutdown_at_ms.is_some()),
            });
        let boot = bs_core::BootInfo {
            booted_at_ms,
            build_id,
            previous_build_id: previous.and_then(|run| run.build_id),
            reason,
        };
        tracing::info!(?boot, "declared this boot for restart notices");
        scheduler.restart_notices().begin_boot(boot);
    }

    /// The security kernel of this node (registered sandbox extensions).
    pub fn security_kernel(&self) -> Arc<bs_security::SecurityKernel> {
        Arc::clone(&self.shared.security)
    }

    /// Starts a deterministic workflow run in a new `task` / `automation` session
    /// ([`crate::workflows::start_workflow_run`]). Needs [`AgentRuntime::start`] first.
    pub async fn start_workflow_run(
        &self,
        req: crate::workflows::WorkflowRunRequest,
    ) -> std::result::Result<crate::workflows::StartedWorkflowRun, crate::workflows::WorkflowRunError>
    {
        let scheduler = self.shared.scheduler().ok_or_else(|| {
            crate::workflows::WorkflowRunError::Invalid(
                "the session scheduler is not running".to_owned(),
            )
        })?;
        crate::workflows::start_workflow_run(
            &scheduler,
            &self.shared.db,
            &self.shared.world_hub,
            &self.shared.config.bot_swarm_home,
            req,
        )
        .await
    }

    /// Socket path of the running Core MCP server, if bound.
    pub fn mcp_socket_path(&self) -> Option<PathBuf> {
        self.shared.mcp_server().map(|(_, path)| path)
    }

    /// Attaches Core services, binds the Core MCP socket, and recovers sessions interrupted by
    /// the previous shutdown. When `group_chat` is `None` the runtime creates its own router.
    pub async fn start(
        &self,
        scheduler: &Arc<SessionScheduler>,
        group_chat: Option<Arc<GroupChatRouter>>,
        approval_gate: Option<Arc<ApprovalGate>>,
    ) -> bs_core::Result<RecoveryReport> {
        let group_chat = group_chat.unwrap_or_else(|| {
            Arc::new(GroupChatRouter::new(
                self.shared.node_id.clone(),
                self.shared.db.clone(),
                Arc::clone(&self.shared.world_hub),
                Arc::clone(&self.shared.policy_gate),
            ))
        });
        // Registered Bots become channel participants, and woken Bots get chat turns (`T3.3`).
        group_chat.attach_scheduler(scheduler);
        {
            let mut services = self
                .shared
                .services
                .write()
                .unwrap_or_else(|p| p.into_inner());
            services.scheduler = Some(Arc::downgrade(scheduler));
            services.group_chat = Some(group_chat);
            if approval_gate.is_some() {
                services.approval_gate = approval_gate.clone();
            }
        }
        if let Some(gate) = &approval_gate {
            gate.set_reviewer(crate::package_reviewer::reviewer_for(&self.shared));
            self.follow_package_extensions(gate);
        }

        // Agents the previous run left behind (a crash, a forced exit) run unsupervised: kill
        // them before recovery, then record this run's agent process groups.
        let journal = agent_process_journal(&self.shared.config.bot_swarm_home);
        let reaped =
            tokio::task::spawn_blocking(move || bs_sandbox::start_process_group_journal(&journal))
                .await
                .unwrap_or(0);
        if reaped > 0 {
            tracing::warn!(reaped, "stopped agent processes left by the previous run");
        }

        if let Some(socket_path) = self.shared.config.mcp_socket_path.clone() {
            if let Err(err) = self.bind_mcp(socket_path.clone()) {
                // Agents still run; they just lack Core MCP tools. Surface it in logs.
                tracing::error!(error = %err, socket = %socket_path.display(), "failed to start Core MCP server");
            }
        }

        // A self-update outcome wakes the chat that asked for it.
        self.shared.self_update.attach_scheduler(scheduler);
        // Late MCP server approval / OAuth completion wakes the chat that asked for it.
        self.shared.mcp_servers.attach_scheduler(scheduler);
        // Hydrate any persisted 1Password / external browser secret providers from state.db,
        // and clean up orphaned browser takeovers / stale unsealed active dirs from prior runs.
        if let (Some(store), Some(providers)) = (
            &self.shared.secret_store,
            &self.shared.browser_secret_providers,
        ) {
            crate::browser_tools::load_configured_providers(&self.shared.db, store, providers)
                .await;
        }
        if let Some(browser) = &self.shared.browser {
            browser.recover_on_startup().await;
        }
        // Before recovery: recovery records what each session lost for its restart notice.
        self.declare_boot(scheduler);
        let report = scheduler.recover_interrupted_sessions().await?;
        // Per-session TMPDIRs of finished sessions are removed (review-3 R11).
        tokio::spawn(crate::session_tmp::run_session_tmp_sweeper(
            self.shared.db.clone(),
            self.shared.config.session_tmp_root.clone(),
        ));
        // Group chat wakes queued before the restart: replay them and post their answers.
        let router = self
            .shared
            .services
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .group_chat
            .clone();
        if let Some(router) = router {
            if let Err(err) = router.replay_pending_wakes().await {
                tracing::warn!(error = %err, "cannot replay queued group chat wakes");
            }
        }
        Ok(report)
    }

    /// Attaches the [`ApprovalGate`] used by `app.request_change` (if it is created after
    /// [`AgentRuntime::start`]).
    pub fn attach_approval_gate(&self, approval_gate: Arc<ApprovalGate>) {
        approval_gate.set_reviewer(crate::package_reviewer::reviewer_for(&self.shared));
        self.follow_package_extensions(&approval_gate);
        let mut services = self
            .shared
            .services
            .write()
            .unwrap_or_else(|p| p.into_inner());
        services.approval_gate = Some(approval_gate);
    }

    /// Registers the installed packages of kind `sandbox-extension` with the security kernel.
    /// A package extension stays off until the user switches it on. Returns the identifiers
    /// that are registered now.
    pub fn sync_package_extensions(&self, overlay: &bs_plugins::OverlayResolver) -> Vec<String> {
        sync_package_extensions(&self.shared, overlay)
    }

    /// The registry of plugin tools and catalogs (logic plugins, plus the catalogs the apps
    /// add, such as `workflows`).
    pub fn extension_registry(&self) -> bs_plugins::ExtensionRegistry {
        self.shared.logic_plugins.registry().clone()
    }

    /// The logic plugins of this node.
    pub fn logic_plugins(&self) -> Arc<crate::logic_plugins::LogicPluginHost> {
        Arc::clone(&self.shared.logic_plugins)
    }

    /// The OS-sandboxed browser manager of this node (used by trusted takeover & settings UI).
    pub fn browser(&self) -> Option<Arc<bs_browser::BrowserManager>> {
        self.shared.browser.clone()
    }

    /// Extendable browser secret provider registry (native vault + 1Password).
    pub fn browser_secret_providers(
        &self,
    ) -> Option<Arc<bs_vault::BrowserSecretProviderRegistry>> {
        self.shared.browser_secret_providers.clone()
    }

    /// Managed external MCP servers (global, per-project, per-bot).
    pub fn mcp_servers(&self) -> Arc<crate::mcp_servers::McpServerManager> {
        Arc::clone(&self.shared.mcp_servers)
    }

    /// Loads the logic plugins of the attached approval gate's packages now (new and changed
    /// ones) and returns their status. Empty without an approval gate.
    pub async fn sync_logic_plugins(&self) -> Vec<crate::logic_plugins::LogicPluginInfo> {
        let Some(gate) = self.shared.approval_gate() else {
            return Vec::new();
        };
        self.shared
            .logic_plugins
            .sync(gate.overlay(), Some(gate.package_reviews()))
            .await
    }

    /// Loads the package sandbox extensions and logic plugins now, and again after every
    /// approved package change (`T5.5` hot reload).
    fn follow_package_extensions(&self, gate: &Arc<ApprovalGate>) {
        sync_package_extensions(&self.shared, gate.overlay());
        // Without an async runtime (a plain setup thread) the sandbox extensions are loaded
        // once and logic plugins not at all; the caller can load them with
        // `sync_package_extensions` and `sync_logic_plugins`.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut reloads = gate.subscribe_reloads();
        let overlay = gate.overlay().clone();
        let reviews = gate.package_reviews();
        let shared = Arc::downgrade(&self.shared);
        runtime.spawn(async move {
            if let Some(shared) = shared.upgrade() {
                shared
                    .logic_plugins
                    .sync(&overlay, Some(Arc::clone(&reviews)))
                    .await;
            }
            loop {
                match reloads.recv().await {
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
                let Some(shared) = shared.upgrade() else {
                    break;
                };
                // Logic plugins first: an approved plugin change answers within a second.
                shared
                    .logic_plugins
                    .sync(&overlay, Some(Arc::clone(&reviews)))
                    .await;
                let overlay = overlay.clone();
                // Loading reads package files: keep it off the async workers.
                let _ = tokio::task::spawn_blocking(move || {
                    sync_package_extensions(&shared, &overlay);
                })
                .await;
            }
        });
    }

    fn bind_mcp(&self, socket_path: PathBuf) -> std::result::Result<(), bs_mcp::McpError> {
        let backend = self.shared.mcp_backend();
        let server = Arc::new(McpServer::new(
            backend,
            Arc::clone(&self.shared.policy_gate),
        ));
        let listener = UdsMcpServer::bind(&socket_path, Arc::clone(&server))?;
        tracing::info!(socket = %socket_path.display(), "Core MCP server listening");
        let mut guard = self.shared.mcp.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(McpRuntime {
            server,
            socket_path,
            _listener: listener,
        });
        Ok(())
    }
}

/// Brings the kernel's package extensions in line with the installed packages.
fn sync_package_extensions(
    shared: &RuntimeShared,
    overlay: &bs_plugins::OverlayResolver,
) -> Vec<String> {
    use bs_security::SandboxExtension;
    // Installed packages load only with a passing security review.
    let reviews = shared.approval_gate().map(|gate| gate.package_reviews());
    let loaded = bs_plugins::load_sandbox_extensions(overlay, &|pkg| {
        bs_core::PackageReviews::may_run(reviews.as_deref(), pkg)
    });
    let mut known = shared
        .package_extensions
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let builtin: std::collections::BTreeSet<String> = shared
        .security
        .extension_ids()
        .into_iter()
        .filter(|id| !known.contains(id))
        .collect();
    let mut now = std::collections::BTreeSet::new();
    for extension in loaded {
        let id = extension.manifest().id.clone();
        // A package cannot take the place of a built-in extension.
        if builtin.contains(&id) {
            tracing::warn!(extension = %id, "a package uses the identifier of a built-in sandbox extension; it is not loaded");
            continue;
        }
        shared.security.register(extension);
        now.insert(id);
    }
    for removed in known.difference(&now) {
        shared.security.unregister(removed);
    }
    *known = now.clone();
    now.into_iter().collect()
}
