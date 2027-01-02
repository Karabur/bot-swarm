//! Integration and security tests for `bs-desktop` host subsystems (`T6.1`–`T6.4`).
//!
//! All tests run headlessly in `TempDir` without opening OS GUI windows or touching `~/.bot-swarm`.

use anyhow::Result;
use bs_core::{ChangeSubmissionOutcome, ProposedFileChange};
use bs_desktop::hit_test::Rect;
use bs_desktop::hit_test::{point_in_polygon, should_ignore_cursor};
use bs_desktop::ipc_commands::{
    approval_list_pending_impl, approval_resolve_impl, bot_read_workspace_impl,
    bot_save_workspace_impl, chat_history_impl, chat_send_message_impl, ensure_approval_caller,
    group_chat_history_impl, group_chat_post_impl, package_rollback_impl, plugin_get_settings_impl,
    plugin_save_settings_impl, prepare_upstream_pr, project_read_manifest_impl,
    project_save_manifest_impl, session_spawn_detached_task_impl, session_spawn_task_impl,
    skin_activate_impl, skin_list_available_impl, skin_set_hit_regions_impl,
    world_get_snapshot_impl, UpstreamPrSubmitInput,
};
use bs_desktop::skin_protocol::{
    error_to_http_response, resolve_skin_request_for_window, resolve_skin_uri,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState, DEFAULT_SKIN_ID};
use bs_desktop::tray::{
    compute_tray_status, discover_available_skins, emergency_rollback_last_local_change,
    stop_sessions_with_timeouts, ExitStopReport, TrayAggregateStatus,
};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::window_manager::{
    clamp_window_to_monitors, compute_target_fps, MonitorWorkArea, MIN_VISIBLE_WINDOW_PX,
};
use bs_desktop::DesktopError;
use bs_proto::{BotId, BotManifest, ProjectId, ProjectManifest};
use bs_storage::{AppPaths, ConfigTrustVerifier, TrustStatus};
use http::StatusCode;
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn write_minimal_skin(dir: &std::path::Path, id: &str, name: &str, html: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(
        dir.join("manifest.toml"),
        format!(
            "id = \"{id}\"\nname = \"{name}\"\nkind = \"skin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"index.html\"\n\n[settings.theme_color]\ntype = \"string\"\ndefault = \"#4f8cff\"\n"
        ),
    )?;
    fs::write(dir.join("index.html"), html)?;
    Ok(())
}

