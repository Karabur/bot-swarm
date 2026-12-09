//! Slash commands of the chat composer (`/new`, …): the registry and its dispatcher.
//!
//! The host is the source of truth. A chat pane asks `chat_commands_list` for the commands of
//! its context (a Bot's direct chat, or a group chat) and shows them in the `/` popup; a
//! message whose first word names one of them is run with `chat_command_run` instead of being
//! sent to the Bot. A word that names no command is sent as a normal message.
//!
//! To add a command: add a [`CommandDef`] to [`COMMANDS`] and a branch to
//! [`chat_command_run_impl`] that returns a [`ChatCommandResult`] the pane acts on.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::ensure_chat_session_matches;
use crate::state::DesktopHostState;
use bs_proto::{BotId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};
use tauri::State;

/// Where a command can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatCommandContext {
    /// The direct chat of one Bot.
    Direct,
    /// A group chat channel.
    Group,
}

impl ChatCommandContext {
    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "direct" => Ok(Self::Direct),
            "group" => Ok(Self::Group),
            other => Err(DesktopError::InvalidArgument(format!(
                "unknown chat context `{other}` (expected `direct` or `group`)"
            ))),
        }
    }
}

/// One command, as the `/` popup lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCommandSpec {
    /// The name without the slash (`new`).
    pub name: String,
    /// One line for the popup; the tooltip shows all of it.
    pub description: String,
    /// What to type after the name (`<title>`), when the command takes arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_hint: Option<String>,
    /// A short label for where the command comes from (`Bot Swarm`, a plugin's name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    /// `true` when the command reads text after its name.
    pub takes_args: bool,
}

/// What a command did, for the pane to act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatCommandResult {
    /// `/new`: the chat continues in `session_id`. `ended_session_id` is the session that
    /// ended, if any; `reused` is `true` when the current session was blank and is kept.
    NewSession {
        session_id: SessionId,
        #[serde(default)]
        ended_session_id: Option<SessionId>,
        #[serde(default)]
        reused: bool,
    },
}

/// A command of the registry.
struct CommandDef {
    name: &'static str,
    description: &'static str,
    args_hint: Option<&'static str>,
    badge: Option<&'static str>,
    contexts: &'static [ChatCommandContext],
}

impl CommandDef {
    fn spec(&self) -> ChatCommandSpec {
        ChatCommandSpec {
            name: self.name.to_owned(),
            description: self.description.to_owned(),
            args_hint: self.args_hint.map(str::to_owned),
            badge: self.badge.map(str::to_owned),
            takes_args: self.args_hint.is_some(),
        }
    }
}

/// Name of the `/new` command.
pub const NEW_COMMAND: &str = "new";

/// Every built-in command, in the order the popup lists them when nothing is typed.
const COMMANDS: &[CommandDef] = &[CommandDef {
    name: NEW_COMMAND,
    description: "End this session and start a new one in this chat",
    args_hint: None,
    badge: None,
    contexts: &[ChatCommandContext::Direct],
}];

fn find_command(name: &str) -> Option<&'static CommandDef> {
    let name = name.strip_prefix('/').unwrap_or(name);
    COMMANDS.iter().find(|c| c.name == name)
}

/// The commands a chat pane in `context` offers. `bot_id`, `project_id` and `session_id` name
/// the chat; they are checked, and later commands may depend on them.
pub fn chat_commands_list_impl(
    _state: &DesktopHostState,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    context: String,
) -> Result<Vec<ChatCommandSpec>> {
    let context = ChatCommandContext::parse(context.trim())?;
    bot_id.as_deref().map(str::parse::<BotId>).transpose()?;
    project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    session_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::parse::<SessionId>)
        .transpose()?;
    Ok(COMMANDS
        .iter()
        .filter(|c| c.contexts.contains(&context))
        .map(CommandDef::spec)
        .collect())
}

/// Runs command `name` (with or without its slash) with the text after it (`args`) in the
/// direct chat of `bot_id` in `project_id`. `session_id`, when given, is the session the pane
/// shows; it must belong to that Bot and Project.
pub async fn chat_command_run_impl(
    state: &DesktopHostState,
    name: String,
    args: Option<String>,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
) -> Result<ChatCommandResult> {
    let Some(command) = find_command(name.trim()) else {
        return Err(DesktopError::InvalidArgument(format!(
            "unknown chat command `/{}`",
            name.trim().trim_start_matches('/')
        )));
    };
    let args = args.unwrap_or_default();
    if command.args_hint.is_none() && !args.trim().is_empty() {
        return Err(DesktopError::InvalidArgument(format!(
            "/{} takes no arguments",
            command.name
        )));
    }
    match command.name {
        NEW_COMMAND => run_new(state, bot_id, project_id, session_id).await,
        other => Err(DesktopError::InvalidArgument(format!(
            "chat command `/{other}` cannot run here"
        ))),
    }
}

/// `/new`: ends the Bot's current direct chat session (cancelling a running turn) and starts a
/// new one; see [`bs_core::SessionScheduler::start_new_direct_chat`].
async fn run_new(
    state: &DesktopHostState,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
) -> Result<ChatCommandResult> {
    let Some(bot) = bot_id.as_deref().map(str::parse::<BotId>).transpose()? else {
        return Err(DesktopError::InvalidArgument(
            "/new needs the Bot of the direct chat (`bot_id`)".to_owned(),
        ));
    };
    let project = project_id
        .as_deref()
        .map(str::parse::<ProjectId>)
        .transpose()?;
    if let Some(raw) = session_id.filter(|s| !s.trim().is_empty()) {
        let id = raw.parse::<SessionId>()?;
        let record = ensure_chat_session_matches(state, &id, Some(&bot), project.as_ref()).await?;
        if record.channel_key.is_some() {
            return Err(DesktopError::InvalidArgument(
                "/new runs only in the direct chat of a Bot".to_owned(),
            ));
        }
    }
    let title = format!("Chat with {bot}");
    let outcome = state
        .scheduler
        .start_new_direct_chat(project, bot, title)
        .await?;
    Ok(ChatCommandResult::NewSession {
        session_id: outcome.session_id,
        ended_session_id: outcome.ended_session_id,
        reused: outcome.reused,
    })
}

/// The slash commands of a chat; see [`chat_commands_list_impl`]. `context`: `direct` or
/// `group`.
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_commands_list(
    state: State<'_, DesktopHostState>,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
    context: String,
) -> Result<Vec<ChatCommandSpec>> {
    chat_commands_list_impl(state.inner(), bot_id, project_id, session_id, context)
}

/// Runs a slash command; see [`chat_command_run_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn chat_command_run(
    state: State<'_, DesktopHostState>,
    name: String,
    args: Option<String>,
    bot_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
) -> Result<ChatCommandResult> {
    chat_command_run_impl(state.inner(), name, args, bot_id, project_id, session_id).await
}
