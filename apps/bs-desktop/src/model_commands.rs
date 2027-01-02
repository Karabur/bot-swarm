//! The model selector of the chat composer: which provider, model and reasoning level a Bot runs.
//!
//! The choice is the Bot's `harness`, `model` and `effort` in `bot.toml`, so it applies to every
//! session of the Bot and stays after a restart. `bot_model_options` reads the choice and the
//! list of providers and models; `bot_set_model` changes it.
//!
//! A change is a `bot.toml` save. The file on disk must be approved already, and Core builds
//! the new file from it: only `harness`, `model` and `effort` change, to a provider and model
//! that Core checked. Without the first rule, a one-click model change would approve an edit
//! that somebody made outside Bot Swarm (new allowed secrets, a new trigger) together with the
//! model.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{
    bot_read_workspace_impl, bot_save_workspace_as, classify_ipc_caller,
    ensure_trusted_providers_caller, find_bot_record, IpcCaller, MAIN_SKIN_WINDOW_LABEL,
};
use crate::state::DesktopHostState;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_SETTINGS};
use bs_harnesses::{
    default_cli_effort_in, find_cli_model_in, parse_api_harness_spec, parse_cli_harness_spec,
    validate_model_id, CliHarnessKind,
};
use bs_proto::{BotId, BotManifest, ProjectId, ReasoningEffort};
use bs_runtime::{ModelCatalog, ModelCatalogStatus};
use bs_storage::{ConfigTrustVerifier, StoredTrustStatus, TrustStatus};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, EventTarget, State, WebviewWindow};

/// Event emitted to the main skin and Settings windows when the model catalog reloads.
pub const EVENT_MODELS_UPDATED: &str = "bs://models-updated";

/// The CLI providers the selector offers, in the order of its row of providers.
const CLI_KINDS: [CliHarnessKind; 4] = [
    CliHarnessKind::Claude,
    CliHarnessKind::Codex,
    CliHarnessKind::Agy,
    CliHarnessKind::Grok,
];

/// One model of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoiceView {
    /// The value of `model` in `bot.toml`.
    pub id: String,
    pub label: String,
    /// Reasoning levels the model takes, lowest first. Empty: the model has no levels.
    pub efforts: Vec<ReasoningEffort>,
}

/// One provider in the selector: an agent CLI, or the API provider the Bot is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelProviderView {
    /// `claude`, `codex`, `agy`, or `api:<provider>`.
    pub id: String,
    pub label: String,
    /// CLI providers: the CLI was found on the search path. API providers: always `true`.
    pub installed: bool,
    /// The provider also takes a model name that is not in `models`.
    pub custom_models: bool,
    pub models: Vec<ModelChoiceView>,
}

/// What a Bot runs, and what it can run. Result of `bot_model_options` and `bot_set_model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotModelView {
    pub bot_id: BotId,
    pub project_id: Option<ProjectId>,
    /// The id of the Bot's provider (see [`ModelProviderView::id`]). A harness that Bot Swarm
    /// does not know is given as it is in `bot.toml` and matches no entry of `providers`.
    pub provider: String,
    /// The Bot's model. `None`: the provider's own default.
    pub model: Option<String>,
    /// The Bot's reasoning level. `None`: the provider's own default.
    pub effort: Option<ReasoningEffort>,
    /// The Bot's `bot.toml` waits for the user's approval; the Bot does not run until then.
    #[serde(default)]
    pub pending_config_trust: bool,
    /// Why a save from Bot Swarm's own UI waits for approval (see `BotSaveResponse`).
    #[serde(default)]
    pub pending_reason: Option<String>,
    pub providers: Vec<ModelProviderView>,
}

const fn cli_id(kind: CliHarnessKind) -> &'static str {
    match kind {
        CliHarnessKind::Claude => "claude",
        CliHarnessKind::Codex => "codex",
        CliHarnessKind::Agy => "agy",
        CliHarnessKind::Grok => "grok",
    }
}

const fn cli_label(kind: CliHarnessKind) -> &'static str {
    match kind {
        CliHarnessKind::Claude => "Claude",
        CliHarnessKind::Codex => "Codex",
        CliHarnessKind::Agy => "Antigravity",
        CliHarnessKind::Grok => "Grok",
    }
}

