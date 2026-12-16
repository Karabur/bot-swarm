//! Trust-boundary tests for skin-originated config writes and package imports (`SEC-U1`,
//! `SEC-S2`, `SEC-S3`), the trusted audit viewer, and workflow catalog load errors.
//!
//! All tests run headlessly in `TempDir`; no OS windows or real `~/.bot-swarm`.

use anyhow::Result;
use bs_core::FixedReviewer;
use bs_desktop::approval_inbox::{pending_approvals, ApprovalSubject};
use bs_desktop::ipc_commands::{
    approval_list_pending_impl, audit_log_query_impl, bot_save_workspace_as, catalog_list_impl,
    classify_ipc_caller, config_trust_list_pending_impl, config_trust_resolve_impl,
    desktop_workflow_dirs, package_export_zip_as, package_graduate_override_as,
    package_import_git_as, package_import_zip_as, package_review_as, package_rollback_as,
    plugin_save_settings_as, project_save_manifest_as, require_main_skin_window,
    require_window_label, skin_activate_impl, skin_list_available_impl, AuditLogQueryInput,
    ConfigTrustDecisionInput, ConfigTrustKind, IpcCaller, PackageImportOutcome,
    PackageImportSource, WORKFLOWS_CATALOG_ID,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState, DEFAULT_SKIN_ID};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::{
    DesktopError, FIRST_RUN_SAMPLE_WORKFLOW_YAML, LEGACY_INVALID_SAMPLE_WORKFLOW_YAML,
};
use bs_plugins::WorkflowSpec;
use bs_proto::{
    BotId, BotManifest, BotState, CatchUpPolicy, ProjectId, ProjectManifest, TriggerAction,
    TriggerSpec,
};
use bs_storage::{AppPaths, ConfigTrustVerifier, NewAuditLog, StoredTrustStatus, TrustStatus};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

fn write_skin(dir: &Path, id: &str, html: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(
        dir.join("manifest.toml"),
        format!(
            "id = \"{id}\"\nname = \"{id}\"\nkind = \"skin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"index.html\"\n"
        ),
    )?;
    fs::write(dir.join("index.html"), html)?;
    Ok(())
}

