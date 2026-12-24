//! A Bot's direct chats: several per Bot and Project, and `/new` to start one.
//!
//! A **direct chat** of a Bot in a Project (or in none) is a `chat` session without a group
//! channel key. A Bot can have several; the sidebar lists them under the Bot, newest activity
//! first ([`SessionScheduler::list_direct_chats`]). Each chat keeps its own session: its own
//! history, its own agent CLI conversation (the resume id is stored per session) and its own
//! FIFO of turns.
//!
//! The user can **finish** a chat ([`SessionScheduler::finish_direct_chat`]) when its work is
//! done: the sidebar moves it to the Bot's "Completed" group, and the chat takes no user
//! message until the user resumes it ([`SessionScheduler::resume_direct_chat`]). Its history
//! stays readable. The callback of a task that the chat started is still delivered to it. A
//! chat that works or waits (a turn runs, waits for input or is queued) cannot be finished:
//! the user stops it first. A finished chat is never the Bot's "latest" chat, and `/new` does
//! not reuse it.
//!
//! [`SessionScheduler::start_new_direct_chat`] (`/new`, and the "+" of a Bot in the sidebar)
//! starts a new chat for the Bot. The other chats are not touched: a running turn goes on, and
//! the callbacks of the tasks they started still go to them. When the Bot already has a blank
//! chat (nothing was said in it), `/new` returns that chat instead: pressing "+" twice does not
//! pile up empty chats. `/new` calls are serialized (`ChatLane::session_switch`), so two at
//! once cannot both create a chat.
//!
//! A chat's title is its first user message, shortened to one line ([`direct_chat_title`]);
//! [`NEW_CHAT_TITLE`] until there is one. The user can give it another title
//! ([`SessionScheduler::rename_direct_chat`]). A list also shows the start of the last message
//! ([`message_preview`]).
//!
//! Chats that an older build ended with `/new` (one chat per Bot) carry a `chat_session_ended`
//! event. It is ignored now: they are listed and can be reopened like any other chat.

use super::{
    now_ms_i64, session_record_to_world, task_callback_prompt, ChatLane, ChatTurn, ChatTurnOrigin,
    SessionScheduler, TaskCallbackEvent, TASK_CALLBACK_EVENT_ROLE,
};
use crate::error::{CoreError, Result};
use bs_proto::{ActivityKind, BotId, ProjectId, SessionId, SessionKind};
use bs_storage::retention::CHAT_TITLE_EVENT_ROLE;
use bs_storage::{DirectChatRecord, DirectChatScope, NewSessionEvent, SessionRecord, StorageDb};
use std::sync::Arc;

/// Session event role of the first event of a session that an older build's `/new` started.
/// The transcript still shows it as a divider in those chats; new chats do not get it.
pub const CHAT_SESSION_STARTED_EVENT_ROLE: &str = "chat_session_started";

/// The title of a direct chat with no user message yet.
pub const NEW_CHAT_TITLE: &str = "New chat";

/// Most characters of a chat title made from the first user message (an ellipsis follows).
pub const CHAT_TITLE_MAX_CHARS: usize = 60;

/// Most characters of a title that the user gives a chat.
pub const USER_TITLE_MAX_CHARS: usize = 120;

/// Most characters of [`message_preview`] (an ellipsis follows).
const PREVIEW_MAX_CHARS: usize = 160;

/// Roles of the events that make a chat session non-blank: something was said in it, or an
/// agent conversation exists for it.
const SPOKEN_ROLES: &[&str] = &[
    "user",
    "assistant",
    "system",
    TASK_CALLBACK_EVENT_ROLE,
    bs_storage::retention::HARNESS_SESSION_EVENT_ROLE,
];

/// What [`SessionScheduler::start_new_direct_chat`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDirectChat {
    /// The chat to open.
    pub session_id: SessionId,
    /// `true` when the Bot's blank chat is returned instead of a new one.
    pub reused: bool,
}

