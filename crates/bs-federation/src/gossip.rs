//! Periodic anti-entropy gossip between paired nodes (`T8.4`, `T8.5`, `FR-U7`).
//!
//! Each round maps what LAN mDNS and Tailscale report onto the `paired_peers` registry, dials
//! the paired peer nodes it can reach over framed mTLS, and pulls every shared group chat
//! channel with [`CausalSyncEngine::pull_channel_from_peer`]. Unreachable peers back off
//! exponentially.
//!
//! Discovery only supplies addresses. A discovered node that is not in `paired_peers` is never
//! dialed, and each dial pins the expected peer's certificate, so a node that answers on a
//! discovered address with any other certificate fails the TLS handshake.

use crate::causal_sync::{CausalSyncEngine, SyncIngestResult};
use crate::discovery::{
    parse_tailscale_status_json, DiscoveryBoxFuture, LanDiscoveryBackend, MdnsServiceAnnouncement,
    TailscaleLocalApiTransport, TailscalePeer, FEDERATION_WIRE_VERSION,
};
use crate::error::{FederationError, Result};
use crate::identity::{DeviceIdentity, PeerRole};
use crate::pairing::PairedPeerRecord;
use crate::transport::{connect_mtls_tcp, PairedPeersRegistry};
use bs_core::CancellationToken;
use bs_proto::{NodeId, ProjectId};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// Where a dial endpoint came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointSource {
    /// LAN mDNS announcement whose `node_id` is a paired peer.
    Lan,
    /// Tailscale peer whose IP or MagicDNS name matches the paired peer's last endpoint.
    Tailscale,
    /// The endpoint stored in `paired_peers.last_endpoint`.
    LastEndpoint,
}

/// A paired peer node and the endpoints to try, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialCandidate {
    pub peer_id: NodeId,
    pub endpoints: Vec<(String, EndpointSource)>,
}

/// A group chat channel to pull from peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GossipChannel {
    pub channel_id: String,
    pub project_id: Option<ProjectId>,
}

/// Returns the channels to pull in a round (the daemon lists its Project channels).
pub type GossipChannelSource =
    Arc<dyn Fn() -> DiscoveryBoxFuture<'static, Vec<GossipChannel>> + Send + Sync>;

/// Timing for [`FederationGossip`].
#[derive(Debug, Clone)]
pub struct GossipConfig {
    /// Time between rounds.
    pub interval: Duration,
    /// Limit for each TCP connect, TLS handshake, `Hello`, and sync request.
    pub io_timeout: Duration,
    /// First retry delay after a failed pull; doubles per failure.
    pub base_backoff: Duration,
    /// Longest retry delay.
    pub max_backoff: Duration,
    /// Messages per sync request; a full page asks again.
    pub page_limit: usize,
}

impl Default for GossipConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
            io_timeout: Duration::from_secs(10),
            base_backoff: Duration::from_secs(15),
            max_backoff: Duration::from_secs(15 * 60),
            page_limit: 500,
        }
    }
}

/// Result of one pull from one peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerPullOutcome {
    pub peer_id: NodeId,
    pub endpoint: String,
    pub channels: Vec<SyncIngestResult>,
}

impl PeerPullOutcome {
    /// Messages newly stored from this peer.
    pub fn inserted_count(&self) -> usize {
        self.channels.iter().map(|c| c.inserted_count).sum()
    }
}

/// Summary of one gossip round.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GossipRoundReport {
    pub pulled: Vec<PeerPullOutcome>,
    pub failed: Vec<(NodeId, String)>,
    pub backing_off: Vec<NodeId>,
}

#[derive(Debug, Clone, Copy)]
struct PeerBackoff {
    failures: u32,
    next_attempt: Instant,
}