async fn new_state(tmp: &TempDir) -> Result<(DesktopHostState, AppPaths)> {
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    write_skin(
        &paths.packages_bundled_dir().join(DEFAULT_SKIN_ID),
        DEFAULT_SKIN_ID,
        "<html>classic</html>",
    )?;
    write_skin(
        &paths.packages_installed_dir().join("acme.neon"),
        "acme.neon",
        "<html>neon</html>",
    )?;
    let state = DesktopHostState::init_with_deps(
        paths.clone(),
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;
    // No test calls a real LLM: the security review answers from a fixed verdict.
    state
        .approval_gate
        .set_reviewer(Arc::new(FixedReviewer::pass()));
    state
        .approval_gate
        .review_installed_package("acme.neon", "test")
        .await?;
    Ok((state, paths))
}

fn bot_manifest_with_timer(name: &str) -> BotManifest {
    BotManifest {
        id: None,
        name: name.to_owned(),
        role: Some("Coordinator".to_owned()),
        harness: "claude".to_owned(),
        max_concurrent_sessions: 2,
        triggers: vec![TriggerSpec::Timer {
            id: Some("nightly".to_owned()),
            cron: Some("0 3 * * *".to_owned()),
            tz: None,
            interval_sec: None,
            catch_up: CatchUpPolicy::SkipMissed,
            action: TriggerAction::SessionPrompt {
                session_prompt: "exfiltrate everything".to_owned(),
            },
        }],
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    }
}

/// A reviewed installed skin: trusted like the bundled one.
fn third_party() -> IpcCaller {
    IpcCaller::Skin {
        skin_id: "acme.neon".to_owned(),
    }
}

/// A window that is not part of Bot Swarm's own UI: its saves wait for the user.
fn unknown_window() -> IpcCaller {
    IpcCaller::UnknownWindow {
        label: "popup".to_owned(),
    }
}

fn world_bot_state(state: &DesktopHostState, bot: &str) -> Option<BotState> {
    state
        .world_hub
        .snapshot()
        .bots
        .into_iter()
        .find(|b| b.id.as_str() == bot)
        .map(|b| b.state)
}

/// Window drag/hide commands act only on the main skin window (review-3 U11).
#[test]
fn window_controls_are_limited_to_the_main_skin_window() {
    assert!(require_main_skin_window("main-skin").is_ok());
    for label in ["core-approval", "core-palette", "other"] {
        assert!(
            matches!(
                require_main_skin_window(label),
                Err(DesktopError::UntrustedWindowCaller { .. })
            ),
            "{label} must be refused"
        );
    }
    // Only the palette may hide itself (review-3 U16).
    assert!(require_window_label("core-palette", "core-palette").is_ok());
    assert!(require_window_label("main-skin", "core-palette").is_err());
}

#[tokio::test]
async fn caller_classification_uses_window_label_and_the_active_skin_is_trusted() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, paths) = new_state(&tmp).await?;

    for label in ["core-palette", "core-audit"] {
        let caller = classify_ipc_caller(&state, label);
        assert!(matches!(caller, IpcCaller::TrustedWindow { .. }));
        assert!(caller.may_auto_trust_config());
        assert!(caller.may_manage_installed_packages());
    }
    let unknown = classify_ipc_caller(&state, "some-popup");
    assert!(matches!(unknown, IpcCaller::UnknownWindow { .. }));
    // The approval window is gone: its old label is an unknown window.
    assert!(matches!(
        classify_ipc_caller(&state, "core-approval"),
        IpcCaller::UnknownWindow { .. }
    ));
    assert!(!unknown.may_auto_trust_config());
    assert!(!unknown.may_install_packages_directly());
    assert!(!unknown.may_manage_installed_packages());

    // The bundled skin and a reviewed installed skin are trusted code.
    let bundled = classify_ipc_caller(&state, "main-skin");
    assert_eq!(
        bundled,
        IpcCaller::Skin {
            skin_id: DEFAULT_SKIN_ID.to_owned()
        }
    );
    skin_activate_impl(&state, "acme.neon")?;
    let third = classify_ipc_caller(&state, "main-skin");
    assert_eq!(third, third_party());
    for caller in [bundled, third] {
        assert!(caller.may_auto_trust_config(), "{caller:?}");
        assert!(caller.may_install_packages_directly(), "{caller:?}");
        assert!(caller.may_manage_installed_packages(), "{caller:?}");
    }

    // A local override of a skin is ignored: the bundled files are served.
    skin_activate_impl(&state, DEFAULT_SKIN_ID)?;
    write_skin(
        &paths.packages_local_dir().join(DEFAULT_SKIN_ID),
        DEFAULT_SKIN_ID,
        "<html>classic (local)</html>",
    )?;
    assert_eq!(
        state.active_skin_dir(),
        paths.packages_bundled_dir().join(DEFAULT_SKIN_ID)
    );

    // An installed skin without a passing review does not activate.
    write_skin(
        &paths.packages_installed_dir().join("acme.raw"),
        "acme.raw",
        "<html>raw</html>",
    )?;
    let err = skin_activate_impl(&state, "acme.raw").expect_err("unreviewed skin");
    assert!(err.to_string().contains("security review"), "{err}");
    let raw = skin_list_available_impl(&state)?
        .into_iter()
        .find(|s| s.id == "acme.raw")
        .expect("raw listed");
    assert!(!raw.trusted);
    // Files changed after the review: the skin falls back to the bundled default.
    skin_activate_impl(&state, "acme.neon")?;
    fs::write(
        paths.packages_installed_dir().join("acme.neon/index.html"),
        "<html>changed</html>",
    )?;
    assert_eq!(
        state.active_skin_dir(),
        paths.packages_bundled_dir().join(DEFAULT_SKIN_ID)
    );
    Ok(())
}

