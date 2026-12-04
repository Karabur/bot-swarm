//! Shared desktop host runtime state (`DesktopHostState`) (`T6.1`).

use crate::error::Result;
use crate::hit_test::HitTestState;
use crate::trusted_ui::touchid_macos::{BiometricVerifier, MacOsTouchIdVerifier};
use bs_core::{
    AllowAllV1PolicyGate, ApprovalGate, BoxFuture, CancellationToken, GroupChatRouter,
    SessionExecutor, SessionScheduler, SessionTurnContext, SessionTurnResult, WorldHub,
};
use bs_plugins::{
    ExtensionManifest, ExtensionRegistry, OverlayResolver, PackageLayer, PackageSnapshotManager,
};
use bs_proto::{NodeId, PolicyGate, WorldNode};
use bs_runtime::{
    AgentRuntime, ApiHarnessDeps, ConfigTrustMonitor, ProjectRegistrar, ProviderAuth,
    ProviderAuthConfig, RuntimeConfig, RuntimeDeps, SandboxChoice, ScrubberProvider,
};
use bs_sandbox::WorktreeManager;
use bs_storage::{
    AppPaths, ConfigTrustVerifier, HomeLock, ProjectRecord, StorageDb, StoredTrustStatus,
};
use bs_vault::{ScrubberSource, TrackedSecretStore};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Scheduler registration of a trusted Project loaded from `state.db`. Task worktrees go under
/// `<home>/worktrees/<project_id>`, the same place the headless daemon uses.
fn hydrated_project_registration(
    paths: &AppPaths,
    proj: ProjectRecord,
) -> bs_core::RegisteredProject {
    let repo_root = proj.repo_path.as_ref().map(PathBuf::from);
    let worktrees_base_dir = Some(paths.project_worktrees_dir(&proj.project_id));
    bs_core::RegisteredProject {
        project_id: proj.project_id,
        name: proj.name,
        manifest: proj.manifest,
        repo_root,
        worktrees_base_dir,
    }
}

/// Default bundled safe-mode skin package ID (`FR-U14`).
pub const DEFAULT_SKIN_ID: &str = "bundled.skin-classic-dashboard";

#[derive(Debug, Serialize, Deserialize)]
struct PersistedNodeIdentity {
    node_id: NodeId,
}

/// Deterministic acknowledgement executor for host tests that must not spawn real agents.
///
/// Production builds use [`bs_runtime::AgentRuntime`] (see [`DesktopHostState::init`]).
#[derive(Debug, Default)]
pub struct AckTestExecutor;

impl SessionExecutor for AckTestExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(bs_core::CoreError::Cancelled);
            }
            let summary = format!(
                "[desktop-test] processed `{}` ({})",
                ctx.title,
                ctx.kind.as_str()
            );
            ctx.events.assistant_text(&summary);
            Ok(SessionTurnResult::completed(summary))
        })
    }
}

/// How [`DesktopHostState`] obtains its [`SessionExecutor`].
enum ExecutorSource {
    /// Production: the shared `bs-runtime` agent runtime (real harnesses + Core MCP server).
    AgentRuntime,
    /// Tests: an injected executor (no MCP server).
    Injected(Arc<dyn SessionExecutor>),
}

