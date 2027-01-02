//! Trust-boundary and integration tests for Settings → Telegram (`core-telegram`),
//! Telegram source tagging in `group_chat_history`, and reading Telegram images via
//! `chat_image_get`.

use anyhow::Result;
use bs_core::{GroupChatPost, PostOptions, SenderKind};
use bs_desktop::ipc_commands::{chat_image_get_impl, group_chat_history_impl};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::telegram_commands::{
    telegram_project_link_group_impl, telegram_project_unlink_group_impl,
    telegram_set_enabled_impl, telegram_settings_view_impl, telegram_user_delete_impl,
    telegram_user_set_bot_access_impl, telegram_user_set_project_access_impl,
    telegram_user_upsert_impl, TelegramProjectLinkPayload,
};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::TRUSTED_WINDOW_TELEGRAM;
use bs_desktop::DesktopError;
use bs_proto::ProjectId;
use bs_runtime::UpsertTelegramUserInput;
use bs_storage::{AppPaths, GROUP_MESSAGE_SOURCE_TELEGRAM};
use std::sync::Arc;
use tempfile::TempDir;

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";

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

fn is_untrusted(err: &DesktopError) -> bool {
    matches!(err, DesktopError::UntrustedWindowCaller { .. })
}

#[tokio::test]
async fn only_core_telegram_window_may_read_or_change_telegram_settings() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;

    for label in [
        "main-skin",
        "core-settings",
        "core-access",
        "core-mcp",
        "core-providers",
        "core-palette",
    ] {
        assert!(is_untrusted(
            &telegram_settings_view_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &telegram_set_enabled_impl(&state, label, false)
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &telegram_user_upsert_impl(
                &state,
                label,
                UpsertTelegramUserInput {
                    telegram_user_id: 99,
                    username: Some("mallory".to_owned()),
                    display_name: "Mallory".to_owned(),
                    allowed: true,
                    allow_direct_messages: true,
                    allow_group_chats: true,
                },
            )
            .await
            .unwrap_err()
        ));
    }

    // Trusted caller succeeds.
    let view = telegram_settings_view_impl(&state, TRUSTED_WINDOW_TELEGRAM).await?;
    assert!(view.settings.enabled);
    assert!(view.users.is_empty());

    let view = telegram_user_upsert_impl(
        &state,
        TRUSTED_WINDOW_TELEGRAM,
        UpsertTelegramUserInput {
            telegram_user_id: 777,
            username: Some("alice".to_owned()),
            display_name: "Alice".to_owned(),
            allowed: true,
            allow_direct_messages: true,
            allow_group_chats: true,
        },
    )
    .await?;
    assert_eq!(view.users.len(), 1);
    assert!(view.users[0].project_ids.is_empty());

    let view = telegram_user_set_project_access_impl(
        &state,
        TRUSTED_WINDOW_TELEGRAM,
        777,
        "proj_demo".to_owned(),
        true,
    )
    .await?;
    assert_eq!(view.users[0].project_ids, vec![ProjectId::new("proj_demo")]);

    let view = telegram_user_set_bot_access_impl(
        &state,
        TRUSTED_WINDOW_TELEGRAM,
        777,
        "bot_dev".to_owned(),
        true,
    )
    .await?;
    assert_eq!(view.users[0].bot_ids.len(), 1);

    let view = telegram_project_link_group_impl(
        &state,
        TRUSTED_WINDOW_TELEGRAM,
        TelegramProjectLinkPayload {
            project_id: "proj_demo".to_owned(),
            telegram_chat_id: -1001122334455,
            chat_title: Some("Demo Private Group".to_owned()),
            chat_type: Some("supergroup".to_owned()),
        },
    )
    .await?;
    assert_eq!(view.project_chats.len(), 1);
    assert_eq!(view.project_chats[0].chat_title, "Demo Private Group");

    let view = telegram_project_unlink_group_impl(
        &state,
        TRUSTED_WINDOW_TELEGRAM,
        "proj_demo".to_owned(),
    )
    .await?;
    assert!(view.project_chats.is_empty());

    let view = telegram_user_delete_impl(&state, TRUSTED_WINDOW_TELEGRAM, 777).await?;
    assert!(view.users.is_empty());
    Ok(())
}

#[tokio::test]
async fn group_chat_history_tags_telegram_messages_and_chat_image_reads_telegram_images(
) -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let project_id = ProjectId::new("proj_tg");
    let channel_id = bs_core::project_workspace_channel_id(&project_id);

    // Save a downloaded Telegram image in `<home>/attachments/telegram/` and check `chat_image_get`.
    let tg_dir = state.paths.telegram_attachments_dir();
    std::fs::create_dir_all(&tg_dir)?;
    let img_path = tg_dir.join("att_test.png");
    std::fs::write(&img_path, PNG_BYTES)?;

    let img_data = chat_image_get_impl(
        &state,
        "main-skin",
        img_path.display().to_string(),
        Some(project_id.as_str().to_owned()),
        None,
    )
    .await?;
    assert_eq!(img_data.mime, "image/png");
    assert!(img_data.data_url.starts_with("data:image/png;base64,"));

    // Post a Telegram-tagged group message and a local group message.
    state
        .group_chat
        .post_message_with(
            GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(project_id.clone()),
                sender_kind: SenderKind::User,
                sender_id: "telegram:42001".to_owned(),
                body: format!("Hello from TG ![image 1]({})", img_path.display()),
                reply_to_msg_id: None,
            },
            PostOptions {
                source: Some(GROUP_MESSAGE_SOURCE_TELEGRAM.to_owned()),
                source_meta: Some(serde_json::json!({
                    "platform": "telegram",
                    "display_name": "Alice",
                    "username": "alice",
                    "user_id": 42001
                })),
                ..PostOptions::default()
            },
        )
        .await?;

    state
        .group_chat
        .post_message(GroupChatPost {
            channel_id: channel_id.clone(),
            project_id: Some(project_id.clone()),
            sender_kind: SenderKind::User,
            sender_id: "user".to_owned(),
            body: "Local message".to_owned(),
            reply_to_msg_id: None,
        })
        .await?;

    let history = group_chat_history_impl(
        &state,
        channel_id,
        Some(project_id.as_str().to_owned()),
        None,
    )
    .await?;
    assert_eq!(history.len(), 2);

    assert_eq!(history[0].source.as_deref(), Some("telegram"));
    assert_eq!(history[0].source_label.as_deref(), Some("Telegram"));
    assert_eq!(history[0].sender_name.as_deref(), Some("Alice (@alice)"));
    assert_eq!(history[0].sender_kind, "user");

    assert_eq!(history[1].source, None);
    assert_eq!(history[1].source_label, None);
    assert_eq!(history[1].sender_name.as_deref(), Some("You"));
    Ok(())
}
