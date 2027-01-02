//! Many-to-many Group Chat router, `@mention` parser, HLC stamping, and anti-loop guard (`T3.3`, `FR-U5`, `FR-S9`).

use crate::error::Result;
use crate::node_clock::NodeClock;
use crate::policy_gate::enforce_policy;
use crate::scheduler::{BoxFuture, ChatTurnOrigin, SessionScheduler, SessionTurnResult};
use crate::world_hub::WorldHub;
use bs_proto::{
    ActivityKind, BotId, FlowEdge, FlowKind, NodeId, PolicyAction, PolicyCheckContext, PolicyGate,
    ProjectId, SessionId, SessionKind, SessionState, TriggerProvenance, WorldSession,
};
use bs_storage::{
    GroupMessageRecord, StorageDb, GROUP_MESSAGE_SOURCE_LOCAL, GROUP_MESSAGE_SOURCE_TELEGRAM,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock, Weak};
use tokio::sync::{broadcast, oneshot};
use ulid::Ulid;

/// Default maximum consecutive bot-to-bot turns before pausing group chat (`FR-S9`).
pub const DEFAULT_MAX_AUTONOMOUS_TURNS: u32 = 6;

const BANNER_CHANNEL_CAPACITY: usize = 128;

/// Number of recent channel messages a woken Bot receives as its turn prompt.
pub const WAKE_CONTEXT_MESSAGES: usize = 20;

/// A woken Bot answers with exactly this text to stay silent (no message is posted).
pub const NO_REPLY_SENTINEL: &str = "NO_REPLY";

/// `BotId` treated as a Project's Main Bot for unmentioned user messages (`FR-U2`).
pub const MAIN_BOT_ID: &str = "bot_main";

/// Formats a canonical Project group chat channel ID (`proj:<project_id>:<topic>`).
pub fn project_channel_id(project_id: &ProjectId, topic: &str) -> String {
    format!("proj:{project_id}:{topic}")
}

/// Topic of a Project's own group chat channel (`proj:<project_id>:workspace`, review-3 U24).
pub const PROJECT_WORKSPACE_TOPIC: &str = "workspace";

/// Short channel names older clients posted for a Project's group chat: desktop sent
/// `workspace`, mobile sent `group`. They all mean [`project_workspace_channel_id`].
pub const LEGACY_PROJECT_CHANNEL_ALIASES: [&str; 2] = ["workspace", "group"];

/// The canonical group chat channel of a Project: `proj:<project_id>:workspace`.
pub fn project_workspace_channel_id(project_id: &ProjectId) -> String {
    project_channel_id(project_id, PROJECT_WORKSPACE_TOPIC)
}

/// One id per conversation (review-3 U24): a legacy alias (`workspace`, `group`) or an empty id
/// with a Project becomes `proj:<project_id>:workspace`. Every other id is returned unchanged.
pub fn canonical_channel_id(channel_id: &str, project_id: Option<&ProjectId>) -> String {
    let trimmed = channel_id.trim().trim_start_matches('#');
    match project_id {
        Some(project)
            if trimmed.is_empty()
                || LEGACY_PROJECT_CHANNEL_ALIASES
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(trimmed)) =>
        {
            project_workspace_channel_id(project)
        }
        _ => channel_id.to_owned(),
    }
}

/// Returns the Project of a `proj:<project_id>:<topic>` channel, or `None` for other channels.
pub fn project_from_channel_id(channel_id: &str) -> Option<ProjectId> {
    let rest = channel_id.strip_prefix("proj:")?;
    let (project, _topic) = rest.split_once(':')?;
    (!project.is_empty()).then(|| ProjectId::new(project))
}

/// Channel key of the `chat` session that serves `bot_id` in `channel_id`
/// (`group:<channel_id>:<bot_id>`).
pub fn group_session_channel_key(channel_id: &str, bot_id: &BotId) -> String {
    format!("group:{channel_id}:{bot_id}")
}

/// Formats a canonical Global group chat channel ID (`global:<topic>`).
pub fn global_channel_id(topic: &str) -> String {
    format!("global:{topic}")
}

/// Derives the default mention slug from a [`BotId`] (stripping a leading `bot_` prefix if present).
pub fn slug_from_bot_id(bot_id: &BotId) -> String {
    let raw = bot_id.as_str();
    raw.strip_prefix("bot_").unwrap_or(raw).to_ascii_lowercase()
}

/// Sender category for a group chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderKind {
    User,
    Bot,
}

impl SenderKind {
    /// Returns the canonical snake_case representation stored in `group_messages.sender_kind`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Bot => "bot",
        }
    }
}

/// Registered Bot participant used by [`GroupChatRouter`] for mention & main-bot resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChatParticipant {
    pub bot_id: BotId,
    pub slug: String,
    pub project_id: Option<ProjectId>,
    pub is_main: bool,
}

impl GroupChatParticipant {
    /// Creates a participant using `slug_from_bot_id(&bot_id)`.
    pub fn new(bot_id: BotId, project_id: Option<ProjectId>, is_main: bool) -> Self {
        let slug = slug_from_bot_id(&bot_id);
        Self {
            bot_id,
            slug,
            project_id,
            is_main,
        }
    }
}

/// Outbound or inbound message submitted to [`GroupChatRouter::post_message`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChatPost {
    pub channel_id: String,
    pub project_id: Option<ProjectId>,
    pub sender_kind: SenderKind,
    pub sender_id: String,
    pub body: String,
    pub reply_to_msg_id: Option<String>,
}

/// Extra inputs for [`GroupChatRouter::post_message_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostOptions {
    /// Mentions supplied next to the body (for example by a remote client), merged with the
    /// `@mentions` parsed from the body.
    pub extra_mentions: Vec<String>,
    /// The session that posts (a Bot calling `group_chat.post`). Its pending wake turn then
    /// does not post its final answer again.
    pub from_session: Option<SessionId>,
    /// Origin platform of this message (`"local"` when omitted, `"telegram"` for Telegram).
    pub source: Option<String>,
    /// Optional structured origin metadata (e.g. Telegram sender/chat IDs and names).
    pub source_meta: Option<serde_json::Value>,
    /// Attached image metadata stored with the group message.
    pub attachments: Vec<bs_proto::ChatAttachment>,
}

/// Routing result returned by [`GroupChatRouter::post_message`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChatRouteOutcome {
    pub message: GroupMessageRecord,
    pub woken_bots: Vec<BotId>,
    /// `chat` sessions that received a turn for the woken Bots (empty when no
    /// [`SessionScheduler`] is attached).
    pub woken_sessions: Vec<SessionId>,
    pub paused_for_turn_limit: bool,
    pub pause_banner: Option<String>,
    pub consecutive_bot_turns: u32,
}

/// UI/notification banner emitted when a group chat channel pauses at `max_autonomous_turns`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChatPauseBanner {
    pub channel_id: String,
    pub project_id: Option<ProjectId>,
    pub consecutive_bot_turns: u32,
    pub message: String,
}

/// Link to the scheduler that runs woken Bots' turns (set by [`GroupChatRouter::attach_scheduler`]).
struct WakeLink {
    router: Weak<GroupChatRouter>,
    scheduler: Weak<SessionScheduler>,
}

/// Wake turns that are queued or running on a session, and whether the session posted to
/// group chat itself while they ran.
#[derive(Debug, Default, Clone, Copy)]
struct PendingWake {
    turns: u32,
    replied: bool,
}

/// Session states a channel pause moves to `WaitingInput`: a turn is queued or running.
const CHANNEL_PAUSE_HOLDS: &[SessionState] = &[
    SessionState::Queued,
    SessionState::Thinking,
    SessionState::Acting,
];

#[derive(Debug, Default, Clone)]
struct ChannelRoutingState {
    consecutive_bot_turns: u32,
    paused: bool,
}

/// Parses `@<slug>`, `@all`, and `@everyone` mentions from a message body while ignoring email addresses.
pub fn parse_mentions(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let bytes = body.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'@' {
            let valid_boundary = idx == 0 || is_mention_boundary_char(bytes[idx - 1]);
            if valid_boundary {
                let start = idx + 1;
                let mut end = start;
                while end < bytes.len() && is_mention_ident_char(bytes[end]) {
                    end += 1;
                }
                if end > start {
                    let token = body[start..end].to_ascii_lowercase();
                    if seen.insert(token.clone()) {
                        out.push(token);
                    }
                    idx = end;
                    continue;
                }
            }
        }
        idx += 1;
    }

    out
}

fn is_mention_boundary_char(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'(' | b'[' | b'{' | b'"' | b'\'' | b',' | b';' | b':')
}

fn is_mention_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Returns `true` when `mention` addresses everyone in the channel (`@all` or `@everyone`).
pub fn is_broadcast_mention(mention: &str) -> bool {
    mention.eq_ignore_ascii_case("all") || mention.eq_ignore_ascii_case("everyone")
}

