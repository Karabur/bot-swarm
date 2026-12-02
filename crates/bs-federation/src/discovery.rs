//! LAN mDNS announcement contract (`_botswarm._tcp.local.`) and Tailscale LocalAPI
//! peer discovery (`/localapi/v0/status`) (`T8.4`, `FR-U7`, `NFR-S4`).

use crate::error::{FederationError, Result};
use bs_proto::NodeId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixStream;

/// Canonical mDNS service type advertised on the LAN.
pub const MDNS_SERVICE_TYPE: &str = "_botswarm._tcp.local.";

/// Current federation wire protocol version advertised in mDNS TXT records and `Hello`.
pub const FEDERATION_WIRE_VERSION: u16 = 1;

/// Default Tailscale daemon LocalAPI Unix socket path on Linux/macOS.
pub const DEFAULT_TAILSCALE_SOCKET_PATH: &str = "/var/run/tailscale/tailscaled.sock";

/// Boxed `Send` future alias used by async discovery traits without `async-trait`.
pub type DiscoveryBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Minimal, zero-leakage LAN mDNS announcement for `_botswarm._tcp.local.`.
///
/// Exposes **only** the opaque `NodeId`, `wire_version`, port, and reachable addresses —
/// zero bot names, project IDs, vault states, or user metadata prior to mTLS handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdnsServiceAnnouncement {
    pub service_type: String,
    pub node_id: NodeId,
    pub wire_version: u16,
    pub port: u16,
    #[serde(default)]
    pub addresses: Vec<String>,
}

impl MdnsServiceAnnouncement {
    /// Creates a new mDNS announcement with `service_type = "_botswarm._tcp.local."`
    /// and `wire_version = 1`.
    pub fn new(node_id: NodeId, port: u16, addresses: Vec<String>) -> Self {
        Self {
            service_type: MDNS_SERVICE_TYPE.to_owned(),
            node_id,
            wire_version: FEDERATION_WIRE_VERSION,
            port,
            addresses,
        }
    }

    /// Returns the opaque TXT key-value pairs emitted on the LAN (`node_id` and `wire_version` only).
    pub fn txt_records(&self) -> Vec<(String, String)> {
        vec![
            ("node_id".to_owned(), self.node_id.as_str().to_owned()),
            ("wire_version".to_owned(), self.wire_version.to_string()),
        ]
    }

    /// Reconstructs an [`MdnsServiceAnnouncement`] from mDNS TXT records.
    pub fn from_txt_records(
        port: u16,
        addresses: Vec<String>,
        txt: &[(String, String)],
    ) -> Result<Self> {
        let mut node_id: Option<NodeId> = None;
        let mut wire_version: Option<u16> = None;

        for (k, v) in txt {
            match k.as_str() {
                "node_id" => node_id = Some(NodeId::from_str(v)?),
                "wire_version" => {
                    let parsed = v.parse::<u16>().map_err(|_| {
                        FederationError::Discovery(format!("invalid mDNS wire_version `{v}`"))
                    })?;
                    wire_version = Some(parsed);
                }
                _ => {}
            }
        }

        let node_id = node_id
            .ok_or_else(|| FederationError::Discovery("mDNS TXT missing node_id".to_owned()))?;
        let wire_version = wire_version.ok_or_else(|| {
            FederationError::Discovery("mDNS TXT missing wire_version".to_owned())
        })?;

        Ok(Self {
            service_type: MDNS_SERVICE_TYPE.to_owned(),
            node_id,
            wire_version,
            port,
            addresses,
        })
    }
}

/// Pluggable LAN discovery backend (`_botswarm._tcp.local.`).
pub trait LanDiscoveryBackend: Send + Sync {
    /// Registers or refreshes the local node's mDNS announcement.
    fn announce(&self, announcement: MdnsServiceAnnouncement)
        -> DiscoveryBoxFuture<'_, Result<()>>;

    /// Withdraws a previously announced `node_id`.
    fn withdraw(&self, node_id: &NodeId) -> DiscoveryBoxFuture<'_, Result<()>>;

