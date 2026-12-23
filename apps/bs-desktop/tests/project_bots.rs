//! Global Bots attached to Projects: first-run seeding, `project_save_manifest` `bots`,
//! `project_attach_bot` / `project_detach_bot` and `bot_list_all`.

use anyhow::Result;
use bs_desktop::ipc_commands::{
    bot_list_all_impl, bot_save_workspace_impl, chat_send_message_impl, group_chat_post_impl,
    project_delete_as, project_delete_impl, project_manifest_from_ipc, project_read_manifest_impl,
    project_save_manifest_as, project_save_manifest_impl, project_set_bot_attached_as,
    project_set_icon_as, IpcCaller,
};
use bs_desktop::onboarding::{bootstrap_first_run_workspace, HarnessChoice, STARTER_PROJECT_ID};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::DesktopError;
use bs_proto::{
    BotId, BotManifest, ContextMountSpec, ProjectId, ProjectManifest, WorldDelta, WorldEntityKind,
};
use bs_storage::{AppPaths, ConfigTrustVerifier, RecentFileRecord, StoredTrustStatus};
use std::sync::Arc;
use tempfile::TempDir;

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path().join("bshome"));
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    Ok(DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

fn bot_manifest(name: &str) -> BotManifest {
    BotManifest {
        id: None,
        name: name.to_owned(),
        role: None,
        harness: "claude".to_owned(),
        max_concurrent_sessions: 1,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    }
}

fn world_project_ids(state: &DesktopHostState, bot: &str) -> Option<Vec<ProjectId>> {
    state
        .world_hub
        .snapshot()
        .bots
        .into_iter()
        .find(|b| b.id.as_str() == bot)
        .map(|b| b.project_ids)
}

#[tokio::test]
async fn first_run_seeds_global_bots_attached_to_the_starter_project() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let choices = vec![HarnessChoice {
        harness: "claude".to_owned(),
        label: "Claude".to_owned(),
        installed: true,
        version: None,
        signed_in: true,
    }];
    let record = bootstrap_first_run_workspace(&state, &choices)
        .await
        .expect("first run");
    assert!(record.errors.is_empty(), "{:?}", record.errors);

    let starter = ProjectId::new(STARTER_PROJECT_ID);
    for (bot, slug) in [("bot_crewmate", "crewmate"), ("bot_reviewer", "reviewer")] {
        let rec = state
            .db
            .bots()
            .get_bot(None, &BotId::new(bot))
            .await?
            .expect("global Bot");
        assert_eq!(rec.trust_status, StoredTrustStatus::Trusted);
        assert_eq!(
            rec.workspace_path,
            state.paths.bot_dir(slug)?.to_string_lossy()
        );
        assert_eq!(world_project_ids(&state, bot), Some(vec![starter.clone()]));
        assert!(state
            .scheduler
            .bot_attached_to_project(&starter, &BotId::new(bot)));
    }
    assert!(
        !state.paths.project_dir(&starter)?.join("bots").exists(),
        "no Bot folder inside the Project"
    );
    let project = project_read_manifest_impl(&state, STARTER_PROJECT_ID.to_owned())
        .await?
        .expect("starter project");
    assert_eq!(
        project.manifest.bots,
        vec![BotId::new("bot_crewmate"), BotId::new("bot_reviewer")]
    );
    assert!(!project.pending_config_trust);
    Ok(())
}