/// Coordinates many-to-many group chat persistence, HLC causal ordering, `@mention` wakeups,
/// `ack_no_reply`, and deterministic bot-to-bot anti-loop protection (`FR-S9`).
pub struct GroupChatRouter {
    node_id: NodeId,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    policy_gate: Arc<dyn PolicyGate>,
    clock: Arc<NodeClock>,
    max_autonomous_turns: u32,
    participants: RwLock<Vec<GroupChatParticipant>>,
    channel_states: Mutex<HashMap<String, ChannelRoutingState>>,
    banner_tx: broadcast::Sender<GroupChatPauseBanner>,
    message_tx: broadcast::Sender<GroupMessageRecord>,
    wake: RwLock<Option<WakeLink>>,
    pending_wakes: Mutex<HashMap<SessionId, PendingWake>>,
}

impl std::fmt::Debug for GroupChatRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupChatRouter")
            .field("node_id", &self.node_id)
            .field("max_autonomous_turns", &self.max_autonomous_turns)
            .finish_non_exhaustive()
    }
}

impl GroupChatRouter {
    /// Creates a new [`GroupChatRouter`] with the default `max_autonomous_turns = 6`.
    pub fn new(
        node_id: NodeId,
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        policy_gate: Arc<dyn PolicyGate>,
    ) -> Self {
        Self::with_max_autonomous_turns(
            node_id,
            db,
            world_hub,
            policy_gate,
            DEFAULT_MAX_AUTONOMOUS_TURNS,
        )
    }

    /// Creates a new [`GroupChatRouter`] with a custom `max_autonomous_turns` cap.
    pub fn with_max_autonomous_turns(
        node_id: NodeId,
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        policy_gate: Arc<dyn PolicyGate>,
        max_autonomous_turns: u32,
    ) -> Self {
        let (banner_tx, _) = broadcast::channel(BANNER_CHANNEL_CAPACITY);
        let (message_tx, _) = broadcast::channel(BANNER_CHANNEL_CAPACITY * 2);
        let clock = Arc::new(NodeClock::new(node_id.clone(), db.clone()));
        Self {
            node_id,
            db,
            world_hub,
            policy_gate,
            clock,
            max_autonomous_turns: max_autonomous_turns.max(1),
            participants: RwLock::new(Vec::new()),
            channel_states: Mutex::new(HashMap::new()),
            banner_tx,
            message_tx,
            wake: RwLock::new(None),
            pending_wakes: Mutex::new(HashMap::new()),
        }
    }