/// Maps discovery results onto paired peer nodes.
///
/// - Only `paired` records with role `PeerNode` (not admin clients) other than `local_node_id`.
/// - LAN: announcements whose `node_id` is that peer and whose `wire_version` matches.
/// - Tailscale: online tailnet peers whose IP, MagicDNS name, or host name equals the host of the
///   peer's `last_endpoint`; dialed on the LAN port if known, else the `last_endpoint` port.
/// - Finally the `last_endpoint` itself.
///
/// Endpoints are de-duplicated, keeping the first source. Peers without any endpoint are left
/// out. Output is sorted by `peer_id`.
pub fn select_dial_candidates(
    local_node_id: &NodeId,
    paired: &[PairedPeerRecord],
    lan: &[MdnsServiceAnnouncement],
    tailnet: &[TailscalePeer],
) -> Vec<DialCandidate> {
    let mut out = Vec::new();
    for rec in paired {
        if rec.role != PeerRole::PeerNode || &rec.peer_id == local_node_id {
            continue;
        }
        let mut endpoints: Vec<(String, EndpointSource)> = Vec::new();
        let mut push = |endpoint: String, source: EndpointSource| {
            if !endpoints.iter().any(|(e, _)| e == &endpoint) {
                endpoints.push((endpoint, source));
            }
        };

        let mut lan_port = None;
        for ann in lan
            .iter()
            .filter(|a| a.node_id == rec.peer_id && a.wire_version == FEDERATION_WIRE_VERSION)
        {
            lan_port.get_or_insert(ann.port);
            for addr in &ann.addresses {
                match addr.parse::<IpAddr>() {
                    Ok(ip) if is_dialable(&ip) => {
                        push(
                            SocketAddr::new(ip, ann.port).to_string(),
                            EndpointSource::Lan,
                        );
                    }
                    _ => {}
                }
            }
        }

        let last = rec.last_endpoint.as_deref().and_then(split_host_port);
        if let Some((host, last_port)) = &last {
            let port = lan_port.unwrap_or(*last_port);
            for peer in tailnet
                .iter()
                .filter(|p| p.online && tailscale_peer_matches(p, host))
            {
                for ip in &peer.tailscale_ips {
                    if let Ok(ip) = ip.parse::<IpAddr>() {
                        push(
                            SocketAddr::new(ip, port).to_string(),
                            EndpointSource::Tailscale,
                        );
                    }
                }
                if !peer.dns_name.is_empty() {
                    push(
                        format!("{}:{port}", peer.dns_name),
                        EndpointSource::Tailscale,
                    );
                }
            }
        }
        if let Some(endpoint) = &rec.last_endpoint {
            if last.is_some() {
                push(endpoint.clone(), EndpointSource::LastEndpoint);
            }
        }

        if !endpoints.is_empty() {
            out.push(DialCandidate {
                peer_id: rec.peer_id.clone(),
                endpoints,
            });
        }
    }
    out.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
    out
}

/// IPv6 link-local addresses need an interface scope to dial, so they are skipped.
fn is_dialable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !v4.is_unspecified(),
        IpAddr::V6(v6) => !v6.is_unspecified() && (v6.segments()[0] & 0xffc0) != 0xfe80,
    }
}

fn tailscale_peer_matches(peer: &TailscalePeer, host: &str) -> bool {
    let host = host.trim_end_matches('.');
    peer.tailscale_ips.iter().any(|ip| ip == host)
        || (!peer.dns_name.is_empty() && peer.dns_name.eq_ignore_ascii_case(host))
        || peer
            .host_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(host))
}

