//! Core-trusted IPC commands for Settings -> Browser & Secrets (`core-browser`), the
//! Approval Panel takeover cards (`main-skin`), and the Core-owned Takeover Window
//! (`core-browser-takeover`) (`Plan 13`).

use std::sync::Arc;

use bs_browser::{
    BrowserLiveFrame, BrowserLiveState, BrowserLiveTab, BrowserRuntime, TakeoverFrame,
    TakeoverInput, TakeoverResolution,
};
use bs_proto::{BrowserConfig, BrowserNetworkPolicy, BrowserProfileScope};
use bs_storage::{
    BrowserProfileRecord, BrowserSecretPolicyRecord, BrowserSecretProviderRecord,
    BrowserSettingsOverride, BrowserTakeoverRecord, BOT_ACCESS_DENIED, BOT_ACCESS_USE_AND_SAVE,
    BOT_ACCESS_USE_ONLY, BROWSER_SCOPE_NODE,
};
use bs_vault::{
    bootstrap_onepassword_service_account, find_op_binary, generate_totp_code,
    normalize_origin_pattern, onepassword_token_vault_key, origin_matches_url,
    validate_onepassword_vault_name, verify_onepassword_single_vault_whitelist, BrowserSecretDraft,
    BrowserSecretKind, BrowserSecretPayload, BrowserSecretProvider, OnePasswordConfig,
    OnePasswordProvider, SecretProviderCapabilities, SecretProviderStatus,
    BUILTIN_BROWSER_PROVIDER_ID, DEFAULT_ONEPASSWORD_VAULT, ONEPASSWORD_PROVIDER_KIND,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, EventTarget, Manager, State, WebviewWindow};
use zeroize::Zeroizing;

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{ensure_approval_caller, MAIN_SKIN_WINDOW_LABEL};
use crate::state::DesktopHostState;
use crate::trusted_ui::{
    caller_label, touchid_macos::BiometricOutcome, TRUSTED_WINDOW_BROWSER,
    TRUSTED_WINDOW_BROWSER_TAKEOVER,
};

/// Event streaming live JPEG screencast frames exclusively to `core-browser-takeover`.
pub const EVENT_TAKEOVER_FRAME: &str = "bs://browser-takeover-frame";

/// Event telling `core-browser-takeover` which takeover request is now active.
pub const EVENT_TAKEOVER_ACTIVE: &str = "bs://browser-takeover-active";

/// Event broadcasting live running browser tabs to `main-skin`.
pub const EVENT_BROWSER_LIVE_STATE: &str = "bs://browser-live-state";

/// Event streaming live browser render frames (JPEG) to `main-skin`.
pub const EVENT_BROWSER_LIVE_FRAME: &str = "bs://browser-live-frame";

/// Event telling `main-skin` to expand its in-window browser popup (e.g. from ApprovalPanel).
pub const EVENT_BROWSER_LIVE_EXPAND: &str = "bs://browser-live-expand";

fn ensure_browser_settings_caller(label: &str) -> Result<()> {
    if label == TRUSTED_WINDOW_BROWSER {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: label.to_owned(),
        })
    }
}

fn ensure_takeover_window_caller(label: &str) -> Result<()> {
    if label == TRUSTED_WINDOW_BROWSER_TAKEOVER {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: label.to_owned(),
        })
    }
}

/// Summary of the managed `chrome-headless-shell` runtime shown in Settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserRuntimeView {
    pub installed: bool,
    pub version: Option<String>,
    pub source: Option<String>,
    pub executable: Option<String>,
}

/// Live status of one browser secret provider shown in Settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProviderView {
    pub provider_id: String,
    pub kind: String,
    pub display_name: String,
    pub vault_name: Option<String>,
    pub read_only: bool,
    pub capabilities: SecretProviderCapabilities,
    pub status: SecretProviderStatus,
    pub op_cli_installed: bool,
}

/// Complete view returned by `browser_settings_view` (never includes secret bytes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSettingsView {
    pub runtime: BrowserRuntimeView,
    pub node_config: BrowserConfig,
    pub profiles: Vec<BrowserProfileRecord>,
    pub providers: Vec<BrowserProviderView>,
    pub secrets: Vec<BrowserSecretPolicyRecord>,
    pub op_cli_installed: bool,
    pub bots: Vec<(String, String)>,
    pub projects: Vec<(String, String)>,
}

/// Revealed secret payload returned ONLY after Touch ID verification in `core-browser`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevealedBrowserSecret {
    pub secret_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub totp_code: Option<String>,
    pub notes: Option<String>,
}

