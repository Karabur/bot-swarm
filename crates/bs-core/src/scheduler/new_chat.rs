//! `/new`: end a Bot's direct chat session and start a new one in the same chat.
//!
//! A Bot's **direct chat** in a Project (or in none) is the conversation a chat pane shows for
//! that Bot. It is a `chat` session without a group channel key. The pane shows the Bot's
//! **current** direct chat session: the most recently used one that has not ended.
//!
//! [`SessionScheduler::start_new_direct_chat`] ends the current session and creates a new one,
//! in one step, serialized with every other switch and with the delivery of task callbacks and
//! Bot Swarm notices (`ChatLane::session_switch`):
//!
//! - A running or queued turn of the old session is cancelled first, as with Stop
//!   ([`SessionScheduler::cancel_session`]); the session then keeps the state `Cancelled`, the
//!   state Stop gives a chat, so its interrupted reply reads the same as after Stop. An idle
//!   session ends `Completed`: the conversation finished normally. Both states are terminal,
//!   but `Completed` is also the state of an idle chat, so the state alone cannot say that a
//!   chat ended. A [`CHAT_SESSION_ENDED_EVENT_ROLE`] event marks the session as ended for good.
//! - The old session's open access requests expire, as for every session that ended.
//! - Task callbacks and Bot Swarm notices (a self-update outcome) that were queued or running
//!   in the old session are delivered again to the new session, and the ones that arrive later
//!   for the old session go to the chat's current session: a task the Bot started before
//!   `/new` still reports back where the user reads the chat.
//! - The new session starts with no history and no agent CLI session id, so the next turn
//!   starts a fresh agent conversation (the resume id is stored per session).
//! - When the current session is still blank (nothing was said in it), `/new` keeps it and
//!   returns it: a second `/new` right after the first does not pile up empty sessions.
//!
//! An ended session stays readable (its transcript, its tasks), but it takes no new message.

use super::{
    expire_access_requests, now_ms_i64, session_record_to_world, task_callback_prompt, ChatLane,
    ChatTurn, ChatTurnOrigin, SessionScheduler, TaskCallbackEvent, TASK_CALLBACK_EVENT_ROLE,
};
use crate::error::{CoreError, Result};
use bs_proto::{ActivityKind, BotId, ProjectId, SessionId, SessionKind, SessionState};
use bs_storage::{NewSessionEvent, SessionRecord, StorageDb};
use std::cmp::Reverse;
use std::sync::Arc;

/// Session event role that marks a direct chat session as ended by `/new`. Its payload names
/// the `reason`.
pub const CHAT_SESSION_ENDED_EVENT_ROLE: &str = "chat_session_ended";

/// Session event role of the first event of a session that `/new` started. Its payload has the
/// `previous_session_id` and the `text` the transcript shows as a divider.
pub const CHAT_SESSION_STARTED_EVENT_ROLE: &str = "chat_session_started";

/// The divider text of a session that `/new` started.
pub const NEW_SESSION_STARTED_TEXT: &str = "New session started";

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
    /// The session the chat shows from now on.
    pub session_id: SessionId,
    /// The session that ended, if the chat had one.
    pub ended_session_id: Option<SessionId>,
    /// `true` when the current session was blank and is kept (nothing ended).
    pub reused: bool,
    /// `true` when a running or queued turn of the ended session was cancelled.
    pub cancelled_turn: bool,
}

/// A turn of an ended session that must still reach the Bot.
enum CarriedTurn {
    Callback(TaskCallbackEvent),
    Notice {
        origin: ChatTurnOrigin,
        prompt: String,
    },
}

/// `true` for the direct chat of a Bot (a `chat` session that is not in a group channel).
pub(super) fn is_direct_chat(record: &SessionRecord) -> bool {
    record.kind == SessionKind::Chat && record.channel_key.is_none()
}

/// `true` when `/new` ended `session_id`.
pub(super) async fn chat_session_ended(db: &StorageDb, session_id: &SessionId) -> Result<bool> {
    Ok(db
        .sessions()
        .first_session_event_with_role(session_id, CHAT_SESSION_ENDED_EVENT_ROLE)
        .await?
        .is_some())
}

