//! Hybrid Logical Clock (HLC) primitives for causal ordering across federated nodes.

use crate::ids::NodeId;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// Default maximum allowed forward clock drift when observing a remote HLC timestamp (60 seconds).
pub const MAX_CLOCK_DRIFT_MS: u64 = 60_000;

/// Causal Hybrid Logical Clock timestamp (`<wall_ms>:<logical>:<node_id>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HlcTimestamp {
    /// Physical wall-clock component in milliseconds since the Unix epoch.
    pub wall_ms: u64,
    /// Monotonic logical counter within the same millisecond.
    pub logical: u16,
    /// Originating node identifier used as a deterministic tie-breaker.
    pub node_id: NodeId,
}

impl Ord for HlcTimestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.wall_ms, self.logical, &self.node_id).cmp(&(
            other.wall_ms,
            other.logical,
            &other.node_id,
        ))
    }
}

impl PartialOrd for HlcTimestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for HlcTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:013}:{:04}:{}",
            self.wall_ms, self.logical, self.node_id
        )
    }
}

/// Error returned when parsing an [`HlcTimestamp`] from its canonical string encoding.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HlcParseError {
    /// The input did not contain three `:`-delimited components.
    #[error("invalid HLC timestamp format; expected `<wall_ms>:<logical>:<node_id>`")]
    InvalidFormat,
    /// The `wall_ms` component could not be parsed as an unsigned 64-bit integer.
    #[error("invalid HLC wall_ms component: {0}")]
    InvalidWallMs(#[from] std::num::ParseIntError),
    /// The `logical` component could not be parsed as an unsigned 16-bit integer.
    #[error("invalid HLC logical component: {0}")]
    InvalidLogical(std::num::ParseIntError),
    /// The `node_id` component was empty.
    #[error("HLC node_id component cannot be empty")]
    EmptyNodeId,
}

impl FromStr for HlcTimestamp {
    type Err = HlcParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut parts = s.splitn(3, ':');
        let wall_str = parts.next().ok_or(HlcParseError::InvalidFormat)?;
        let logical_str = parts.next().ok_or(HlcParseError::InvalidFormat)?;
        let node_str = parts.next().ok_or(HlcParseError::InvalidFormat)?;

        let wall_ms = wall_str.parse::<u64>()?;
        let logical = logical_str
            .parse::<u16>()
            .map_err(HlcParseError::InvalidLogical)?;
        let node_id = NodeId::from_str(node_str).map_err(|_| HlcParseError::EmptyNodeId)?;

        Ok(Self {
            wall_ms,
            logical,
            node_id,
        })
    }
}

/// Error returned when a remote HLC timestamp exceeds the maximum tolerated forward clock drift.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "remote HLC wall clock {remote_wall_ms}ms exceeds local wall clock {local_wall_ms}ms by {drift_ms}ms (max allowed: {max_drift_ms}ms)"
)]
pub struct ClockDriftError {
    /// Local physical wall clock at the time of observation.
    pub local_wall_ms: u64,
    /// Remote timestamp's wall-clock component.
    pub remote_wall_ms: u64,
    /// Forward drift `remote_wall_ms - local_wall_ms`.
    pub drift_ms: u64,
    /// Configured maximum allowed forward drift in milliseconds.
    pub max_drift_ms: u64,
}

/// Stateful Hybrid Logical Clock generator for a single local node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlcClock {
    node_id: NodeId,
    last_wall_ms: u64,
    logical: u16,
    max_drift_ms: u64,
}

impl HlcClock {
    /// Creates a new clock for `node_id` with the default 60,000 ms drift limit.
    pub fn new(node_id: NodeId) -> Self {
        Self {
            node_id,
            last_wall_ms: 0,
            logical: 0,
            max_drift_ms: MAX_CLOCK_DRIFT_MS,
        }
    }

    /// Creates a new clock with a custom maximum forward drift tolerance.
    pub fn with_max_drift_ms(node_id: NodeId, max_drift_ms: u64) -> Self {
        Self {
            node_id,
            last_wall_ms: 0,
            logical: 0,
            max_drift_ms,
        }
    }

    /// Returns the local node ID attached to timestamps emitted by this clock.
    pub fn node_id(&self) -> &NodeId {
        &self.node_id
    }

    /// Returns the highest wall-clock component observed so far.
    pub fn last_wall_ms(&self) -> u64 {
        self.last_wall_ms
    }

    /// Returns the current logical counter value.
    pub fn logical(&self) -> u16 {
        self.logical
    }

