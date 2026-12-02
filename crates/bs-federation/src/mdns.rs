//! Real LAN mDNS backend for `_botswarm._tcp.local.` built on the `mdns-sd` crate (`T8.4`).
//!
//! The advertisement carries only the opaque `NodeId` and `wire_version` in TXT, plus the
//! federation listener port and addresses. Browsing reports every Bot Swarm node on the LAN;
//! it never pairs or trusts anyone. Callers decide what to dial, and the mTLS handshake still
//! rejects any certificate that is not pinned in `paired_peers`.

use crate::discovery::{
    DiscoveryBoxFuture, LanDiscoveryBackend, MdnsServiceAnnouncement, MDNS_SERVICE_TYPE,
};
use crate::error::{FederationError, Result};
use bs_proto::NodeId;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

/// Standard mDNS UDP port.
pub const MDNS_UDP_PORT: u16 = mdns_sd::MDNS_PORT;

type DiscoveredMap = Arc<Mutex<BTreeMap<String, MdnsServiceAnnouncement>>>;

/// [`LanDiscoveryBackend`] that advertises and browses `_botswarm._tcp.local.` with `mdns-sd`.
///
/// The `mdns-sd` daemon runs on its own thread; a second thread follows browse events and keeps
/// the set of currently resolved announcements. Dropping the backend shuts both down.
pub struct MdnsSdLanDiscoveryBackend {
    daemon: ServiceDaemon,
    discovered: DiscoveredMap,
    registered: Mutex<BTreeMap<NodeId, String>>,
}

impl std::fmt::Debug for MdnsSdLanDiscoveryBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MdnsSdLanDiscoveryBackend")
            .finish_non_exhaustive()
    }
}

impl MdnsSdLanDiscoveryBackend {
    /// Starts an mDNS daemon on the standard port 5353 and begins browsing.
    pub fn new() -> Result<Self> {
        Self::with_udp_port(MDNS_UDP_PORT)
    }

    /// Starts an mDNS daemon on a custom UDP port (tests use one so they do not mix with the
    /// host's real Bonjour/Avahi traffic). Advertiser and browser must use the same port.
    pub fn with_udp_port(udp_port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new_with_port(udp_port)
            .map_err(|err| FederationError::Discovery(format!("mDNS daemon start: {err}")))?;
        let receiver = daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|err| FederationError::Discovery(format!("mDNS browse start: {err}")))?;
        let discovered: DiscoveredMap = Arc::new(Mutex::new(BTreeMap::new()));
        let sink = Arc::clone(&discovered);
        std::thread::Builder::new()
            .name("bs-mdns-browse".to_owned())
            .spawn(move || {
                // Ends when the daemon shuts down and drops the sender.
                while let Ok(event) = receiver.recv() {
                    apply_browse_event(&sink, event);
                }
            })
            .map_err(|err| FederationError::Discovery(format!("mDNS browse thread: {err}")))?;
        Ok(Self {
            daemon,
            discovered,
            registered: Mutex::new(BTreeMap::new()),
        })
    }
}

impl Drop for MdnsSdLanDiscoveryBackend {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

impl LanDiscoveryBackend for MdnsSdLanDiscoveryBackend {
    fn announce(
        &self,
        announcement: MdnsServiceAnnouncement,
    ) -> DiscoveryBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let info = service_info_for(&announcement)?;
            let fullname = info.get_fullname().to_owned();
            self.daemon
                .register(info)
                .map_err(|err| FederationError::Discovery(format!("mDNS register: {err}")))?;
            self.registered
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(announcement.node_id, fullname);
            Ok(())
        })
    }

    fn withdraw(&self, node_id: &NodeId) -> DiscoveryBoxFuture<'_, Result<()>> {
        let id = node_id.clone();
        Box::pin(async move {
            let fullname = self
                .registered
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            if let Some(fullname) = fullname {
                self.daemon
                    .unregister(&fullname)
                    .map_err(|err| FederationError::Discovery(format!("mDNS unregister: {err}")))?;
            }
            Ok(())
        })
    }

    fn browse(&self) -> DiscoveryBoxFuture<'_, Result<Vec<MdnsServiceAnnouncement>>> {
        Box::pin(async move {
            let guard = self
                .discovered
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(guard.values().cloned().collect())
        })
    }
}

/// Builds the `mdns-sd` registration for `announcement`: instance name = `NodeId`, TXT =
/// `node_id` + `wire_version` only. With no explicit addresses the daemon advertises every
/// address of the host and follows address changes.
pub fn service_info_for(announcement: &MdnsServiceAnnouncement) -> Result<ServiceInfo> {
    if announcement.service_type != MDNS_SERVICE_TYPE {
        return Err(FederationError::Discovery(format!(
            "invalid mDNS service type `{}`",
            announcement.service_type
        )));
    }
    let node = announcement.node_id.as_str();
    let host_name = format!("{}.local.", node.replace('_', "-"));
    let addresses = announcement.addresses.join(",");
    let txt = announcement.txt_records();
    let info = ServiceInfo::new(
        MDNS_SERVICE_TYPE,
        node,
        &host_name,
        addresses.as_str(),
        announcement.port,
        &txt[..],
    )
    .map_err(|err| FederationError::Discovery(format!("mDNS service info: {err}")))?;
    Ok(if announcement.addresses.is_empty() {
        info.enable_addr_auto()
    } else {
        info
    })
}

