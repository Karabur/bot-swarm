//! What the crew view needs from the Core: topic titles and last sentences, the user's order and
//! faces, the search in messages, and the parts of the Bot profile that change something.

use anyhow::{Context, Result};
use bs_desktop::access_commands::{
    access_grant_add_for, bot_grant_take_back_for, bot_grant_take_back_impl, bot_grants_for,
    bot_grants_list_impl, GrantAddInput, GrantKind,
};
use bs_desktop::crew_commands::{
    crew_search_messages_impl, crew_set_face_impl, crew_set_order_impl, load_crew_settings,
    BotFaceChoice, CrewSettings,
};
use bs_desktop::ipc_commands::{
    bot_memory_forget_impl, bot_read_workspace_impl, bot_save_workspace_impl, chat_list_impl,
    chat_rename_impl, chat_send_message_impl, project_save_manifest_impl,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::DesktopError;
use bs_proto::{BotId, BotManifest, ProjectId, ProjectManifest, SessionId};
use bs_runtime::sandbox_policy::SandboxPolicyPaths;
use bs_security::GrantScope;
use bs_storage::AppPaths;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const MAIN_SKIN: &str = "main-skin";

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

/// A host with the Bots `bot_dev` (in the Project `proj_app`) and `bot_solo`.
async fn host(tmp: &TempDir) -> Result<DesktopHostState> {
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    let state = DesktopHostState::init_with_deps(
        AppPaths::new(tmp.path().join("home")),
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?;
    let project = ProjectManifest {
        icon: None,
        project_id: ProjectId::new("proj_app"),
        name: "App".to_owned(),
        bots: Vec::new(),
        context: Vec::new(),
    };
    project_save_manifest_impl(&state, None, project).await?;
    for (bot, project, name) in [
        ("bot_dev", Some("proj_app"), "Developer"),
        ("bot_solo", None, "Solo"),
    ] {
        bot_save_workspace_impl(
            &state,
            bot.to_owned(),
            project.map(ToOwned::to_owned),
            bot_manifest(name),
            "# Soul\n".to_owned(),
            "# Agents\n".to_owned(),
        )
        .await?;
    }
    Ok(state)
}

#[tokio::test]
async fn a_topic_has_the_users_title_and_its_last_sentence() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    let sent = chat_send_message_impl(
        &state,
        Some("bot_solo".to_owned()),
        None,
        None,
        "Check the **rounding**\nplease".to_owned(),
    )
    .await?;
    let id = sent.session_id.to_string();
    let listed = || async {
        let mut list = chat_list_impl(&state, "bot_solo".to_owned(), None, None).await?;
        anyhow::Ok(list.remove(0))
    };
    let mut topic = listed().await?;
    for _ in 0..200 {
        if !topic.last_from_user && topic.last_text.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        topic = listed().await?;
    }
    assert!(!topic.last_from_user);
    assert!(topic.last_text.is_some());
    let automatic = topic.title;

    chat_rename_impl(&state, id.clone(), "  Tax   report ".to_owned()).await?;
    assert_eq!(listed().await?.title, "Tax report");
    chat_rename_impl(&state, id, " ".to_owned()).await?;
    assert_eq!(listed().await?.title, automatic);

    assert!(
        chat_rename_impl(&state, "sess_none".to_owned(), "x".to_owned())
            .await
            .is_err()
    );

    let hits = crew_search_messages_impl(&state, "ROUNDING check".to_owned()).await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id.as_ref(), Some(&sent.session_id));
    assert_eq!(hits[0].bot_id, Some(BotId::new("bot_solo")));
    Ok(())
}