    /// Returns the clock's current state as a timestamp of this node.
    pub fn current(&self) -> HlcTimestamp {
        HlcTimestamp {
            wall_ms: self.last_wall_ms,
            logical: self.logical,
            node_id: self.node_id.clone(),
        }
    }

    /// Moves the clock forward to at least `floor` without a drift check, so the next
    /// [`Self::tick`] is greater than `floor`. Used to resume a clock from persisted state.
    pub fn advance_to(&mut self, floor: &HlcTimestamp) {
        if (floor.wall_ms, floor.logical) > (self.last_wall_ms, self.logical) {
            self.last_wall_ms = floor.wall_ms;
            self.logical = floor.logical;
        }
    }

    /// Advances the local HLC for a local event at physical time `now_ms`.
    pub fn tick(&mut self, now_ms: u64) -> HlcTimestamp {
        if now_ms > self.last_wall_ms {
            self.last_wall_ms = now_ms;
            self.logical = 0;
        } else {
            self.advance_logical_or_wall();
        }

        HlcTimestamp {
            wall_ms: self.last_wall_ms,
            logical: self.logical,
            node_id: self.node_id.clone(),
        }
    }

    /// Updates the local HLC upon receiving a `remote` timestamp at physical time `now_ms`.
    ///
    /// Rejects timestamps whose `wall_ms` is more than `max_drift_ms` ahead of `now_ms`.
    pub fn observe(
        &mut self,
        now_ms: u64,
        remote: &HlcTimestamp,
    ) -> Result<HlcTimestamp, ClockDriftError> {
        if let Some(drift_ms) = remote.wall_ms.checked_sub(now_ms) {
            if drift_ms > self.max_drift_ms {
                return Err(ClockDriftError {
                    local_wall_ms: now_ms,
                    remote_wall_ms: remote.wall_ms,
                    drift_ms,
                    max_drift_ms: self.max_drift_ms,
                });
            }
        }

        let prev_wall = self.last_wall_ms;
        let new_wall = now_ms.max(prev_wall).max(remote.wall_ms);

        if new_wall == prev_wall && new_wall == remote.wall_ms {
            let base = self.logical.max(remote.logical);
            self.last_wall_ms = new_wall;
            self.set_next_logical_from(base);
        } else if new_wall == prev_wall {
            self.advance_logical_or_wall();
        } else if new_wall == remote.wall_ms {
            self.last_wall_ms = new_wall;
            self.set_next_logical_from(remote.logical);
        } else {
            self.last_wall_ms = new_wall;
            self.logical = 0;
        }

        Ok(HlcTimestamp {
            wall_ms: self.last_wall_ms,
            logical: self.logical,
            node_id: self.node_id.clone(),
        })
    }

    fn advance_logical_or_wall(&mut self) {
        if let Some(next) = self.logical.checked_add(1) {
            self.logical = next;
        } else {
            self.last_wall_ms = self.last_wall_ms.saturating_add(1);
            self.logical = 0;
        }
    }

