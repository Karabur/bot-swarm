//! High-level Core Browser Manager (`Plan 13`):
//!
//! - 1-process-per-profile registry with per-session tab ownership.
//! - Envelope sealing (`ProfileEnvelope`) on start/stop.
//! - Structured accessibility snapshots (password fields masked) & ref-based DOM actions.
//! - Core-mediated file upload & download staging (browser never mounts Bot or user folders).
//! - Origin-verified blind credential fill (`fill_credential`, `create_and_fill_login`) and
//!   native-vault-only `capture_session`.
//! - Temporary user handover (`Owner::User` anti-shoulder-surfing lock + CDP screencast & input).

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bs_proto::{BrowserConfig, BrowserProfileScope, BrowserSecretScope};
use bs_storage::{
    canonical_profile_id, BrowserSecretPolicyRecord, BrowserTakeoverRecord, StorageDb,
    BOT_ACCESS_USE_AND_SAVE, BOT_ACCESS_USE_ONLY, TAKEOVER_STATUS_ACTIVE,
    TAKEOVER_STATUS_CANCELLED, TAKEOVER_STATUS_RETURNED,
};
use bs_vault::{
    generate_strong_password, generate_totp_code, origin_matches_url, BrowserSecretDraft,
    BrowserSecretKind, BrowserSecretMeta, BrowserSecretPayload, BrowserSecretProviderRegistry,
    SecretStore, BUILTIN_BROWSER_PROVIDER_ID,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::cdp_pipe::CdpPipeClient;
use crate::envelope::{create_private_dir, create_private_dir_tree, ProfileEnvelope};
use crate::error::{BrowserError, Result};
use crate::proxy::{validate_navigation_url, BrowserEgressProxy, BrowserProxyConfig};
use crate::runtime::{managed_chromium_policy_json, BrowserRuntime};
use crate::sandbox::{build_browser_sandbox_command, BrowserSandboxInput};

/// Maximum single file size copied into the browser upload staging area (25 MiB).
pub const MAX_BROWSER_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;

/// Who currently owns interactive control over a browser tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabControlOwner {
    Bot,
    User { request_id: String },
}

/// Screencast frame emitted to the Core-trusted takeover window (`core-browser-takeover`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeoverFrame {
    pub request_id: String,
    pub tab_id: String,
    pub jpeg_b64: String,
    pub width: u32,
    pub height: u32,
    pub url: String,
}

/// Live summary of one running browser tab shown in the main window's render stream overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLiveTab {
    pub tab_id: String,
    pub profile_id: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub url: String,
    pub title: String,
    /// `"bot"` while the Bot controls the tab, or `"user"` while the user has control.
    pub control: String,
    /// Pending or active Bot takeover request ID, if any.
    pub takeover_request_id: Option<String>,
    /// Reason provided by the Bot when requesting takeover (untrusted text).
    pub takeover_reason: Option<String>,
    /// `"pending"` or `"active"` when a Bot takeover request is open, else `None`.
    pub takeover_status: Option<String>,
    /// `true` when the browser process is suspended (resources freed, session state saved on disk)
    /// because the Bot finished browsing; `false` while Chromium is actively running.
    #[serde(default)]
    pub suspended: bool,
}

/// Snapshot of all currently running sandboxed browser tabs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserLiveState {
    pub tabs: Vec<BrowserLiveTab>,
    pub active_tab_id: Option<String>,
}

/// Live JPEG render frame emitted whenever a sandboxed browser tab is active.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserLiveFrame {
    pub tab_id: String,
    pub profile_id: String,
    pub jpeg_b64: String,
    pub width: u32,
    pub height: u32,
    pub url: String,
    pub title: String,
    pub control: String,
}

/// Interactive input event sent by the user during takeover.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TakeoverInput {
    MouseMove {
        x: f64,
        y: f64,
    },
    MouseDown {
        x: f64,
        y: f64,
        button: String,
    },
    MouseUp {
        x: f64,
        y: f64,
        button: String,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    KeyDown {
        key: String,
        code: String,
        text: Option<String>,
        modifiers: u32,
    },
    KeyUp {
        key: String,
        code: String,
        modifiers: u32,
    },
    /// Explicit user paste (Cmd+V in the trusted takeover window; Chromium never gets ambient clipboard).
    InsertText {
        text: String,
    },
    Navigate {
        url: String,
    },
    Back,
    Forward,
    Reload,
}

/// Result returned to the Bot when the user hands browser control back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeoverResolution {
    pub request_id: String,
    pub status: String,
    pub current_url: String,
    pub user_note: Option<String>,
}

/// Accessible element snapshot returned to Bots (never exposes password values).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotNode {
    pub ref_id: String,
    pub backend_dom_node_id: i64,
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_preview: Option<String>,
    pub is_password: bool,
}

/// Structured page snapshot returned by `browser.snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageSnapshot {
    pub tab_id: String,
    pub url: String,
    pub title: String,
    pub nodes: Vec<SnapshotNode>,
    /// Matching credentials (metadata only; never secret values).
    pub matching_credentials: Vec<BrowserSecretMeta>,
}

/// Summary of an active browser tab owned by a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabSummary {
    pub tab_id: String,
    pub profile_id: String,
    pub url: String,
    pub title: String,
    pub waiting_for_user: bool,
}

/// Structured Bot action executed on a tab (`browser.act`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserAction {
    Click {
        ref_id: String,
    },
    Type {
        ref_id: String,
        text: String,
        clear_first: bool,
    },
    Press {
        key: String,
    },
    Scroll {
        delta_x: f64,
        delta_y: f64,
    },
    Back,
    Forward,
    Reload,
}

/// Caller identity & context passed by Core MCP when executing a browser operation.
#[derive(Debug, Clone)]
pub struct BrowserCaller {
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    /// Core + user denied paths enforced on the browser sandbox too.
    pub denied_paths: Vec<PathBuf>,
    /// Explicitly granted local `host:port` dev servers from the session's access grants.
    pub granted_local_endpoints: BTreeSet<String>,
    /// Allowed public host patterns when `network_policy == ProxyAllowlist`.
    pub egress_allowlist: Vec<String>,
}

struct RunningProfile {
    profile_id: String,
    scope: BrowserProfileScope,
    profile_dir: PathBuf,
    active_dir: PathBuf,
    user_data_dir: PathBuf,
    uploads_dir: PathBuf,
    downloads_dir: PathBuf,
    cdp: Arc<CdpPipeClient>,
    proxy: BrowserEgressProxy,
    /// Most recent caller sandbox/proxy context, kept so a suspended tab can be woken safely.
    last_caller: Mutex<BrowserCaller>,
}

/// Saved metadata for a tab whose browser process was suspended after the Bot finished browsing.
#[derive(Clone)]
struct SuspendedTab {
    tab_id: String,
    profile_id: String,
    scope: BrowserProfileScope,
    owner_session_id: String,
    bot_id: Option<String>,
    project_id: Option<String>,
    url: String,
    title: String,
    created_order: u64,
    last_activity_order: u64,
    caller: BrowserCaller,
}

/// What [`BrowserManager::live_state`] copies from a running tab, so that it does not hold the
/// tabs lock while it waits for the live metadata.
struct RunningTabSnapshot {
    created_order: u64,
    activity_order: u64,
    tab_id: String,
    profile_id: String,
    session_id: String,
    bot_id: Option<String>,
    project_id: Option<String>,
    is_user: bool,
    meta: Arc<Mutex<TabLiveMeta>>,
}

struct TabLiveMeta {
    url: String,
    title: String,
    control: String,
    latest_frame: Option<BrowserLiveFrame>,
    /// When a Bot takeover is active on this tab, mirror frames to its `TakeoverFrame` channel.
    active_takeover: Option<(String, Arc<Mutex<Option<TakeoverFrame>>>)>,
    /// Notifies the tab's live render loop to capture a fresh frame promptly (after actions/input).
    refresh_notify: Arc<tokio::sync::Notify>,
}

struct ManagedTab {
    tab_id: String,
    profile_id: String,
    target_id: String,
    cdp_session_id: String,
    owner_session_id: String,
    bot_id: Option<String>,
    project_id: Option<String>,
    created_order: u64,
    /// Monotonic counter bumped whenever this tab is opened or interacted with.
    last_activity_order: u64,
    control: TabControlOwner,
    /// Shared metadata + latest frame updated by the tab's live screencast task.
    live_meta: Arc<Mutex<TabLiveMeta>>,
    /// Live CDP screencast loop started on `open_tab` and aborted on `close_tab`/`shutdown_profile`.
    live_screencast_task: Option<JoinHandle<()>>,
    /// Map of short ref IDs (`e1`, `e2`, ...) -> `backendDOMNodeId` from the latest snapshot.
    refs: HashMap<String, i64>,
    /// Password nodes blindly filled on the current page (masked even if page JS flips `type="text"`).
    tainted_password_nodes: BTreeSet<i64>,
}

struct ActiveTakeover {
    request_id: String,
    profile_id: String,
    tab_id: String,
    reason: String,
    is_active: bool,
    starting: bool,
    latest_frame: Arc<Mutex<Option<TakeoverFrame>>>,
    waiter: Option<oneshot::Sender<TakeoverResolution>>,
    screencast_task: Option<JoinHandle<()>>,
}

/// Core singleton managing all sandboxed browser processes, profiles, tabs, and takeovers.
pub struct BrowserManager {
    browsers_root: PathBuf,
    db: StorageDb,
    envelope: ProfileEnvelope,
    providers: Arc<BrowserSecretProviderRegistry>,
    profiles: Mutex<HashMap<String, Arc<RunningProfile>>>,
    /// Serializes concurrent `ensure_profile` launches per `profile_id` to avoid double-spawn races.
    profile_init_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    tabs: Mutex<HashMap<String, ManagedTab>>,
    /// Tabs saved when a profile is suspended after a Bot turn finishes (resources freed,
    /// session cookies/storage sealed on disk). Re-hydrated transparently on next browse/resume.
    suspended_tabs: Mutex<HashMap<String, SuspendedTab>>,
    takeovers: Mutex<HashMap<String, ActiveTakeover>>,
    next_tab_order: std::sync::atomic::AtomicU64,
    frames_tx: broadcast::Sender<TakeoverFrame>,
    live_frames_tx: broadcast::Sender<BrowserLiveFrame>,
    live_state_tx: broadcast::Sender<BrowserLiveState>,
}

impl BrowserManager {
    pub fn new(
        browsers_root: PathBuf,
        db: StorageDb,
        secret_store: Arc<dyn SecretStore>,
        providers: Arc<BrowserSecretProviderRegistry>,
    ) -> Self {
        let (frames_tx, _) = broadcast::channel(64);
        let (live_frames_tx, _) = broadcast::channel(64);
        let (live_state_tx, _) = broadcast::channel(64);
        Self {
            browsers_root,
            db,
            envelope: ProfileEnvelope::new(secret_store),
            providers,
            profiles: Mutex::new(HashMap::new()),
            profile_init_locks: Mutex::new(HashMap::new()),
            tabs: Mutex::new(HashMap::new()),
            suspended_tabs: Mutex::new(HashMap::new()),
            takeovers: Mutex::new(HashMap::new()),
            next_tab_order: std::sync::atomic::AtomicU64::new(1),
            frames_tx,
            live_frames_tx,
            live_state_tx,
        }
    }