#[tokio::test]
async fn project_bots_are_validated_attached_detached_and_listed() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let project = ProjectId::new("proj_new");
    let helper = BotId::new("bot_helper");
    let manifest = |bots: Vec<BotId>| ProjectManifest {
        icon: None,
        project_id: project.clone(),
        name: "New".to_owned(),
        bots,
        context: Vec::new(),
    };

    // An unknown Bot is refused and nothing is saved.
    let refused = project_save_manifest_impl(&state, None, manifest(vec![helper.clone()])).await;
    assert!(
        matches!(refused, Err(DesktopError::InvalidArgument(_))),
        "{refused:?}"
    );
    assert!(project_read_manifest_impl(&state, "proj_new".to_owned())
        .await?
        .is_none());

    // A global Bot (no Project) can be attached when the Project is created.
    bot_save_workspace_impl(
        &state,
        "bot_helper".to_owned(),
        None,
        bot_manifest("Helper"),
        String::new(),
        String::new(),
    )
    .await?;
    project_save_manifest_impl(&state, None, manifest(vec![helper.clone(), helper.clone()]))
        .await?;
    let saved = project_read_manifest_impl(&state, "proj_new".to_owned())
        .await?
        .expect("saved");
    assert_eq!(saved.manifest.bots, vec![helper.clone()], "repeats dropped");
    assert_eq!(
        world_project_ids(&state, "bot_helper"),
        Some(vec![project.clone()])
    );
    let listed = bot_list_all_impl(&state).await?;
    let item = listed.iter().find(|b| b.bot_id == helper).expect("listed");
    assert_eq!(item.scope_project_id, None);
    assert_eq!(item.project_ids, vec![project.clone()]);

    // An editor that does not send `bots` keeps them.
    let kept = project_manifest_from_ipc(
        &state,
        serde_json::json!({ "project_id": "proj_new", "name": "Renamed", "context": [] }),
    )
    .await?;
    assert_eq!(kept.bots, vec![helper.clone()]);
    let cleared = project_manifest_from_ipc(
        &state,
        serde_json::json!({ "project_id": "proj_new", "name": "Renamed", "bots": [] }),
    )
    .await?;
    assert!(cleared.bots.is_empty());

    // Detach, then attach again.
    project_set_bot_attached_as(&state, &IpcCaller::Core, &project, &helper, false).await?;
    assert_eq!(world_project_ids(&state, "bot_helper"), Some(Vec::new()));
    assert!(!state.scheduler.bot_attached_to_project(&project, &helper));
    project_set_bot_attached_as(&state, &IpcCaller::Core, &project, &helper, true).await?;
    assert!(state.scheduler.bot_attached_to_project(&project, &helper));

    // The Bots live in project.settings.toml: an attach never writes project.toml.
    let project_toml = state.paths.project_dir(&project)?.join("project.toml");
    let settings_toml = state
        .paths
        .project_dir(&project)?
        .join("project.settings.toml");
    assert!(!std::fs::read_to_string(&project_toml)?.contains("bot_helper"));
    assert!(std::fs::read_to_string(&settings_toml)?.contains("bot_helper"));

    // A project.toml that waits for approval does not block a change of the Bots, and the
    // change does not approve it.
    state
        .db
        .projects()
        .update_trust_status(&project, StoredTrustStatus::PendingConfigTrust, 2)
        .await?;
    let before = std::fs::read(&project_toml)?;
    let saved =
        project_set_bot_attached_as(&state, &IpcCaller::Core, &project, &helper, false).await?;
    assert!(
        !saved.pending_config_trust,
        "a settings save waits for nothing"
    );
    assert_eq!(
        std::fs::read(&project_toml)?,
        before,
        "project.toml untouched"
    );
    let record = state
        .db
        .projects()
        .get_project(&project)
        .await?
        .expect("project");
    assert_eq!(record.trust_status, StoredTrustStatus::PendingConfigTrust);
    assert!(record.manifest.bots.is_empty());
    Ok(())
}

