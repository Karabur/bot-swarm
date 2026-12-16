//! First run and the welcome view (review-3 U21): starter Bots are seeded only with an
//! installed agent CLI, write errors are recorded, and the welcome view's harness pick seeds
//! or switches the starter Bots. An install without a coordinator gets Crewmate on start.

use anyhow::Result;
use bs_desktop::ipc_commands::bot_read_workspace_impl;
use bs_desktop::onboarding::{
    bootstrap_first_run_workspace, default_harness, onboarding_choose_harness_impl,
    onboarding_dismiss_impl, read_record, HarnessChoice, STARTER_PROJECT_ID,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState, DEFAULT_SKIN_ID};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_storage::AppPaths;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    let skin = paths.packages_bundled_dir().join(DEFAULT_SKIN_ID);
    fs::create_dir_all(&skin)?;
    fs::write(
        skin.join("manifest.toml"),
        format!(
            "id = \"{DEFAULT_SKIN_ID}\"\nname = \"Classic\"\nkind = \"skin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"index.html\"\n"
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

fn choice(harness: &str, installed: bool, signed_in: bool) -> HarnessChoice {
    HarnessChoice {
        harness: harness.to_owned(),
        label: harness.to_owned(),
        installed,
        version: None,
        signed_in,
    }
}

async fn harness_of(state: &DesktopHostState, bot: &str) -> Option<String> {
    bot_read_workspace_impl(state, bot.to_owned(), Some(STARTER_PROJECT_ID.to_owned()))
        .await
        .ok()
        .map(|v| v.manifest.harness)
}

#[test]
fn default_harness_prefers_installed_and_signed_in() {
    let none = [
        choice("claude", false, false),
        choice("codex", false, false),
    ];
    assert_eq!(default_harness(&none), None);
    let some = [
        choice("claude", true, false),
        choice("codex", true, true),
        choice("agy", false, false),
    ];
    assert_eq!(default_harness(&some).as_deref(), Some("codex"));
    let plain = [choice("claude", false, false), choice("codex", true, false)];
    assert_eq!(default_harness(&plain).as_deref(), Some("codex"));
}

#[tokio::test]
async fn first_run_without_a_cli_seeds_no_bots_and_the_pick_creates_them() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let choices = [choice("claude", false, false), choice("codex", true, false)];
    let none_installed = [
        choice("claude", false, false),
        choice("codex", false, false),
    ];

    let record = bootstrap_first_run_workspace(&state, &none_installed)
        .await
        .expect("a first run");
    assert!(!record.completed);
    assert_eq!(record.seeded_harness, None);
    assert!(record.seeded_bots.is_empty());
    assert!(record.errors.is_empty(), "{:?}", record.errors);
    assert!(state.db.bots().list_all_bots().await?.is_empty());
    assert!(!state.db.projects().list_projects().await?.is_empty());
    assert_eq!(read_record(&state), Some(record));

    // A harness that is not installed is refused.
    let err = onboarding_choose_harness_impl(&state, "claude", &choices)
        .await
        .expect_err("claude is not installed");
    assert!(err.to_string().contains("not installed"));

    let done = onboarding_choose_harness_impl(&state, "codex", &choices).await?;
    assert!(done.completed);
    assert_eq!(done.seeded_harness.as_deref(), Some("codex"));
    assert_eq!(
        harness_of(&state, "bot_crewmate").await.as_deref(),
        Some("codex")
    );
    assert_eq!(
        harness_of(&state, "bot_reviewer").await.as_deref(),
        Some("codex")
    );

    // A second start is not a first run.
    assert!(bootstrap_first_run_workspace(&state, &choices)
        .await
        .is_none());
    Ok(())
}

#[tokio::test]
async fn first_run_seeds_bots_with_the_installed_cli_and_the_pick_switches_them() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let choices = [choice("claude", true, false), choice("codex", true, false)];

    let record = bootstrap_first_run_workspace(&state, &choices)
        .await
        .expect("a first run");
    assert_eq!(record.seeded_harness.as_deref(), Some("claude"));
    assert_eq!(record.seeded_bots, vec!["bot_crewmate", "bot_reviewer"]);
    assert_eq!(
        harness_of(&state, "bot_crewmate").await.as_deref(),
        Some("claude")
    );

    let switched = onboarding_choose_harness_impl(&state, "codex", &choices).await?;
    assert_eq!(switched.seeded_harness.as_deref(), Some("codex"));
    assert_eq!(
        harness_of(&state, "bot_crewmate").await.as_deref(),
        Some("codex")
    );
    // The starter Bot keeps its own workspace files.
    let view = bot_read_workspace_impl(
        &state,
        "bot_crewmate".to_owned(),
        Some(STARTER_PROJECT_ID.to_owned()),
    )
    .await?;
    assert!(view.soul_md.contains("Crewmate"));
    Ok(())
}

#[tokio::test]
async fn first_run_records_write_errors_and_dismiss_completes() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    // A file where the workflows directory should be: the sample cannot be written.
    let dirs = bs_desktop::ipc_commands::desktop_workflow_dirs(&state);
    if let Some(parent) = dirs[0].parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dirs[0], "not a directory")?;

    let record = bootstrap_first_run_workspace(&state, &[])
        .await
        .expect("a first run");
    assert!(
        record.errors.iter().any(|e| e.contains("workflows")),
        "{:?}",
        record.errors
    );
    let dismissed = onboarding_dismiss_impl(&state)?;
    assert!(dismissed.completed);
    assert!(read_record(&state).is_some_and(|r| r.completed));
    Ok(())
}

#[tokio::test]
async fn an_install_without_a_coordinator_gets_crewmate_once() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let choices = [choice("claude", true, true)];
    // An older install: Projects and Bots, but no coordinator.
    bootstrap_first_run_workspace(&state, &[choice("claude", false, false)])
        .await
        .expect("a first run");
    let mut old = bs_core::crewmate_manifest("claude");
    old.name = "Helper".to_owned();
    old.coordinator = false;
    old.id = None;
    bs_desktop::ipc_commands::bot_save_workspace_impl(
        &state,
        "bot_helper".to_owned(),
        None,
        old,
        String::new(),
        String::new(),
    )
    .await?;

    assert!(bootstrap_first_run_workspace(&state, &choices)
        .await
        .is_none());
    let crewmate = bs_proto::BotId::new("bot_crewmate");
    let rec = state
        .db
        .bots()
        .get_bot(None, &crewmate)
        .await?
        .expect("Crewmate");
    assert!(rec.manifest.coordinator);
    assert_eq!(rec.manifest.harness, "claude");
    assert_eq!(rec.trust_status, bs_storage::StoredTrustStatus::Trusted);
    assert!(state.scheduler.is_bot_registered(None, &crewmate));
    assert!(
        state
            .world_hub
            .bot(None, &crewmate)
            .is_some_and(|b| b.coordinator),
        "the World Graph marks the coordinator"
    );

    // The next start finds a coordinator and creates nothing.
    assert!(bootstrap_first_run_workspace(&state, &choices)
        .await
        .is_none());
    assert_eq!(state.db.bots().list_all_bots().await?.len(), 2);
    Ok(())
}