    /// Clears cached anti-loop state and Project-scoped participants for a deleted Project.
    pub fn remove_project(&self, project_id: &ProjectId) {
        self.channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|ch, _| project_from_channel_id(ch).as_ref() != Some(project_id));
        self.participants
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|p| p.project_id.as_ref() != Some(project_id));
    }

    /// Connects the router to the scheduler (`T3.3`).
    ///
    /// After this call:
    /// - every Bot registered with the scheduler is a participant of its scope's channels
    ///   (Project Bots in `proj:<project_id>:*`, global Bots in `global:*`), so registering or
    ///   unregistering a Bot changes membership at once;
    /// - each post starts or continues a `chat` session (`group:<channel_id>:<bot_id>`) for every
    ///   woken Bot, with the recent channel messages as the turn prompt;
    /// - the final answer of that turn is posted back to the channel as the Bot's message, which
    ///   goes through the same anti-loop guard and `PolicyGate` check as any Bot post.
    pub fn attach_scheduler(self: &Arc<Self>, scheduler: &Arc<SessionScheduler>) {
        let mut guard = self
            .wake
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(WakeLink {
            router: Arc::downgrade(self),
            scheduler: Arc::downgrade(scheduler),
        });
    }

    /// Returns the node's persisted HLC. Federation sync must use this same clock, so every
    /// ingested remote message moves the clock that stamps local posts (review-3 F4).
    pub fn node_clock(&self) -> Arc<NodeClock> {
        Arc::clone(&self.clock)
    }

    /// Removes an explicitly registered participant. Returns `true` if it was registered.
    pub fn unregister_participant(&self, project_id: Option<&ProjectId>, bot_id: &BotId) -> bool {
        let mut guard = self
            .participants
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = guard.len();
        guard.retain(|p| !(p.bot_id == *bot_id && p.project_id.as_ref() == project_id));
        guard.len() != before
    }

    /// Lists the participants of a scope: explicitly registered ones first, then the Bots
    /// registered with the attached scheduler (deterministic order).
    pub fn participants(&self, project_id: Option<&ProjectId>) -> Vec<GroupChatParticipant> {
        self.scoped_participants(project_id)
    }

    /// Records that `session_id` answered in group chat itself (`group_chat.post` or
    /// `group_chat.ack_no_reply`), so its pending wake turn does not post its final answer.
    pub fn note_session_replied(&self, session_id: &SessionId) {
        let mut guard = self
            .pending_wakes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pending) = guard.get_mut(session_id) {
            pending.replied = true;
        }
    }

    fn scheduler(&self) -> Option<(Arc<GroupChatRouter>, Arc<SessionScheduler>)> {
        let guard = self
            .wake
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let link = guard.as_ref()?;
        Some((link.router.upgrade()?, link.scheduler.upgrade()?))
    }

    /// Registers a Bot participant for mention resolution and main-bot fallback routing.
    pub fn register_participant(&self, participant: GroupChatParticipant) {
        let mut guard = self
            .participants
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard
            .iter_mut()
            .find(|p| p.bot_id == participant.bot_id && p.project_id == participant.project_id)
        {
            *existing = participant;
        } else {
            guard.push(participant);
        }
    }

    /// Subscribes to pause-banner events emitted when `max_autonomous_turns` is reached.
    pub fn subscribe_pause_banners(&self) -> broadcast::Receiver<GroupChatPauseBanner> {
        self.banner_tx.subscribe()
    }

    /// Subscribes to every stored group chat message (local posts, bot replies, and external
    /// adapters). External adapters such as Telegram mirror outbound messages from this feed.
    pub fn subscribe_messages(&self) -> broadcast::Receiver<GroupMessageRecord> {
        self.message_tx.subscribe()
    }

    /// Loads the stored anti-loop state of `channel_id` into memory, once per channel, so a
    /// restart keeps the bot-to-bot count and the pause (review-3 R12).
    async fn ensure_channel_state(&self, channel_id: &str) -> Result<()> {
        let loaded = self
            .channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(channel_id);
        if loaded {
            return Ok(());
        }
        let stored = self.db.group_chat().get_channel_state(channel_id).await?;
        let mut guard = self
            .channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(channel_id.to_owned())
            .or_insert_with(|| match stored {
                Some((consecutive_bot_turns, paused)) => ChannelRoutingState {
                    consecutive_bot_turns,
                    paused,
                },
                None => ChannelRoutingState::default(),
            });
        Ok(())
    }

    /// Writes the in-memory anti-loop state of `channel_id` to `group_chat_channel_state`.
    async fn persist_channel_state(&self, channel_id: &str) -> Result<()> {
        let state = self
            .channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(channel_id)
            .cloned()
            .unwrap_or_default();
        self.db
            .group_chat()
            .upsert_channel_state(
                channel_id,
                state.consecutive_bot_turns,
                state.paused,
                Utc::now().timestamp_millis(),
            )
            .await?;
        Ok(())
    }

    /// Returns `(consecutive_bot_turns, paused)` for `channel_id`, loading stored state first.
    pub async fn channel_state(&self, channel_id: &str) -> Result<(u32, bool)> {
        self.ensure_channel_state(channel_id).await?;
        Ok((
            self.channel_turn_count(channel_id),
            self.is_channel_paused(channel_id),
        ))
    }

    /// Returns the current consecutive bot-to-bot turn count for `channel_id` (as loaded in
    /// memory; [`Self::channel_state`] also reads stored state).
    pub fn channel_turn_count(&self, channel_id: &str) -> u32 {
        let guard = self
            .channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(channel_id)
            .map(|s| s.consecutive_bot_turns)
            .unwrap_or(0)
    }

    /// Returns `true` if `channel_id` is currently paused due to reaching `max_autonomous_turns`.
    pub fn is_channel_paused(&self, channel_id: &str) -> bool {
        let guard = self
            .channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(channel_id).is_some_and(|s| s.paused)
    }

    /// Resets `consecutive_bot_turns = 0` and clears the paused flag when the user clicks Continue.
    pub async fn continue_channel(&self, channel_id: &str) -> Result<()> {
        {
            let mut guard = self
                .channel_states
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let state = guard.entry(channel_id.to_owned()).or_default();
            state.consecutive_bot_turns = 0;
            state.paused = false;
        }
        self.persist_channel_state(channel_id).await
    }

    /// Persists a message stamped with `HlcClock::tick`, evaluates `PolicyGate`, emits a
    /// [`FlowEdge`], and returns the exact list of woken Bots (or pauses at turn `max_autonomous_turns`).
    pub async fn post_message(&self, post: GroupChatPost) -> Result<GroupChatRouteOutcome> {
        self.post_message_with(post, PostOptions::default()).await
    }

    /// [`Self::post_message`] with extra mentions and the posting session.
    pub async fn post_message_with(
        &self,
        mut post: GroupChatPost,
        options: PostOptions,
    ) -> Result<GroupChatRouteOutcome> {
        if post.project_id.is_none() {
            post.project_id = project_from_channel_id(&post.channel_id);
        }
        // Desktop and mobile share one conversation per Project (review-3 U24).
        post.channel_id = canonical_channel_id(&post.channel_id, post.project_id.as_ref());
        if let Some(session_id) = &options.from_session {
            self.note_session_replied(session_id);
        }
        let mut mentions = parse_mentions(&post.body);
        for extra in &options.extra_mentions {
            let token = extra.trim().trim_start_matches('@').to_ascii_lowercase();
            if !token.is_empty() && !mentions.contains(&token) {
                mentions.push(token);
            }
        }
        let now_ms = Utc::now().timestamp_millis();
        let msg_id = format!("msg_{}", Ulid::new().to_string().to_lowercase());
        self.ensure_channel_state(&post.channel_id).await?;

        // Determine routing state before/alongside persistence and check PolicyGate on bot turns.
        let (consecutive_bot_turns, paused_for_turn_limit, woken_bots) = match post.sender_kind {
            SenderKind::User => {
                {
                    let mut states = self
                        .channel_states
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let entry = states.entry(post.channel_id.clone()).or_default();
                    entry.consecutive_bot_turns = 0;
                    entry.paused = false;
                }
                let woken = self.resolve_user_wakeups(post.project_id.as_ref(), &mentions);
                (0u32, false, woken)
            }
            SenderKind::Bot => {
                let next_turns = {
                    let mut states = self
                        .channel_states
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let entry = states.entry(post.channel_id.clone()).or_default();
                    entry.consecutive_bot_turns = entry.consecutive_bot_turns.saturating_add(1);
                    entry.consecutive_bot_turns
                };

                let policy_ctx = PolicyCheckContext {
                    node_id: self.node_id.clone(),
                    project_id: post.project_id.clone(),
                    bot_id: Some(BotId::new(post.sender_id.clone())),
                    session_id: None,
                    session_kind: Some(SessionKind::Chat),
                    trigger_provenance: Some(TriggerProvenance::UserInteractive),
                };
                enforce_policy(
                    self.policy_gate.as_ref(),
                    &policy_ctx,
                    &PolicyAction::GroupChatRoute {
                        channel_id: post.channel_id.clone(),
                        consecutive_bot_turns: next_turns,
                    },
                )?;

                if next_turns >= self.max_autonomous_turns {
                    let mut states = self
                        .channel_states
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let entry = states.entry(post.channel_id.clone()).or_default();
                    entry.paused = true;
                    (next_turns, true, Vec::new())
                } else {
                    let woken = self.resolve_bot_wakeups(
                        post.project_id.as_ref(),
                        &post.sender_id,
                        &mentions,
                    );
                    (next_turns, false, woken)
                }
            }
        };

        self.persist_channel_state(&post.channel_id).await?;

        // Stamp and store under the clock lock, so this node's messages reach the log in HLC
        // order and a peer that pulls in between never sees a later stamp before an earlier one.
        let source = options
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(GROUP_MESSAGE_SOURCE_LOCAL)
            .to_owned();
        let record = {
            let mut clock = self.clock.lock().await?;
            let record = GroupMessageRecord {
                msg_id,
                channel_id: post.channel_id.clone(),
                project_id: post.project_id.clone(),
                hlc: clock.tick(now_ms.max(0) as u64),
                origin_node_id: self.node_id.clone(),
                sender_kind: post.sender_kind.as_str().to_owned(),
                sender_id: post.sender_id.clone(),
                body: post.body.clone(),
                mentions: mentions.clone(),
                reply_to_msg_id: post.reply_to_msg_id.clone(),
                created_at_ms: now_ms,
                source,
                source_meta: options.source_meta,
                attachments: options.attachments,
            };
            self.db
                .group_chat()
                .insert_group_message_idempotent(&record)
                .await?;
            clock.persist().await?;
            record
        };

        let _ = self.message_tx.send(record.clone());

        self.world_hub.emit_flow(FlowEdge {
            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
            timestamp_ms: now_ms.max(0) as u64,
            from_id: post.sender_id.clone(),
            to_id: post.channel_id.clone(),
            kind: FlowKind::GroupMessage,
            summary: truncate_summary(&post.body, 120),
        });

        let pause_banner = if paused_for_turn_limit {
            let banner_msg = format!(
                "Group chat paused after {} bot-to-bot turns — click Continue or reply",
                self.max_autonomous_turns
            );
            let banner = GroupChatPauseBanner {
                channel_id: post.channel_id.clone(),
                project_id: post.project_id.clone(),
                consecutive_bot_turns,
                message: banner_msg.clone(),
            };
            let _ = self.banner_tx.send(banner);

            self.hold_channel_sessions(&post.channel_id, post.project_id.as_ref(), now_ms)
                .await;

            self.world_hub.emit_flow(FlowEdge {
                id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
                timestamp_ms: now_ms.max(0) as u64,
                from_id: post.channel_id,
                to_id: "user".to_owned(),
                kind: FlowKind::GroupMessage,
                summary: banner_msg.clone(),
            });

            Some(banner_msg)
        } else {
            None
        };

        let woken_sessions = self.wake_bots(&record, &woken_bots).await;

        Ok(GroupChatRouteOutcome {
            message: record,
            woken_bots,
            woken_sessions,
            paused_for_turn_limit,
            pause_banner,
            consecutive_bot_turns,
        })
    }

    /// Routes a message that another paired node wrote and that federation sync already stored
    /// in `group_messages` (`T8.5`). The message is not stored again.
    ///
    /// Only Bots the message `@mentions` wake: an unmentioned user message stays on the
    /// origin node. A Bot message counts as a bot-to-bot turn on this node too, goes
    /// through the `PolicyGate` check, and pauses the channel at `max_autonomous_turns`, so two
    /// nodes cannot loop forever. A user message resets the count.
    pub async fn route_synced_message(
        &self,
        record: &GroupMessageRecord,
    ) -> Result<GroupChatRouteOutcome> {
        let now_ms = Utc::now().timestamp_millis();
        // Sync already observed this HLC on the shared node clock when it stored the message;
        // observing again keeps a router used without sync correct too.
        if let Err(err) = self
            .clock
            .observe(now_ms.max(0) as u64, &record.hlc)
            .await?
        {
            tracing::warn!(error = %err, msg_id = %record.msg_id, "remote group message HLC not observed");
        }
        self.ensure_channel_state(&record.channel_id).await?;
        let project_id = record
            .project_id
            .clone()
            .or_else(|| project_from_channel_id(&record.channel_id));
        let mut mentions = record.mentions.clone();
        for parsed in parse_mentions(&record.body) {
            if !mentions.iter().any(|m| m.eq_ignore_ascii_case(&parsed)) {
                mentions.push(parsed);
            }
        }
        // The sender lives on another node, so a local Bot with the same id is a different Bot.
        let exclude_sender = (record.origin_node_id == self.node_id && record.sender_kind == "bot")
            .then_some(record.sender_id.as_str());

        let (consecutive_bot_turns, paused_for_turn_limit) = if record.sender_kind == "bot" {
            let next_turns = {
                let mut states = self
                    .channel_states
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let entry = states.entry(record.channel_id.clone()).or_default();
                entry.consecutive_bot_turns = entry.consecutive_bot_turns.saturating_add(1);
                if entry.consecutive_bot_turns >= self.max_autonomous_turns {
                    entry.paused = true;
                }
                entry.consecutive_bot_turns
            };
            let policy_ctx = PolicyCheckContext {
                node_id: self.node_id.clone(),
                project_id: project_id.clone(),
                bot_id: Some(BotId::new(record.sender_id.clone())),
                session_id: None,
                session_kind: Some(SessionKind::Chat),
                trigger_provenance: Some(TriggerProvenance::UserInteractive),
            };
            enforce_policy(
                self.policy_gate.as_ref(),
                &policy_ctx,
                &PolicyAction::GroupChatRoute {
                    channel_id: record.channel_id.clone(),
                    consecutive_bot_turns: next_turns,
                },
            )?;
            (next_turns, next_turns >= self.max_autonomous_turns)
        } else {
            let mut states = self
                .channel_states
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = states.entry(record.channel_id.clone()).or_default();
            entry.consecutive_bot_turns = 0;
            entry.paused = false;
            (0, false)
        };
        self.persist_channel_state(&record.channel_id).await?;

        let woken_bots = if paused_for_turn_limit {
            Vec::new()
        } else {
            let scoped = self.scoped_participants(project_id.as_ref());
            match_mentions(&scoped, &mentions, exclude_sender)
        };

        self.world_hub.emit_flow(FlowEdge {
            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
            timestamp_ms: now_ms.max(0) as u64,
            from_id: record.sender_id.clone(),
            to_id: record.channel_id.clone(),
            kind: FlowKind::GroupMessage,
            summary: truncate_summary(&record.body, 120),
        });

        if paused_for_turn_limit {
            self.hold_channel_sessions(&record.channel_id, project_id.as_ref(), now_ms)
                .await;
        }
        let pause_banner = paused_for_turn_limit.then(|| {
            let message = format!(
                "Group chat paused after {} bot-to-bot turns — click Continue or reply",
                self.max_autonomous_turns
            );
            let _ = self.banner_tx.send(GroupChatPauseBanner {
                channel_id: record.channel_id.clone(),
                project_id: project_id.clone(),
                consecutive_bot_turns,
                message: message.clone(),
            });
            message
        });

        let mut message = record.clone();
        message.project_id = project_id;
        let _ = self.message_tx.send(message.clone());
        let woken_sessions = self.wake_bots(&message, &woken_bots).await;

        Ok(GroupChatRouteOutcome {
            message,
            woken_bots,
            woken_sessions,
            paused_for_turn_limit,
            pause_banner,
            consecutive_bot_turns,
        })
    }

    /// Moves the group chat sessions of a channel that just paused to `WaitingInput`, but only
    /// those with a turn queued or in flight (`Queued`, `Thinking`, `Acting`). Idle, finished
    /// and already waiting sessions keep their state; the pause itself is the channel's stored
    /// state (review-3 R13). The move is a compare-and-set, so a turn that ends meanwhile keeps
    /// its own result.
    async fn hold_channel_sessions(
        &self,
        channel_id: &str,
        project_id: Option<&ProjectId>,
        now_ms: i64,
    ) {
        let sessions = match self.db.sessions().list_sessions(project_id, None).await {
            Ok(sessions) => sessions,
            Err(err) => {
                tracing::warn!(channel_id, error = %err, "cannot list sessions of a paused channel");
                return;
            }
        };
        let channel_prefix = format!("group:{channel_id}:");
        for sess in sessions {
            let on_channel = sess.kind == SessionKind::Chat
                && sess
                    .channel_key
                    .as_deref()
                    .is_some_and(|k| k == channel_id || k.starts_with(&channel_prefix));
            if !on_channel || !CHANNEL_PAUSE_HOLDS.contains(&sess.state) {
                continue;
            }
            let moved = self
                .db
                .sessions()
                .transition_session_state(
                    &sess.session_id,
                    CHANNEL_PAUSE_HOLDS,
                    SessionState::WaitingInput,
                    now_ms,
                )
                .await
                .unwrap_or(false);
            if !moved {
                continue;
            }
            let updated_at_ms = now_ms.max(0) as u64;
            let known = self.world_hub.modify_session(&sess.session_id, |world| {
                world.state = SessionState::WaitingInput;
                world.activity = ActivityKind::WaitingHuman;
                world.updated_at_ms = updated_at_ms;
                true
            });
            if !known {
                self.world_hub.upsert_session(WorldSession {
                    id: sess.session_id,
                    kind: sess.kind,
                    node_id: self.node_id.clone(),
                    project_id: sess.project_id,
                    bot_id: sess.bot_id,
                    origin_session_id: sess.origin_session_id,
                    title: sess.title,
                    state: SessionState::WaitingInput,
                    activity: ActivityKind::WaitingHuman,
                    worktree_branch: sess.worktree_branch,
                    harness: None,
                    progress: None,
                    complexity: None,
                    dag_steps: Vec::new(),
                    token_usage: None,
                    created_at_ms: sess.created_at_ms.max(0) as u64,
                    updated_at_ms,
                });
            }
        }
    }

    /// Acknowledges a group chat message with an emoji without incrementing bot turn counters
    /// or waking any downstream Bots (`FR-S9`).
    pub async fn ack_no_reply(
        &self,
        channel_id: &str,
        msg_id: &str,
        bot_id: &BotId,
        emoji: &str,
    ) -> Result<()> {
        self.ensure_channel_state(channel_id).await?;
        let current_turns = self.channel_turn_count(channel_id);
        let policy_ctx = PolicyCheckContext {
            node_id: self.node_id.clone(),
            project_id: None,
            bot_id: Some(bot_id.clone()),
            session_id: None,
            session_kind: Some(SessionKind::Chat),
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        };
        enforce_policy(
            self.policy_gate.as_ref(),
            &policy_ctx,
            &PolicyAction::GroupChatRoute {
                channel_id: channel_id.to_owned(),
                consecutive_bot_turns: current_turns,
            },
        )?;

        self.world_hub.emit_flow(FlowEdge {
            id: format!("flow_{}", Ulid::new().to_string().to_lowercase()),
            timestamp_ms: Utc::now().timestamp_millis().max(0) as u64,
            from_id: bot_id.to_string(),
            to_id: channel_id.to_owned(),
            kind: FlowKind::GroupMessage,
            summary: format!("ack {emoji} on {msg_id}"),
        });

        Ok(())
    }

    fn resolve_user_wakeups(
        &self,
        project_id: Option<&ProjectId>,
        mentions: &[String],
    ) -> Vec<BotId> {
        let scoped = self.scoped_participants(project_id);
        let explicitly_woken = match_mentions(&scoped, mentions, None);
        if !explicitly_woken.is_empty() {
            return explicitly_woken;
        }

        // On a Project channel ("Everyone"), an unmentioned user message wakes every Bot in
        // the Project. Each Bot decides from its role and the channel whether to answer or
        // stay silent (`NO_REPLY`).
        if project_id.is_some() {
            return scoped.into_iter().map(|p| p.bot_id).collect();
        }

        Vec::new()
    }

    fn resolve_bot_wakeups(
        &self,
        project_id: Option<&ProjectId>,
        sender_id: &str,
        mentions: &[String],
    ) -> Vec<BotId> {
        let scoped = self.scoped_participants(project_id);
        match_mentions(&scoped, mentions, Some(sender_id))
    }

    fn scoped_participants(&self, project_id: Option<&ProjectId>) -> Vec<GroupChatParticipant> {
        let mut out: Vec<GroupChatParticipant> = {
            let guard = self
                .participants
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .iter()
                .filter(|p| p.project_id.as_ref() == project_id)
                .cloned()
                .collect()
        };
        if let Some((_, scheduler)) = self.scheduler() {
            // The Project's own Bots and the global Bots attached to it.
            for bot in scheduler.project_bots(project_id) {
                if out.iter().any(|p| p.bot_id == bot.bot_id) {
                    continue;
                }
                let is_main = bot.bot_id.as_str() == MAIN_BOT_ID;
                out.push(GroupChatParticipant::new(
                    bot.bot_id,
                    project_id.cloned(),
                    is_main,
                ));
            }
        }
        out
    }

    /// Starts or continues a `chat` session for every woken Bot and queues a turn with the
    /// recent channel messages. A task waits for each turn and posts its answer back.
    async fn wake_bots(&self, trigger: &GroupMessageRecord, woken: &[BotId]) -> Vec<SessionId> {
        if woken.is_empty() {
            return Vec::new();
        }
        let Some((router, scheduler)) = self.scheduler() else {
            return Vec::new();
        };
        // Pause All Bots & Triggers: the message is stored, but no Bot wakes (review-3 R22).
        if scheduler.is_paused() {
            tracing::info!(channel = %trigger.channel_id, msg_id = %trigger.msg_id, "all Bots are paused; group chat message wakes no Bot");
            return Vec::new();
        }
        // `wake_prompt` shows the last WAKE_CONTEXT_MESSAGES up to the trigger: read just
        // those (review-3 R11).
        let prompt_source = match self
            .db
            .group_chat()
            .list_group_messages_tail(
                &trigger.channel_id,
                Some(&trigger.hlc),
                WAKE_CONTEXT_MESSAGES + 1,
            )
            .await
        {
            Ok(messages) => messages,
            Err(err) => {
                tracing::warn!(error = %err, channel = %trigger.channel_id, "cannot read channel history for woken bots");
                vec![trigger.clone()]
            }
        };

        let mut sessions = Vec::new();
        for bot_id in woken {
            let session_id = match self.group_session_for(&scheduler, trigger, bot_id).await {
                Ok(id) => id,
                Err(err) => {
                    tracing::warn!(error = %err, bot = %bot_id, channel = %trigger.channel_id, "cannot start group chat session for woken bot");
                    continue;
                }
            };
            let prompt = wake_prompt(trigger, bot_id, &prompt_source);
            self.begin_pending_wake(&session_id);
            let origin = ChatTurnOrigin::GroupWake {
                channel_id: trigger.channel_id.clone(),
                trigger_msg_id: trigger.msg_id.clone(),
                bot_id: bot_id.clone(),
            };
            match scheduler
                .submit_chat_turn_with_origin(&session_id, prompt, origin)
                .await
            {
                Ok(done_rx) => {
                    tokio::spawn(finish_wake(
                        Arc::downgrade(&router),
                        session_id.clone(),
                        bot_id.clone(),
                        trigger.clone(),
                        done_rx,
                    ));
                    sessions.push(session_id);
                }
                Err(err) => {
                    self.end_pending_wake(&session_id);
                    tracing::warn!(error = %err, bot = %bot_id, session = %session_id, "cannot queue group chat turn for woken bot");
                }
            }
        }
        sessions
    }

    /// Restart recovery: puts the wake turns that were queued but not started before the last
    /// shutdown back on their sessions, and posts their answers as usual (review-3 R5). Call
    /// once at startup, after [`SessionScheduler::recover_interrupted_sessions`]. Returns how
    /// many wakes were replayed.
    pub async fn replay_pending_wakes(&self) -> Result<usize> {
        let Some((router, scheduler)) = self.scheduler() else {
            return Ok(0);
        };
        let mut replayed = 0;
        for wake in scheduler.pending_group_wakes().await? {
            let Some(trigger) = self
                .db
                .group_chat()
                .get_group_message(&wake.trigger_msg_id)
                .await?
            else {
                tracing::warn!(msg_id = %wake.trigger_msg_id, session = %wake.session_id, "dropping queued group wake: trigger message is gone");
                self.db
                    .sessions()
                    .delete_pending_chat_turn(wake.turn_id)
                    .await?;
                continue;
            };
            self.begin_pending_wake(&wake.session_id);
            match scheduler.replay_pending_chat_turn(wake.turn_id).await {
                Ok(done_rx) => {
                    tokio::spawn(finish_wake(
                        Arc::downgrade(&router),
                        wake.session_id.clone(),
                        wake.bot_id.clone(),
                        trigger,
                        done_rx,
                    ));
                    replayed += 1;
                }
                Err(err) => {
                    self.end_pending_wake(&wake.session_id);
                    tracing::warn!(error = %err, session = %wake.session_id, "cannot replay queued group wake");
                }
            }
        }
        if replayed > 0 {
            tracing::info!(
                replayed,
                "replayed group chat wakes queued before the restart"
            );
        }
        Ok(replayed)
    }

    /// Finds the Bot's `chat` session for the channel, or starts one (`PolicyGate`
    /// `SessionStart` runs inside [`SessionScheduler::start_chat_session`]).
    async fn group_session_for(
        &self,
        scheduler: &SessionScheduler,
        trigger: &GroupMessageRecord,
        bot_id: &BotId,
    ) -> Result<SessionId> {
        let key = group_session_channel_key(&trigger.channel_id, bot_id);
        let existing = self
            .db
            .sessions()
            .list_sessions(trigger.project_id.as_ref(), Some(bot_id))
            .await?
            .into_iter()
            .rfind(|s| {
                s.kind == SessionKind::Chat
                    && s.project_id == trigger.project_id
                    && s.channel_key.as_deref() == Some(key.as_str())
            });
        if let Some(found) = existing {
            return Ok(found.session_id);
        }
        scheduler
            .start_chat_session(
                trigger.project_id.clone(),
                Some(bot_id.clone()),
                Some(key),
                format!("#{}", trigger.channel_id),
                Some(TriggerProvenance::UserInteractive),
            )
            .await
    }

    fn begin_pending_wake(&self, session_id: &SessionId) {
        let mut guard = self
            .pending_wakes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(session_id.clone()).or_default();
        entry.turns = entry.turns.saturating_add(1);
    }

    /// Ends one pending wake turn and returns whether the session answered in group chat itself.
    fn end_pending_wake(&self, session_id: &SessionId) -> bool {
        let mut guard = self
            .pending_wakes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = guard.get_mut(session_id) else {
            return false;
        };
        let replied = entry.replied;
        entry.replied = false;
        entry.turns = entry.turns.saturating_sub(1);
        if entry.turns == 0 {
            guard.remove(session_id);
        }
        replied
    }
}

