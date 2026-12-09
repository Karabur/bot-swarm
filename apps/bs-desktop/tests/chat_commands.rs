//! Slash commands of the chat composer through the host commands: the registry lists `/new`
//! for a direct chat only, and `/new` moves the chat to a new session.

use anyhow::Result;
use bs_desktop::chat_commands::{
    chat_command_run_impl, chat_commands_list_impl, ChatCommandResult,
};
use bs_desktop::ipc_commands::{
    chat_history_impl, chat_send_message_impl, SESSION_DIVIDER_SENDER_ID,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::DesktopError;
use bs_proto::SessionId;
use bs_storage::AppPaths;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

async fn host(tmp: &TempDir) -> Result<DesktopHostState> {
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    Ok(DesktopHostState::init_with_deps(
        AppPaths::new(tmp.path()),
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

fn bot() -> Option<String> {
    Some("bot_a".to_owned())
}

async fn run_new(
    state: &DesktopHostState,
    session: Option<&SessionId>,
) -> Result<ChatCommandResult> {
    Ok(chat_command_run_impl(
        state,
        "new".to_owned(),
        None,
        bot(),
        None,
        session.map(ToString::to_string),
    )
    .await?)
}

fn new_session(result: ChatCommandResult) -> (SessionId, Option<SessionId>, bool) {
    match result {
        ChatCommandResult::NewSession {
            session_id,
            ended_session_id,
            reused,
        } => (session_id, ended_session_id, reused),
    }
}

#[tokio::test]
async fn the_registry_lists_new_for_a_direct_chat_and_nothing_for_a_group_chat() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;

    let direct = chat_commands_list_impl(&state, bot(), None, None, "direct".to_owned())?;
    assert_eq!(direct.len(), 1);
    let new = &direct[0];
    assert_eq!(new.name, "new");
    assert_eq!(
        new.description,
        "End this session and start a new one in this chat"
    );
    assert!(!new.takes_args);
    assert_eq!(new.args_hint, None);

    let group = chat_commands_list_impl(
        &state,
        None,
        Some("proj_a".to_owned()),
        None,
        "group".to_owned(),
    )?;
    assert!(group.is_empty());

    assert!(matches!(
        chat_commands_list_impl(&state, bot(), None, None, "dm".to_owned()),
        Err(DesktopError::InvalidArgument(_))
    ));
    Ok(())
}

#[tokio::test]
async fn new_moves_the_chat_to_a_fresh_session() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;

    // A chat with no session yet: `/new` just starts one.
    let (first, ended, reused) = new_session(run_new(&state, None).await?);
    assert_eq!(ended, None);
    assert!(!reused);
    let history = chat_history_impl(&state, bot(), None, None, None).await?;
    assert_eq!(history.session_id.as_ref(), Some(&first));
    assert_eq!(history.messages.len(), 1);
    assert_eq!(history.messages[0].sender_kind, "system");
    assert_eq!(history.messages[0].sender_id, SESSION_DIVIDER_SENDER_ID);
    assert_eq!(history.messages[0].body, "New session started");

    // Talk in it, then `/new` again (with the slash, as the pane may send it).
    chat_send_message_impl(
        &state,
        bot(),
        None,
        Some(first.to_string()),
        "hi".to_owned(),
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let h = chat_history_impl(&state, bot(), None, Some(first.to_string()), None).await?;
            if h.messages.len() >= 3 {
                return Ok::<_, DesktopError>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let (second, ended, reused) = new_session(
        chat_command_run_impl(
            &state,
            "/new".to_owned(),
            Some(String::new()),
            bot(),
            None,
            Some(first.to_string()),
        )
        .await?,
    );
    assert_ne!(second, first);
    assert_eq!(ended.as_ref(), Some(&first));
    assert!(!reused);

    // The chat shows the new, empty session; the old one stays readable by id.
    let history = chat_history_impl(&state, bot(), None, None, None).await?;
    assert_eq!(history.session_id.as_ref(), Some(&second));
    assert_eq!(history.messages.len(), 1);
    assert_eq!(history.messages[0].sender_id, SESSION_DIVIDER_SENDER_ID);
    let old = chat_history_impl(&state, bot(), None, Some(first.to_string()), None).await?;
    assert!(old.messages.iter().any(|m| m.body == "hi"));

    // The ended session takes no new message.
    let refused = chat_send_message_impl(
        &state,
        bot(),
        None,
        Some(first.to_string()),
        "late".to_owned(),
    )
    .await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.to_string().contains("has ended")),
        "{refused:?}"
    );

    // A second `/new` on the blank session keeps it.
    let (third, ended, reused) = new_session(run_new(&state, Some(&second)).await?);
    assert_eq!(third, second);
    assert_eq!(ended, None);
    assert!(reused);
    Ok(())
}

#[tokio::test]
async fn bad_command_calls_are_refused() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;

    let unknown = chat_command_run_impl(&state, "nope".to_owned(), None, bot(), None, None).await;
    assert!(unknown.is_err_and(|e| e.to_string().contains("unknown chat command `/nope`")));

    let with_args = chat_command_run_impl(
        &state,
        "new".to_owned(),
        Some("now".to_owned()),
        bot(),
        None,
        None,
    )
    .await;
    assert!(with_args.is_err_and(|e| e.to_string().contains("takes no arguments")));

    let no_bot = chat_command_run_impl(&state, "new".to_owned(), None, None, None, None).await;
    assert!(no_bot.is_err_and(|e| e.to_string().contains("bot_id")));

    // The session the pane names must be this Bot's.
    let (theirs, _, _) = new_session(
        chat_command_run_impl(
            &state,
            "new".to_owned(),
            None,
            Some("bot_b".to_owned()),
            None,
            None,
        )
        .await?,
    );
    let mismatch = run_new(&state, Some(&theirs)).await;
    assert!(mismatch.is_err_and(|e| e.to_string().contains("another bot or project")));
    Ok(())
}
