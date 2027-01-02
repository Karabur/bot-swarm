//! Telegram adapter runtime service: per-bot long polling, inbound access-controlled
//! routing (group chats + direct messages), one-click setup tokens, and outbound group chat
//! mirroring using each Bot's own Telegram account.

use crate::telegram::api::{TelegramApiClient, TgMessage, TgUpdate, TgUser};
use crate::telegram::formatting::{
    convert_telegram_text_to_markdown, escape_telegram_html, extract_markdown_images,
    markdown_to_telegram_html, rewrite_mentions_for_telegram, split_telegram_chunks,
    TELEGRAM_MAX_CAPTION_CHARS, TELEGRAM_MAX_MESSAGE_CHARS,
};
use bs_core::{
    project_from_channel_id, project_workspace_channel_id, slug_from_bot_id, GroupChatPost,
    GroupChatRouter, PostOptions, SenderKind, SessionScheduler,
};
use bs_proto::{
    attachment_extension, new_attachment_id, sniff_image_mime, BotId, ChatAttachment, ProjectId,
    SessionKind, SessionState, TriggerProvenance, MAX_CHAT_ATTACHMENT_BYTES,
};
use bs_storage::{
    AppPaths, GroupMessageRecord, NewAuditLog, StorageDb, TelegramBotAccountRecord,
    TelegramKnownChatRecord, TelegramMessageLinkRecord, TelegramProjectChatRecord,
    TelegramSeenUserRecord, TelegramSetupTokenRecord, TelegramUserRecord, TelegramUserWithAccess,
    GROUP_MESSAGE_SOURCE_TELEGRAM, TELEGRAM_MSG_INBOUND, TELEGRAM_MSG_OUTBOUND,
    TELEGRAM_TOKEN_LINK_PROJECT_GROUP, TELEGRAM_TOKEN_PAIR_USER,
};
use bs_vault::SecretStore;
use chrono::Utc;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zeroize::Zeroizing;

/// `sandbox_settings` key for global Telegram adapter settings.
pub const TELEGRAM_SETTINGS_KEY: &str = "telegram_adapter";
/// Audit action for Telegram adapter configuration changes.
pub const AUDIT_TELEGRAM: &str = "telegram.settings";
/// Prefix for Bot Swarm's Vault keys storing Telegram bot tokens (unreachable by Bot secrets).
pub const TELEGRAM_BOT_SECRET_PREFIX: &str = "integration.telegram.bot.";

const POLL_TIMEOUT_SECS: u32 = 25;
const POLL_BACKOFF_START: Duration = Duration::from_secs(3);
const POLL_BACKOFF_MAX: Duration = Duration::from_secs(60);
const SETUP_TOKEN_TTL_MS: i64 = 15 * 60 * 1000;

/// Vault secret name for a Bot's Telegram bot token.
pub fn telegram_bot_secret_name(bot_id: &BotId) -> String {
    format!("{TELEGRAM_BOT_SECRET_PREFIX}{}", bot_id.as_str())
}

/// Global Telegram adapter settings stored in `sandbox_settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramAdapterSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for TelegramAdapterSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Live per-bot polling status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramBotLiveStatus {
    /// `"off"`, `"connecting"`, `"connected"`, `"error"`.
    pub state: String,
    pub detail: Option<String>,
}

/// Combined per-bot view for the Settings UI (never contains a bot token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramBotAccountView {
    pub account: TelegramBotAccountRecord,
    pub token_stored: bool,
    pub live_status: TelegramBotLiveStatus,
}

/// One-click deep link returned for pairing a Telegram user or linking/creating a project group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramSetupLink {
    pub url: String,
    pub token: String,
    pub bot_id: BotId,
    pub bot_username: String,
    pub expires_at_ms: i64,
}

/// Full Settings → Telegram view (never contains any secret tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramSettingsView {
    pub settings: TelegramAdapterSettings,
    pub bot_accounts: Vec<TelegramBotAccountView>,
    pub project_chats: Vec<TelegramProjectChatRecord>,
    pub known_chats: Vec<TelegramKnownChatRecord>,
    pub users: Vec<TelegramUserWithAccess>,
    pub seen_users: Vec<TelegramSeenUserRecord>,
    pub bots: Vec<(String, String)>,
    pub projects: Vec<(String, String)>,
}

/// Input for adding or updating a human Telegram user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertTelegramUserInput {
    pub telegram_user_id: i64,
    #[serde(default)]
    pub username: Option<String>,
    pub display_name: String,
    #[serde(default = "default_true")]
    pub allowed: bool,
    #[serde(default = "default_true")]
    pub allow_direct_messages: bool,
    #[serde(default = "default_true")]
    pub allow_group_chats: bool,
}

struct RunningState {
    pollers: HashMap<BotId, JoinHandle<()>>,
    mirror_task: Option<JoinHandle<()>>,
}

/// Runs per-bot Telegram long pollers and mirrors Bot Swarm Project group chats to Telegram.
pub struct TelegramService {
    db: StorageDb,
    paths: AppPaths,
    store: Arc<dyn SecretStore>,
    group_chat: Arc<GroupChatRouter>,
    scheduler: Arc<SessionScheduler>,
    api: TelegramApiClient,
    running: tokio::sync::Mutex<RunningState>,
    live_statuses: Arc<Mutex<HashMap<BotId, TelegramBotLiveStatus>>>,
}

impl std::fmt::Debug for TelegramService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramService")
            .field("api_base", &self.api.api_base())
            .finish_non_exhaustive()
    }
}

impl Drop for TelegramService {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.running.try_lock() {
            for (_, task) in guard.pollers.drain() {
                task.abort();
            }
            if let Some(mirror) = guard.mirror_task.take() {
                mirror.abort();
            }
        }
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("secret store task failed: {e}"))?
}

impl TelegramService {
    pub fn new(
        db: StorageDb,
        paths: AppPaths,
        store: Arc<dyn SecretStore>,
        group_chat: Arc<GroupChatRouter>,
        scheduler: Arc<SessionScheduler>,
    ) -> Arc<Self> {
        Self::with_api_client(
            db,
            paths,
            store,
            group_chat,
            scheduler,
            TelegramApiClient::default(),
        )
    }

    pub fn with_api_client(
        db: StorageDb,
        paths: AppPaths,
        store: Arc<dyn SecretStore>,
        group_chat: Arc<GroupChatRouter>,
        scheduler: Arc<SessionScheduler>,
        api: TelegramApiClient,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            paths,
            store,
            group_chat,
            scheduler,
            api,
            running: tokio::sync::Mutex::new(RunningState {
                pollers: HashMap::new(),
                mirror_task: None,
            }),
            live_statuses: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub async fn load_settings(&self) -> TelegramAdapterSettings {
        match self.db.sandbox_policy().setting(TELEGRAM_SETTINGS_KEY).await {
            Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_default(),
            _ => TelegramAdapterSettings::default(),
        }
    }

    pub async fn set_global_enabled(
        self: &Arc<Self>,
        enabled: bool,
        actor: &str,
    ) -> Result<TelegramAdapterSettings, String> {
        let settings = TelegramAdapterSettings { enabled };
        let json = serde_json::to_string(&settings).map_err(|e| e.to_string())?;
        self.db
            .sandbox_policy()
            .set_setting(TELEGRAM_SETTINGS_KEY, &json)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            TELEGRAM_SETTINGS_KEY,
            serde_json::json!({ "enabled": enabled }),
        )
        .await;
        self.apply().await;
        Ok(settings)
    }