fn api_label(provider: &str) -> String {
    match provider {
        "anthropic" => "Anthropic API".to_owned(),
        "openai" => "OpenAI API".to_owned(),
        "gemini" => "Gemini API".to_owned(),
        "xai" | "grok" => "xAI API".to_owned(),
        "ollama" => "Ollama".to_owned(),
        other => format!("{other} API"),
    }
}

/// The agent CLIs found on the search path (`claude`, `codex`, `agy`, `grok`).
pub fn installed_clis() -> Vec<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let search_path = bs_runtime::default_search_path(home.as_deref());
    CLI_KINDS
        .into_iter()
        .map(cli_id)
        .filter(|name| bs_runtime::find_executable(name, &search_path).is_some())
        .map(ToOwned::to_owned)
        .collect()
}

/// What a manifest's `harness` is, for the selector.
enum BotProvider {
    Cli(CliHarnessKind),
    /// `api:<provider>/<model>`.
    Api {
        provider: String,
        model: String,
    },
    /// A harness Bot Swarm does not know.
    Other(String),
}

impl BotProvider {
    fn of(manifest: &BotManifest) -> Self {
        let harness = manifest.harness.trim();
        if harness.starts_with("api:") {
            if let Ok(parsed) = parse_api_harness_spec(harness) {
                return Self::Api {
                    provider: parsed.provider_name().to_owned(),
                    model: parsed.model().to_owned(),
                };
            }
            return Self::Other(harness.to_owned());
        }
        match parse_cli_harness_spec(harness) {
            Ok(kind) => Self::Cli(kind),
            Err(_) => Self::Other(harness.to_owned()),
        }
    }

    fn id(&self) -> String {
        match self {
            Self::Cli(kind) => cli_id(*kind).to_owned(),
            Self::Api { provider, .. } => format!("api:{provider}"),
            Self::Other(harness) => harness.clone(),
        }
    }
}

fn view_of(
    bot_id: BotId,
    project_id: Option<ProjectId>,
    manifest: &BotManifest,
    installed: &[String],
    catalog: &ModelCatalog,
) -> BotModelView {
    let current = BotProvider::of(manifest);
    let mut providers: Vec<ModelProviderView> = CLI_KINDS
        .into_iter()
        .map(|kind| ModelProviderView {
            id: cli_id(kind).to_owned(),
            label: cli_label(kind).to_owned(),
            installed: installed.iter().any(|name| name == cli_id(kind)),
            custom_models: true,
            models: catalog
                .models_for_cli(kind)
                .into_iter()
                .map(|m| ModelChoiceView {
                    id: m.id,
                    label: m.label,
                    efforts: m.efforts,
                })
                .collect(),
        })
        .collect();
    let (model, effort) = match &current {
        BotProvider::Cli(kind) => {
            let cli_list = catalog.models_for_cli(*kind);
            let model = manifest
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .or_else(|| cli_list.first().map(|m| m.id.clone()));
            let effort = match (manifest.effort, model.as_deref()) {
                (Some(level), Some(model_id)) => match find_cli_model_in(&cli_list, model_id) {
                    Some(listed) if listed.efforts.contains(&level) => Some(level),
                    Some(_) => default_cli_effort_in(&cli_list, model_id),
                    None => Some(level),
                },
                (None, Some(model_id)) => default_cli_effort_in(&cli_list, model_id),
                (level, None) => level,
            };
            (model, effort)
        }
        BotProvider::Api { provider, model } => {
            let mut api_models: Vec<ModelChoiceView> = catalog
                .models_for_api(provider)
                .into_iter()
                .map(|m| ModelChoiceView {
                    id: m.id,
                    label: m.label,
                    efforts: Vec::new(),
                })
                .collect();
            if !api_models.iter().any(|m| m.id == *model) {
                api_models.insert(
                    0,
                    ModelChoiceView {
                        id: model.clone(),
                        label: model.clone(),
                        efforts: Vec::new(),
                    },
                );
            }
            providers.push(ModelProviderView {
                id: format!("api:{provider}"),
                label: api_label(provider),
                installed: true,
                custom_models: true,
                models: api_models,
            });
            (Some(model.clone()), None)
        }
        BotProvider::Other(_) => (None, None),
    };
    BotModelView {
        bot_id,
        project_id,
        provider: current.id(),
        model,
        effort,
        pending_config_trust: false,
        pending_reason: None,
        providers,
    }
}