/// Shared state managed by Tauri and passed to all IPC commands, protocol handlers, and tray actions.
pub struct DesktopHostState {
    /// Exclusive lock on the home, held while the app runs (review-3 R8).
    _home_lock: HomeLock,
    pub paths: AppPaths,
    pub db: StorageDb,
    pub world_hub: Arc<WorldHub>,
    pub scheduler: Arc<SessionScheduler>,
    pub group_chat: Arc<GroupChatRouter>,
    pub approval_gate: Arc<ApprovalGate>,
    pub overlay: OverlayResolver,
    pub snapshots: PackageSnapshotManager,
    pub registry: Arc<ExtensionRegistry>,
    pub config_trust: ConfigTrustVerifier,
    /// Watches pinned `bot.toml` / `project.toml` files and moves a Bot or Project to
    /// `PendingConfigTrust` when one changes outside Bot Swarm (`SEC-S2`). `None` if the file
    /// watcher could not start (the executor still checks `bot.toml` before every turn).
    pub config_monitor: Option<Arc<ConfigTrustMonitor>>,
    pub paused_flag: Arc<AtomicBool>,
    /// Timer, OS-event and integration triggers of every trusted Bot (`T4.1`–`T4.3`). They
    /// share [`Self::paused_flag`].
    pub triggers: Arc<bs_runtime::trigger_host::TriggerHost>,
    /// Upstream PRs queued by skins, waiting for the trusted approval window (`T5.6`).
    pub upstream_prs: crate::upstream_pr_commands::UpstreamPrQueue,
    /// Signed webhooks and Slack Socket Mode (`T4.3`); off until the user turns them on.
    pub integrations: Arc<bs_runtime::integrations::IntegrationService>,
    pub active_skin_id: Arc<RwLock<String>>,
    /// Set once a non-first-party skin has been active in the `main-skin` WebView during this
    /// process lifetime. Skin switches reuse the same WebView, so the old skin's document can
    /// outlive the switch; once tainted, `main-skin` is never treated as first-party again
    /// until restart (`SEC-U1`).
    pub main_skin_tainted: Arc<AtomicBool>,
    /// Set once `main-skin` has been served skin files from a layer other than `bundled/` (a
    /// `packages/local/` override) during this process lifetime. Such code may still manage
    /// packages as Bot Swarm's own UI, but its config saves are never auto-trusted
    /// (review-3 S-M9). Sticky for the same reason as [`Self::main_skin_tainted`].
    pub main_skin_ran_override: Arc<AtomicBool>,
    pub sdk_dist_dir: PathBuf,
    pub hit_test_state: Arc<RwLock<HitTestState>>,
    /// Logical position of the main window per skin, saved in `window-positions.json`.
    pub window_positions: Arc<RwLock<HashMap<String, [f64; 2]>>>,
    window_positions_dirty: Arc<AtomicBool>,
    pub worktree_manager: Arc<WorktreeManager>,
    pub biometric_verifier: Arc<dyn BiometricVerifier>,
    /// Scrubs every secret in the app's secret store, including ones added while the app runs.
    pub scrubber: Arc<dyn ScrubberSource>,
    /// Production agent runtime (`None` when an executor was injected for tests).
    pub agent_runtime: Option<Arc<AgentRuntime>>,
    /// App-owned provider credentials and sign-in flows (Providers & Sign-in window).
    pub providers: Arc<ProviderAuth>,
    /// Bot Swarm-owned SSH keys (SSH Keys window). `None` when no secret store is available.
    pub ssh_keys: Option<Arc<bs_vault::SshKeyStore>>,
    /// GitHub tokens stored for Bots (Access & Security window). `None` when no secret store
    /// is available.
    pub github_tokens: Option<Arc<bs_vault::GithubTokenStore>>,
}

impl std::fmt::Debug for DesktopHostState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopHostState")
            .field("home_dir", &self.paths.home_dir())
            .field("active_skin_id", &self.active_skin_id())
            .field("paused", &self.is_paused())
            .finish_non_exhaustive()
    }
}

impl DesktopHostState {
    /// Initializes all Core, Storage, Plugin, and Desktop Host subsystems using production
    /// defaults: real agent harnesses via [`AgentRuntime`], the Core MCP server, and restart
    /// recovery of interrupted sessions.
    pub async fn init(paths: AppPaths, sdk_dist_dir: PathBuf) -> Result<Self> {
        Self::init_inner(
            paths,
            sdk_dist_dir,
            ExecutorSource::AgentRuntime,
            Arc::new(MacOsTouchIdVerifier),
        )
        .await
    }

    /// Initializes `DesktopHostState` with injectable [`SessionExecutor`] and [`BiometricVerifier`]
    /// for deterministic unit and integration testing without OS GUI or Keychain prompts.
    pub async fn init_with_deps(
        paths: AppPaths,
        sdk_dist_dir: PathBuf,
        executor: Arc<dyn SessionExecutor>,
        biometric_verifier: Arc<dyn BiometricVerifier>,
    ) -> Result<Self> {
        Self::init_inner(
            paths,
            sdk_dist_dir,
            ExecutorSource::Injected(executor),
            biometric_verifier,
        )
        .await
    }

