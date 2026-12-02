//! Many-to-many Group Chat router, `@mention` parser, HLC stamping, and anti-loop guard (`T3.3`, `FR-U5`, `FR-S9`).

use crate::error::Result;
use crate::policy_gate::enforce_policy;
use crate::world_hub::WorldHub;
use bs_proto::{
    ActivityKind, BotId, FlowEdge, FlowKind, HlcClock, NodeId, PolicyAction, PolicyCheckContext,
    PolicyGate, ProjectId, SessionKind, SessionState, TriggerProvenance, WorldSession,
};
use bs_storage::{GroupMessageRecord, StorageDb};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast;
use ulid::Ulid;

/// Default maximum consecutive bot-to-bot turns before pausing group chat (`FR-S9`).
pub const DEFAULT_MAX_AUTONOMOUS_TURNS: u32 = 6;

const BANNER_CHANNEL_CAPACITY: usize = 128;

/// Formats a canonical Project group chat channel ID (`proj:<project_id>:<topic>`).
pub fn project_channel_id(project_id: &ProjectId, topic: &str) -> String {
    format!("proj:{project_id}:{topic}")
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

/// Routing result returned by [`GroupChatRouter::post_message`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupChatRouteOutcome {
    pub message: GroupMessageRecord,
    pub woken_bots: Vec<BotId>,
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

#[derive(Debug, Default, Clone)]
struct ChannelRoutingState {
    consecutive_bot_turns: u32,
    paused: bool,
}

/// Parses `@<slug>` and `@all` mentions from a message body while ignoring email addresses.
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

/// Coordinates many-to-many group chat persistence, HLC causal ordering, `@mention` wakeups,
/// `ack_no_reply`, and deterministic bot-to-bot anti-loop protection (`FR-S9`).
pub struct GroupChatRouter {
    node_id: NodeId,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    policy_gate: Arc<dyn PolicyGate>,
    clock: Mutex<HlcClock>,
    max_autonomous_turns: u32,
    participants: RwLock<Vec<GroupChatParticipant>>,
    channel_states: Mutex<HashMap<String, ChannelRoutingState>>,
    banner_tx: broadcast::Sender<GroupChatPauseBanner>,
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
        let clock = HlcClock::new(node_id.clone());
        Self {
            node_id,
            db,
            world_hub,
            policy_gate,
            clock: Mutex::new(clock),
            max_autonomous_turns: max_autonomous_turns.max(1),
            participants: RwLock::new(Vec::new()),
            channel_states: Mutex::new(HashMap::new()),
            banner_tx,
        }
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

    /// Returns the current consecutive bot-to-bot turn count for `channel_id`.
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
    pub fn continue_channel(&self, channel_id: &str) {
        let mut guard = self
            .channel_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = guard.entry(channel_id.to_owned()).or_default();
        state.consecutive_bot_turns = 0;
        state.paused = false;
    }

    /// Persists a message stamped with `HlcClock::tick`, evaluates `PolicyGate`, emits a
    /// [`FlowEdge`], and returns the exact list of woken Bots (or pauses at turn `max_autonomous_turns`).
    pub async fn post_message(&self, post: GroupChatPost) -> Result<GroupChatRouteOutcome> {
        let mentions = parse_mentions(&post.body);
        let now_ms = Utc::now().timestamp_millis();
        let hlc = {
            let mut clock = self
                .clock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            clock.tick(now_ms.max(0) as u64)
        };

        let msg_id = format!("msg_{}", Ulid::new().to_string().to_lowercase());
        let record = GroupMessageRecord {
            msg_id,
            channel_id: post.channel_id.clone(),
            project_id: post.project_id.clone(),
            hlc,
            origin_node_id: self.node_id.clone(),
            sender_kind: post.sender_kind.as_str().to_owned(),
            sender_id: post.sender_id.clone(),
            body: post.body.clone(),
            mentions: mentions.clone(),
            reply_to_msg_id: post.reply_to_msg_id.clone(),
            created_at_ms: now_ms,
        };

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

        self.db
            .group_chat()
            .insert_group_message_idempotent(&record)
            .await?;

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

            // Transition any persisted group chat sessions on this channel to WaitingInput.
            if let Ok(sessions) = self
                .db
                .sessions()
                .list_sessions(post.project_id.as_ref(), None)
                .await
            {
                let channel_prefix = format!("group:{}:", post.channel_id);
                for mut sess in sessions {
                    if sess.kind == SessionKind::Chat
                        && sess
                            .channel_key
                            .as_deref()
                            .is_some_and(|k| k == post.channel_id || k.starts_with(&channel_prefix))
                    {
                        let _ = self
                            .db
                            .sessions()
                            .update_session_state(
                                &sess.session_id,
                                SessionState::WaitingInput,
                                now_ms,
                            )
                            .await;
                        sess.state = SessionState::WaitingInput;
                        sess.updated_at_ms = now_ms;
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
                            progress: None,
                            complexity: None,
                            dag_steps: Vec::new(),
                            token_usage: None,
                            created_at_ms: sess.created_at_ms.max(0) as u64,
                            updated_at_ms: now_ms.max(0) as u64,
                        });
                    }
                }
            }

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

        Ok(GroupChatRouteOutcome {
            message: record,
            woken_bots,
            paused_for_turn_limit,
            pause_banner,
            consecutive_bot_turns,
        })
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

        // On a Project channel, unmentioned user messages route to the Project's Main Bot (`FR-U2`).
        if project_id.is_some() {
            if let Some(main) = scoped
                .iter()
                .find(|p| p.is_main)
                .or_else(|| scoped.iter().find(|p| p.bot_id.as_str() == "bot_main"))
            {
                return vec![main.bot_id.clone()];
            }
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
        let guard = self
            .participants
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .filter(|p| p.project_id.as_ref() == project_id)
            .cloned()
            .collect()
    }
}

fn match_mentions(
    scoped: &[GroupChatParticipant],
    mentions: &[String],
    exclude_sender_id: Option<&str>,
) -> Vec<BotId> {
    let mut woken = Vec::new();
    let mut seen = HashSet::new();

    for mention in mentions {
        if mention == "all" {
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

        // Unmentioned user message on project channel routes to Main Bot.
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
        assert_eq!(user_unmentioned.woken_bots, vec![main.clone()]);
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
}