#[tokio::test]
async fn the_order_and_the_faces_are_kept() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    assert_eq!(
        load_crew_settings(&state.db).await?,
        CrewSettings::default()
    );

    let bots = vec![BotId::new("bot_solo"), BotId::new("bot_dev")];
    let projects = vec![ProjectId::new("proj_app")];
    crew_set_order_impl(&state, Some(bots.clone()), None).await?;
    crew_set_order_impl(&state, None, Some(projects.clone())).await?;
    let face = BotFaceChoice {
        shape: 1,
        look: 2,
        color: 3,
    };
    let dev = BotId::new("bot_dev");
    crew_set_face_impl(&state, dev.clone(), Some(face)).await?;

    let stored = load_crew_settings(&state.db).await?;
    assert_eq!(stored.bot_order, bots);
    assert_eq!(stored.project_order, projects);
    assert_eq!(stored.faces.get(&dev), Some(&face));

    assert!(crew_set_face_impl(&state, dev, None)
        .await?
        .faces
        .is_empty());
    assert!(matches!(
        crew_set_face_impl(&state, BotId::new("bot_none"), Some(face)).await,
        Err(DesktopError::NotFound(_))
    ));
    Ok(())
}

#[tokio::test]
async fn the_profile_lists_the_grants_and_takes_back_only_the_bots_own() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    let policy = SandboxPolicyPaths {
        user_home: Some(tmp.path().join("user")),
        bot_swarm_home: tmp.path().join("home"),
    };
    let dev = BotId::new("bot_dev");
    for (host, scope, id) in [
        ("own.example.com", GrantScope::Bot, Some("bot_dev")),
        ("other.example.com", GrantScope::Bot, Some("bot_solo")),
        ("project.example.com", GrantScope::Project, Some("proj_app")),
        ("all.example.com", GrantScope::Global, None),
    ] {
        let input = GrantAddInput {
            kind: GrantKind::NetworkHost,
            value: host.to_owned(),
            write: false,
            scope,
            scope_id: id.map(ToOwned::to_owned),
        };
        access_grant_add_for(&state.db, &policy, input).await?;
    }

    let grants = bot_grants_list_impl(&state, MAIN_SKIN, "bot_dev").await?;
    let mut scopes: Vec<GrantScope> = grants.iter().map(|grant| grant.scope).collect();
    scopes.sort_by_key(|scope| format!("{scope:?}"));
    assert_eq!(
        scopes,
        [GrantScope::Bot, GrantScope::Global, GrantScope::Project]
    );

    for grant in &grants {
        let result = bot_grant_take_back_for(&state.db, &dev, &grant.id).await;
        if grant.scope == GrantScope::Bot {
            assert!(result?);
        } else {
            assert!(matches!(result, Err(DesktopError::NotFound(_))));
        }
    }
    assert_eq!(bot_grants_for(&state.db, &dev).await?.len(), 2);

    // The approval window shows Bot text: it cannot read or change what a Bot may do.
    assert!(bot_grants_list_impl(&state, "other", "bot_dev")
        .await
        .is_err());
    assert!(
        bot_grant_take_back_impl(&state, "other", "bot_dev", &grants[0].id)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn the_user_makes_a_bot_forget_a_memory() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    let record = state
        .db
        .bots()
        .list_all_bots()
        .await?
        .into_iter()
        .find(|bot| bot.bot_id.as_str() == "bot_solo")
        .context("bot record")?;
    bs_storage::append_memory_entry(
        Path::new(&record.workspace_path),
        &SessionId::new("sess_1"),
        "How the user writes",
        "Short sentences.",
    )
    .await?;
    let memories = || async {
        anyhow::Ok(
            bot_read_workspace_impl(&state, "bot_solo".to_owned(), None)
                .await?
                .recent_memories,
        )
    };
    let listed = memories().await?;
    assert_eq!(listed.len(), 1);
    let file = listed[0].file_name.clone();

    let forget = |label: &'static str, file: String| {
        bot_memory_forget_impl(&state, label, "bot_solo".to_owned(), file)
    };
    assert!(forget("other", file.clone()).await.is_err());
    assert!(forget(MAIN_SKIN, "../SOUL.md".to_owned()).await.is_err());
    forget(MAIN_SKIN, file).await?;
    assert!(memories().await?.is_empty());
    Ok(())
}