/// Pending takeover item rendered in `<ApprovalPanel>` (and `core-browser-takeover`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTakeoverView {
    pub request_id: String,
    pub profile_id: String,
    pub tab_id: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub reason: String,
    pub url: String,
    pub status: String,
    pub created_at_ms: i64,
}

impl From<BrowserTakeoverRecord> for BrowserTakeoverView {
    fn from(r: BrowserTakeoverRecord) -> Self {
        Self {
            request_id: r.request_id,
            profile_id: r.profile_id,
            tab_id: r.tab_id,
            session_id: r.session_id,
            bot_id: r.bot_id,
            project_id: r.project_id,
            reason: r.reason,
            url: r.url,
            status: r.status,
            created_at_ms: r.created_at_ms,
        }
    }
}

/// Initial live browser snapshot returned by `browser_live_state`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserLiveSnapshot {
    pub tabs: Vec<BrowserLiveTab>,
    pub active_tab_id: Option<String>,
    pub initial_frame: Option<BrowserLiveFrame>,
}

/// Payload of `EVENT_BROWSER_LIVE_EXPAND`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserLiveExpandEvent {
    pub tab_id: String,
    pub request_id: Option<String>,
}

/// State shown inside the Core-owned `core-browser-takeover` window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeoverWindowState {
    pub active: Option<BrowserTakeoverView>,
    pub matching_secrets: Vec<BrowserSecretPolicyRecord>,
    pub initial_frame: Option<TakeoverFrame>,
}

/// Tracks which takeover request is currently active (managed by Tauri).
#[derive(Debug, Default)]
pub struct TakeoverWindowTracker {
    active_request_id: std::sync::Mutex<Option<String>>,
}

