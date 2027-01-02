//! The node's one persisted Hybrid Logical Clock (review-3 F4).
//!
//! Group chat posts and federation sync share one [`NodeClock`]. On first use it resumes from
//! the highest of the stored `node_clock` row and every HLC in `group_messages`, so after a
//! restart (or a wall clock that moved back) new local stamps still sort after everything this
//! node has stored or handed to peers. Every remote HLC that sync ingests is observed here.

use crate::error::Result;
use bs_proto::{ClockDriftError, HlcClock, HlcTimestamp, NodeId};
use bs_storage::StorageDb;
use chrono::Utc;
use tokio::sync::{Mutex, MutexGuard};

#[derive(Debug)]
struct ClockState {
    clock: HlcClock,
    seeded: bool,
    persisted: Option<HlcTimestamp>,
}

/// One persisted HLC per node, shared by the group chat router and causal sync.
#[derive(Debug)]
pub struct NodeClock {
    node_id: NodeId,
    db: StorageDb,
    state: Mutex<ClockState>,
}

impl NodeClock {
    /// Creates the clock of `node_id`. It loads its persisted state on first use.
    pub fn new(node_id: NodeId, db: StorageDb) -> Self {
        let clock = HlcClock::new(node_id.clone());
        Self {
            node_id,
            db,
            state: Mutex::new(ClockState {
                clock,
                seeded: false,
                persisted: None,
            }),
        }
    }

    /// Returns the local node id stamped into every HLC this clock emits.
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    /// Locks the clock (loading persisted state on first use). Hold the guard while the stamped
    /// message is stored, so local messages reach the log in HLC order.
    pub async fn lock(&self) -> Result<NodeClockGuard<'_>> {
        let mut state = self.state.lock().await;
        if !state.seeded {
            let stored = self.db.group_chat().get_node_clock(&self.node_id).await?;
            let max_message = self.db.group_chat().max_group_message_hlc().await?;
            for floor in [stored.as_ref(), max_message.as_ref()]
                .into_iter()
                .flatten()
            {
                state.clock.advance_to(floor);
            }
            let now_ms = now_ms();
            if state.clock.last_wall_ms() > now_ms.saturating_add(bs_proto::MAX_CLOCK_DRIFT_MS) {
                tracing::warn!(
                    node_id = %self.node_id,
                    stored_wall_ms = state.clock.last_wall_ms(),
                    now_ms,
                    "stored HLC is far ahead of the wall clock; local stamps follow the stored HLC"
                );
            }
            state.persisted = stored;
            state.seeded = true;
        }
        Ok(NodeClockGuard { clock: self, state })
    }

    /// Stamps a local event at `now_ms` and persists the clock.
    pub async fn tick(&self, now_ms: u64) -> Result<HlcTimestamp> {
        let mut guard = self.lock().await?;
        let hlc = guard.tick(now_ms);
        guard.persist().await?;
        Ok(hlc)
    }

    /// Observes a remote HLC at `now_ms` and persists the clock. The inner result is the
    /// drift error when `remote` is too far ahead (the clock is then unchanged).
    pub async fn observe(
        &self,
        now_ms: u64,
        remote: &HlcTimestamp,
    ) -> Result<std::result::Result<HlcTimestamp, ClockDriftError>> {
        let mut guard = self.lock().await?;
        let res = guard.observe(now_ms, remote);
        guard.persist().await?;
        Ok(res)
    }

    /// Returns the clock's current state (after loading persisted state).
    pub async fn current(&self) -> Result<HlcTimestamp> {
        Ok(self.lock().await?.current())
    }
}

/// Exclusive access to a [`NodeClock`].
pub struct NodeClockGuard<'a> {
    clock: &'a NodeClock,
    state: MutexGuard<'a, ClockState>,
}

impl NodeClockGuard<'_> {
    /// Stamps a local event at `now_ms`.
    pub fn tick(&mut self, now_ms: u64) -> HlcTimestamp {
        self.state.clock.tick(now_ms)
    }

    /// Observes a remote HLC at `now_ms`, rejecting excessive forward drift.
    pub fn observe(
        &mut self,
        now_ms: u64,
        remote: &HlcTimestamp,
    ) -> std::result::Result<HlcTimestamp, ClockDriftError> {
        self.state.clock.observe(now_ms, remote)
    }

    /// Returns the clock's current state.
    pub fn current(&self) -> HlcTimestamp {
        self.state.clock.current()
    }

    /// Writes the clock state to `node_clock` if it moved since the last write.
    pub async fn persist(&mut self) -> Result<()> {
        let current = self.state.clock.current();
        if self.state.persisted.as_ref() == Some(&current) {
            return Ok(());
        }
        self.clock
            .db
            .group_chat()
            .save_node_clock(&self.clock.node_id, &current, Utc::now().timestamp_millis())
            .await?;
        self.state.persisted = Some(current);
        Ok(())
    }
}

/// Current wall clock in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_storage::GroupMessageRecord;
    use tempfile::TempDir;

    #[tokio::test]
    async fn clock_survives_restart_and_resumes_after_stored_messages() -> Result<()> {
        let dir = TempDir::new()?;
        let path = dir.path().join("state.db");
        let node = NodeId::new("node_local");

        let db = StorageDb::open_and_migrate(&path).await?;
        let clock = NodeClock::new(node.clone(), db.clone());
        // The wall clock was ahead when this stamp was made.
        let before_restart = clock.tick(9_000_000).await?;
        drop(clock);
        drop(db);

        // Restart with a wall clock that moved back: the persisted state wins.
        let db = StorageDb::open_and_migrate(&path).await?;
        let clock = NodeClock::new(node.clone(), db.clone());
        let after_restart = clock.tick(1_000).await?;
        assert!(
            after_restart > before_restart,
            "{after_restart} > {before_restart}"
        );

        // A stored message from a peer above the persisted state also raises the clock.
        let remote_hlc = HlcTimestamp {
            wall_ms: 9_500_000,
            logical: 7,
            node_id: NodeId::new("node_remote"),
        };
        db.group_chat()
            .insert_group_message_idempotent(&GroupMessageRecord {
                msg_id: "msg_remote".to_owned(),
                channel_id: "global:general".to_owned(),
                project_id: None,
                hlc: remote_hlc.clone(),
                origin_node_id: NodeId::new("node_remote"),
                sender_kind: "user".to_owned(),
                sender_id: "u".to_owned(),
                body: "hi".to_owned(),
                mentions: Vec::new(),
                reply_to_msg_id: None,
                created_at_ms: 1,
                source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
                source_meta: None,
                attachments: Vec::new(),
            })
            .await?;
        let clock = NodeClock::new(node, db.clone());
        let next = clock.tick(1_000).await?;
        assert!(next > remote_hlc, "{next} > {remote_hlc}");
        Ok(())
    }
}