/// One direct chat of a Bot, as the sidebar lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectChatSummary {
    pub session_id: SessionId,
    /// The Project the chat belongs to; `None` for a chat outside any Project.
    pub project_id: Option<ProjectId>,
    /// The title the user gave it, else the first user message, shortened to one line;
    /// [`NEW_CHAT_TITLE`] until there is one.
    pub title: String,
    /// The start of the last message, in one line of plain text.
    pub last_text: Option<String>,
    /// `true` when the user wrote the last message.
    pub last_from_user: bool,
    pub created_at_ms: i64,
    /// Last activity (a turn started or ended, the chat was finished or resumed).
    pub updated_at_ms: i64,
    /// When the user finished the chat; `None` while it is active.
    pub finished_at_ms: Option<i64>,
}

/// The title of a direct chat whose first user message with text is `first_user_text`: its
/// first non-empty line with the white space collapsed, cut at [`CHAT_TITLE_MAX_CHARS`]
/// characters with an ellipsis. [`NEW_CHAT_TITLE`] when there is no such message.
pub fn direct_chat_title(first_user_text: Option<&str>) -> String {
    let line = first_user_text
        .unwrap_or_default()
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|line| !line.is_empty());
    let Some(line) = line else {
        return NEW_CHAT_TITLE.to_owned();
    };
    shorten(&line, CHAT_TITLE_MAX_CHARS)
}

/// `line` cut at `max` characters, with an ellipsis when something is cut.
fn shorten(line: &str, max: usize) -> String {
    let mut chars = line.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

/// The start of a message as one line of plain text for a list: without Markdown marks and
/// code blocks. `None` when nothing is left.
pub fn message_preview(text: &str) -> Option<String> {
    let mut in_code = false;
    let mut words: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        let line = line.trim_start_matches(['#', '>']).trim_start();
        let line = ["- ", "* ", "+ "]
            .iter()
            .find_map(|mark| line.strip_prefix(mark))
            .unwrap_or(line);
        words.extend(
            line.replace("**", "")
                .replace('`', "")
                .split_whitespace()
                .map(str::to_owned),
        );
    }
    (!words.is_empty()).then(|| shorten(&words.join(" "), PREVIEW_MAX_CHARS))
}

fn summary_of(chat: DirectChatRecord) -> DirectChatSummary {
    let last = chat.last_message;
    DirectChatSummary {
        title: chat
            .user_title
            .unwrap_or_else(|| direct_chat_title(chat.first_user_text.as_deref())),
        last_from_user: last.as_ref().is_some_and(|m| m.role == "user"),
        last_text: last.and_then(|m| message_preview(&m.text)),
        session_id: chat.record.session_id,
        project_id: chat.record.project_id,
        created_at_ms: chat.record.created_at_ms,
        updated_at_ms: chat.record.updated_at_ms,
        finished_at_ms: chat.finished_at_ms,
    }
}

/// The direct chats of `bot_id` in `scope`, newest activity first.
pub(super) async fn list_direct_chats(
    db: &StorageDb,
    scope: DirectChatScope<'_>,
    bot_id: &BotId,
) -> Result<Vec<DirectChatSummary>> {
    Ok(db
        .sessions()
        .list_direct_chats(scope, bot_id)
        .await?
        .into_iter()
        .map(summary_of)
        .collect())
}

/// The most recently used direct chat of `bot_id` in `project_id` that is not finished.
pub(super) async fn latest_direct_chat(
    db: &StorageDb,
    project_id: Option<&ProjectId>,
    bot_id: &BotId,
) -> Result<Option<SessionRecord>> {
    Ok(db
        .sessions()
        .list_direct_chats(DirectChatScope::Project(project_id), bot_id)
        .await?
        .into_iter()
        .find(|chat| chat.finished_at_ms.is_none())
        .map(|chat| chat.record))
}

/// `true` when nothing was said in `record` and no turn waits or runs in it.
async fn chat_is_blank(db: &StorageDb, record: &SessionRecord) -> Result<bool> {
    if !record.state.is_terminal() {
        return Ok(false);
    }
    let spoken = db
        .sessions()
        .list_session_events_tail(&record.session_id, SPOKEN_ROLES, 1)
        .await?;
    if !spoken.is_empty() {
        return Ok(false);
    }
    Ok(!db
        .sessions()
        .list_pending_chat_turns()
        .await?
        .iter()
        .any(|t| t.session_id == record.session_id))
}