/// Spawns background tasks that forward live browser tab state and render frames from
/// `BrowserManager` exclusively to the main skin window (`main-skin`).
pub fn spawn_browser_live_forwarders(app: &AppHandle) {
    let Some(browser) = app
        .try_state::<DesktopHostState>()
        .and_then(|s| s.browser.clone())
    else {
        return;
    };

    let mut state_rx = browser.subscribe_live_state();
    let app_for_state = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match state_rx.recv().await {
                Ok(live_state) => {
                    let _ = app_for_state.emit_to(
                        EventTarget::webview_window(MAIN_SKIN_WINDOW_LABEL),
                        EVENT_BROWSER_LIVE_STATE,
                        &live_state,
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let mut frame_rx = browser.subscribe_live_frames();
    let app_for_frames = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match frame_rx.recv().await {
                Ok(frame) => {
                    let _ = app_for_frames.emit_to(
                        EventTarget::webview_window(MAIN_SKIN_WINDOW_LABEL),
                        EVENT_BROWSER_LIVE_FRAME,
                        &frame,
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

impl TakeoverWindowTracker {
    pub fn set_active(&self, request_id: Option<String>) {
        *self
            .active_request_id
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = request_id;
    }

    pub fn active(&self) -> Option<String> {
        self.active_request_id
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

// =========================================================================================
// Settings -> Browser & Secrets (`core-browser` only)
// =========================================================================================

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_settings_view(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
) -> Result<BrowserSettingsView> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    browser_settings_view_impl(&state).await
}

pub async fn browser_settings_view_impl(state: &DesktopHostState) -> Result<BrowserSettingsView> {
    let runtimes_dir = state.paths.browser_runtimes_dir();
    let runtime = match BrowserRuntime::discover(Some(&runtimes_dir)) {
        Ok(rt) => BrowserRuntimeView {
            installed: true,
            version: rt.version,
            source: Some(rt.source),
            executable: Some(rt.executable.to_string_lossy().into_owned()),
        },
        Err(_) => BrowserRuntimeView {
            installed: false,
            version: None,
            source: None,
            executable: None,
        },
    };

    let node_config = state.db.browser().resolve_config(None, None).await?;
    let profiles = state.db.browser().list_profiles().await?;
    let secrets = state.db.browser().list_secret_policies().await?;
    let op_cli_installed = find_op_binary(None).is_some();

    let saved_providers = state.db.browser().list_providers().await?;
    let mut providers = Vec::new();
    if let Some(reg) = &state.browser_secret_providers {
        for p in reg.list() {
            let saved = saved_providers.iter().find(|r| r.provider_id == p.id());
            let vault_name = saved.and_then(|r| {
                serde_json::from_str::<OnePasswordConfig>(&r.config_json)
                    .ok()
                    .map(|c| c.vault_name)
            });
            let read_only = saved.is_some_and(|r| r.read_only) || !p.capabilities().supports_write;
            let status = p.status().await;
            providers.push(BrowserProviderView {
                provider_id: p.id().to_owned(),
                kind: p.kind().to_owned(),
                display_name: p.display_name().to_owned(),
                vault_name,
                read_only,
                capabilities: p.capabilities(),
                status,
                op_cli_installed,
            });
        }
    }

    let world = state.world_hub.snapshot();
    let bots = world
        .bots
        .into_iter()
        .map(|b| (b.id.to_string(), b.name))
        .collect();
    let projects = world
        .projects
        .into_iter()
        .map(|p| (p.id.to_string(), p.name))
        .collect();

    Ok(BrowserSettingsView {
        runtime,
        node_config,
        profiles,
        providers,
        secrets,
        op_cli_installed,
        bots,
        projects,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_runtime_install(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
) -> Result<BrowserRuntimeView> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    let runtimes_dir = state.paths.browser_runtimes_dir();
    let rt = BrowserRuntime::install_managed_headless_shell(&runtimes_dir)
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    Ok(BrowserRuntimeView {
        installed: true,
        version: rt.version,
        source: Some(rt.source),
        executable: Some(rt.executable.to_string_lossy().into_owned()),
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_settings_save(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    scope_key: Option<String>,
    enabled: Option<bool>,
    profile_scope: Option<String>,
    network_policy: Option<String>,
) -> Result<BrowserConfig> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    let key = scope_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(BROWSER_SCOPE_NODE)
        .to_owned();
    let parsed_scope = match profile_scope.as_deref().filter(|s| !s.is_empty()) {
        Some(raw) => Some(BrowserProfileScope::parse(raw).ok_or_else(|| {
            DesktopError::InvalidArgument(format!("unknown profile_scope `{raw}`"))
        })?),
        None => None,
    };
    let parsed_net = match network_policy.as_deref().filter(|s| !s.is_empty()) {
        Some(raw) => Some(BrowserNetworkPolicy::parse(raw).ok_or_else(|| {
            DesktopError::InvalidArgument(format!("unknown network_policy `{raw}`"))
        })?),
        None => None,
    };
    state
        .db
        .browser()
        .upsert_settings(
            BrowserSettingsOverride {
                scope_key: key,
                enabled,
                profile_scope: parsed_scope,
                network_policy: parsed_net,
                secret_scopes: None,
                updated_at_ms: 0,
            },
            "trusted_window:core-browser",
        )
        .await?;
    Ok(state.db.browser().resolve_config(None, None).await?)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_profile_delete(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    profile_id: String,
) -> Result<bool> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    if let Some(browser) = &state.browser {
        let _ = browser.shutdown_profile(&profile_id).await;
    }
    if let Ok(pdir) = state.paths.browser_profile_dir(&profile_id) {
        let store = Arc::clone(state.providers.store());
        let pid = profile_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let env = bs_browser::ProfileEnvelope::new(store);
            let _ = env.delete_profile_state(&pid, &pdir);
            let _ = std::fs::remove_dir_all(&pdir);
        })
        .await;
    }
    Ok(state
        .db
        .browser()
        .delete_profile(&profile_id, "trusted_window:core-browser")
        .await?)
}

/// Connects 1Password via 1-click Service Account bootstrap (dedicated `"Bot Swarm"` vault)
/// OR stores a user-pasted Service Account token (`ops_...`).
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_provider_connect_1password(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    vault_name: Option<String>,
    read_only: Option<bool>,
    service_account_token: Option<String>,
) -> Result<BrowserProviderView> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    let reg = state
        .browser_secret_providers
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("secret store unavailable".to_owned()))?;
    let store = Arc::clone(state.providers.store());
    let vault = validate_onepassword_vault_name(
        vault_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ONEPASSWORD_VAULT),
    )
    .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    let ro = read_only.unwrap_or(false);
    let mut cfg = OnePasswordConfig {
        provider_id: ONEPASSWORD_PROVIDER_KIND.to_owned(),
        display_name: format!("1Password ({vault})"),
        vault_name: vault.clone(),
        vault_id: None,
        read_only: ro,
        op_binary: None,
    };

    let provider = match service_account_token
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        Some(token) => {
            if !token.starts_with("ops_") {
                return Err(DesktopError::InvalidArgument(
                    "invalid 1Password Service Account token (expected `ops_...`)".to_owned(),
                ));
            }
            // Enforce single-vault whitelist BEFORE persisting the token in Keychain.
            let op_bin = find_op_binary(None).ok_or_else(|| {
                DesktopError::InvalidArgument(
                    "1Password CLI (`op`) is required to verify single-vault whitelist".to_owned(),
                )
            })?;
            let (verified_id, verified_name) =
                verify_onepassword_single_vault_whitelist(&op_bin, &token, None, &vault)
                    .await
                    .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
            cfg.vault_id = Some(verified_id);
            cfg.vault_name = verified_name.clone();
            cfg.display_name = format!("1Password ({verified_name})");

            OnePasswordProvider::store_service_account_token(
                Arc::clone(&store),
                &cfg.provider_id,
                Zeroizing::new(token),
            )
            .await
            .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
            OnePasswordProvider::new(Arc::clone(&store), cfg.clone())
                .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?
        }
        None => {
            let node_name = state
                .world_hub
                .snapshot()
                .nodes
                .into_iter()
                .find(|n| n.is_local)
                .map(|n| n.name)
                .unwrap_or_else(|| "local".to_owned());
            let bootstrapped =
                bootstrap_onepassword_service_account(Arc::clone(&store), &cfg, &node_name)
                    .await
                    .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
            cfg = bootstrapped.config().clone();
            bootstrapped
        }
    };

    let vault = cfg.vault_name.clone();

    let provider = Arc::new(provider);
    let status = provider.status().await;
    let caps = provider.capabilities();
    reg.register(provider);

    let cfg_json =
        serde_json::to_string(&cfg).map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    state
        .db
        .browser()
        .upsert_provider(
            BrowserSecretProviderRecord {
                provider_id: cfg.provider_id.clone(),
                kind: ONEPASSWORD_PROVIDER_KIND.to_owned(),
                display_name: cfg.display_name.clone(),
                config_json: cfg_json,
                enabled: true,
                read_only: ro,
                created_at_ms: 0,
                updated_at_ms: 0,
            },
            "trusted_window:core-browser",
        )
        .await?;

    Ok(BrowserProviderView {
        provider_id: cfg.provider_id,
        kind: ONEPASSWORD_PROVIDER_KIND.to_owned(),
        display_name: cfg.display_name,
        vault_name: Some(vault),
        read_only: ro,
        capabilities: caps,
        status,
        op_cli_installed: find_op_binary(None).is_some(),
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_provider_disconnect(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    provider_id: String,
) -> Result<bool> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    if provider_id == BUILTIN_BROWSER_PROVIDER_ID {
        return Err(DesktopError::InvalidArgument(
            "Bot Swarm Vault cannot be disconnected".to_owned(),
        ));
    }
    if let Some(reg) = &state.browser_secret_providers {
        reg.unregister(&provider_id);
    }
    let key = onepassword_token_vault_key(&provider_id);
    let store = Arc::clone(state.providers.store());
    let _ = tokio::task::spawn_blocking(move || store.delete_secret(&key)).await;
    Ok(state
        .db
        .browser()
        .delete_provider(&provider_id, "trusted_window:core-browser")
        .await?)
}

/// Syncs non-sensitive `Login` metadata from `provider_id` (e.g. 1Password `"Bot Swarm"` vault)
/// into `state.db` policies so Bots and Settings immediately see newly added items.
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_provider_sync(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    provider_id: String,
) -> Result<usize> {
    let label = caller_label(&window);
    ensure_browser_settings_caller(&label)?;
    let provider = state
        .browser_secret_providers
        .as_ref()
        .and_then(|reg| reg.get(&provider_id))
        .ok_or_else(|| {
            DesktopError::NotFound(format!("secret provider `{provider_id}` is not connected"))
        })?;
    let items = provider
        .list_items()
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    let existing = state.db.browser().list_secret_policies().await?;

    let mut cache_rows = Vec::with_capacity(items.len());
    for item in &items {
        if let Ok(json) = serde_json::to_string(item) {
            cache_rows.push((item.external_item_id.clone(), json));
        }
        let existing_policy = existing.iter().find(|p| {
            p.provider_id == item.provider_id && p.external_item_id == item.external_item_id
        });
        let secret_id = existing_policy
            .map(|p| p.secret_id.clone())
            .unwrap_or_else(|| format!("bsec_{}", ulid::Ulid::new().to_string().to_lowercase()));
        let policy = BrowserSecretPolicyRecord {
            secret_id,
            provider_id: item.provider_id.clone(),
            external_item_id: item.external_item_id.clone(),
            kind: item.kind.as_str().to_owned(),
            label: item.label.clone(),
            allowed_origins: item.allowed_origins.clone(),
            username_hint: item.username_hint.clone(),
            has_totp: item.has_totp,
            scope: existing_policy
                .map(|p| p.scope.clone())
                .unwrap_or_else(|| "global".to_owned()),
            bot_id: existing_policy.and_then(|p| p.bot_id.clone()),
            project_id: existing_policy.and_then(|p| p.project_id.clone()),
            bot_access: existing_policy
                .map(|p| p.bot_access.clone())
                .unwrap_or_else(|| BOT_ACCESS_USE_ONLY.to_owned()),
            require_per_use_approval: existing_policy.is_some_and(|p| p.require_per_use_approval),
            expires_at_ms: item.expires_at_ms,
            last_used_at_ms: existing_policy.and_then(|p| p.last_used_at_ms),
            last_used_by_bot: existing_policy.and_then(|p| p.last_used_by_bot.clone()),
            created_at_ms: 0,
            updated_at_ms: 0,
        };
        state
            .db
            .browser()
            .upsert_secret_policy(policy, "trusted_window:core-browser")
            .await?;
    }
    state
        .db
        .browser()
        .replace_provider_cache(&provider_id, cache_rows)
        .await?;
    let keep_ids: Vec<String> = items.iter().map(|i| i.external_item_id.clone()).collect();
    let _ = state
        .db
        .browser()
        .prune_provider_policies(&provider_id, &keep_ids)
        .await?;
    Ok(items.len())
}

#[allow(clippy::too_many_arguments)]
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_secret_upsert(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    secret_id: Option<String>,
    provider_id: String,
    label: String,
    allowed_origins: Vec<String>,
    username: String,
    password: Option<String>,
    totp_secret: Option<String>,
    notes: Option<String>,
    scope: String,
    bot_id: Option<String>,
    project_id: Option<String>,
    bot_access: String,
    require_per_use_approval: bool,
) -> Result<BrowserSecretPolicyRecord> {
    let caller = caller_label(&window);
    ensure_browser_settings_caller(&caller)?;
    if !matches!(
        bot_access.as_str(),
        BOT_ACCESS_USE_ONLY | BOT_ACCESS_USE_AND_SAVE | BOT_ACCESS_DENIED
    ) {
        return Err(DesktopError::InvalidArgument(format!(
            "invalid bot_access `{bot_access}`"
        )));
    }
    if !matches!(scope.as_str(), "global" | "bot" | "project") {
        return Err(DesktopError::InvalidArgument(format!(
            "invalid secret scope `{scope}` (expected global, bot, or project)"
        )));
    }
    let clean_bot_id = bot_id.filter(|s| !s.trim().is_empty());
    let clean_project_id = project_id.filter(|s| !s.trim().is_empty());
    if scope == "bot" && clean_bot_id.is_none() {
        return Err(DesktopError::InvalidArgument(
            "scope `bot` requires selecting a Bot".to_owned(),
        ));
    }
    if scope == "project" && clean_project_id.is_none() {
        return Err(DesktopError::InvalidArgument(
            "scope `project` requires selecting a Project".to_owned(),
        ));
    }
    let mut normalized_origins = Vec::with_capacity(allowed_origins.len());
    for raw in &allowed_origins {
        let norm = normalize_origin_pattern(raw)
            .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
        if !normalized_origins.contains(&norm) {
            normalized_origins.push(norm);
        }
    }
    if normalized_origins.is_empty() {
        return Err(DesktopError::InvalidArgument(
            "at least one allowed origin is required".to_owned(),
        ));
    }
    let provider = state
        .browser_secret_providers
        .as_ref()
        .and_then(|reg| reg.get(&provider_id))
        .ok_or_else(|| {
            DesktopError::NotFound(format!("secret provider `{provider_id}` is not connected"))
        })?;

    let existing = match &secret_id {
        Some(id) => state.db.browser().get_secret_policy(id).await?,
        None => None,
    };
    if let Some(ex) = &existing {
        if ex.provider_id != provider_id {
            return Err(DesktopError::InvalidArgument(format!(
                "cannot move existing secret `{}` from provider `{}` to `{provider_id}`",
                ex.secret_id, ex.provider_id
            )));
        }
    }

    let (external_item_id, norm_origins, has_totp, username_hint) =
        if let Some(pw) = password.filter(|s| !s.is_empty()) {
            let meta = provider
                .upsert_item(BrowserSecretDraft {
                    external_item_id: existing.as_ref().map(|e| e.external_item_id.clone()),
                    label: label.clone(),
                    allowed_origins: normalized_origins.clone(),
                    payload: Zeroizing::new(BrowserSecretPayload::Login {
                        username: username.clone(),
                        password: pw,
                        totp_secret: totp_secret.filter(|s| !s.trim().is_empty()),
                        notes: notes.filter(|s| !s.trim().is_empty()),
                    }),
                })
                .await
                .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
            (
                meta.external_item_id,
                meta.allowed_origins,
                meta.has_totp,
                meta.username_hint,
            )
        } else if let Some(ex) = &existing {
            (
                ex.external_item_id.clone(),
                normalized_origins,
                ex.has_totp,
                if username.is_empty() {
                    ex.username_hint.clone()
                } else {
                    Some(username)
                },
            )
        } else {
            return Err(DesktopError::InvalidArgument(
                "a new login secret requires a password".to_owned(),
            ));
        };

    let final_id = secret_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("bsec_{}", ulid::Ulid::new().to_string().to_lowercase()));
    let saved = state
        .db
        .browser()
        .upsert_secret_policy(
            BrowserSecretPolicyRecord {
                secret_id: final_id,
                provider_id,
                external_item_id,
                kind: existing
                    .map(|e| e.kind)
                    .unwrap_or_else(|| BrowserSecretKind::Login.as_str().to_owned()),
                label,
                allowed_origins: norm_origins,
                username_hint,
                has_totp,
                scope: scope.clone(),
                bot_id: (scope == "bot").then_some(clean_bot_id).flatten(),
                project_id: (scope == "project").then_some(clean_project_id).flatten(),
                bot_access,
                require_per_use_approval,
                expires_at_ms: None,
                last_used_at_ms: None,
                last_used_by_bot: None,
                created_at_ms: 0,
                updated_at_ms: 0,
            },
            "trusted_window:core-browser",
        )
        .await?;
    Ok(saved)
}

/// Touch ID-gated reveal of a stored Login secret inside Settings -> Browser & Secrets.
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_secret_reveal(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    secret_id: String,
) -> Result<RevealedBrowserSecret> {
    let caller = caller_label(&window);
    ensure_browser_settings_caller(&caller)?;
    let policy = state
        .db
        .browser()
        .get_secret_policy(&secret_id)
        .await?
        .ok_or_else(|| DesktopError::NotFound(format!("browser secret `{secret_id}` not found")))?;

    // Require biometric confirmation (Touch ID on macOS) off the async worker thread before
    // reading any plaintext secret.
    let verifier = Arc::clone(&state.biometric_verifier);
    let reason = format!("Reveal browser secret `{}`", policy.label);
    let outcome = tokio::task::spawn_blocking(move || verifier.verify_approval(&reason))
        .await
        .map_err(|e| DesktopError::BiometricRejected(format!("biometric task failed: {e}")))??;
    match outcome {
        BiometricOutcome::Authenticated => {}
        BiometricOutcome::Failed(msg) | BiometricOutcome::Unavailable(msg) => {
            return Err(DesktopError::BiometricRejected(msg));
        }
    }

    let provider = state
        .browser_secret_providers
        .as_ref()
        .and_then(|reg| reg.get(&policy.provider_id))
        .ok_or_else(|| {
            DesktopError::NotFound(format!(
                "secret provider `{}` is not connected",
                policy.provider_id
            ))
        })?;
    let payload = provider
        .fetch_payload(&policy.external_item_id)
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;

    match &*payload {
        BrowserSecretPayload::Login {
            username,
            password,
            totp_secret,
            notes,
        } => {
            let totp_code = totp_secret
                .as_deref()
                .and_then(|s| generate_totp_code(s, None).ok())
                .map(|c| c.to_string());
            Ok(RevealedBrowserSecret {
                secret_id,
                username: Some(username.clone()),
                password: Some(password.clone()),
                totp_code,
                notes: notes.clone(),
            })
        }
        BrowserSecretPayload::SessionBundle { origins, .. } => Ok(RevealedBrowserSecret {
            secret_id,
            username: None,
            password: None,
            totp_code: None,
            notes: Some(format!(
                "Encrypted browser session stored in Bot Swarm Vault for: {}",
                origins.join(", ")
            )),
        }),
        BrowserSecretPayload::WebToken {
            header_name, value, ..
        } => Ok(RevealedBrowserSecret {
            secret_id,
            username: Some(header_name.clone()),
            password: Some(value.clone()),
            totp_code: None,
            notes: None,
        }),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_secret_delete(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    secret_id: String,
    delete_from_provider: Option<bool>,
) -> Result<bool> {
    let caller = caller_label(&window);
    ensure_browser_settings_caller(&caller)?;
    if let Some(policy) = state.db.browser().get_secret_policy(&secret_id).await? {
        let should_delete_remote =
            delete_from_provider.unwrap_or(policy.provider_id == BUILTIN_BROWSER_PROVIDER_ID);
        if should_delete_remote {
            if let Some(provider) = state
                .browser_secret_providers
                .as_ref()
                .and_then(|reg| reg.get(&policy.provider_id))
            {
                let _ = provider.delete_item(&policy.external_item_id).await;
            }
        }
    }
    Ok(state
        .db
        .browser()
        .delete_secret_policy(&secret_id, "trusted_window:core-browser")
        .await?)
}

// =========================================================================================
// Approval Panel (`main-skin` only): list, open takeover window, or cancel
// =========================================================================================

pub async fn browser_takeovers_pending_impl(
    state: &DesktopHostState,
    window_label: &str,
) -> Result<Vec<BrowserTakeoverView>> {
    ensure_approval_caller(window_label)?;
    let rows = state.db.browser().list_pending_takeovers().await?;
    Ok(rows.into_iter().map(BrowserTakeoverView::from).collect())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_takeovers_pending(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
) -> Result<Vec<BrowserTakeoverView>> {
    browser_takeovers_pending_impl(&state, window.label()).await
}

/// User clicked "Take Control" in `<ApprovalPanel>`: activates the takeover and expands the
/// in-window browser popup inside `main-skin` (never opens a separate OS window).
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_takeover_open(
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    request_id: String,
) -> Result<BrowserTakeoverView> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;

    // Prevent mid-keystroke context swap: refuse opening a different takeover while one is active.
    if let Some(current) = tracker.active() {
        if current != request_id {
            return Err(DesktopError::InvalidArgument(format!(
                "another browser takeover (`{current}`) is currently active; hand it back or cancel it first"
            )));
        }
        let pending = state.db.browser().list_pending_takeovers().await?;
        let view = pending
            .into_iter()
            .find(|r| r.request_id == request_id)
            .map(BrowserTakeoverView::from)
            .ok_or_else(|| DesktopError::NotFound(format!("takeover `{request_id}` not found")))?;
        let _ = app.emit_to(
            EventTarget::webview_window(MAIN_SKIN_WINDOW_LABEL),
            EVENT_BROWSER_LIVE_EXPAND,
            &BrowserLiveExpandEvent {
                tab_id: view.tab_id.clone(),
                request_id: Some(request_id),
            },
        );
        return Ok(view);
    }

    let tab_id = browser
        .start_takeover(&request_id, "user")
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    tracker.set_active(Some(request_id.clone()));

    let _ = app.emit_to(
        EventTarget::webview_window(MAIN_SKIN_WINDOW_LABEL),
        EVENT_BROWSER_LIVE_EXPAND,
        &BrowserLiveExpandEvent {
            tab_id,
            request_id: Some(request_id.clone()),
        },
    );

    let pending = state.db.browser().list_pending_takeovers().await?;
    pending
        .into_iter()
        .find(|r| r.request_id == request_id)
        .map(BrowserTakeoverView::from)
        .ok_or_else(|| DesktopError::NotFound(format!("takeover `{request_id}` not found")))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_takeover_cancel(
    app: AppHandle,
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    request_id: String,
) -> Result<TakeoverResolution> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    let res = browser
        .finish_takeover(
            &request_id,
            true,
            Some("Cancelled by user".to_owned()),
            "user",
        )
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    if tracker.active().as_deref() == Some(request_id.as_str()) {
        tracker.set_active(None);
        let _ = app.emit_to(
            EventTarget::webview_window(TRUSTED_WINDOW_BROWSER_TAKEOVER),
            EVENT_TAKEOVER_ACTIVE,
            Option::<String>::None,
        );
        if let Some(win) = app.get_webview_window(TRUSTED_WINDOW_BROWSER_TAKEOVER) {
            let _ = win.hide();
        }
    }
    Ok(res)
}

// =========================================================================================
// In-Window Live Browser Stream & Interactive Control (`main-skin` only)
// =========================================================================================

/// Returns the current live browser tabs and an initial JPEG frame for `main-skin`.
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_live_state(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
) -> Result<BrowserLiveSnapshot> {
    ensure_approval_caller(window.label())?;
    let Some(browser) = state.browser.as_ref() else {
        return Ok(BrowserLiveSnapshot {
            tabs: Vec::new(),
            active_tab_id: None,
            initial_frame: None,
        });
    };
    let live = browser.live_state().await;
    let initial_frame = match &live.active_tab_id {
        Some(tab_id) => browser.current_live_frame(tab_id).await.ok(),
        None => None,
    };
    Ok(BrowserLiveSnapshot {
        tabs: live.tabs,
        active_tab_id: live.active_tab_id,
        initial_frame,
    })
}

/// Gives the user interactive control of `tab_id` inside the main window popup.
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_live_take_control(
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    tab_id: String,
) -> Result<BrowserLiveTab> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    let tab = browser
        .take_control(&tab_id, "user")
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    if let Some(req_id) = &tab.takeover_request_id {
        tracker.set_active(Some(req_id.clone()));
    }
    Ok(tab)
}

/// Releases user control of `tab_id` back to the Bot.
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_live_release_control(
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    tab_id: String,
    cancelled: Option<bool>,
    user_note: Option<String>,
) -> Result<BrowserLiveState> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    let before = browser.live_state().await;
    let req_on_tab = before
        .tabs
        .iter()
        .find(|t| t.tab_id == tab_id)
        .and_then(|t| t.takeover_request_id.clone());
    let live = browser
        .release_control(
            &tab_id,
            cancelled.unwrap_or(false),
            user_note.filter(|s| !s.trim().is_empty()),
            "user",
        )
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    if req_on_tab.is_some() && tracker.active() == req_on_tab {
        tracker.set_active(None);
    }
    Ok(live)
}

/// Forwards mouse, wheel, keyboard, paste, or navigation input into a user-controlled tab.
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_live_input(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    tab_id: String,
    input: TakeoverInput,
) -> Result<()> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    browser
        .send_tab_input(&tab_id, input)
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))
}

/// Wakes a suspended browser tab (user clicked the grayed-out minimized browser icon).
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_live_resume(
    state: State<'_, DesktopHostState>,
    window: WebviewWindow,
    tab_id: String,
) -> Result<BrowserLiveState> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    browser
        .resume_tab(&tab_id)
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))
}

/// Stops one running browser profile (or all running browsers when `profile_id` is omitted).
#[tauri::command(rename_all = "snake_case")]
pub async fn browser_live_stop(
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    profile_id: Option<String>,
) -> Result<BrowserLiveState> {
    ensure_approval_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    let live = browser
        .stop_browser(profile_id.as_deref())
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    if let Some(active_req) = tracker.active() {
        let still_present = live
            .tabs
            .iter()
            .any(|t| t.takeover_request_id.as_deref() == Some(active_req.as_str()));
        if !still_present {
            tracker.set_active(None);
        }
    }
    Ok(live)
}

// =========================================================================================
// Core Trusted Takeover Window (`core-browser-takeover` only)
// =========================================================================================

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_takeover_state(
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
) -> Result<TakeoverWindowState> {
    ensure_takeover_window_caller(window.label())?;
    let active_id = tracker.active();
    let pending = state.db.browser().list_pending_takeovers().await?;
    let active = active_id
        .and_then(|id| pending.into_iter().find(|r| r.request_id == id))
        .map(BrowserTakeoverView::from);
    let matching_secrets = if let Some(act) = &active {
        let all_secrets = state.db.browser().list_secret_policies().await?;
        all_secrets
            .into_iter()
            .filter(|s| {
                s.kind == BrowserSecretKind::Login.as_str()
                    && !act.url.is_empty()
                    && origin_matches_url(&s.allowed_origins, &act.url)
            })
            .collect()
    } else {
        Vec::new()
    };
    let initial_frame = match (&active, &state.browser) {
        (Some(act), Some(browser)) => browser.current_takeover_frame(&act.request_id).await.ok(),
        _ => None,
    };
    Ok(TakeoverWindowState {
        active,
        matching_secrets,
        initial_frame,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_takeover_input(
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    request_id: String,
    input: TakeoverInput,
) -> Result<()> {
    ensure_takeover_window_caller(window.label())?;
    if tracker.active().as_deref() != Some(request_id.as_str()) {
        return Err(DesktopError::InvalidArgument(format!(
            "takeover `{request_id}` is not the active takeover in this window"
        )));
    }
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    browser
        .send_takeover_input(&request_id, input)
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn browser_takeover_finish(
    state: State<'_, DesktopHostState>,
    tracker: State<'_, TakeoverWindowTracker>,
    window: WebviewWindow,
    request_id: String,
    cancelled: bool,
    user_note: Option<String>,
) -> Result<TakeoverResolution> {
    ensure_takeover_window_caller(window.label())?;
    let browser = state
        .browser
        .as_ref()
        .ok_or_else(|| DesktopError::InvalidArgument("browser manager unavailable".to_owned()))?;
    let res = browser
        .finish_takeover(
            &request_id,
            cancelled,
            user_note.filter(|s| !s.trim().is_empty()),
            "trusted_window:core-browser-takeover",
        )
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    tracker.set_active(None);
    let _ = window.hide();
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_guards_reject_untrusted_windows() {
        assert!(ensure_browser_settings_caller(TRUSTED_WINDOW_BROWSER).is_ok());
        assert!(ensure_browser_settings_caller("main-skin").is_err());
        assert!(ensure_browser_settings_caller(TRUSTED_WINDOW_BROWSER_TAKEOVER).is_err());

        assert!(ensure_takeover_window_caller(TRUSTED_WINDOW_BROWSER_TAKEOVER).is_ok());
        assert!(ensure_takeover_window_caller("main-skin").is_err());
        assert!(ensure_takeover_window_caller(TRUSTED_WINDOW_BROWSER).is_err());
    }
}