    /// Returns all currently discovered Bot Swarm announcements on the LAN.
    fn browse(&self) -> DiscoveryBoxFuture<'_, Result<Vec<MdnsServiceAnnouncement>>>;
}

/// Shared in-memory [`LanDiscoveryBackend`] for deterministic multi-node tests.
#[derive(Debug, Clone, Default)]
pub struct InMemoryLanDiscoveryBackend {
    entries: Arc<Mutex<BTreeMap<NodeId, MdnsServiceAnnouncement>>>,
}

impl InMemoryLanDiscoveryBackend {
    /// Creates an empty in-memory LAN discovery bus.
    pub fn new() -> Self {
        Self::default()
    }
}

impl LanDiscoveryBackend for InMemoryLanDiscoveryBackend {
    fn announce(
        &self,
        announcement: MdnsServiceAnnouncement,
    ) -> DiscoveryBoxFuture<'_, Result<()>> {
        let entries = Arc::clone(&self.entries);
        Box::pin(async move {
            if announcement.service_type != MDNS_SERVICE_TYPE {
                return Err(FederationError::Discovery(format!(
                    "invalid mDNS service type `{}`",
                    announcement.service_type
                )));
            }
            let mut guard = entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(announcement.node_id.clone(), announcement);
            Ok(())
        })
    }

    fn withdraw(&self, node_id: &NodeId) -> DiscoveryBoxFuture<'_, Result<()>> {
        let entries = Arc::clone(&self.entries);
        let id = node_id.clone();
        Box::pin(async move {
            let mut guard = entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&id);
            Ok(())
        })
    }

    fn browse(&self) -> DiscoveryBoxFuture<'_, Result<Vec<MdnsServiceAnnouncement>>> {
        let entries = Arc::clone(&self.entries);
        Box::pin(async move {
            let guard = entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(guard.values().cloned().collect())
        })
    }
}

/// Discovered peer entry parsed from Tailscale LocalAPI `/localapi/v0/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscalePeer {
    pub peer_key: String,
    pub dns_name: String,
    pub tailscale_ips: Vec<String>,
    pub online: bool,
    pub host_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TailscaleStatusPayload {
    #[serde(rename = "Peer", default)]
    peer: Option<BTreeMap<String, TailscaleRawPeer>>,
}

#[derive(Debug, Deserialize)]
struct TailscaleRawPeer {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<String>,
    #[serde(rename = "Online", default)]
    online: bool,
    #[serde(rename = "HostName", default)]
    host_name: Option<String>,
}

/// Parses Tailscale LocalAPI `/localapi/v0/status` JSON into normalized [`TailscalePeer`] records.
pub fn parse_tailscale_status_json(json_bytes: &[u8]) -> Result<Vec<TailscalePeer>> {
    let parsed: TailscaleStatusPayload = serde_json::from_slice(json_bytes)?;
    let mut peers = Vec::new();

    if let Some(peer_map) = parsed.peer {
        for (peer_key, raw) in peer_map {
            let dns_name = raw.dns_name.trim_end_matches('.').to_owned();
            peers.push(TailscalePeer {
                peer_key,
                dns_name,
                tailscale_ips: raw.tailscale_ips,
                online: raw.online,
                host_name: raw.host_name,
            });
        }
    }

    Ok(peers)
}

/// Pluggable transport fetching raw JSON bytes from Tailscale LocalAPI `/localapi/v0/status`.
pub trait TailscaleLocalApiTransport: Send + Sync {
    /// Executes `GET /localapi/v0/status` and returns the JSON response body.
    fn fetch_status_json(&self) -> DiscoveryBoxFuture<'_, Result<Vec<u8>>>;
}

/// Production Unix domain socket transport querying `tailscaled.sock` (`/localapi/v0/status`).
#[derive(Debug, Clone)]
pub struct UnixSocketTailscaleTransport {
    socket_path: PathBuf,
}

impl UnixSocketTailscaleTransport {
    /// Uses the default `/var/run/tailscale/tailscaled.sock` socket path.
    pub fn default_socket() -> Self {
        Self::new(DEFAULT_TAILSCALE_SOCKET_PATH)
    }