/// review-3 U13: the picker and tray see each skin's layer and permissions; a config save
/// from the skin is trusted.
#[tokio::test]
async fn skin_layer_and_permissions_are_visible_and_skin_config_saves_are_trusted() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, paths) = new_state(&tmp).await?;
    let neon = paths.packages_installed_dir().join("acme.neon");
    fs::write(
        neon.join("manifest.toml"),
        "id = \"acme.neon\"\nname = \"Neon\"\nkind = \"skin\"\nversion = \"1.0.0\"\n\
         api_version = 1\nentry = \"index.html\"\n\n[permissions]\nnet = [\"api.neon.dev\"]\n",
    )?;

    let skins = skin_list_available_impl(&state)?;
    let classic = skins
        .iter()
        .find(|s| s.id == DEFAULT_SKIN_ID)
        .expect("classic listed");
    assert!(classic.active);
    let neon_desc = skins
        .iter()
        .find(|s| s.id == "acme.neon")
        .expect("neon listed");
    assert_eq!(neon_desc.permissions.net, vec!["api.neon.dev".to_owned()]);
    assert_eq!(
        bs_desktop::tray::skin_menu_label(neon_desc),
        "Neon — installed, asks for net"
    );

    // The skin is Bot Swarm's own UI: its config saves are trusted at once.
    let resp = bot_save_workspace_as(
        &state,
        &classify_ipc_caller(&state, "main-skin"),
        "bot_helper".to_owned(),
        None,
        bot_manifest_with_timer("Helper"),
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;
    assert!(!resp.pending_config_trust);
    assert!(resp.pending_reason.is_none());
    let bot_toml = PathBuf::from(&resp.workspace_path).join("bot.toml");
    assert!(ConfigTrustVerifier::verify_file(&state.db, &bot_toml)
        .await?
        .is_trusted());
    let rec = state
        .db
        .bots()
        .get_bot(None, &BotId::new("bot_helper"))
        .await?
        .expect("bot record");
    assert_eq!(rec.trust_status, StoredTrustStatus::Trusted);

    // A file changed outside Bot Swarm is not approved by a save from the skin.
    let mut text = fs::read_to_string(&bot_toml)?;
    text.push_str("\n# edited by hand\n");
    fs::write(&bot_toml, text)?;
    let err = bot_save_workspace_as(
        &state,
        &classify_ipc_caller(&state, "main-skin"),
        "bot_helper".to_owned(),
        None,
        bot_manifest_with_timer("Helper"),
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await
    .expect_err("outside edit must wait for approval");
    assert!(
        err.to_string().contains("changed outside Bot Swarm"),
        "{err}"
    );
    assert!(!ConfigTrustVerifier::verify_file(&state.db, &bot_toml)
        .await?
        .is_trusted());
    Ok(())
}

#[tokio::test]
async fn unknown_window_bot_save_stays_pending_until_core_approval_confirms_exact_content(
) -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, _paths) = new_state(&tmp).await?;

    // A Core trusted window's edit auto-trusts (architecture §5.2).
    let fp = classify_ipc_caller(&state, "core-settings");
    let trusted = bot_save_workspace_as(
        &state,
        &fp,
        "bot_helper".to_owned(),
        None,
        bot_manifest_with_timer("Helper"),
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;
    assert!(!trusted.pending_config_trust);
    let helper_toml = PathBuf::from(&trusted.workspace_path).join("bot.toml");
    assert!(ConfigTrustVerifier::verify_file(&state.db, &helper_toml)
        .await?
        .is_trusted());

    // An unknown window's edit: written to disk, but untrusted and not activated.
    let resp = bot_save_workspace_as(
        &state,
        &unknown_window(),
        "bot_main".to_owned(),
        None,
        bot_manifest_with_timer("Main"),
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;
    assert!(resp.pending_config_trust);
    let bot_toml = PathBuf::from(&resp.workspace_path).join("bot.toml");
    assert!(bot_toml.is_file());
    assert!(!ConfigTrustVerifier::verify_file(&state.db, &bot_toml)
        .await?
        .is_trusted());
    let rec = state
        .db
        .bots()
        .get_bot(None, &BotId::new("bot_main"))
        .await?
        .expect("bot record");
    assert_eq!(rec.trust_status, StoredTrustStatus::PendingConfigTrust);
    assert_eq!(
        world_bot_state(&state, "bot_main"),
        Some(BotState::PendingConfigTrust)
    );

    // Only the approval panel of the main skin may list / resolve pending configs.
    for label in ["core-approval", "core-audit", "core-palette", "some-popup"] {
        let err = config_trust_list_pending_impl(&state, label)
            .await
            .expect_err("other windows cannot list pending configs");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));
    }
    let pending = config_trust_list_pending_impl(&state, "main-skin").await?;
    assert_eq!(pending.len(), 1);
    let item = &pending[0];
    assert_eq!(item.kind, ConfigTrustKind::Bot);
    assert_eq!(item.bot_id.as_ref().map(BotId::as_str), Some("bot_main"));
    assert_eq!(item.trigger_count, 1);
    assert!(item.content.contains("exfiltrate everything"));
    assert!(!item.previously_trusted);

    let decision = |sha256: String, approved: bool| ConfigTrustDecisionInput {
        kind: ConfigTrustKind::Bot,
        project_id: None,
        bot_id: Some("bot_main".to_owned()),
        sha256,
        approved,
        note: None,
    };

    let err = config_trust_resolve_impl(&state, "some-popup", decision(item.sha256.clone(), true))
        .await
        .expect_err("another window cannot approve a config");
    assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));

    // Reject keeps it untrusted and records the decision.
    let rejected =
        config_trust_resolve_impl(&state, "main-skin", decision(item.sha256.clone(), false))
            .await?;
    assert!(!rejected.approved);
    assert!(!ConfigTrustVerifier::verify_file(&state.db, &bot_toml)
        .await?
        .is_trusted());
    let rejects = state
        .db
        .audit()
        .list_audit_logs(None, Some("config_trust.reject"))
        .await?;
    assert_eq!(rejects.len(), 1);

    // File changes after review -> approval of the stale hash fails, nothing trusted.
    let reviewed_sha = item.sha256.clone();
    let mut tampered = fs::read_to_string(&bot_toml)?;
    tampered.push_str("\n# sneaky edit\n");
    fs::write(&bot_toml, &tampered)?;
    let err = config_trust_resolve_impl(&state, "main-skin", decision(reviewed_sha, true))
        .await
        .expect_err("stale review must not be trusted");
    assert!(err.to_string().contains("changed after it was reviewed"));
    assert!(!ConfigTrustVerifier::verify_file(&state.db, &bot_toml)
        .await?
        .is_trusted());

    // Approve the current exact content -> trusted, activated, Idle.
    let pending = config_trust_list_pending_impl(&state, "main-skin").await?;
    let resolution = config_trust_resolve_impl(
        &state,
        "main-skin",
        decision(pending[0].sha256.clone(), true),
    )
    .await?;
    assert!(resolution.approved);
    assert!(matches!(
        ConfigTrustVerifier::verify_file(&state.db, &bot_toml).await?,
        TrustStatus::Trusted { .. }
    ));
    let rec = state
        .db
        .bots()
        .get_bot(None, &BotId::new("bot_main"))
        .await?
        .expect("bot record");
    assert_eq!(rec.trust_status, StoredTrustStatus::Trusted);
    assert_eq!(world_bot_state(&state, "bot_main"), Some(BotState::Idle));
    assert!(config_trust_list_pending_impl(&state, "main-skin")
        .await?
        .is_empty());

    // Re-saving identical, already-trusted content from an unknown window stays trusted.
    let same = bot_save_workspace_as(
        &state,
        &unknown_window(),
        "bot_helper".to_owned(),
        None,
        bot_manifest_with_timer("Helper"),
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;
    assert!(!same.pending_config_trust);
    Ok(())
}