/// Records `callback` in chat session `target` and queues its callback turn there (persisted
/// first, so a restart replays it).
pub(super) async fn queue_callback_in(
    chat: &Arc<ChatLane>,
    target: &SessionRecord,
    callback: &TaskCallbackEvent,
    now: i64,
) -> Result<()> {
    let prompt = task_callback_prompt(callback);
    let mut payload = serde_json::to_value(callback)?;
    // `text` is what the chat history shows the model for this event.
    if let Some(map) = payload.as_object_mut() {
        map.insert("text".to_owned(), serde_json::Value::String(prompt.clone()));
    }
    chat.db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: target.session_id.clone(),
            seq: None,
            role: TASK_CALLBACK_EVENT_ROLE.to_owned(),
            payload,
            created_at_ms: now,
        })
        .await?;
    if target.kind != SessionKind::Chat {
        return Ok(());
    }
    let turn_origin = ChatTurnOrigin::TaskCallback {
        task_session_id: callback.task_session_id.clone(),
    };
    let origin_json = serde_json::to_value(&turn_origin)?;
    let pending_id = chat
        .db
        .sessions()
        .insert_pending_chat_turn(
            &target.session_id,
            &prompt,
            turn_origin.as_str(),
            Some(&origin_json),
            now,
        )
        .await?;
    chat.dispatch(
        target,
        ChatTurn {
            pending_id,
            epoch: 0,
            input_prompt: prompt,
            attachments: Vec::new(),
            done_tx: None,
        },
    )
}

impl SessionScheduler {
    /// The direct chats of `bot_id` in `scope` (one Project, no Project, or every Project),
    /// newest activity first, with their titles. Group chat sessions are not listed.
    pub async fn list_direct_chats(
        &self,
        scope: DirectChatScope<'_>,
        bot_id: &BotId,
    ) -> Result<Vec<DirectChatSummary>> {
        list_direct_chats(&self.db, scope, bot_id).await
    }

