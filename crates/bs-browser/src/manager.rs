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
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bs_proto::{BrowserConfig, BrowserProfileScope};
use bs_storage::{
    canonical_profile_id, BrowserSecretPolicyRecord, BrowserTakeoverRecord, StorageDb,
    BOT_ACCESS_USE_AND_SAVE, TAKEOVER_STATUS_ACTIVE, TAKEOVER_STATUS_CANCELLED,
    TAKEOVER_STATUS_RETURNED,
};
use bs_vault::{
    generate_strong_password, generate_totp_code, origin_matches_url, BrowserSecretDraft,
    BrowserSecretKind, BrowserSecretMeta, BrowserSecretPayload, BrowserSecretProviderRegistry,
    SecretStore, BUILTIN_BROWSER_PROVIDER_ID,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, oneshot, Mutex};
use zeroize::Zeroizing;

use crate::cdp_pipe::CdpPipeClient;
use crate::envelope::ProfileEnvelope;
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

/// Interactive input event sent by the user during takeover.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TakeoverInput {
    MouseMove { x: f64, y: f64 },
    MouseDown { x: f64, y: f64, button: String },
    MouseUp { x: f64, y: f64, button: String },
    Wheel { x: f64, y: f64, delta_x: f64, delta_y: f64 },
    KeyDown { key: String, code: String, text: Option<String>, modifiers: u32 },
    KeyUp { key: String, code: String, modifiers: u32 },
    /// Explicit user paste (Cmd+V in the trusted takeover window; Chromium never gets ambient clipboard).
    InsertText { text: String },
    Navigate { url: String },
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
    Click { ref_id: String },
    Type { ref_id: String, text: String, clear_first: bool },
    Press { key: String },
    Scroll { delta_x: f64, delta_y: f64 },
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
    _proxy: BrowserEgressProxy,
}

struct ManagedTab {
    tab_id: String,
    profile_id: String,
    target_id: String,
    cdp_session_id: String,
    owner_session_id: String,
    control: TabControlOwner,
    /// Map of short ref IDs (`e1`, `e2`, ...) -> `backendDOMNodeId` from the latest snapshot.
    refs: HashMap<String, i64>,
}

struct ActiveTakeover {
    request_id: String,
    tab_id: String,
    waiter: Option<oneshot::Sender<TakeoverResolution>>,
}

/// Core singleton managing all sandboxed browser processes, profiles, tabs, and takeovers.
pub struct BrowserManager {
    browsers_root: PathBuf,
    db: StorageDb,
    envelope: ProfileEnvelope,
    providers: Arc<BrowserSecretProviderRegistry>,
    profiles: Mutex<HashMap<String, Arc<RunningProfile>>>,
    tabs: Mutex<HashMap<String, ManagedTab>>,
    takeovers: Mutex<HashMap<String, ActiveTakeover>>,
    frames_tx: broadcast::Sender<TakeoverFrame>,
}

impl BrowserManager {
    pub fn new(
        browsers_root: PathBuf,
        db: StorageDb,
        secret_store: Arc<dyn SecretStore>,
        providers: Arc<BrowserSecretProviderRegistry>,
    ) -> Self {
        let (frames_tx, _) = broadcast::channel(64);
        Self {
            browsers_root,
            db,
            envelope: ProfileEnvelope::new(secret_store),
            providers,
            profiles: Mutex::new(HashMap::new()),
            tabs: Mutex::new(HashMap::new()),
            takeovers: Mutex::new(HashMap::new()),
            frames_tx,
        }
    }

    /// Subscribes to live screencast frames emitted during user takeover.
    pub fn subscribe_takeover_frames(&self) -> broadcast::Receiver<TakeoverFrame> {
        self.frames_tx.subscribe()
    }