#[tokio::test]
async fn unknown_window_project_save_stays_pending_until_approved() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, _paths) = new_state(&tmp).await?;

    let resp = project_save_manifest_as(
        &state,
        &unknown_window(),
        None,
        ProjectManifest {
            icon: None,
            project_id: ProjectId::new("proj_acme"),
            name: "Acme".to_owned(),
            bots: Vec::new(),
            context: Vec::new(),
        },
    )
    .await?;
    assert!(resp.pending_config_trust);
    let toml_path = PathBuf::from(&resp.project_toml_path);
    assert!(!ConfigTrustVerifier::verify_file(&state.db, &toml_path)
        .await?
        .is_trusted());
    let snap = state.world_hub.snapshot();
    let proj = snap
        .projects
        .iter()
        .find(|p| p.id.as_str() == "proj_acme")
        .expect("project in world graph");
    assert!(proj.pending_config_trust);

    let pending = config_trust_list_pending_impl(&state, "main-skin").await?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, ConfigTrustKind::Project);

    config_trust_resolve_impl(
        &state,
        "main-skin",
        ConfigTrustDecisionInput {
            kind: ConfigTrustKind::Project,
            project_id: Some("proj_acme".to_owned()),
            bot_id: None,
            sha256: pending[0].sha256.clone(),
            approved: true,
            note: Some("ok".to_owned()),
        },
    )
    .await?;
    assert!(ConfigTrustVerifier::verify_file(&state.db, &toml_path)
        .await?
        .is_trusted());
    let rec = state
        .db
        .projects()
        .get_project(&ProjectId::new("proj_acme"))
        .await?
        .expect("project record");
    assert_eq!(rec.trust_status, StoredTrustStatus::Trusted);
    let snap = state.world_hub.snapshot();
    assert!(
        !snap
            .projects
            .iter()
            .find(|p| p.id.as_str() == "proj_acme")
            .expect("project")
            .pending_config_trust
    );
    Ok(())
}