    /// The active direct chat of `bot_id` in `project_id` that was used last: the one a chat
    /// pane opens for the Bot when it names no chat. `None` when the Bot has no active chat.
    pub async fn latest_direct_chat(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> Result<Option<SessionRecord>> {
        latest_direct_chat(&self.db, project_id, bot_id).await
    }

    /// `/new`: starts a new direct chat of `bot_id` in `project_id` with `title` (the session
    /// title; the sidebar names the chat by its first message). The Bot's other chats go on
    /// as they are. When the Bot has an active blank chat, that chat is returned instead
    /// (`reused`).
    pub async fn start_new_direct_chat(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        title: String,
    ) -> Result<NewDirectChat> {
        self.ensure_bot_attached(project_id.as_ref(), Some(&bot_id))?;
        let _switch = self.chat.session_switch.lock().await;

        for chat in self
            .db
            .sessions()
            .list_direct_chats(DirectChatScope::Project(project_id.as_ref()), &bot_id)
            .await?
        {
            // A chat with a user message is not blank; skip the other queries. A chat that the
            // user gave a title is not blank either: it is about something.
            if chat.finished_at_ms.is_none()
                && chat.first_user_text.is_none()
                && chat.user_title.is_none()
                && chat_is_blank(&self.db, &chat.record).await?
            {
                return Ok(NewDirectChat {
                    session_id: chat.record.session_id,
                    reused: true,
                });
            }
        }

        let session_id = self
            .start_chat_session(
                project_id,
                Some(bot_id),
                None,
                title,
                Some(bs_proto::TriggerProvenance::UserInteractive),
            )
            .await?;
        Ok(NewDirectChat {
            session_id,
            reused: false,
        })
    }

    /// Finishes the direct chat `session_id`: it moves to the Bot's "Completed" group and takes
    /// no user message until [`Self::resume_direct_chat`]. Refused while the chat works or
    /// waits (a turn runs, waits for input or is queued): the user stops it first.
    pub async fn finish_direct_chat(&self, session_id: &SessionId) -> Result<()> {
        self.set_direct_chat_finished(session_id, true).await
    }

    /// Resumes the finished direct chat `session_id`: it is active again, and the most recently
    /// used chat of its Bot.
    pub async fn resume_direct_chat(&self, session_id: &SessionId) -> Result<()> {
        self.set_direct_chat_finished(session_id, false).await
    }

    /// Gives the direct chat `session_id` the title `title`, in one line of at most
    /// [`USER_TITLE_MAX_CHARS`] characters. An empty title brings the automatic one back. The
    /// chat does not move in the list: its last activity stays as it is.
    pub async fn rename_direct_chat(&self, session_id: &SessionId, title: &str) -> Result<()> {
        let record = self.db.sessions().get_session(session_id).await?;
        if !record.is_some_and(|r| r.kind == SessionKind::Chat && r.channel_key.is_none()) {
            return Err(CoreError::InvalidOperation(format!(
                "session `{session_id}` is not a direct chat"
            )));
        }
        let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: CHAT_TITLE_EVENT_ROLE.to_owned(),
                payload: serde_json::json!({ "title": shorten(&line, USER_TITLE_MAX_CHARS) }),
                created_at_ms: now_ms_i64(),
            })
            .await?;
        Ok(())
    }

    async fn set_direct_chat_finished(&self, session_id: &SessionId, finished: bool) -> Result<()> {
        let now = now_ms_i64();
        if !self
            .db
            .sessions()
            .set_direct_chat_finished(session_id, finished.then_some(now), now)
            .await?
        {
            let record = self.db.sessions().get_session(session_id).await?;
            let direct = record
                .as_ref()
                .is_some_and(|r| r.kind == SessionKind::Chat && r.channel_key.is_none());
            return Err(CoreError::InvalidOperation(if direct {
                format!(
                    "chat `{session_id}` is still working or waiting; stop it before you finish it"
                )
            } else {
                format!("session `{session_id}` is not a direct chat")
            }));
        }
        // The new `updated_at_ms` tells the skins that list the chats to load them again. A
        // chat from before the last restart is not in the World yet: it goes in, idle.
        let known = self.world_hub.modify_session(session_id, |session| {
            session.updated_at_ms = now.max(0) as u64;
            true
        });
        if !known {
            if let Some(record) = self.db.sessions().get_session(session_id).await? {
                self.world_hub.upsert_session(session_record_to_world(
                    &self.node_id,
                    &record,
                    ActivityKind::Idle,
                ));
            }
        }
        Ok(())
    }

    /// Refuses a user message in the finished direct chat `session_id`.
    pub(super) async fn ensure_chat_not_finished(&self, session_id: &SessionId) -> Result<()> {
        if self
            .db
            .sessions()
            .session_finished_at(session_id)
            .await?
            .is_some()
        {
            return Err(CoreError::InvalidOperation(format!(
                "chat `{session_id}` is finished; resume it to write in it"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_is_named_by_the_first_line_of_its_first_message() {
        assert_eq!(direct_chat_title(None), NEW_CHAT_TITLE);
        assert_eq!(direct_chat_title(Some("  \n\t ")), NEW_CHAT_TITLE);
        assert_eq!(
            direct_chat_title(Some("\n  Fix   the\tbuild  \nand the tests")),
            "Fix the build"
        );
        let long = "word ".repeat(30);
        let title = direct_chat_title(Some(&long));
        assert!(title.ends_with('…'), "{title}");
        assert_eq!(title.chars().count(), CHAT_TITLE_MAX_CHARS);
        assert_eq!(direct_chat_title(Some(&"é".repeat(70))).chars().count(), 61);
    }

    #[test]
    fn a_preview_is_one_line_of_plain_text() {
        assert_eq!(message_preview(" \n```\nlet x = 1;\n```\n"), None);
        assert_eq!(
            message_preview(
                "## Done\n\n- **Rounding** is fixed in `tax.rs`\n```\ncode\n```\nMerge it?"
            )
            .as_deref(),
            Some("Done Rounding is fixed in tax.rs Merge it?")
        );
        let long = message_preview(&"word ".repeat(100)).unwrap_or_default();
        assert!(long.ends_with('…'), "{long}");
    }
}