    async fn init_inner(
        paths: AppPaths,
        sdk_dist_dir: PathBuf,
        executor_source: ExecutorSource,
        biometric_verifier: Arc<dyn BiometricVerifier>,
    ) -> Result<Self> {
        // One owner per home: a second app or daemon on the same home would steal the
        // sockets, recover live sessions and fire timers twice (review-3 R8).
        let home_lock = HomeLock::acquire(paths.home_dir())?;
        paths.ensure_base_dirs().await?;
        let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
        // Bots of older installs lived inside a Project; move them to global Bot workspaces
        // before anything loads Bots. A failure is logged and start-up goes on: the old layout
        // still works (the Bots stay Project-scoped).
        if let Err(err) = bs_storage::migrate_to_global_bots(&db, &paths).await {
            tracing::warn!(error = %err, "could not move Project Bots to global Bot workspaces");
        }

        let node_id = load_or_create_node_id(&paths.node_json_path())?;
        let local_node = WorldNode {
            id: node_id.clone(),
            name: hostname_or_default(),
            online: true,
            os: std::env::consts::OS.to_owned(),
            is_local: true,
            last_seen_ms: Some(now_ms_u64()),
        };

        let world_hub = Arc::new(WorldHub::new(local_node));
        world_hub.hydrate_from_storage(&db).await?;

        let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let worktree_manager = Arc::new(WorktreeManager::new());

        let runtime_config = RuntimeConfig::for_app_paths(&paths);
        let provider_config =
            ProviderAuthConfig::new(paths.home_dir(), runtime_config.search_path.clone());
        let (executor, agent_runtime, providers, ssh_keys, github_tokens, scrubber) =
            match executor_source {
                ExecutorSource::Injected(executor) => {
                    // Tests never touch the real Keychain.
                    let tracked = Arc::new(TrackedSecretStore::new(Arc::new(
                        bs_vault::InMemorySecretStore::new(),
                    )));
                    let store: Arc<dyn bs_vault::SecretStore> = Arc::clone(&tracked) as _;
                    let ssh_keys = Arc::new(bs_vault::SshKeyStore::new(Arc::clone(&store)));
                    let github_tokens =
                        Arc::new(bs_vault::GithubTokenStore::new(Arc::clone(&store)));
                    let providers =
                        Arc::new(ProviderAuth::new(provider_config, store).with_audit(db.clone()));
                    (
                        executor,
                        None,
                        providers,
                        Some(ssh_keys),
                        Some(github_tokens),
                        tracked as Arc<dyn ScrubberSource>,
                    )
                }
                ExecutorSource::AgentRuntime => {
                    // One store for every writer, so the scrubber hears about every change.
                    let tracked = desktop_secret_store();
                    let providers = Arc::new(
                        ProviderAuth::new(provider_config, Arc::clone(&tracked) as _)
                            .with_audit(db.clone()),
                    );
                    if let Err(err) = providers.ensure_dirs() {
                        tracing::warn!(error = %err, "could not create provider directories");
                    }
                    let runtime = Arc::new(build_agent_runtime(
                        runtime_config,
                        &node_id,
                        &db,
                        &world_hub,
                        &policy_gate,
                        &tracked,
                        Arc::clone(&providers),
                    ));
                    // The same key store the runtime gives to sessions.
                    let ssh_keys = runtime.ssh_keys();
                    // The same token store the session gateway reads.
                    let github_tokens = runtime.github_tokens();
                    (
                        runtime.executor(),
                        Some(runtime),
                        providers,
                        ssh_keys,
                        github_tokens,
                        tracked as Arc<dyn ScrubberSource>,
                    )
                }
            };

        let scheduler = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&policy_gate),
            executor,
            Arc::clone(&worktree_manager),
        ));

        // Register hydrated bots & projects into SessionScheduler. Configs still awaiting
        // user trust (`PendingConfigTrust`) stay unregistered until approved (`SEC-S2`).
        for proj in db.projects().list_projects().await? {
            if proj.trust_status != StoredTrustStatus::Trusted {
                continue;
            }
            scheduler.register_project(hydrated_project_registration(&paths, proj));
        }
        for bot in db.bots().list_all_bots().await? {
            if bot.trust_status != StoredTrustStatus::Trusted {
                continue;
            }
            scheduler.register_bot(
                bot.scope_project_id,
                bot.bot_id,
                bot.manifest,
                Some(PathBuf::from(bot.workspace_path)),
            );
        }

        // Checks every pinned config now (it can change while the app is closed), then follows
        // edits made outside Bot Swarm (`SEC-S2`, `T1.5`).
        let registrar_paths = paths.clone();
        let register_project: ProjectRegistrar = Arc::new(move |proj| {
            let paths = registrar_paths.clone();
            Box::pin(async move { hydrated_project_registration(&paths, proj) })
        });
        let config_monitor = match ConfigTrustMonitor::start(
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&scheduler),
            register_project,
        )
        .await
        {
            Ok(monitor) => Some(Arc::new(monitor)),
            Err(err) => {
                tracing::warn!(error = %err, "config file watcher did not start");
                None
            }
        };

        // The tray's *Pause All Bots & Triggers* flag. It is the scheduler's own flag, shared
        // with every trigger engine: one switch stops triggers, new turns and group chat wakes
        // (review-3 R22).
        let paused_flag = scheduler.pause_flag();
        let triggers = bs_runtime::trigger_host::TriggerHost::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&world_hub),
            Arc::clone(&scheduler),
            Arc::clone(&policy_gate),
            Arc::clone(&paused_flag),
        );

        let group_chat = Arc::new(GroupChatRouter::new(
            node_id,
            db.clone(),
            Arc::clone(&world_hub),
            policy_gate,
        ));
        // Registered Bots join their scope's channels; woken Bots get chat turns (`T3.3`).
        group_chat.attach_scheduler(&scheduler);

        let overlay = OverlayResolver::from_app_paths(&paths);
        let snapshots = PackageSnapshotManager::new(db.clone(), &overlay.local_dir);
        let approval_gate = Arc::new(ApprovalGate::new(
            db.clone(),
            Arc::clone(&world_hub),
            overlay.clone(),
        ));
        // The runtime's registry also holds the tools and catalogs of logic plugins.
        let registry = Arc::new(
            agent_runtime
                .as_ref()
                .map(|runtime| runtime.extension_registry())
                .unwrap_or_else(ExtensionRegistry::new),
        );

        // Restart recovery: requeue / fail sessions interrupted by the previous shutdown.
        match &agent_runtime {
            Some(runtime) => {
                runtime
                    .start(
                        &scheduler,
                        Some(Arc::clone(&group_chat)),
                        Some(Arc::clone(&approval_gate)),
                    )
                    .await?;
            }
            None => {
                scheduler.recover_interrupted_sessions().await?;
                group_chat.replay_pending_wakes().await?;
            }
        }
        let integrations = bs_runtime::integrations::IntegrationService::new(
            db.clone(),
            Arc::clone(providers.store()),
            Arc::clone(triggers.integrations()),
            agent_runtime
                .as_ref()
                .and_then(|runtime| runtime.vault_http()),
        );
        // After recovery: loads the triggers of every trusted Bot and starts the timer loop.
        triggers
            .start(bs_runtime::trigger_host::TriggerHostOptions {
                run_timer_loop: true,
                // Tests with an injected executor do not listen to the OS.
                watch_os_events: agent_runtime.is_some(),
            })
            .await;
        integrations.apply().await;

        let saved_positions = load_window_positions(&paths.home_dir().join(WINDOW_POSITIONS_FILE));
        Ok(Self {
            _home_lock: home_lock,
            paths,
            db,
            world_hub,
            scheduler,
            group_chat,
            approval_gate,
            overlay,
            snapshots,
            registry,
            config_trust: ConfigTrustVerifier,
            config_monitor,
            paused_flag,
            upstream_prs: crate::upstream_pr_commands::UpstreamPrQueue::default(),
            triggers,
            integrations,
            active_skin_id: Arc::new(RwLock::new(DEFAULT_SKIN_ID.to_owned())),
            main_skin_tainted: Arc::new(AtomicBool::new(false)),
            main_skin_ran_override: Arc::new(AtomicBool::new(false)),
            sdk_dist_dir,
            hit_test_state: Arc::new(RwLock::new(HitTestState::default())),
            window_positions: Arc::new(RwLock::new(saved_positions)),
            window_positions_dirty: Arc::new(AtomicBool::new(false)),
            worktree_manager,
            biometric_verifier,
            scrubber,
            agent_runtime,
            providers,
            ssh_keys,
            github_tokens,
        })
    }

    /// Returns the currently selected skin package ID.
    pub fn active_skin_id(&self) -> String {
        self.active_skin_id
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Updates the active skin package ID.
    ///
    /// Activating any skin that is not first-party taints the `main-skin` WebView for the rest
    /// of this process lifetime (see [`Self::main_skin_tainted`]).
    pub fn set_active_skin_id(&self, skin_id: String) {
        if !self.is_first_party_skin(&skin_id) {
            self.main_skin_tainted.store(true, Ordering::SeqCst);
        }
        let mut guard = self
            .active_skin_id
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = skin_id;
    }

    /// Returns `true` once a non-first-party skin has been active in `main-skin` this session.
    pub fn main_skin_tainted(&self) -> bool {
        self.main_skin_tainted.load(Ordering::SeqCst)
    }

    /// Returns `true` if `skin_id` resolves to a first-party skin: a `bundled.*` package served
    /// from `bundled/`, or a user-approved `packages/local/` override of such a bundled package.
    ///
    /// An `installed/` package can never be first-party, even if it claims a `bundled.*` id.
    pub fn is_first_party_skin(&self, skin_id: &str) -> bool {
        if !skin_id.starts_with(bs_core::RESERVED_BUNDLED_PREFIX) {
            return false;
        }
        let Ok(Some(pkg)) = self.overlay.resolve(skin_id) else {
            return false;
        };
        match pkg.layer {
            PackageLayer::Bundled => true,
            PackageLayer::Local => matches!(
                self.overlay
                    .resolve_in_layer(PackageLayer::Bundled, skin_id),
                Ok(Some(_))
            ),
            PackageLayer::Installed => false,
        }
    }

    /// Resolves the filesystem directory of the active skin via 3-layer [`OverlayResolver`].
    ///
    /// The `skin://` handler calls this for every file it serves to `main-skin`. When the
    /// directory is not in the `bundled/` layer, it records that `main-skin` now runs override
    /// code (see [`Self::main_skin_ran_override`]).
    pub fn active_skin_dir(&self) -> PathBuf {
        let skin_id = self.active_skin_id();
        for id in [skin_id.as_str(), DEFAULT_SKIN_ID] {
            if let Ok(Some(pkg)) = self.overlay.resolve(id) {
                if pkg.layer != PackageLayer::Bundled {
                    self.main_skin_ran_override.store(true, Ordering::SeqCst);
                }
                return pkg.path;
            }
        }
        self.overlay.bundled_dir.join(DEFAULT_SKIN_ID)
    }

    /// Returns `true` if `main-skin` may be running code that is not the bundled copy: the
    /// active skin resolves to a non-bundled layer now, or such files were served earlier this
    /// session (review-3 S-M9).
    pub fn main_skin_runs_override(&self) -> bool {
        if self.main_skin_ran_override.load(Ordering::SeqCst) {
            return true;
        }
        !matches!(
            self.overlay.resolve(&self.active_skin_id()),
            Ok(Some(pkg)) if pkg.layer == PackageLayer::Bundled
        )
    }

    /// Looks up a skin package manifest via [`OverlayResolver`].
    pub fn resolve_skin_manifest(&self, skin_id: &str) -> Result<Option<ExtensionManifest>> {
        Ok(self.overlay.resolve(skin_id)?.map(|pkg| pkg.manifest))
    }

    /// The saved logical position of `skin_id`'s main window, if any.
    pub fn window_position(&self, skin_id: &str) -> Option<[f64; 2]> {
        self.window_positions
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(skin_id)
            .copied()
    }

    /// Remembers where the user moved the active skin's window and saves it (debounced, so a
    /// drag writes the file once).
    pub fn remember_window_position(&self, skin_id: &str, position: [f64; 2]) {
        if !position.iter().all(|v| v.is_finite()) {
            return;
        }
        self.window_positions
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(skin_id.to_owned(), position);
        if self.window_positions_dirty.swap(true, Ordering::SeqCst) {
            return;
        }
        let positions = Arc::clone(&self.window_positions);
        let dirty = Arc::clone(&self.window_positions_dirty);
        let path = self.paths.home_dir().join(WINDOW_POSITIONS_FILE);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            dirty.store(false, Ordering::SeqCst);
            let snapshot = positions.read().unwrap_or_else(|p| p.into_inner()).clone();
            if let Err(err) = save_window_positions(&path, &snapshot) {
                tracing::warn!(error = %err, "could not save window positions");
            }
        });
    }

    /// Returns `true` if all bots and triggers are globally paused.
    pub fn is_paused(&self) -> bool {
        self.paused_flag.load(Ordering::SeqCst)
    }

    /// Toggles the global pause flag and returns the new state.
    pub fn toggle_paused(&self) -> bool {
        let prev = self.paused_flag.fetch_xor(true, Ordering::SeqCst);
        !prev
    }
}