/// The direct chat session that a chat pane of `bot_id` in `project_id` shows: the most
/// recently used one that has not ended.
pub(super) async fn current_direct_chat(
    db: &StorageDb,
    project_id: Option<&ProjectId>,
    bot_id: &BotId,
) -> Result<Option<SessionRecord>> {
    let mut candidates: Vec<SessionRecord> = db
        .sessions()
        .list_sessions(project_id, Some(bot_id))
        .await?
        .into_iter()
        .filter(|s| {
            is_direct_chat(s)
                && s.project_id.as_ref() == project_id
                && s.bot_id.as_ref() == Some(bot_id)
        })
        .collect();
    candidates.sort_by_key(|s| {
        Reverse((
            s.updated_at_ms,
            s.created_at_ms,
            s.session_id.as_str().to_owned(),
        ))
    });
    for candidate in candidates {
        if !chat_session_ended(db, &candidate.session_id).await? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// Where a turn for `record` goes: the chat's current session when `record` is a direct chat
/// that `/new` ended, else `record` itself. The flag is `true` when it was redirected.
pub(super) async fn live_chat_target(
    db: &StorageDb,
    record: SessionRecord,
) -> Result<(SessionRecord, bool)> {
    if !is_direct_chat(&record) || !chat_session_ended(db, &record.session_id).await? {
        return Ok((record, false));
    }
    let Some(bot_id) = record.bot_id.clone() else {
        return Ok((record, false));
    };
    match current_direct_chat(db, record.project_id.as_ref(), &bot_id).await? {
        Some(current) => Ok((current, true)),
        None => Ok((record, false)),
    }
}

/// The note a callback gets when it reaches a later session than the one that started the task.
pub(super) fn earlier_session_note(origin: &SessionId) -> String {
    format!(
        "(This task was started in an earlier session of this chat, `{origin}`, which the user \
         ended with /new.)"
    )
}

/// `true` when nothing was said in `session_id` and no turn waits or runs in it.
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

/// The task callbacks and Bot Swarm notices queued (or running) in `session_id`.
async fn turns_to_carry(db: &StorageDb, session_id: &SessionId) -> Result<Vec<CarriedTurn>> {
    let mut out = Vec::new();
    for turn in db.sessions().list_pending_chat_turns().await? {
        if &turn.session_id != session_id {
            continue;
        }
        let origin = turn
            .origin_json
            .clone()
            .and_then(|v| serde_json::from_value::<ChatTurnOrigin>(v).ok());
        match origin {
            Some(ChatTurnOrigin::TaskCallback { task_session_id }) => {
                let event = db
                    .sessions()
                    .latest_session_event_with_role_and_field(
                        session_id,
                        TASK_CALLBACK_EVENT_ROLE,
                        "task_session_id",
                        task_session_id.as_str(),
                    )
                    .await?;
                if let Some(callback) = event
                    .and_then(|ev| serde_json::from_value::<TaskCallbackEvent>(ev.payload).ok())
                {
                    out.push(CarriedTurn::Callback(callback));
                }
            }
            Some(origin @ ChatTurnOrigin::SelfUpdate { .. }) => out.push(CarriedTurn::Notice {
                origin,
                prompt: turn.input_prompt,
            }),
            // The user's own queued messages and group wakes do not move: `/new` drops them.
            _ => {}
        }
    }
    Ok(out)
}

/// Records `callback` in chat session `target` and queues its callback turn there (persisted
/// first, so a restart replays it). `note` is added to the text when the task was started in
/// an earlier session.
pub(super) async fn queue_callback_in(
    chat: &Arc<ChatLane>,
    target: &SessionRecord,
    callback: &TaskCallbackEvent,
    note: Option<String>,
    now: i64,
) -> Result<()> {
    let mut prompt = task_callback_prompt(callback);
    if let Some(note) = note {
        prompt = format!("{prompt}\n{note}");
    }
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
    /// The direct chat session that a chat pane of `bot_id` in `project_id` shows: the most
    /// recently used one that `/new` has not ended. `None` when the Bot has none yet.
    pub async fn current_direct_chat(
        &self,
        project_id: Option<&ProjectId>,
        bot_id: &BotId,
    ) -> Result<Option<SessionRecord>> {
        current_direct_chat(&self.db, project_id, bot_id).await
    }

    /// `true` when `/new` ended chat session `session_id`. An ended session takes no new message.
    pub async fn is_chat_session_ended(&self, session_id: &SessionId) -> Result<bool> {
        chat_session_ended(&self.db, session_id).await
    }

    /// `/new`: ends the current direct chat session of `bot_id` in `project_id` and starts a new
    /// one with `title`. See the [module docs](self) for what happens to the old session's turns,
    /// tasks and access requests.
    pub async fn start_new_direct_chat(
        &self,
        project_id: Option<ProjectId>,
        bot_id: BotId,
        title: String,
    ) -> Result<NewDirectChat> {
        self.ensure_bot_attached(project_id.as_ref(), Some(&bot_id))?;
        let _switch = self.chat.session_switch.lock().await;

        let current = current_direct_chat(&self.db, project_id.as_ref(), &bot_id).await?;
        if let Some(current) = &current {
            if chat_is_blank(&self.db, current).await? {
                return Ok(NewDirectChat {
                    session_id: current.session_id.clone(),
                    ended_session_id: None,
                    reused: true,
                    cancelled_turn: false,
                });
            }
        }

        // The new session exists before the old one ends, so a refused start (policy) leaves
        // the chat as it was.
        let session_id = self
            .start_chat_session(
                project_id,
                Some(bot_id),
                None,
                title,
                Some(bs_proto::TriggerProvenance::UserInteractive),
            )
            .await?;

        let mut carried = Vec::new();
        let mut cancelled_turn = false;
        let ended_session_id = match current {
            Some(old) => {
                carried = turns_to_carry(&self.db, &old.session_id).await?;
                cancelled_turn = self.end_direct_chat(old.clone()).await?;
                Some(old.session_id)
            }
            None => None,
        };

        let now = now_ms_i64();
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: CHAT_SESSION_STARTED_EVENT_ROLE.to_owned(),
                payload: serde_json::json!({
                    "previous_session_id": ended_session_id,
                    "text": NEW_SESSION_STARTED_TEXT,
                }),
                created_at_ms: now,
            })
            .await?;

        if !carried.is_empty() {
            let target = self
                .db
                .sessions()
                .get_session(&session_id)
                .await?
                .ok_or_else(|| CoreError::SessionNotFound(session_id.clone()))?;
            let note = ended_session_id.as_ref().map(earlier_session_note);
            for turn in carried {
                let delivered = match turn {
                    CarriedTurn::Callback(callback) => {
                        queue_callback_in(&self.chat, &target, &callback, note.clone(), now).await
                    }
                    CarriedTurn::Notice { origin, prompt } => {
                        self.queue_notice_in(&target, origin, prompt).await
                    }
                };
                if let Err(err) = delivered {
                    tracing::warn!(session_id = %session_id, error = %err, "cannot move a callback turn to the new chat session");
                }
            }
        }

        Ok(NewDirectChat {
            session_id,
            ended_session_id,
            reused: false,
            cancelled_turn,
        })
    }

    /// Ends direct chat session `old` for good. Returns `true` when a turn was cancelled.
    async fn end_direct_chat(&self, old: SessionRecord) -> Result<bool> {
        let busy = !old.state.is_terminal()
            || self
                .db
                .sessions()
                .list_pending_chat_turns()
                .await?
                .iter()
                .any(|t| t.session_id == old.session_id);
        // The marker first: from here on, no new message is accepted for the old session.
        self.db
            .sessions()
            .append_session_event(&NewSessionEvent {
                session_id: old.session_id.clone(),
                seq: None,
                role: CHAT_SESSION_ENDED_EVENT_ROLE.to_owned(),
                payload: serde_json::json!({ "reason": "new_session" }),
                created_at_ms: now_ms_i64(),
            })
            .await?;
        if busy {
            // As Stop: drops the queued turns, cancels the running one, leaves `Cancelled` and
            // expires the open access requests.
            self.cancel_session(&old.session_id).await?;
            return Ok(true);
        }
        let now = now_ms_i64();
        self.db
            .sessions()
            .update_session_state(&old.session_id, SessionState::Completed, now)
            .await?;
        let mut record = old;
        record.state = SessionState::Completed;
        record.updated_at_ms = now;
        self.world_hub.upsert_session(session_record_to_world(
            &self.node_id,
            &record,
            ActivityKind::Idle,
        ));
        expire_access_requests(&self.db, &record.session_id).await;
        Ok(false)
    }
}
