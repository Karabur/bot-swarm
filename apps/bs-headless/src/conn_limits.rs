//! Admission limits for the federation listener (`review-3 F16`).
//!
//! Every TLS handshake, pairing HMAC check and Ed25519 verification costs CPU, and every accepted
//! connection holds a task and buffers. Without a cap, anyone who can reach the port can make
//! the node do that work without bound. These limits apply before any TLS work starts:
//!
//! - a global cap on open federation connections,
//! - a cap on open connections per source IP,
//! - a cap on new connections per source IP in a sliding window.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Most federation connections open at once (handshaking or serving RPC).
pub const MAX_FEDERATION_CONNECTIONS: usize = 256;
/// Most federation connections open at once from one IP address.
pub const MAX_CONNECTIONS_PER_IP: usize = 16;
/// Most new federation connections from one IP address per [`NEW_CONNECTION_WINDOW`].
pub const MAX_NEW_CONNECTIONS_PER_IP: u32 = 60;
/// Window for [`MAX_NEW_CONNECTIONS_PER_IP`].
pub const NEW_CONNECTION_WINDOW: Duration = Duration::from_secs(60);
/// Idle per-IP entries are pruned once the table holds more entries than this.
const PRUNE_THRESHOLD: usize = 1024;

/// Why a connection was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionRefused {
    /// [`MAX_FEDERATION_CONNECTIONS`] connections are already open.
    NodeAtCapacity,
    /// The source IP already has [`MAX_CONNECTIONS_PER_IP`] connections open.
    TooManyOpenFromIp,
    /// The source IP opened [`MAX_NEW_CONNECTIONS_PER_IP`] connections in the current window.
    TooManyNewFromIp,
}

impl std::fmt::Display for AdmissionRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NodeAtCapacity => "federation connection cap reached",
            Self::TooManyOpenFromIp => "too many open connections from this address",
            Self::TooManyNewFromIp => "too many new connections from this address",
        })
    }
}

#[derive(Debug)]
struct IpState {
    window_start: Instant,
    new_in_window: u32,
    open: usize,
}

/// Admission control for the federation listener. Cheap to share behind an [`Arc`].
#[derive(Debug)]
pub struct ConnectionLimits {
    global: Arc<Semaphore>,
    per_ip: Mutex<HashMap<IpAddr, IpState>>,
    max_per_ip: usize,
    max_new_per_ip: u32,
    window: Duration,
}

impl Default for ConnectionLimits {
    fn default() -> Self {
        Self::new(
            MAX_FEDERATION_CONNECTIONS,
            MAX_CONNECTIONS_PER_IP,
            MAX_NEW_CONNECTIONS_PER_IP,
            NEW_CONNECTION_WINDOW,
        )
    }
}

impl ConnectionLimits {
    /// Creates limits with explicit values (tests use small ones).
    pub fn new(max_total: usize, max_per_ip: usize, max_new_per_ip: u32, window: Duration) -> Self {
        Self {
            global: Arc::new(Semaphore::new(max_total)),
            per_ip: Mutex::new(HashMap::new()),
            max_per_ip,
            max_new_per_ip,
            window,
        }
    }

    /// Admits a new connection from `ip`, or says why not. The returned permit holds the
    /// connection's slots until it is dropped.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Result<ConnectionPermit, AdmissionRefused> {
        self.admit_at(ip, Instant::now())
    }

    fn admit_at(
        self: &Arc<Self>,
        ip: IpAddr,
        now: Instant,
    ) -> Result<ConnectionPermit, AdmissionRefused> {
        let mut table = self
            .per_ip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if table.len() > PRUNE_THRESHOLD {
            let window = self.window;
            table.retain(|_, st| st.open > 0 || now.duration_since(st.window_start) < window);
        }
        let state = table.entry(ip).or_insert(IpState {
            window_start: now,
            new_in_window: 0,
            open: 0,
        });
        if now.duration_since(state.window_start) >= self.window {
            state.window_start = now;
            state.new_in_window = 0;
        }
        if state.new_in_window >= self.max_new_per_ip {
            return Err(AdmissionRefused::TooManyNewFromIp);
        }
        // Count the attempt even if a cap below refuses it, so a flood stays throttled.
        state.new_in_window += 1;
        if state.open >= self.max_per_ip {
            return Err(AdmissionRefused::TooManyOpenFromIp);
        }
        let global = Arc::clone(&self.global)
            .try_acquire_owned()
            .map_err(|_| AdmissionRefused::NodeAtCapacity)?;
        state.open += 1;
        Ok(ConnectionPermit {
            limits: Arc::clone(self),
            ip,
            _global: global,
        })
    }

    fn release(&self, ip: IpAddr) {
        let mut table = self
            .per_ip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = table.get_mut(&ip) {
            state.open = state.open.saturating_sub(1);
        }
    }
}

/// Slots held by one admitted connection; released on drop.
#[derive(Debug)]
pub struct ConnectionPermit {
    limits: Arc<ConnectionLimits>,
    ip: IpAddr,
    _global: OwnedSemaphorePermit,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.limits.release(self.ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))
    }

    #[test]
    fn caps_open_connections_per_ip_and_in_total() {
        let limits = Arc::new(ConnectionLimits::new(3, 2, 100, Duration::from_secs(60)));
        let now = Instant::now();
        let a1 = limits.admit_at(ip(1), now).expect("first");
        let _a2 = limits.admit_at(ip(1), now).expect("second");
        assert_eq!(
            limits.admit_at(ip(1), now).err(),
            Some(AdmissionRefused::TooManyOpenFromIp)
        );
        let _b1 = limits.admit_at(ip(2), now).expect("other ip");
        assert_eq!(
            limits.admit_at(ip(3), now).err(),
            Some(AdmissionRefused::NodeAtCapacity)
        );
        // Closing a connection frees its slots.
        drop(a1);
        let _a3 = limits.admit_at(ip(1), now).expect("slot freed");
    }

    #[test]
    fn throttles_new_connections_per_ip_per_window() {
        let window = Duration::from_secs(10);
        let limits = Arc::new(ConnectionLimits::new(100, 100, 3, window));
        let now = Instant::now();
        for _ in 0..3 {
            drop(limits.admit_at(ip(1), now).expect("within budget"));
        }
        assert_eq!(
            limits.admit_at(ip(1), now).err(),
            Some(AdmissionRefused::TooManyNewFromIp)
        );
        // Another address is not affected.
        assert!(limits.admit_at(ip(2), now).is_ok());
        // The budget comes back after the window.
        assert!(limits.admit_at(ip(1), now + window).is_ok());
    }

    #[test]
    fn idle_entries_are_pruned() {
        let window = Duration::from_secs(1);
        let limits = Arc::new(ConnectionLimits::new(10_000, 10, 10, window));
        let start = Instant::now();
        for i in 0..=PRUNE_THRESHOLD {
            let addr = IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i as u32));
            drop(limits.admit_at(addr, start).expect("admit"));
        }
        let later = start + window * 2;
        drop(limits.admit_at(ip(250), later).expect("admit"));
        let table = limits.per_ip.lock().expect("lock");
        assert!(
            table.len() <= 2,
            "stale entries pruned, got {}",
            table.len()
        );
    }
}