/// Splits `host:port` or `[v6]:port`.
fn split_host_port(endpoint: &str) -> Option<(String, u16)> {
    if let Ok(addr) = endpoint.parse::<SocketAddr>() {
        return Some((addr.ip().to_string(), addr.port()));
    }
    let (host, port) = endpoint.rsplit_once(':')?;
    let port = port.parse::<u16>().ok()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

/// Delay before the next attempt after `failures` consecutive failures.
pub fn backoff_delay(config: &GossipConfig, failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(16);
    config
        .base_backoff
        .saturating_mul(1u32 << exp)
        .min(config.max_backoff)
}

/// Periodic pull-based gossip with paired peer nodes.
pub struct FederationGossip {
    identity: DeviceIdentity,
    registry: Arc<PairedPeersRegistry>,
    sync: Arc<CausalSyncEngine>,
    lan: Option<Arc<dyn LanDiscoveryBackend>>,
    tailscale: Option<Arc<dyn TailscaleLocalApiTransport>>,
    channels: GossipChannelSource,
    config: GossipConfig,
    backoff: Mutex<HashMap<NodeId, PeerBackoff>>,
}

impl std::fmt::Debug for FederationGossip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FederationGossip")
            .field("node_id", self.identity.peer_id())
            .field("lan", &self.lan.is_some())
            .field("tailscale", &self.tailscale.is_some())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl FederationGossip {
    /// Creates a gossip driver for the node `identity`.
    pub fn new(
        identity: DeviceIdentity,
        registry: Arc<PairedPeersRegistry>,
        sync: Arc<CausalSyncEngine>,
        channels: GossipChannelSource,
        config: GossipConfig,
    ) -> Self {
        Self {
            identity,
            registry,
            sync,
            lan: None,
            tailscale: None,
            channels,
            config,
            backoff: Mutex::new(HashMap::new()),
        }
    }

    /// Adds LAN mDNS as a discovery source.
    pub fn with_lan(mut self, lan: Arc<dyn LanDiscoveryBackend>) -> Self {
        self.lan = Some(lan);
        self
    }

    /// Adds Tailscale LocalAPI as a discovery source.
    pub fn with_tailscale(mut self, tailscale: Arc<dyn TailscaleLocalApiTransport>) -> Self {
        self.tailscale = Some(tailscale);
        self
    }

    /// Returns the timing configuration.
    pub fn config(&self) -> &GossipConfig {
        &self.config
    }

    /// Queries the discovery sources and returns the paired peers that can be dialed.
    /// A failing source is logged and skipped.
    pub async fn discover(&self) -> Vec<DialCandidate> {
        let lan = match &self.lan {
            Some(lan) => lan.browse().await.unwrap_or_else(|err| {
                debug!(error = %err, "LAN mDNS browse failed");
                Vec::new()
            }),
            None => Vec::new(),
        };
        let tailnet = match &self.tailscale {
            Some(ts) => match ts.fetch_status_json().await {
                Ok(json) => parse_tailscale_status_json(&json).unwrap_or_else(|err| {
                    debug!(error = %err, "Tailscale status unreadable");
                    Vec::new()
                }),
                Err(err) => {
                    debug!(error = %err, "Tailscale LocalAPI unavailable");
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        select_dial_candidates(
            self.identity.peer_id(),
            &self.registry.list_cached(),
            &lan,
            &tailnet,
        )
    }

    /// Runs one round: pulls from every discovered peer that is not backing off.
    pub async fn run_round(&self) -> GossipRoundReport {
        let mut report = GossipRoundReport::default();
        let candidates = self.discover().await;
        if candidates.is_empty() {
            return report;
        }
        let channels = (self.channels)().await;
        let now = Instant::now();
        for candidate in candidates {
            if self.backing_off(&candidate.peer_id, now) {
                report.backing_off.push(candidate.peer_id);
                continue;
            }
            match self.pull_from_candidate(&candidate, &channels).await {
                Ok(outcome) => {
                    self.record_success(&candidate.peer_id);
                    if outcome.inserted_count() > 0 {
                        info!(
                            peer_id = %outcome.peer_id,
                            endpoint = %outcome.endpoint,
                            inserted = outcome.inserted_count(),
                            "pulled group chat messages from peer"
                        );
                    }
                    report.pulled.push(outcome);
                }
                Err(err) => {
                    let delay = self.record_failure(&candidate.peer_id, Instant::now());
                    debug!(peer_id = %candidate.peer_id, error = %err, retry_in = ?delay, "gossip pull failed");
                    report.failed.push((candidate.peer_id, err.to_string()));
                }
            }
        }
        report
    }

    /// Runs rounds every `config.interval` until `shutdown` is cancelled.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let mut ticker = tokio::time::interval(self.config.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    let report = self.run_round().await;
                    if !report.failed.is_empty() {
                        debug!(failed = report.failed.len(), "gossip round had failures");
                    }
                }
            }
        }
    }

    /// Dials `candidate` (endpoints in order) and pulls every channel in `channels`.
    pub async fn pull_from_candidate(
        &self,
        candidate: &DialCandidate,
        channels: &[GossipChannel],
    ) -> Result<PeerPullOutcome> {
        let mut last_err = None;
        for (endpoint, source) in &candidate.endpoints {
            match self
                .pull_from_endpoint(&candidate.peer_id, endpoint, channels)
                .await
            {
                Ok(outcome) => {
                    if *source != EndpointSource::LastEndpoint {
                        self.remember_endpoint(&candidate.peer_id, endpoint).await;
                    }
                    return Ok(outcome);
                }
                Err(err) => {
                    debug!(peer_id = %candidate.peer_id, endpoint = %endpoint, error = %err, "endpoint failed");
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            FederationError::Discovery(format!("no endpoint for {}", candidate.peer_id))
        }))
    }

    async fn pull_from_endpoint(
        &self,
        peer_id: &NodeId,
        endpoint: &str,
        channels: &[GossipChannel],
    ) -> Result<PeerPullOutcome> {
        let io = self.config.io_timeout;
        let mut conn = timed(
            io,
            connect_mtls_tcp(
                endpoint,
                &self.identity,
                Arc::clone(&self.registry),
                Some(peer_id),
            ),
        )
        .await?;
        timed(
            io,
            conn.negotiate_hello(self.identity.peer_id(), self.identity.role()),
        )
        .await?;

        let limit = self.config.page_limit.max(1);
        let mut results = Vec::new();
        for channel in channels {
            // A full page means more may wait. Each request carries this node's per-origin
            // frontier, so it moves forward with every stored message; a full page that stored
            // nothing would only repeat itself.
            for _ in 0..64 {
                let res = timed(
                    io,
                    self.sync.pull_channel_from_peer(
                        &mut conn,
                        &channel.channel_id,
                        channel.project_id.clone(),
                        Some(limit),
                    ),
                )
                .await?;
                let more = res.received_count >= limit && res.inserted_count + res.held_count > 0;
                results.push(res);
                if !more {
                    break;
                }
            }
        }
        let _ = conn.shutdown().await;
        Ok(PeerPullOutcome {
            peer_id: peer_id.clone(),
            endpoint: endpoint.to_owned(),
            channels: results,
        })
    }

    /// Stores a discovered endpoint that worked as the peer's `last_endpoint`.
    async fn remember_endpoint(&self, peer_id: &NodeId, endpoint: &str) {
        let Some(mut record) = self.registry.lookup_by_peer_id(peer_id) else {
            return;
        };
        if record.last_endpoint.as_deref() == Some(endpoint) {
            return;
        }
        record.last_endpoint = Some(endpoint.to_owned());
        if let Err(err) = self.registry.upsert_and_cache(&record).await {
            warn!(peer_id = %peer_id, error = %err, "cannot store discovered peer endpoint");
        }
    }

    fn backing_off(&self, peer_id: &NodeId, now: Instant) -> bool {
        self.backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(peer_id)
            .is_some_and(|b| now < b.next_attempt)
    }

    fn record_success(&self, peer_id: &NodeId) {
        self.backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(peer_id);
    }

    fn record_failure(&self, peer_id: &NodeId, now: Instant) -> Duration {
        let mut guard = self
            .backoff
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(peer_id.clone()).or_insert(PeerBackoff {
            failures: 0,
            next_attempt: now,
        });
        entry.failures = entry.failures.saturating_add(1);
        let delay = backoff_delay(&self.config, entry.failures);
        entry.next_attempt = now + delay;
        delay
    }
}