#[tokio::test]
async fn approval_security_boundary_and_end_to_end_apply_and_rollback() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;

    write_minimal_skin(
        &paths.packages_bundled_dir().join(DEFAULT_SKIN_ID),
        DEFAULT_SKIN_ID,
        "Classic Dashboard",
        "<html><body>Classic</body></html>",
    )?;
    write_minimal_skin(
        &paths.packages_bundled_dir().join("skin-iron-hud"),
        "skin-iron-hud",
        "Iron HUD",
        "<html><body>Original HUD</body></html>",
    )?;
    let plugin_dir = paths.packages_bundled_dir().join("demo-plugin");
    fs::create_dir_all(&plugin_dir)?;
    fs::write(
        plugin_dir.join("manifest.toml"),
        "id = \"demo-plugin\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"plugin.js\"\n",
    )?;
    fs::write(plugin_dir.join("plugin.js"), "export function init() {}")?;

    let state = DesktopHostState::init_with_deps(
        paths.clone(),
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;

    // 1. Mandatory SEC-S3 security check: only the main skin window (trusted code) answers
    // approvals. The old Core approval window and any other window are refused.
    assert!(ensure_approval_caller("main-skin").is_ok());
    for label in ["core-approval", "core-palette", "some-popup"] {
        let caller_err = ensure_approval_caller(label).expect_err("only main-skin answers");
        assert!(matches!(
            caller_err,
            DesktopError::UntrustedWindowCaller { .. }
        ));
    }

    // 2. Bots cannot change skins: a change request for a skin is refused.
    let refused = state
        .approval_gate
        .submit_change_request(
            None,
            None,
            "skin-iron-hud",
            &[ProposedFileChange {
                rel_path: "index.html".to_owned(),
                new_content: Some("<html><body>Updated HUD v2</body></html>".to_owned()),
            }],
            "Improve Iron HUD status header",
        )
        .await?;
    match refused {
        ChangeSubmissionOutcome::ValidationFailed { errors } => {
            assert!(errors[0].contains("Bots cannot change skins"), "{errors:?}");
        }
        other => anyhow::bail!("expected ValidationFailed, got {other:?}"),
    }
    assert!(!paths.packages_local_dir().join("skin-iron-hud").exists());

    // A plugin change is staged for approval.
    let submission = state
        .approval_gate
        .submit_change_request(
            None,
            None,
            "demo-plugin",
            &[ProposedFileChange {
                rel_path: "plugin.js".to_owned(),
                new_content: Some("export function init() { return 2; }".to_owned()),
            }],
            "Return the new version",
        )
        .await?;

    let req_id = match submission {
        ChangeSubmissionOutcome::QueuedForApproval { req_id, .. } => req_id,
        other => anyhow::bail!("expected QueuedForApproval, got {other:?}"),
    };

    // 3. A window that is not the skin cannot list or resolve approvals
    let list_err = approval_list_pending_impl(&state, "some-popup")
        .await
        .expect_err("another window cannot list pending approvals");
    assert!(matches!(
        list_err,
        DesktopError::UntrustedWindowCaller { .. }
    ));

    let resolve_err = approval_resolve_impl(&state, "some-popup", req_id.to_string(), true, None)
        .await
        .expect_err("another window cannot resolve approvals");
    assert!(matches!(
        resolve_err,
        DesktopError::UntrustedWindowCaller { .. }
    ));

    // 4. The approval panel of the (trusted) skin lists and approves the change
    let pending = approval_list_pending_impl(&state, "main-skin").await?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].req_id, req_id.to_string());

    let resolution = approval_resolve_impl(
        &state,
        "main-skin",
        req_id.to_string(),
        true,
        Some("LGTM".to_owned()),
    )
    .await?;
    assert!(resolution.approved);
    assert!(resolution.snapshot_id.is_some());
    // The audit row names the skin that showed the decision.
    let approvals = state
        .db
        .audit()
        .list_audit_logs(None, Some("approval_gate.approve"))
        .await?;
    assert_eq!(approvals[0].actor, format!("skin:{DEFAULT_SKIN_ID}"));
    let local_plugin = paths.packages_local_dir().join("demo-plugin/plugin.js");
    assert_eq!(
        fs::read_to_string(&local_plugin)?,
        "export function init() { return 2; }"
    );

    // A bundled skin activates and serves its bundled files; a local copy of it is ignored.
    write_minimal_skin(
        &paths.packages_local_dir().join("skin-iron-hud"),
        "skin-iron-hud",
        "Iron HUD",
        "<html><body>Local HUD</body></html>",
    )?;
    skin_activate_impl(&state, "skin-iron-hud")?;
    let active_resp = resolve_skin_uri(
        "skin://active/index.html",
        &state.active_skin_dir(),
        &state.sdk_dist_dir,
    )?;
    assert_eq!(active_resp.body, b"<html><body>Original HUD</body></html>");
    fs::remove_dir_all(paths.packages_local_dir().join("skin-iron-hud"))?;

    // 5. Simulate a broken plugin + emergency tray rollback -> restores it & default dashboard
    fs::write(&local_plugin, "<<<SYNTAX GARBAGE>>>")?;
    let rolled_back = emergency_rollback_last_local_change(&state).await?;
    assert_eq!(rolled_back.as_deref(), Some("demo-plugin"));
    assert_eq!(state.active_skin_id(), DEFAULT_SKIN_ID);
    assert_eq!(
        fs::read_to_string(&local_plugin)?,
        "export function init() {}"
    );

    // 6. Test explicit package_rollback after another snapshot
    state.snapshots.create_snapshot("demo-plugin").await?;
    fs::write(&local_plugin, "BROKEN AGAIN")?;
    let rb = package_rollback_impl(&state, "demo-plugin").await?;
    assert_eq!(rb.package_id, "demo-plugin");
    assert_eq!(
        fs::read_to_string(&local_plugin)?,
        "export function init() {}"
    );

    Ok(())
}