    /// Creates a transport targeting a custom Tailscale LocalAPI Unix socket path.
    pub fn new(socket_path: impl AsRef<Path>) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_path_buf(),
        }
    }

    /// Returns the configured Unix socket path.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

impl TailscaleLocalApiTransport for UnixSocketTailscaleTransport {
    fn fetch_status_json(&self) -> DiscoveryBoxFuture<'_, Result<Vec<u8>>> {
        let socket_path = self.socket_path.clone();
        Box::pin(async move {
            #[cfg(unix)]
            {
                let mut stream = UnixStream::connect(&socket_path).await.map_err(|err| {
                    FederationError::Discovery(format!(
                        "failed to connect to tailscaled socket {}: {err}",
                        socket_path.display()
                    ))
                })?;

                let req = "GET /localapi/v0/status HTTP/1.1\r\nHost: local-tailscaled.sock\r\nAccept: application/json\r\nConnection: close\r\n\r\n";
                stream.write_all(req.as_bytes()).await?;
                stream.flush().await?;

                let mut raw = Vec::new();
                stream.read_to_end(&mut raw).await?;
                extract_http_body(&raw)
            }
            #[cfg(not(unix))]
            {
                let _ = socket_path;
                Err(FederationError::Discovery(
                    "Tailscale Unix socket transport is only supported on Unix platforms"
                        .to_owned(),
                ))
            }
        })
    }
}

/// Deterministic in-memory mock [`TailscaleLocalApiTransport`] for unit tests.
#[derive(Debug, Clone)]
pub struct MockTailscaleTransport {
    status_json: Vec<u8>,
}

impl MockTailscaleTransport {
    /// Creates a mock transport returning the given `/localapi/v0/status` JSON payload.
    pub fn new(status_json: impl Into<Vec<u8>>) -> Self {
        Self {
            status_json: status_json.into(),
        }
    }
}

impl TailscaleLocalApiTransport for MockTailscaleTransport {
    fn fetch_status_json(&self) -> DiscoveryBoxFuture<'_, Result<Vec<u8>>> {
        let data = self.status_json.clone();
        Box::pin(async move { Ok(data) })
    }
}

/// Tailscale LocalAPI peer discovery client.
pub struct TailscalePeerDiscovery<T: TailscaleLocalApiTransport = UnixSocketTailscaleTransport> {
    transport: T,
}

impl TailscalePeerDiscovery<UnixSocketTailscaleTransport> {
    /// Creates a discovery client targeting `/var/run/tailscale/tailscaled.sock`.
    pub fn default_unix_socket() -> Self {
        Self::new(UnixSocketTailscaleTransport::default_socket())
    }
}

impl<T: TailscaleLocalApiTransport> TailscalePeerDiscovery<T> {
    /// Creates a [`TailscalePeerDiscovery`] backed by `transport`.
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// Queries `/localapi/v0/status` and returns all Tailscale peers in the tailnet.
    pub async fn discover_peers(&self) -> Result<Vec<TailscalePeer>> {
        let json_bytes = self.transport.fetch_status_json().await?;
        parse_tailscale_status_json(&json_bytes)
    }

    /// Queries `/localapi/v0/status` and returns only peers currently marked `Online == true`.
    pub async fn discover_online_peers(&self) -> Result<Vec<TailscalePeer>> {
        let peers = self.discover_peers().await?;
        Ok(peers.into_iter().filter(|p| p.online).collect())
    }
}

#[cfg(unix)]
fn extract_http_body(raw_response: &[u8]) -> Result<Vec<u8>> {
    let sep = b"\r\n\r\n";
    let Some(pos) = raw_response.windows(sep.len()).position(|w| w == sep) else {
        return Err(FederationError::Discovery(
            "malformed HTTP response from tailscaled LocalAPI".to_owned(),
        ));
    };

    let header_bytes = &raw_response[..pos];
    let header_str = String::from_utf8_lossy(header_bytes);
    let status_line = header_str.lines().next().unwrap_or_default();
    if !status_line.contains(" 200 ") {
        return Err(FederationError::Discovery(format!(
            "tailscaled LocalAPI returned non-200 status: {status_line}"
        )));
    }

    let body = &raw_response[pos + sep.len()..];
    let is_chunked = header_str.lines().any(|line| {
        line.to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
    });

    if is_chunked {
        decode_chunked_body(body)
    } else {
        Ok(body.to_vec())
    }
}