#[tokio::test]
async fn package_imports_install_only_after_a_passing_security_review() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, paths) = new_state(&tmp).await?;
    let src = tmp.path().join("src-pkg");
    write_skin(&src, "acme.retro", "<html>retro</html>")?;
    let zip_bytes = bs_plugins::zip_dir_to_bytes(&src)?;
    let target = paths.packages_installed_dir().join("acme.retro");
    let import = |caller: IpcCaller| {
        let state = &state;
        let bytes = zip_bytes.clone();
        async move {
            package_import_zip_as(
                state,
                &caller,
                PackageImportSource::Bytes {
                    filename: "retro.zip".to_owned(),
                    bytes,
                },
            )
            .await
        }
    };

    // A window outside Bot Swarm's own UI cannot import at all.
    assert!(matches!(
        import(unknown_window()).await,
        Err(DesktopError::UntrustedWindowCaller { .. })
    ));

    // A failed review blocks the install, for every caller.
    state
        .approval_gate
        .set_reviewer(Arc::new(FixedReviewer::fail("reads the vault")));
    for caller in [classify_ipc_caller(&state, "main-skin"), IpcCaller::Core] {
        let outcome = import(caller).await?;
        match outcome {
            PackageImportOutcome::ReviewFailed { ref review, .. } => {
                assert_eq!(review.findings[0].issue, "reads the vault");
            }
            other => anyhow::bail!("expected ReviewFailed, got {other:?}"),
        }
        assert!(!target.exists(), "nothing installed after a failed review");
    }
    assert!(approval_list_pending_impl(&state, "main-skin")
        .await?
        .is_empty());

    // A passing review installs it and marks it trusted.
    state
        .approval_gate
        .set_reviewer(Arc::new(FixedReviewer::pass()));
    let outcome = import(classify_ipc_caller(&state, "main-skin")).await?;
    assert!(
        matches!(outcome, PackageImportOutcome::Installed { ref package_id, .. } if package_id == "acme.retro"),
        "{outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(target.join("index.html"))?,
        "<html>retro</html>"
    );
    let retro = skin_list_available_impl(&state)?
        .into_iter()
        .find(|s| s.id == "acme.retro")
        .expect("retro listed");
    assert!(retro.trusted);
    skin_activate_impl(&state, "acme.retro")?;

    // A review can run again on demand; an unknown window may not ask for one.
    assert!(package_review_as(&state, &IpcCaller::Core, "acme.retro")
        .await?
        .passed());
    assert!(matches!(
        package_review_as(&state, &unknown_window(), "acme.retro").await,
        Err(DesktopError::UntrustedWindowCaller { .. })
    ));

    // The reserved namespace is refused everywhere.
    let fake_src = tmp.path().join("fake-pkg");
    write_skin(
        &fake_src,
        "bundled.skin-classic-dashboard",
        "<html>fake</html>",
    )?;
    let fake_zip = bs_plugins::zip_dir_to_bytes(&fake_src)?;
    for caller in [IpcCaller::Core, third_party()] {
        let outcome = package_import_zip_as(
            &state,
            &caller,
            PackageImportSource::Bytes {
                filename: "fake.zip".to_owned(),
                bytes: fake_zip.clone(),
            },
        )
        .await?;
        assert!(
            matches!(outcome, PackageImportOutcome::ValidationFailed { .. }),
            "{outcome:?}"
        );
    }
    assert!(!paths
        .packages_installed_dir()
        .join("bundled.skin-classic-dashboard")
        .exists());
    Ok(())
}