#[tokio::test]
async fn biometric_denial_blocks_high_risk_exec_approval() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;

    let plugin_dir = paths.packages_bundled_dir().join("demo-plugin");
    fs::create_dir_all(&plugin_dir)?;
    fs::write(
        plugin_dir.join("manifest.toml"),
        "id = \"demo-plugin\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"plugin.js\"\n",
    )?;
    fs::write(plugin_dir.join("plugin.js"), "export function init() {}")?;

    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::deny("TouchID cancelled")),
    )
    .await?;

    let outcome = state
        .approval_gate
        .submit_change_request(
            None,
            None,
            "demo-plugin",
            &[ProposedFileChange {
                rel_path: "manifest.toml".to_owned(),
                new_content: Some(
                    "id = \"demo-plugin\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"plugin.js\"\n\n[permissions]\nexec = [\"/usr/bin/make\"]\n"
                        .to_owned(),
                ),
            }],
            "Add make exec permission",
        )
        .await?;

    let req_id = match outcome {
        ChangeSubmissionOutcome::QueuedForApproval { req_id, .. } => req_id,
        other => anyhow::bail!("expected QueuedForApproval, got {other:?}"),
    };

    // Touch ID is still Core's: a sensitive approval from the skin's panel needs it.
    let err = approval_resolve_impl(&state, "main-skin", req_id.to_string(), true, None)
        .await
        .expect_err("biometric rejection must abort approval");
    assert!(matches!(err, DesktopError::BiometricRejected(_)));
    Ok(())
}

/// A chat pane that switched Bots must not send into the previous Bot's session (review-3 U4).
#[tokio::test]
async fn chat_send_rejects_a_session_of_another_bot_or_project() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;

    let first = chat_send_message_impl(
        &state,
        Some("bot_a".to_owned()),
        Some("proj_x".to_owned()),
        None,
        "Hello A".to_owned(),
    )
    .await?;
    let session = first.session_id.to_string();

    // The same Bot and Project may continue the session.
    let again = chat_send_message_impl(
        &state,
        Some("bot_a".to_owned()),
        Some("proj_x".to_owned()),
        Some(session.clone()),
        "Still A".to_owned(),
    )
    .await?;
    assert_eq!(again.session_id, first.session_id);

    for (bot, project) in [
        (Some("bot_b"), Some("proj_x")),
        (Some("bot_a"), Some("proj_y")),
        (Some("bot_a"), None),
        (None, Some("proj_y")),
    ] {
        let err = chat_send_message_impl(
            &state,
            bot.map(str::to_owned),
            project.map(str::to_owned),
            Some(session.clone()),
            "Wrong target".to_owned(),
        )
        .await
        .expect_err("a session of another bot or project must be rejected");
        assert!(
            matches!(err, DesktopError::InvalidArgument(_)),
            "{bot:?}/{project:?}: {err:?}"
        );
    }

    let err = chat_send_message_impl(
        &state,
        Some("bot_a".to_owned()),
        Some("proj_x".to_owned()),
        Some("sess_missing".to_owned()),
        "Nobody".to_owned(),
    )
    .await
    .expect_err("an unknown session must be rejected");
    assert!(matches!(err, DesktopError::InvalidArgument(_)));
    Ok(())
}

