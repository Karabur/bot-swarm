//! Live per-turn event sink handed to [`crate::SessionExecutor`]s so agent activity streams
//! into the World Graph while a turn runs (assistant text, thinking, tool activity, subagents).

use crate::world_hub::WorldHub;
use bs_proto::{
    ActivityKind, FlowEdge, FlowKind, SessionId, SessionOutputChannel, SessionState, SubagentId,
    TokenUsage, WorldSubagent,
};
use chrono::Utc;
use std::sync::Arc;

/// Streams live output of one executor turn into the [`WorldHub`].
///
/// Every method is cheap and never fails; a sink built with [`SessionEventSink::detached`]
/// silently drops all events (useful for tests and tools that run outside the World Graph).
#[derive(Debug, Clone)]
pub struct SessionEventSink {
    world_hub: Option<Arc<WorldHub>>,
    session_id: SessionId,
    turn_id: String,
}

impl SessionEventSink {
    /// Creates a sink that publishes into `world_hub` for `session_id` with a fresh turn ID.
    pub fn new(world_hub: Arc<WorldHub>, session_id: SessionId) -> Self {
        Self {
            world_hub: Some(world_hub),
            session_id,
            turn_id: new_turn_id(),
        }
    }

    /// Creates a sink that drops every event.
    pub fn detached(session_id: SessionId) -> Self {
        Self {
            world_hub: None,
            session_id,
            turn_id: new_turn_id(),
        }
    }

    /// Session this sink publishes for.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Unique ID of the turn this sink belongs to.
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// Publishes a chunk of user-visible assistant text.
    pub fn assistant_text(&self, text: &str) {
        self.output(SessionOutputChannel::Assistant, text);
    }

    /// Publishes a chunk of thinking/reasoning text.
    pub fn thinking(&self, text: &str) {
        self.output(SessionOutputChannel::Thinking, text);
    }

    /// Publishes a streamed token delta of assistant text.
    ///
    /// `continuation` is `false` for the first delta of a new message and `true` for the
    /// deltas that continue it (see [`bs_proto::WorldDelta::SessionOutputDelta`]).
    pub fn assistant_delta(&self, text: &str, continuation: bool) {
        self.output_chunk(SessionOutputChannel::Assistant, text, continuation);
    }

    /// Publishes a streamed token delta of thinking text (see [`Self::assistant_delta`]).
    pub fn thinking_delta(&self, text: &str, continuation: bool) {
        self.output_chunk(SessionOutputChannel::Thinking, text, continuation);
    }

    /// Adds tokens used by this turn to the session's live usage total.
    pub fn token_usage(&self, usage: TokenUsage) {
        if let Some(hub) = &self.world_hub {
            hub.add_session_token_usage(&self.session_id, usage);
        }
    }

    /// Records the harness that runs this turn (`cli:claude`, `api:<provider>/<model>`, ...),
    /// so the UI can show the agent's logo.
    pub fn harness(&self, harness: &str) {
        if let Some(hub) = &self.world_hub {
            hub.set_session_harness(&self.session_id, harness);
        }
    }

    fn output(&self, channel: SessionOutputChannel, text: &str) {
        self.output_chunk(channel, text, false);
    }

    fn output_chunk(&self, channel: SessionOutputChannel, text: &str, continuation: bool) {
        if text.is_empty() {
            return;
        }
        if let Some(hub) = &self.world_hub {
            hub.emit_session_output(
                &self.session_id,
                &self.turn_id,
                channel,
                text.to_owned(),
                continuation,
            );
        }
    }

    /// Marks the session as acting with `activity` (e.g. a tool started).
    pub fn tool_started(&self, activity: ActivityKind) {
        if let Some(hub) = &self.world_hub {
            hub.update_session_activity(&self.session_id, activity, Some(SessionState::Acting));
        }
    }

