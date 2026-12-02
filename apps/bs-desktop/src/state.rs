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
use bs_proto::{NodeId, PolicyGate, SessionId, WorldNode};
use bs_sandbox::{TaskWorktree, WorktreeManager};
use bs_storage::{AppPaths, ConfigTrustVerifier, StorageDb, StoredTrustStatus};
use bs_vault::SecretScrubber;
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

/// Default bundled safe-mode skin package ID (`FR-U14`).
pub const DEFAULT_SKIN_ID: &str = "bundled.skin-classic-dashboard";

#[derive(Debug, Serialize, Deserialize)]
struct PersistedNodeIdentity {
    node_id: NodeId,
}

/// Default lightweight [`SessionExecutor`] used by the desktop host when no external harness
/// overrides it.
#[derive(Debug, Default)]
pub struct DefaultDesktopExecutor;

impl SessionExecutor for DefaultDesktopExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Ok(SessionTurnResult::failed("session cancelled"));
            }
            let summary = format!(
                "[desktop-host] processed `{}` ({})",
                ctx.title,
                ctx.kind.as_str()
            );
            Ok(SessionTurnResult::completed(summary))
        })
    }
}

/// Shared state managed by Tauri and passed to all IPC commands, protocol handlers, and tray actions.
pub struct DesktopHostState {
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
    pub paused_flag: Arc<AtomicBool>,
    pub active_skin_id: Arc<RwLock<String>>,
    /// Set once a non-first-party skin has been active in the `main-skin` WebView during this
    /// process lifetime. Skin switches reuse the same WebView, so the old skin's document can
    /// outlive the switch; once tainted, `main-skin` is never treated as first-party again
    /// until restart (`SEC-U1`).
    pub main_skin_tainted: Arc<AtomicBool>,
    pub sdk_dist_dir: PathBuf,
    pub hit_test_state: Arc<RwLock<HitTestState>>,
    pub window_positions: Arc<RwLock<HashMap<String, [f64; 2]>>>,
    pub worktree_manager: Arc<WorktreeManager>,
    pub worktrees: Arc<RwLock<HashMap<SessionId, TaskWorktree>>>,
    pub biometric_verifier: Arc<dyn BiometricVerifier>,
    pub scrubber: Arc<RwLock<SecretScrubber>>,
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
    /// Initializes all Core, Storage, Plugin, and Desktop Host subsystems using production defaults.
    pub async fn init(paths: AppPaths, sdk_dist_dir: PathBuf) -> Result<Self> {
        Self::init_with_deps(
            paths,
            sdk_dist_dir,
            Arc::new(DefaultDesktopExecutor),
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
        paths.ensure_base_dirs().await?;
        let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;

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
            let repo_root = proj.repo_path.as_ref().map(PathBuf::from);
            let worktrees_base_dir = repo_root
                .as_ref()
                .map(|r| r.join(".bot-swarm").join("worktrees"));
            scheduler.register_project(bs_core::RegisteredProject {
                project_id: proj.project_id,
                name: proj.name,
                manifest: proj.manifest,
                repo_root,
                worktrees_base_dir,
            });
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

        let group_chat = Arc::new(GroupChatRouter::new(
            node_id,
            db.clone(),
            Arc::clone(&world_hub),
            policy_gate,
        ));

        let overlay = OverlayResolver::from_app_paths(&paths);
        let snapshots = PackageSnapshotManager::new(db.clone(), &overlay.local_dir);
        let approval_gate = Arc::new(ApprovalGate::new(
            db.clone(),
            Arc::clone(&world_hub),
            overlay.clone(),
        ));
        let registry = Arc::new(ExtensionRegistry::new());
        let scrubber = SecretScrubber::empty();

        Ok(Self {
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
            paused_flag: Arc::new(AtomicBool::new(false)),
            active_skin_id: Arc::new(RwLock::new(DEFAULT_SKIN_ID.to_owned())),
            main_skin_tainted: Arc::new(AtomicBool::new(false)),
            sdk_dist_dir,
            hit_test_state: Arc::new(RwLock::new(HitTestState::default())),
            window_positions: Arc::new(RwLock::new(HashMap::new())),
            worktree_manager,
            worktrees: Arc::new(RwLock::new(HashMap::new())),
            biometric_verifier,
            scrubber: Arc::new(RwLock::new(scrubber)),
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
    pub fn active_skin_dir(&self) -> PathBuf {
        let skin_id = self.active_skin_id();
        if let Ok(Some(pkg)) = self.overlay.resolve(&skin_id) {
            return pkg.path;
        }
        if let Ok(Some(default_pkg)) = self.overlay.resolve(DEFAULT_SKIN_ID) {
            return default_pkg.path;
        }
        self.overlay.bundled_dir.join(DEFAULT_SKIN_ID)
    }

    /// Looks up a skin package manifest via [`OverlayResolver`].
    pub fn resolve_skin_manifest(&self, skin_id: &str) -> Result<Option<ExtensionManifest>> {
        Ok(self.overlay.resolve(skin_id)?.map(|pkg| pkg.manifest))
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