#[tokio::test]
async fn project_icon_is_set_cleared_and_validated() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let project = ProjectId::new("proj_icon");
    project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            project_id: project.clone(),
            name: "Icon".to_owned(),
            icon: None,
            bots: Vec::new(),
            context: Vec::new(),
        },
    )
    .await?;
    let world_icon = |state: &DesktopHostState| {
        state
            .world_hub
            .snapshot()
            .projects
            .into_iter()
            .find(|p| p.id == project)
            .and_then(|p| p.icon)
    };

    let saved = project_set_icon_as(
        &state,
        &IpcCaller::Core,
        &project,
        Some(" rocket ".to_owned()),
    )
    .await?;
    assert!(!saved.pending_config_trust);
    let settings_toml =
        std::path::Path::new(&saved.project_toml_path).with_file_name("project.settings.toml");
    let toml = std::fs::read_to_string(&settings_toml)?;
    assert!(toml.contains("icon = \"rocket\""), "{toml}");
    assert!(!std::fs::read_to_string(&saved.project_toml_path)?.contains("icon ="));
    let view = project_read_manifest_impl(&state, "proj_icon".to_owned())
        .await?
        .expect("saved");
    assert_eq!(view.manifest.icon.as_deref(), Some("rocket"));
    assert_eq!(world_icon(&state).as_deref(), Some("rocket"));

    project_set_icon_as(
        &state,
        &IpcCaller::Core,
        &project,
        Some("building-2".to_owned()),
    )
    .await?;
    assert_eq!(world_icon(&state).as_deref(), Some("building-2"));

    // A blank name clears the icon, and the file no longer has the key.
    project_set_icon_as(&state, &IpcCaller::Core, &project, Some("  ".to_owned())).await?;
    assert!(!std::fs::read_to_string(&settings_toml)?.contains("icon ="));
    assert_eq!(world_icon(&state), None);

    for bad in [
        "Rocket",
        "-rocket",
        "rocket-",
        "rock et",
        "a/b",
        &"a".repeat(65),
    ] {
        let refused =
            project_set_icon_as(&state, &IpcCaller::Core, &project, Some(bad.to_owned())).await;
        assert!(
            matches!(refused, Err(DesktopError::InvalidArgument(_))),
            "{bad}: {refused:?}"
        );
    }

    // A project.toml that waits for approval does not block an icon, and stays pending.
    state
        .db
        .projects()
        .update_trust_status(&project, StoredTrustStatus::PendingConfigTrust, 2)
        .await?;
    project_set_icon_as(
        &state,
        &IpcCaller::Core,
        &project,
        Some("rocket".to_owned()),
    )
    .await?;
    assert_eq!(world_icon(&state).as_deref(), Some("rocket"));
    let record = state
        .db
        .projects()
        .get_project(&project)
        .await?
        .expect("project");
    assert_eq!(record.trust_status, StoredTrustStatus::PendingConfigTrust);
    Ok(())
}