    /// Emits a live tool call start event and updates the session's active state/activity.
    pub fn tool_call_started(
        &self,
        call_id: &str,
        tool_name: &str,
        activity: ActivityKind,
        summary: &str,
        detail: Option<String>,
        effective_activity: ActivityKind,
    ) {
        if let Some(hub) = &self.world_hub {
            hub.emit_session_tool_started(
                &self.session_id,
                &self.turn_id,
                call_id,
                tool_name,
                activity,
                summary.to_owned(),
                detail,
            );
            hub.update_session_activity(
                &self.session_id,
                effective_activity,
                Some(SessionState::Acting),
            );
        }
    }

    /// Marks the session as thinking again after a tool finished.
    pub fn tool_finished(&self) {
        if let Some(hub) = &self.world_hub {
            hub.update_session_activity(
                &self.session_id,
                ActivityKind::Thinking,
                Some(SessionState::Thinking),
            );
        }
    }

    /// Emits a live tool call finish event and transitions the session either to the next still-running
    /// tool's activity (keeping `Acting`) or back to `Thinking` when no tool calls remain.
    pub fn tool_call_finished(
        &self,
        call_id: &str,
        tool_name: &str,
        is_error: bool,
        output: Option<String>,
        remaining_activity: Option<ActivityKind>,
    ) {
        if let Some(hub) = &self.world_hub {
            hub.emit_session_tool_finished(
                &self.session_id,
                &self.turn_id,
                call_id,
                tool_name,
                is_error,
                output,
            );
            match remaining_activity {
                Some(activity) => {
                    hub.update_session_activity(
                        &self.session_id,
                        activity,
                        Some(SessionState::Acting),
                    );
                }
                None => {
                    hub.update_session_activity(
                        &self.session_id,
                        ActivityKind::Thinking,
                        Some(SessionState::Thinking),
                    );
                }
            }
        }
    }

    /// Sets the session's activity without changing its state.
    pub fn activity(&self, activity: ActivityKind) {
        if let Some(hub) = &self.world_hub {
            hub.update_session_activity(&self.session_id, activity, None);
        }
    }

    /// Registers a spawned subagent and emits a `session -> subagent` flow edge.
    pub fn subagent_spawned(&self, subagent: WorldSubagent) {
        let Some(hub) = &self.world_hub else {
            return;
        };
        let from_id = subagent
            .parent_subagent_id
            .as_ref()
            .map(|p| p.as_str().to_owned())
            .unwrap_or_else(|| self.session_id.as_str().to_owned());
        let to_id = subagent.id.as_str().to_owned();
        let summary = subagent.role.clone();
        hub.upsert_subagent(subagent);
        hub.emit_flow(FlowEdge {
            id: format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase()),
            timestamp_ms: Utc::now().timestamp_millis().max(0) as u64,
            from_id,
            to_id,
            kind: FlowKind::SubagentSpawned,
            summary,
        });
    }

    /// Updates a live subagent (for example one that waits for its own subagents).
    pub fn subagent_updated(&self, subagent: WorldSubagent) {
        if let Some(hub) = &self.world_hub {
            hub.upsert_subagent(subagent);
        }
    }

    /// Removes a finished subagent from the live graph.
    pub fn subagent_finished(&self, subagent_id: &SubagentId, _status: SessionState) {
        if let Some(hub) = &self.world_hub {
            hub.remove_subagent(subagent_id);
        }
    }

    /// Emits [`bs_proto::WorldDelta::SessionTurnFinished`] (called by the scheduler).
    pub(crate) fn turn_finished(&self, final_state: SessionState, output_text: &str) {
        if let Some(hub) = &self.world_hub {
            hub.emit_session_turn_finished(
                &self.session_id,
                &self.turn_id,
                final_state,
                output_text.to_owned(),
            );
        }
    }
}

fn new_turn_id() -> String {
    format!("turn_{}", ulid::Ulid::new().to_string().to_lowercase())
}
