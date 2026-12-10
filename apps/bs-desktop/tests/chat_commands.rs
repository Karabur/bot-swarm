//! Slash commands of the chat composer through the host commands: the registry lists `/new`
//! for a direct chat only, and `/new` starts another chat of the Bot and keeps the old one.

use anyhow::Result;
use bs_desktop::chat_commands::{
    chat_command_run_impl, chat_commands_list_impl, ChatCommandResult,
};
use bs_desktop::ipc_commands::{chat_history_impl, chat_list_impl, chat_send_message_impl};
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

fn new_session(result: ChatCommandResult) -> (SessionId, bool) {
    match result {
        ChatCommandResult::NewSession { session_id, reused } => (session_id, reused),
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
        "Start a new chat with this Bot (this one stays in the list)"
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

/// Waits until chat `session` holds at least `count` messages.
async fn wait_for_messages(
    state: &DesktopHostState,
    session: &SessionId,
    count: usize,
) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let h = chat_history_impl(state, bot(), None, Some(session.to_string()), None).await?;
            if h.messages.len() >= count {
                return Ok::<_, DesktopError>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    Ok(())
}

async fn listed(state: &DesktopHostState) -> Result<Vec<(SessionId, String)>> {
    Ok(chat_list_impl(state, "bot_a".to_owned(), None)
        .await?
        .into_iter()
        .map(|c| (c.session_id, c.title))
        .collect())
}

#[tokio::test]
async fn new_starts_another_chat_and_keeps_the_old_one() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    assert!(listed(&state).await?.is_empty());

    // A Bot with no chat yet: `/new` starts one, empty and named "New chat".
    let (first, reused) = new_session(run_new(&state, None).await?);
    assert!(!reused);
    let history = chat_history_impl(&state, bot(), None, None, None).await?;
    assert_eq!(history.session_id.as_ref(), Some(&first));
    assert!(history.messages.is_empty());
    assert_eq!(
        listed(&state).await?,
        vec![(first.clone(), "New chat".to_owned())]
    );

    // Talk in it, then `/new` again (with the slash, as the pane may send it).
    chat_send_message_impl(
        &state,
        bot(),
        None,
        Some(first.to_string()),
        "hi there".to_owned(),
    )
    .await?;
    wait_for_messages(&state, &first, 2).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (second, reused) = new_session(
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
    assert!(!reused);

    // Without a session id the history is the newest chat; both chats are listed.
    let history = chat_history_impl(&state, bot(), None, None, None).await?;
    assert_eq!(history.session_id.as_ref(), Some(&second));
    assert!(history.messages.is_empty());
    assert_eq!(
        listed(&state).await?,
        vec![
            (second.clone(), "New chat".to_owned()),
            (first.clone(), "hi there".to_owned()),
        ]
    );

    // The older chat is reopened and takes a new message; it becomes the newest.
    tokio::time::sleep(Duration::from_millis(5)).await;
    chat_send_message_impl(
        &state,
        bot(),
        None,
        Some(first.to_string()),
        "still here".to_owned(),
    )
    .await?;
    wait_for_messages(&state, &first, 4).await?;
    let old = chat_history_impl(&state, bot(), None, Some(first.to_string()), None).await?;
    assert!(old.messages.iter().any(|m| m.body == "hi there"));
    assert!(old.messages.iter().any(|m| m.body == "still here"));
    assert_eq!(listed(&state).await?[0].0, first);

    // `/new` while the Bot has a blank chat returns that chat.
    let (third, reused) = new_session(run_new(&state, Some(&first)).await?);
    assert_eq!(third, second);
    assert!(reused);
    Ok(())
}

#[tokio::test]
async fn chat_list_needs_a_valid_bot() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = host(&tmp).await?;
    assert!(chat_list_impl(&state, String::new(), None).await.is_err());
    assert!(
        chat_list_impl(&state, "bot_a".to_owned(), Some("  ".to_owned()))
            .await
            .is_err()
    );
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
    let (theirs, _) = new_session(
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