/// What the Bot runs and what it can run. `installed` is the result of [`installed_clis`].
pub async fn bot_model_options_impl(
    state: &DesktopHostState,
    bot_id: &str,
    project_id: Option<&str>,
    installed: &[String],
) -> Result<BotModelView> {
    let (bid, pid, rec) = find_bot_record(state, bot_id, project_id).await?;
    let mut view = view_of(bid, pid, &rec.manifest, installed, &state.model_catalog);
    view.pending_config_trust = rec.trust_status == StoredTrustStatus::PendingConfigTrust;
    Ok(view)
}

/// The manifest after the selector's choice, or why the choice is not possible.
fn apply_choice(
    manifest: &BotManifest,
    provider: &str,
    model: Option<&str>,
    effort: Option<ReasoningEffort>,
    installed: &[String],
    catalog: &ModelCatalog,
) -> Result<BotManifest> {
    let invalid = |msg: String| DesktopError::InvalidArgument(msg);
    let model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| validate_model_id(m).map(ToOwned::to_owned))
        .transpose()
        .map_err(invalid)?;
    let current = BotProvider::of(manifest);
    let mut next = manifest.clone();

    if let Some(api_provider) = provider.strip_prefix("api:") {
        // The selector keeps an API Bot on its provider; it does not move a Bot to an API.
        if current.id() != provider {
            return Err(invalid(format!(
                "this Bot does not run on `{provider}`. Change `harness` in the Bot editor to \
                 move it to an API provider."
            )));
        }
        let model = model.ok_or_else(|| invalid("an API provider needs a model".to_owned()))?;
        next.harness = format!("api:{api_provider}/{model}");
        parse_api_harness_spec(&next.harness).map_err(|e| invalid(e.to_string()))?;
        next.model = None;
        next.effort = None;
        return Ok(next);
    }

    let kind = CLI_KINDS
        .into_iter()
        .find(|kind| cli_id(*kind) == provider)
        .ok_or_else(|| invalid(format!("unknown provider `{provider}`")))?;
    let same_provider = matches!(current, BotProvider::Cli(k) if k == kind);
    if !same_provider {
        // A Bot on a CLI that is not installed fails on its first message.
        if !installed.iter().any(|name| name == provider) {
            return Err(invalid(format!(
                "`{provider}` is not installed. Install the {} CLI first.",
                cli_label(kind)
            )));
        }
        next.harness = provider.to_owned();
    }
    let cli_list = catalog.models_for_cli(kind);
    let resolved_model = model
        .or_else(|| cli_list.first().map(|m| m.id.clone()))
        .ok_or_else(|| invalid(format!("no models available for `{provider}`")))?;
    // A listed model takes only its own levels; unset or unsupported levels fall back to its default.
    let effort = match find_cli_model_in(&cli_list, &resolved_model) {
        Some(listed) => effort
            .filter(|level| listed.efforts.contains(level))
            .or_else(|| default_cli_effort_in(&cli_list, &resolved_model)),
        None => effort.or_else(|| default_cli_effort_in(&cli_list, &resolved_model)),
    };
    next.model = Some(resolved_model);
    next.effort = effort;
    Ok(next)
}