/// The desktop can reload a Bot's chat and a group channel after a restart (review-3 U5).
#[tokio::test]
async fn chat_and_group_history_reload_stored_messages() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;

    let empty = chat_history_impl(
        &state,
        Some("bot_a".to_owned()),
        Some("proj_x".to_owned()),
        None,
        None,
    )
    .await?;
    assert!(empty.session_id.is_none() && empty.messages.is_empty());

    let sent = chat_send_message_impl(
        &state,
        Some("bot_a".to_owned()),
        Some("proj_x".to_owned()),
        None,
        "Hello A".to_owned(),
    )
    .await?;
    let history = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let h = chat_history_impl(
                &state,
                Some("bot_a".to_owned()),
                Some("proj_x".to_owned()),
                None,
                None,
            )
            .await?;
            if h.messages.len() >= 2 {
                return Ok::<_, DesktopError>(h);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await??;
    assert_eq!(history.session_id.as_ref(), Some(&sent.session_id));
    assert_eq!(history.messages[0].sender_kind, "user");
    assert_eq!(history.messages[0].body, "Hello A");
    assert_eq!(history.messages[1].sender_kind, "bot");
    assert!(!history.messages[1].body.is_empty());

    // The limit keeps the newest messages.
    let last = chat_history_impl(
        &state,
        None,
        None,
        Some(sent.session_id.to_string()),
        Some(1),
    )
    .await?;
    assert_eq!(last.messages.len(), 1);
    assert_eq!(last.messages[0].sender_kind, "bot");

    // Another Bot or Project has its own (empty) history and cannot read this session.
    for (bot, project) in [("bot_b", "proj_x"), ("bot_a", "proj_y")] {
        let other = chat_history_impl(
            &state,
            Some(bot.to_owned()),
            Some(project.to_owned()),
            None,
            None,
        )
        .await?;
        assert!(other.session_id.is_none(), "{bot}/{project}");
        let err = chat_history_impl(
            &state,
            Some(bot.to_owned()),
            Some(project.to_owned()),
            Some(sent.session_id.to_string()),
            None,
        )
        .await
        .expect_err("a session of another bot or project must be refused");
        assert!(matches!(err, DesktopError::InvalidArgument(_)));
    }

    for (project, body) in [("proj_x", "Hi team X"), ("proj_y", "Hi team Y")] {
        group_chat_post_impl(
            &state,
            "workspace".to_owned(),
            Some(project.to_owned()),
            None,
            body.to_owned(),
            None,
        )
        .await?;
    }
    let group = group_chat_history_impl(
        &state,
        "workspace".to_owned(),
        Some("proj_x".to_owned()),
        None,
    )
    .await?;
    let bodies: Vec<&str> = group.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["Hi team X"]);
    assert_eq!(group[0].sender_kind, "user");

    // review-3 U24: one conversation per Project. Mobile's `group`, desktop's `workspace` and
    // the canonical `proj:<id>:workspace` are the same channel, and a message stored under the
    // old short name before this change still shows.
    let node = bs_proto::NodeId::new("node_old");
    state
        .db
        .group_chat()
        .insert_group_message_idempotent(&bs_storage::GroupMessageRecord {
            msg_id: "msg_legacy".to_owned(),
            channel_id: "workspace".to_owned(),
            project_id: Some(bs_proto::ProjectId::new("proj_x")),
            hlc: bs_proto::HlcTimestamp {
                wall_ms: 1,
                logical: 0,
                node_id: node.clone(),
            },
            origin_node_id: node,
            sender_kind: "user".to_owned(),
            sender_id: "user".to_owned(),
            body: "Stored before".to_owned(),
            mentions: Vec::new(),
            reply_to_msg_id: None,
            created_at_ms: 1,
            source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
            source_meta: None,
            attachments: Vec::new(),
        })
        .await?;
    group_chat_post_impl(
        &state,
        "group".to_owned(),
        Some("proj_x".to_owned()),
        None,
        "From mobile".to_owned(),
        None,
    )
    .await?;
    let canonical =
        group_chat_history_impl(&state, "proj:proj_x:workspace".to_owned(), None, None).await?;
    let bodies: Vec<&str> = canonical.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["Stored before", "Hi team X", "From mobile"]);
    Ok(())
}