/// Waits for a woken Bot's turn and posts its final answer to the channel as the Bot's message
/// (unless the Bot already answered through `group_chat.post` / `ack_no_reply`, answered
/// [`NO_REPLY_SENTINEL`], or the turn did not complete).
fn finish_wake(
    router: Weak<GroupChatRouter>,
    session_id: SessionId,
    bot_id: BotId,
    trigger: GroupMessageRecord,
    done_rx: oneshot::Receiver<Result<SessionTurnResult>>,
) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let result = done_rx.await;
        let Some(router) = router.upgrade() else {
            return;
        };
        let replied_itself = router.end_pending_wake(&session_id);
        let result = match result {
            Ok(Ok(result)) => result,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, bot = %bot_id, session = %session_id, "group chat turn failed");
                return;
            }
            Err(_) => return,
        };
        let Some(body) = reply_body(&result) else {
            return;
        };
        if replied_itself {
            return;
        }
        let post = GroupChatPost {
            channel_id: trigger.channel_id.clone(),
            project_id: trigger.project_id.clone(),
            sender_kind: SenderKind::Bot,
            sender_id: bot_id.to_string(),
            body,
            reply_to_msg_id: Some(trigger.msg_id.clone()),
        };
        if let Err(err) = router.post_message(post).await {
            tracing::warn!(error = %err, bot = %bot_id, channel = %trigger.channel_id, "cannot post bot reply to group chat");
        }
    })
}