    /// Startup crash recovery: cancels any orphaned `'pending'`/`'active'` takeover rows from a
    /// previous run and wipes any unsealed plaintext directories left under `browsers/active/`.
    pub async fn recover_on_startup(&self) {
        if let Err(err) = self
            .db
            .browser()
            .cancel_all_pending_takeovers("core_startup")
            .await
        {
            tracing::warn!(error = %err, "failed to cancel orphaned browser takeovers on startup");
        }
        let active_root = self.browsers_root.join("active");
        let profiles_root = self.browsers_root.join("profiles");
        let envelope = self.envelope.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(entries) = fs::read_dir(&active_root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(meta) = fs::symlink_metadata(&path) {
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            let _ = fs::remove_file(&path);
                        } else {
                            let _ = fs::remove_dir_all(&path);
                        }
                    }
                }
            }
            // Also sweep any stale suspended ephemeral profiles left behind by a crash.
            if let Ok(entries) = fs::read_dir(&profiles_root) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name_str) = name.to_str() else {
                        continue;
                    };
                    if !name_str.starts_with("prof_ephem_") {
                        continue;
                    }
                    let path = entry.path();
                    let _ = envelope.delete_profile_state(name_str, &path);
                    let _ = fs::remove_dir_all(&path);
                }
            }
        })
        .await;
    }

    /// Subscribes to live screencast frames emitted during user takeover.
    pub fn subscribe_takeover_frames(&self) -> broadcast::Receiver<TakeoverFrame> {
        self.frames_tx.subscribe()
    }

    /// Subscribes to live render stream frames for all running browser tabs.
    pub fn subscribe_live_frames(&self) -> broadcast::Receiver<BrowserLiveFrame> {
        self.live_frames_tx.subscribe()
    }

    /// Subscribes to live browser state updates (tab open/navigate/close/control/stop).
    pub fn subscribe_live_state(&self) -> broadcast::Receiver<BrowserLiveState> {
        self.live_state_tx.subscribe()
    }

    /// Returns the current live state of all running sandboxed browser tabs.
    pub async fn live_state(&self) -> BrowserLiveState {
        let takeovers_by_tab: HashMap<String, (String, String, bool)> = {
            let guard = self.takeovers.lock().await;
            guard
                .values()
                .map(|t| {
                    (
                        t.tab_id.clone(),
                        (t.request_id.clone(), t.reason.clone(), t.is_active),
                    )
                })
                .collect()
        };
        let running_snapshot: Vec<RunningTabSnapshot> = {
            let guard = self.tabs.lock().await;
            guard
                .values()
                .map(|t| RunningTabSnapshot {
                    created_order: t.created_order,
                    activity_order: t.last_activity_order,
                    tab_id: t.tab_id.clone(),
                    profile_id: t.profile_id.clone(),
                    session_id: t.owner_session_id.clone(),
                    bot_id: t.bot_id.clone(),
                    project_id: t.project_id.clone(),
                    is_user: matches!(t.control, TabControlOwner::User { .. }),
                    meta: Arc::clone(&t.live_meta),
                })
                .collect()
        };
        let suspended_snapshot: Vec<SuspendedTab> = {
            let guard = self.suspended_tabs.lock().await;
            guard.values().cloned().collect()
        };

        let mut entries: Vec<(u64, u64, BrowserLiveTab)> =
            Vec::with_capacity(running_snapshot.len() + suspended_snapshot.len());
        for RunningTabSnapshot {
            created_order,
            activity_order,
            tab_id,
            profile_id,
            session_id,
            bot_id,
            project_id,
            is_user,
            meta,
        } in running_snapshot
        {
            let (url, title) = {
                let m = meta.lock().await;
                (m.url.clone(), m.title.clone())
            };
            let takeover = takeovers_by_tab.get(&tab_id);
            let (takeover_request_id, takeover_reason, takeover_status, takeover_pending) =
                match takeover {
                    Some((req_id, reason, active)) => (
                        Some(req_id.clone()),
                        Some(reason.clone()),
                        Some(if *active { "active" } else { "pending" }.to_owned()),
                        !*active,
                    ),
                    None => (None, None, None, false),
                };
            let user_has_control = is_user && !takeover_pending;
            entries.push((
                created_order,
                activity_order,
                BrowserLiveTab {
                    tab_id,
                    profile_id,
                    session_id,
                    bot_id,
                    project_id,
                    url,
                    title,
                    control: if user_has_control { "user" } else { "bot" }.to_owned(),
                    takeover_request_id,
                    takeover_reason,
                    takeover_status,
                    suspended: false,
                },
            ));
        }
        for s in suspended_snapshot {
            entries.push((
                s.created_order,
                s.last_activity_order,
                BrowserLiveTab {
                    tab_id: s.tab_id,
                    profile_id: s.profile_id,
                    session_id: s.owner_session_id,
                    bot_id: s.bot_id,
                    project_id: s.project_id,
                    url: s.url,
                    title: s.title,
                    control: "bot".to_owned(),
                    takeover_request_id: None,
                    takeover_reason: None,
                    takeover_status: None,
                    suspended: true,
                },
            ));
        }

        entries.sort_by_key(|item| item.0);
        // Prefer any running tab actively controlled by the user, else the most recently active
        // running tab, else the most recently active suspended tab.
        let active_tab_id = entries
            .iter()
            .filter(|(_, _, t)| !t.suspended && t.control == "user")
            .max_by_key(|(_, act, _)| *act)
            .or_else(|| {
                entries
                    .iter()
                    .filter(|(_, _, t)| !t.suspended)
                    .max_by_key(|(_, act, _)| *act)
            })
            .or_else(|| entries.iter().max_by_key(|(_, act, _)| *act))
            .map(|(_, _, t)| t.tab_id.clone());
        let tabs = entries.into_iter().map(|(_, _, t)| t).collect();
        BrowserLiveState {
            tabs,
            active_tab_id,
        }
    }

    async fn emit_live_state(&self) {
        let state = self.live_state().await;
        let _ = self.live_state_tx.send(state);
    }

    /// Returns the latest live render frame for `tab_id`, capturing one on demand if none yet.
    pub async fn current_live_frame(&self, tab_id: &str) -> Result<BrowserLiveFrame> {
        let (profile_id, cdp_sid, meta, control) = {
            let guard = self.tabs.lock().await;
            let tab = guard
                .get(tab_id)
                .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
            (
                tab.profile_id.clone(),
                tab.cdp_session_id.clone(),
                Arc::clone(&tab.live_meta),
                if matches!(tab.control, TabControlOwner::User { .. }) {
                    "user".to_owned()
                } else {
                    "bot".to_owned()
                },
            )
        };
        if let Some(existing) = meta.lock().await.latest_frame.clone() {
            return Ok(existing);
        }
        let profile = self.get_running_profile(&profile_id).await?;
        let frame =
            capture_live_frame(&profile.cdp, &cdp_sid, tab_id, &profile_id, &control).await?;
        {
            let mut m = meta.lock().await;
            m.url = frame.url.clone();
            m.title = frame.title.clone();
            m.latest_frame = Some(frame.clone());
        }
        Ok(frame)
    }

    /// Gives the user interactive control of `tab_id` (activating a pending Bot takeover request
    /// if one exists on that tab, or starting a proactive user control session). Wakes the tab
    /// first if its browser profile was suspended.
    pub async fn take_control(&self, tab_id: &str, actor: &str) -> Result<BrowserLiveTab> {
        if self.suspended_tabs.lock().await.contains_key(tab_id) {
            let _ = self.wake_suspended_tab(tab_id, None, false).await?;
        }
        // If this tab already has a Bot-requested takeover, activate it via `start_takeover`.
        let pending_req_id = {
            let guard = self.takeovers.lock().await;
            guard
                .values()
                .find(|t| t.tab_id == tab_id)
                .map(|t| t.request_id.clone())
        };
        if let Some(req_id) = pending_req_id {
            let _ = self.start_takeover(&req_id, actor).await?;
        } else {
            let (meta, profile_id, target_id) = {
                let mut guard = self.tabs.lock().await;
                let tab = guard
                    .get_mut(tab_id)
                    .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
                tab.last_activity_order = self
                    .next_tab_order
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if !matches!(tab.control, TabControlOwner::User { .. }) {
                    tab.control = TabControlOwner::User {
                        request_id: format!(
                            "manual_{}",
                            ulid::Ulid::new().to_string().to_lowercase()
                        ),
                    };
                }
                (
                    Arc::clone(&tab.live_meta),
                    tab.profile_id.clone(),
                    tab.target_id.clone(),
                )
            };
            meta.lock().await.control = "user".to_owned();
            if let Ok(profile) = self.get_running_profile(&profile_id).await {
                let _ = profile
                    .cdp
                    .send(
                        "Target.activateTarget",
                        json!({ "targetId": target_id }),
                        None,
                    )
                    .await;
            }
            self.emit_live_state().await;
        }
        let state = self.live_state().await;
        state
            .tabs
            .into_iter()
            .find(|t| t.tab_id == tab_id)
            .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))
    }

    /// Releases user control of `tab_id` back to the Bot (resolving any Bot takeover request
    /// waiting on this tab, or clearing a proactive manual control lock).
    pub async fn release_control(
        &self,
        tab_id: &str,
        cancelled: bool,
        user_note: Option<String>,
        actor: &str,
    ) -> Result<BrowserLiveState> {
        let active_req_id = {
            let guard = self.takeovers.lock().await;
            guard
                .values()
                .find(|t| t.tab_id == tab_id)
                .map(|t| t.request_id.clone())
        };
        if let Some(req_id) = active_req_id {
            let _ = self
                .finish_takeover(&req_id, cancelled, user_note, actor)
                .await?;
            return Ok(self.live_state().await);
        }

        let meta_opt = {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.control = TabControlOwner::Bot;
                tab.tainted_password_nodes.clear();
                Some(Arc::clone(&tab.live_meta))
            } else {
                None
            }
        };
        if let Some(meta) = meta_opt {
            meta.lock().await.control = "bot".to_owned();
        }
        self.emit_live_state().await;
        Ok(self.live_state().await)
    }

    /// Forwards one user input event into `tab_id` while the user holds control.
    pub async fn send_tab_input(&self, tab_id: &str, input: TakeoverInput) -> Result<()> {
        let control_req_id = {
            let guard = self.tabs.lock().await;
            let tab = guard
                .get(tab_id)
                .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
            match &tab.control {
                TabControlOwner::User { request_id } => Some(request_id.clone()),
                TabControlOwner::Bot => None,
            }
        };
        let Some(req_id) = control_req_id else {
            return Err(BrowserError::PolicyDenied(format!(
                "tab `{tab_id}` is not under user control; click Take Control first"
            )));
        };
        // If this lock belongs to a Bot-requested takeover, require it to be explicitly started.
        if let Some(takeover) = self.takeovers.lock().await.get(&req_id) {
            if !takeover.is_active {
                return Err(BrowserError::PolicyDenied(format!(
                    "takeover `{req_id}` is pending; click Take Control first"
                )));
            }
        }
        let (profile, cdp_sid, refresh_notify) = {
            let guard = self.tabs.lock().await;
            let tab = guard
                .get(tab_id)
                .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
            let meta = Arc::clone(&tab.live_meta);
            drop(guard);
            let notify = Arc::clone(&meta.lock().await.refresh_notify);
            let (profile, cdp_sid) = self.tab_profile_and_cdp(tab_id).await?;
            (profile, cdp_sid, notify)
        };
        dispatch_cdp_input(&profile.cdp, &cdp_sid, input).await?;
        refresh_notify.notify_one();
        Ok(())
    }

    /// Wakes a suspended browser tab (triggered when the user clicks the grayed-out minimized
    /// browser icon), restoring its saved encrypted session state and live preview stream.
    pub async fn resume_tab(&self, tab_id: &str) -> Result<BrowserLiveState> {
        if self.suspended_tabs.lock().await.contains_key(tab_id) {
            let _ = self.wake_suspended_tab(tab_id, None, false).await?;
            return Ok(self.live_state().await);
        }
        let target_opt = {
            let mut guard = self.tabs.lock().await;
            guard.get_mut(tab_id).map(|tab| {
                tab.last_activity_order = self
                    .next_tab_order
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (
                    tab.profile_id.clone(),
                    tab.target_id.clone(),
                    Arc::clone(&tab.live_meta),
                )
            })
        };
        if let Some((profile_id, target_id, meta)) = target_opt {
            if let Ok(profile) = self.get_running_profile(&profile_id).await {
                let _ = profile
                    .cdp
                    .send(
                        "Target.activateTarget",
                        json!({ "targetId": target_id }),
                        None,
                    )
                    .await;
            }
            meta.lock().await.refresh_notify.notify_one();
            self.emit_live_state().await;
            return Ok(self.live_state().await);
        }
        Err(BrowserError::TargetNotFound(tab_id.to_owned()))
    }

    /// Suspends all browser tabs owned by `session_id` when its Bot turn completes:
    /// saves tab metadata in memory, seals the Chromium profile's cookies & web storage into
    /// encrypted `state.enc`, and shuts down Chromium + the egress proxy to free resources.
    ///
    /// Profiles with an active/pending user takeover or another session still actively running
    /// are left running so user interaction and concurrent Bot turns are never interrupted.
    pub async fn suspend_session(&self, session_id: &str) {
        let profile_ids: Vec<String> = {
            let guard = self.tabs.lock().await;
            let mut set = BTreeSet::new();
            for tab in guard.values() {
                if tab.owner_session_id == session_id {
                    set.insert(tab.profile_id.clone());
                }
            }
            set.into_iter().collect()
        };
        if profile_ids.is_empty() {
            return;
        }

        let mut changed = false;
        for profile_id in profile_ids {
            let lock = self.profile_lock(&profile_id).await;
            let _guard = lock.lock().await;

            // Never suspend a profile while the user holds control or has a pending takeover.
            let has_takeover = {
                let takeovers = self.takeovers.lock().await;
                takeovers.values().any(|t| t.profile_id == profile_id)
            };
            let has_user_control = {
                let tabs = self.tabs.lock().await;
                tabs.values().any(|t| {
                    t.profile_id == profile_id && matches!(t.control, TabControlOwner::User { .. })
                })
            };
            if has_takeover || has_user_control {
                continue;
            }

            let other_session_active = {
                let tabs = self.tabs.lock().await;
                tabs.values()
                    .any(|t| t.profile_id == profile_id && t.owner_session_id != session_id)
            };

            let running_opt = if other_session_active {
                self.profiles.lock().await.get(&profile_id).cloned()
            } else {
                self.profiles.lock().await.remove(&profile_id)
            };
            let Some(running) = running_opt else {
                continue;
            };
            let saved_caller = running.last_caller.lock().await.clone();

            let removed_tabs: Vec<ManagedTab> = {
                let mut tabs = self.tabs.lock().await;
                let ids: Vec<String> = tabs
                    .iter()
                    .filter(|(_, t)| {
                        t.profile_id == profile_id
                            && (!other_session_active || t.owner_session_id == session_id)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                ids.into_iter().filter_map(|id| tabs.remove(&id)).collect()
            };
            if removed_tabs.is_empty() {
                if !other_session_active {
                    self.profiles.lock().await.insert(profile_id, running);
                }
                continue;
            }

            let mut suspended_batch = Vec::with_capacity(removed_tabs.len());
            for tab in removed_tabs {
                if let Some(task) = tab.live_screencast_task {
                    task.abort();
                }
                let (url, title) = {
                    let m = tab.live_meta.lock().await;
                    (m.url.clone(), m.title.clone())
                };
                if other_session_active {
                    let _ = running
                        .cdp
                        .send("Page.stopScreencast", json!({}), Some(&tab.cdp_session_id))
                        .await;
                    let _ = running
                        .cdp
                        .send(
                            "Target.closeTarget",
                            json!({ "targetId": tab.target_id }),
                            None,
                        )
                        .await;
                }
                suspended_batch.push(SuspendedTab {
                    tab_id: tab.tab_id,
                    profile_id: tab.profile_id,
                    scope: running.scope,
                    owner_session_id: tab.owner_session_id,
                    bot_id: tab.bot_id,
                    project_id: tab.project_id,
                    url,
                    title,
                    created_order: tab.created_order,
                    last_activity_order: tab.last_activity_order,
                    caller: saved_caller.clone(),
                });
            }

            if !other_session_active {
                // Gracefully close Chromium so SQLite Cookies & LocalStorage flush before sealing.
                running.cdp.shutdown().await;
                let env = self.envelope.clone();
                let pid = running.profile_id.clone();
                let udir = running.user_data_dir.clone();
                let pdir = running.profile_dir.clone();
                if let Err(err) =
                    tokio::task::spawn_blocking(move || env.seal_from(&pid, &udir, &pdir))
                        .await
                        .map_err(|e| BrowserError::Envelope(format!("seal join error: {e}")))
                        .and_then(|r| r)
                {
                    tracing::warn!(
                        profile_id = %running.profile_id,
                        error = %err,
                        "failed to seal browser session state on suspend"
                    );
                }
                let _ = fs::remove_dir_all(&running.active_dir);
            }

            {
                let mut susp = self.suspended_tabs.lock().await;
                for s in suspended_batch {
                    susp.insert(s.tab_id.clone(), s);
                }
            }
            changed = true;
        }

        if changed {
            self.emit_live_state().await;
        }
    }

    /// Stops and closes all browser tabs owned by `caller.session_id` (both running and
    /// suspended). If no other session uses a touched profile, shuts down that profile completely
    /// (saving persistent cookies/storage or wiping ephemeral state) and dismisses its UI state.
    pub async fn stop_for_caller(&self, caller: &BrowserCaller) -> Result<usize> {
        // Identify every profile touched by this caller's running or suspended tabs.
        let mut touched_profiles = BTreeSet::new();
        {
            let tabs = self.tabs.lock().await;
            for tab in tabs.values() {
                if tab.owner_session_id == caller.session_id {
                    touched_profiles.insert(tab.profile_id.clone());
                }
            }
        }
        {
            let susp = self.suspended_tabs.lock().await;
            for tab in susp.values() {
                if tab.owner_session_id == caller.session_id {
                    touched_profiles.insert(tab.profile_id.clone());
                }
            }
        }
        // Refuse to stop a profile that is currently locked in user takeover.
        for pid in &touched_profiles {
            self.require_profile_not_in_takeover(pid).await?;
        }

        let removed_running: Vec<ManagedTab> = {
            let mut tabs = self.tabs.lock().await;
            let ids: Vec<String> = tabs
                .iter()
                .filter(|(_, t)| t.owner_session_id == caller.session_id)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| tabs.remove(&id)).collect()
        };
        let removed_suspended: Vec<SuspendedTab> = {
            let mut susp = self.suspended_tabs.lock().await;
            let ids: Vec<String> = susp
                .iter()
                .filter(|(_, t)| t.owner_session_id == caller.session_id)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| susp.remove(&id)).collect()
        };
        let closed_count = removed_running.len() + removed_suspended.len();

        for tab in removed_running {
            if let Some(task) = tab.live_screencast_task {
                task.abort();
            }
            if let Ok(profile) = self.get_running_profile(&tab.profile_id).await {
                let _ = profile
                    .cdp
                    .send("Page.stopScreencast", json!({}), Some(&tab.cdp_session_id))
                    .await;
                let _ = fs::remove_dir_all(profile.uploads_dir.join(&tab.tab_id));
                let _ = profile
                    .cdp
                    .send(
                        "Target.closeTarget",
                        json!({ "targetId": tab.target_id }),
                        None,
                    )
                    .await;
            }
        }

        for pid in touched_profiles {
            let still_used = {
                let tabs = self.tabs.lock().await;
                let susp = self.suspended_tabs.lock().await;
                tabs.values().any(|t| t.profile_id == pid)
                    || susp.values().any(|t| t.profile_id == pid)
            };
            if !still_used {
                let _ = self.shutdown_profile(&pid).await;
            }
        }
        self.emit_live_state().await;
        Ok(closed_count)
    }

    /// Stops one running browser profile (or all running profiles when `profile_id` is `None`),
    /// sealing persistent profiles and notifying live stream subscribers.
    pub async fn stop_browser(&self, profile_id: Option<&str>) -> Result<BrowserLiveState> {
        match profile_id {
            Some(pid) => {
                self.shutdown_profile(pid).await?;
            }
            None => {
                self.shutdown_all().await;
            }
        }
        let state = self.live_state().await;
        let _ = self.live_state_tx.send(state.clone());
        Ok(state)
    }

    /// Starts the continuous live render stream for a tab.
    ///
    /// Uses CDP `Page.screencastFrame` for zero-polling real-time updates whenever Chromium's
    /// compositor pushes frames, AND runs an adaptive `Page.captureScreenshot` fallback whenever
    /// `Page.screencastFrame` is silent (for example on macOS `chrome-headless-shell` under
    /// Seatbelt where `CVDisplayLink` is unavailable or after a cross-process renderer swap).
    /// Identical frames are deduplicated so idle tabs incur minimal IPC traffic.
    async fn start_tab_live_screencast(
        &self,
        profile: &Arc<RunningProfile>,
        tab_id: &str,
        cdp_sid: &str,
        meta: &Arc<Mutex<TabLiveMeta>>,
    ) {
        let mut rx = profile.cdp.subscribe_events();
        let cdp_weak = Arc::downgrade(&profile.cdp);
        let live_frames_tx = self.live_frames_tx.clone();
        let takeover_frames_tx = self.frames_tx.clone();
        let tid = tab_id.to_owned();
        let pid = profile.profile_id.clone();
        let sid_match = cdp_sid.to_owned();
        let meta_for_task = Arc::clone(meta);
        let refresh_notify = Arc::clone(&meta.lock().await.refresh_notify);

        let task = tokio::spawn(async move {
            use std::time::{Duration, Instant};

            let mut last_screencast_at = Instant::now() - Duration::from_secs(60);
            let mut last_emitted_b64 = String::new();
            let mut last_emitted_url = String::new();
            let mut last_emitted_control = String::new();

            let emit_frame =
                |frame: BrowserLiveFrame,
                 active_takeover: Option<(String, Arc<Mutex<Option<TakeoverFrame>>>)>,
                 last_b64: &mut String,
                 last_url: &mut String,
                 last_ctl: &mut String,
                 force: bool| {
                    let changed = force
                        || frame.jpeg_b64 != *last_b64
                        || frame.url != *last_url
                        || frame.control != *last_ctl;
                    if !changed {
                        return None;
                    }
                    *last_b64 = frame.jpeg_b64.clone();
                    *last_url = frame.url.clone();
                    *last_ctl = frame.control.clone();
                    let _ = live_frames_tx.send(frame.clone());
                    Some((frame, active_takeover))
                };

            let mut poll_interval = tokio::time::interval(Duration::from_millis(250));
            poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    recv_res = rx.recv() => match recv_res {
                        Ok(ev) => {
                            if ev.session_id.as_deref() != Some(sid_match.as_str()) {
                                continue;
                            }
                            if ev.method == "Page.frameNavigated" {
                                let frame_obj = ev.params.get("frame");
                                let is_top = frame_obj.and_then(|f| f.get("parentId")).is_none();
                                if is_top {
                                    if let Some(u) = frame_obj
                                        .and_then(|f| f.get("url"))
                                        .and_then(Value::as_str)
                                    {
                                        meta_for_task.lock().await.url = u.to_owned();
                                    }
                                    // Cross-process navigation can detach screencast on the old
                                    // RenderWidgetHost; re-arm screencast and capture promptly.
                                    if let Some(cdp) = cdp_weak.upgrade() {
                                        let _ = cdp
                                            .send(
                                                "Page.startScreencast",
                                                json!({
                                                    "format": "jpeg",
                                                    "quality": 70,
                                                    "maxWidth": 1280,
                                                    "maxHeight": 800,
                                                    "everyNthFrame": 1,
                                                }),
                                                Some(&sid_match),
                                            )
                                            .await;
                                    }
                                    refresh_notify.notify_one();
                                }
                                continue;
                            }
                            if ev.method == "Page.navigatedWithinDocument" {
                                if let Some(u) = ev.params.get("url").and_then(Value::as_str) {
                                    meta_for_task.lock().await.url = u.to_owned();
                                }
                                refresh_notify.notify_one();
                                continue;
                            }
                            if ev.method == "Page.loadEventFired"
                                || ev.method == "Page.domContentEventFired"
                            {
                                refresh_notify.notify_one();
                                continue;
                            }
                            if ev.method != "Page.screencastFrame" {
                                continue;
                            }
                            let Some(cdp_ack) = cdp_weak.upgrade() else {
                                break;
                            };
                            // Acknowledge screencast frame immediately so Chromium keeps producing.
                            if let Some(frame_sid) =
                                ev.params.get("sessionId").and_then(Value::as_i64)
                            {
                                let _ = cdp_ack
                                    .send(
                                        "Page.screencastFrameAck",
                                        json!({ "sessionId": frame_sid }),
                                        Some(&sid_match),
                                    )
                                    .await;
                            }
                            let Some(data) = ev.params.get("data").and_then(Value::as_str) else {
                                continue;
                            };
                            last_screencast_at = Instant::now();
                            let meta_obj = ev.params.get("metadata");
                            let width = meta_obj
                                .and_then(|m| m.get("deviceWidth"))
                                .and_then(Value::as_u64)
                                .filter(|&v| v > 0)
                                .unwrap_or(1280) as u32;
                            let height = meta_obj
                                .and_then(|m| m.get("deviceHeight"))
                                .and_then(Value::as_u64)
                                .filter(|&v| v > 0)
                                .unwrap_or(800) as u32;
                            let (url, title) = committed_url_and_title(&cdp_ack, &sid_match)
                                .await
                                .unwrap_or_default();
                            let (frame, active_takeover) = {
                                let mut m = meta_for_task.lock().await;
                                if !url.is_empty() {
                                    m.url = url.clone();
                                }
                                if !title.is_empty() {
                                    m.title = title.clone();
                                }
                                let frame = BrowserLiveFrame {
                                    tab_id: tid.clone(),
                                    profile_id: pid.clone(),
                                    jpeg_b64: data.to_owned(),
                                    width,
                                    height,
                                    url: m.url.clone(),
                                    title: m.title.clone(),
                                    control: m.control.clone(),
                                };
                                m.latest_frame = Some(frame.clone());
                                (frame, m.active_takeover.clone())
                            };
                            if let Some((f, Some((req_id, takeover_latest)))) = emit_frame(
                                frame,
                                active_takeover,
                                &mut last_emitted_b64,
                                &mut last_emitted_url,
                                &mut last_emitted_control,
                                true,
                            ) {
                                let t_frame = TakeoverFrame {
                                    request_id: req_id,
                                    tab_id: tid.clone(),
                                    jpeg_b64: f.jpeg_b64,
                                    width: f.width,
                                    height: f.height,
                                    url: f.url,
                                };
                                *takeover_latest.lock().await = Some(t_frame.clone());
                                let _ = takeover_frames_tx.send(t_frame);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    _ = refresh_notify.notified() => {
                        let Some(cdp) = cdp_weak.upgrade() else {
                            break;
                        };
                        // Short settle so the DOM/paint commit lands before capture.
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let control = meta_for_task.lock().await.control.clone();
                        if let Ok(frame) =
                            capture_live_frame(&cdp, &sid_match, &tid, &pid, &control).await
                        {
                            let active_takeover = {
                                let mut m = meta_for_task.lock().await;
                                if !frame.url.is_empty() {
                                    m.url = frame.url.clone();
                                }
                                if !frame.title.is_empty() {
                                    m.title = frame.title.clone();
                                }
                                m.latest_frame = Some(frame.clone());
                                m.active_takeover.clone()
                            };
                            if let Some((f, Some((req_id, takeover_latest)))) = emit_frame(
                                frame,
                                active_takeover,
                                &mut last_emitted_b64,
                                &mut last_emitted_url,
                                &mut last_emitted_control,
                                false,
                            ) {
                                let t_frame = TakeoverFrame {
                                    request_id: req_id,
                                    tab_id: tid.clone(),
                                    jpeg_b64: f.jpeg_b64,
                                    width: f.width,
                                    height: f.height,
                                    url: f.url,
                                };
                                *takeover_latest.lock().await = Some(t_frame.clone());
                                let _ = takeover_frames_tx.send(t_frame);
                            }
                        }
                    }
                    _ = poll_interval.tick() => {
                        let Some(cdp) = cdp_weak.upgrade() else {
                            break;
                        };
                        // Skip polling while native CDP screencast is actively pushing frames.
                        if last_screencast_at.elapsed() < Duration::from_millis(500) {
                            continue;
                        }
                        let control = meta_for_task.lock().await.control.clone();
                        if let Ok(frame) =
                            capture_live_frame(&cdp, &sid_match, &tid, &pid, &control).await
                        {
                            let active_takeover = {
                                let mut m = meta_for_task.lock().await;
                                if !frame.url.is_empty() {
                                    m.url = frame.url.clone();
                                }
                                if !frame.title.is_empty() {
                                    m.title = frame.title.clone();
                                }
                                m.latest_frame = Some(frame.clone());
                                m.active_takeover.clone()
                            };
                            if let Some((f, Some((req_id, takeover_latest)))) = emit_frame(
                                frame,
                                active_takeover,
                                &mut last_emitted_b64,
                                &mut last_emitted_url,
                                &mut last_emitted_control,
                                false,
                            ) {
                                let t_frame = TakeoverFrame {
                                    request_id: req_id,
                                    tab_id: tid.clone(),
                                    jpeg_b64: f.jpeg_b64,
                                    width: f.width,
                                    height: f.height,
                                    url: f.url,
                                };
                                *takeover_latest.lock().await = Some(t_frame.clone());
                                let _ = takeover_frames_tx.send(t_frame);
                            }
                        }
                    }
                }
            }
        });

        let _ = profile
            .cdp
            .send(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 70,
                    "maxWidth": 1280,
                    "maxHeight": 800,
                    "everyNthFrame": 1,
                }),
                Some(cdp_sid),
            )
            .await;

        let mut guard = self.tabs.lock().await;
        if let Some(tab) = guard.get_mut(tab_id) {
            if let Some(old) = tab.live_screencast_task.replace(task) {
                old.abort();
            }
        } else {
            task.abort();
        }
    }

    /// Access to the secret provider registry.
    pub fn providers(&self) -> &Arc<BrowserSecretProviderRegistry> {
        &self.providers
    }

    /// Returns `(profile_id, committed_url)` for a Bot-owned tab (for `PolicyGate` evaluation).
    pub async fn inspect_tab_context(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
    ) -> Result<(String, String)> {
        if let Some(susp) = self.suspended_tabs.lock().await.get(tab_id).cloned() {
            if susp.owner_session_id == caller.session_id {
                return Ok((susp.profile_id, susp.url));
            }
            return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
        }
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let (url, _) = committed_url_and_title(&profile.cdp, &cdp_sid)
            .await
            .unwrap_or_default();
        Ok((profile.profile_id.clone(), url))
    }

    async fn profile_lock(&self, profile_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.profile_init_locks.lock().await;
        Arc::clone(
            locks
                .entry(profile_id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Resolves effective [`BrowserConfig`] and ensures the sandboxed Chromium process for the
    /// caller's profile is running (lazy-start on first use, 1 process per profile).
    async fn ensure_profile(&self, caller: &BrowserCaller) -> Result<Arc<RunningProfile>> {
        let cfg: BrowserConfig = self
            .db
            .browser()
            .resolve_config(caller.bot_id.as_deref(), caller.project_id.as_deref())
            .await?;
        if !cfg.enabled {
            return Err(BrowserError::PolicyDenied(
                "sandboxed browser is disabled in Settings for this Bot/Project".to_owned(),
            ));
        }

        let profile_id = canonical_profile_id(
            cfg.profile_scope,
            caller.bot_id.as_deref(),
            caller.project_id.as_deref(),
            &caller.session_id,
        )?;

        // Never open a new tab or attach to a profile that is currently locked in user takeover.
        self.require_profile_not_in_takeover(&profile_id).await?;

        let init_lock = self.profile_lock(&profile_id).await;
        let _init_guard = init_lock.lock().await;

        {
            let guard = self.profiles.lock().await;
            if let Some(existing) = guard.get(&profile_id) {
                // Keep live proxy policy & grants synchronized with latest Settings / caller.
                existing
                    .proxy
                    .update_policy(BrowserProxyConfig {
                        policy: cfg.network_policy,
                        granted_local_endpoints: caller.granted_local_endpoints.clone(),
                        allowlist: caller.egress_allowlist.clone(),
                        authorizer: None,
                    })
                    .await;
                *existing.last_caller.lock().await = caller.clone();
                return Ok(Arc::clone(existing));
            }
        }

        let has_suspended_for_profile = {
            let susp = self.suspended_tabs.lock().await;
            susp.values().any(|t| t.profile_id == profile_id)
        };

        let runtimes_dir = self.browsers_root.join("runtimes");
        let runtime = BrowserRuntime::discover(Some(&runtimes_dir))?;
        let profile_dir = self.browsers_root.join("profiles").join(&profile_id);
        let active_dir = self.browsers_root.join("active").join(&profile_id);
        let user_data_dir = active_dir.join("user-data");
        let tmp_dir = active_dir.join("tmp");
        let uploads_dir = active_dir.join("exchange").join("uploads");
        let downloads_dir = active_dir.join("exchange").join("downloads");

        // Enforce 0o700 on browsers root and every active/profile subdirectory.
        create_private_dir(&self.browsers_root)?;
        create_private_dir_tree(&self.browsers_root, &profile_dir)?;
        // Wipe any leftover active directory before creating fresh private subdirs.
        if let Ok(meta) = fs::symlink_metadata(&active_dir) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                let _ = fs::remove_file(&active_dir);
            } else {
                let _ = fs::remove_dir_all(&active_dir);
            }
        }
        for dir in [
            &active_dir,
            &user_data_dir,
            &tmp_dir,
            &uploads_dir,
            &downloads_dir,
        ] {
            create_private_dir_tree(&self.browsers_root, dir)?;
        }
        // Write hardened managed Chromium policy JSON (read-only bound on Linux into
        // `/etc/chromium/policies/managed/bot-swarm.json` and `/etc/opt/chrome/policies/managed/`).
        let policy_bytes = serde_json::to_vec_pretty(&managed_chromium_policy_json())
            .map_err(|e| BrowserError::Sandbox(format!("policy JSON encode failed: {e}")))?;
        fs::write(active_dir.join("policies.json"), policy_bytes)?;

        // Unseal saved profile state into active_dir/user-data (for persistent profiles, or when
        // resuming a suspended ephemeral session).
        if cfg.profile_scope != BrowserProfileScope::Ephemeral || has_suspended_for_profile {
            let env = self.envelope.clone();
            let pid = profile_id.clone();
            let pdir = profile_dir.clone();
            let udir = user_data_dir.clone();
            tokio::task::spawn_blocking(move || env.unseal_into(&pid, &pdir, &udir))
                .await
                .map_err(|e| BrowserError::Envelope(format!("unseal join error: {e}")))??;
        }

        // Bind a Unix Domain Socket alongside TCP loopback for Linux `bwrap --unshare-all`
        // (short path under `/tmp` on Linux if `active_dir` exceeds 103-byte `sockaddr_un` limit).
        let proxy_uds_target = if cfg!(target_os = "linux") {
            let candidate = active_dir.join("proxy.sock");
            if candidate.as_os_str().len() <= 96 {
                Some(candidate)
            } else {
                Some(std::env::temp_dir().join(format!(
                    "bs-bproxy-{}.sock",
                    ulid::Ulid::new().to_string().to_lowercase()
                )))
            }
        } else {
            None
        };
        let proxy = BrowserEgressProxy::start_with_uds(
            BrowserProxyConfig {
                policy: cfg.network_policy,
                granted_local_endpoints: caller.granted_local_endpoints.clone(),
                allowlist: caller.egress_allowlist.clone(),
                authorizer: None,
            },
            proxy_uds_target.as_deref(),
        )
        .await?;

        let sandbox_cmd = build_browser_sandbox_command(&BrowserSandboxInput {
            runtime,
            active_dir: active_dir.clone(),
            user_data_dir: user_data_dir.clone(),
            tmp_dir,
            uploads_dir: uploads_dir.clone(),
            downloads_dir: downloads_dir.clone(),
            proxy_port: proxy.port(),
            proxy_url: proxy.proxy_url(),
            proxy_uds_path: proxy.uds_path().map(Path::to_path_buf),
            denied_paths: caller.denied_paths.clone(),
        })?;

        let cdp = Arc::new(CdpPipeClient::spawn(&sandbox_cmd).await?);
        // Verify Chromium is responsive over the pipe and configure global download sandbox.
        let _ = cdp.send("Browser.getVersion", json!({}), None).await?;
        let _ = cdp
            .send(
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "allowAndName",
                    "downloadPath": downloads_dir.to_string_lossy(),
                    "eventsEnabled": true,
                }),
                None,
            )
            .await?;

        self.db
            .browser()
            .touch_profile(
                &profile_id,
                cfg.profile_scope,
                caller.bot_id.as_deref(),
                caller.project_id.as_deref(),
            )
            .await?;

        let running = Arc::new(RunningProfile {
            profile_id: profile_id.clone(),
            scope: cfg.profile_scope,
            profile_dir,
            active_dir,
            user_data_dir,
            uploads_dir,
            downloads_dir,
            cdp,
            proxy,
            last_caller: Mutex::new(caller.clone()),
        });

        let mut guard = self.profiles.lock().await;
        guard.insert(profile_id, Arc::clone(&running));
        Ok(running)
    }

    /// Creates a new Chromium target on `profile`, enables CDP domains, sets the standard
    /// desktop viewport, activates the target so Chromium composites it live, and optionally
    /// navigates to `target_url`.
    async fn create_and_attach_tab(
        &self,
        profile: &Arc<RunningProfile>,
        target_url: Option<&str>,
    ) -> Result<(String, String, String)> {
        let created = profile
            .cdp
            .send("Target.createTarget", json!({ "url": "about:blank" }), None)
            .await?;
        let target_id = created
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Cdp("Target.createTarget missing targetId".to_owned()))?
            .to_owned();
        let attached = profile
            .cdp
            .send(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        let cdp_session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Cdp("Target.attachToTarget missing sessionId".to_owned()))?
            .to_owned();

        // Enable Page, DOM, Accessibility, and intercept OS file dialogs on `about:blank` first.
        let _ = profile
            .cdp
            .send("Page.enable", json!({}), Some(&cdp_session_id))
            .await?;
        let _ = profile
            .cdp
            .send("DOM.enable", json!({}), Some(&cdp_session_id))
            .await?;
        let _ = profile
            .cdp
            .send("Accessibility.enable", json!({}), Some(&cdp_session_id))
            .await?;
        let _ = profile
            .cdp
            .send(
                "Page.setInterceptFileChooserDialog",
                json!({ "enabled": true }),
                Some(&cdp_session_id),
            )
            .await?;
        // Default to a standard desktop viewport so modern web apps (and takeover screencasts)
        // do not render cramped 800x600 mobile/tablet layouts.
        let _ = profile
            .cdp
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": 1280,
                    "height": 800,
                    "deviceScaleFactor": 1,
                    "mobile": false,
                }),
                Some(&cdp_session_id),
            )
            .await;
        // Foreground the target so Chromium's compositor actively renders screencast frames.
        let _ = profile
            .cdp
            .send(
                "Target.activateTarget",
                json!({ "targetId": target_id }),
                None,
            )
            .await;

        let mut final_url = "about:blank".to_owned();
        if let Some(u) = target_url {
            if !u.is_empty() && u != "about:blank" {
                let _ = profile
                    .cdp
                    .send("Page.navigate", json!({ "url": u }), Some(&cdp_session_id))
                    .await?;
                final_url = u.to_owned();
            }
        }
        Ok((target_id, cdp_session_id, final_url))
    }

    /// Wakes a suspended tab by relaunching its profile (unsealing saved cookies/storage),
    /// recreating the tab under its original `tab_id`, and starting a fresh live screencast.
    async fn wake_suspended_tab(
        &self,
        tab_id: &str,
        caller_override: Option<&BrowserCaller>,
        skip_initial_navigate: bool,
    ) -> Result<(Arc<RunningProfile>, String)> {
        let suspended = self
            .suspended_tabs
            .lock()
            .await
            .get(tab_id)
            .cloned()
            .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;

        let effective_caller = caller_override.unwrap_or(&suspended.caller);
        let profile = self.ensure_profile(effective_caller).await?;

        let restore_url = if skip_initial_navigate
            || suspended.url.is_empty()
            || suspended.url == "about:blank"
        {
            None
        } else {
            validate_navigation_url(&suspended.url)
                .ok()
                .map(|u| u.to_string())
        };
        let (target_id, cdp_session_id, final_url) = self
            .create_and_attach_tab(&profile, restore_url.as_deref())
            .await?;
        if restore_url.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }

        let activity_order = self
            .next_tab_order
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let live_meta = Arc::new(Mutex::new(TabLiveMeta {
            url: final_url,
            title: suspended.title.clone(),
            control: "bot".to_owned(),
            latest_frame: None,
            active_takeover: None,
            refresh_notify: Arc::new(tokio::sync::Notify::new()),
        }));
        let managed = ManagedTab {
            tab_id: suspended.tab_id.clone(),
            profile_id: profile.profile_id.clone(),
            target_id,
            cdp_session_id: cdp_session_id.clone(),
            owner_session_id: suspended.owner_session_id,
            bot_id: suspended.bot_id,
            project_id: suspended.project_id,
            created_order: suspended.created_order,
            last_activity_order: activity_order,
            control: TabControlOwner::Bot,
            live_meta: Arc::clone(&live_meta),
            live_screencast_task: None,
            refs: HashMap::new(),
            tainted_password_nodes: BTreeSet::new(),
        };
        self.suspended_tabs.lock().await.remove(tab_id);
        self.tabs.lock().await.insert(tab_id.to_owned(), managed);

        self.start_tab_live_screencast(&profile, tab_id, &cdp_session_id, &live_meta)
            .await;
        self.emit_live_state().await;
        live_meta.lock().await.refresh_notify.notify_one();

        Ok((profile, cdp_session_id))
    }

    /// Opens a new tab owned by `caller.session_id` and optionally navigates to `url`.
    pub async fn open_tab(&self, caller: &BrowserCaller, url: Option<&str>) -> Result<TabSummary> {
        let target_url = match url {
            Some(u) if !u.trim().is_empty() => Some(validate_navigation_url(u)?.to_string()),
            _ => None,
        };
        let profile = self.ensure_profile(caller).await?;
        let (target_id, cdp_session_id, final_url) = self
            .create_and_attach_tab(&profile, target_url.as_deref())
            .await?;

        let tab_id = format!("tab_{}", ulid::Ulid::new().to_string().to_lowercase());
        let created_order = self
            .next_tab_order
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let live_meta = Arc::new(Mutex::new(TabLiveMeta {
            url: final_url.clone(),
            title: String::new(),
            control: "bot".to_owned(),
            latest_frame: None,
            active_takeover: None,
            refresh_notify: Arc::new(tokio::sync::Notify::new()),
        }));
        let managed = ManagedTab {
            tab_id: tab_id.clone(),
            profile_id: profile.profile_id.clone(),
            target_id,
            cdp_session_id: cdp_session_id.clone(),
            owner_session_id: caller.session_id.clone(),
            bot_id: caller.bot_id.clone(),
            project_id: caller.project_id.clone(),
            created_order,
            last_activity_order: created_order,
            control: TabControlOwner::Bot,
            live_meta: Arc::clone(&live_meta),
            live_screencast_task: None,
            refs: HashMap::new(),
            tainted_password_nodes: BTreeSet::new(),
        };
        self.tabs.lock().await.insert(tab_id.clone(), managed);

        self.start_tab_live_screencast(&profile, &tab_id, &cdp_session_id, &live_meta)
            .await;
        self.emit_live_state().await;
        live_meta.lock().await.refresh_notify.notify_one();

        Ok(TabSummary {
            tab_id,
            profile_id: profile.profile_id.clone(),
            url: final_url,
            title: String::new(),
            waiting_for_user: false,
        })
    }

    /// Lists all active and suspended tabs owned by `caller.session_id`.
    /// Tabs currently handed over to the user have their live URL and title redacted so Bots
    /// cannot shoulder-surf OAuth/SSO callback tokens or magic links.
    pub async fn list_tabs(&self, caller: &BrowserCaller) -> Result<Vec<TabSummary>> {
        let owned: Vec<(String, String, String, bool)> = {
            let guard = self.tabs.lock().await;
            guard
                .values()
                .filter(|t| t.owner_session_id == caller.session_id)
                .map(|t| {
                    (
                        t.tab_id.clone(),
                        t.profile_id.clone(),
                        t.cdp_session_id.clone(),
                        matches!(t.control, TabControlOwner::User { .. }),
                    )
                })
                .collect()
        };
        let suspended: Vec<SuspendedTab> = {
            let guard = self.suspended_tabs.lock().await;
            guard
                .values()
                .filter(|t| t.owner_session_id == caller.session_id)
                .cloned()
                .collect()
        };
        let mut out = Vec::with_capacity(owned.len() + suspended.len());
        for (tab_id, profile_id, cdp_sid, waiting) in owned {
            let (url, title) = if waiting {
                (
                    "<redacted during user takeover>".to_owned(),
                    "<redacted during user takeover>".to_owned(),
                )
            } else if let Ok(profile) = self.get_running_profile(&profile_id).await {
                committed_url_and_title(&profile.cdp, &cdp_sid)
                    .await
                    .unwrap_or_default()
            } else {
                (String::new(), String::new())
            };
            out.push(TabSummary {
                tab_id,
                profile_id,
                url,
                title,
                waiting_for_user: waiting,
            });
        }
        for s in suspended {
            out.push(TabSummary {
                tab_id: s.tab_id,
                profile_id: s.profile_id,
                url: s.url,
                title: s.title,
                waiting_for_user: false,
            });
        }
        Ok(out)
    }

    /// Navigates an owned tab to `url` (validated scheme; blocked during user takeover).
    pub async fn navigate(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        url: &str,
    ) -> Result<String> {
        let valid = validate_navigation_url(url)?.to_string();
        let (profile, cdp_sid) = self.require_bot_tab_opts(caller, tab_id, true).await?;
        {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.tainted_password_nodes.clear();
            }
        }
        let _ = profile
            .cdp
            .send("Page.navigate", json!({ "url": valid }), Some(&cdp_sid))
            .await?;
        // Brief settle for initial frame commit.
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let (committed, title) = committed_url_and_title(&profile.cdp, &cdp_sid)
            .await
            .unwrap_or((valid, String::new()));
        let meta_opt = {
            let guard = self.tabs.lock().await;
            guard.get(tab_id).map(|t| Arc::clone(&t.live_meta))
        };
        if let Some(meta) = meta_opt {
            let mut m = meta.lock().await;
            m.url = committed.clone();
            m.title = title;
            m.refresh_notify.notify_one();
        }
        self.emit_live_state().await;
        Ok(committed)
    }

    /// Captures a structured accessibility snapshot (masking password values AND any blindly
    /// filled password nodes even if page JS flipped `type="text"`) + matching credential metadata.
    pub async fn snapshot(&self, caller: &BrowserCaller, tab_id: &str) -> Result<PageSnapshot> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let tainted: BTreeSet<i64> = {
            let guard = self.tabs.lock().await;
            guard
                .get(tab_id)
                .map(|t| t.tainted_password_nodes.clone())
                .unwrap_or_default()
        };
        let (url, title) = committed_url_and_title(&profile.cdp, &cdp_sid).await?;
        let ax = profile
            .cdp
            .send(
                "Accessibility.getFullAXTree",
                json!({ "max_depth": 12 }),
                Some(&cdp_sid),
            )
            .await?;

        let mut nodes = Vec::new();
        let mut ref_map = HashMap::new();
        if let Some(arr) = ax.get("nodes").and_then(Value::as_array) {
            let mut idx = 1usize;
            for node in arr {
                if node
                    .get("ignored")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    continue;
                }
                let Some(backend_id) = node.get("backendDOMNodeId").and_then(Value::as_i64) else {
                    continue;
                };
                let role = node
                    .get("role")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if role.is_empty() || matches!(role.as_str(), "none" | "generic" | "InlineTextBox")
                {
                    continue;
                }
                let name = node
                    .get("name")
                    .and_then(|n| n.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let is_password = tainted.contains(&backend_id) || is_ax_password_node(node, &role);
                let value_preview = if is_password {
                    Some("<masked-password>".to_owned())
                } else {
                    node.get("value")
                        .and_then(|v| v.get("value"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(120).collect())
                };
                let ref_id = format!("e{idx}");
                idx += 1;
                ref_map.insert(ref_id.clone(), backend_id);
                nodes.push(SnapshotNode {
                    ref_id,
                    backend_dom_node_id: backend_id,
                    role,
                    name,
                    value_preview,
                    is_password,
                });
                if nodes.len() >= 200 {
                    break;
                }
            }
        }

        {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.refs = ref_map;
            }
        }

        let matching_credentials = self.list_credentials_for_url(caller, &url).await?;
        Ok(PageSnapshot {
            tab_id: tab_id.to_owned(),
            url,
            title,
            nodes,
            matching_credentials,
        })
    }

    /// Captures a viewport PNG screenshot (blocked during user takeover and while unsubmitted
    /// blindly filled password fields are present on the page).
    pub async fn screenshot(&self, caller: &BrowserCaller, tab_id: &str) -> Result<Vec<u8>> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let has_tainted = {
            let guard = self.tabs.lock().await;
            guard
                .get(tab_id)
                .is_some_and(|t| !t.tainted_password_nodes.is_empty())
        };
        if has_tainted {
            return Err(BrowserError::PolicyDenied(
                "screenshot is blocked while blindly filled password fields remain unsubmitted on \
                 this page (submit or navigate away first)"
                    .to_owned(),
            ));
        }
        let resp = profile
            .cdp
            .send(
                "Page.captureScreenshot",
                json!({ "format": "png" }),
                Some(&cdp_sid),
            )
            .await?;
        let data = resp
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Cdp("Page.captureScreenshot missing data".to_owned()))?;
        B64.decode(data)
            .map_err(|e| BrowserError::Cdp(format!("invalid base64 screenshot: {e}")))
    }

    /// Executes a structured DOM action (`click`, `type`, `press`, `scroll`, `back`, `forward`,
    /// `reload`) on a Bot-owned tab.
    pub async fn act(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        action: BrowserAction,
    ) -> Result<()> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        match action {
            BrowserAction::Click { ref_id } => {
                let backend_id = self.resolve_ref(tab_id, &ref_id).await?;
                let (x, y) = element_center(&profile.cdp, &cdp_sid, backend_id).await?;
                dispatch_click(&profile.cdp, &cdp_sid, x, y).await?;
            }
            BrowserAction::Type {
                ref_id,
                text,
                clear_first,
            } => {
                let backend_id = self.resolve_ref(tab_id, &ref_id).await?;
                focus_backend_node(&profile.cdp, &cdp_sid, backend_id).await?;
                if clear_first {
                    select_all_and_delete(&profile.cdp, &cdp_sid).await?;
                }
                let _ = profile
                    .cdp
                    .send("Input.insertText", json!({ "text": text }), Some(&cdp_sid))
                    .await?;
            }
            BrowserAction::Press { key } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyDown", "key": key }),
                        Some(&cdp_sid),
                    )
                    .await?;
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyUp", "key": key }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            BrowserAction::Scroll { delta_x, delta_y } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": 100.0,
                            "y": 100.0,
                            "deltaX": delta_x,
                            "deltaY": delta_y,
                        }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            BrowserAction::Back => {
                navigate_history(&profile.cdp, &cdp_sid, -1).await?;
            }
            BrowserAction::Forward => {
                navigate_history(&profile.cdp, &cdp_sid, 1).await?;
            }
            BrowserAction::Reload => {
                let _ = profile
                    .cdp
                    .send("Page.reload", json!({}), Some(&cdp_sid))
                    .await?;
            }
        }
        let meta_opt = {
            let guard = self.tabs.lock().await;
            guard.get(tab_id).map(|t| Arc::clone(&t.live_meta))
        };
        if let Some(meta) = meta_opt {
            meta.lock().await.refresh_notify.notify_one();
        }
        Ok(())
    }

    /// Closes a Bot-owned tab (running or suspended; blocked while the tab or its profile is in
    /// user takeover). If that was the last tab on its profile, shuts down the idle profile too.
    pub async fn close_tab(&self, caller: &BrowserCaller, tab_id: &str) -> Result<()> {
        // Check suspended tabs first so closing a suspended tab does not relaunch Chromium.
        let suspended_removed = {
            let mut susp = self.suspended_tabs.lock().await;
            if let Some(s) = susp.get(tab_id) {
                if s.owner_session_id != caller.session_id {
                    return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
                }
                susp.remove(tab_id)
            } else {
                None
            }
        };
        if let Some(s) = suspended_removed {
            let still_used = {
                let tabs = self.tabs.lock().await;
                let susp = self.suspended_tabs.lock().await;
                tabs.values().any(|t| t.profile_id == s.profile_id)
                    || susp.values().any(|t| t.profile_id == s.profile_id)
            };
            if !still_used && s.scope == BrowserProfileScope::Ephemeral {
                let pdir = self.browsers_root.join("profiles").join(&s.profile_id);
                let _ = self.envelope.delete_profile_state(&s.profile_id, &pdir);
                let _ = fs::remove_dir_all(&pdir);
            }
            self.emit_live_state().await;
            return Ok(());
        }

        let tab = {
            let mut guard = self.tabs.lock().await;
            let Some(t) = guard.get(tab_id) else {
                return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
            };
            if t.owner_session_id != caller.session_id {
                return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
            }
            if let TabControlOwner::User { request_id } = &t.control {
                return Err(BrowserError::PausedForUserTakeover {
                    request_id: request_id.clone(),
                });
            }
            let pid = t.profile_id.clone();
            if let Some(req_id) = guard.values().find_map(|other| {
                (other.profile_id == pid)
                    .then(|| match &other.control {
                        TabControlOwner::User { request_id } => Some(request_id.clone()),
                        TabControlOwner::Bot => None,
                    })
                    .flatten()
            }) {
                return Err(BrowserError::PausedForUserTakeover { request_id: req_id });
            }
            guard.remove(tab_id)
        };
        if let Some(tab) = tab {
            let pid = tab.profile_id.clone();
            if let Some(task) = tab.live_screencast_task {
                task.abort();
            }
            if let Ok(profile) = self.get_running_profile(&pid).await {
                let _ = profile
                    .cdp
                    .send("Page.stopScreencast", json!({}), Some(&tab.cdp_session_id))
                    .await;
                let _ = fs::remove_dir_all(profile.uploads_dir.join(&tab.tab_id));
                let _ = profile
                    .cdp
                    .send(
                        "Target.closeTarget",
                        json!({ "targetId": tab.target_id }),
                        None,
                    )
                    .await;
            }
            let still_used = {
                let tabs = self.tabs.lock().await;
                let susp = self.suspended_tabs.lock().await;
                tabs.values().any(|t| t.profile_id == pid)
                    || susp.values().any(|t| t.profile_id == pid)
            };
            if !still_used {
                let _ = self.shutdown_profile(&pid).await;
            } else {
                self.emit_live_state().await;
            }
        }
        Ok(())
    }

    // --- Core-mediated file bridge (upload & download) -----------------------------------

    /// Copies a Bot-authorized file into the browser's isolated `exchange/uploads/<tab_id>/`
    /// directory and attaches it to the `<input type="file">` referenced by `ref_id`.
    /// Caller MUST have already verified `host_source_path` is readable by the Bot and clear
    /// of the deny list.
    pub async fn upload_file(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        ref_id: &str,
        host_source_path: &Path,
    ) -> Result<()> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let meta = fs::symlink_metadata(host_source_path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(BrowserError::PolicyDenied(
                "upload source must be a regular non-symlink file".to_owned(),
            ));
        }
        if meta.len() > MAX_BROWSER_UPLOAD_BYTES {
            return Err(BrowserError::PolicyDenied(format!(
                "upload file exceeds {} MiB limit",
                MAX_BROWSER_UPLOAD_BYTES / (1024 * 1024)
            )));
        }
        let file_name = host_source_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && !n.contains('/') && !n.contains('\\'))
            .ok_or_else(|| BrowserError::PolicyDenied("invalid upload filename".to_owned()))?;
        let tab_upload_dir = profile.uploads_dir.join(tab_id);
        fs::create_dir_all(&tab_upload_dir)?;
        let staged = tab_upload_dir.join(file_name);
        fs::copy(host_source_path, &staged)?;

        let backend_id = self.resolve_ref(tab_id, ref_id).await?;
        let _ = profile
            .cdp
            .send(
                "DOM.setFileInputFiles",
                json!({
                    "backendNodeId": backend_id,
                    "files": [staged.to_string_lossy()],
                }),
                Some(&cdp_sid),
            )
            .await?;
        Ok(())
    }

    /// Lists downloaded regular non-symlink filenames inside `exchange/downloads/`.
    pub async fn list_downloads(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
    ) -> Result<Vec<String>> {
        let (profile, _) = self.require_bot_tab(caller, tab_id).await?;
        let mut files = Vec::new();
        if let Ok(entries) = fs::read_dir(&profile.downloads_dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = fs::symlink_metadata(entry.path()) {
                    if !meta.file_type().is_symlink() && meta.is_file() {
                        if let Some(name) = entry.file_name().to_str() {
                            files.push(name.to_owned());
                        }
                    }
                }
            }
        }
        files.sort();
        Ok(files)
    }

    /// Copies a downloaded regular file out of `exchange/downloads/` into a Core-verified Bot
    /// destination using `O_NOFOLLOW` on both source and destination (defeats browser-planted
    /// download symlinks and dangling workspace symlinks).
    pub async fn save_download(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        download_name: &str,
        verified_dest_path: &Path,
    ) -> Result<u64> {
        if download_name.is_empty()
            || download_name.contains('/')
            || download_name.contains('\\')
            || download_name == "."
            || download_name == ".."
        {
            return Err(BrowserError::PolicyDenied(
                "invalid download name".to_owned(),
            ));
        }
        let (profile, _) = self.require_bot_tab(caller, tab_id).await?;
        let src = profile.downloads_dir.join(download_name);
        let src_meta = fs::symlink_metadata(&src).map_err(|_| {
            BrowserError::TargetNotFound(format!("download `{download_name}` not found"))
        })?;
        if src_meta.file_type().is_symlink() || !src_meta.is_file() {
            return Err(BrowserError::PolicyDenied(format!(
                "refusing symlink or non-regular download `{download_name}`"
            )));
        }
        // Reject any existing symlink at the destination or along its parents.
        if let Ok(dest_meta) = fs::symlink_metadata(verified_dest_path) {
            if dest_meta.file_type().is_symlink() || dest_meta.is_dir() {
                return Err(BrowserError::PolicyDenied(
                    "refusing to write download through a symlink or over a directory".to_owned(),
                ));
            }
        }
        if let Some(parent) = verified_dest_path.parent() {
            // Check existing ancestors for symlinks before creating missing subdirectories.
            let mut cur = PathBuf::new();
            for comp in parent.components() {
                cur.push(comp);
                if let Ok(m) = fs::symlink_metadata(&cur) {
                    if m.file_type().is_symlink()
                        && !matches!(cur.to_str(), Some("/var" | "/tmp" | "/etc"))
                    {
                        return Err(BrowserError::PolicyDenied(format!(
                            "refusing download destination containing symlink `{}`",
                            cur.display()
                        )));
                    }
                }
            }
            fs::create_dir_all(parent)?;
        }

        let mut src_opts = OpenOptions::new();
        src_opts.read(true);
        #[cfg(unix)]
        src_opts.custom_flags(libc::O_NOFOLLOW);
        let mut src_file = src_opts.open(&src)?;
        if !src_file.metadata()?.is_file() {
            return Err(BrowserError::PolicyDenied(
                "download source is not a regular file".to_owned(),
            ));
        }

        let mut dst_opts = OpenOptions::new();
        dst_opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            dst_opts.mode(0o600);
            dst_opts.custom_flags(libc::O_NOFOLLOW);
        }
        let mut dst_file = dst_opts.open(verified_dest_path)?;
        let bytes = io::copy(&mut src_file, &mut dst_file)?;
        Ok(bytes)
    }

    // --- Zero-Knowledge Browser Secret Operations ----------------------------------------

    /// Lists matching fillable Login credential metadata (including `secret_id`, never secret
    /// bytes) for `url` and `caller`, enforcing `BrowserConfig.enabled`, `secret_scopes`,
    /// `expires_at_ms`, and `bot_access`.
    pub async fn list_credentials_for_url(
        &self,
        caller: &BrowserCaller,
        url: &str,
    ) -> Result<Vec<BrowserSecretMeta>> {
        let cfg = self
            .db
            .browser()
            .resolve_config(caller.bot_id.as_deref(), caller.project_id.as_deref())
            .await?;
        if !cfg.enabled {
            return Err(BrowserError::PolicyDenied(
                "sandboxed browser is disabled in Settings for this Bot/Project".to_owned(),
            ));
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let policies = self.db.browser().list_secret_policies().await?;
        let mut out = Vec::new();
        for p in policies {
            if p.kind != BrowserSecretKind::Login.as_str() {
                continue;
            }
            if !policy_allows_caller(&p, caller, &cfg.secret_scopes, now_ms) {
                continue;
            }
            if !url.is_empty() && !origin_matches_url(&p.allowed_origins, url) {
                continue;
            }
            out.push(BrowserSecretMeta {
                secret_id: Some(p.secret_id),
                provider_id: p.provider_id,
                external_item_id: p.external_item_id,
                label: p.label,
                kind: BrowserSecretKind::Login,
                allowed_origins: p.allowed_origins,
                username_hint: p.username_hint,
                has_totp: p.has_totp,
                expires_at_ms: p.expires_at_ms,
                deep_link: None,
            });
        }
        Ok(out)
    }

    /// Blindly autofills username, password, and optional TOTP into `tab_id` after verifying:
    /// 1. `BrowserConfig.enabled`, `secret_scopes`, `expires_at_ms`, and `bot_access`.
    /// 2. Both top-level frame AND each target node's owning frame origin match `allowed_origins`
    ///    (re-verified AFTER fetching the secret to defeat TOCTOU/redirects/cross-origin iframes).
    /// 3. `password_ref` resolves to a genuine `<input type="password">` and is injected atomically
    ///    inside `Runtime.callFunctionOn` (defeating `onfocus` focus-hijack races).
    ///
    /// Returns all injected sensitive values (including generated TOTP code) inside [`Zeroizing`]
    /// so Core registers them with the session's dynamic `SecretScrubber`.
    #[allow(clippy::too_many_arguments)]
    pub async fn fill_credential(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        secret_id: &str,
        username_ref: Option<&str>,
        password_ref: Option<&str>,
        totp_ref: Option<&str>,
        submit: bool,
    ) -> Result<Zeroizing<Vec<String>>> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let cfg = self
            .db
            .browser()
            .resolve_config(caller.bot_id.as_deref(), caller.project_id.as_deref())
            .await?;
        let now_ms = chrono::Utc::now().timestamp_millis();

        let policy = self
            .db
            .browser()
            .get_secret_policy(secret_id)
            .await?
            .ok_or_else(|| {
                BrowserError::TargetNotFound(format!("browser secret `{secret_id}` not found"))
            })?;
        if !policy_allows_caller(&policy, caller, &cfg.secret_scopes, now_ms) {
            return Err(BrowserError::PolicyDenied(format!(
                "Bot is not permitted to use browser secret `{secret_id}`"
            )));
        }
        if policy.require_per_use_approval {
            return Err(BrowserError::PolicyDenied(format!(
                "browser secret `{secret_id}` requires explicit user approval before filling"
            )));
        }

        let password_node = match password_ref {
            Some(r) => Some(self.resolve_ref(tab_id, r).await?),
            None => None,
        };
        let username_node = match username_ref {
            Some(r) => Some(self.resolve_ref(tab_id, r).await?),
            None => None,
        };
        let totp_node = match totp_ref {
            Some(r) => Some(self.resolve_ref(tab_id, r).await?),
            None => None,
        };

        // Pre-check origin and target nodes before contacting external provider.
        verify_target_nodes_and_origin(
            &profile.cdp,
            &cdp_sid,
            &policy.allowed_origins,
            username_node,
            password_node,
            totp_node,
        )
        .await?;

        let provider = self.providers.get(&policy.provider_id).ok_or_else(|| {
            BrowserError::TargetNotFound(format!(
                "secret provider `{}` is not connected",
                policy.provider_id
            ))
        })?;
        let payload = provider.fetch_payload(&policy.external_item_id).await?;
        let mut scrub_vec = payload.sensitive_values();

        let BrowserSecretPayload::Login {
            username,
            password,
            totp_secret,
            ..
        } = &*payload
        else {
            return Err(BrowserError::PolicyDenied(format!(
                "browser secret `{secret_id}` is not a Login credential"
            )));
        };

        let totp_code = match totp_node {
            Some(_) => {
                let secret = totp_secret.as_deref().ok_or_else(|| {
                    BrowserError::PolicyDenied(format!(
                        "browser secret `{secret_id}` has no TOTP seed configured"
                    ))
                })?;
                let code = generate_totp_code(secret, None)?;
                scrub_vec.push(code.to_string());
                Some(code)
            }
            None => None,
        };

        // Re-verify committed frame URLs & element types AFTER external provider fetch (anti-TOCTOU).
        verify_target_nodes_and_origin(
            &profile.cdp,
            &cdp_sid,
            &policy.allowed_origins,
            username_node,
            password_node,
            totp_node,
        )
        .await?;

        if let Some(bid) = username_node {
            inject_input_value_atomically(&profile.cdp, &cdp_sid, bid, username, false).await?;
        }
        if let Some(bid) = password_node {
            inject_input_value_atomically(&profile.cdp, &cdp_sid, bid, password, true).await?;
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.tainted_password_nodes.insert(bid);
            }
        }
        if let (Some(bid), Some(code)) = (totp_node, totp_code.as_ref()) {
            inject_input_value_atomically(&profile.cdp, &cdp_sid, bid, code.as_str(), false)
                .await?;
        }
        if submit {
            if let Some(bid) = totp_node.or(password_node).or(username_node) {
                let _ = focus_backend_node(&profile.cdp, &cdp_sid, bid).await;
            }
            let _ = profile
                .cdp
                .send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyDown", "key": "Enter" }),
                    Some(&cdp_sid),
                )
                .await?;
            let _ = profile
                .cdp
                .send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": "Enter" }),
                    Some(&cdp_sid),
                )
                .await?;
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.tainted_password_nodes.clear();
            }
        }

        let actor = caller
            .bot_id
            .as_deref()
            .unwrap_or(caller.session_id.as_str());
        let _ = self.db.browser().record_secret_use(secret_id, actor).await;
        Ok(Zeroizing::new(scrub_vec))
    }

    /// Blindly registers a new website account: Core generates a 32-char CSPRNG password, saves
    /// the user-facing `Login` into `provider_id` (Bot Swarm Vault or whitelisted 1Password
    /// vault), records its policy in `state.db`, and injects it atomically via CDP.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_and_fill_login(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        provider_id: &str,
        label: &str,
        username: &str,
        username_ref: Option<&str>,
        password_ref: &str,
        confirm_password_ref: Option<&str>,
    ) -> Result<(BrowserSecretMeta, Zeroizing<Vec<String>>)> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let scope = if caller.bot_id.is_some() {
            "bot".to_owned()
        } else if caller.project_id.is_some() {
            "project".to_owned()
        } else {
            return Err(BrowserError::PolicyDenied(
                "cannot save a new login without a Bot or Project scope".to_owned(),
            ));
        };
        let (committed_url, _) = committed_url_and_title(&profile.cdp, &cdp_sid).await?;
        let parsed = validate_navigation_url(&committed_url)?;
        let origin = format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or_default(),
            parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
        );
        let allowed_origins = vec![origin.clone()];

        let pw_bid = self.resolve_ref(tab_id, password_ref).await?;
        let confirm_bid = match confirm_password_ref {
            Some(r) => Some(self.resolve_ref(tab_id, r).await?),
            None => None,
        };
        let user_bid = match username_ref {
            Some(r) => Some(self.resolve_ref(tab_id, r).await?),
            None => None,
        };
        verify_target_nodes_and_origin(
            &profile.cdp,
            &cdp_sid,
            &allowed_origins,
            user_bid,
            Some(pw_bid),
            None,
        )
        .await?;
        if let Some(cbid) = confirm_bid {
            verify_target_nodes_and_origin(
                &profile.cdp,
                &cdp_sid,
                &allowed_origins,
                None,
                Some(cbid),
                None,
            )
            .await?;
        }

        let provider = self.providers.get(provider_id).ok_or_else(|| {
            BrowserError::TargetNotFound(format!("secret provider `{provider_id}` not connected"))
        })?;
        if !provider.capabilities().supports_write {
            return Err(BrowserError::PolicyDenied(format!(
                "secret provider `{provider_id}` is read-only"
            )));
        }

        let password = generate_strong_password(32)?;
        let scrub = Zeroizing::new(vec![password.to_string()]);
        let mut meta = provider
            .upsert_item(BrowserSecretDraft {
                external_item_id: None,
                label: label.to_owned(),
                allowed_origins: allowed_origins.clone(),
                payload: Zeroizing::new(BrowserSecretPayload::Login {
                    username: username.to_owned(),
                    password: password.to_string(),
                    totp_secret: None,
                    notes: Some(format!(
                        "Created by Bot Swarm ({})",
                        caller.bot_id.as_deref().unwrap_or("session")
                    )),
                }),
            })
            .await?;

        // Re-verify origin & password elements after external write (anti-TOCTOU).
        verify_target_nodes_and_origin(
            &profile.cdp,
            &cdp_sid,
            &allowed_origins,
            user_bid,
            Some(pw_bid),
            None,
        )
        .await?;
        if let Some(cbid) = confirm_bid {
            verify_target_nodes_and_origin(
                &profile.cdp,
                &cdp_sid,
                &allowed_origins,
                None,
                Some(cbid),
                None,
            )
            .await?;
        }

        let secret_id = format!("bsec_{}", ulid::Ulid::new().to_string().to_lowercase());
        let actor = caller
            .bot_id
            .as_deref()
            .unwrap_or(caller.session_id.as_str());
        let saved = self
            .db
            .browser()
            .upsert_secret_policy(
                BrowserSecretPolicyRecord {
                    secret_id,
                    provider_id: meta.provider_id.clone(),
                    external_item_id: meta.external_item_id.clone(),
                    kind: BrowserSecretKind::Login.as_str().to_owned(),
                    label: meta.label.clone(),
                    allowed_origins: meta.allowed_origins.clone(),
                    username_hint: meta.username_hint.clone(),
                    has_totp: meta.has_totp,
                    scope,
                    bot_id: caller.bot_id.clone(),
                    project_id: caller.project_id.clone(),
                    bot_access: BOT_ACCESS_USE_AND_SAVE.to_owned(),
                    require_per_use_approval: false,
                    expires_at_ms: None,
                    last_used_at_ms: None,
                    last_used_by_bot: None,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                },
                actor,
            )
            .await?;
        meta.secret_id = Some(saved.secret_id);

        if let Some(bid) = user_bid {
            inject_input_value_atomically(&profile.cdp, &cdp_sid, bid, username, false).await?;
        }
        inject_input_value_atomically(&profile.cdp, &cdp_sid, pw_bid, password.as_str(), true)
            .await?;
        {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.tainted_password_nodes.insert(pw_bid);
            }
        }
        if let Some(bid) = confirm_bid {
            inject_input_value_atomically(&profile.cdp, &cdp_sid, bid, password.as_str(), true)
                .await?;
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.tainted_password_nodes.insert(bid);
            }
        }

        Ok((meta, scrub))
    }

    /// Captures origin cookies via CDP `Network.getCookies` and stores them EXCLUSIVELY in Bot
    /// Swarm's native vault (`BuiltinVaultProvider`)—never in 1Password.
    pub async fn capture_session(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        label: &str,
    ) -> Result<BrowserSecretMeta> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let scope = if caller.bot_id.is_some() {
            "bot".to_owned()
        } else if caller.project_id.is_some() {
            "project".to_owned()
        } else {
            return Err(BrowserError::PolicyDenied(
                "cannot save a browser session without a Bot or Project scope".to_owned(),
            ));
        };
        let (committed_url, _) = committed_url_and_title(&profile.cdp, &cdp_sid).await?;
        let parsed = validate_navigation_url(&committed_url)?;
        let origin = format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or_default(),
            parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
        );
        let cookies = profile
            .cdp
            .send(
                "Network.getCookies",
                json!({ "urls": [committed_url] }),
                Some(&cdp_sid),
            )
            .await?;
        let cookies_json =
            serde_json::to_string(&cookies.get("cookies").cloned().unwrap_or(json!([])))
                .map_err(|e| BrowserError::Cdp(format!("cookie encode failed: {e}")))?;

        let mut meta = self
            .providers
            .store_session_bundle(BrowserSecretDraft {
                external_item_id: None,
                label: label.to_owned(),
                allowed_origins: vec![origin.clone()],
                payload: Zeroizing::new(BrowserSecretPayload::SessionBundle {
                    origins: vec![origin],
                    cookies_json,
                    storage_json: None,
                    expires_at_ms: None,
                }),
            })
            .await?;

        let secret_id = format!("bsess_{}", ulid::Ulid::new().to_string().to_lowercase());
        let actor = caller
            .bot_id
            .as_deref()
            .unwrap_or(caller.session_id.as_str());
        let saved = self
            .db
            .browser()
            .upsert_secret_policy(
                BrowserSecretPolicyRecord {
                    secret_id,
                    provider_id: BUILTIN_BROWSER_PROVIDER_ID.to_owned(),
                    external_item_id: meta.external_item_id.clone(),
                    kind: BrowserSecretKind::SessionBundle.as_str().to_owned(),
                    label: meta.label.clone(),
                    allowed_origins: meta.allowed_origins.clone(),
                    username_hint: None,
                    has_totp: false,
                    scope,
                    bot_id: caller.bot_id.clone(),
                    project_id: caller.project_id.clone(),
                    bot_access: BOT_ACCESS_USE_AND_SAVE.to_owned(),
                    require_per_use_approval: false,
                    expires_at_ms: meta.expires_at_ms,
                    last_used_at_ms: None,
                    last_used_by_bot: None,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                },
                actor,
            )
            .await?;
        meta.secret_id = Some(saved.secret_id);
        Ok(meta)
    }

    // --- Temporary User Handover (Takeover) ----------------------------------------------

    /// Bot requests temporary user handover. Persists a pending takeover record (so the owning
    /// chat's `<ApprovalPanel>` shows it without interrupting the user) and returns a `oneshot`
    /// receiver that resolves once the user clicks **Hand Back to Bot** or **Cancel**.
    pub async fn request_takeover(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        reason: &str,
    ) -> Result<(BrowserTakeoverRecord, oneshot::Receiver<TakeoverResolution>)> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let (url, _) = committed_url_and_title(&profile.cdp, &cdp_sid)
            .await
            .unwrap_or_default();
        let request_id = format!("tko_{}", ulid::Ulid::new().to_string().to_lowercase());

        // Lock tab immediately so Bot cannot act or shoulder-surf while waiting/handed over.
        {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(tab_id) {
                tab.control = TabControlOwner::User {
                    request_id: request_id.clone(),
                };
            }
        }

        let record = self
            .db
            .browser()
            .create_takeover(BrowserTakeoverRecord {
                request_id: request_id.clone(),
                profile_id: profile.profile_id.clone(),
                tab_id: tab_id.to_owned(),
                session_id: caller.session_id.clone(),
                bot_id: caller.bot_id.clone(),
                project_id: caller.project_id.clone(),
                reason: reason.to_owned(),
                url,
                status: "pending".to_owned(),
                user_note: None,
                created_at_ms: 0,
                resolved_at_ms: None,
            })
            .await?;

        let (tx, rx) = oneshot::channel();
        self.takeovers.lock().await.insert(
            request_id.clone(),
            ActiveTakeover {
                request_id,
                profile_id: profile.profile_id.clone(),
                tab_id: tab_id.to_owned(),
                reason: reason.to_owned(),
                is_active: false,
                starting: false,
                latest_frame: Arc::new(Mutex::new(None)),
                waiter: Some(tx),
                screencast_task: None,
            },
        );
        self.emit_live_state().await;
        Ok((record, rx))
    }

    /// Called when the user clicks **Take Control** on a pending Bot takeover request.
    /// Idempotent if already active. Attaches takeover frame mirroring onto the tab's live
    /// screencast (starting the screencast if not yet running).
    pub async fn start_takeover(&self, request_id: &str, actor: &str) -> Result<String> {
        let (tab_id, latest_frame) = {
            let mut guard = self.takeovers.lock().await;
            let t = guard
                .get_mut(request_id)
                .ok_or_else(|| BrowserError::TargetNotFound(request_id.to_owned()))?;
            if t.is_active {
                return Ok(t.tab_id.clone());
            }
            if t.starting {
                return Err(BrowserError::PolicyDenied(format!(
                    "takeover `{request_id}` is already starting"
                )));
            }
            t.starting = true;
            (t.tab_id.clone(), Arc::clone(&t.latest_frame))
        };

        let setup_res: Result<(Arc<RunningProfile>, String, Arc<Mutex<TabLiveMeta>>)> = async {
            // Verify the tab is actually locked for this exact `request_id`.
            let (meta, needs_screencast) = {
                let guard = self.tabs.lock().await;
                let tab = guard
                    .get(&tab_id)
                    .ok_or_else(|| BrowserError::TargetNotFound(tab_id.clone()))?;
                if tab.control
                    != (TabControlOwner::User {
                        request_id: request_id.to_owned(),
                    })
                {
                    return Err(BrowserError::PolicyDenied(format!(
                        "tab `{tab_id}` is not locked for takeover `{request_id}`"
                    )));
                }
                (
                    Arc::clone(&tab.live_meta),
                    tab.live_screencast_task.is_none(),
                )
            };

            let (profile, cdp_sid) = self.tab_profile_and_cdp(&tab_id).await?;
            self.db
                .browser()
                .update_takeover_status(request_id, TAKEOVER_STATUS_ACTIVE, None, actor)
                .await?;

            {
                let mut m = meta.lock().await;
                m.control = "user".to_owned();
                m.active_takeover = Some((request_id.to_owned(), Arc::clone(&latest_frame)));
            }

            if needs_screencast {
                self.start_tab_live_screencast(&profile, &tab_id, &cdp_sid, &meta)
                    .await;
            }

            Ok((profile, cdp_sid, meta))
        }
        .await;

        let (profile, cdp_sid, meta) = match setup_res {
            Ok(v) => v,
            Err(err) => {
                let mut guard = self.takeovers.lock().await;
                if let Some(t) = guard.get_mut(request_id) {
                    t.starting = false;
                }
                return Err(err);
            }
        };

        let activated = {
            let mut guard = self.takeovers.lock().await;
            if let Some(t) = guard.get_mut(request_id) {
                t.starting = false;
                t.is_active = true;
                true
            } else {
                false
            }
        };

        if !activated {
            meta.lock().await.active_takeover = None;
            return Err(BrowserError::TargetNotFound(request_id.to_owned()));
        }

        // Seed an immediate initial takeover frame (from cached live frame or fresh capture) so
        // static pages render right away.
        if latest_frame.lock().await.is_none() {
            let cached = meta.lock().await.latest_frame.clone();
            let frame_opt = match cached {
                Some(lf) => Some(TakeoverFrame {
                    request_id: request_id.to_owned(),
                    tab_id: tab_id.clone(),
                    jpeg_b64: lf.jpeg_b64,
                    width: lf.width,
                    height: lf.height,
                    url: lf.url,
                }),
                None => capture_takeover_frame(&profile.cdp, &cdp_sid, request_id, &tab_id)
                    .await
                    .ok(),
            };
            if let Some(frame) = frame_opt {
                *latest_frame.lock().await = Some(frame.clone());
                let _ = self.frames_tx.send(frame);
            }
        }

        self.emit_live_state().await;
        Ok(tab_id)
    }

    /// Returns the latest screencast frame for an active takeover, or captures an immediate JPEG
    /// snapshot of the tab so a newly opened/reused takeover window renders static pages right away.
    pub async fn current_takeover_frame(&self, request_id: &str) -> Result<TakeoverFrame> {
        let (tab_id, latest_frame) = {
            let guard = self.takeovers.lock().await;
            let t = guard
                .get(request_id)
                .ok_or_else(|| BrowserError::TargetNotFound(request_id.to_owned()))?;
            if !t.is_active {
                return Err(BrowserError::PolicyDenied(format!(
                    "takeover `{request_id}` is not active yet"
                )));
            }
            (t.tab_id.clone(), Arc::clone(&t.latest_frame))
        };
        if let Some(existing) = latest_frame.lock().await.clone() {
            return Ok(existing);
        }
        let (profile, cdp_sid) = self.tab_profile_and_cdp(&tab_id).await?;
        let frame = capture_takeover_frame(&profile.cdp, &cdp_sid, request_id, &tab_id).await?;
        *latest_frame.lock().await = Some(frame.clone());
        Ok(frame)
    }

    /// Forwards one user input event into the active takeover tab.
    pub async fn send_takeover_input(&self, request_id: &str, input: TakeoverInput) -> Result<()> {
        let tab_id = {
            let guard = self.takeovers.lock().await;
            let t = guard
                .get(request_id)
                .ok_or_else(|| BrowserError::TargetNotFound(request_id.to_owned()))?;
            if !t.is_active {
                return Err(BrowserError::PolicyDenied(format!(
                    "takeover `{request_id}` is not active yet"
                )));
            }
            t.tab_id.clone()
        };
        let (profile, cdp_sid) = self.tab_profile_and_cdp(&tab_id).await?;
        dispatch_cdp_input(&profile.cdp, &cdp_sid, input).await?;
        let meta_opt = {
            let guard = self.tabs.lock().await;
            guard.get(&tab_id).map(|t| Arc::clone(&t.live_meta))
        };
        if let Some(meta) = meta_opt {
            meta.lock().await.refresh_notify.notify_one();
        }
        Ok(())
    }

    /// Ends temporary user handover, releases the `Owner::User` lock, and resumes the waiting
    /// Bot without leaking any keystrokes or intermediate frames. Keeps the tab's live render
    /// stream running while the tab remains open.
    /// When `cancelled` is `true` and the takeover only exists in SQLite (orphaned across a crash),
    /// still marks the DB row cancelled so ghost approval cards can always be dismissed.
    pub async fn finish_takeover(
        &self,
        request_id: &str,
        cancelled: bool,
        user_note: Option<String>,
        actor: &str,
    ) -> Result<TakeoverResolution> {
        let active_opt = self.takeovers.lock().await.remove(request_id);
        let Some(active) = active_opt else {
            if cancelled {
                if let Some(rec) = self
                    .db
                    .browser()
                    .update_takeover_status(
                        request_id,
                        TAKEOVER_STATUS_CANCELLED,
                        user_note.clone(),
                        actor,
                    )
                    .await?
                {
                    return Ok(TakeoverResolution {
                        request_id: rec.request_id,
                        status: TAKEOVER_STATUS_CANCELLED.to_owned(),
                        current_url: rec.url,
                        user_note,
                    });
                }
            }
            return Err(BrowserError::TargetNotFound(request_id.to_owned()));
        };

        if let Some(task) = active.screencast_task {
            task.abort();
        }

        let mut current_url = String::new();
        if let Ok((profile, cdp_sid)) = self.tab_profile_and_cdp(&active.tab_id).await {
            if let Ok((u, _)) = committed_url_and_title(&profile.cdp, &cdp_sid).await {
                current_url = u;
            }
        }
        let meta_opt = {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(&active.tab_id) {
                tab.control = TabControlOwner::Bot;
                tab.tainted_password_nodes.clear();
                Some(Arc::clone(&tab.live_meta))
            } else {
                None
            }
        };
        if let Some(meta) = meta_opt {
            let mut m = meta.lock().await;
            m.control = "bot".to_owned();
            m.active_takeover = None;
            if !current_url.is_empty() {
                m.url = current_url.clone();
            }
        }

        let status = if cancelled {
            TAKEOVER_STATUS_CANCELLED
        } else {
            TAKEOVER_STATUS_RETURNED
        };
        self.db
            .browser()
            .update_takeover_status(request_id, status, user_note.clone(), actor)
            .await?;

        let resolution = TakeoverResolution {
            request_id: active.request_id,
            status: status.to_owned(),
            current_url,
            user_note,
        };
        if let Some(tx) = active.waiter {
            let _ = tx.send(resolution.clone());
        }
        self.emit_live_state().await;
        Ok(resolution)
    }

    /// Gracefully shuts down one running or suspended browser profile, cancelling any active
    /// takeovers on it, re-sealing persistent profiles (or wiping ephemeral profiles), and
    /// removing `active/<profile_id>` plus any saved suspended tabs.
    pub async fn shutdown_profile(&self, profile_id: &str) -> Result<()> {
        let lock = self.profile_lock(profile_id).await;
        let _guard = lock.lock().await;

        // Cancel and abort any active takeovers belonging to this profile.
        let orphan_takeovers: Vec<ActiveTakeover> = {
            let mut guard = self.takeovers.lock().await;
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, t)| t.profile_id == profile_id)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };
        for t in orphan_takeovers {
            if let Some(task) = t.screencast_task {
                task.abort();
            }
            let _ = self
                .db
                .browser()
                .update_takeover_status(
                    &t.request_id,
                    TAKEOVER_STATUS_CANCELLED,
                    Some("Browser profile shut down".to_owned()),
                    "core_shutdown",
                )
                .await;
            if let Some(tx) = t.waiter {
                let _ = tx.send(TakeoverResolution {
                    request_id: t.request_id,
                    status: TAKEOVER_STATUS_CANCELLED.to_owned(),
                    current_url: String::new(),
                    user_note: Some("Browser profile shut down".to_owned()),
                });
            }
        }

        let running = self.profiles.lock().await.remove(profile_id);
        let removed_tabs: Vec<ManagedTab> = {
            let mut guard = self.tabs.lock().await;
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, tab)| tab.profile_id == profile_id)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };
        for tab in removed_tabs {
            if let Some(task) = tab.live_screencast_task {
                task.abort();
            }
        }
        let removed_suspended: Vec<SuspendedTab> = {
            let mut susp = self.suspended_tabs.lock().await;
            let ids: Vec<String> = susp
                .iter()
                .filter(|(_, tab)| tab.profile_id == profile_id)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter().filter_map(|id| susp.remove(&id)).collect()
        };
        let is_ephemeral = running
            .as_ref()
            .is_some_and(|r| r.scope == BrowserProfileScope::Ephemeral)
            || removed_suspended
                .iter()
                .any(|s| s.scope == BrowserProfileScope::Ephemeral)
            || profile_id.starts_with("prof_ephem_");

        let Some(running) = running else {
            if is_ephemeral {
                let pdir = self.browsers_root.join("profiles").join(profile_id);
                let _ = self.envelope.delete_profile_state(profile_id, &pdir);
                let _ = fs::remove_dir_all(&pdir);
            }
            self.emit_live_state().await;
            return Ok(());
        };
        running.cdp.shutdown().await;

        if running.scope != BrowserProfileScope::Ephemeral {
            let env = self.envelope.clone();
            let pid = running.profile_id.clone();
            let udir = running.user_data_dir.clone();
            let pdir = running.profile_dir.clone();
            tokio::task::spawn_blocking(move || env.seal_from(&pid, &udir, &pdir))
                .await
                .map_err(|e| BrowserError::Envelope(format!("seal join error: {e}")))??;
        } else {
            let _ = self
                .envelope
                .delete_profile_state(&running.profile_id, &running.profile_dir);
            let _ = fs::remove_dir_all(&running.profile_dir);
        }
        let _ = fs::remove_dir_all(&running.active_dir);
        self.emit_live_state().await;
        Ok(())
    }

    /// Shuts down and seals every running or suspended browser profile (called on daemon exit).
    pub async fn shutdown_all(&self) {
        let mut ids: BTreeSet<String> = self.profiles.lock().await.keys().cloned().collect();
        for tab in self.suspended_tabs.lock().await.values() {
            ids.insert(tab.profile_id.clone());
        }
        for id in ids {
            let _ = self.shutdown_profile(&id).await;
        }
    }

    // --- Internal helpers ----------------------------------------------------------------

    async fn require_profile_not_in_takeover(&self, profile_id: &str) -> Result<()> {
        let guard = self.tabs.lock().await;
        if let Some(req_id) = guard.values().find_map(|t| {
            (t.profile_id == profile_id)
                .then(|| match &t.control {
                    TabControlOwner::User { request_id } => Some(request_id.clone()),
                    TabControlOwner::Bot => None,
                })
                .flatten()
        }) {
            return Err(BrowserError::PausedForUserTakeover { request_id: req_id });
        }
        Ok(())
    }

    async fn get_running_profile(&self, profile_id: &str) -> Result<Arc<RunningProfile>> {
        self.profiles
            .lock()
            .await
            .get(profile_id)
            .cloned()
            .ok_or_else(|| {
                BrowserError::TargetNotFound(format!("profile `{profile_id}` not active"))
            })
    }

    async fn tab_profile_and_cdp(&self, tab_id: &str) -> Result<(Arc<RunningProfile>, String)> {
        let (profile_id, cdp_sid) = {
            let guard = self.tabs.lock().await;
            let tab = guard
                .get(tab_id)
                .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
            (tab.profile_id.clone(), tab.cdp_session_id.clone())
        };
        let profile = self.get_running_profile(&profile_id).await?;
        Ok((profile, cdp_sid))
    }

    async fn require_bot_tab(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
    ) -> Result<(Arc<RunningProfile>, String)> {
        self.require_bot_tab_opts(caller, tab_id, false).await
    }

    async fn require_bot_tab_opts(
        &self,
        caller: &BrowserCaller,
        tab_id: &str,
        skip_initial_navigate: bool,
    ) -> Result<(Arc<RunningProfile>, String)> {
        let cfg = self
            .db
            .browser()
            .resolve_config(caller.bot_id.as_deref(), caller.project_id.as_deref())
            .await?;
        if !cfg.enabled {
            return Err(BrowserError::PolicyDenied(
                "sandboxed browser is disabled in Settings for this Bot/Project".to_owned(),
            ));
        }

        // Fast path: tab is already running in Chromium.
        let running_hit = {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get(tab_id) {
                if tab.owner_session_id != caller.session_id {
                    return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
                }
                if let TabControlOwner::User { request_id } = &tab.control {
                    return Err(BrowserError::PausedForUserTakeover {
                        request_id: request_id.clone(),
                    });
                }
                let pid = tab.profile_id.clone();
                // Profile-wide anti-shoulder-surfing lock: block sibling tabs on the same profile
                // while any tab is handed over to the user.
                if let Some(req_id) = guard.values().find_map(|other| {
                    (other.profile_id == pid)
                        .then(|| match &other.control {
                            TabControlOwner::User { request_id } => Some(request_id.clone()),
                            TabControlOwner::Bot => None,
                        })
                        .flatten()
                }) {
                    return Err(BrowserError::PausedForUserTakeover { request_id: req_id });
                }
                let cur_order = tab.last_activity_order;
                let was_active = guard
                    .values()
                    .all(|other| other.tab_id == tab_id || other.last_activity_order <= cur_order);
                let cdp_sid = tab.cdp_session_id.clone();
                let target_id = tab.target_id.clone();
                let next_order = self
                    .next_tab_order
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tab_mut) = guard.get_mut(tab_id) {
                    tab_mut.last_activity_order = next_order;
                }
                Some((pid, cdp_sid, target_id, was_active))
            } else {
                None
            }
        };

        if let Some((profile_id, cdp_sid, target_id, was_active)) = running_hit {
            let profile = self.get_running_profile(&profile_id).await?;
            if !was_active {
                let _ = profile
                    .cdp
                    .send(
                        "Target.activateTarget",
                        json!({ "targetId": target_id }),
                        None,
                    )
                    .await;
                self.emit_live_state().await;
            }
            return Ok((profile, cdp_sid));
        }

        // Otherwise check if the tab was suspended when the previous turn ended and wake it.
        let suspended_profile_id = {
            let susp = self.suspended_tabs.lock().await;
            match susp.get(tab_id) {
                Some(s) if s.owner_session_id == caller.session_id => Some(s.profile_id.clone()),
                _ => None,
            }
        };
        let Some(profile_id) = suspended_profile_id else {
            return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
        };
        self.require_profile_not_in_takeover(&profile_id).await?;
        self.wake_suspended_tab(tab_id, Some(caller), skip_initial_navigate)
            .await
    }

    async fn resolve_ref(&self, tab_id: &str, ref_id: &str) -> Result<i64> {
        let guard = self.tabs.lock().await;
        let tab = guard
            .get(tab_id)
            .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
        tab.refs.get(ref_id).copied().ok_or_else(|| {
            BrowserError::TargetNotFound(format!(
                "element ref `{ref_id}` not found; call `browser.snapshot` first"
            ))
        })
    }
}

