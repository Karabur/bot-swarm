//! Core-trusted IPC commands for Settings → Telegram (`core-telegram`).
//!
//! Only the compiled-in Telegram page of the Core-owned Settings window may call these commands.
//! Bot tokens are stored encrypted in the Vault and never returned to any webview.

use std::process::{Command, Stdio};

use bs_proto::{BotId, ProjectId};
use bs_runtime::{TelegramSettingsView, TelegramSetupLink, UpsertTelegramUserInput};
use serde::{Deserialize, Serialize};
use tauri::{State, WebviewWindow};
use zeroize::Zeroizing;

use crate::error::{DesktopError, Result};
use crate::state::DesktopHostState;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_TELEGRAM};

const ACTOR: &str = "user";

fn ensure_telegram_settings_caller(label: &str) -> Result<()> {
    if label == TRUSTED_WINDOW_TELEGRAM {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: label.to_owned(),
        })
    }
}

fn open_telegram_url_in_os(raw: &str) -> Result<()> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| DesktopError::InvalidArgument(format!("invalid Telegram URL: {e}")))?;
    let host_ok = matches!(
        parsed.host_str(),
        Some("t.me" | "telegram.me" | "web.telegram.org")
    );
    if parsed.scheme() != "https" || !host_ok {
        return Err(DesktopError::InvalidArgument(
            "Only https://t.me/... links may be opened from Telegram Settings".to_owned(),
        ));
    }
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(parsed.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramBotConnectPayload {
    pub bot_id: String,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramProjectLinkPayload {
    pub project_id: String,
    pub telegram_chat_id: i64,
    #[serde(default)]
    pub chat_title: Option<String>,
    #[serde(default)]
    pub chat_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramProjectOptionsPayload {
    pub project_id: String,
    pub enabled: bool,
    pub relay_local_user_messages: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramStartGroupLinkPayload {
    pub project_id: String,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub open_in_telegram: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramStartUserPairPayload {
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub open_in_telegram: bool,
}

// ============================================================================
// Implementations (callable directly in headless tests)
// ============================================================================

pub async fn telegram_settings_view_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_set_enabled_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    enabled: bool,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    state
        .telegram
        .set_global_enabled(enabled, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_bot_connect_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: TelegramBotConnectPayload,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let bot_id: BotId = payload.bot_id.parse()?;
    state
        .telegram
        .connect_bot(&bot_id, Zeroizing::new(payload.token), ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_bot_disconnect_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    bot_id: String,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let bot_id: BotId = bot_id.parse()?;
    state
        .telegram
        .disconnect_bot(&bot_id, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_bot_set_enabled_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    bot_id: String,
    enabled: bool,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let bot_id: BotId = bot_id.parse()?;
    state
        .telegram
        .set_bot_enabled(&bot_id, enabled, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_project_link_group_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: TelegramProjectLinkPayload,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let project_id: ProjectId = payload.project_id.parse()?;
    state
        .telegram
        .link_project_group(
            &project_id,
            payload.telegram_chat_id,
            payload.chat_title,
            payload.chat_type,
            ACTOR,
        )
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_project_unlink_group_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    project_id: String,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let project_id: ProjectId = project_id.parse()?;
    state
        .telegram
        .unlink_project_group(&project_id, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_project_set_options_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: TelegramProjectOptionsPayload,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let project_id: ProjectId = payload.project_id.parse()?;
    state
        .telegram
        .set_project_group_options(
            &project_id,
            payload.enabled,
            payload.relay_local_user_messages,
            ACTOR,
        )
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_start_group_link_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: TelegramStartGroupLinkPayload,
) -> Result<TelegramSetupLink> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let project_id: ProjectId = payload.project_id.parse()?;
    let bot_id = payload
        .bot_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::parse::<BotId>)
        .transpose()?;
    let link = state
        .telegram
        .create_project_group_link(&project_id, bot_id.as_ref())
        .await
        .map_err(DesktopError::InvalidArgument)?;
    if payload.open_in_telegram {
        let _ = open_telegram_url_in_os(&link.url);
    }
    Ok(link)
}

pub async fn telegram_start_user_pair_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    payload: TelegramStartUserPairPayload,
) -> Result<TelegramSetupLink> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let bot_id = payload
        .bot_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::parse::<BotId>)
        .transpose()?;
    let link = state
        .telegram
        .create_user_pair_link(bot_id.as_ref(), payload.note)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    if payload.open_in_telegram {
        let _ = open_telegram_url_in_os(&link.url);
    }
    Ok(link)
}

pub async fn telegram_open_url_impl(caller_window_label: &str, url: String) -> Result<()> {
    ensure_telegram_settings_caller(caller_window_label)?;
    open_telegram_url_in_os(&url)
}

pub async fn telegram_export_project_invite_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    project_id: String,
) -> Result<String> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let project_id: ProjectId = project_id.parse()?;
    state
        .telegram
        .export_project_invite_link(&project_id)
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_user_upsert_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    input: UpsertTelegramUserInput,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    state
        .telegram
        .upsert_user(input, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_user_delete_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    telegram_user_id: i64,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    state
        .telegram
        .delete_user(telegram_user_id, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_user_set_project_access_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    telegram_user_id: i64,
    project_id: String,
    allowed: bool,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let project_id: ProjectId = project_id.parse()?;
    state
        .telegram
        .set_user_project_access(telegram_user_id, &project_id, allowed, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_user_set_bot_access_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    telegram_user_id: i64,
    bot_id: String,
    allowed: bool,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    let bot_id: BotId = bot_id.parse()?;
    state
        .telegram
        .set_user_bot_access(telegram_user_id, &bot_id, allowed, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

pub async fn telegram_approve_seen_user_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    telegram_user_id: i64,
    grant_all_projects: bool,
    grant_all_bots: bool,
) -> Result<TelegramSettingsView> {
    ensure_telegram_settings_caller(caller_window_label)?;
    state
        .telegram
        .approve_seen_user(telegram_user_id, grant_all_projects, grant_all_bots, ACTOR)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    state
        .telegram
        .view()
        .await
        .map_err(DesktopError::InvalidArgument)
}

// ============================================================================
// Tauri IPC commands
// ============================================================================

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_settings_view(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<TelegramSettingsView> {
    telegram_settings_view_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_set_enabled(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    enabled: bool,
) -> Result<TelegramSettingsView> {
    telegram_set_enabled_impl(state.inner(), &caller_label(&window), enabled).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_bot_connect(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: TelegramBotConnectPayload,
) -> Result<TelegramSettingsView> {
    telegram_bot_connect_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_bot_disconnect(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
) -> Result<TelegramSettingsView> {
    telegram_bot_disconnect_impl(state.inner(), &caller_label(&window), bot_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_bot_set_enabled(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
    enabled: bool,
) -> Result<TelegramSettingsView> {
    telegram_bot_set_enabled_impl(state.inner(), &caller_label(&window), bot_id, enabled).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_project_link_group(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: TelegramProjectLinkPayload,
) -> Result<TelegramSettingsView> {
    telegram_project_link_group_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_project_unlink_group(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
) -> Result<TelegramSettingsView> {
    telegram_project_unlink_group_impl(state.inner(), &caller_label(&window), project_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_project_set_options(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: TelegramProjectOptionsPayload,
) -> Result<TelegramSettingsView> {
    telegram_project_set_options_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_start_group_link(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: TelegramStartGroupLinkPayload,
) -> Result<TelegramSetupLink> {
    telegram_start_group_link_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_start_user_pair(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    payload: TelegramStartUserPairPayload,
) -> Result<TelegramSetupLink> {
    telegram_start_user_pair_impl(state.inner(), &caller_label(&window), payload).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_open_url(window: WebviewWindow, url: String) -> Result<()> {
    telegram_open_url_impl(&caller_label(&window), url).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_export_project_invite(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
) -> Result<String> {
    telegram_export_project_invite_impl(state.inner(), &caller_label(&window), project_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_user_upsert(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    input: UpsertTelegramUserInput,
) -> Result<TelegramSettingsView> {
    telegram_user_upsert_impl(state.inner(), &caller_label(&window), input).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_user_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    telegram_user_id: i64,
) -> Result<TelegramSettingsView> {
    telegram_user_delete_impl(state.inner(), &caller_label(&window), telegram_user_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_user_set_project_access(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    telegram_user_id: i64,
    project_id: String,
    allowed: bool,
) -> Result<TelegramSettingsView> {
    telegram_user_set_project_access_impl(
        state.inner(),
        &caller_label(&window),
        telegram_user_id,
        project_id,
        allowed,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_user_set_bot_access(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    telegram_user_id: i64,
    bot_id: String,
    allowed: bool,
) -> Result<TelegramSettingsView> {
    telegram_user_set_bot_access_impl(
        state.inner(),
        &caller_label(&window),
        telegram_user_id,
        bot_id,
        allowed,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn telegram_approve_seen_user(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    telegram_user_id: i64,
    grant_all_projects: bool,
    grant_all_bots: bool,
) -> Result<TelegramSettingsView> {
    telegram_approve_seen_user_impl(
        state.inner(),
        &caller_label(&window),
        telegram_user_id,
        grant_all_projects,
        grant_all_bots,
    )
    .await
}