    /// Access to the secret provider registry.
    pub fn providers(&self) -> &Arc<BrowserSecretProviderRegistry> {
        &self.providers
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

        {
            let guard = self.profiles.lock().await;
            if let Some(existing) = guard.get(&profile_id) {
                return Ok(Arc::clone(existing));
            }
        }

        let runtimes_dir = self.browsers_root.join("runtimes");
        let runtime = BrowserRuntime::discover(Some(&runtimes_dir))?;
        let profile_dir = self.browsers_root.join("profiles").join(&profile_id);
        let active_dir = self.browsers_root.join("active").join(&profile_id);
        let user_data_dir = active_dir.join("user-data");
        let tmp_dir = active_dir.join("tmp");
        let uploads_dir = active_dir.join("exchange").join("uploads");
        let downloads_dir = active_dir.join("exchange").join("downloads");

        for dir in [&profile_dir, &active_dir, &user_data_dir, &tmp_dir, &uploads_dir, &downloads_dir] {
            fs::create_dir_all(dir)?;
        }
        // Write hardened managed policy JSON read-only into active_dir.
        let policy_bytes = serde_json::to_vec_pretty(&managed_chromium_policy_json())
            .map_err(|e| BrowserError::Sandbox(format!("policy JSON encode failed: {e}")))?;
        fs::write(active_dir.join("policies.json"), policy_bytes)?;

        // Unseal persistent profile state into active_dir/user-data (skipped for Ephemeral).
        if cfg.profile_scope != BrowserProfileScope::Ephemeral {
            let env = self.envelope.clone();
            let pid = profile_id.clone();
            let pdir = profile_dir.clone();
            let udir = user_data_dir.clone();
            tokio::task::spawn_blocking(move || env.unseal_into(&pid, &pdir, &udir))
                .await
                .map_err(|e| BrowserError::Envelope(format!("unseal join error: {e}")))??;
        }

        let proxy = BrowserEgressProxy::start(BrowserProxyConfig {
            policy: cfg.network_policy,
            granted_local_endpoints: caller.granted_local_endpoints.clone(),
            allowlist: caller.egress_allowlist.clone(),
            authorizer: None,
        })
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
            _proxy: proxy,
        });

        let mut guard = self.profiles.lock().await;
        guard.insert(profile_id, Arc::clone(&running));
        Ok(running)
    }

    /// Opens a new tab owned by `caller.session_id` and optionally navigates to `url`.
    pub async fn open_tab(&self, caller: &BrowserCaller, url: Option<&str>) -> Result<TabSummary> {
        let target_url = match url {
            Some(u) if !u.trim().is_empty() => Some(validate_navigation_url(u)?.to_string()),
            _ => None,
        };
        let profile = self.ensure_profile(caller).await?;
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

        let mut final_url = "about:blank".to_owned();
        if let Some(u) = target_url {
            let _ = profile
                .cdp
                .send("Page.navigate", json!({ "url": u }), Some(&cdp_session_id))
                .await?;
            final_url = u;
        }

        let tab_id = format!("tab_{}", ulid::Ulid::new().to_string().to_lowercase());
        let managed = ManagedTab {
            tab_id: tab_id.clone(),
            profile_id: profile.profile_id.clone(),
            target_id,
            cdp_session_id,
            owner_session_id: caller.session_id.clone(),
            control: TabControlOwner::Bot,
            refs: HashMap::new(),
        };
        self.tabs.lock().await.insert(tab_id.clone(), managed);

        Ok(TabSummary {
            tab_id,
            profile_id: profile.profile_id.clone(),
            url: final_url,
            title: String::new(),
            waiting_for_user: false,
        })
    }

    /// Lists all active tabs owned by `caller.session_id`.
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
        let mut out = Vec::with_capacity(owned.len());
        for (tab_id, profile_id, cdp_sid, waiting) in owned {
            let (url, title) = if let Ok(profile) = self.get_running_profile(&profile_id).await {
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
        Ok(out)
    }

    /// Navigates an owned tab to `url` (validated scheme; blocked during user takeover).
    pub async fn navigate(&self, caller: &BrowserCaller, tab_id: &str, url: &str) -> Result<String> {
        let valid = validate_navigation_url(url)?.to_string();
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let _ = profile
            .cdp
            .send("Page.navigate", json!({ "url": valid }), Some(&cdp_sid))
            .await?;
        // Brief settle for initial frame commit.
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let (committed, _) = committed_url_and_title(&profile.cdp, &cdp_sid)
            .await
            .unwrap_or((valid, String::new()));
        Ok(committed)
    }

    /// Captures a structured accessibility snapshot (masking password values) + matching
    /// credential metadata (never secret bytes).
    pub async fn snapshot(&self, caller: &BrowserCaller, tab_id: &str) -> Result<PageSnapshot> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
        let (url, title) = committed_url_and_title(&profile.cdp, &cdp_sid).await?;
        let ax = profile
            .cdp
            .send("Accessibility.getFullAXTree", json!({ "max_depth": 12 }), Some(&cdp_sid))
            .await?;

        let mut nodes = Vec::new();
        let mut ref_map = HashMap::new();
        if let Some(arr) = ax.get("nodes").and_then(Value::as_array) {
            let mut idx = 1usize;
            for node in arr {
                if node.get("ignored").and_then(Value::as_bool).unwrap_or(false) {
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
                if role.is_empty() || matches!(role.as_str(), "none" | "generic" | "InlineTextBox") {
                    continue;
                }
                let name = node
                    .get("name")
                    .and_then(|n| n.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let is_password = is_ax_password_node(node, &role);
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

    /// Captures a viewport PNG screenshot (blocked during user takeover).
    pub async fn screenshot(&self, caller: &BrowserCaller, tab_id: &str) -> Result<Vec<u8>> {
        let (profile, cdp_sid) = self.require_bot_tab(caller, tab_id).await?;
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
        Ok(())
    }

    /// Closes a Bot-owned tab.
    pub async fn close_tab(&self, caller: &BrowserCaller, tab_id: &str) -> Result<()> {
        let tab = {
            let mut guard = self.tabs.lock().await;
            let Some(t) = guard.get(tab_id) else {
                return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
            };
            if t.owner_session_id != caller.session_id {
                return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
            }
            guard.remove(tab_id)
        };
        if let Some(tab) = tab {
            if let Ok(profile) = self.get_running_profile(&tab.profile_id).await {
                let _ = profile
                    .cdp
                    .send("Target.closeTarget", json!({ "targetId": tab.target_id }), None)
                    .await;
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

    /// Lists downloaded filenames inside the browser's isolated `exchange/downloads/` folder.
    pub async fn list_downloads(&self, caller: &BrowserCaller, tab_id: &str) -> Result<Vec<String>> {
        let (profile, _) = self.require_bot_tab(caller, tab_id).await?;
        let mut files = Vec::new();
        if let Ok(entries) = fs::read_dir(&profile.downloads_dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file()) {
                    if let Some(name) = entry.file_name().to_str() {
                        files.push(name.to_owned());
                    }
                }
            }
        }
        files.sort();
        Ok(files)
    }

    /// Copies a downloaded file out of `exchange/downloads/` into a Core-verified Bot destination.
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
            return Err(BrowserError::PolicyDenied("invalid download name".to_owned()));
        }
        let (profile, _) = self.require_bot_tab(caller, tab_id).await?;
        let src = profile.downloads_dir.join(download_name);
        if !src.is_file() {
            return Err(BrowserError::TargetNotFound(format!(
                "download `{download_name}` not found"
            )));
        }
        if let Some(parent) = verified_dest_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = fs::copy(&src, verified_dest_path)?;
        Ok(bytes)
    }

    // --- Zero-Knowledge Browser Secret Operations ----------------------------------------

    /// Lists matching credential metadata (never secret bytes) for `url` and `caller`.
    pub async fn list_credentials_for_url(
        &self,
        caller: &BrowserCaller,
        url: &str,
    ) -> Result<Vec<BrowserSecretMeta>> {
        let policies = self.db.browser().list_secret_policies().await?;
        let mut out = Vec::new();
        for p in policies {
            if !policy_allows_caller(&p, caller) {
                continue;
            }
            if !url.is_empty() && !origin_matches_url(&p.allowed_origins, url) {
                continue;
            }
            out.push(BrowserSecretMeta {
                provider_id: p.provider_id,
                external_item_id: p.external_item_id,
                label: p.label,
                kind: BrowserSecretKind::parse(&p.kind).unwrap_or(BrowserSecretKind::Login),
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
    /// 1. Committed CDP frame origin matches the policy's `allowed_origins`.
    /// 2. `password_ref` (if provided) resolves to a genuine `<input type="password">`.
    /// 3. Secret scope & bot access policy permit this caller.
    ///
    /// Returns the raw secret values inside [`Zeroizing`] solely so Core can register them with
    /// the session's `SecretScrubber` (never returned to the Bot).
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
        let (committed_url, _) = committed_url_and_title(&profile.cdp, &cdp_sid).await?;

        let policy = self
            .db
            .browser()
            .get_secret_policy(secret_id)
            .await?
            .ok_or_else(|| {
                BrowserError::TargetNotFound(format!("browser secret `{secret_id}` not found"))
            })?;
        if !policy_allows_caller(&policy, caller) {
            return Err(BrowserError::PolicyDenied(format!(
                "Bot is not permitted to use browser secret `{secret_id}`"
            )));
        }
        if policy.require_per_use_approval {
            return Err(BrowserError::PolicyDenied(format!(
                "browser secret `{secret_id}` requires explicit user approval before filling"
            )));
        }
        if !origin_matches_url(&policy.allowed_origins, &committed_url) {
            return Err(BrowserError::PolicyDenied(format!(
                "committed origin `{committed_url}` does not match allowed origins for `{secret_id}`"
            )));
        }

        // Verify password target is actually `<input type="password">` BEFORE fetching secret.
        let password_node = match password_ref {
            Some(r) => {
                let bid = self.resolve_ref(tab_id, r).await?;
                verify_password_input(&profile.cdp, &cdp_sid, bid).await?;
                Some(bid)
            }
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

        let provider = self.providers.get(&policy.provider_id).ok_or_else(|| {
            BrowserError::TargetNotFound(format!(
                "secret provider `{}` is not connected",
                policy.provider_id
            ))
        })?;
        let payload = provider.fetch_payload(&policy.external_item_id).await?;
        let scrub_values = Zeroizing::new(payload.sensitive_values());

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

        if let Some(bid) = username_node {
            focus_backend_node(&profile.cdp, &cdp_sid, bid).await?;
            select_all_and_delete(&profile.cdp, &cdp_sid).await?;
            let _ = profile
                .cdp
                .send("Input.insertText", json!({ "text": username }), Some(&cdp_sid))
                .await?;
        }
        if let Some(bid) = password_node {
            focus_backend_node(&profile.cdp, &cdp_sid, bid).await?;
            select_all_and_delete(&profile.cdp, &cdp_sid).await?;
            let _ = profile
                .cdp
                .send("Input.insertText", json!({ "text": password }), Some(&cdp_sid))
                .await?;
        }
        if let Some(bid) = totp_node {
            let secret = totp_secret.as_deref().ok_or_else(|| {
                BrowserError::PolicyDenied(format!(
                    "browser secret `{secret_id}` has no TOTP seed configured"
                ))
            })?;
            let code = generate_totp_code(secret, None)?;
            focus_backend_node(&profile.cdp, &cdp_sid, bid).await?;
            select_all_and_delete(&profile.cdp, &cdp_sid).await?;
            let _ = profile
                .cdp
                .send(
                    "Input.insertText",
                    json!({ "text": code.as_str() }),
                    Some(&cdp_sid),
                )
                .await?;
        }
        if submit {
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
        }

        let actor = caller
            .bot_id
            .as_deref()
            .unwrap_or(caller.session_id.as_str());
        let _ = self.db.browser().record_secret_use(secret_id, actor).await;
        Ok(scrub_values)
    }

    /// Blindly registers a new website account: Core generates a 32-char CSPRNG password, saves
    /// the user-facing `Login` into `provider_id` (Bot Swarm Vault or 1Password `"Bot Swarm"`
    /// vault), records its policy in `state.db`, and fills the form fields via CDP.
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
        let (committed_url, _) = committed_url_and_title(&profile.cdp, &cdp_sid).await?;
        let parsed = validate_navigation_url(&committed_url)?;
        let origin = format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap_or_default(),
            parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
        );

        let pw_bid = self.resolve_ref(tab_id, password_ref).await?;
        verify_password_input(&profile.cdp, &cdp_sid, pw_bid).await?;
        let confirm_bid = match confirm_password_ref {
            Some(r) => {
                let bid = self.resolve_ref(tab_id, r).await?;
                verify_password_input(&profile.cdp, &cdp_sid, bid).await?;
                Some(bid)
            }
            None => None,
        };
        let user_bid = match username_ref {
            Some(r) => Some(self.resolve_ref(tab_id, r).await?),
            None => None,
        };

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
        let meta = provider
            .upsert_item(BrowserSecretDraft {
                external_item_id: None,
                label: label.to_owned(),
                allowed_origins: vec![origin.clone()],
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

        let secret_id = format!("bsec_{}", ulid::Ulid::new().to_string().to_lowercase());
        let actor = caller
            .bot_id
            .as_deref()
            .unwrap_or(caller.session_id.as_str());
        self.db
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
                    scope: if caller.bot_id.is_some() {
                        "bot".to_owned()
                    } else {
                        "global".to_owned()
                    },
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

        if let Some(bid) = user_bid {
            focus_backend_node(&profile.cdp, &cdp_sid, bid).await?;
            select_all_and_delete(&profile.cdp, &cdp_sid).await?;
            let _ = profile
                .cdp
                .send("Input.insertText", json!({ "text": username }), Some(&cdp_sid))
                .await?;
        }
        focus_backend_node(&profile.cdp, &cdp_sid, pw_bid).await?;
        select_all_and_delete(&profile.cdp, &cdp_sid).await?;
        let _ = profile
            .cdp
            .send(
                "Input.insertText",
                json!({ "text": password.as_str() }),
                Some(&cdp_sid),
            )
            .await?;
        if let Some(bid) = confirm_bid {
            focus_backend_node(&profile.cdp, &cdp_sid, bid).await?;
            select_all_and_delete(&profile.cdp, &cdp_sid).await?;
            let _ = profile
                .cdp
                .send(
                    "Input.insertText",
                    json!({ "text": password.as_str() }),
                    Some(&cdp_sid),
                )
                .await?;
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
        let cookies_json = serde_json::to_string(&cookies.get("cookies").cloned().unwrap_or(json!([])))
            .map_err(|e| BrowserError::Cdp(format!("cookie encode failed: {e}")))?;

        let meta = self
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
        self.db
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
                    scope: if caller.bot_id.is_some() {
                        "bot".to_owned()
                    } else {
                        "global".to_owned()
                    },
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
                tab_id: tab_id.to_owned(),
                waiter: Some(tx),
            },
        );
        Ok((record, rx))
    }

    /// Called by the Core-trusted takeover window when the user clicks **Take Control**.
    /// Starts CDP `Page.startScreencast` and forwards frames to [`Self::subscribe_takeover_frames`].
    pub async fn start_takeover(&self, request_id: &str, actor: &str) -> Result<String> {
        let tab_id = {
            let guard = self.takeovers.lock().await;
            guard
                .get(request_id)
                .map(|t| t.tab_id.clone())
                .ok_or_else(|| BrowserError::TargetNotFound(request_id.to_owned()))?
        };
        let (profile, cdp_sid) = self.tab_profile_and_cdp(&tab_id).await?;
        self.db
            .browser()
            .update_takeover_status(request_id, TAKEOVER_STATUS_ACTIVE, None, actor)
            .await?;

        let _ = profile
            .cdp
            .send(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 75,
                    "maxWidth": 1280,
                    "maxHeight": 800,
                    "everyNthFrame": 1,
                }),
                Some(&cdp_sid),
            )
            .await?;

        // Forward screencast frames in a background task until stopped.
        let mut rx = profile.cdp.subscribe_events();
        let cdp_ack = Arc::clone(&profile.cdp);
        let frames_tx = self.frames_tx.clone();
        let req_id = request_id.to_owned();
        let tid = tab_id.clone();
        let sid_match = cdp_sid.clone();
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if ev.method == "Page.screencastFrame"
                    && ev.session_id.as_deref() == Some(sid_match.as_str())
                {
                    let Some(data) = ev.params.get("data").and_then(Value::as_str) else {
                        continue;
                    };
                    let meta = ev.params.get("metadata");
                    let width = meta
                        .and_then(|m| m.get("deviceWidth"))
                        .and_then(Value::as_u64)
                        .unwrap_or(1280) as u32;
                    let height = meta
                        .and_then(|m| m.get("deviceHeight"))
                        .and_then(Value::as_u64)
                        .unwrap_or(800) as u32;
                    let (url, _) = committed_url_and_title(&cdp_ack, &sid_match)
                        .await
                        .unwrap_or_default();
                    let _ = frames_tx.send(TakeoverFrame {
                        request_id: req_id.clone(),
                        tab_id: tid.clone(),
                        jpeg_b64: data.to_owned(),
                        width,
                        height,
                        url,
                    });
                    if let Some(frame_sid) = ev.params.get("sessionId").and_then(Value::as_i64) {
                        let _ = cdp_ack
                            .send(
                                "Page.screencastFrameAck",
                                json!({ "sessionId": frame_sid }),
                                Some(&sid_match),
                            )
                            .await;
                    }
                }
            }
        });

        Ok(tab_id)
    }

    /// Forwards one user input event from `core-browser-takeover` into the active takeover tab.
    pub async fn send_takeover_input(&self, request_id: &str, input: TakeoverInput) -> Result<()> {
        let tab_id = {
            let guard = self.takeovers.lock().await;
            guard
                .get(request_id)
                .map(|t| t.tab_id.clone())
                .ok_or_else(|| BrowserError::TargetNotFound(request_id.to_owned()))?
        };
        let (profile, cdp_sid) = self.tab_profile_and_cdp(&tab_id).await?;
        match input {
            TakeoverInput::MouseMove { x, y } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseMoved", "x": x, "y": y }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            TakeoverInput::MouseDown { x, y, button } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mousePressed", "x": x, "y": y, "button": button, "clickCount": 1 }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            TakeoverInput::MouseUp { x, y, button } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseReleased", "x": x, "y": y, "button": button, "clickCount": 1 }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            TakeoverInput::Wheel { x, y, delta_x, delta_y } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": delta_x, "deltaY": delta_y }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            TakeoverInput::KeyDown { key, code, text, modifiers } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyDown", "key": key, "code": code, "text": text, "modifiers": modifiers }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            TakeoverInput::KeyUp { key, code, modifiers } => {
                let _ = profile
                    .cdp
                    .send(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyUp", "key": key, "code": code, "modifiers": modifiers }),
                        Some(&cdp_sid),
                    )
                    .await?;
            }
            TakeoverInput::InsertText { text } => {
                let _ = profile
                    .cdp
                    .send("Input.insertText", json!({ "text": text }), Some(&cdp_sid))
                    .await?;
            }
            TakeoverInput::Navigate { url } => {
                let valid = validate_navigation_url(&url)?.to_string();
                let _ = profile
                    .cdp
                    .send("Page.navigate", json!({ "url": valid }), Some(&cdp_sid))
                    .await?;
            }
            TakeoverInput::Back => navigate_history(&profile.cdp, &cdp_sid, -1).await?,
            TakeoverInput::Forward => navigate_history(&profile.cdp, &cdp_sid, 1).await?,
            TakeoverInput::Reload => {
                let _ = profile
                    .cdp
                    .send("Page.reload", json!({}), Some(&cdp_sid))
                    .await?;
            }
        }
        Ok(())
    }

    /// Ends temporary user handover, stops screencasting, releases the `Owner::User` lock,
    /// and resumes the waiting Bot without leaking any keystrokes or intermediate frames.
    pub async fn finish_takeover(
        &self,
        request_id: &str,
        cancelled: bool,
        user_note: Option<String>,
        actor: &str,
    ) -> Result<TakeoverResolution> {
        let active = self
            .takeovers
            .lock()
            .await
            .remove(request_id)
            .ok_or_else(|| BrowserError::TargetNotFound(request_id.to_owned()))?;

        let mut current_url = String::new();
        if let Ok((profile, cdp_sid)) = self.tab_profile_and_cdp(&active.tab_id).await {
            let _ = profile
                .cdp
                .send("Page.stopScreencast", json!({}), Some(&cdp_sid))
                .await;
            if let Ok((u, _)) = committed_url_and_title(&profile.cdp, &cdp_sid).await {
                current_url = u;
            }
        }
        {
            let mut guard = self.tabs.lock().await;
            if let Some(tab) = guard.get_mut(&active.tab_id) {
                tab.control = TabControlOwner::Bot;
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
        Ok(resolution)
    }

    /// Gracefully shuts down one running browser profile, re-sealing its encrypted envelope at
    /// rest and wiping `active/<profile_id>`.
    pub async fn shutdown_profile(&self, profile_id: &str) -> Result<()> {
        let running = self.profiles.lock().await.remove(profile_id);
        let Some(running) = running else {
            return Ok(());
        };
        self.tabs
            .lock()
            .await
            .retain(|_, tab| tab.profile_id != profile_id);
        running.cdp.shutdown().await;

        if running.scope != BrowserProfileScope::Ephemeral {
            let env = self.envelope.clone();
            let pid = running.profile_id.clone();
            let udir = running.user_data_dir.clone();
            let pdir = running.profile_dir.clone();
            tokio::task::spawn_blocking(move || env.seal_from(&pid, &udir, &pdir))
                .await
                .map_err(|e| BrowserError::Envelope(format!("seal join error: {e}")))??;
        }
        let _ = fs::remove_dir_all(&running.active_dir);
        Ok(())
    }

    /// Shuts down and seals every running browser profile (called on daemon exit).
    pub async fn shutdown_all(&self) {
        let ids: Vec<String> = self.profiles.lock().await.keys().cloned().collect();
        for id in ids {
            let _ = self.shutdown_profile(&id).await;
        }
    }

    // --- Internal helpers ----------------------------------------------------------------

    async fn get_running_profile(&self, profile_id: &str) -> Result<Arc<RunningProfile>> {
        self.profiles
            .lock()
            .await
            .get(profile_id)
            .cloned()
            .ok_or_else(|| BrowserError::TargetNotFound(format!("profile `{profile_id}` not active")))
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
        let (profile_id, cdp_sid) = {
            let guard = self.tabs.lock().await;
            let tab = guard
                .get(tab_id)
                .ok_or_else(|| BrowserError::TargetNotFound(tab_id.to_owned()))?;
            if tab.owner_session_id != caller.session_id {
                return Err(BrowserError::TargetNotFound(tab_id.to_owned()));
            }
            if let TabControlOwner::User { request_id } = &tab.control {
                return Err(BrowserError::PausedForUserTakeover {
                    request_id: request_id.clone(),
                });
            }
            (tab.profile_id.clone(), tab.cdp_session_id.clone())
        };
        let profile = self.get_running_profile(&profile_id).await?;
        Ok((profile, cdp_sid))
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

fn policy_allows_caller(policy: &BrowserSecretPolicyRecord, caller: &BrowserCaller) -> bool {
    if policy.bot_access == bs_storage::BOT_ACCESS_DENIED {
        return false;
    }
    match policy.scope.as_str() {
        "global" => true,
        "bot" => policy.bot_id.as_deref() == caller.bot_id.as_deref() && caller.bot_id.is_some(),
        "project" => {
            policy.project_id.as_deref() == caller.project_id.as_deref()
                && caller.project_id.is_some()
        }
        _ => false,
    }
}

async fn committed_url_and_title(cdp: &CdpPipeClient, cdp_sid: &str) -> Result<(String, String)> {
    let tree = cdp.send("Page.getFrameTree", json!({}), Some(cdp_sid)).await?;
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
                p.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case("protected") || n.eq_ignore_ascii_case("password"))
                    && p.get("value")
                        .and_then(|v| v.get("value"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
            })
        })
}

async fn verify_password_input(cdp: &CdpPipeClient, cdp_sid: &str, backend_id: i64) -> Result<()> {
    let desc = cdp
        .send(
            "DOM.describeNode",
            json!({ "backendNodeId": backend_id }),
            Some(cdp_sid),
        )
        .await?;
    let node = desc.get("node").ok_or_else(|| {
        BrowserError::PolicyDenied("could not inspect target DOM element".to_owned())
    })?;
    let name = node
        .get("nodeName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !name.eq_ignore_ascii_case("INPUT") {
        return Err(BrowserError::PolicyDenied(format!(
            "refusing to inject password into `<{name}>` (must be `<input type=\"password\">`)"
        )));
    }
    let attrs = node
        .get("attributes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut is_password = false;
    for pair in attrs.as_chunks::<2>().0 {
        if pair[0].as_str().is_some_and(|k| k.eq_ignore_ascii_case("type"))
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
            "refusing to inject password into non-password input field (prevents screenshot/snapshot exfiltration)".to_owned(),
        ));
    }
    Ok(())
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
    let cur = hist.get("currentIndex").and_then(Value::as_i64).unwrap_or(0);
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
