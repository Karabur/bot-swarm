//! First run and the welcome view (review-3 U21).
//!
//! On a fresh install Core seeds a starter Project and, when an agent CLI is installed, two
//! starter Bots that use it: Crewmate, the coordinator, and a reviewer. An older install without
//! a coordinator gets Crewmate on the next start (not attached to any Project). Nothing is
//! seeded silently anymore: every write error is kept in
//! `~/.bot-swarm/onboarding.json`, and the trusted Providers window shows a welcome view that
//! explains Projects, Bots and Sessions, shows which agent CLIs are installed and signed in, and
//! lets the user pick the harness of the starter Bots. A Bot is never seeded with a harness that
//! is not installed, so the first message cannot fail on a missing `claude`.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{
    bot_read_workspace_impl, bot_save_workspace_impl, desktop_workflow_dirs,
    project_save_manifest_impl, require_window_label,
};
use crate::state::DesktopHostState;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_PROVIDERS};
use crate::LEGACY_INVALID_SAMPLE_WORKFLOW_YAML;
use crate::{FIRST_RUN_SAMPLE_WORKFLOW_FILE, FIRST_RUN_SAMPLE_WORKFLOW_YAML};
use bs_core::{
    CREWMATE_AGENTS_MD, CREWMATE_BOT_ID, CREWMATE_NAME, CREWMATE_ROLE, CREWMATE_SOUL_MD,
};
use bs_plugins::register_workflows_catalog;
use bs_proto::{BotManifest, ProjectId, ProjectManifest};
use bs_runtime::{ProviderId, ProviderStatus};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::{State, WebviewWindow};

/// The starter Project every fresh install gets.
pub const STARTER_PROJECT_ID: &str = "proj_workspace";
/// A starter Bot.
struct StarterBot {
    bot_id: &'static str,
    name: &'static str,
    role: &'static str,
    soul_md: &'static str,
    agents_md: &'static str,
    max_concurrent_sessions: usize,
    coordinator: bool,
}

/// The starter Bots: Crewmate, the coordinator, and a reviewer.
const STARTER_BOTS: [StarterBot; 2] = [
    StarterBot {
        bot_id: CREWMATE_BOT_ID,
        name: CREWMATE_NAME,
        role: CREWMATE_ROLE,
        soul_md: CREWMATE_SOUL_MD,
        agents_md: CREWMATE_AGENTS_MD,
        max_concurrent_sessions: bs_proto::DEFAULT_MAX_CONCURRENT_SESSIONS,
        coordinator: true,
    },
    StarterBot {
        bot_id: "bot_reviewer",
        name: "Code Reviewer",
        role: "Verification & Security",
        soul_md: "# Code Reviewer\n\nVerify invariants, sandboxing, and test coverage.\n",
        agents_md: "# Operating Guidelines\n\nCheck diffs carefully before recommending merge.\n",
        max_concurrent_sessions: 2,
        coordinator: false,
    },
];

/// Agent CLIs the welcome view offers, in order of preference.
const CLI_PROVIDERS: [ProviderId; 4] = [
    ProviderId::Claude,
    ProviderId::Codex,
    ProviderId::Agy,
    ProviderId::Grok,
];

/// One harness the user can pick in the welcome view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessChoice {
    /// `bot.toml` `harness` value (`claude`, `codex`, `agy`).
    pub harness: String,
    pub label: String,
    /// The CLI was found on the search path.
    pub installed: bool,
    pub version: Option<String>,
    /// Bot Swarm holds a credential for it (a CLI signed in on its own may still work).
    pub signed_in: bool,
}

impl HarnessChoice {
    /// The welcome-view entry of one CLI provider.
    pub fn from_status(status: &ProviderStatus) -> Option<Self> {
        let harness = status.provider.cli_binary()?;
        Some(Self {
            harness: harness.to_owned(),
            label: status.display_name.clone(),
            installed: status.installed,
            version: status.version.clone(),
            signed_in: status.signed_in,
        })
    }
}

/// The harness the starter Bots get without asking: an installed CLI, signed-in ones first.
/// `None` when no agent CLI is installed (the Bots then wait for the user's pick).
pub fn default_harness(choices: &[HarnessChoice]) -> Option<String> {
    choices
        .iter()
        .find(|c| c.installed && c.signed_in)
        .or_else(|| choices.iter().find(|c| c.installed))
        .map(|c| c.harness.clone())
}

/// What happened on first run, kept in `~/.bot-swarm/onboarding.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingRecord {
    /// The user finished or skipped the welcome view.
    #[serde(default)]
    pub completed: bool,
    /// Harness the starter Bots were seeded with; `None` when no CLI was installed.
    #[serde(default)]
    pub seeded_harness: Option<String>,
    /// Starter Bots that exist.
    #[serde(default)]
    pub seeded_bots: Vec<String>,
    /// Every first-run step that failed, in words.
    #[serde(default)]
    pub errors: Vec<String>,
}