fn is_no_reply_sentinel(text: &str) -> bool {
    let trimmed = text.trim().trim_matches('`').trim();
    let trimmed = trimmed.strip_suffix('.').unwrap_or(trimmed).trim();
    trimmed.eq_ignore_ascii_case(NO_REPLY_SENTINEL)
}

/// The text a completed wake turn posts to the channel, if any.
fn reply_body(result: &SessionTurnResult) -> Option<String> {
    if result.final_state != SessionState::Completed {
        return None;
    }
    let text = result.output_text.trim();
    if text.is_empty() || is_no_reply_sentinel(text) {
        return None;
    }
    Some(text.to_owned())
}

/// Builds the turn prompt for a woken Bot: who woke it, the last [`WAKE_CONTEXT_MESSAGES`]
/// channel messages (oldest first), and how its answer is routed. Deterministic for the same
/// inputs.
pub fn wake_prompt(
    trigger: &GroupMessageRecord,
    bot_id: &BotId,
    history: &[GroupMessageRecord],
) -> String {
    let mut recent: Vec<&GroupMessageRecord> =
        history.iter().filter(|m| m.hlc <= trigger.hlc).collect();
    if !recent.iter().any(|m| m.msg_id == trigger.msg_id) {
        recent.push(trigger);
    }
    let skip = recent.len().saturating_sub(WAKE_CONTEXT_MESSAGES);
    let bot_slug = slug_from_bot_id(bot_id);
    let directly_mentioned = trigger.mentions.iter().any(|m| {
        !is_broadcast_mention(m)
            && (m.eq_ignore_ascii_case(&bot_slug) || m.eq_ignore_ascii_case(bot_id.as_str()))
    });
    let sender_label = if trigger.sender_kind == SenderKind::Bot.as_str() {
        "Bot"
    } else {
        "User"
    };
    let opening = if directly_mentioned {
        format!(
            "You are `@{bot_slug}` in group chat channel `{}`. {sender_label} `{}` woke you with message `{}`.",
            trigger.channel_id, trigger.sender_id, trigger.msg_id
        )
    } else {
        format!(
            "You are `@{bot_slug}` in group chat channel `{}`. {sender_label} `{}` posted message `{}` to everyone in this channel.",
            trigger.channel_id, trigger.sender_id, trigger.msg_id
        )
    };
    let mut lines = vec![
        opening,
        String::new(),
        "Recent messages (oldest first):".to_owned(),
    ];
    for msg in recent.into_iter().skip(skip) {
        let source_tag = if msg.source == GROUP_MESSAGE_SOURCE_TELEGRAM {
            let name = msg
                .source_meta
                .as_ref()
                .and_then(|m| m.get("display_name"))
                .and_then(|v| v.as_str())
                .unwrap_or(&msg.sender_id);
            format!(" [via Telegram, from {name}]")
        } else {
            String::new()
        };
        lines.push(format!(
            "- [{}] {} `{}`{}: {}",
            msg.msg_id, msg.sender_kind, msg.sender_id, source_tag, msg.body
        ));
    }
    lines.push(String::new());
    if directly_mentioned {
        lines.push(format!(
            "Your final answer is posted to `{}` as your message. Mention another Bot with \
             `@<slug>` only when it must act; every Bot-to-Bot turn counts toward the pause limit. \
             To stay silent, answer exactly `{NO_REPLY_SENTINEL}` or call `group_chat.ack_no_reply`.",
            trigger.channel_id
        ));
    } else {
        lines.push(format!(
            "Every Bot in this Project received this message (see Sibling Bots in Scope). \
             Answer if your role fits the request, if everyone was asked to respond, or if you \
             have something distinct to add. If another sibling Bot is a much better fit and \
             you have nothing to add, stay silent by answering exactly `{NO_REPLY_SENTINEL}` or \
             calling `group_chat.ack_no_reply`. Your final answer is posted to `{}` as your \
             message. Mention another Bot with `@<slug>` only when it must act; every \
             Bot-to-Bot turn counts toward the pause limit.",
            trigger.channel_id
        ));
    }
    lines.join("\n")
}

