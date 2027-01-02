//! End-to-end offline tests for the Telegram team adapter using a mock Telegram Bot API server.

use anyhow::Result;
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::routing::{get, post};
use axum::{Json, Router};
use bs_core::{
    AllowAllV1PolicyGate, BoxFuture, CancellationToken, GroupChatPost, GroupChatRouter,
    RegisteredProject, SenderKind, SessionExecutor, SessionScheduler, SessionTurnContext,
    SessionTurnResult, WorldHub,
};
use bs_proto::{
    BotId, BotManifest, NodeId, PolicyGate, ProjectId, ProjectManifest, WorldNode,
};
use bs_runtime::telegram::{
    TelegramApiClient, TelegramService, TgChat, TgMessage, TgMessageEntity, TgPhotoSize, TgUpdate,
    TgUser, UpsertTelegramUserInput,
};
use bs_sandbox::WorktreeManager;
use bs_storage::{
    AppPaths, BotRecord, ProjectRecord, StorageDb, StoredTrustStatus,
    GROUP_MESSAGE_SOURCE_TELEGRAM,
};
use bs_vault::{InMemorySecretStore, SecretStore};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;
use zeroize::Zeroizing;

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde";

#[derive(Debug, Clone)]
struct RecordedCall {
    token: String,
    method: String,
    body: String,
}

#[derive(Default)]
struct MockTelegramState {
    bots_by_token: HashMap<String, TgUser>,
    files_by_id: HashMap<String, (String, Vec<u8>)>,
    calls: Vec<RecordedCall>,
    next_msg_id: i64,
}

async fn start_mock_telegram_server(
    state: Arc<Mutex<MockTelegramState>>,
) -> Result<(String, tokio::task::JoinHandle<()>)> {
    let app = Router::new()
        .route(
            "/bot{token}/{method}",
            post(
                |AxumPath((token, method)): AxumPath<(String, String)>,
                 AxumState(st): AxumState<Arc<Mutex<MockTelegramState>>>,
                 body: String| async move {
                    let mut guard = st.lock().unwrap_or_else(|p| p.into_inner());
                    guard.calls.push(RecordedCall {
                        token: token.clone(),
                        method: method.clone(),
                        body: body.clone(),
                    });
                    match method.as_str() {
                        "getMe" => {
                            if let Some(bot) = guard.bots_by_token.get(&token) {
                                Json(json!({ "ok": true, "result": bot }))
                            } else {
                                Json(json!({
                                    "ok": false,
                                    "error_code": 401,
                                    "description": "Unauthorized"
                                }))
                            }
                        }
                        "getUpdates" => Json(json!({ "ok": true, "result": [] })),
                        "sendChatAction" => Json(json!({ "ok": true, "result": true })),
                        "sendMessage" | "sendPhoto" => {
                            guard.next_msg_id += 1;
                            let msg_id = guard.next_msg_id;
                            let parsed: Value =
                                serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                            let chat_id = parsed["chat_id"].as_i64().unwrap_or(-100999);
                            Json(json!({
                                "ok": true,
                                "result": {
                                    "message_id": msg_id,
                                    "chat": { "id": chat_id, "type": "supergroup", "title": "Team" },
                                    "date": 1700000000,
                                    "text": parsed["text"].as_str().unwrap_or("")
                                }
                            }))
                        }
                        "getFile" => {
                            let parsed: Value =
                                serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                            let fid = parsed["file_id"].as_str().unwrap_or_default();
                            if let Some((path, bytes)) = guard.files_by_id.get(fid) {
                                Json(json!({
                                    "ok": true,
                                    "result": {
                                        "file_id": fid,
                                        "file_size": bytes.len(),
                                        "file_path": path
                                    }
                                }))
                            } else {
                                Json(json!({
                                    "ok": false,
                                    "error_code": 400,
                                    "description": "file not found"
                                }))
                            }
                        }
                        "exportChatInviteLink" => Json(json!({
                            "ok": true,
                            "result": "https://t.me/+MockInviteLink"
                        })),
                        other => Json(json!({
                            "ok": false,
                            "error_code": 404,
                            "description": format!("unsupported method {other}")
                        })),
                    }
                },
            ),
        )
        .route(
            "/file/bot{token}/{*file_path}",
            get(
                |AxumPath((_token, file_path)): AxumPath<(String, String)>,
                 AxumState(st): AxumState<Arc<Mutex<MockTelegramState>>>| async move {
                    let guard = st.lock().unwrap_or_else(|p| p.into_inner());
                    for (path, bytes) in guard.files_by_id.values() {
                        if path == &file_path {
                            return bytes.clone();
                        }
                    }
                    Vec::new()
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), handle))
}