fn record_path(state: &DesktopHostState) -> PathBuf {
    state.paths.home_dir().join("onboarding.json")
}

/// Reads the onboarding record; `None` for installs from before it existed.
pub fn read_record(state: &DesktopHostState) -> Option<OnboardingRecord> {
    let text = fs::read_to_string(record_path(state)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_record(state: &DesktopHostState, record: &OnboardingRecord) -> Result<()> {
    let text = serde_json::to_string_pretty(record)?;
    fs::write(record_path(state), text)?;
    Ok(())
}

/// Installed / signed-in state of every agent CLI.
pub async fn harness_choices(state: &DesktopHostState) -> Vec<HarnessChoice> {
    let mut out = Vec::new();
    for provider in CLI_PROVIDERS {
        let status = state.providers.status(provider).await;
        out.extend(HarnessChoice::from_status(&status));
    }
    out
}

/// Seeds the sample workflow and, on a fresh install, the starter Project and Bots.
///
/// Returns the onboarding record when this run was a first run (and writes it), else `None`.
/// Errors do not stop start-up, but each is logged and recorded for the welcome view.
pub async fn bootstrap_first_run_workspace(
    state: &DesktopHostState,
    choices: &[HarnessChoice],
) -> Option<OnboardingRecord> {
    let mut errors = Vec::new();
    let workflow_dirs = desktop_workflow_dirs(state);
    if let Some(workflows_dir) = workflow_dirs.first() {
        if let Err(err) = fs::create_dir_all(workflows_dir) {
            errors.push(format!(
                "Could not create {}: {err}",
                workflows_dir.display()
            ));
        }
        let sample_wf = workflows_dir.join(FIRST_RUN_SAMPLE_WORKFLOW_FILE);
        let needs_write = match fs::read_to_string(&sample_wf) {
            Ok(existing) => existing == LEGACY_INVALID_SAMPLE_WORKFLOW_YAML,
            Err(_) => !sample_wf.exists(),
        };
        if needs_write {
            if let Err(err) = fs::write(&sample_wf, FIRST_RUN_SAMPLE_WORKFLOW_YAML) {
                errors.push(format!(
                    "Could not write the sample workflow {}: {err}",
                    sample_wf.display()
                ));
            }
        }
    }
    if let Err(err) = register_workflows_catalog(&state.registry, workflow_dirs) {
        errors.push(format!("Could not load the Workflows catalog: {err}"));
    }

    let has_projects = state
        .db
        .projects()
        .list_projects()
        .await
        .map(|p| !p.is_empty())
        .unwrap_or(true);
    let has_bots = state
        .db
        .bots()
        .list_all_bots()
        .await
        .map(|b| !b.is_empty())
        .unwrap_or(true);
    if has_projects || has_bots {
        // Every node has a coordinator: an install from before Crewmate gets it now.
        if let Some(harness) = default_harness(choices) {
            if let Err(err) = ensure_crewmate(state, &harness).await {
                errors.push(format!("Could not create Crewmate: {err}"));
            }
        }
        for err in &errors {
            tracing::warn!(error = %err, "start-up seeding step failed");
        }
        return None;
    }

    if let Err(err) = project_save_manifest_impl(
        state,
        None,
        ProjectManifest {
            icon: None,
            project_id: ProjectId::new(STARTER_PROJECT_ID),
            name: "Bot Swarm Workspace".to_owned(),
            bots: Vec::new(),
            context: Vec::new(),
        },
    )
    .await
    {
        errors.push(format!("Could not create the starter Project: {err}"));
    }

    let mut record = OnboardingRecord {
        errors,
        ..OnboardingRecord::default()
    };
    // Never seed a Bot with a harness that is not installed: it would fail on first use.
    if let Some(harness) = default_harness(choices) {
        seed_starter_bots(state, &harness, &mut record).await;
    }
    for err in &record.errors {
        tracing::warn!(error = %err, "first-run step failed");
    }
    if let Err(err) = write_record(state, &record) {
        tracing::warn!(error = %err, "could not write onboarding.json");
    }
    Some(record)
}

/// Creates the starter Bots with `harness`, or switches existing ones to it. They are global
/// Bots (`<home>/bots/<slug>`) attached to the starter Project.
async fn seed_starter_bots(state: &DesktopHostState, harness: &str, record: &mut OnboardingRecord) {
    record.seeded_bots.clear();
    for StarterBot {
        bot_id,
        name,
        role,
        soul_md: soul,
        agents_md: agents,
        max_concurrent_sessions: max,
        coordinator,
    } in STARTER_BOTS
    {
        // Keep the user's SOUL.md / AGENTS.md / triggers when the Bot exists already.
        let existing = bot_read_workspace_impl(
            state,
            bot_id.to_owned(),
            Some(STARTER_PROJECT_ID.to_owned()),
        )
        .await
        .ok();
        let (manifest, soul_md, agents_md) = match existing {
            Some(view) => (
                BotManifest {
                    harness: harness.to_owned(),
                    ..view.manifest
                },
                view.soul_md,
                view.agents_md,
            ),
            None => (
                BotManifest {
                    id: None,
                    name: name.to_owned(),
                    role: Some(role.to_owned()),
                    harness: harness.to_owned(),
                    max_concurrent_sessions: max,
                    triggers: Vec::new(),
                    allowed_secrets: Vec::new(),
                    cli_mode: None,
                    model: None,
                    effort: None,
                    coordinator,
                },
                soul.to_owned(),
                agents.to_owned(),
            ),
        };
        match bot_save_workspace_impl(
            state,
            bot_id.to_owned(),
            Some(STARTER_PROJECT_ID.to_owned()),
            manifest,
            soul_md,
            agents_md,
        )
        .await
        {
            Ok(_) => record.seeded_bots.push(bot_id.to_owned()),
            Err(err) => record.errors.push(format!(
                "Could not create the starter Bot `{bot_id}`: {err}"
            )),
        }
    }
    record.seeded_harness = Some(harness.to_owned());
}

/// Creates Crewmate with `harness` when this node has no coordinator (see
/// [`bs_runtime::ensure_coordinator`]).
async fn ensure_crewmate(state: &DesktopHostState, harness: &str) -> Result<()> {
    let host = bs_runtime::BotHost {
        db: &state.db,
        scheduler: &state.scheduler,
        world_hub: &state.world_hub,
        paths: &state.paths,
    };
    if let Some(bot_id) = bs_runtime::ensure_coordinator(host, harness, None)
        .await
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?
    {
        tracing::info!(%bot_id, harness, "created Crewmate, the coordinator");
    }
    Ok(())
}

/// What the welcome view shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingView {
    /// Show the welcome view: a first run that the user has not finished or skipped.
    pub show_welcome: bool,
    pub record: OnboardingRecord,
    pub harnesses: Vec<HarnessChoice>,
}

/// The welcome view's data.
pub async fn onboarding_status_impl(state: &DesktopHostState) -> Result<OnboardingView> {
    let record = read_record(state);
    Ok(OnboardingView {
        show_welcome: record.as_ref().is_some_and(|r| !r.completed),
        record: record.unwrap_or_default(),
        harnesses: harness_choices(state).await,
    })
}

/// Seeds the starter Bots with `harness` (or switches them to it) and finishes onboarding.
/// The harness must be an installed agent CLI.
pub async fn onboarding_choose_harness_impl(
    state: &DesktopHostState,
    harness: &str,
    choices: &[HarnessChoice],
) -> Result<OnboardingRecord> {
    let choice = choices
        .iter()
        .find(|c| c.harness == harness)
        .ok_or_else(|| DesktopError::InvalidArgument(format!("unknown harness `{harness}`")))?;
    if !choice.installed {
        return Err(DesktopError::InvalidArgument(format!(
            "`{harness}` is not installed. Install the {} CLI first, then pick it again.",
            choice.label
        )));
    }
    let mut record = read_record(state).unwrap_or_default();
    record.errors.clear();
    seed_starter_bots(state, harness, &mut record).await;
    record.completed = record.errors.is_empty();
    write_record(state, &record)?;
    Ok(record)
}

/// Marks onboarding as done without changing anything.
pub fn onboarding_dismiss_impl(state: &DesktopHostState) -> Result<OnboardingRecord> {
    let mut record = read_record(state).unwrap_or_default();
    record.completed = true;
    write_record(state, &record)?;
    Ok(record)
}

/// Welcome-view data; only the trusted Providers window may read it.
#[tauri::command(rename_all = "snake_case")]
pub async fn onboarding_status(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<OnboardingView> {
    require_window_label(&caller_label(&window), TRUSTED_WINDOW_PROVIDERS)?;
    onboarding_status_impl(state.inner()).await
}

/// Picks the starter Bots' harness from the welcome view (trusted Providers window only).
#[tauri::command(rename_all = "snake_case")]
pub async fn onboarding_choose_harness(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    harness: String,
) -> Result<OnboardingRecord> {
    require_window_label(&caller_label(&window), TRUSTED_WINDOW_PROVIDERS)?;
    let choices = harness_choices(state.inner()).await;
    onboarding_choose_harness_impl(state.inner(), &harness, &choices).await
}

/// Closes the welcome view for good (trusted Providers window only).
#[tauri::command(rename_all = "snake_case")]
pub async fn onboarding_dismiss(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<OnboardingRecord> {
    require_window_label(&caller_label(&window), TRUSTED_WINDOW_PROVIDERS)?;
    onboarding_dismiss_impl(state.inner())
}