/// An editor reads the stored mounts and repo path, and a save without a repo path keeps a
/// repo-anchored Project in its repo (review-3 U6).
#[tokio::test]
async fn project_manifest_read_and_save_keep_mounts_and_repo_path() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path().join("home"));
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo)?;
    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;

    assert!(project_read_manifest_impl(&state, "proj_repo".to_owned())
        .await?
        .is_none());

    let manifest: ProjectManifest = toml::from_str(
        "project_id = \"proj_repo\"\nname = \"Repo Project\"\n\n\
         [[context]]\nkind = \"local_dir\"\npath = \"docs\"\n",
    )?;
    let first = project_save_manifest_impl(
        &state,
        Some(repo.to_string_lossy().into_owned()),
        manifest.clone(),
    )
    .await?;

    let view = project_read_manifest_impl(&state, "proj_repo".to_owned())
        .await?
        .ok_or_else(|| anyhow::anyhow!("saved project must be readable"))?;
    assert_eq!(
        view.repo_path.as_deref(),
        Some(repo.to_string_lossy().as_ref())
    );
    assert_eq!(view.manifest.context, manifest.context);
    assert_eq!(view.project_toml_path, first.project_toml_path);

    // Save without a repo path: the Project stays in its repo, with the new mounts.
    let mut edited = view.manifest.clone();
    edited.context.push(toml::from_str::<ProjectManifest>(
        "project_id = \"proj_repo\"\nname = \"x\"\n\n[[context]]\nkind = \"local_dir\"\npath = \"specs\"\n",
    )?.context.remove(0));
    let second = project_save_manifest_impl(&state, None, edited.clone()).await?;
    assert_eq!(second.project_toml_path, first.project_toml_path);
    let again = project_read_manifest_impl(&state, "proj_repo".to_owned())
        .await?
        .ok_or_else(|| anyhow::anyhow!("project must still exist"))?;
    assert_eq!(again.repo_path, view.repo_path);
    assert_eq!(again.manifest.context.len(), 2);
    Ok(())
}