async fn timed<T>(limit: Duration, fut: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, fut).await.map_err(|_| {
        FederationError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "federation peer timed out",
        ))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paired(id: &str, role: PeerRole, last: Option<&str>) -> PairedPeerRecord {
        PairedPeerRecord {
            peer_id: NodeId::new(id),
            role,
            ed25519_pubkey_hex: "00".repeat(32),
            cert_sha256_hex: format!("{:0>64}", id.len()),
            last_endpoint: last.map(str::to_owned),
            paired_at_ms: 1,
        }
    }

    fn ts_peer(ip: &str, dns: &str, online: bool) -> TailscalePeer {
        TailscalePeer {
            peer_key: format!("nodekey:{ip}"),
            dns_name: dns.to_owned(),
            tailscale_ips: vec![ip.to_owned()],
            online,
            host_name: dns.split('.').next().map(str::to_owned),
        }
    }

    #[test]
    fn discovery_never_yields_unpaired_admin_or_self_nodes() {
        let local = NodeId::new("node_local");
        let records = vec![
            paired("node_b", PeerRole::PeerNode, None),
            paired("client_phone", PeerRole::AdminClient, Some("10.0.0.9:9443")),
            paired("node_local", PeerRole::PeerNode, Some("127.0.0.1:9443")),
        ];
        let lan = vec![
            MdnsServiceAnnouncement::new(NodeId::new("node_b"), 9443, vec!["192.168.1.20".into()]),
            // Not paired: must never become a dial target.
            MdnsServiceAnnouncement::new(
                NodeId::new("node_stranger"),
                9443,
                vec!["192.168.1.66".into()],
            ),
            // Paired admin client announcing itself: admin clients are not gossip peers.
            MdnsServiceAnnouncement::new(
                NodeId::new("client_phone"),
                9443,
                vec!["192.168.1.70".into()],
            ),
        ];
        let candidates = select_dial_candidates(&local, &records, &lan, &[]);
        assert_eq!(
            candidates,
            vec![DialCandidate {
                peer_id: NodeId::new("node_b"),
                endpoints: vec![("192.168.1.20:9443".to_owned(), EndpointSource::Lan)],
            }]
        );
    }

    #[test]
    fn lan_announcement_with_other_wire_version_is_ignored() {
        let mut ann =
            MdnsServiceAnnouncement::new(NodeId::new("node_b"), 9443, vec!["10.1.1.1".into()]);
        ann.wire_version = FEDERATION_WIRE_VERSION + 1;
        let records = vec![paired("node_b", PeerRole::PeerNode, None)];
        assert!(select_dial_candidates(&NodeId::new("node_a"), &records, &[ann], &[]).is_empty());
    }

    #[test]
    fn tailscale_and_last_endpoint_follow_lan_in_order() {
        let records = vec![paired(
            "node_gpu",
            PeerRole::PeerNode,
            Some("linux-gpu-01.tailnet-abc.ts.net:9443"),
        )];
        let lan = vec![MdnsServiceAnnouncement::new(
            NodeId::new("node_gpu"),
            9555,
            vec!["192.168.1.40".into(), "fe80::1".into()],
        )];
        let tailnet = vec![
            ts_peer("100.64.0.42", "linux-gpu-01.tailnet-abc.ts.net", true),
            ts_peer("100.64.0.99", "other-box.tailnet-abc.ts.net", true),
            ts_peer("100.64.0.42", "linux-gpu-01.tailnet-abc.ts.net", false),
        ];
        let candidates = select_dial_candidates(&NodeId::new("node_a"), &records, &lan, &tailnet);
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].endpoints,
            vec![
                ("192.168.1.40:9555".to_owned(), EndpointSource::Lan),
                ("100.64.0.42:9555".to_owned(), EndpointSource::Tailscale),
                (
                    "linux-gpu-01.tailnet-abc.ts.net:9555".to_owned(),
                    EndpointSource::Tailscale
                ),
                (
                    "linux-gpu-01.tailnet-abc.ts.net:9443".to_owned(),
                    EndpointSource::LastEndpoint
                ),
            ]
        );
    }

    #[test]
    fn tailscale_matches_last_endpoint_ip_and_uses_its_port() {
        let records = vec![paired(
            "node_gpu",
            PeerRole::PeerNode,
            Some("100.64.0.42:9443"),
        )];
        let tailnet = vec![ts_peer("100.64.0.42", "gpu.tailnet-abc.ts.net", true)];
        let candidates = select_dial_candidates(&NodeId::new("node_a"), &records, &[], &tailnet);
        assert_eq!(
            candidates[0].endpoints,
            vec![
                ("100.64.0.42:9443".to_owned(), EndpointSource::Tailscale),
                (
                    "gpu.tailnet-abc.ts.net:9443".to_owned(),
                    EndpointSource::Tailscale
                ),
            ]
        );
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let config = GossipConfig {
            base_backoff: Duration::from_secs(10),
            max_backoff: Duration::from_secs(60),
            ..GossipConfig::default()
        };
        assert_eq!(backoff_delay(&config, 1), Duration::from_secs(10));
        assert_eq!(backoff_delay(&config, 2), Duration::from_secs(20));
        assert_eq!(backoff_delay(&config, 3), Duration::from_secs(40));
        assert_eq!(backoff_delay(&config, 4), Duration::from_secs(60));
        assert_eq!(backoff_delay(&config, 40), Duration::from_secs(60));
    }
}