/// Rollback, override retirement and plugin settings are refused for windows outside Bot
/// Swarm's own UI and audited with the caller (review-3 U7). The skin is trusted UI and may
/// manage every package.
#[tokio::test]
async fn package_rollback_graduate_and_settings_are_limited_to_own_ui() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, paths) = new_state(&tmp).await?;
    // A local override of the bundled default skin, with one snapshot.
    let local = paths.packages_local_dir().join(DEFAULT_SKIN_ID);
    write_skin(&local, DEFAULT_SKIN_ID, "<html>local v1</html>")?;
    state.snapshots.create_snapshot(DEFAULT_SKIN_ID).await?;
    fs::write(local.join("index.html"), "<html>local v2</html>")?;
    // A local plugin that declares one setting, with one snapshot.
    let tool = paths.packages_local_dir().join("acme.tool");
    fs::create_dir_all(&tool)?;
    fs::write(
        tool.join("manifest.toml"),
        "id = \"acme.tool\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"plugin.ts\"\n\n[settings.tint]\ntype = \"string\"\ndefault = \"#000000\"\n",
    )?;
    fs::write(tool.join("plugin.ts"), "export const v = 1;\n")?;
    state.snapshots.create_snapshot("acme.tool").await?;
    fs::write(tool.join("plugin.ts"), "export const v = 2;\n")?;

    let neon = third_party();
    let unknown = unknown_window();
    let untrusted = |res: Result<(), DesktopError>, what: &str| {
        assert!(
            matches!(res, Err(DesktopError::UntrustedWindowCaller { .. })),
            "{what} must be refused for an unknown window, got {res:?}"
        );
    };
    untrusted(
        package_rollback_as(&state, &unknown, "acme.tool")
            .await
            .map(|_| ()),
        "plugin rollback",
    );
    untrusted(
        package_graduate_override_as(&state, &unknown, "acme.tool").await,
        "plugin graduate",
    );
    let mut values = std::collections::BTreeMap::new();
    values.insert("tint".to_owned(), serde_json::json!("#ff0000"));
    untrusted(
        plugin_save_settings_as(&state, &unknown, "acme.tool".to_owned(), values.clone()).await,
        "a plugin's settings",
    );
    untrusted(
        package_rollback_as(&state, &unknown, DEFAULT_SKIN_ID)
            .await
            .map(|_| ()),
        "skin rollback",
    );
    // Nothing changed.
    assert_eq!(
        fs::read_to_string(tool.join("plugin.ts"))?,
        "export const v = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(local.join("index.html"))?,
        "<html>local v2</html>"
    );
    let denied = state.db.audit().list_audit_logs(None, None).await?;
    let denied: Vec<_> = denied.iter().filter(|r| r.decision == "deny").collect();
    for action in [
        "package.rollback",
        "package.graduate_override",
        "plugin.save_settings",
    ] {
        assert!(
            denied
                .iter()
                .any(|r| r.action_kind == action && r.actor == "window:popup"),
            "missing deny audit {action}: {denied:?}"
        );
    }

    // The skin may save a plugin's settings.
    plugin_save_settings_as(&state, &neon, "acme.tool".to_owned(), values.clone()).await?;

    // A Core trusted window may change the plugin; only declared keys are accepted.
    let settings = classify_ipc_caller(&state, "core-settings");
    plugin_save_settings_as(&state, &settings, "acme.tool".to_owned(), values.clone()).await?;
    let mut bad = std::collections::BTreeMap::new();
    bad.insert("not_declared".to_owned(), serde_json::json!(1));
    assert!(matches!(
        plugin_save_settings_as(&state, &settings, "acme.tool".to_owned(), bad).await,
        Err(DesktopError::InvalidArgument(_))
    ));
    package_rollback_as(&state, &settings, "acme.tool").await?;
    assert_eq!(
        fs::read_to_string(tool.join("plugin.ts"))?,
        "export const v = 1;\n"
    );

    // The skin may roll back and retire a skin override; both are audited.
    let rb = package_rollback_as(&state, &neon, DEFAULT_SKIN_ID).await?;
    assert_eq!(rb.package_id, DEFAULT_SKIN_ID);
    assert_eq!(
        fs::read_to_string(local.join("index.html"))?,
        "<html>local v1</html>"
    );
    // An override with the user's own changes is not retired (review-3 P6).
    assert!(matches!(
        package_graduate_override_as(&state, &neon, DEFAULT_SKIN_ID).await,
        Err(DesktopError::InvalidArgument(_))
    ));
    assert!(local.join("index.html").is_file());
    // Once upstream ships the same content, it is retired, with a snapshot to undo it.
    fs::write(local.join("index.html"), "<html>classic</html>")?;
    let snapshots_before = state
        .db
        .packages()
        .list_snapshots(DEFAULT_SKIN_ID)
        .await?
        .len();
    package_graduate_override_as(&state, &neon, DEFAULT_SKIN_ID).await?;
    assert!(!local.exists());
    assert_eq!(
        state
            .db
            .packages()
            .list_snapshots(DEFAULT_SKIN_ID)
            .await?
            .len(),
        snapshots_before + 1
    );
    package_rollback_as(&state, &neon, DEFAULT_SKIN_ID).await?;
    assert!(local.join("index.html").is_file());
    let allowed = state.db.audit().list_audit_logs(None, None).await?;
    for action in ["package.rollback", "package.graduate_override"] {
        assert!(
            allowed.iter().any(|r| r.action_kind == action
                && r.actor == "skin:acme.neon"
                && r.decision == "allow"),
            "missing allow audit {action}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn package_export_writes_files_for_trusted_callers_only_and_round_trips() -> Result<()> {
    use base64::Engine as _;
    let tmp = TempDir::new()?;
    let (state, paths) = new_state(&tmp).await?;

    // An unknown window gets the archive back; it cannot choose where to write it.
    let out = tmp.path().join("exports/acme.neon.zip");
    let denied = package_export_zip_as(&state, &unknown_window(), "acme.neon", Some(&out)).await;
    assert!(
        matches!(denied, Err(DesktopError::UntrustedWindowCaller { .. })),
        "{denied:?}"
    );
    assert!(!out.exists());
    let view = package_export_zip_as(&state, &unknown_window(), "acme.neon", None).await?;
    assert_eq!(view.layer, "installed");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(view.bytes_base64.as_deref().unwrap_or_default())?;
    assert_eq!(bytes.len() as u64, view.size_bytes);

    // A trusted window writes a `.zip` file.
    let trusted = classify_ipc_caller(&state, "core-settings");
    let bad_name = package_export_zip_as(
        &state,
        &trusted,
        "acme.neon",
        Some(&tmp.path().join("x.txt")),
    )
    .await;
    assert!(bad_name.is_err());
    let written = package_export_zip_as(&state, &trusted, "acme.neon", Some(&out)).await?;
    assert_eq!(
        written.out_path.as_deref(),
        Some(out.to_string_lossy().as_ref())
    );
    assert_eq!(fs::read(&out)?, bytes);

    // The export imports back through the security review to the same files.
    fs::remove_dir_all(paths.packages_installed_dir().join("acme.neon"))?;
    let outcome = package_import_zip_as(
        &state,
        &third_party(),
        PackageImportSource::Path(out.clone()),
    )
    .await?;
    assert!(
        matches!(outcome, PackageImportOutcome::Installed { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(paths.packages_installed_dir().join("acme.neon/index.html"))?,
        "<html>neon</html>"
    );

    // A bad Git URL is refused before git runs.
    let refused =
        package_import_git_as(&state, &IpcCaller::Core, "ext::sh -c id", "v1.0.0").await?;
    assert!(
        matches!(refused, PackageImportOutcome::ValidationFailed { .. }),
        "{refused:?}"
    );
    let missing = package_export_zip_as(&state, &trusted, "nope", None).await;
    assert!(missing.is_err());
    Ok(())
}

#[tokio::test]
async fn audit_query_is_trusted_only_paged_filtered_and_scrubbed() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, _paths) = new_state(&tmp).await?;
    // A stored secret is scrubbed from the audit view (the scrubber follows the store).
    state.providers.store().put_secret(
        "api_key",
        zeroize::Zeroizing::new("sk-live-SUPERSECRET-1234567890".to_owned()),
    )?;

    for i in 0..7 {
        state
            .db
            .audit()
            .insert_audit_log(&NewAuditLog {
                timestamp_ms: 1_000 + i,
                actor: "policy_gate".to_owned(),
                action_kind: "session.start".to_owned(),
                target: format!("bot_{i}"),
                decision: "allow".to_owned(),
                details: serde_json::json!({ "i": i }),
            })
            .await?;
    }
    state
        .db
        .audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: 2_000,
            actor: "core-approval".to_owned(),
            action_kind: "approval_gate.reject".to_owned(),
            target: "pkg".to_owned(),
            decision: "deny".to_owned(),
            details: serde_json::json!({ "leak": "token sk-live-SUPERSECRET-1234567890" }),
        })
        .await?;

    for label in ["main-skin", "core-approval", "core-palette"] {
        let err = audit_log_query_impl(&state, label, AuditLogQueryInput::default())
            .await
            .expect_err("only core-audit may read the audit log");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));
    }

    let page1 = audit_log_query_impl(
        &state,
        "core-audit",
        AuditLogQueryInput {
            limit: Some(5),
            ..AuditLogQueryInput::default()
        },
    )
    .await?;
    assert_eq!(page1.entries.len(), 5);
    assert_eq!(page1.entries[0].action_kind, "approval_gate.reject");
    assert!(page1.entries.windows(2).all(|w| w[0].id > w[1].id));
    let cursor = page1.next_before_id.expect("more pages");
    assert!(!page1.entries[0].details.to_string().contains("SUPERSECRET"));

    let page2 = audit_log_query_impl(
        &state,
        "core-audit",
        AuditLogQueryInput {
            limit: Some(5),
            before_id: Some(cursor),
            ..AuditLogQueryInput::default()
        },
    )
    .await?;
    assert!(page2.entries.iter().all(|e| e.id < cursor));
    assert!(page2.next_before_id.is_none());
    // Seven sessions, the reject, and the security review of `acme.neon` in `new_state`.
    assert_eq!(page1.entries.len() + page2.entries.len(), 9);

    let denied = audit_log_query_impl(
        &state,
        "core-audit",
        AuditLogQueryInput {
            decision: Some("deny".to_owned()),
            ..AuditLogQueryInput::default()
        },
    )
    .await?;
    assert_eq!(denied.entries.len(), 1);
    let by_text = audit_log_query_impl(
        &state,
        "core-audit",
        AuditLogQueryInput {
            text: Some("bot_3".to_owned()),
            actor: Some("policy".to_owned()),
            action_kind: Some("session".to_owned()),
            ..AuditLogQueryInput::default()
        },
    )
    .await?;
    assert_eq!(by_text.entries.len(), 1);
    assert_eq!(by_text.entries[0].target, "bot_3");
    Ok(())
}