#[tokio::test]
async fn workspace_save_auto_trusts_configs_and_upstream_pr_sanitizes_secrets() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path());
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;

    let state = DesktopHostState::init_with_deps(
        paths.clone(),
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;

    // Project save auto-trusts project.toml
    let proj_resp = project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            icon: None,
            project_id: ProjectId::new("proj_demo"),
            name: "Demo Project".to_owned(),
            bots: Vec::new(),
            context: Vec::new(),
        },
    )
    .await?;
    let proj_trust = ConfigTrustVerifier::verify_file(
        &state.db,
        std::path::Path::new(&proj_resp.project_toml_path),
    )
    .await?;
    assert!(matches!(proj_trust, TrustStatus::Trusted { .. }));

    // Bot save auto-trusts bot.toml
    let bot_resp = bot_save_workspace_impl(
        &state,
        "bot_main".to_owned(),
        Some("proj_demo".to_owned()),
        BotManifest {
            id: None,
            name: "Main Bot".to_owned(),
            role: Some("Coordinator".to_owned()),
            harness: "claude".to_owned(),
            max_concurrent_sessions: 4,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        },
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;
    let bot_toml = std::path::PathBuf::from(&bot_resp.workspace_path).join("bot.toml");
    assert!(matches!(
        ConfigTrustVerifier::verify_file(&state.db, &bot_toml).await?,
        TrustStatus::Trusted { .. }
    ));

    let ws_view =
        bot_read_workspace_impl(&state, "bot_main".to_owned(), Some("proj_demo".to_owned()))
            .await?;
    assert_eq!(ws_view.soul_md, "# Soul");
    assert!(
        ws_view.bot_toml.contains("name = "),
        "raw bot.toml: {}",
        ws_view.bot_toml
    );
    // A skin that knows only the Bot id still finds the Bot (review-3 U2). Saved from a
    // Project, it is a global Bot attached to that Project.
    let by_bot_only = bot_read_workspace_impl(&state, "bot_main".to_owned(), None).await?;
    assert_eq!(by_bot_only.project_id, None);
    assert_eq!(by_bot_only.workspace_path, ws_view.workspace_path);
    let project = project_read_manifest_impl(&state, "proj_demo".to_owned())
        .await?
        .expect("project");
    assert_eq!(project.manifest.bots, vec![BotId::new("bot_main")]);

    // Chat + spawn task + WorldSnapshot check.
    // chat_send_message returns right after enqueue; the reply arrives as World deltas.
    let mut deltas = state.world_hub.subscribe();
    let chat = chat_send_message_impl(
        &state,
        Some("bot_main".to_owned()),
        Some("proj_demo".to_owned()),
        None,
        "Hello bot".to_owned(),
    )
    .await?;
    assert_eq!(chat.final_state, "queued");
    assert!(chat.output_text.is_empty());
    let mut streamed = String::new();
    let finished_text = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match deltas.recv().await {
                Ok(bs_proto::WorldDelta::SessionOutputDelta {
                    session_id, text, ..
                }) if session_id == chat.session_id => streamed.push_str(&text),
                Ok(bs_proto::WorldDelta::SessionTurnFinished {
                    session_id,
                    output_text,
                    final_state,
                    ..
                }) if session_id == chat.session_id => {
                    assert_eq!(final_state, bs_proto::SessionState::Completed);
                    return output_text;
                }
                Ok(_) => {}
                Err(err) => panic!("world delta stream closed: {err}"),
            }
        }
    })
    .await?;
    assert!(finished_text.contains("processed"));
    assert_eq!(streamed, finished_text);
    let task_id = session_spawn_task_impl(
        &state,
        chat.session_id.to_string(),
        "Run checks".to_owned(),
        "Verify build".to_owned(),
        Vec::new(),
        false,
        None,
    )
    .await?;
    // A task without an origin chat session runs for the given Bot (review-3 U2).
    let detached_id = session_spawn_detached_task_impl(
        &state,
        Some("proj_demo".to_owned()),
        Some("bot_main".to_owned()),
        "Detached".to_owned(),
        "Check the build".to_owned(),
        Vec::new(),
        false,
        None,
    )
    .await?;
    let snap = world_get_snapshot_impl(&state);
    let detached = snap
        .sessions
        .iter()
        .find(|s| s.id == detached_id)
        .ok_or_else(|| anyhow::anyhow!("detached task missing from the World"))?;
    assert_eq!(
        detached.bot_id.as_ref().map(|b| b.as_str()),
        Some("bot_main")
    );
    assert!(snap.projects.iter().any(|p| p.id.as_str() == "proj_demo"));
    assert!(snap.bots.iter().any(|b| b.id.as_str() == "bot_main"));
    assert!(snap.sessions.iter().any(|s| s.id == task_id));

    // Plugin settings + upstream PR sanitization
    let local_skin = paths.packages_local_dir().join("custom-skin");
    write_minimal_skin(
        &local_skin,
        "custom-skin",
        "Custom Skin",
        "<html><body>Hello alice@example.com from /Users/alice/work sk-1234567890abcdef1234</body></html>",
    )?;

    let mut new_vals = BTreeMap::new();
    new_vals.insert("theme_color".to_owned(), serde_json::json!("#ff00aa"));
    plugin_save_settings_impl(&state, "custom-skin".to_owned(), new_vals).await?;
    let settings = plugin_get_settings_impl(&state, "custom-skin".to_owned()).await?;
    assert_eq!(
        settings.values.get("theme_color"),
        Some(&serde_json::json!("#ff00aa"))
    );

    skin_set_hit_regions_impl(
        &state,
        vec![vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]],
    )?;
    let skins = skin_list_available_impl(&state)?;
    assert!(skins.iter().any(|s| s.id == "custom-skin"));

    // Sanitizing sends nothing; only the approval panel submits (see tests/upstream_pr.rs).
    let pr_out = prepare_upstream_pr(
        &state,
        UpstreamPrSubmitInput {
            package_id: "custom-skin".to_owned(),
            upstream_owner: "bot-swarm".to_owned(),
            upstream_repo: "packages".to_owned(),
            base_branch: "main".to_owned(),
            branch_name: "fix/custom-skin".to_owned(),
            title: "Update by alice@example.com".to_owned(),
            body: "Local path /Users/alice/dev/".to_owned(),
        },
    )
    .await?;
    assert!(!pr_out.redactions.is_empty());
    let html_entry = pr_out
        .sanitized_request
        .files
        .iter()
        .find(|(p, _)| p == "index.html")
        .ok_or_else(|| anyhow::anyhow!("missing index.html in sanitized PR files"))?;
    assert!(!html_entry.1.contains("alice@example.com"));
    assert!(!html_entry.1.contains("/Users/alice/"));
    assert!(!html_entry.1.contains("sk-1234567890abcdef1234"));

    // Tray discovery & status helpers
    let tray_skins = discover_available_skins(&state.overlay);
    assert_eq!(tray_skins[0].id, DEFAULT_SKIN_ID);
    assert_ne!(
        compute_tray_status(&snap, true, 0),
        TrayAggregateStatus::Idle
    );

    // Core trusted protocol blocks "main-skin"
    let trusted_err = resolve_skin_request_for_window(
        "skin://core-trusted/palette.html",
        "main-skin",
        &local_skin,
        &state.sdk_dist_dir,
    )
    .expect_err("main-skin must not load core-trusted");
    assert_eq!(
        error_to_http_response(&trusted_err).status(),
        StatusCode::FORBIDDEN
    );

    Ok(())
}