    fn set_next_logical_from(&mut self, base: u16) {
        if let Some(next) = base.checked_add(1) {
            self.logical = next;
        } else {
            self.last_wall_ms = self.last_wall_ms.saturating_add(1);
            self.logical = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn canonical_display_and_parse_round_trip() -> Result<()> {
        let ts = HlcTimestamp {
            wall_ms: 1_764_470_000_123,
            logical: 1,
            node_id: NodeId::new("node_abc"),
        };
        assert_eq!(ts.to_string(), "1764470000123:0001:node_abc");
        let parsed: HlcTimestamp = ts.to_string().parse()?;
        assert_eq!(parsed, ts);

        // Also parses plain unpadded numbers and zero-padded smaller wall_ms.
        let small = HlcTimestamp {
            wall_ms: 42,
            logical: 7,
            node_id: NodeId::new("node_xyz"),
        };
        assert_eq!(small.to_string(), "0000000000042:0007:node_xyz");
        assert_eq!("42:7:node_xyz".parse::<HlcTimestamp>()?, small);

        assert!("bad".parse::<HlcTimestamp>().is_err());
        assert!("123:1:".parse::<HlcTimestamp>().is_err());
        assert!("abc:1:node_a".parse::<HlcTimestamp>().is_err());
        Ok(())
    }

    #[test]
    fn ordering_is_lexicographical_over_wall_logical_node() {
        let a = HlcTimestamp {
            wall_ms: 100,
            logical: 2,
            node_id: NodeId::new("node_a"),
        };
        let b = HlcTimestamp {
            wall_ms: 100,
            logical: 2,
            node_id: NodeId::new("node_b"),
        };
        let c = HlcTimestamp {
            wall_ms: 100,
            logical: 3,
            node_id: NodeId::new("node_a"),
        };
        let d = HlcTimestamp {
            wall_ms: 101,
            logical: 0,
            node_id: NodeId::new("node_a"),
        };

        assert!(a < b);
        assert!(b < c);
        assert!(c < d);
    }

    #[test]
    fn clock_remains_strictly_monotonic_across_backward_wall_skew() -> Result<()> {
        let mut clock = HlcClock::new(NodeId::new("node_local"));

        let t1 = clock.tick(1_000);
        assert_eq!(t1.wall_ms, 1_000);
        assert_eq!(t1.logical, 0);

        // Same millisecond increments logical counter.
        let t2 = clock.tick(1_000);
        assert_eq!(t2.wall_ms, 1_000);
        assert_eq!(t2.logical, 1);
        assert!(t2 > t1);

        // Physical clock jumps backward; HLC preserves wall_ms and increments logical.
        let t3 = clock.tick(900);
        assert_eq!(t3.wall_ms, 1_000);
        assert_eq!(t3.logical, 2);
        assert!(t3 > t2);

        // Observing a remote event slightly ahead adopts remote wall_ms + 1 logical.
        let remote = HlcTimestamp {
            wall_ms: 1_500,
            logical: 4,
            node_id: NodeId::new("node_remote"),
        };
        let t4 = clock.observe(1_100, &remote)?;
        assert_eq!(t4.wall_ms, 1_500);
        assert_eq!(t4.logical, 5);
        assert!(t4 > t3);
        assert!(t4 > remote);

        // Observing a remote event at the same wall_ms advances logical beyond max(local, remote).
        let remote_same = HlcTimestamp {
            wall_ms: 1_500,
            logical: 10,
            node_id: NodeId::new("node_remote"),
        };
        let t5 = clock.observe(1_200, &remote_same)?;
        assert_eq!(t5.wall_ms, 1_500);
        assert_eq!(t5.logical, 11);
        assert!(t5 > t4);
        assert!(t5 > remote_same);

        // Physical clock advancing past everything resets logical to 0.
        let t6 = clock.tick(2_000);
        assert_eq!(t6.wall_ms, 2_000);
        assert_eq!(t6.logical, 0);
        assert!(t6 > t5);
        Ok(())
    }

    #[test]
    fn advance_to_resumes_after_a_persisted_stamp() {
        let mut clock = HlcClock::new(NodeId::new("node_local"));
        let stored = HlcTimestamp {
            wall_ms: 5_000,
            logical: 3,
            node_id: NodeId::new("node_remote"),
        };
        clock.advance_to(&stored);
        // The physical clock is behind the stored stamp (for example after a restart).
        let next = clock.tick(1_000);
        assert!(next > stored);
        assert_eq!((next.wall_ms, next.logical), (5_000, 4));

        // A lower floor never moves the clock back.
        clock.advance_to(&HlcTimestamp {
            wall_ms: 10,
            logical: 0,
            node_id: NodeId::new("node_remote"),
        });
        assert_eq!(clock.current(), next);
    }

    #[test]
    fn observe_rejects_excessive_forward_drift_without_mutating_clock() -> Result<()> {
        let mut clock = HlcClock::new(NodeId::new("node_local"));
        let t1 = clock.tick(10_000);

        // Exactly at the 60_000 ms boundary succeeds.
        let at_limit = HlcTimestamp {
            wall_ms: 70_000,
            logical: 0,
            node_id: NodeId::new("node_remote"),
        };
        let t2 = clock.observe(10_000, &at_limit)?;
        assert_eq!(t2.wall_ms, 70_000);
        assert_eq!(t2.logical, 1);
        assert!(t2 > t1);

        // Exceeding 60_000 ms fails and leaves clock untouched.
        let too_far = HlcTimestamp {
            wall_ms: 130_001,
            logical: 0,
            node_id: NodeId::new("node_remote"),
        };
        let err = clock
            .observe(70_000, &too_far)
            .expect_err("drift > 60_000 ms must fail");
        assert_eq!(err.drift_ms, 60_001);
        assert_eq!(err.max_drift_ms, MAX_CLOCK_DRIFT_MS);
        assert_eq!(clock.last_wall_ms(), 70_000);
        assert_eq!(clock.logical(), 1);
        Ok(())
    }
}
