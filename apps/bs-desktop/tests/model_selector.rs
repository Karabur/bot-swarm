//! The chat composer's model selector: `bot_model_options` and `bot_set_model`.
//!
//! All tests run headlessly in `TempDir`; no OS windows, no real `~/.bot-swarm`, no agent CLI.

use anyhow::Result;
use bs_desktop::ipc_commands::{bot_read_workspace_impl, bot_save_workspace_as, IpcCaller};
use bs_desktop::model_commands::{bot_model_options_impl, bot_set_model_impl};
use bs_desktop::state::{AckTestExecutor, DesktopHostState, DEFAULT_SKIN_ID};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_proto::{BotId, BotManifest, ReasoningEffort};
use bs_storage::{AppPaths, StoredTrustStatus};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const BOT: &str = "bot_main";

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    let skin = paths.packages_bundled_dir().join(DEFAULT_SKIN_ID);
    fs::create_dir_all(&skin)?;
    fs::write(
        skin.join("manifest.toml"),
        format!(
            "id = \"{DEFAULT_SKIN_ID}\"\nname = \"Classic\"\nkind = \"skin\"\nversion = \"1.0.0\"\n\
             api_version = 1\nentry = \"index.html\"\n"
        ),
    )?;
    fs::write(skin.join("index.html"), "<html></html>")?;
    Ok(DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

fn manifest(harness: &str) -> BotManifest {
    BotManifest {
        id: None,
        name: "Main".to_owned(),
        role: None,
        harness: harness.to_owned(),
        max_concurrent_sessions: 2,
        triggers: Vec::new(),
        allowed_secrets: vec!["github_token".to_owned()],
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    }
}

/// Creates the Bot as Core does; returns the path of its `bot.toml`.
async fn seed_bot(state: &DesktopHostState, harness: &str) -> Result<PathBuf> {
    let saved = bot_save_workspace_as(
        state,
        &IpcCaller::Core,
        BOT.to_owned(),
        None,
        manifest(harness),
        "# Soul\n".to_owned(),
        "# Agents\n".to_owned(),
    )
    .await?;
    assert!(!saved.pending_config_trust);
    Ok(PathBuf::from(saved.workspace_path).join("bot.toml"))
}

fn installed(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

/// The skin of the main window: trusted UI. Core builds the file from the model choice.
fn first_party() -> IpcCaller {
    IpcCaller::Skin {
        skin_id: DEFAULT_SKIN_ID.to_owned(),
    }
}

async fn stored_manifest(state: &DesktopHostState) -> Result<BotManifest> {
    Ok(bot_read_workspace_impl(state, BOT.to_owned(), None)
        .await?
        .manifest)
}

#[tokio::test(flavor = "multi_thread")]
async fn options_show_the_bot_choice_and_every_cli_provider() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "claude").await?;

    let view = bot_model_options_impl(&state, BOT, None, &installed(&["claude"])).await?;
    assert_eq!(view.bot_id, BotId::new(BOT));
    assert_eq!(view.provider, "claude");
    assert_eq!(view.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(view.effort, Some(ReasoningEffort::Medium));
    assert!(!view.pending_config_trust);
    let ids: Vec<&str> = view.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["claude", "codex", "agy", "grok"]);
    let installed_ids: Vec<&str> = view
        .providers
        .iter()
        .filter(|p| p.installed)
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(installed_ids, ["claude"]);
    for provider in &view.providers {
        assert!(!provider.models.is_empty(), "{}", provider.id);
        assert!(provider.custom_models);
    }
    let fable = view.providers[0]
        .models
        .iter()
        .find(|m| m.id == "claude-fable-5-2")
        .expect("Claude Fable 5.2 is listed");
    assert_eq!(fable.label, "Claude Fable 5.2");
    assert_eq!(fable.efforts, ReasoningEffort::ALL);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_choice_is_saved_in_bot_toml_and_keeps_the_other_settings() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let bot_toml = seed_bot(&state, "claude").await?;
    let clis = installed(&["claude"]);

    let view = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "claude",
        Some(" claude-fable-5-2 "),
        Some(ReasoningEffort::High),
        &clis,
    )
    .await?;
    assert_eq!(view.provider, "claude");
    assert_eq!(view.model.as_deref(), Some("claude-fable-5-2"));
    assert_eq!(view.effort, Some(ReasoningEffort::High));
    assert!(!view.pending_config_trust);

    let text = fs::read_to_string(&bot_toml)?;
    assert!(text.contains("model = \"claude-fable-5-2\""), "{text}");
    assert!(text.contains("effort = \"high\""), "{text}");
    let stored = stored_manifest(&state).await?;
    assert_eq!(
        stored,
        BotManifest {
            id: stored.id.clone(),
            model: Some("claude-fable-5-2".to_owned()),
            effort: Some(ReasoningEffort::High),
            ..manifest("claude")
        }
    );
    // The scheduler and the next turn read the record.
    let rec = state
        .db
        .bots()
        .get_bot(None, &BotId::new(BOT))
        .await?
        .expect("bot");
    assert_eq!(rec.trust_status, StoredTrustStatus::Trusted);
    assert_eq!(rec.manifest.model.as_deref(), Some("claude-fable-5-2"));
    assert_eq!(
        bot_model_options_impl(&state, BOT, None, &clis).await?,
        view
    );

    // Passing `None` resolves to the provider's concrete default model and effort.
    let view = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "claude",
        None,
        None,
        &clis,
    )
    .await?;
    assert_eq!(
        (view.model.as_deref(), view.effort),
        (Some("claude-opus-5-5"), Some(ReasoningEffort::Medium))
    );
    let text = fs::read_to_string(&bot_toml)?;
    assert!(text.contains("model = \"claude-opus-5-5\""), "{text}");
    assert!(text.contains("effort = \"medium\""), "{text}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listed_model_takes_only_its_own_levels_and_a_typed_model_any() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "agy").await?;
    let clis = installed(&["agy"]);
    let set = |model: &'static str, effort| {
        let state = &state;
        let clis = &clis;
        async move {
            bot_set_model_impl(
                state,
                &first_party(),
                BOT,
                None,
                "agy",
                Some(model),
                effort,
                clis,
            )
            .await
        }
    };

    // Gemini 4 Carbon has no `max` level: falls back to its default level (`medium`).
    let view = set("gemini-4-carbon", Some(ReasoningEffort::Max)).await?;
    assert_eq!(view.model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(view.effort, Some(ReasoningEffort::Medium));
    // Orchestrator has no effort levels at all.
    let view = set("gemini-pro-orchestrator", Some(ReasoningEffort::High)).await?;
    assert_eq!(view.model.as_deref(), Some("gemini-pro-orchestrator"));
    assert_eq!(view.effort, None);
    let view = set("gemini-4-carbon", Some(ReasoningEffort::High)).await?;
    assert_eq!(view.effort, Some(ReasoningEffort::High));
    // A model that is not in the list is the user's own choice.
    let view = set("gemini-5-preview", Some(ReasoningEffort::Max)).await?;
    assert_eq!(view.model.as_deref(), Some("gemini-5-preview"));
    assert_eq!(view.effort, Some(ReasoningEffort::Max));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_name_that_could_be_an_option_is_refused() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "claude").await?;
    for bad in ["--dangerously-skip-permissions", "opus --resume x", "a;b"] {
        let err = bot_set_model_impl(
            &state,
            &first_party(),
            BOT,
            None,
            "claude",
            Some(bad),
            None,
            &installed(&["claude"]),
        )
        .await
        .expect_err(bad);
        assert!(err.to_string().contains("not a model name"), "{err}");
    }
    assert_eq!(stored_manifest(&state).await?.model, None);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn another_provider_must_be_installed_and_starts_from_its_defaults() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "cli:claude").await?;

    let err = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "codex",
        None,
        None,
        &installed(&["claude"]),
    )
    .await
    .expect_err("codex is not installed");
    assert!(err.to_string().contains("not installed"), "{err}");
    assert!(bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "gpt",
        None,
        None,
        &installed(&["claude"])
    )
    .await
    .is_err());
    // The same provider keeps the harness as the user wrote it, installed or not.
    bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "claude",
        Some("claude-opus-5-5"),
        None,
        &[],
    )
    .await?;
    assert_eq!(stored_manifest(&state).await?.harness, "cli:claude");

    let view = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "codex",
        Some("gpt-6.2-sol"),
        Some(ReasoningEffort::Xhigh),
        &installed(&["claude", "codex"]),
    )
    .await?;
    assert_eq!(view.provider, "codex");
    let stored = stored_manifest(&state).await?;
    assert_eq!(stored.harness, "codex");
    assert_eq!(stored.model.as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(stored.effort, Some(ReasoningEffort::Xhigh));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_api_bot_keeps_its_provider_and_names_the_model_in_the_harness() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "api:anthropic/claude-sonnet-5-5").await?;
    let clis = installed(&["claude"]);

    let view = bot_model_options_impl(&state, BOT, None, &clis).await?;
    assert_eq!(view.provider, "api:anthropic");
    assert_eq!(view.model.as_deref(), Some("claude-sonnet-5-5"));
    let api = view.providers.last().expect("the API provider is listed");
    assert_eq!(
        (api.id.as_str(), api.label.as_str()),
        ("api:anthropic", "Anthropic API")
    );
    assert_eq!(api.models[0].id, "claude-sonnet-5-5");
    assert!(api.models[0].efforts.is_empty());

    let view = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "api:anthropic",
        Some("claude-opus-5-5"),
        Some(ReasoningEffort::High),
        &clis,
    )
    .await?;
    assert_eq!(view.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(view.effort, None);
    let stored = stored_manifest(&state).await?;
    assert_eq!(stored.harness, "api:anthropic/claude-opus-5-5");
    assert_eq!((stored.model, stored.effort), (None, None));

    // Not to another API provider, and not without a model.
    for (provider, model) in [("api:openai", Some("gpt-6")), ("api:anthropic", None)] {
        assert!(bot_set_model_impl(
            &state,
            &first_party(),
            BOT,
            None,
            provider,
            model,
            None,
            &clis
        )
        .await
        .is_err());
    }
    // Back to a CLI is a normal provider change.
    let view = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "claude",
        None,
        None,
        &clis,
    )
    .await?;
    assert_eq!(view.provider, "claude");
    assert_eq!(view.providers.len(), 4);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn grok_cli_and_xai_api_work_in_the_model_selector() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "grok").await?;
    let clis = installed(&["grok"]);

    let view = bot_model_options_impl(&state, BOT, None, &clis).await?;
    assert_eq!(view.provider, "grok");
    assert_eq!(view.model.as_deref(), Some("grok-4.6"));
    assert_eq!(view.effort, Some(ReasoningEffort::Medium));

    let view = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "grok",
        Some("grok-4.5"),
        Some(ReasoningEffort::High),
        &clis,
    )
    .await?;
    assert_eq!(view.provider, "grok");
    assert_eq!(view.model.as_deref(), Some("grok-4.5"));
    assert_eq!(view.effort, Some(ReasoningEffort::High));

    seed_bot(&state, "api:xai/grok-4.6").await?;
    let view = bot_model_options_impl(&state, BOT, None, &clis).await?;
    assert_eq!(view.provider, "api:xai");
    assert_eq!(view.model.as_deref(), Some("grok-4.6"));
    let api = view.providers.last().expect("xai api provider");
    assert_eq!(
        (api.id.as_str(), api.label.as_str()),
        ("api:xai", "xAI API")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skin_choice_is_saved_at_once_but_a_pending_file_blocks_it() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let bot_toml = seed_bot(&state, "claude").await?;
    let clis = installed(&["claude"]);
    let skin = IpcCaller::Skin {
        skin_id: "acme.neon".to_owned(),
    };

    // The skin is trusted UI: Core builds the file from the choice and approves it.
    let view = bot_set_model_impl(
        &state,
        &skin,
        BOT,
        None,
        "claude",
        Some("claude-haiku-5-5"),
        None,
        &clis,
    )
    .await?;
    assert!(!view.pending_config_trust);
    assert_eq!(
        stored_manifest(&state).await?.model.as_deref(),
        Some("claude-haiku-5-5")
    );

    // A Bot editor save from a window outside Bot Swarm's UI waits; while it waits, no model
    // change goes through.
    let files = bot_read_workspace_impl(&state, BOT.to_owned(), None).await?;
    let mut manifest = files.manifest.clone();
    manifest.name = "Renamed".to_owned();
    let saved = bot_save_workspace_as(
        &state,
        &IpcCaller::UnknownWindow {
            label: "popup".to_owned(),
        },
        BOT.to_owned(),
        None,
        manifest,
        files.soul_md,
        files.agents_md,
    )
    .await?;
    assert!(saved.pending_config_trust);
    let waiting = fs::read_to_string(&bot_toml)?;
    let err = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "claude",
        Some("claude-opus-5-5"),
        None,
        &clis,
    )
    .await
    .expect_err("pending config");
    assert!(err.to_string().contains("waits for your approval"), "{err}");
    assert_eq!(fs::read_to_string(&bot_toml)?, waiting);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outside_edit_is_never_approved_together_with_a_model_change() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let bot_toml = seed_bot(&state, "claude").await?;

    // Somebody adds a secret to the file outside Bot Swarm. The watcher may not have seen it.
    let edited = fs::read_to_string(&bot_toml)?.replace(
        "allowed_secrets = [\"github_token\"]",
        "allowed_secrets = [\"github_token\", \"prod_db_password\"]",
    );
    assert!(edited.contains("prod_db_password"), "{edited}");
    fs::write(&bot_toml, &edited)?;

    let err = bot_set_model_impl(
        &state,
        &first_party(),
        BOT,
        None,
        "claude",
        Some("claude-opus-5-5"),
        None,
        &installed(&["claude"]),
    )
    .await
    .expect_err("the edited file is not approved");
    assert!(err.to_string().contains("waits for your approval"), "{err}");
    // The file is as the outside edit left it: not rewritten, not approved.
    assert_eq!(fs::read_to_string(&bot_toml)?, edited);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn reloaded_models_in_catalog_update_options_and_default_model() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_bot(&state, "claude").await?;

    state.model_catalog.set_cli_models(
        bs_harnesses::CliHarnessKind::Claude,
        vec![
            bs_harnesses::CliModelEntry {
                id: "claude-opus-5-6".to_owned(),
                label: "Claude Opus 5.6".to_owned(),
                efforts: ReasoningEffort::ALL.to_vec(),
                effort_in_id: None,
            },
            bs_harnesses::CliModelEntry {
                id: "claude-sonnet-5-5".to_owned(),
                label: "Claude Sonnet 5.5".to_owned(),
                efforts: ReasoningEffort::ALL.to_vec(),
                effort_in_id: None,
            },
        ],
        bs_runtime::ModelSource::Live,
        None,
    );

    let view = bot_model_options_impl(&state, BOT, None, &installed(&["claude"])).await?;
    assert_eq!(view.model.as_deref(), Some("claude-opus-5-6"));
    assert_eq!(view.providers[0].models[0].id, "claude-opus-5-6");
    assert_eq!(view.providers[0].models[0].label, "Claude Opus 5.6");
    Ok(())
}