    fn set_bot_status(&self, bot_id: &BotId, state: &str, detail: Option<String>) {
        let mut guard = self
            .live_statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.insert(
            bot_id.clone(),
            TelegramBotLiveStatus {
                state: state.to_owned(),
                detail,
            },
        );
    }

    fn clear_bot_status(&self, bot_id: &BotId) {
        let mut guard = self
            .live_statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(bot_id);
    }

    async fn read_bot_token(&self, bot_id: &BotId) -> Result<Option<Zeroizing<String>>, String> {
        let store = Arc::clone(&self.store);
        let name = telegram_bot_secret_name(bot_id);
        blocking(move || match store.get_secret(&name) {
            Ok(secret) => Ok(Some(secret)),
            Err(bs_vault::VaultError::SecretNotFound(_)) => Ok(None),
            Err(err) => Err(err.to_string()),
        })
        .await
    }

    async fn audit(&self, actor: &str, target: &str, details: serde_json::Value) {
        let entry = NewAuditLog {
            timestamp_ms: Utc::now().timestamp_millis(),
            actor: actor.to_owned(),
            action_kind: AUDIT_TELEGRAM.to_owned(),
            target: target.to_owned(),
            decision: "applied".to_owned(),
            details,
        };
        if let Err(err) = self.db.audit().insert_audit_log(&entry).await {
            warn!(error = %err, "could not write Telegram audit log");
        }
    }

    /// Starts the outbound group chat mirror task (once) and reconciles per-bot polling tasks.
    pub async fn apply(self: &Arc<Self>) {
        let settings = self.load_settings().await;
        let accounts = self.db.telegram().list_bot_accounts().await.unwrap_or_default();

        let mut running = self.running.lock().await;
        if running.mirror_task.is_none() {
            running.mirror_task = Some(self.spawn_outbound_mirror());
        }

        // Stop all existing pollers and start only enabled ones when adapter is enabled.
        for (bot_id, task) in running.pollers.drain() {
            task.abort();
            self.set_bot_status(&bot_id, "off", None);
        }

        if !settings.enabled {
            for acc in &accounts {
                self.set_bot_status(&acc.bot_id, "off", None);
            }
            return;
        }

        for acc in accounts {
            if !acc.enabled {
                self.set_bot_status(&acc.bot_id, "off", None);
                continue;
            }
            let handle = self.spawn_bot_poller(acc.bot_id.clone());
            running.pollers.insert(acc.bot_id, handle);
        }
    }

    /// Stops all pollers and the outbound mirror task.
    pub async fn shutdown(&self) {
        let mut running = self.running.lock().await;
        for (bot_id, task) in running.pollers.drain() {
            task.abort();
            self.set_bot_status(&bot_id, "off", None);
        }
        if let Some(mirror) = running.mirror_task.take() {
            mirror.abort();
        }
    }

    /// Returns the full Settings → Telegram view without ever exposing bot tokens.
    pub async fn view(&self) -> Result<TelegramSettingsView, String> {
        let settings = self.load_settings().await;
        let accounts = self
            .db
            .telegram()
            .list_bot_accounts()
            .await
            .map_err(|e| e.to_string())?;
        let store = Arc::clone(&self.store);
        let secret_names = blocking(move || store.list_secret_names().map_err(|e| e.to_string()))
            .await
            .unwrap_or_default();

        let statuses = self
            .live_statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();

        let bot_accounts = accounts
            .into_iter()
            .map(|account| {
                let secret_name = telegram_bot_secret_name(&account.bot_id);
                let token_stored = secret_names.iter().any(|n| n == &secret_name);
                let live_status = statuses.get(&account.bot_id).cloned().unwrap_or_else(|| {
                    TelegramBotLiveStatus {
                        state: if settings.enabled && account.enabled {
                            "connecting".to_owned()
                        } else {
                            "off".to_owned()
                        },
                        detail: account.last_error.clone(),
                    }
                });
                TelegramBotAccountView {
                    account,
                    token_stored,
                    live_status,
                }
            })
            .collect();

        let project_chats = self
            .db
            .telegram()
            .list_project_chats()
            .await
            .map_err(|e| e.to_string())?;
        let known_chats = self
            .db
            .telegram()
            .list_known_chats()
            .await
            .map_err(|e| e.to_string())?;
        let users = self
            .db
            .telegram()
            .list_users_with_access()
            .await
            .map_err(|e| e.to_string())?;
        let configured_user_ids: std::collections::HashSet<i64> =
            users.iter().map(|u| u.user.telegram_user_id).collect();
        let seen_users = self
            .db
            .telegram()
            .list_seen_users()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|u| !configured_user_ids.contains(&u.telegram_user_id))
            .collect();