fn match_mentions(
    scoped: &[GroupChatParticipant],
    mentions: &[String],
    exclude_sender_id: Option<&str>,
) -> Vec<BotId> {
    let mut woken = Vec::new();
    let mut seen = HashSet::new();

    for mention in mentions {
        if is_broadcast_mention(mention) {
            for p in scoped {
                if exclude_sender_id.is_some_and(|s| s == p.bot_id.as_str()) {
                    continue;
                }
                if seen.insert(p.bot_id.clone()) {
                    woken.push(p.bot_id.clone());
                }
            }
            continue;
        }

        for p in scoped {
            if exclude_sender_id.is_some_and(|s| s == p.bot_id.as_str()) {
                continue;
            }
            let slug_match = p.slug.eq_ignore_ascii_case(mention);
            let id_match = p.bot_id.as_str().eq_ignore_ascii_case(mention);
            let bare_match = slug_from_bot_id(&p.bot_id).eq_ignore_ascii_case(mention);
            if (slug_match || id_match || bare_match) && seen.insert(p.bot_id.clone()) {
                woken.push(p.bot_id.clone());
            }
        }
    }

    woken
}

fn truncate_summary(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::AllowAllV1PolicyGate;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn parse_mentions_handles_slugs_all_and_ignores_emails() {
        let parsed =
            parse_mentions("Hey @alice, please sync with @bot_bob and @all (cc dev@example.com)!");
        assert_eq!(parsed, vec!["alice", "bot_bob", "all"]);
    }

    #[test]
    fn legacy_project_channel_names_map_to_one_canonical_id() {
        let proj = ProjectId::new("proj_acme");
        for alias in ["workspace", "group", "#workspace", "Group", ""] {
            assert_eq!(
                canonical_channel_id(alias, Some(&proj)),
                "proj:proj_acme:workspace",
                "{alias:?}"
            );
        }
        // Other ids, and aliases without a Project, stay as they are.
        assert_eq!(
            canonical_channel_id("proj:proj_acme:design", Some(&proj)),
            "proj:proj_acme:design"
        );
        assert_eq!(
            canonical_channel_id("global:general", Some(&proj)),
            "global:general"
        );
        assert_eq!(canonical_channel_id("workspace", None), "workspace");
    }

    #[tokio::test]
    async fn desktop_and_mobile_posts_land_in_one_channel() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let router = GroupChatRouter::new(node_id, db.clone(), hub, gate);
        let proj = ProjectId::new("proj_acme");
        for (channel, body) in [("workspace", "from desktop"), ("group", "from mobile")] {
            router
                .post_message(GroupChatPost {
                    channel_id: channel.to_owned(),
                    project_id: Some(proj.clone()),
                    sender_kind: SenderKind::User,
                    sender_id: "user".to_owned(),
                    body: body.to_owned(),
                    reply_to_msg_id: None,
                })
                .await?;
        }
        let stored = db
            .group_chat()
            .list_group_messages_since_hlc("proj:proj_acme:workspace", None, None)
            .await?;
        assert_eq!(stored.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn bot_loop_stops_deterministically_at_turn_6_and_resets_on_user_message() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));

        let router = GroupChatRouter::new(node_id, db.clone(), Arc::clone(&hub), gate);
        let proj_id = ProjectId::new("proj_acme");
        let alice = BotId::new("bot_alice");
        let bob = BotId::new("bot_bob");
        let main = BotId::new("bot_main");

        router.register_participant(GroupChatParticipant::new(
            main.clone(),
            Some(proj_id.clone()),
            true,
        ));
        router.register_participant(GroupChatParticipant::new(
            alice.clone(),
            Some(proj_id.clone()),
            false,
        ));
        router.register_participant(GroupChatParticipant::new(
            bob.clone(),
            Some(proj_id.clone()),
            false,
        ));

        let channel_id = project_channel_id(&proj_id, "general");
        let mut banner_rx = router.subscribe_pause_banners();

        // Unmentioned user message on project channel ("Everyone") wakes all Project Bots.
        let user_unmentioned = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(proj_id.clone()),
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "Please summarize status.".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(
            user_unmentioned.woken_bots,
            vec![main.clone(), alice.clone(), bob.clone()]
        );
        assert_eq!(user_unmentioned.consecutive_bot_turns, 0);

        // User wakes @alice -> starts autonomous ping-pong with @bob.
        let kick_off = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(proj_id.clone()),
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "@alice please review with @bob".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(kick_off.woken_bots, vec![alice.clone(), bob.clone()]);
        assert_eq!(kick_off.consecutive_bot_turns, 0);

        // Turns 1..=5 wake the sibling bot; turn 6 pauses deterministically!
        for turn in 1..=6u32 {
            let (sender, target_mention, expected_wake) = if turn % 2 == 1 {
                (&alice, "@bob", &bob)
            } else {
                (&bob, "@alice", &alice)
            };
            let outcome = router
                .post_message(GroupChatPost {
                    channel_id: channel_id.clone(),
                    project_id: Some(proj_id.clone()),
                    sender_kind: SenderKind::Bot,
                    sender_id: sender.as_str().to_owned(),
                    body: format!("Turn {turn} ping {target_mention}"),
                    reply_to_msg_id: None,
                })
                .await?;
            assert_eq!(outcome.consecutive_bot_turns, turn);

            if turn < 6 {
                assert!(!outcome.paused_for_turn_limit);
                assert_eq!(outcome.woken_bots, vec![expected_wake.clone()]);
                assert!(outcome.pause_banner.is_none());
            } else {
                assert!(outcome.paused_for_turn_limit);
                assert!(outcome.woken_bots.is_empty());
                assert!(outcome
                    .pause_banner
                    .as_deref()
                    .is_some_and(|b| b.contains("paused after 6 bot-to-bot turns")));
            }
        }

        assert!(router.is_channel_paused(&channel_id));
        let banner = banner_rx.try_recv()?;
        assert_eq!(banner.channel_id, channel_id);
        assert_eq!(banner.consecutive_bot_turns, 6);

        // Posting a new user message resets consecutive_bot_turns to 0 immediately.
        let reset_outcome = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(proj_id.clone()),
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "Continue @alice".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(reset_outcome.consecutive_bot_turns, 0);
        assert!(!reset_outcome.paused_for_turn_limit);
        assert!(!router.is_channel_paused(&channel_id));
        assert_eq!(reset_outcome.woken_bots, vec![alice]);

        // Verify HLC-ordered persistence in SQLite.
        let persisted = db
            .group_chat()
            .list_group_messages_since_hlc(&channel_id, None, None)
            .await?;
        assert_eq!(persisted.len(), 9);
        for pair in persisted.windows(2) {
            assert!(pair[0].hlc < pair[1].hlc);
        }
        Ok(())
    }

    /// The bot-to-bot count, the pause and the HLC survive a restart (review-3 R12).
    #[tokio::test]
    async fn anti_loop_state_and_hlc_survive_a_restart() -> Result<()> {
        let dir = TempDir::new()?;
        let path = dir.path().join("state.db");
        let node_id = NodeId::new("node_local");
        let proj_id = ProjectId::new("proj_acme");
        let channel_id = project_channel_id(&proj_id, "general");
        let alice = BotId::new("bot_alice");
        let bob = BotId::new("bot_bob");
        let router_on = |db: StorageDb| {
            let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
            let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
            let router =
                GroupChatRouter::with_max_autonomous_turns(node_id.clone(), db, hub, gate, 3);
            for bot in [&alice, &bob] {
                router.register_participant(GroupChatParticipant::new(
                    bot.clone(),
                    Some(proj_id.clone()),
                    false,
                ));
            }
            router
        };
        let bot_post = |sender: &BotId, mention: &str| GroupChatPost {
            channel_id: channel_id.clone(),
            project_id: Some(proj_id.clone()),
            sender_kind: SenderKind::Bot,
            sender_id: sender.as_str().to_owned(),
            body: format!("ping {mention}"),
            reply_to_msg_id: None,
        };

        let db = StorageDb::open_and_migrate(&path).await?;
        let router = router_on(db.clone());
        for turn in 1..=3u32 {
            let outcome = router.post_message(bot_post(&alice, "@bob")).await?;
            assert_eq!(outcome.consecutive_bot_turns, turn);
        }
        assert!(router.is_channel_paused(&channel_id));
        let last_hlc = db
            .group_chat()
            .list_group_messages_since_hlc(&channel_id, None, None)
            .await?
            .pop()
            .map(|m| m.hlc);
        drop(router);
        drop(db);

        // Restart: the channel is still paused and the count goes on.
        let db = StorageDb::open_and_migrate(&path).await?;
        let router = router_on(db.clone());
        assert_eq!(router.channel_state(&channel_id).await?, (3, true));
        let outcome = router.post_message(bot_post(&bob, "@alice")).await?;
        assert_eq!(outcome.consecutive_bot_turns, 4);
        assert!(outcome.paused_for_turn_limit);
        assert!(outcome.woken_bots.is_empty());
        assert!(Some(&outcome.message.hlc) > last_hlc.as_ref());

        // Continue is stored too.
        router.continue_channel(&channel_id).await?;
        drop(router);
        let router = router_on(db.clone());
        assert_eq!(router.channel_state(&channel_id).await?, (0, false));
        let outcome = router.post_message(bot_post(&alice, "@bob")).await?;
        assert_eq!(outcome.woken_bots, vec![bob.clone()]);
        Ok(())
    }

    /// A channel pause holds only sessions with a turn queued or running (review-3 R13).
    #[tokio::test]
    async fn pause_holds_only_busy_sessions_of_the_channel() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let router = GroupChatRouter::with_max_autonomous_turns(
            node_id,
            db.clone(),
            Arc::clone(&hub),
            gate,
            2,
        );
        let proj_id = ProjectId::new("proj_acme");
        let channel_id = project_channel_id(&proj_id, "general");
        let other_channel = project_channel_id(&proj_id, "random");
        let alice = BotId::new("bot_alice");
        let bob = BotId::new("bot_bob");
        for bot in [&alice, &bob] {
            router.register_participant(GroupChatParticipant::new(
                bot.clone(),
                Some(proj_id.clone()),
                false,
            ));
        }
        let session = |key: String, bot: &BotId, state: SessionState| bs_storage::SessionRecord {
            session_id: SessionId::new_ulid(),
            project_id: Some(proj_id.clone()),
            bot_id: Some(bot.clone()),
            kind: SessionKind::Chat,
            channel_key: Some(key),
            origin_session_id: None,
            title: "group".to_owned(),
            state,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let done = session(
            format!("group:{channel_id}:{alice}"),
            &alice,
            SessionState::Completed,
        );
        let busy = session(
            format!("group:{channel_id}:{bob}"),
            &bob,
            SessionState::Thinking,
        );
        let elsewhere = session(
            format!("group:{other_channel}:{bob}"),
            &bob,
            SessionState::Thinking,
        );
        for rec in [&done, &busy, &elsewhere] {
            db.sessions().upsert_session(rec).await?;
        }

        for sender in [&alice, &bob] {
            router
                .post_message(GroupChatPost {
                    channel_id: channel_id.clone(),
                    project_id: Some(proj_id.clone()),
                    sender_kind: SenderKind::Bot,
                    sender_id: sender.as_str().to_owned(),
                    body: "ping".to_owned(),
                    reply_to_msg_id: None,
                })
                .await?;
        }
        assert_eq!(router.channel_state(&channel_id).await?, (2, true));
        assert_eq!(
            db.group_chat().get_channel_state(&channel_id).await?,
            Some((2, true))
        );

        let state_of = |id: &SessionId| {
            let db = db.clone();
            let id = id.clone();
            async move {
                db.sessions()
                    .get_session(&id)
                    .await
                    .map(|r| r.map(|r| r.state))
            }
        };
        assert_eq!(
            state_of(&done.session_id).await?,
            Some(SessionState::Completed)
        );
        assert_eq!(
            state_of(&busy.session_id).await?,
            Some(SessionState::WaitingInput)
        );
        assert_eq!(
            state_of(&elsewhere.session_id).await?,
            Some(SessionState::Thinking)
        );
        assert_eq!(
            hub.session(&busy.session_id).map(|s| s.state),
            Some(SessionState::WaitingInput)
        );
        assert!(hub.session(&done.session_id).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn ack_no_reply_produces_zero_wakeups_and_does_not_advance_turn_counter() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));

        let router = GroupChatRouter::new(node_id, db, Arc::clone(&hub), gate);
        let channel_id = global_channel_id("general");
        let bob = BotId::new("bot_bob");

        let flow_count_before = hub.snapshot().recent_flows.len();
        router
            .ack_no_reply(&channel_id, "msg_123", &bob, "👍")
            .await?;

        assert_eq!(router.channel_turn_count(&channel_id), 0);
        assert!(!router.is_channel_paused(&channel_id));
        let snap = hub.snapshot();
        assert_eq!(snap.recent_flows.len(), flow_count_before + 1);
        assert!(snap
            .recent_flows
            .last()
            .is_some_and(|f| f.summary.contains("ack 👍 on msg_123")));
        Ok(())
    }

    /// Executor that answers every chat turn with a fixed text and records the prompts.
    struct EchoExecutor {
        answer: String,
        prompts: Mutex<Vec<(Option<BotId>, String, String)>>,
    }

    impl crate::scheduler::SessionExecutor for EchoExecutor {
        fn execute_turn(
            &self,
            ctx: crate::scheduler::SessionTurnContext,
            _cancel: crate::scheduler::CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            self.prompts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((
                    ctx.bot_id.clone(),
                    ctx.input_prompt.clone(),
                    ctx.system_context,
                ));
            let answer = self.answer.clone();
            Box::pin(async move { Ok(SessionTurnResult::completed(answer)) })
        }
    }

    fn manifest(name: &str) -> bs_proto::BotManifest {
        bs_proto::BotManifest {
            id: None,
            name: name.to_owned(),
            role: Some(format!("{name} role")),
            harness: "cli:claude".to_owned(),
            max_concurrent_sessions: 1,
            triggers: Vec::new(),
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        }
    }

    #[tokio::test]
    async fn scheduler_bots_join_project_channels_and_everyone_wakes_on_unmentioned_posts(
    ) -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let executor = Arc::new(EchoExecutor {
            answer: "On it.".to_owned(),
            prompts: Mutex::new(Vec::new()),
        });
        let scheduler = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&hub),
            Arc::clone(&gate),
            Arc::clone(&executor) as Arc<dyn crate::scheduler::SessionExecutor>,
            Arc::new(bs_sandbox::WorktreeManager::new()),
        ));
        let proj = ProjectId::new("proj_acme");
        scheduler.register_bot(
            Some(proj.clone()),
            BotId::new("bot_main"),
            manifest("Main"),
            None,
        );
        scheduler.register_bot(
            Some(proj.clone()),
            BotId::new("bot_qa"),
            manifest("QA"),
            None,
        );
        scheduler.register_bot(None, BotId::new("bot_personal"), manifest("Personal"), None);

        let router = Arc::new(GroupChatRouter::new(node_id, db.clone(), hub, gate));
        // Before the scheduler is attached, nobody is a participant and nothing is woken.
        assert!(router.participants(Some(&proj)).is_empty());
        router.attach_scheduler(&scheduler);

        let slugs = |scope: Option<&ProjectId>| -> Vec<String> {
            router
                .participants(scope)
                .into_iter()
                .map(|p| p.slug)
                .collect()
        };
        assert_eq!(slugs(Some(&proj)), vec!["main", "qa"]);
        assert_eq!(slugs(None), vec!["personal"]);

        // Project inferred from the channel; unmentioned user post wakes every Project Bot.
        let channel_id = project_channel_id(&proj, "general");
        let outcome = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: None,
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "What is the status?".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(outcome.message.project_id.as_ref(), Some(&proj));
        assert_eq!(
            outcome.woken_bots,
            vec![BotId::new("bot_main"), BotId::new("bot_qa")]
        );
        assert_eq!(outcome.woken_sessions.len(), 2);

        // Both Bots' answers are posted back as Bot messages replying to the user's post.
        let replies = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let msgs = db
                    .group_chat()
                    .list_group_messages_since_hlc(&channel_id, None, None)
                    .await?;
                if msgs.len() >= 3 {
                    return Ok::<_, anyhow::Error>(msgs[1..].to_vec());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await??;
        let mut reply_senders: Vec<String> = replies.iter().map(|r| r.sender_id.clone()).collect();
        reply_senders.sort();
        assert_eq!(reply_senders, vec!["bot_main", "bot_qa"]);
        for reply in &replies {
            assert_eq!(reply.body, "On it.");
            assert_eq!(reply.reply_to_msg_id, Some(outcome.message.msg_id.clone()));
        }
        assert_eq!(router.channel_turn_count(&channel_id), 2);

        let session = db
            .sessions()
            .get_session(&outcome.woken_sessions[0])
            .await?
            .ok_or_else(|| anyhow::anyhow!("woken session missing"))?;
        assert_eq!(
            session.channel_key.as_deref(),
            Some(group_session_channel_key(&channel_id, &BotId::new("bot_main")).as_str())
        );

        // The chat turn got the PromptBuilder preamble (siblings + hygiene rule) and the broadcast wake prompt.
        let prompts = executor
            .prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let (_, main_prompt, main_system) = prompts
            .iter()
            .find(|(bot, _, _)| *bot == Some(BotId::new("bot_main")))
            .ok_or_else(|| anyhow::anyhow!("main prompt missing"))?;
        assert!(main_prompt.contains("What is the status?"));
        assert!(main_prompt.contains("to everyone in this channel"));
        assert!(main_prompt.contains("Every Bot in this Project received this message"));
        assert!(main_system.contains("`@qa`"));
        assert!(!main_system.contains("`@personal`"));
        assert!(main_system.contains(crate::prompt_builder::PROJECT_STATE_HYGIENE_RULE));

        // Explicit @qa wakes only QA, with a direct wake prompt.
        let direct = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(proj.clone()),
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "@qa run the smoke suite".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(direct.woken_bots, vec![BotId::new("bot_qa")]);

        // Unregistered Bots leave the channel at once.
        assert!(scheduler.unregister_bot(Some(&proj), &BotId::new("bot_qa")));
        assert_eq!(slugs(Some(&proj)), vec!["main"]);
        Ok(())
    }

    /// Executor whose reply depends on which Bot is running.
    struct PerBotExecutor {
        replies: HashMap<BotId, String>,
    }

    impl crate::scheduler::SessionExecutor for PerBotExecutor {
        fn execute_turn(
            &self,
            ctx: crate::scheduler::SessionTurnContext,
            _cancel: crate::scheduler::CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            let answer = ctx
                .bot_id
                .as_ref()
                .and_then(|id| self.replies.get(id))
                .cloned()
                .unwrap_or_else(|| NO_REPLY_SENTINEL.to_owned());
            Box::pin(async move { Ok(SessionTurnResult::completed(answer)) })
        }
    }

    #[tokio::test]
    async fn everyone_channel_wakes_all_project_bots_and_silences_no_reply() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let mut replies = HashMap::new();
        replies.insert(BotId::new("bot_crewmate"), "`NO_REPLY`".to_owned());
        replies.insert(BotId::new("bot_reviewer"), "Looks solid.".to_owned());
        replies.insert(BotId::new("bot_designer"), "NO_REPLY.".to_owned());
        let executor = Arc::new(PerBotExecutor { replies });
        let scheduler = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            Arc::clone(&hub),
            Arc::clone(&gate),
            executor as Arc<dyn crate::scheduler::SessionExecutor>,
            Arc::new(bs_sandbox::WorktreeManager::new()),
        ));
        let proj = ProjectId::new("proj_acme");
        let mut coord = manifest("Crewmate");
        coord.coordinator = true;
        scheduler.register_bot(Some(proj.clone()), BotId::new("bot_crewmate"), coord, None);
        scheduler.register_bot(
            Some(proj.clone()),
            BotId::new("bot_reviewer"),
            manifest("Reviewer"),
            None,
        );
        scheduler.register_bot(
            Some(proj.clone()),
            BotId::new("bot_designer"),
            manifest("Designer"),
            None,
        );

        let router = Arc::new(GroupChatRouter::new(node_id, db.clone(), hub, gate));
        router.attach_scheduler(&scheduler);
        let channel_id = project_workspace_channel_id(&proj);

        // Unmentioned message in Everyone wakes all three Bots; only Reviewer posts, while
        // Crewmate (`NO_REPLY`) and Designer (NO_REPLY.) stay silent.
        let outcome = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(proj.clone()),
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "Can someone review the auth diff?".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(
            outcome.woken_bots,
            vec![
                BotId::new("bot_crewmate"),
                BotId::new("bot_designer"),
                BotId::new("bot_reviewer"),
            ]
        );

        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let msgs = db
                    .group_chat()
                    .list_group_messages_since_hlc(&channel_id, None, None)
                    .await?;
                if msgs.len() >= 2 && scheduler.running_turn_count() == 0 {
                    return Ok::<_, anyhow::Error>(msgs);
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await??;
        assert_eq!(reply.len(), 2);
        assert_eq!(reply[1].sender_id, "bot_reviewer");
        assert_eq!(reply[1].body, "Looks solid.");
        assert_eq!(router.channel_turn_count(&channel_id), 1);

        // `@everyone` also broadcasts to all Project Bots (excluding the sender for Bot posts).
        let broadcast = router
            .post_message(GroupChatPost {
                channel_id: channel_id.clone(),
                project_id: Some(proj.clone()),
                sender_kind: SenderKind::Bot,
                sender_id: "bot_crewmate".to_owned(),
                body: "@everyone sync up please".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert_eq!(
            broadcast.woken_bots,
            vec![BotId::new("bot_designer"), BotId::new("bot_reviewer")]
        );

        // Unmentioned post on a global channel still wakes nobody.
        let global = router
            .post_message(GroupChatPost {
                channel_id: global_channel_id("general"),
                project_id: None,
                sender_kind: SenderKind::User,
                sender_id: "user".to_owned(),
                body: "hello".to_owned(),
                reply_to_msg_id: None,
            })
            .await?;
        assert!(global.woken_bots.is_empty());
        Ok(())
    }

    /// Executor whose turns never return (the host dies while they run).
    struct StuckExecutor;

    impl crate::scheduler::SessionExecutor for StuckExecutor {
        fn execute_turn(
            &self,
            _ctx: crate::scheduler::SessionTurnContext,
            _cancel: crate::scheduler::CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(std::future::pending())
        }
    }

    /// R5: a group wake queued behind a running turn survives a restart, runs, and its answer
    /// is posted to the channel.
    #[tokio::test]
    async fn queued_group_wakes_are_replayed_after_a_restart() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let proj = ProjectId::new("proj_acme");
        let channel_id = project_channel_id(&proj, "general");
        let boot = |executor: Arc<dyn crate::scheduler::SessionExecutor>| {
            let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
            let gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
            let scheduler = Arc::new(SessionScheduler::new(
                node_id.clone(),
                db.clone(),
                Arc::clone(&hub),
                Arc::clone(&gate),
                executor,
                Arc::new(bs_sandbox::WorktreeManager::new()),
            ));
            scheduler.register_bot(
                Some(proj.clone()),
                BotId::new("bot_main"),
                manifest("Main"),
                None,
            );
            let router = Arc::new(GroupChatRouter::new(node_id.clone(), db.clone(), hub, gate));
            router.attach_scheduler(&scheduler);
            (scheduler, router)
        };
        let post = |body: &str| GroupChatPost {
            channel_id: channel_id.clone(),
            project_id: None,
            sender_kind: SenderKind::User,
            sender_id: "user".to_owned(),
            body: body.to_owned(),
            reply_to_msg_id: None,
        };

        let (first_scheduler, first_router) = boot(Arc::new(StuckExecutor));
        first_router.post_message(post("first question")).await?;
        let wait_until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while first_scheduler.running_turn_count() == 0 {
            assert!(std::time::Instant::now() < wait_until, "wake never started");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let second = first_router.post_message(post("second question")).await?;
        assert_eq!(first_scheduler.pending_group_wakes().await?.len(), 1);

        // Restart: the started wake is dropped, the queued one is replayed and answered.
        let (scheduler, router) = boot(Arc::new(EchoExecutor {
            answer: "Answer after restart.".to_owned(),
            prompts: Mutex::new(Vec::new()),
        }));
        scheduler.recover_interrupted_sessions().await?;
        assert_eq!(router.replay_pending_wakes().await?, 1);

        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let msgs = db
                    .group_chat()
                    .list_group_messages_since_hlc(&channel_id, None, None)
                    .await?;
                if let Some(reply) = msgs.iter().find(|m| m.sender_id == "bot_main") {
                    return Ok::<_, anyhow::Error>(reply.clone());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await??;
        assert_eq!(reply.body, "Answer after restart.");
        assert_eq!(reply.reply_to_msg_id, Some(second.message.msg_id.clone()));
        assert!(scheduler.pending_group_wakes().await?.is_empty());
        Ok(())
    }

    #[test]
    fn wake_prompt_is_deterministic_and_keeps_the_last_messages() {
        let node = NodeId::new("node_local");
        let msgs: Vec<GroupMessageRecord> = (0..30u16)
            .map(|i| GroupMessageRecord {
                msg_id: format!("msg_{i:02}"),
                channel_id: "global:general".to_owned(),
                project_id: None,
                hlc: bs_proto::HlcTimestamp {
                    wall_ms: 1_000 + u64::from(i),
                    logical: 0,
                    node_id: node.clone(),
                },
                origin_node_id: node.clone(),
                sender_kind: "user".to_owned(),
                sender_id: "user".to_owned(),
                body: format!("body {i}"),
                mentions: Vec::new(),
                reply_to_msg_id: None,
                created_at_ms: 1_000 + i64::from(i),
                source: GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
                source_meta: None,
                attachments: Vec::new(),
            })
            .collect();
        let trigger = &msgs[25];
        let bot = BotId::new("bot_bob");
        let prompt = wake_prompt(trigger, &bot, &msgs);
        assert_eq!(prompt, wake_prompt(trigger, &bot, &msgs));
        assert!(prompt.starts_with("You are `@bob` in group chat channel `global:general`."));
        assert!(prompt.contains("to everyone in this channel"));
        assert!(prompt.contains("Every Bot in this Project received this message"));
        // Messages after the trigger are left out; only the last 20 up to it are kept.
        assert!(prompt.contains("body 25"));
        assert!(!prompt.contains("body 26"));
        assert!(prompt.contains("body 6"));
        assert!(!prompt.contains("body 5\n"));
        assert_eq!(prompt.matches("- [msg_").count(), WAKE_CONTEXT_MESSAGES);

        // Direct @mention uses the focused prompt instead of the broadcast guidance.
        let mut direct_trigger = trigger.clone();
        direct_trigger.mentions = vec!["bob".to_owned()];
        let direct_prompt = wake_prompt(&direct_trigger, &bot, &msgs);
        assert!(direct_prompt.contains("woke you with message `msg_25`"));
        assert!(!direct_prompt.contains("Every Bot in this Project received this message"));
    }

    #[test]
    fn project_is_read_from_project_channels_only() {
        assert_eq!(
            project_from_channel_id("proj:proj_acme:general"),
            Some(ProjectId::new("proj_acme"))
        );
        assert_eq!(project_from_channel_id("global:general"), None);
        assert_eq!(project_from_channel_id("proj::general"), None);
    }
}