#[test]
fn t6_2_hit_test_clamping_and_fps_smoke() {
    let helmet = vec![
        [0.1, 0.9],
        [0.1, 0.1],
        [0.35, 0.1],
        [0.35, 0.4],
        [0.65, 0.4],
        [0.65, 0.1],
        [0.9, 0.1],
        [0.9, 0.9],
    ];
    assert!(point_in_polygon([0.2, 0.25], &helmet));
    assert!(!should_ignore_cursor(
        Some([0.2, 0.25]),
        std::slice::from_ref(&helmet)
    ));
    assert!(should_ignore_cursor(Some([0.5, 0.25]), &[helmet]));

    let retina = MonitorWorkArea::from_physical(0, 0, 2880, 1800, 2.0, true);
    let clamped = clamp_window_to_monitors(
        Rect::new(3000.0, 500.0, 400.0, 300.0),
        &[retina],
        MIN_VISIBLE_WINDOW_PX,
    );
    assert_eq!(clamped, [520.0, 300.0]);

    assert_eq!(compute_target_fps(false, false, 0), 60);
    assert_eq!(compute_target_fps(true, false, 0), 15);
    assert_eq!(compute_target_fps(false, true, 0), 0);
}

/// Quit and Restart to Update stop sessions the same way: every cancellation result counts,
/// and the exit waits for them and the drain (review-3 U20).
#[tokio::test]
async fn exit_stop_counts_cancellations_before_the_drain() -> Result<()> {
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    let sdk_dir = tmp.path().join("sdk-dist");
    fs::create_dir_all(&sdk_dir)?;
    let state = DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;
    let short = std::time::Duration::from_millis(200);

    let none = stop_sessions_with_timeouts(&state.scheduler, &[], short, short).await;
    assert_eq!(
        none,
        ExitStopReport {
            cancelled: 0,
            failed: 0,
            timed_out: false
        }
    );

    // A session that cannot be cancelled is reported, not ignored.
    let unknown = bs_proto::SessionId::new_ulid();
    let report = stop_sessions_with_timeouts(
        &state.scheduler,
        std::slice::from_ref(&unknown),
        std::time::Duration::from_secs(3),
        short,
    )
    .await;
    assert_eq!(report.failed, 1);
    assert_eq!(report.cancelled, 0);
    assert!(!report.timed_out);
    Ok(())
}