/// Parses a resolved `_botswarm._tcp.local.` service into an announcement.
///
/// Rejects other service types and TXT without `node_id` / `wire_version`. Drops addresses a
/// peer cannot dial without an interface scope (IPv6 link-local) and unspecified ones; the
/// rest are sorted so the result is deterministic.
pub fn announcement_from_resolved_parts(
    service_type: &str,
    port: u16,
    addresses: impl IntoIterator<Item = IpAddr>,
    txt: &[(String, String)],
) -> Result<MdnsServiceAnnouncement> {
    if service_type != MDNS_SERVICE_TYPE {
        return Err(FederationError::Discovery(format!(
            "unexpected mDNS service type `{service_type}`"
        )));
    }
    let mut addrs: Vec<IpAddr> = addresses
        .into_iter()
        .filter(|ip| !ip.is_unspecified() && !is_ipv6_link_local(ip))
        .collect();
    addrs.sort();
    addrs.dedup();
    MdnsServiceAnnouncement::from_txt_records(
        port,
        addrs.iter().map(IpAddr::to_string).collect(),
        txt,
    )
}

fn is_ipv6_link_local(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
        IpAddr::V4(_) => false,
    }
}

fn apply_browse_event(sink: &DiscoveredMap, event: ServiceEvent) {
    match event {
        ServiceEvent::ServiceResolved(resolved) => {
            let txt: Vec<(String, String)> = resolved
                .txt_properties
                .iter()
                .map(|p| (p.key().to_owned(), p.val_str().to_owned()))
                .collect();
            let parsed = announcement_from_resolved_parts(
                &resolved.ty_domain,
                resolved.port,
                resolved.addresses.iter().map(|ip| ip.to_ip_addr()),
                &txt,
            );
            match parsed {
                Ok(announcement) => {
                    sink.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(resolved.fullname.clone(), announcement);
                }
                Err(err) => {
                    tracing::debug!(service = %resolved.fullname, error = %err, "ignored mDNS service");
                }
            }
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            sink.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&fullname);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::FEDERATION_WIRE_VERSION;
    use anyhow::Result;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::time::Duration;

    fn txt(node: &str, wire: &str) -> Vec<(String, String)> {
        vec![
            ("node_id".to_owned(), node.to_owned()),
            ("wire_version".to_owned(), wire.to_owned()),
        ]
    }

    #[test]
    fn resolved_service_parsing_keeps_dialable_addresses_and_rejects_bad_records() -> Result<()> {
        let ann = announcement_from_resolved_parts(
            MDNS_SERVICE_TYPE,
            9443,
            vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 40)),
                IpAddr::V6("fe80::1".parse::<Ipv6Addr>()?),
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7)),
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 40)),
            ],
            &txt("node_gpu_01", "1"),
        )?;
        assert_eq!(ann.node_id, NodeId::new("node_gpu_01"));
        assert_eq!(ann.wire_version, FEDERATION_WIRE_VERSION);
        assert_eq!(ann.port, 9443);
        assert_eq!(ann.addresses, vec!["10.0.0.7", "192.168.1.40"]);

        assert!(announcement_from_resolved_parts(
            "_http._tcp.local.",
            80,
            vec![],
            &txt("node_x", "1")
        )
        .is_err());
        assert!(announcement_from_resolved_parts(
            MDNS_SERVICE_TYPE,
            9443,
            vec![],
            &[("node_id".to_owned(), "node_x".to_owned())]
        )
        .is_err());
        assert!(announcement_from_resolved_parts(
            MDNS_SERVICE_TYPE,
            9443,
            vec![],
            &txt("node_x", "one")
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn registration_exposes_only_node_id_and_wire_version() -> Result<()> {
        let ann = MdnsServiceAnnouncement::new(NodeId::new("node_gpu_01"), 9443, vec![]);
        let info = service_info_for(&ann)?;
        assert_eq!(info.get_fullname(), "node_gpu_01._botswarm._tcp.local.");
        assert_eq!(info.get_port(), 9443);
        assert!(info.is_addr_auto());
        assert_eq!(info.get_property_val_str("node_id"), Some("node_gpu_01"));
        assert_eq!(info.get_property_val_str("wire_version"), Some("1"));
        Ok(())
    }

    /// Advertise on one daemon and find it from another over real multicast on a private UDP
    /// port. Needs working IPv4 multicast on the host, which sandboxes and some CI runners
    /// block, so it does not run by default.
    #[tokio::test]
    #[ignore = "needs host multicast; run with `cargo test -p bs-federation --features mdns -- --ignored mdns_round_trip`"]
    async fn mdns_round_trip_advertise_and_browse() -> Result<()> {
        let udp_port = 25_353;
        let advertiser = MdnsSdLanDiscoveryBackend::with_udp_port(udp_port)?;
        let browser = MdnsSdLanDiscoveryBackend::with_udp_port(udp_port)?;
        let node = NodeId::new("node_mdns_roundtrip");
        advertiser
            .announce(MdnsServiceAnnouncement::new(
                node.clone(),
                9443,
                vec!["127.0.0.1".to_owned()],
            ))
            .await?;

        let mut found = None;
        for _ in 0..100 {
            if let Some(ann) = browser
                .browse()
                .await?
                .into_iter()
                .find(|a| a.node_id == node)
            {
                found = Some(ann);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let ann = found.ok_or_else(|| anyhow::anyhow!("browser never resolved the service"))?;
        assert_eq!(ann.port, 9443);
        assert_eq!(ann.wire_version, FEDERATION_WIRE_VERSION);
        assert!(ann.addresses.contains(&"127.0.0.1".to_owned()));

        advertiser.withdraw(&node).await?;
        for _ in 0..50 {
            if !browser.browse().await?.iter().any(|a| a.node_id == node) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::bail!("withdrawn service still listed")
    }
}