/// Sets the provider, model and reasoning level of a Bot on behalf of `caller`.
///
/// `model = None` and `effort = None` mean the provider's own default. See the module text for
/// the trust rules.
#[allow(clippy::too_many_arguments)]
pub async fn bot_set_model_impl(
    state: &DesktopHostState,
    caller: &IpcCaller,
    bot_id: &str,
    project_id: Option<&str>,
    provider: &str,
    model: Option<&str>,
    effort: Option<ReasoningEffort>,
    installed: &[String],
) -> Result<BotModelView> {
    let (bid, pid, rec) = find_bot_record(state, bot_id, project_id).await?;
    let pending = || {
        DesktopError::InvalidArgument(
            "This Bot's bot.toml waits for your approval. Approve or reject it first, then \
             change the model."
                .to_owned(),
        )
    };
    if rec.trust_status == StoredTrustStatus::PendingConfigTrust {
        return Err(pending());
    }
    let bot_toml = PathBuf::from(&rec.workspace_path).join("bot.toml");
    if !matches!(
        ConfigTrustVerifier::verify_file(&state.db, &bot_toml).await?,
        TrustStatus::Trusted { .. }
    ) {
        return Err(pending());
    }

    // The approved file on disk is what changes, not the copy in the database.
    let files = bot_read_workspace_impl(
        state,
        bid.as_str().to_owned(),
        pid.as_ref().map(|p| p.as_str().to_owned()),
    )
    .await?;
    let next = apply_choice(
        &files.manifest,
        provider,
        model,
        effort,
        installed,
        &state.model_catalog,
    )?;
    if next == files.manifest {
        return Ok(view_of(bid, pid, &next, installed, &state.model_catalog));
    }

    let saved = bot_save_workspace_as(
        state,
        caller,
        bid.as_str().to_owned(),
        pid.as_ref().map(|p| p.as_str().to_owned()),
        next.clone(),
        files.soul_md,
        files.agents_md,
    )
    .await?;
    let mut view = view_of(bid, pid, &next, installed, &state.model_catalog);
    view.pending_config_trust = saved.pending_config_trust;
    view.pending_reason = saved.pending_reason;
    Ok(view)
}

/// Current model catalog status (Providers & Sign-in settings page only).
pub fn providers_models_status_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<ModelCatalogStatus> {
    ensure_trusted_providers_caller(caller_window_label)?;
    Ok(state.model_catalog.status())
}

/// Reloads available models from all installed agent CLIs and signed-in API providers
/// (Providers & Sign-in settings page only).
pub async fn providers_refresh_models_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<ModelCatalogStatus> {
    ensure_trusted_providers_caller(caller_window_label)?;
    let sync_global = state.agent_runtime.is_some();
    Ok(state
        .model_catalog
        .refresh_all(&state.providers, sync_global)
        .await)
}

/// Emits [`EVENT_MODELS_UPDATED`] to the main skin window and Settings window.
pub fn emit_models_updated(app: &AppHandle, status: &ModelCatalogStatus) {
    let _ = app.emit_to(
        EventTarget::webview_window(MAIN_SKIN_WINDOW_LABEL),
        EVENT_MODELS_UPDATED,
        status,
    );
    let _ = app.emit_to(
        EventTarget::webview_window(TRUSTED_WINDOW_SETTINGS),
        EVENT_MODELS_UPDATED,
        status,
    );
}

/// Current model catalog status (Providers & Sign-in settings page only).
#[tauri::command(rename_all = "snake_case")]
pub async fn providers_models_status(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<ModelCatalogStatus> {
    providers_models_status_impl(state.inner(), &caller_label(&window))
}

/// Reloads available models from installed CLIs and signed-in APIs (Providers & Sign-in only).
#[tauri::command(rename_all = "snake_case")]
pub async fn providers_refresh_models(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, DesktopHostState>,
) -> Result<ModelCatalogStatus> {
    let status = providers_refresh_models_impl(state.inner(), &caller_label(&window)).await?;
    emit_models_updated(&app, &status);
    Ok(status)
}

/// What a Bot runs and what it can run (the chat composer's model selector).
#[tauri::command(rename_all = "snake_case")]
pub async fn bot_model_options(
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
) -> Result<BotModelView> {
    bot_model_options_impl(
        state.inner(),
        &bot_id,
        project_id.as_deref(),
        &installed_clis(),
    )
    .await
}

/// Sets the provider, model and reasoning level of a Bot (the chat composer's model selector).
#[tauri::command(rename_all = "snake_case")]
pub async fn bot_set_model(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
    project_id: Option<String>,
    provider: String,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
) -> Result<BotModelView> {
    let caller = classify_ipc_caller(state.inner(), window.label());
    let view = bot_set_model_impl(
        state.inner(),
        &caller,
        &bot_id,
        project_id.as_deref(),
        &provider,
        model.as_deref(),
        effort,
        &installed_clis(),
    )
    .await?;
    Ok(view)
}
