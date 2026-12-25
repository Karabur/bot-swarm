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
    bot_read_workspace_impl, bot_save_workspace_as, classify_ipc_caller, find_bot_record, IpcCaller,
};
use crate::state::DesktopHostState;
use bs_harnesses::{
    cli_models, default_cli_effort, default_cli_model, find_cli_model, parse_api_harness_spec,
    parse_cli_harness_spec, validate_model_id, CliHarnessKind,
};
use bs_proto::{BotId, BotManifest, ProjectId, ReasoningEffort};
use bs_storage::{ConfigTrustVerifier, StoredTrustStatus, TrustStatus};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{State, WebviewWindow};

/// The CLI providers the selector offers, in the order of its row of providers.
const CLI_KINDS: [CliHarnessKind; 3] = [
    CliHarnessKind::Claude,
    CliHarnessKind::Codex,
    CliHarnessKind::Agy,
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
    }
}

const fn cli_label(kind: CliHarnessKind) -> &'static str {
    match kind {
        CliHarnessKind::Claude => "Claude",
        CliHarnessKind::Codex => "Codex",
        CliHarnessKind::Agy => "Antigravity",
    }
}

fn api_label(provider: &str) -> String {
    match provider {
        "anthropic" => "Anthropic API".to_owned(),
        "openai" => "OpenAI API".to_owned(),
        "gemini" => "Gemini API".to_owned(),
        "ollama" => "Ollama".to_owned(),
        other => format!("{other} API"),
    }
}

/// The agent CLIs found on the search path (`claude`, `codex`, `agy`).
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
        if let Some(rest) = harness.strip_prefix("api:") {
            if let Some((provider, model)) = rest.split_once('/') {
                if parse_api_harness_spec(harness).is_ok() {
                    return Self::Api {
                        provider: provider.to_owned(),
                        model: model.to_owned(),
                    };
                }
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
) -> BotModelView {
    let current = BotProvider::of(manifest);
    let mut providers: Vec<ModelProviderView> = CLI_KINDS
        .into_iter()
        .map(|kind| ModelProviderView {
            id: cli_id(kind).to_owned(),
            label: cli_label(kind).to_owned(),
            installed: installed.iter().any(|name| name == cli_id(kind)),
            custom_models: true,
            models: cli_models(kind)
                .iter()
                .map(|m| ModelChoiceView {
                    id: m.id.to_owned(),
                    label: m.label.to_owned(),
                    efforts: m.efforts.to_vec(),
                })
                .collect(),
        })
        .collect();
    let (model, effort) = match &current {
        BotProvider::Cli(kind) => {
            let model = manifest
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| default_cli_model(*kind).id.to_owned());
            let effort = match manifest.effort {
                Some(level) => match find_cli_model(*kind, &model) {
                    Some(listed) if listed.efforts.contains(&level) => Some(level),
                    Some(_) => default_cli_effort(*kind, &model),
                    None => Some(level),
                },
                None => default_cli_effort(*kind, &model),
            };
            (Some(model), effort)
        }
        BotProvider::Api { provider, model } => {
            // The API provider the Bot is on, with its one known model.
            providers.push(ModelProviderView {
                id: format!("api:{provider}"),
                label: api_label(provider),
                installed: true,
                custom_models: true,
                models: vec![ModelChoiceView {
                    id: model.clone(),
                    label: model.clone(),
                    efforts: Vec::new(),
                }],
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
    let mut view = view_of(bid, pid, &rec.manifest, installed);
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
    let resolved_model = model.unwrap_or_else(|| default_cli_model(kind).id.to_owned());
    // A listed model takes only its own levels; unset or unsupported levels fall back to its default.
    let effort = match find_cli_model(kind, &resolved_model) {
        Some(listed) => effort
            .filter(|level| listed.efforts.contains(level))
            .or_else(|| default_cli_effort(kind, &resolved_model)),
        None => effort.or_else(|| default_cli_effort(kind, &resolved_model)),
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
    let next = apply_choice(&files.manifest, provider, model, effort, installed)?;
    if next == files.manifest {
        return Ok(view_of(bid, pid, &next, installed));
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
    let mut view = view_of(bid, pid, &next, installed);
    view.pending_config_trust = saved.pending_config_trust;
    view.pending_reason = saved.pending_reason;
    Ok(view)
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