        let bots = self
            .db
            .bots()
            .list_all_bots()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|b| (b.bot_id.as_str().to_owned(), b.manifest.name))
            .collect();
        let projects = self
            .db
            .projects()
            .list_projects()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|p| (p.project_id.as_str().to_owned(), p.name))
            .collect();

        Ok(TelegramSettingsView {
            settings,
            bot_accounts,
            project_chats,
            known_chats,
            users,
            seen_users,
            bots,
            projects,
        })
    }

    // ------------------------------------------------------------------------
    // Bot account management
    // ------------------------------------------------------------------------

    /// Validates a Telegram bot token via `getMe`, stores it encrypted in Vault, saves the
    /// account record, and starts polling immediately.
    pub async fn connect_bot(
        self: &Arc<Self>,
        bot_id: &BotId,
        raw_token: Zeroizing<String>,
        actor: &str,
    ) -> Result<TelegramBotAccountRecord, String> {
        let token = Zeroizing::new(raw_token.trim().to_owned());
        if token.is_empty() || !token.contains(':') {
            return Err(
                "Invalid Telegram bot token. Copy the full token from @BotFather (looks like 123456789:ABC...)."
                    .to_owned(),
            );
        }

        let me = self.api.get_me(&token).await?;
        let username = me
            .username
            .clone()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| "Telegram getMe did not return a bot username".to_owned())?;

        // Refuse reusing the exact same Telegram bot account for two different Bot Swarm Bots.
        let existing_accounts = self
            .db
            .telegram()
            .list_bot_accounts()
            .await
            .map_err(|e| e.to_string())?;
        if let Some(conflict) = existing_accounts
            .iter()
            .find(|a| a.telegram_bot_user_id == me.id && a.bot_id != *bot_id)
        {
            return Err(format!(
                "Telegram account @{username} is already linked to Bot `{}`. Each Bot needs its own Telegram bot token.",
                conflict.bot_id
            ));
        }

        let secret_name = telegram_bot_secret_name(bot_id);
        let store = Arc::clone(&self.store);
        let to_store = Zeroizing::new(token.as_str().to_owned());
        blocking(move || store.put_secret(&secret_name, to_store).map_err(|e| e.to_string()))
            .await?;

        let prev_update_id = existing_accounts
            .iter()
            .find(|a| a.bot_id == *bot_id && a.telegram_bot_user_id == me.id)
            .map(|a| a.last_update_id)
            .unwrap_or(0);

        let record = TelegramBotAccountRecord {
            bot_id: bot_id.clone(),
            telegram_bot_user_id: me.id,
            username: username.clone(),
            display_name: me.display_name(),
            can_join_groups: me.can_join_groups.unwrap_or(true),
            can_read_all_group_messages: me.can_read_all_group_messages.unwrap_or(false),
            enabled: true,
            last_update_id: prev_update_id,
            last_error: None,
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        self.db
            .telegram()
            .upsert_bot_account(&record)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            bot_id.as_str(),
            serde_json::json!({ "action": "connect_bot", "username": username }),
        )
        .await;
        self.apply().await;
        Ok(record)
    }

    pub async fn disconnect_bot(
        self: &Arc<Self>,
        bot_id: &BotId,
        actor: &str,
    ) -> Result<bool, String> {
        let secret_name = telegram_bot_secret_name(bot_id);
        let store = Arc::clone(&self.store);
        blocking(move || match store.delete_secret(&secret_name) {
            Ok(()) | Err(bs_vault::VaultError::SecretNotFound(_)) => Ok(()),
            Err(err) => Err(err.to_string()),
        })
        .await?;
        let removed = self
            .db
            .telegram()
            .delete_bot_account(bot_id)
            .await
            .map_err(|e| e.to_string())?;
        self.clear_bot_status(bot_id);
        self.audit(
            actor,
            bot_id.as_str(),
            serde_json::json!({ "action": "disconnect_bot" }),
        )
        .await;
        self.apply().await;
        Ok(removed)
    }

    pub async fn set_bot_enabled(
        self: &Arc<Self>,
        bot_id: &BotId,
        enabled: bool,
        actor: &str,
    ) -> Result<bool, String> {
        let updated = self
            .db
            .telegram()
            .set_bot_enabled(bot_id, enabled, Utc::now().timestamp_millis())
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            bot_id.as_str(),
            serde_json::json!({ "action": "set_bot_enabled", "enabled": enabled }),
        )
        .await;
        self.apply().await;
        Ok(updated)
    }

    // ------------------------------------------------------------------------
    // Project <-> Telegram group chat linking & one-click setup links
    // ------------------------------------------------------------------------

    pub async fn link_project_group(
        &self,
        project_id: &ProjectId,
        telegram_chat_id: i64,
        chat_title: Option<String>,
        chat_type: Option<String>,
        actor: &str,
    ) -> Result<TelegramProjectChatRecord, String> {
        if telegram_chat_id >= 0 {
            return Err(
                "Telegram group chat IDs are negative numbers (e.g. -1001234567890). Use the one-click group picker or choose a discovered group."
                    .to_owned(),
            );
        }
        let known = self
            .db
            .telegram()
            .list_known_chats()
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|c| c.telegram_chat_id == telegram_chat_id);

        let title = chat_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| known.as_ref().map(|k| k.chat_title.clone()))
            .unwrap_or_else(|| format!("Telegram Group {telegram_chat_id}"));
        let ctype = chat_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| known.as_ref().map(|k| k.chat_type.clone()))
            .unwrap_or_else(|| "supergroup".to_owned());
        let linked_by = known.and_then(|k| k.seen_by_bots.into_iter().next());

        let record = TelegramProjectChatRecord {
            project_id: project_id.clone(),
            telegram_chat_id,
            chat_title: title,
            chat_type: ctype,
            enabled: true,
            relay_local_user_messages: true,
            linked_by_bot_id: linked_by,
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        self.db
            .telegram()
            .upsert_project_chat(&record)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            project_id.as_str(),
            serde_json::json!({
                "action": "link_project_group",
                "telegram_chat_id": telegram_chat_id,
                "chat_title": record.chat_title,
            }),
        )
        .await;
        Ok(record)
    }

    pub async fn unlink_project_group(
        &self,
        project_id: &ProjectId,
        actor: &str,
    ) -> Result<bool, String> {
        let removed = self
            .db
            .telegram()
            .delete_project_chat(project_id)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            project_id.as_str(),
            serde_json::json!({ "action": "unlink_project_group" }),
        )
        .await;
        Ok(removed)
    }

    pub async fn set_project_group_options(
        &self,
        project_id: &ProjectId,
        enabled: bool,
        relay_local_user_messages: bool,
        actor: &str,
    ) -> Result<TelegramProjectChatRecord, String> {
        let mut record = self
            .db
            .telegram()
            .get_project_chat(project_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Project `{project_id}` is not linked to a Telegram group"))?;
        record.enabled = enabled;
        record.relay_local_user_messages = relay_local_user_messages;
        record.updated_at_ms = Utc::now().timestamp_millis();
        self.db
            .telegram()
            .upsert_project_chat(&record)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            project_id.as_str(),
            serde_json::json!({
                "action": "set_project_group_options",
                "enabled": enabled,
                "relay_local_user_messages": relay_local_user_messages,
            }),
        )
        .await;
        Ok(record)
    }

    async fn pick_setup_bot(
        &self,
        preferred_bot_id: Option<&BotId>,
        project_id: Option<&ProjectId>,
    ) -> Result<TelegramBotAccountRecord, String> {
        let accounts = self
            .db
            .telegram()
            .list_bot_accounts()
            .await
            .map_err(|e| e.to_string())?;
        let enabled: Vec<TelegramBotAccountRecord> =
            accounts.into_iter().filter(|a| a.enabled).collect();
        if enabled.is_empty() {
            return Err(
                "Connect at least one Bot to a Telegram bot token first.".to_owned(),
            );
        }
        if let Some(pref) = preferred_bot_id {
            if let Some(found) = enabled.iter().find(|a| &a.bot_id == pref) {
                return Ok(found.clone());
            }
        }
        if let Some(pid) = project_id {
            let proj_bots: Vec<BotId> = self
                .scheduler
                .project_bots(Some(pid))
                .into_iter()
                .map(|b| b.bot_id)
                .collect();
            if let Some(found) = enabled.iter().find(|a| proj_bots.contains(&a.bot_id)) {
                return Ok(found.clone());
            }
        }
        Ok(enabled[0].clone())
    }

    /// Generates a one-click Telegram deep link (`https://t.me/<bot>?startgroup=bs_proj_<token>`)
    /// so the user can pick an existing private group OR create a new group in Telegram and
    /// automatically link it to `project_id`.
    pub async fn create_project_group_link(
        &self,
        project_id: &ProjectId,
        preferred_bot_id: Option<&BotId>,
    ) -> Result<TelegramSetupLink, String> {
        let bot = self
            .pick_setup_bot(preferred_bot_id, Some(project_id))
            .await?;
        let token = format!("bs_proj_{}", random_token_hex(12));
        let now_ms = Utc::now().timestamp_millis();
        let expires_at_ms = now_ms + SETUP_TOKEN_TTL_MS;
        self.db
            .telegram()
            .insert_setup_token(&TelegramSetupTokenRecord {
                token: token.clone(),
                kind: TELEGRAM_TOKEN_LINK_PROJECT_GROUP.to_owned(),
                target_id: Some(project_id.as_str().to_owned()),
                bot_id: bot.bot_id.clone(),
                expires_at_ms,
                used_at_ms: None,
                created_at_ms: now_ms,
            })
            .await
            .map_err(|e| e.to_string())?;
        let url = format!("https://t.me/{}?startgroup={token}", bot.username);
        Ok(TelegramSetupLink {
            url,
            token,
            bot_id: bot.bot_id,
            bot_username: bot.username,
            expires_at_ms,
        })
    }

    /// Generates a one-click Telegram deep link (`https://t.me/<bot>?start=pair_<token>`) that
    /// pairs a human Telegram user when they tap Start.
    pub async fn create_user_pair_link(
        &self,
        preferred_bot_id: Option<&BotId>,
        note: Option<String>,
    ) -> Result<TelegramSetupLink, String> {
        let bot = self.pick_setup_bot(preferred_bot_id, None).await?;
        let token = format!("pair_{}", random_token_hex(12));
        let now_ms = Utc::now().timestamp_millis();
        let expires_at_ms = now_ms + SETUP_TOKEN_TTL_MS;
        self.db
            .telegram()
            .insert_setup_token(&TelegramSetupTokenRecord {
                token: token.clone(),
                kind: TELEGRAM_TOKEN_PAIR_USER.to_owned(),
                target_id: note,
                bot_id: bot.bot_id.clone(),
                expires_at_ms,
                used_at_ms: None,
                created_at_ms: now_ms,
            })
            .await
            .map_err(|e| e.to_string())?;
        let url = format!("https://t.me/{}?start={token}", bot.username);
        Ok(TelegramSetupLink {
            url,
            token,
            bot_id: bot.bot_id,
            bot_username: bot.username,
            expires_at_ms,
        })
    }

    /// Exports an invite link for a linked Project group if one of its linked bots is an admin.
    pub async fn export_project_invite_link(&self, project_id: &ProjectId) -> Result<String, String> {
        let chat = self
            .db
            .telegram()
            .get_project_chat(project_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Project `{project_id}` is not linked to a Telegram group"))?;
        let bot = self
            .pick_setup_bot(chat.linked_by_bot_id.as_ref(), Some(project_id))
            .await?;
        let token = self
            .read_bot_token(&bot.bot_id)
            .await?
            .ok_or_else(|| format!("No Telegram token stored for Bot `{}`", bot.bot_id))?;
        self.api
            .export_chat_invite_link(&token, chat.telegram_chat_id)
            .await
    }

    // ------------------------------------------------------------------------
    // Human Telegram user & Yes/No access management
    // ------------------------------------------------------------------------

    pub async fn upsert_user(
        &self,
        input: UpsertTelegramUserInput,
        actor: &str,
    ) -> Result<TelegramUserRecord, String> {
        if input.telegram_user_id <= 0 {
            return Err("Telegram user ID must be a positive integer.".to_owned());
        }
        // Reject accidentally adding one of our own bot accounts as a human user.
        let bots = self
            .db
            .telegram()
            .list_bot_accounts()
            .await
            .map_err(|e| e.to_string())?;
        if bots
            .iter()
            .any(|b| b.telegram_bot_user_id == input.telegram_user_id)
        {
            return Err(
                "That ID belongs to one of your Bots' Telegram accounts, not a human user."
                    .to_owned(),
            );
        }

        let now_ms = Utc::now().timestamp_millis();
        let existing = self
            .db
            .telegram()
            .get_user(input.telegram_user_id)
            .await
            .map_err(|e| e.to_string())?;
        let clean_username = input
            .username
            .as_deref()
            .map(|u| u.trim().trim_start_matches('@').to_owned())
            .filter(|u| !u.is_empty());
        let display_name = {
            let trimmed = input.display_name.trim();
            if !trimmed.is_empty() {
                trimmed.to_owned()
            } else if let Some(u) = &clean_username {
                format!("@{u}")
            } else {
                format!("Telegram User {}", input.telegram_user_id)
            }
        };
        let record = TelegramUserRecord {
            telegram_user_id: input.telegram_user_id,
            username: clean_username,
            display_name,
            allowed: input.allowed,
            allow_direct_messages: input.allow_direct_messages,
            allow_group_chats: input.allow_group_chats,
            created_at_ms: existing.map(|e| e.created_at_ms).unwrap_or(now_ms),
            updated_at_ms: now_ms,
        };
        self.db
            .telegram()
            .upsert_user(&record)
            .await
            .map_err(|e| e.to_string())?;
        let _ = self
            .db
            .telegram()
            .delete_seen_user(input.telegram_user_id)
            .await;
        self.audit(
            actor,
            &format!("telegram_user:{}", record.telegram_user_id),
            serde_json::json!({
                "action": "upsert_user",
                "allowed": record.allowed,
                "allow_direct_messages": record.allow_direct_messages,
                "allow_group_chats": record.allow_group_chats,
            }),
        )
        .await;
        Ok(record)
    }

    pub async fn delete_user(&self, telegram_user_id: i64, actor: &str) -> Result<bool, String> {
        let deleted = self
            .db
            .telegram()
            .delete_user(telegram_user_id)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            &format!("telegram_user:{telegram_user_id}"),
            serde_json::json!({ "action": "delete_user" }),
        )
        .await;
        Ok(deleted)
    }

    pub async fn set_user_project_access(
        &self,
        telegram_user_id: i64,
        project_id: &ProjectId,
        allowed: bool,
        actor: &str,
    ) -> Result<(), String> {
        self.db
            .telegram()
            .set_user_project_access(telegram_user_id, project_id, allowed)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            &format!("telegram_user:{telegram_user_id}"),
            serde_json::json!({
                "action": "set_project_access",
                "project_id": project_id.as_str(),
                "allowed": allowed,
            }),
        )
        .await;
        Ok(())
    }

    pub async fn set_user_bot_access(
        &self,
        telegram_user_id: i64,
        bot_id: &BotId,
        allowed: bool,
        actor: &str,
    ) -> Result<(), String> {
        self.db
            .telegram()
            .set_user_bot_access(telegram_user_id, bot_id, allowed)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            actor,
            &format!("telegram_user:{telegram_user_id}"),
            serde_json::json!({
                "action": "set_bot_access",
                "bot_id": bot_id.as_str(),
                "allowed": allowed,
            }),
        )
        .await;
        Ok(())
    }

    pub async fn approve_seen_user(
        &self,
        telegram_user_id: i64,
        grant_all_projects: bool,
        grant_all_bots: bool,
        actor: &str,
    ) -> Result<TelegramUserRecord, String> {
        let seen = self
            .db
            .telegram()
            .list_seen_users()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|u| u.telegram_user_id == telegram_user_id)
            .ok_or_else(|| format!("Seen Telegram user `{telegram_user_id}` not found"))?;
        let user = self
            .upsert_user(
                UpsertTelegramUserInput {
                    telegram_user_id: seen.telegram_user_id,
                    username: seen.username,
                    display_name: seen.display_name,
                    allowed: true,
                    allow_direct_messages: true,
                    allow_group_chats: true,
                },
                actor,
            )
            .await?;
        if grant_all_projects {
            if let Ok(projects) = self.db.projects().list_projects().await {
                for p in projects {
                    let _ = self
                        .db
                        .telegram()
                        .set_user_project_access(user.telegram_user_id, &p.project_id, true)
                        .await;
                }
            }
        }
        if grant_all_bots {
            if let Ok(bots) = self.db.bots().list_all_bots().await {
                for b in bots {
                    let _ = self
                        .db
                        .telegram()
                        .set_user_bot_access(user.telegram_user_id, &b.bot_id, true)
                        .await;
                }
            }
        }
        Ok(user)
    }

    // ------------------------------------------------------------------------
    // Background polling loop per Bot
    // ------------------------------------------------------------------------

    fn spawn_bot_poller(self: &Arc<Self>, bot_id: BotId) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut backoff = POLL_BACKOFF_START;
            loop {
                let Some(service) = weak.upgrade() else {
                    break;
                };
                let account = match service.db.telegram().get_bot_account(&bot_id).await {
                    Ok(Some(acc)) if acc.enabled => acc,
                    _ => {
                        service.set_bot_status(&bot_id, "off", None);
                        break;
                    }
                };
                let token = match service.read_bot_token(&bot_id).await {
                    Ok(Some(tok)) => tok,
                    Ok(None) => {
                        let msg = "Bot token missing from vault".to_owned();
                        service.set_bot_status(&bot_id, "error", Some(msg.clone()));
                        let _ = service
                            .db
                            .telegram()
                            .update_bot_poll_state(
                                &bot_id,
                                None,
                                Some(msg),
                                Utc::now().timestamp_millis(),
                            )
                            .await;
                        tokio::time::sleep(POLL_BACKOFF_MAX).await;
                        continue;
                    }
                    Err(err) => {
                        service.set_bot_status(&bot_id, "error", Some(err));
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(POLL_BACKOFF_MAX);
                        continue;
                    }
                };

                let offset = if account.last_update_id > 0 {
                    account.last_update_id + 1
                } else {
                    0
                };
                match service
                    .api
                    .get_updates(&token, offset, POLL_TIMEOUT_SECS)
                    .await
                {
                    Ok(updates) => {
                        backoff = POLL_BACKOFF_START;
                        service.set_bot_status(&bot_id, "connected", None);
                        let mut highest_id = account.last_update_id;
                        for update in updates {
                            if update.update_id > highest_id {
                                highest_id = update.update_id;
                            }
                            if let Err(err) = service.handle_update(&account, &token, update).await
                            {
                                warn!(bot = %bot_id, error = %err, "failed to handle Telegram update");
                            }
                        }
                        if highest_id > account.last_update_id || account.last_error.is_some() {
                            let _ = service
                                .db
                                .telegram()
                                .update_bot_poll_state(
                                    &bot_id,
                                    Some(highest_id),
                                    None,
                                    Utc::now().timestamp_millis(),
                                )
                                .await;
                        }
                    }
                    Err(err) => {
                        warn!(bot = %bot_id, error = %err, "Telegram getUpdates failed");
                        service.set_bot_status(&bot_id, "error", Some(err.clone()));
                        let _ = service
                            .db
                            .telegram()
                            .update_bot_poll_state(
                                &bot_id,
                                None,
                                Some(err),
                                Utc::now().timestamp_millis(),
                            )
                            .await;
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(POLL_BACKOFF_MAX);
                    }
                }
            }
        })
    }

    // ------------------------------------------------------------------------
    // Inbound update processing
    // ------------------------------------------------------------------------

    /// Handles a single Telegram `Update` received by `bot_account`.
    pub async fn handle_update(
        &self,
        bot_account: &TelegramBotAccountRecord,
        token: &str,
        update: TgUpdate,
    ) -> Result<(), String> {
        let now_ms = Utc::now().timestamp_millis();

        if let Some(member_event) = update.my_chat_member {
            if member_event.chat.is_group() {
                let _ = self
                    .db
                    .telegram()
                    .record_known_chat(
                        member_event.chat.id,
                        &member_event.chat.best_title(),
                        &member_event.chat.chat_type,
                        &bot_account.bot_id,
                        now_ms,
                    )
                    .await;
            }
        }

        let Some(msg) = update.message else {
            return Ok(());
        };
        let Some(from) = msg.from.clone() else {
            return Ok(());
        };
        // Never ingest messages sent by Telegram bot accounts (prevents echo loops).
        if from.is_bot {
            return Ok(());
        }

        if msg.chat.is_group() {
            let _ = self
                .db
                .telegram()
                .record_known_chat(
                    msg.chat.id,
                    &msg.chat.best_title(),
                    &msg.chat.chat_type,
                    &bot_account.bot_id,
                    now_ms,
                )
                .await;
        }

        // Record human sender for one-click approval if not configured yet.
        let _ = self
            .db
            .telegram()
            .record_seen_user(&TelegramSeenUserRecord {
                telegram_user_id: from.id,
                username: from.username.clone(),
                display_name: from.display_name(),
                last_chat_id: Some(msg.chat.id),
                last_chat_title: Some(msg.chat.best_title()),
                last_seen_ms: now_ms,
            })
            .await;

        // Check one-click `/start <token>` setup commands first.
        if let Some(start_payload) = parse_start_command_payload(msg.text.as_deref()) {
            if start_payload.starts_with("pair_") && msg.chat.is_private() {
                return self
                    .handle_user_pair_command(token, &msg, &from, start_payload)
                    .await;
            }
            if start_payload.starts_with("bs_proj_") && msg.chat.is_group() {
                return self
                    .handle_project_group_link_command(
                        bot_account,
                        token,
                        &msg,
                        &from,
                        start_payload,
                    )
                    .await;
            }
        }

        if msg.chat.is_group() {
            self.handle_inbound_group_message(bot_account, token, &msg, &from)
                .await
        } else if msg.chat.is_private() {
            self.handle_inbound_direct_message(bot_account, token, &msg, &from)
                .await
        } else {
            Ok(())
        }
    }

    async fn handle_user_pair_command(
        &self,
        token: &str,
        msg: &TgMessage,
        from: &TgUser,
        payload: &str,
    ) -> Result<(), String> {
        let now_ms = Utc::now().timestamp_millis();
        let consumed = self
            .db
            .telegram()
            .consume_setup_token(payload, TELEGRAM_TOKEN_PAIR_USER, now_ms)
            .await
            .map_err(|e| e.to_string())?;
        if consumed.is_none() {
            let _ = self
                .api
                .send_message(
                    token,
                    msg.chat.id,
                    "This pairing link has expired or was already used. Generate a new one in Bot Swarm Settings → Telegram.",
                    None,
                    Some(msg.message_id),
                )
                .await;
            return Ok(());
        }
        self.upsert_user(
            UpsertTelegramUserInput {
                telegram_user_id: from.id,
                username: from.username.clone(),
                display_name: from.display_name(),
                allowed: true,
                allow_direct_messages: true,
                allow_group_chats: true,
            },
            "telegram:pair",
        )
        .await?;
        let _ = self
            .api
            .send_message(
                token,
                msg.chat.id,
                "Linked to Bot Swarm. Open Settings → Telegram in Bot Swarm to grant access to Projects and Bots.",
                None,
                Some(msg.message_id),
            )
            .await;
        Ok(())
    }

    async fn handle_project_group_link_command(
        &self,
        bot_account: &TelegramBotAccountRecord,
        token: &str,
        msg: &TgMessage,
        from: &TgUser,
        payload: &str,
    ) -> Result<(), String> {
        let now_ms = Utc::now().timestamp_millis();
        let Some(consumed) = self
            .db
            .telegram()
            .consume_setup_token(payload, TELEGRAM_TOKEN_LINK_PROJECT_GROUP, now_ms)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        let Some(project_id_raw) = consumed.target_id else {
            return Ok(());
        };
        let project_id = project_id_raw
            .parse::<ProjectId>()
            .map_err(|e| e.to_string())?;

        let record = TelegramProjectChatRecord {
            project_id: project_id.clone(),
            telegram_chat_id: msg.chat.id,
            chat_title: msg.chat.best_title(),
            chat_type: msg.chat.chat_type.clone(),
            enabled: true,
            relay_local_user_messages: true,
            linked_by_bot_id: Some(bot_account.bot_id.clone()),
            updated_at_ms: now_ms,
        };
        self.db
            .telegram()
            .upsert_project_chat(&record)
            .await
            .map_err(|e| e.to_string())?;
        self.audit(
            &format!("telegram_user:{}", from.id),
            project_id.as_str(),
            serde_json::json!({
                "action": "one_click_link_project_group",
                "telegram_chat_id": msg.chat.id,
                "chat_title": record.chat_title,
            }),
        )
        .await;

        let project_name = self
            .db
            .projects()
            .get_project(&project_id)
            .await
            .ok()
            .flatten()
            .map(|p| p.name)
            .unwrap_or_else(|| project_id.as_str().to_owned());

        let _ = self
            .api
            .send_message(
                token,
                msg.chat.id,
                &format!(
                    "Linked this Telegram group to Bot Swarm Project <b>{}</b>.",
                    escape_telegram_html(&project_name)
                ),
                Some("HTML"),
                Some(msg.message_id),
            )
            .await;
        Ok(())
    }

    async fn handle_inbound_group_message(
        &self,
        bot_account: &TelegramBotAccountRecord,
        token: &str,
        msg: &TgMessage,
        from: &TgUser,
    ) -> Result<(), String> {
        let Some(project_chat) = self
            .db
            .telegram()
            .get_project_chat_by_telegram_id(msg.chat.id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if !project_chat.enabled {
            return Ok(());
        }

        // Enforce Telegram user allowlist & Yes/No Project access.
        let Some(user) = self
            .db
            .telegram()
            .get_user(from.id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if !user.allowed || !user.allow_group_chats {
            return Ok(());
        }
        let has_project_access = self
            .db
            .telegram()
            .user_has_project_access(from.id, &project_chat.project_id)
            .await
            .map_err(|e| e.to_string())?;
        if !has_project_access {
            return Ok(());
        }

        let channel_id = project_workspace_channel_id(&project_chat.project_id);
        let now_ms = Utc::now().timestamp_millis();

        // Deduplicate across multiple Bots polling the same Telegram group.
        let claimed = self
            .db
            .telegram()
            .claim_message_link(&TelegramMessageLinkRecord {
                telegram_chat_id: msg.chat.id,
                telegram_message_id: msg.message_id,
                direction: TELEGRAM_MSG_INBOUND.to_owned(),
                channel_id: channel_id.clone(),
                bs_msg_id: None,
                bot_id: Some(bot_account.bot_id.clone()),
                created_at_ms: now_ms,
            })
            .await
            .map_err(|e| e.to_string())?;
        if !claimed {
            return Ok(());
        }

        let (body, mut extra_mentions, attachments) =
            self.extract_inbound_content(token, msg).await?;
        if body.trim().is_empty() && attachments.is_empty() {
            return Ok(());
        }

        // Resolve reply threading and implied bot mention when replying to a Bot's Telegram message.
        let mut reply_to_msg_id = None;
        if let Some(replied) = &msg.reply_to_message {
            if let Ok(Some(link)) = self
                .db
                .telegram()
                .get_message_link(msg.chat.id, replied.message_id)
                .await
            {
                reply_to_msg_id = link.bs_msg_id;
                if extra_mentions.is_empty() {
                    if let Some(replied_bot) = link.bot_id {
                        extra_mentions.push(slug_from_bot_id(&replied_bot));
                    }
                }
            } else if extra_mentions.is_empty() {
                if let Some(replied_from) = &replied.from {
                    if replied_from.is_bot {
                        if let Ok(accounts) = self.db.telegram().list_bot_accounts().await {
                            if let Some(acc) = accounts
                                .into_iter()
                                .find(|a| a.telegram_bot_user_id == replied_from.id)
                            {
                                extra_mentions.push(slug_from_bot_id(&acc.bot_id));
                            }
                        }
                    }
                }
            }
        }

        let source_meta = serde_json::json!({
            "platform": "telegram",
            "chat_id": msg.chat.id,
            "chat_title": msg.chat.best_title(),
            "message_id": msg.message_id,
            "user_id": from.id,
            "username": from.username,
            "display_name": user.display_name,
        });

        let outcome = self
            .group_chat
            .post_message_with(
                GroupChatPost {
                    channel_id,
                    project_id: Some(project_chat.project_id.clone()),
                    sender_kind: SenderKind::User,
                    sender_id: format!("telegram:{}", from.id),
                    body,
                    reply_to_msg_id,
                },
                PostOptions {
                    extra_mentions,
                    from_session: None,
                    source: Some(GROUP_MESSAGE_SOURCE_TELEGRAM.to_owned()),
                    source_meta: Some(source_meta),
                    attachments,
                },
            )
            .await
            .map_err(|e| e.to_string())?;

        let _ = self
            .db
            .telegram()
            .set_message_link_bs_msg_id(msg.chat.id, msg.message_id, &outcome.message.msg_id)
            .await;

        // Send a subtle "typing" indicator from woken Bots that have Telegram tokens.
        for woken_bot in &outcome.woken_bots {
            if let Ok(Some(bot_tok)) = self.read_bot_token(woken_bot).await {
                let _ = self
                    .api
                    .send_chat_action(&bot_tok, msg.chat.id, "typing")
                    .await;
            }
        }

        info!(
            project = %project_chat.project_id,
            tg_chat = msg.chat.id,
            tg_user = from.id,
            msg_id = %outcome.message.msg_id,
            woken = outcome.woken_bots.len(),
            "ingested Telegram group message into Bot Swarm"
        );
        Ok(())
    }

    async fn handle_inbound_direct_message(
        &self,
        bot_account: &TelegramBotAccountRecord,
        token: &str,
        msg: &TgMessage,
        from: &TgUser,
    ) -> Result<(), String> {
        let Some(user) = self
            .db
            .telegram()
            .get_user(from.id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if !user.allowed || !user.allow_direct_messages {
            return Ok(());
        }
        let has_bot_access = self
            .db
            .telegram()
            .user_has_bot_access(from.id, &bot_account.bot_id)
            .await
            .map_err(|e| e.to_string())?;
        if !has_bot_access {
            return Ok(());
        }

        let channel_key = format!("telegram:dm:{}:{}", bot_account.bot_id, from.id);
        let now_ms = Utc::now().timestamp_millis();
        let claimed = self
            .db
            .telegram()
            .claim_message_link(&TelegramMessageLinkRecord {
                telegram_chat_id: msg.chat.id,
                telegram_message_id: msg.message_id,
                direction: TELEGRAM_MSG_INBOUND.to_owned(),
                channel_id: channel_key.clone(),
                bs_msg_id: None,
                bot_id: Some(bot_account.bot_id.clone()),
                created_at_ms: now_ms,
            })
            .await
            .map_err(|e| e.to_string())?;
        if !claimed {
            return Ok(());
        }

        let (body, _, attachments) = self.extract_inbound_content(token, msg).await?;
        if body.trim().is_empty() && attachments.is_empty() {
            return Ok(());
        }

        let session_id = {
            let existing = self
                .db
                .sessions()
                .list_sessions(None, Some(&bot_account.bot_id))
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .rfind(|s| {
                    s.kind == SessionKind::Chat
                        && s.channel_key.as_deref() == Some(channel_key.as_str())
                });
            match existing {
                Some(found) => found.session_id,
                None => self
                    .scheduler
                    .start_chat_session(
                        None,
                        Some(bot_account.bot_id.clone()),
                        Some(channel_key),
                        format!("Telegram · {}", user.display_name),
                        Some(TriggerProvenance::UserInteractive),
                    )
                    .await
                    .map_err(|e| e.to_string())?,
            }
        };

        let _ = self.api.send_chat_action(token, msg.chat.id, "typing").await;

        let tagged_prompt = format!("[via Telegram, from {}]\n{body}", user.display_name);
        let done_rx = self
            .scheduler
            .submit_chat_turn(&session_id, tagged_prompt)
            .await
            .map_err(|e| e.to_string())?;

        // Wait for the Bot's reply and send it back to the Telegram DM in a detached task so the
        // polling loop keeps receiving new updates immediately.
        let api = self.api.clone();
        let tok = token.to_owned();
        let chat_id = msg.chat.id;
        let reply_id = msg.message_id;
        let paths = self.paths.clone();
        tokio::spawn(async move {
            let Ok(Ok(turn)) = done_rx.await else {
                return;
            };
            if turn.final_state != SessionState::Completed {
                return;
            }
            let output = turn.output_text.trim();
            if output.is_empty() {
                return;
            }
            let _ = send_markdown_to_telegram(
                &api,
                &paths,
                &tok,
                chat_id,
                output,
                None,
                Some(reply_id),
                None,
            )
            .await;
        });

        Ok(())
    }

    async fn extract_inbound_content(
        &self,
        token: &str,
        msg: &TgMessage,
    ) -> Result<(String, Vec<String>, Vec<ChatAttachment>), String> {
        let accounts = self
            .db
            .telegram()
            .list_bot_accounts()
            .await
            .unwrap_or_default();
        let tg_to_slug: HashMap<String, String> = accounts
            .into_iter()
            .map(|a| (a.username.to_ascii_lowercase(), slug_from_bot_id(&a.bot_id)))
            .collect();

        let (raw_text, entities) = if let Some(text) = &msg.text {
            (text.as_str(), msg.entities.as_slice())
        } else if let Some(caption) = &msg.caption {
            (caption.as_str(), msg.caption_entities.as_slice())
        } else {
            ("", &[][..])
        };

        let (mut body, extra_mentions) =
            convert_telegram_text_to_markdown(raw_text, entities, &tg_to_slug);

        let mut attachments = Vec::new();
        if let Some((file_id, file_name)) = pick_inbound_image_file(msg) {
            match self
                .download_and_store_telegram_image(token, &file_id, file_name)
                .await
            {
                Ok((att, saved_path)) => {
                    let md_img = format!("![{}]({})", att.label, saved_path.display());
                    if body.trim().is_empty() {
                        body = md_img;
                    } else {
                        body.push_str("\n\n");
                        body.push_str(&md_img);
                    }
                    attachments.push(att);
                }
                Err(err) => {
                    warn!(error = %err, "could not download Telegram image attachment");
                }
            }
        }

        Ok((body, extra_mentions, attachments))
    }

    async fn download_and_store_telegram_image(
        &self,
        token: &str,
        file_id: &str,
        original_name: Option<String>,
    ) -> Result<(ChatAttachment, PathBuf), String> {
        let tg_file = self.api.get_file(token, file_id).await?;
        if let Some(sz) = tg_file.file_size {
            if sz as usize > MAX_CHAT_ATTACHMENT_BYTES {
                return Err(format!(
                    "Telegram image exceeds the {} MiB limit",
                    MAX_CHAT_ATTACHMENT_BYTES / (1024 * 1024)
                ));
            }
        }
        let file_path = tg_file
            .file_path
            .ok_or_else(|| "Telegram getFile returned no file_path".to_owned())?;
        let bytes = self
            .api
            .download_file(token, &file_path, MAX_CHAT_ATTACHMENT_BYTES)
            .await?;
        let mime = sniff_image_mime(&bytes)
            .ok_or_else(|| "Telegram attachment is not a supported raster image".to_owned())?;
        let ext = attachment_extension(mime)
            .ok_or_else(|| "Unsupported image extension".to_owned())?;

        let att_id = new_attachment_id();
        let dir = self.paths.telegram_attachments_dir();
        let file_name = format!("{att_id}.{ext}");
        let dest = dir.join(&file_name);
        let bytes_len = bytes.len() as u64;
        let write_dir = dir.clone();
        let write_dest = dest.clone();
        let root_attachments = self.paths.attachments_dir();

        blocking(move || {
            bs_storage::fs_perms::create_private_dir_all(&root_attachments)
                .map_err(|e| e.to_string())?;
            bs_storage::fs_perms::create_private_dir_all(&write_dir).map_err(|e| e.to_string())?;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut f = options.open(&write_dest).map_err(|e| e.to_string())?;
            f.write_all(&bytes).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
            Ok(())
        })
        .await?;

        let att = ChatAttachment {
            id: att_id,
            label: "image 1".to_owned(),
            mime: mime.to_owned(),
            size: bytes_len,
            name: original_name,
        };
        Ok((att, dest))
    }

    // ------------------------------------------------------------------------
    // Outbound Group Chat Mirror (Bot Swarm -> Telegram)
    // ------------------------------------------------------------------------

    fn spawn_outbound_mirror(self: &Arc<Self>) -> JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let mut rx = self.group_chat.subscribe_messages();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(record) => {
                        let Some(service) = weak.upgrade() else {
                            break;
                        };
                        if let Err(err) = service.mirror_group_message(&record).await {
                            warn!(msg_id = %record.msg_id, error = %err, "failed to mirror group message to Telegram");
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!(skipped = n, "Telegram outbound mirror lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }

    /// Mirrors a single stored `GroupMessageRecord` to its linked Telegram private group, if any.
    pub async fn mirror_group_message(&self, record: &GroupMessageRecord) -> Result<(), String> {
        // Never echo messages that originated from Telegram!
        if record.source == GROUP_MESSAGE_SOURCE_TELEGRAM {
            return Ok(());
        }
        let settings = self.load_settings().await;
        if !settings.enabled {
            return Ok(());
        }
        let Some(project_id) = record
            .project_id
            .clone()
            .or_else(|| project_from_channel_id(&record.channel_id))
        else {
            return Ok(());
        };
        let Some(project_chat) = self
            .db
            .telegram()
            .get_project_chat(&project_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if !project_chat.enabled {
            return Ok(());
        }

        let accounts = self
            .db
            .telegram()
            .list_bot_accounts()
            .await
            .map_err(|e| e.to_string())?;
        let mut bs_to_tg_mention: HashMap<String, String> = HashMap::new();
        for acc in &accounts {
            bs_to_tg_mention.insert(slug_from_bot_id(&acc.bot_id), acc.username.clone());
            bs_to_tg_mention.insert(acc.bot_id.as_str().to_ascii_lowercase(), acc.username.clone());
        }

        let (sender_bot_id, prefix_html) = if record.sender_kind == SenderKind::Bot.as_str() {
            let bot_id = BotId::new(record.sender_id.clone());
            if let Some(own) = accounts
                .iter()
                .find(|a| a.bot_id == bot_id && a.enabled)
            {
                (own.bot_id.clone(), None)
            } else {
                // Bot doesn't have its own Telegram token: relay via project's primary bot with
                // a clear name prefix so teammates in Telegram still see the reply.
                let fallback = self
                    .pick_setup_bot(project_chat.linked_by_bot_id.as_ref(), Some(&project_id))
                    .await?;
                let display = self
                    .db
                    .bots()
                    .list_all_bots()
                    .await
                    .ok()
                    .and_then(|list| list.into_iter().find(|b| b.bot_id == bot_id))
                    .map(|b| b.manifest.name)
                    .unwrap_or_else(|| record.sender_id.clone());
                (
                    fallback.bot_id,
                    Some(format!("<b>{}:</b> ", escape_telegram_html(&display))),
                )
            }
        } else {
            if !project_chat.relay_local_user_messages {
                return Ok(());
            }
            let relay_bot = self
                .pick_setup_bot(project_chat.linked_by_bot_id.as_ref(), Some(&project_id))
                .await?;
            (
                relay_bot.bot_id,
                Some("<b>You (Bot Swarm):</b> ".to_owned()),
            )
        };

        let Some(token) = self.read_bot_token(&sender_bot_id).await? else {
            return Ok(());
        };

        let reply_to_tg_id = match &record.reply_to_msg_id {
            Some(bs_id) => self
                .db
                .telegram()
                .get_message_link_by_bs_msg(bs_id)
                .await
                .ok()
                .flatten()
                .filter(|l| l.telegram_chat_id == project_chat.telegram_chat_id)
                .map(|l| l.telegram_message_id),
            None => None,
        };

        let rewritten = rewrite_mentions_for_telegram(&record.body, &bs_to_tg_mention);
        let project_repo_root = self
            .db
            .projects()
            .get_project(&project_id)
            .await
            .ok()
            .flatten()
            .and_then(|p| {
                bs_storage::resolve_project_repo_root(&p, bs_storage::os_user_home().as_deref())
            });

        let sent_ids = send_markdown_to_telegram(
            &self.api,
            &self.paths,
            &token,
            project_chat.telegram_chat_id,
            &rewritten,
            prefix_html.as_deref(),
            reply_to_tg_id,
            project_repo_root.as_deref(),
        )
        .await?;

        let now_ms = Utc::now().timestamp_millis();
        for tg_msg_id in sent_ids {
            let _ = self
                .db
                .telegram()
                .claim_message_link(&TelegramMessageLinkRecord {
                    telegram_chat_id: project_chat.telegram_chat_id,
                    telegram_message_id: tg_msg_id,
                    direction: TELEGRAM_MSG_OUTBOUND.to_owned(),
                    channel_id: record.channel_id.clone(),
                    bs_msg_id: Some(record.msg_id.clone()),
                    bot_id: Some(sender_bot_id.clone()),
                    created_at_ms: now_ms,
                })
                .await;
        }
        Ok(())
    }
}

/// Parses `/start <payload>` or `/start@botusername <payload>`.
pub fn parse_start_command_payload(text: Option<&str>) -> Option<&str> {
    let text = text?.trim();
    let rest = text.strip_prefix("/start")?;
    let mut parts = rest.split_whitespace();
    let first = parts.next();
    match first {
        // `/start@my_bot payload`
        Some(tok) if tok.starts_with('@') => parts.next().filter(|p| !p.is_empty()),
        // `/start payload`
        Some(tok) if !tok.is_empty() && rest.starts_with(char::is_whitespace) => Some(tok),
        _ => None,
    }
}

fn pick_inbound_image_file(msg: &TgMessage) -> Option<(String, Option<String>)> {
    if !msg.photo.is_empty() {
        // Choose the highest-resolution photo within the size limit.
        let best = msg
            .photo
            .iter()
            .filter(|p| {
                p.file_size
                    .is_none_or(|sz| sz as usize <= MAX_CHAT_ATTACHMENT_BYTES)
            })
            .max_by_key(|p| (p.width as u64) * (p.height as u64))
            .or_else(|| msg.photo.last());
        return best.map(|p| (p.file_id.clone(), None));
    }
    if let Some(doc) = &msg.document {
        let is_img = doc
            .mime_type
            .as_deref()
            .is_some_and(|m| attachment_extension(&m.to_ascii_lowercase()).is_some());
        let ok_size = doc
            .file_size
            .is_none_or(|sz| sz as usize <= MAX_CHAT_ATTACHMENT_BYTES);
        if is_img && ok_size {
            return Some((doc.file_id.clone(), doc.file_name.clone()));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn send_markdown_to_telegram(
    api: &TelegramApiClient,
    paths: &AppPaths,
    token: &str,
    chat_id: i64,
    markdown: &str,
    prefix_html: Option<&str>,
    reply_to_message_id: Option<i64>,
    project_repo_root: Option<&Path>,
) -> Result<Vec<i64>, String> {
    let (clean_text, images) = extract_markdown_images(markdown);
    let mut sent_ids = Vec::new();
    let mut reply_id = reply_to_message_id;
    let mut caption_consumed = false;

    // Upload extracted images first (attaching short text as caption on the first image).
    for (idx, img) in images.iter().enumerate() {
        let caption_html = if idx == 0
            && !clean_text.is_empty()
            && clean_text.chars().count() <= TELEGRAM_MAX_CAPTION_CHARS
        {
            caption_consumed = true;
            let mut html = prefix_html.unwrap_or_default().to_owned();
            html.push_str(&markdown_to_telegram_html(&clean_text));
            Some(html)
        } else {
            None
        };

        let sent = if img.src.starts_with("http://") || img.src.starts_with("https://") {
            api.send_photo_url(
                token,
                chat_id,
                &img.src,
                caption_html.as_deref(),
                caption_html.as_ref().map(|_| "HTML"),
                reply_id,
            )
            .await
        } else if let Some((filename, mime, bytes)) =
            read_safe_local_image(paths, &img.src, project_repo_root)
        {
            api.send_photo_bytes(
                token,
                chat_id,
                &filename,
                mime,
                &bytes,
                caption_html.as_deref(),
                caption_html.as_ref().map(|_| "HTML"),
                reply_id,
            )
            .await
        } else {
            continue;
        };

        match sent {
            Ok(m) => {
                sent_ids.push(m.message_id);
                reply_id = None;
            }
            Err(err) => {
                warn!(error = %err, src = %img.src, "Telegram sendPhoto failed");
                if idx == 0 {
                    caption_consumed = false;
                }
            }
        }
    }

    if !caption_consumed && !clean_text.is_empty() {
        let chunks = split_telegram_chunks(&clean_text, TELEGRAM_MAX_MESSAGE_CHARS);
        for (idx, chunk) in chunks.iter().enumerate() {
            let mut html = if idx == 0 {
                prefix_html.unwrap_or_default().to_owned()
            } else {
                String::new()
            };
            html.push_str(&markdown_to_telegram_html(chunk));
            let sent = match api
                .send_message(token, chat_id, &html, Some("HTML"), reply_id)
                .await
            {
                Ok(m) => m,
                Err(_) => {
                    // Fallback to plain text if Telegram rejects any HTML formatting.
                    let plain = if idx == 0 {
                        if let Some(p) = prefix_html {
                            let plain_prefix = p.replace("<b>", "").replace("</b>", "");
                            format!("{plain_prefix}{chunk}")
                        } else {
                            chunk.clone()
                        }
                    } else {
                        chunk.clone()
                    };
                    api.send_message(token, chat_id, &plain, None, reply_id)
                        .await?
                }
            };
            sent_ids.push(sent.message_id);
            reply_id = None;
        }
    }

    Ok(sent_ids)
}

fn read_safe_local_image(
    paths: &AppPaths,
    raw_src: &str,
    project_repo_root: Option<&Path>,
) -> Option<(String, &'static str, Vec<u8>)> {
    let trimmed = raw_src.trim();
    let candidate = if let Some(url_str) = trimmed.strip_prefix("file://") {
        let parsed = url::Url::parse(&format!("file://{url_str}")).ok()?;
        parsed.to_file_path().ok()?
    } else {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            p
        } else if let Some(root) = project_repo_root {
            root.join(&p)
        } else {
            paths.default_workdir().join(&p)
        }
    };
    let meta = std::fs::metadata(&candidate).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CHAT_ATTACHMENT_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(&candidate).ok()?;
    let mime = sniff_image_mime(&bytes)?;
    let filename = candidate
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image.png")
        .to_owned();
    Some((filename, mime, bytes))
}

fn random_token_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}