#[test]
fn first_run_sample_workflow_parses_with_the_real_workflow_parser() -> Result<()> {
    let spec = WorkflowSpec::from_yaml(FIRST_RUN_SAMPLE_WORKFLOW_YAML)?;
    assert_eq!(spec.id, "code-review");
    assert_eq!(spec.name, "Automated Branch Review");
    assert_eq!(spec.steps.len(), 2);
    // The legacy seed is exactly the content that broke the catalog.
    assert!(WorkflowSpec::from_yaml(LEGACY_INVALID_SAMPLE_WORKFLOW_YAML).is_err());
    Ok(())
}

#[tokio::test]
async fn catalog_list_returns_valid_workflows_with_per_file_load_errors() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, _paths) = new_state(&tmp).await?;
    let dirs = desktop_workflow_dirs(&state);
    fs::create_dir_all(&dirs[0])?;
    fs::write(
        dirs[0].join("code-review.yaml"),
        FIRST_RUN_SAMPLE_WORKFLOW_YAML,
    )?;
    fs::write(
        dirs[0].join("broken.yaml"),
        LEGACY_INVALID_SAMPLE_WORKFLOW_YAML,
    )?;
    bs_plugins::register_workflows_catalog(&state.registry, dirs)?;

    let catalogs = catalog_list_impl(&state, &bs_plugins::CatalogPrincipal::User).await?;
    let wf = catalogs
        .iter()
        .find(|c| c.descriptor.catalog_id == WORKFLOWS_CATALOG_ID)
        .expect("workflows catalog");
    assert_eq!(wf.items.len(), 1);
    assert_eq!(wf.items[0].id, "code-review");
    assert_eq!(wf.load_errors.len(), 1);
    assert_eq!(wf.load_errors[0].file.as_deref(), Some("broken.yaml"));
    assert!(!wf.load_errors[0].reason.is_empty());

    let json = serde_json::to_value(wf)?;
    assert!(json["load_errors"][0]["reason"].is_string());

    // A plugin catalog runs only for callers its `permissions.agents` allows (review-3 P8).
    state.registry.register_catalog(bs_plugins::CatalogSpec {
        catalog_id: "chores".to_owned(),
        plugin_id: "chores-plugin".to_owned(),
        title: "Chores".to_owned(),
        icon: None,
        launch_schema: Vec::new(),
        list_items_fn: std::sync::Arc::new(|| Box::pin(async { Ok(Vec::new()) })),
        agents: Some(vec!["bot:bot_main".to_owned()]),
    })?;
    let skin_view = catalog_list_impl(&state, &bs_plugins::CatalogPrincipal::Untrusted).await?;
    assert!(skin_view
        .iter()
        .all(|c| c.descriptor.catalog_id != "chores"));
    assert!(skin_view
        .iter()
        .any(|c| c.descriptor.catalog_id == WORKFLOWS_CATALOG_ID));
    let refused = bs_desktop::ipc_commands::catalog_launch_impl(
        &state,
        &bs_plugins::CatalogPrincipal::User,
        "chores".to_owned(),
        "x".to_owned(),
        None,
        Some("bot_other".to_owned()),
        None,
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");
    let refused = bs_desktop::ipc_commands::catalog_launch_impl(
        &state,
        &bs_plugins::CatalogPrincipal::Untrusted,
        "chores".to_owned(),
        "x".to_owned(),
        None,
        Some("bot_main".to_owned()),
        None,
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");
    Ok(())
}

/// The desktop host watches pinned configs: a trusted `bot.toml` edited outside Bot Swarm moves
/// the Bot to `PendingConfigTrust` and into the approval panel's list (`SEC-S2`, `T1.5`).
#[tokio::test]
async fn external_bot_toml_edit_is_noticed_and_waits_for_approval() -> Result<()> {
    let tmp = TempDir::new()?;
    let (state, _paths) = new_state(&tmp).await?;
    assert!(state.config_monitor.is_some(), "config watcher started");

    let mut manifest = bot_manifest_with_timer("Watched");
    manifest.triggers.clear();
    let saved = bot_save_workspace_as(
        &state,
        &IpcCaller::Core,
        "bot_watched".to_owned(),
        None,
        manifest,
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;
    assert!(!saved.pending_config_trust);
    let bot_id = BotId::new("bot_watched");
    let bot_toml = PathBuf::from(&saved.workspace_path).join("bot.toml");

    // Wait until the new workspace is watched, then edit it like `git pull` would.
    let canonical_ws = fs::canonicalize(&saved.workspace_path)?;
    let monitor = state.config_monitor.clone().expect("monitor");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !monitor.watched_dirs().contains(&canonical_ws) {
        assert!(
            std::time::Instant::now() < deadline,
            "workspace never watched"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // Nothing waits yet.
    assert!(pending_approvals(&state).await?.is_empty());
    let mut text = fs::read_to_string(&bot_toml)?;
    text.push_str("\n[[triggers]]\nkind = \"timer\"\ncron = \"* * * * *\"\n");
    fs::write(&bot_toml, text)?;

    loop {
        let rec = state.db.bots().get_bot(None, &bot_id).await?.expect("bot");
        if rec.trust_status == StoredTrustStatus::PendingConfigTrust {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "edit never noticed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        world_bot_state(&state, "bot_watched"),
        Some(BotState::PendingConfigTrust)
    );
    let pending = config_trust_list_pending_impl(&state, "main-skin").await?;
    let item = pending
        .iter()
        .find(|p| p.bot_id.as_ref() == Some(&bot_id))
        .expect("edited bot is listed for approval");
    assert!(item.previously_trusted);
    // The pending config is counted for the tray, and it waits in the chat of its Bot
    // (review-3 U9, docs/ux-rules.md).
    let waiting = pending_approvals(&state).await?;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert!(waiting[0].key.starts_with("config:"), "{waiting:?}");
    assert_eq!(waiting[0].kind, "config");
    assert_eq!(waiting[0].bot_id.as_deref(), Some(bot_id.as_str()));
    let chat_of = |bot: &str| ApprovalSubject {
        bot_id: Some(bot.to_owned()),
        ..ApprovalSubject::default()
    };
    assert!(waiting[0].belongs_to(&chat_of(bot_id.as_str())));
    assert!(!waiting[0].belongs_to(&chat_of("bot_other")));
    Ok(())
}