/// Builds the production agent runtime (CLI harnesses in the kernel sandbox, API harnesses
/// with Keychain-backed key leases, Core MCP server at `~/.bot-swarm/run/mcp.sock`).
fn build_agent_runtime(
    config: RuntimeConfig,
    node_id: &NodeId,
    db: &StorageDb,
    world_hub: &Arc<WorldHub>,
    policy_gate: &Arc<dyn PolicyGate>,
    store: &Arc<TrackedSecretStore>,
    providers: Arc<ProviderAuth>,
) -> AgentRuntime {
    // Rebuilt only after the store changed, so the Keychain is not read on every turn.
    let scrub_source = Arc::clone(store);
    let scrubber_provider: ScrubberProvider = Arc::new(move || scrub_source.scrubber());
    AgentRuntime::new(
        config,
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(world_hub),
            policy_gate: Arc::clone(policy_gate),
            scrubber: Arc::clone(&scrubber_provider),
            sandbox: SandboxChoice::AutoDetect,
            api: desktop_api_deps(store),
            runner_override: None,
            providers: Some(providers),
        },
    )
}

/// The app secret store: Bot Swarm's own Keychain items (`dev.botswarm.vault`) on macOS.
///
/// Agents never reach the Keychain (the kernel sandbox blocks it); Core reads a provider
/// credential here and hands only that value to the sandboxed CLI.
#[cfg(target_os = "macos")]
fn desktop_secret_store() -> Arc<TrackedSecretStore> {
    Arc::new(TrackedSecretStore::new(Arc::new(
        bs_vault::MacOsKeychainStore::new(),
    )))
}