#[derive(Debug)]
struct EchoExecutor;

impl SessionExecutor for EchoExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async move {
            let bot = ctx
                .bot_id
                .as_ref()
                .map(|b| b.as_str())
                .unwrap_or("unknown");
            let reply = format!("Hello from **{bot}**! Saw: [link](https://example.com/ok)");
            ctx.events.assistant_text(&reply);
            Ok(SessionTurnResult::completed(reply))
        })
    }
}

#[tokio::test]
async fn telegram_team_flow_one_click_setup_access_dedupe_images_and_per_bot_replies() -> Result<()>
{
    let tmp = TempDir::new()?;
    let paths = AppPaths::new(tmp.path().join("home"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;

    let node_id = NodeId::new("node_tg_test");
    let world_hub = Arc::new(WorldHub::new(WorldNode {
        id: node_id.clone(),
        name: "test".to_owned(),
        online: true,
        os: "macos".to_owned(),
        is_local: true,
        last_seen_ms: Some(1),
    }));
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let scheduler = Arc::new(SessionScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&world_hub),
        Arc::clone(&policy_gate),
        Arc::new(EchoExecutor),
        Arc::new(WorktreeManager::new()),
    ));
    let group_chat = Arc::new(GroupChatRouter::new(
        node_id,
        db.clone(),
        Arc::clone(&world_hub),
        Arc::clone(&policy_gate),
    ));
    group_chat.attach_scheduler(&scheduler);

    // Seed 1 project + 2 bots.
    let project_id = ProjectId::new("proj_alpha");
    let proj_manifest: ProjectManifest = toml::from_str(
        r#"
project_id = "proj_alpha"
name = "Alpha"
"#,
    )?;
    db.projects()
        .upsert_project(&ProjectRecord {
            project_id: project_id.clone(),
            name: "Alpha".to_owned(),
            anchor_path: tmp.path().display().to_string(),
            repo_path: None,
            manifest: proj_manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    scheduler.register_project(RegisteredProject {
        project_id: project_id.clone(),
        name: "Alpha".to_owned(),
        manifest: proj_manifest,
        repo_root: None,
        worktrees_base_dir: None,
    });

    let bot_dev = BotId::new("bot_developer");
    let bot_rev = BotId::new("bot_reviewer");
    for (bid, name) in [(&bot_dev, "Developer"), (&bot_rev, "Reviewer")] {
        let manifest: BotManifest = toml::from_str(&format!(
            r#"
id = "{bid}"
name = "{name}"
harness = "cli:claude"
"#
        ))?;
        db.bots()
            .upsert_bot(&BotRecord {
                scope_project_id: Some(project_id.clone()),
                bot_id: bid.clone(),
                workspace_path: tmp.path().join(bid.as_str()).display().to_string(),
                manifest: manifest.clone(),
                trust_status: StoredTrustStatus::Trusted,
                paused: false,
                updated_at_ms: 1,
            })
            .await?;
        scheduler.register_bot(Some(project_id.clone()), bid.clone(), manifest, None);
    }

    // Start mock Telegram Bot API server with 2 distinct bot accounts + 1 downloadable PNG.
    let mock_state = Arc::new(Mutex::new(MockTelegramState {
        next_msg_id: 500,
        ..MockTelegramState::default()
    }));
    {
        let mut st = mock_state.lock().unwrap_or_else(|p| p.into_inner());
        st.bots_by_token.insert(
            "111:DEV_SECRET".to_owned(),
            TgUser {
                id: 111000,
                is_bot: true,
                first_name: "Alpha Dev".to_owned(),
                last_name: None,
                username: Some("alpha_dev_bot".to_owned()),
                can_join_groups: Some(true),
                can_read_all_group_messages: Some(true),
            },
        );
        st.bots_by_token.insert(
            "222:REV_SECRET".to_owned(),
            TgUser {
                id: 222000,
                is_bot: true,
                first_name: "Alpha Reviewer".to_owned(),
                last_name: None,
                username: Some("alpha_rev_bot".to_owned()),
                can_join_groups: Some(true),
                can_read_all_group_messages: Some(true),
            },
        );
        st.files_by_id.insert(
            "photo_file_1".to_owned(),
            ("photos/shot.png".to_owned(), PNG_BYTES.to_vec()),
        );
    }
    let (api_base, server_handle) = start_mock_telegram_server(Arc::clone(&mock_state)).await?;

    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let service = TelegramService::with_api_client(
        db.clone(),
        paths.clone(),
        Arc::clone(&store),
        Arc::clone(&group_chat),
        Arc::clone(&scheduler),
        TelegramApiClient::new(api_base),
    );

    // 1. Connect each Bot with its own Telegram token.
    let dev_acc = service
        .connect_bot(&bot_dev, Zeroizing::new("111:DEV_SECRET".to_owned()), "user")
        .await
        .map_err(anyhow::Error::msg)?;
    let rev_acc = service
        .connect_bot(&bot_rev, Zeroizing::new("222:REV_SECRET".to_owned()), "user")
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(dev_acc.username, "alpha_dev_bot");
    assert_eq!(rev_acc.username, "alpha_rev_bot");

    // Reusing the same Telegram account on a second Bot is rejected.
    let dup_err = service
        .connect_bot(&bot_rev, Zeroizing::new("111:DEV_SECRET".to_owned()), "user")
        .await
        .unwrap_err();
    assert!(dup_err.contains("already linked"), "{dup_err}");

    // View never leaks tokens.
    let view_json = serde_json::to_string(&service.view().await.map_err(anyhow::Error::msg)?)?;
    assert!(!view_json.contains("DEV_SECRET"));
    assert!(!view_json.contains("REV_SECRET"));

    // 2. One-click User Pairing via `/start pair_<token>`.
    let pair_link = service
        .create_user_pair_link(Some(&bot_dev), None)
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(pair_link.url.starts_with("https://t.me/alpha_dev_bot?start=pair_"));

    let alice = TgUser {
        id: 42001,
        is_bot: false,
        first_name: "Alice".to_owned(),
        last_name: Some("Smith".to_owned()),
        username: Some("alice".to_owned()),
        can_join_groups: None,
        can_read_all_group_messages: None,
    };
    service
        .handle_update(
            &dev_acc,
            "111:DEV_SECRET",
            TgUpdate {
                update_id: 1,
                message: Some(TgMessage {
                    message_id: 10,
                    from: Some(alice.clone()),
                    chat: TgChat {
                        id: 42001,
                        chat_type: "private".to_owned(),
                        title: None,
                        username: Some("alice".to_owned()),
                        first_name: Some("Alice".to_owned()),
                    },
                    date: 1700000001,
                    text: Some(format!("/start {}", pair_link.token)),
                    caption: None,
                    entities: vec![],
                    caption_entities: vec![],
                    photo: vec![],
                    document: None,
                    reply_to_message: None,
                }),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;

    let stored_alice = db.telegram().get_user(42001).await?.expect("alice paired");
    assert_eq!(stored_alice.display_name, "Alice Smith");
    assert!(stored_alice.allowed);

    // 3. One-click Project Group Link via `/start@alpha_dev_bot bs_proj_<token>`.
    let group_link = service
        .create_project_group_link(&project_id, Some(&bot_dev))
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(group_link
        .url
        .starts_with("https://t.me/alpha_dev_bot?startgroup=bs_proj_"));

    let tg_group = TgChat {
        id: -1001234567890,
        chat_type: "supergroup".to_owned(),
        title: Some("Alpha Private Team".to_owned()),
        username: None,
        first_name: None,
    };
    service
        .handle_update(
            &dev_acc,
            "111:DEV_SECRET",
            TgUpdate {
                update_id: 2,
                message: Some(TgMessage {
                    message_id: 20,
                    from: Some(alice.clone()),
                    chat: tg_group.clone(),
                    date: 1700000002,
                    text: Some(format!("/start@alpha_dev_bot {}", group_link.token)),
                    caption: None,
                    entities: vec![],
                    caption_entities: vec![],
                    photo: vec![],
                    document: None,
                    reply_to_message: None,
                }),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;

    let linked_chat = db
        .telegram()
        .get_project_chat(&project_id)
        .await?
        .expect("project linked");
    assert_eq!(linked_chat.telegram_chat_id, -1001234567890);
    assert_eq!(linked_chat.chat_title, "Alpha Private Team");

    // 4. Access check: Alice has NOT been granted Project access (No) yet -> message ignored!
    let group_msg_denied = TgMessage {
        message_id: 30,
        from: Some(alice.clone()),
        chat: tg_group.clone(),
        date: 1700000003,
        text: Some("Should be ignored before access".to_owned()),
        caption: None,
        entities: vec![],
        caption_entities: vec![],
        photo: vec![],
        document: None,
        reply_to_message: None,
    };
    service
        .handle_update(
            &dev_acc,
            "111:DEV_SECRET",
            TgUpdate {
                update_id: 3,
                message: Some(group_msg_denied),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;

    let channel_id = bs_core::project_workspace_channel_id(&project_id);
    assert!(
        db.group_chat()
            .list_group_messages_since_hlc(&channel_id, None, None)
            .await?
            .is_empty(),
        "user without Project access must not be accepted in group chat"
    );

    // 5. Grant Alice Project access = Yes, then send a message with @alpha_dev_bot mention,
    //    a hidden text_link URL, AND a photo. Deliver the SAME update to BOTH bots to verify
    //    deduplication!
    service
        .set_user_project_access(42001, &project_id, true, "user")
        .await
        .map_err(anyhow::Error::msg)?;

    let caption = "@alpha_dev_bot check spec";
    let group_msg_ok = TgMessage {
        message_id: 31,
        from: Some(alice.clone()),
        chat: tg_group.clone(),
        date: 1700000004,
        text: None,
        caption: Some(caption.to_owned()),
        entities: vec![],
        caption_entities: vec![
            TgMessageEntity {
                kind: "mention".to_owned(),
                offset: 0,
                length: 14,
                url: None,
            },
            TgMessageEntity {
                kind: "text_link".to_owned(),
                offset: 21,
                length: 4,
                url: Some("https://example.com/spec".to_owned()),
            },
        ],
        photo: vec![TgPhotoSize {
            file_id: "photo_file_1".to_owned(),
            file_unique_id: "uniq1".to_owned(),
            width: 800,
            height: 600,
            file_size: Some(PNG_BYTES.len() as u64),
        }],
        document: None,
        reply_to_message: None,
    };

    service
        .handle_update(
            &dev_acc,
            "111:DEV_SECRET",
            TgUpdate {
                update_id: 4,
                message: Some(group_msg_ok.clone()),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;
    // Second bot receives the exact same Telegram message -> must deduplicate!
    service
        .handle_update(
            &rev_acc,
            "222:REV_SECRET",
            TgUpdate {
                update_id: 5,
                message: Some(group_msg_ok),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;

    // Wait for Developer's reply to land in group_messages and mirror back to Telegram.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let msgs = db
            .group_chat()
            .list_group_messages_since_hlc(&channel_id, None, None)
            .await?;
        let sent_to_group = {
            let st = mock_state.lock().unwrap_or_else(|p| p.into_inner());
            st.calls
                .iter()
                .any(|c| c.method == "sendMessage" && c.token == "111:DEV_SECRET" && c.body.contains("bot_developer"))
        };
        if msgs.len() >= 2 && sent_to_group {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for bot reply and Telegram mirror (msgs={}, calls={:?})",
            msgs.len(),
            mock_state.lock().unwrap_or_else(|p| p.into_inner()).calls
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    let msgs = db
        .group_chat()
        .list_group_messages_since_hlc(&channel_id, None, None)
        .await?;
    assert_eq!(msgs.len(), 2, "must have 1 deduped Telegram user msg + 1 dev bot reply");

    // Verify stored Telegram message is tagged as from Telegram with converted URL, mention & image!
    let tg_msg = &msgs[0];
    assert_eq!(tg_msg.source, GROUP_MESSAGE_SOURCE_TELEGRAM);
    assert_eq!(
        tg_msg.source_meta.as_ref().and_then(|m| m["display_name"].as_str()),
        Some("Alice Smith")
    );
    assert!(tg_msg.body.contains("@developer"), "body={}", tg_msg.body);
    assert!(
        tg_msg.body.contains("[spec](https://example.com/spec)"),
        "body={}",
        tg_msg.body
    );
    assert_eq!(tg_msg.attachments.len(), 1);
    assert_eq!(tg_msg.attachments[0].mime, "image/png");
    assert!(tg_msg.body.contains("![image 1]("), "body={}", tg_msg.body);

    // Verify Developer replied in Bot Swarm AND mirrored back using Developer's OWN Telegram token.
    let bot_reply = &msgs[1];
    assert_eq!(bot_reply.sender_kind, "bot");
    assert_eq!(bot_reply.sender_id, "bot_developer");

    let dev_sent = {
        let st = mock_state.lock().unwrap_or_else(|p| p.into_inner());
        st.calls
            .iter()
            .find(|c| {
                c.method == "sendMessage"
                    && c.token == "111:DEV_SECRET"
                    && c.body.contains("bot_developer")
            })
            .cloned()
    }
    .expect("Developer bot should send its reply using its own Telegram bot token");
    assert!(dev_sent.body.contains("<b>bot_developer</b>"), "{}", dev_sent.body);
    assert!(
        dev_sent.body.contains("<a href=\\\"https://example.com/ok\\\">link</a>"),
        "{}",
        dev_sent.body
    );

    // 6. Test Direct Message access control (Bot access Yes/No).
    let dm_msg = TgMessage {
        message_id: 40,
        from: Some(alice.clone()),
        chat: TgChat {
            id: 42001,
            chat_type: "private".to_owned(),
            title: None,
            username: Some("alice".to_owned()),
            first_name: Some("Alice".to_owned()),
        },
        date: 1700000010,
        text: Some("Private ping".to_owned()),
        caption: None,
        entities: vec![],
        caption_entities: vec![],
        photo: vec![],
        document: None,
        reply_to_message: None,
    };
    // Bot access is No -> ignored.
    service
        .handle_update(
            &dev_acc,
            "111:DEV_SECRET",
            TgUpdate {
                update_id: 6,
                message: Some(dm_msg.clone()),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(
        db.sessions()
            .list_sessions(None, Some(&bot_dev))
            .await?
            .into_iter()
            .filter(|s| s
                .channel_key
                .as_deref()
                .is_some_and(|k| k.starts_with("telegram:dm:")))
            .count()
            == 0,
        "DM must be ignored when bot access is No"
    );

    // Grant Bot access = Yes -> accepted and answered in Telegram DM!
    service
        .set_user_bot_access(42001, &bot_dev, true, "user")
        .await
        .map_err(anyhow::Error::msg)?;
    service
        .handle_update(
            &dev_acc,
            "111:DEV_SECRET",
            TgUpdate {
                update_id: 7,
                message: Some(dm_msg),
                my_chat_member: None,
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;

    let dm_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let replied = {
            let st = mock_state.lock().unwrap_or_else(|p| p.into_inner());
            st.calls
                .iter()
                .any(|c| c.method == "sendMessage" && c.body.contains("42001") && c.body.contains("bot_developer"))
        };
        if replied {
            break;
        }
        assert!(tokio::time::Instant::now() < dm_deadline, "timed out waiting for DM reply");
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    // 7. Reject adding a Bot's own Telegram account ID as a human Telegram user.
    let bot_as_user_err = service
        .upsert_user(
            UpsertTelegramUserInput {
                telegram_user_id: 111000,
                username: Some("alpha_dev_bot".to_owned()),
                display_name: "Bot".to_owned(),
                allowed: true,
                allow_direct_messages: true,
                allow_group_chats: true,
            },
            "user",
        )
        .await
        .unwrap_err();
    assert!(bot_as_user_err.contains("not a human user"), "{bot_as_user_err}");

    // 8. Local Bot Swarm post mirrors to Telegram group as well.
    group_chat
        .post_message(GroupChatPost {
            channel_id: channel_id.clone(),
            project_id: Some(project_id.clone()),
            sender_kind: SenderKind::User,
            sender_id: "user".to_owned(),
            body: "Local desktop update for @reviewer".to_owned(),
            reply_to_msg_id: None,
        })
        .await?;

    let relay_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let relayed = {
            let st = mock_state.lock().unwrap_or_else(|p| p.into_inner());
            st.calls.iter().any(|c| {
                c.method == "sendMessage"
                    && c.body.contains("You (Bot Swarm):")
                    && c.body.contains("@alpha_rev_bot")
            })
        };
        if relayed {
            break;
        }
        assert!(tokio::time::Instant::now() < relay_deadline, "timed out waiting for local relay");
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }

    service.shutdown().await;
    server_handle.abort();
    Ok(())
}