fn policy_allows_caller(
    policy: &BrowserSecretPolicyRecord,
    caller: &BrowserCaller,
    allowed_scopes: &[BrowserSecretScope],
    now_ms: i64,
) -> bool {
    if !matches!(
        policy.bot_access.as_str(),
        BOT_ACCESS_USE_ONLY | BOT_ACCESS_USE_AND_SAVE
    ) {
        return false;
    }
    if let Some(exp) = policy.expires_at_ms {
        if exp <= now_ms {
            return false;
        }
    }
    match policy.scope.as_str() {
        "global" => allowed_scopes.contains(&BrowserSecretScope::Global),
        "bot" => {
            allowed_scopes.contains(&BrowserSecretScope::Bot)
                && policy.bot_id.as_deref() == caller.bot_id.as_deref()
                && caller.bot_id.is_some()
        }
        "project" => {
            allowed_scopes.contains(&BrowserSecretScope::Project)
                && policy.project_id.as_deref() == caller.project_id.as_deref()
                && caller.project_id.is_some()
        }
        _ => false,
    }
}

fn find_frame_url_in_tree(frame_tree: &Value, target_frame_id: &str) -> Option<String> {
    if let Some(frame) = frame_tree.get("frame") {
        if frame.get("id").and_then(Value::as_str) == Some(target_frame_id) {
            return frame
                .get("url")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
    }
    if let Some(children) = frame_tree.get("childFrames").and_then(Value::as_array) {
        for child in children {
            if let Some(found) = find_frame_url_in_tree(child, target_frame_id) {
                return Some(found);
            }
        }
    }
    None
}

/// Verifies top-level committed URL, each target node's owning frame origin (defeating
/// cross-origin iframe credential theft), and that password nodes are `<input type="password">`
/// and TOTP/username nodes are `<input>` elements.
async fn verify_target_nodes_and_origin(
    cdp: &CdpPipeClient,
    cdp_sid: &str,
    allowed_origins: &[String],
    username_node: Option<i64>,
    password_node: Option<i64>,
    totp_node: Option<i64>,
) -> Result<()> {
    let tree = cdp
        .send("Page.getFrameTree", json!({}), Some(cdp_sid))
        .await?;
    let root_ft = tree
        .get("frameTree")
        .ok_or_else(|| BrowserError::Cdp("Page.getFrameTree missing frameTree".to_owned()))?;
    let top_url = root_ft
        .get("frame")
        .and_then(|f| f.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !origin_matches_url(allowed_origins, top_url) {
        return Err(BrowserError::PolicyDenied(format!(
            "committed top-frame origin `{top_url}` does not match allowed origins"
        )));
    }

    for (bid_opt, require_password) in [
        (username_node, false),
        (password_node, true),
        (totp_node, false),
    ] {
        let Some(bid) = bid_opt else {
            continue;
        };
        let desc = cdp
            .send(
                "DOM.describeNode",
                json!({ "backendNodeId": bid }),
                Some(cdp_sid),
            )
            .await?;
        let node = desc.get("node").ok_or_else(|| {
            BrowserError::PolicyDenied("could not inspect target DOM element".to_owned())
        })?;
        if let Some(fid) = node.get("frameId").and_then(Value::as_str) {
            let frame_url = find_frame_url_in_tree(root_ft, fid).ok_or_else(|| {
                BrowserError::PolicyDenied(
                    "could not resolve target element's owning iframe origin".to_owned(),
                )
            })?;
            if !origin_matches_url(allowed_origins, &frame_url) {
                return Err(BrowserError::PolicyDenied(format!(
                    "target element belongs to disallowed iframe origin `{frame_url}`"
                )));
            }
        }
        let name = node
            .get("nodeName")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !name.eq_ignore_ascii_case("INPUT") {
            return Err(BrowserError::PolicyDenied(format!(
                "refusing to inject credential into `<{name}>` (must be `<input>`)"
            )));
        }
        if require_password {
            let attrs = node
                .get("attributes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut is_password = false;
            for pair in attrs.as_chunks::<2>().0 {
                if pair[0]
                    .as_str()
                    .is_some_and(|k| k.eq_ignore_ascii_case("type"))
                    && pair[1]
                        .as_str()
                        .is_some_and(|v| v.eq_ignore_ascii_case("password"))
                {
                    is_password = true;
                    break;
                }
            }
            if !is_password {
                return Err(BrowserError::PolicyDenied(
                    "refusing to inject password into non-password input field".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Atomically verifies the target element inside its own DOM context and sets its value via the
/// native `HTMLInputElement.prototype.value` setter (eliminating `DOM.focus` / `onfocus` focus-
/// hijack races and working cleanly with React/Vue controlled inputs).
async fn inject_input_value_atomically(
    cdp: &CdpPipeClient,
    cdp_sid: &str,
    backend_id: i64,
    value: &str,
    require_password: bool,
) -> Result<()> {
    let resolved = cdp
        .send(
            "DOM.resolveNode",
            json!({ "backendNodeId": backend_id }),
            Some(cdp_sid),
        )
        .await?;
    let object_id = resolved
        .get("object")
        .and_then(|o| o.get("objectId"))
        .and_then(Value::as_str)
        .ok_or_else(|| BrowserError::Cdp("DOM.resolveNode missing objectId".to_owned()))?;

    let fn_decl = r#"function(val, reqPw) {
        if (!this || this.tagName !== 'INPUT') { return 'not_input'; }
        if (reqPw && String(this.type || '').toLowerCase() !== 'password') { return 'not_password'; }
        const desc = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value');
        if (desc && typeof desc.set === 'function') {
            desc.set.call(this, val);
        } else {
            this.value = val;
        }
        this.dispatchEvent(new Event('input', { bubbles: true }));
        this.dispatchEvent(new Event('change', { bubbles: true }));
        return 'ok';
    }"#;
    let call_res = cdp
        .send(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": fn_decl,
                "arguments": [
                    { "value": value },
                    { "value": require_password }
                ],
                "returnByValue": true
            }),
            Some(cdp_sid),
        )
        .await?;
    let _ = cdp
        .send(
            "Runtime.releaseObject",
            json!({ "objectId": object_id }),
            Some(cdp_sid),
        )
        .await;

    let status = call_res
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match status {
        "ok" => Ok(()),
        "not_password" => Err(BrowserError::PolicyDenied(
            "target field is no longer `<input type=\"password\">`; aborted injection".to_owned(),
        )),
        other => Err(BrowserError::PolicyDenied(format!(
            "atomic credential injection rejected (`{other}`)"
        ))),
    }
}

async fn committed_url_and_title(cdp: &CdpPipeClient, cdp_sid: &str) -> Result<(String, String)> {
    let tree = cdp
        .send("Page.getFrameTree", json!({}), Some(cdp_sid))
        .await?;
    let frame = tree.get("frameTree").and_then(|ft| ft.get("frame"));
    let url = frame
        .and_then(|f| f.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let info = cdp
        .send("Target.getTargetInfo", json!({}), Some(cdp_sid))
        .await
        .ok();
    let title = info
        .and_then(|i| {
            i.get("targetInfo")
                .and_then(|ti| ti.get("title"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_default();
    Ok((url, title))
}

fn is_ax_password_node(node: &Value, role: &str) -> bool {
    if role.eq_ignore_ascii_case("password") {
        return true;
    }
    node.get("properties")
        .and_then(Value::as_array)
        .is_some_and(|props| {
            props.iter().any(|p| {
                p.get("name").and_then(Value::as_str).is_some_and(|n| {
                    n.eq_ignore_ascii_case("protected") || n.eq_ignore_ascii_case("password")
                }) && p
                    .get("value")
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
        })
}

async fn focus_backend_node(cdp: &CdpPipeClient, cdp_sid: &str, backend_id: i64) -> Result<()> {
    let _ = cdp
        .send(
            "DOM.focus",
            json!({ "backendNodeId": backend_id }),
            Some(cdp_sid),
        )
        .await?;
    Ok(())
}

async fn select_all_and_delete(cdp: &CdpPipeClient, cdp_sid: &str) -> Result<()> {
    // Ctrl/Meta+A then Backspace clears the focused input cleanly without arbitrary JS eval.
    let modifiers = if cfg!(target_os = "macos") { 4 } else { 2 };
    let _ = cdp
        .send(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": "a", "code": "KeyA", "modifiers": modifiers }),
            Some(cdp_sid),
        )
        .await;
    let _ = cdp
        .send(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": "a", "code": "KeyA", "modifiers": modifiers }),
            Some(cdp_sid),
        )
        .await;
    let _ = cdp
        .send(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": "Backspace", "code": "Backspace" }),
            Some(cdp_sid),
        )
        .await;
    let _ = cdp
        .send(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": "Backspace", "code": "Backspace" }),
            Some(cdp_sid),
        )
        .await;
    Ok(())
}

async fn element_center(cdp: &CdpPipeClient, cdp_sid: &str, backend_id: i64) -> Result<(f64, f64)> {
    let box_model = cdp
        .send(
            "DOM.getBoxModel",
            json!({ "backendNodeId": backend_id }),
            Some(cdp_sid),
        )
        .await?;
    let quad = box_model
        .get("model")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .ok_or_else(|| BrowserError::Cdp("element has no visible box model".to_owned()))?;
    if quad.len() < 8 {
        return Err(BrowserError::Cdp("malformed content quad".to_owned()));
    }
    let xs = [
        quad[0].as_f64().unwrap_or(0.0),
        quad[2].as_f64().unwrap_or(0.0),
        quad[4].as_f64().unwrap_or(0.0),
        quad[6].as_f64().unwrap_or(0.0),
    ];
    let ys = [
        quad[1].as_f64().unwrap_or(0.0),
        quad[3].as_f64().unwrap_or(0.0),
        quad[5].as_f64().unwrap_or(0.0),
        quad[7].as_f64().unwrap_or(0.0),
    ];
    Ok((xs.iter().sum::<f64>() / 4.0, ys.iter().sum::<f64>() / 4.0))
}

async fn dispatch_click(cdp: &CdpPipeClient, cdp_sid: &str, x: f64, y: f64) -> Result<()> {
    let _ = cdp
        .send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            Some(cdp_sid),
        )
        .await?;
    let _ = cdp
        .send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
            Some(cdp_sid),
        )
        .await?;
    Ok(())
}

async fn navigate_history(cdp: &CdpPipeClient, cdp_sid: &str, delta: i64) -> Result<()> {
    let hist = cdp
        .send("Page.getNavigationHistory", json!({}), Some(cdp_sid))
        .await?;
    let cur = hist
        .get("currentIndex")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let target_idx = cur + delta;
    if target_idx < 0 {
        return Ok(());
    }
    if let Some(entry_id) = hist
        .get("entries")
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(target_idx as usize))
        .and_then(|e| e.get("id"))
        .and_then(Value::as_i64)
    {
        let _ = cdp
            .send(
                "Page.navigateToHistoryEntry",
                json!({ "entryId": entry_id }),
                Some(cdp_sid),
            )
            .await?;
    }
    Ok(())
}

async fn dispatch_cdp_input(
    cdp: &CdpPipeClient,
    cdp_sid: &str,
    input: TakeoverInput,
) -> Result<()> {
    match input {
        TakeoverInput::MouseMove { x, y } => {
            let _ = cdp
                .send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y }),
                    Some(cdp_sid),
                )
                .await?;
        }
        TakeoverInput::MouseDown { x, y, button } => {
            let _ = cdp
                .send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mousePressed", "x": x, "y": y, "button": button, "clickCount": 1 }),
                    Some(cdp_sid),
                )
                .await?;
        }
        TakeoverInput::MouseUp { x, y, button } => {
            let _ = cdp
                .send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseReleased", "x": x, "y": y, "button": button, "clickCount": 1 }),
                    Some(cdp_sid),
                )
                .await?;
        }
        TakeoverInput::Wheel {
            x,
            y,
            delta_x,
            delta_y,
        } => {
            let _ = cdp
                .send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": delta_x, "deltaY": delta_y }),
                    Some(cdp_sid),
                )
                .await?;
        }
        TakeoverInput::KeyDown {
            key,
            code,
            text,
            modifiers,
        } => {
            let effective_text = text.or_else(|| (key == "Enter").then(|| "\r".to_owned()));
            let mut params = json!({
                "type": "keyDown",
                "key": key,
                "code": code,
                "modifiers": modifiers,
            });
            if let Some(t) = effective_text {
                params["text"] = Value::String(t.clone());
                params["unmodifiedText"] = Value::String(t);
            }
            if let Some(vk) = windows_virtual_key_code(&key) {
                params["windowsVirtualKeyCode"] = json!(vk);
                params["nativeVirtualKeyCode"] = json!(vk);
            }
            let _ = cdp
                .send("Input.dispatchKeyEvent", params, Some(cdp_sid))
                .await?;
        }
        TakeoverInput::KeyUp {
            key,
            code,
            modifiers,
        } => {
            let mut params = json!({
                "type": "keyUp",
                "key": key,
                "code": code,
                "modifiers": modifiers,
            });
            if let Some(vk) = windows_virtual_key_code(&key) {
                params["windowsVirtualKeyCode"] = json!(vk);
                params["nativeVirtualKeyCode"] = json!(vk);
            }
            let _ = cdp
                .send("Input.dispatchKeyEvent", params, Some(cdp_sid))
                .await?;
        }
        TakeoverInput::InsertText { text } => {
            let _ = cdp
                .send("Input.insertText", json!({ "text": text }), Some(cdp_sid))
                .await?;
        }
        TakeoverInput::Navigate { url } => {
            let valid = validate_navigation_url(&url)?.to_string();
            let _ = cdp
                .send("Page.navigate", json!({ "url": valid }), Some(cdp_sid))
                .await?;
        }
        TakeoverInput::Back => navigate_history(cdp, cdp_sid, -1).await?,
        TakeoverInput::Forward => navigate_history(cdp, cdp_sid, 1).await?,
        TakeoverInput::Reload => {
            let _ = cdp.send("Page.reload", json!({}), Some(cdp_sid)).await?;
        }
    }
    Ok(())
}

async fn capture_live_frame(
    cdp: &CdpPipeClient,
    cdp_sid: &str,
    tab_id: &str,
    profile_id: &str,
    control: &str,
) -> Result<BrowserLiveFrame> {
    let shot = cdp
        .send(
            "Page.captureScreenshot",
            json!({ "format": "jpeg", "quality": 70 }),
            Some(cdp_sid),
        )
        .await?;
    let data = shot
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| BrowserError::Cdp("Page.captureScreenshot missing data".to_owned()))?;
    let (width, height) = match cdp
        .send("Page.getLayoutMetrics", json!({}), Some(cdp_sid))
        .await
    {
        Ok(metrics) => {
            let vp = metrics
                .get("cssLayoutViewport")
                .or_else(|| metrics.get("layoutViewport"));
            let w = vp
                .and_then(|v| v.get("clientWidth"))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
                .unwrap_or(1280) as u32;
            let h = vp
                .and_then(|v| v.get("clientHeight"))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
                .unwrap_or(800) as u32;
            (w, h)
        }
        Err(_) => (1280, 800),
    };
    let (url, title) = committed_url_and_title(cdp, cdp_sid)
        .await
        .unwrap_or_default();
    Ok(BrowserLiveFrame {
        tab_id: tab_id.to_owned(),
        profile_id: profile_id.to_owned(),
        jpeg_b64: data.to_owned(),
        width,
        height,
        url,
        title,
        control: control.to_owned(),
    })
}

async fn capture_takeover_frame(
    cdp: &CdpPipeClient,
    cdp_sid: &str,
    request_id: &str,
    tab_id: &str,
) -> Result<TakeoverFrame> {
    let shot = cdp
        .send(
            "Page.captureScreenshot",
            json!({ "format": "jpeg", "quality": 75 }),
            Some(cdp_sid),
        )
        .await?;
    let data = shot
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| BrowserError::Cdp("Page.captureScreenshot missing data".to_owned()))?;
    let (width, height) = match cdp
        .send("Page.getLayoutMetrics", json!({}), Some(cdp_sid))
        .await
    {
        Ok(metrics) => {
            let vp = metrics
                .get("cssLayoutViewport")
                .or_else(|| metrics.get("layoutViewport"));
            let w = vp
                .and_then(|v| v.get("clientWidth"))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
                .unwrap_or(1280) as u32;
            let h = vp
                .and_then(|v| v.get("clientHeight"))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0)
                .unwrap_or(800) as u32;
            (w, h)
        }
        Err(_) => (1280, 800),
    };
    let (url, _) = committed_url_and_title(cdp, cdp_sid)
        .await
        .unwrap_or_default();
    Ok(TakeoverFrame {
        request_id: request_id.to_owned(),
        tab_id: tab_id.to_owned(),
        jpeg_b64: data.to_owned(),
        width,
        height,
        url,
    })
}

fn windows_virtual_key_code(key: &str) -> Option<i64> {
    match key {
        "Backspace" => Some(8),
        "Tab" => Some(9),
        "Enter" => Some(13),
        "Shift" => Some(16),
        "Control" => Some(17),
        "Alt" => Some(18),
        "Escape" => Some(27),
        " " | "Spacebar" => Some(32),
        "PageUp" => Some(33),
        "PageDown" => Some(34),
        "End" => Some(35),
        "Home" => Some(36),
        "ArrowLeft" => Some(37),
        "ArrowUp" => Some(38),
        "ArrowRight" => Some(39),
        "ArrowDown" => Some(40),
        "Delete" => Some(46),
        _ => None,
    }
}
