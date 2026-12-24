//! How the user arranged the crew (the order of the Bots and the Projects, the faces they
//! chose), and the search in messages.
//!
//! The arrangement is a preference of the user on this computer, not part of a Bot: another
//! computer that shares a Project keeps its own. It is one JSON value in the settings table.

use crate::error::{DesktopError, Result};
use crate::state::DesktopHostState;
use bs_proto::{BotId, ProjectId, SessionId};
use bs_storage::StorageDb;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tauri::State;

/// Settings key of [`CrewSettings`].
const CREW_SETTINGS_KEY: &str = "crew";

/// Most Bots or Projects that an order holds.
const MAX_ORDER: usize = 1_000;

/// Most conversations that one search returns.
const MAX_MESSAGE_HITS: usize = 20;

/// One write at a time: a change reads the stored value, then writes it.
static WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A face the user chose for a Bot. The numbers select a part of the drawing in the Skin SDK
/// (`BotFace`); a number that a skin does not know shows the drawn face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotFaceChoice {
    pub shape: u8,
    pub look: u8,
    pub color: u8,
}

/// How the user arranged the crew.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrewSettings {
    /// The user's order. A Bot that is not in it comes after the others.
    pub bot_order: Vec<BotId>,
    pub project_order: Vec<ProjectId>,
    /// The faces the user chose. A Bot without one gets a face drawn from its id.
    pub faces: BTreeMap<BotId, BotFaceChoice>,
}

/// A message that has the words of a search: the newest one of its conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageHitView {
    /// The direct chat; `None`: the group chat ("Everyone") of `project_id`.
    pub session_id: Option<SessionId>,
    pub bot_id: Option<BotId>,
    pub project_id: Option<ProjectId>,
    /// The `msg_id` of the message in `chat_history` or `group_chat_history`.
    pub msg_id: String,
    pub from_user: bool,
    /// The part of the text around the first word that was found, in one line.
    pub snippet: String,
    pub created_at_ms: i64,
}

/// The stored arrangement. A value that cannot be read counts as none.
pub async fn load_crew_settings(db: &StorageDb) -> Result<CrewSettings> {
    let Some(json) = db.sandbox_policy().setting(CREW_SETTINGS_KEY).await? else {
        return Ok(CrewSettings::default());
    };
    Ok(serde_json::from_str(&json).unwrap_or_else(|err| {
        tracing::warn!(error = %err, "could not read the crew settings; using defaults");
        CrewSettings::default()
    }))
}

async fn change(db: &StorageDb, edit: impl FnOnce(&mut CrewSettings)) -> Result<CrewSettings> {
    let _guard = WRITE_LOCK.lock().await;
    let mut settings = load_crew_settings(db).await?;
    edit(&mut settings);
    let json = serde_json::to_string(&settings)
        .map_err(|e| DesktopError::InvalidArgument(e.to_string()))?;
    db.sandbox_policy()
        .set_setting(CREW_SETTINGS_KEY, &json)
        .await?;
    Ok(settings)
}

/// Stores the order of the Bots, of the Projects, or both. `None` keeps the stored one.
pub async fn crew_set_order_impl(
    state: &DesktopHostState,
    bots: Option<Vec<BotId>>,
    projects: Option<Vec<ProjectId>>,
) -> Result<CrewSettings> {
    let too_long = bots.as_ref().is_some_and(|ids| ids.len() > MAX_ORDER)
        || projects.as_ref().is_some_and(|ids| ids.len() > MAX_ORDER);
    if too_long {
        return Err(DesktopError::InvalidArgument(format!(
            "an order holds at most {MAX_ORDER} entries"
        )));
    }
    change(&state.db, |settings| {
        if let Some(bots) = bots {
            settings.bot_order = bots;
        }
        if let Some(projects) = projects {
            settings.project_order = projects;
        }
    })
    .await
}

/// Stores the face of a Bot. `None` brings the drawn one back.
pub async fn crew_set_face_impl(
    state: &DesktopHostState,
    bot_id: BotId,
    face: Option<BotFaceChoice>,
) -> Result<CrewSettings> {
    if state.world_hub.bots().iter().all(|bot| bot.id != bot_id) {
        return Err(DesktopError::NotFound(format!("bot `{bot_id}`")));
    }
    change(&state.db, |settings| {
        match face {
            Some(face) => settings.faces.insert(bot_id, face),
            None => settings.faces.remove(&bot_id),
        };
    })
    .await
}

/// The newest message with every word of `query` in each conversation that the crew view can
/// open: the direct chats, and "Everyone" of each Project. Newest first.
pub async fn crew_search_messages_impl(
    state: &DesktopHostState,
    query: String,
) -> Result<Vec<MessageHitView>> {
    let hits = state.db.search_messages(&query, MAX_MESSAGE_HITS).await?;
    let mut everyone = Vec::new();
    let mut views = Vec::new();
    for hit in hits {
        if let Some(channel) = &hit.channel_id {
            let project = hit
                .project_id
                .clone()
                .or_else(|| bs_core::project_from_channel_id(channel));
            let Some(project) = project else { continue };
            let canonical = bs_core::canonical_channel_id(channel, Some(&project));
            // Old names of the same channel are one conversation.
            if canonical != bs_core::project_workspace_channel_id(&project)
                || everyone.contains(&project)
            {
                continue;
            }
            everyone.push(project);
        }
        views.push(MessageHitView {
            session_id: hit.session_id,
            bot_id: hit.bot_id,
            project_id: hit.project_id,
            msg_id: hit.msg_id,
            from_user: hit.from_user,
            snippet: hit.snippet,
            created_at_ms: hit.created_at_ms,
        });
    }
    Ok(views)
}

/// How the user arranged the crew.
#[tauri::command(rename_all = "snake_case")]
pub async fn crew_settings_get(state: State<'_, DesktopHostState>) -> Result<CrewSettings> {
    load_crew_settings(&state.db).await
}

/// See [`crew_set_order_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn crew_set_order(
    state: State<'_, DesktopHostState>,
    bots: Option<Vec<BotId>>,
    projects: Option<Vec<ProjectId>>,
) -> Result<CrewSettings> {
    crew_set_order_impl(state.inner(), bots, projects).await
}

/// See [`crew_set_face_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn crew_set_face(
    state: State<'_, DesktopHostState>,
    bot_id: BotId,
    face: Option<BotFaceChoice>,
) -> Result<CrewSettings> {
    crew_set_face_impl(state.inner(), bot_id, face).await
}

/// See [`crew_search_messages_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn crew_search_messages(
    state: State<'_, DesktopHostState>,
    query: String,
) -> Result<Vec<MessageHitView>> {
    crew_search_messages_impl(state.inner(), query).await
}