#[cfg(not(target_os = "macos"))]
fn desktop_secret_store() -> Arc<TrackedSecretStore> {
    Arc::new(TrackedSecretStore::new(Arc::new(
        bs_vault::InMemorySecretStore::new(),
    )))
}

/// API harness plumbing over the same store: key leases and the vault HTTP client.
fn desktop_api_deps(store: &Arc<TrackedSecretStore>) -> Option<ApiHarnessDeps> {
    let leases = Arc::new(bs_vault::SecretLeaseManager::new(
        Arc::clone(store) as Arc<dyn bs_vault::SecretStore>
    ));
    let transport = match bs_vault::ReqwestTransport::new() {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(error = %err, "API harnesses disabled: HTTP transport init failed");
            return None;
        }
    };
    let http_client = Arc::new(bs_vault::VaultHttpClient::new(
        Arc::clone(&leases),
        Arc::clone(store) as Arc<dyn ScrubberSource>,
        Arc::new(transport),
    ));
    Some(ApiHarnessDeps {
        http_client,
        leases,
    })
}

/// File in the Bot Swarm home that keeps the main window position of each skin.
pub const WINDOW_POSITIONS_FILE: &str = "window-positions.json";

/// Reads saved window positions; an absent or unreadable file gives none.
pub fn load_window_positions(path: &Path) -> HashMap<String, [f64; 2]> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<HashMap<String, [f64; 2]>>(&raw).ok())
        .map(|mut map| {
            map.retain(|_, pos| pos.iter().all(|v| v.is_finite()));
            map
        })
        .unwrap_or_default()
}

/// Writes window positions atomically.
pub fn save_window_positions(path: &Path, positions: &HashMap<String, [f64; 2]>) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(positions)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn load_or_create_node_id(node_json_path: &Path) -> Result<NodeId> {
    if node_json_path.is_file() {
        let raw = fs::read_to_string(node_json_path)?;
        if let Ok(parsed) = serde_json::from_str::<PersistedNodeIdentity>(&raw) {
            return Ok(parsed.node_id);
        }
    }
    let node_id = NodeId::new_ulid();
    if let Some(parent) = node_json_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(&PersistedNodeIdentity {
        node_id: node_id.clone(),
    })?;
    fs::write(node_json_path, json)?;
    Ok(node_id)
}

fn hostname_or_default() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "local-mac".to_owned())
}