#[cfg(unix)]
fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err(FederationError::Discovery(
                "truncated chunked tailscaled LocalAPI body".to_owned(),
            ));
        };
        let size_line = std::str::from_utf8(&data[..crlf])
            .map_err(|_| FederationError::Discovery("invalid chunk header UTF-8".to_owned()))?;
        let hex_size = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_size, 16)
            .map_err(|_| FederationError::Discovery(format!("invalid chunk size `{hex_size}`")))?;
        data = &data[crlf + 2..];
        if chunk_len == 0 {
            break;
        }
        if data.len() < chunk_len + 2 {
            return Err(FederationError::Discovery(
                "incomplete chunk payload in tailscaled LocalAPI response".to_owned(),
            ));
        }
        out.extend_from_slice(&data[..chunk_len]);
        data = &data[chunk_len + 2..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[tokio::test]
    async fn mdns_announcement_exposes_only_opaque_node_id_and_wire_version() -> Result<()> {
        let backend = InMemoryLanDiscoveryBackend::new();
        let ann = MdnsServiceAnnouncement::new(
            NodeId::new("node_gpu_01"),
            9443,
            vec!["192.168.1.40".to_owned()],
        );
        let txt = ann.txt_records();
        assert_eq!(
            txt,
            vec![
                ("node_id".to_owned(), "node_gpu_01".to_owned()),
                ("wire_version".to_owned(), "1".to_owned()),
            ]
        );

        let parsed =
            MdnsServiceAnnouncement::from_txt_records(9443, vec!["192.168.1.40".to_owned()], &txt)?;
        assert_eq!(parsed, ann);

        backend.announce(ann.clone()).await?;
        let discovered = backend.browse().await?;
        assert_eq!(discovered, vec![ann]);

        backend.withdraw(&NodeId::new("node_gpu_01")).await?;
        assert!(backend.browse().await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn tailscale_localapi_status_json_parser_extracts_peers() -> Result<()> {
        let sample_status = r#"{
            "Version": "1.76.0",
            "Self": {
                "ID": "nSelf123",
                "HostName": "macbook-pro",
                "DNSName": "macbook-pro.tailnet-abc.ts.net.",
                "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"],
                "Online": true
            },
            "Peer": {
                "nodekey:aaaa1111": {
                    "ID": "nPeer1",
                    "HostName": "linux-gpu-01",
                    "DNSName": "linux-gpu-01.tailnet-abc.ts.net.",
                    "TailscaleIPs": ["100.64.0.42", "fd7a:115c:a1e0::42"],
                    "Online": true
                },
                "nodekey:bbbb2222": {
                    "ID": "nPeer2",
                    "HostName": "offline-box",
                    "DNSName": "offline-box.tailnet-abc.ts.net.",
                    "TailscaleIPs": ["100.64.0.99"],
                    "Online": false
                }
            }
        }"#;

        let discovery = TailscalePeerDiscovery::new(MockTailscaleTransport::new(sample_status));
        let all = discovery.discover_peers().await?;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].peer_key, "nodekey:aaaa1111");
        assert_eq!(all[0].dns_name, "linux-gpu-01.tailnet-abc.ts.net");
        assert_eq!(
            all[0].tailscale_ips,
            vec!["100.64.0.42".to_owned(), "fd7a:115c:a1e0::42".to_owned()]
        );
        assert!(all[0].online);
        assert_eq!(all[0].host_name.as_deref(), Some("linux-gpu-01"));

        let online_only = discovery.discover_online_peers().await?;
        assert_eq!(online_only.len(), 1);
        assert_eq!(online_only[0].host_name.as_deref(), Some("linux-gpu-01"));
        Ok(())
    }
}