#[tokio::test]
async fn settings_saves_never_change_the_trust_of_project_toml() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let project = ProjectId::new("proj_settings");
    let manifest = ProjectManifest {
        project_id: project.clone(),
        name: "Settings".to_owned(),
        icon: None,
        bots: Vec::new(),
        context: Vec::new(),
    };
    project_save_manifest_impl(&state, None, manifest.clone()).await?;
    let skin = IpcCaller::Skin {
        skin_id: "acme.neon".to_owned(),
    };
    let project_toml = state.paths.project_dir(&project)?.join("project.toml");
    let approved = std::fs::read(&project_toml)?;

    // A skin renames the Project and sets an icon: applied at once, project.toml untouched.
    let renamed = ProjectManifest {
        name: "Renamed".to_owned(),
        icon: Some("rocket".to_owned()),
        ..manifest.clone()
    };
    let saved = project_save_manifest_as(&state, &skin, None, renamed).await?;
    assert!(!saved.pending_config_trust, "{saved:?}");
    assert!(saved.pending_reason.is_none());
    assert_eq!(std::fs::read(&project_toml)?, approved);
    let view = project_read_manifest_impl(&state, "proj_settings".to_owned())
        .await?
        .expect("saved");
    assert_eq!(view.manifest.name, "Renamed");
    assert_eq!(view.manifest.icon.as_deref(), Some("rocket"));
    assert!(!view.pending_config_trust);
    assert!(state.scheduler.is_project_registered(&project));
    let world = state
        .world_hub
        .snapshot()
        .projects
        .into_iter()
        .find(|p| p.id == project)
        .expect("world project");
    assert_eq!(world.name, "Renamed");

    // An invalid name is refused and nothing changes.
    let blank = ProjectManifest {
        name: "  ".to_owned(),
        ..manifest.clone()
    };
    let refused = project_save_manifest_as(&state, &skin, None, blank).await;
    assert!(
        matches!(refused, Err(DesktopError::InvalidArgument(_))),
        "{refused:?}"
    );

    // New context from the (trusted) skin is approved at once.
    let mut clean_context = view.manifest.clone();
    clean_context.context = vec![ContextMountSpec::LocalDir {
        path: std::path::PathBuf::from("."),
        label: None,
    }];
    let saved_context = project_save_manifest_as(&state, &skin, None, clean_context).await?;
    assert!(!saved_context.pending_config_trust, "{saved_context:?}");
    assert!(ConfigTrustVerifier::verify_file(&state.db, &project_toml)
        .await?
        .is_trusted());

    // An outside edit of project.toml is not approved along with an icon.
    std::fs::write(
        &project_toml,
        "project_id = \"proj_settings\"\n\n[[context]]\nkind = \"local_dir\"\npath = \"/\"\n",
    )?;
    state
        .db
        .projects()
        .update_trust_status(&project, StoredTrustStatus::PendingConfigTrust, 3)
        .await?;
    project_set_icon_as(&state, &skin, &project, Some("star".to_owned())).await?;
    let record = state
        .db
        .projects()
        .get_project(&project)
        .await?
        .expect("project");
    assert_eq!(record.trust_status, StoredTrustStatus::PendingConfigTrust);
    assert!(
        !ConfigTrustVerifier::verify_file(&state.db, &project_toml)
            .await?
            .is_trusted(),
        "the outside edit stays unapproved"
    );

    // While the outside edit waits, a context save from the skin is refused: the UI never
    // approves an outside edit along with its own change.
    let mut with_context = record.manifest.clone();
    with_context.context = vec![ContextMountSpec::LocalDir {
        path: std::path::PathBuf::from("."),
        label: None,
    }];
    let refused = project_save_manifest_as(&state, &skin, None, with_context).await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|err| err.to_string().contains("changed outside Bot Swarm")),
        "{refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn project_delete_cleans_cloud_project_keeps_global_bots_and_local_mounts() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let local_mount = tmp.path().join("user-docs");
    std::fs::create_dir_all(&local_mount)?;
    let user_file = local_mount.join("important.md");
    std::fs::write(&user_file, "keep me")?;

    let helper = BotId::new("bot_helper");
    bot_save_workspace_impl(
        &state,
        helper.to_string(),
        None,
        bot_manifest("Helper"),
        "# Soul".to_owned(),
        "# Agents".to_owned(),
    )
    .await?;

    let proj_a = ProjectId::new("proj_alpha");
    let proj_b = ProjectId::new("proj_beta");
    project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            icon: Some("rocket".to_owned()),
            project_id: proj_a.clone(),
            name: "Alpha".to_owned(),
            bots: vec![helper.clone()],
            context: vec![ContextMountSpec::LocalDir {
                path: local_mount.clone(),
                label: Some("Docs".to_owned()),
            }],
        },
    )
    .await?;
    project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            icon: None,
            project_id: proj_b.clone(),
            name: "Beta".to_owned(),
            bots: vec![helper.clone()],
            context: Vec::new(),
        },
    )
    .await?;

    // Populate chat session, group chat message, and recent file for proj_alpha.
    chat_send_message_impl(
        &state,
        Some(helper.to_string()),
        Some(proj_a.to_string()),
        None,
        "Hello alpha".to_owned(),
    )
    .await?;
    group_chat_post_impl(
        &state,
        "proj:proj_alpha:workspace".to_owned(),
        Some(proj_a.to_string()),
        None,
        "Group note".to_owned(),
        None,
    )
    .await?;
    state
        .db
        .recent_files()
        .record(&RecentFileRecord {
            project_id: proj_a.clone(),
            mount_id: "local_dir".to_owned(),
            uri: "local://local_dir/important.md".to_owned(),
            name: "important.md".to_owned(),
            display_path: "important.md".to_owned(),
            insert_path: user_file.to_string_lossy().into_owned(),
            mount_kind: "local_dir".to_owned(),
            opened_at_ms: 100,
        })
        .await?;

    let cloud_dir = state.paths.project_dir(&proj_a)?;
    assert!(cloud_dir.is_dir());

    // An unknown window is refused and leaves the Project intact.
    let unknown = IpcCaller::UnknownWindow {
        label: "popup".to_owned(),
    };
    let refused = project_delete_as(&state, &unknown, &proj_a).await;
    assert!(
        matches!(refused, Err(DesktopError::UntrustedWindowCaller { .. })),
        "{refused:?}"
    );
    assert!(state.db.projects().get_project(&proj_a).await?.is_some());

    // Delete as the main skin.
    let skin = IpcCaller::Skin {
        skin_id: "bundled.skin-classic-dashboard".to_owned(),
    };
    let mut rx = state.world_hub.subscribe();
    let res = project_delete_as(&state, &skin, &proj_a).await?;
    assert_eq!(res.project_id, proj_a);
    assert_eq!(res.name, "Alpha");
    assert!(res.deleted_sessions >= 1);
    assert!(res.workspace_removed);

    // Project, its sessions, group messages, recent files, and cloud workspace are gone.
    assert!(state.db.projects().get_project(&proj_a).await?.is_none());
    assert!(!state.scheduler.is_project_registered(&proj_a));
    assert!(state
        .db
        .sessions()
        .list_sessions(Some(&proj_a), None)
        .await?
        .is_empty());
    assert!(state
        .db
        .group_chat()
        .list_group_messages_tail("proj:proj_alpha:workspace", None, 10)
        .await?
        .is_empty());
    assert!(state
        .db
        .recent_files()
        .list(Some(&proj_a), 10)
        .await?
        .is_empty());
    assert!(!cloud_dir.exists());

    // Mounted user folder is untouched.
    assert_eq!(std::fs::read_to_string(&user_file)?, "keep me");

    // Global Bot stays intact and is detached from proj_alpha while staying on proj_beta.
    let bots = bot_list_all_impl(&state).await?;
    let helper_item = bots
        .iter()
        .find(|b| b.bot_id == helper)
        .expect("global bot kept");
    assert_eq!(helper_item.project_ids, vec![proj_b.clone()]);

    // World Graph removed proj_alpha and emitted EntityRemoved.
    let snap = state.world_hub.snapshot();
    assert!(!snap.projects.iter().any(|p| p.id == proj_a));
    assert!(snap.projects.iter().any(|p| p.id == proj_b));
    let mut saw_removed = false;
    while let Ok(delta) = rx.try_recv() {
        if matches!(
            delta,
            WorldDelta::EntityRemoved {
                entity_kind: WorldEntityKind::Project,
                ref id,
            } if id == proj_a.as_str()
        ) {
            saw_removed = true;
        }
    }
    assert!(saw_removed, "expected EntityRemoved delta for proj_alpha");

    // Deleting again returns NotFound.
    let again = project_delete_impl(&state, proj_a.to_string()).await;
    assert!(
        matches!(again, Err(DesktopError::NotFound(_))),
        "{again:?}"
    );
    Ok(())
}

#[tokio::test]
async fn project_delete_leaves_repo_backed_directory_untouched() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let repo_dir = tmp.path().join("my-repo");
    std::fs::create_dir_all(&repo_dir)?;
    let readme = repo_dir.join("README.md");
    std::fs::write(&readme, "# My Repo")?;

    let proj = ProjectId::new("proj_repo");
    project_save_manifest_impl(
        &state,
        Some(repo_dir.to_string_lossy().into_owned()),
        ProjectManifest {
            icon: None,
            project_id: proj.clone(),
            name: "My Repo".to_owned(),
            bots: Vec::new(),
            context: Vec::new(),
        },
    )
    .await?;
    let dot_dir = repo_dir.join(".bot-swarm");
    assert!(dot_dir.join("project.toml").is_file());

    let res = project_delete_impl(&state, proj.to_string()).await?;
    assert!(!res.workspace_removed);
    assert!(state.db.projects().get_project(&proj).await?.is_none());
    assert!(readme.is_file());
    assert!(dot_dir.join("project.toml").is_file());
    Ok(())
}
