//! Browser Egress Proxy (`Plan 13`): loopback-only HTTP/CONNECT proxy with Core-side DNS
//! resolution, comprehensive SSRF / DNS-rebinding protection (blocking all non-global IPv4/IPv6
//! ranges including NAT64, IPv4-mapped/compatible, RFC 1918, link-local / cloud metadata, and
//! ungranted loopback IPs), bounded bodies, hop-by-hop header stripping, dynamic policy updates,
//! and clean tunnel cancellation on shutdown.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bs_proto::BrowserNetworkPolicy;
use bs_vault::EgressAuthorizer;
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::sync::{watch, RwLock, Semaphore};
use tokio::task::JoinHandle;

use crate::error::{BrowserError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const TUNNEL_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_PROXY_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONCURRENT_CONNS: usize = 64;

/// Returns `true` if `ip` is private, loopback, link-local, cloud-metadata, CGNAT, NAT64,
/// IPv4-mapped/compatible, 6to4, Teredo, multicast, reserved, or unspecified.
pub fn is_private_or_special_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

/// Returns `true` if `ip` is link-local / cloud metadata (`169.254.0.0/16` or `fe80::/10`,
/// including IPv4-mapped/NAT64 forms) — NEVER allowed even via hostname grants.
fn is_link_local_metadata(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = extract_embedded_ipv4(v6) {
                return v4.is_link_local();
            }
            (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() // 10/8, 172.16/12, 192.168/16
        || ip.is_loopback() // 127/8
        || ip.is_link_local() // 169.254/16 (AWS/GCP/Azure metadata)
        || ip.is_broadcast()
        || ip.is_documentation() // 192.0.2/24, 198.51.100/24, 203.0.113/24
        || ip.is_multicast() // 224/4
        || ip.is_unspecified() // 0.0.0.0
        || o[0] == 0 // 0.0.0.0/8
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // 100.64.0.0/10 CGNAT / Tailscale
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF protocol
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 192.88.99.0/24 6to4 relay
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking / internal VIPs
        || o[0] >= 240 // 240.0.0.0/4 reserved
}

fn extract_embedded_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return Some(v4);
    }
    let s = ip.segments();
    // Deprecated IPv4-compatible `::/96` (excluding `::` and `::1`).
    if s[0..6] == [0, 0, 0, 0, 0, 0] && !(s[6] == 0 && s[7] <= 1) {
        return Some(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        ));
    }
    // IPv4-translated `::ffff:0:0:0/96`.
    if s[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        return Some(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        ));
    }
    // NAT64 well-known `64:ff9b::/96`.
    if s[0..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        return Some(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        ));
    }
    None
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = extract_embedded_ipv4(ip) {
        return is_private_v4(v4);
    }
    let s = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 Unique Local
        || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 Link-local
        || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 Deprecated site-local
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001) // 64:ff9b:1::/48 local-use NAT64
        || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) // 100::/64 discard
        || (s[0] == 0x2001 && s[1] < 0x0200) // 2001::/23 IETF protocol (incl. Teredo 2001::/32)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 documentation
        || s[0] == 0x2002 // 2002::/16 6to4
}

/// Configuration for one [`BrowserEgressProxy`].
pub struct BrowserProxyConfig {
    /// Network policy (`OpenPublic` default, or `ProxyAllowlist`).
    pub policy: BrowserNetworkPolicy,
    /// Explicitly granted local/private `host:port` endpoints (e.g. `localhost:3000`).
    pub granted_local_endpoints: BTreeSet<String>,
    /// Allowed public host patterns when `policy == ProxyAllowlist`.
    pub allowlist: Vec<String>,
    /// Optional interactive authorizer for unknown hosts in `ProxyAllowlist` mode.
    pub authorizer: Option<Arc<dyn EgressAuthorizer>>,
}

impl Default for BrowserProxyConfig {
    fn default() -> Self {
        Self {
            policy: BrowserNetworkPolicy::OpenPublic,
            granted_local_endpoints: BTreeSet::new(),
            allowlist: Vec::new(),
            authorizer: None,
        }
    }
}

struct ProxyPolicyState {
    policy: BrowserNetworkPolicy,
    granted_local_endpoints: BTreeSet<String>,
    allowlist: Vec<String>,
    authorizer: Option<Arc<dyn EgressAuthorizer>>,
}

struct ProxyShared {
    policy: RwLock<ProxyPolicyState>,
    shutdown_rx: watch::Receiver<bool>,
}

/// Running loopback (and optional Unix Domain Socket) egress proxy owned by a sandboxed browser.
/// Dropping the handle cancels listeners, every active tunnel/connection, and removes any UDS file.
pub struct BrowserEgressProxy {
    port: u16,
    uds_path: Option<PathBuf>,
    shared: Arc<ProxyShared>,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
    uds_task: Option<JoinHandle<()>>,
}

impl BrowserEgressProxy {
    /// Starts the proxy on `127.0.0.1:0` and returns the bound handle.
    pub async fn start(config: BrowserProxyConfig) -> Result<Self> {
        Self::start_with_uds(config, None).await
    }

    /// Starts the proxy on `127.0.0.1:0` and optionally also binds a `0o600` Unix Domain Socket
    /// at `uds_path` (used by Linux `bwrap --unshare-all` via `netns_bridge` so the browser runs
    /// in a completely isolated network namespace).
    pub async fn start_with_uds(
        config: BrowserProxyConfig,
        uds_path: Option<&Path>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let shared = Arc::new(ProxyShared {
            policy: RwLock::new(ProxyPolicyState {
                policy: config.policy,
                granted_local_endpoints: config.granted_local_endpoints,
                allowlist: config.allowlist,
                authorizer: config.authorizer,
            }),
            shutdown_rx: shutdown_rx.clone(),
        });
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));

        let loop_shared = Arc::clone(&shared);
        let loop_sem = Arc::clone(&sem);
        let mut loop_shutdown = shutdown_rx.clone();
        let task = tokio::spawn(async move {
            loop {
                let accept = tokio::select! {
                    _ = loop_shutdown.changed() => break,
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accept else {
                    break;
                };
                let Ok(permit) = Arc::clone(&loop_sem).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let shared = Arc::clone(&loop_shared);
                let mut conn_shutdown = loop_shared.shutdown_rx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req| {
                        let shared = Arc::clone(&shared);
                        async move { Ok::<_, std::convert::Infallible>(handle_req(shared, req).await) }
                    });
                    let conn = hyper::server::conn::http1::Builder::new()
                        .preserve_header_case(true)
                        .serve_connection(io, svc)
                        .with_upgrades();
                    tokio::select! {
                        _ = conn_shutdown.changed() => {}
                        _ = conn => {}
                    }
                });
            }
        });

        let (uds_path_owned, uds_task) = if let Some(path) = uds_path {
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            let uds_listener = UnixListener::bind(path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
            let uds_shared = Arc::clone(&shared);
            let uds_sem = Arc::clone(&sem);
            let mut uds_shutdown = shutdown_rx;
            let handle = tokio::spawn(async move {
                loop {
                    let accept = tokio::select! {
                        _ = uds_shutdown.changed() => break,
                        res = uds_listener.accept() => res,
                    };
                    let Ok((stream, _)) = accept else {
                        break;
                    };
                    let Ok(permit) = Arc::clone(&uds_sem).try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let shared = Arc::clone(&uds_shared);
                    let mut conn_shutdown = uds_shared.shutdown_rx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let shared = Arc::clone(&shared);
                            async move {
                                Ok::<_, std::convert::Infallible>(handle_req(shared, req).await)
                            }
                        });
                        let conn = hyper::server::conn::http1::Builder::new()
                            .preserve_header_case(true)
                            .serve_connection(io, svc)
                            .with_upgrades();
                        tokio::select! {
                            _ = conn_shutdown.changed() => {}
                            _ = conn => {}
                        }
                    });
                }
            });
            (Some(path.to_path_buf()), Some(handle))
        } else {
            (None, None)
        };

        Ok(Self {
            port,
            uds_path: uds_path_owned,
            shared,
            shutdown_tx,
            task,
            uds_task,
        })
    }

    /// Dynamically updates the live proxy policy, allowlist, and local endpoint grants
    /// without restarting Chromium.
    pub async fn update_policy(&self, config: BrowserProxyConfig) {
        let mut guard = self.shared.policy.write().await;
        guard.policy = config.policy;
        guard.granted_local_endpoints = config.granted_local_endpoints;
        guard.allowlist = config.allowlist;
        guard.authorizer = config.authorizer;
    }

    /// Loopback TCP port this proxy listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Bound Unix Domain Socket path (when started with [`Self::start_with_uds`]).
    pub fn uds_path(&self) -> Option<&Path> {
        self.uds_path.as_deref()
    }

    /// `--proxy-server` URL passed to Chromium.
    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for BrowserEgressProxy {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.task.abort();
        if let Some(t) = self.uds_task.take() {
            t.abort();
        }
        if let Some(p) = &self.uds_path {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn handle_req(shared: Arc<ProxyShared>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    if req.method() == Method::CONNECT {
        return handle_connect(shared, req).await;
    }
    handle_plain_http(shared, req).await
}

async fn handle_connect(shared: Arc<ProxyShared>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let authority = req
        .uri()
        .authority()
        .map(|a| a.as_str())
        .unwrap_or_default();
    let Some((host, port)) = split_host_port(authority, 443) else {
        return text_response(StatusCode::BAD_REQUEST, "invalid CONNECT authority");
    };
    let resolved = match authorize_and_resolve(&shared, &host, port).await {
        Ok(addr) => addr,
        Err((status, msg)) => return text_response(status, &msg),
    };

    // Establish upstream TCP BEFORE replying 200 OK so failures return 502 cleanly.
    let Ok(Ok(mut upstream)) =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(resolved)).await
    else {
        return text_response(StatusCode::BAD_GATEWAY, "upstream connect failed");
    };

    let mut shutdown_rx = shared.shutdown_rx.clone();
    tokio::spawn(async move {
        let Ok(upgraded) = hyper::upgrade::on(req).await else {
            return;
        };
        let mut client = TokioIo::new(upgraded);
        let _ = tokio::select! {
            _ = shutdown_rx.changed() => Ok(Ok((0, 0))),
            res = tokio::time::timeout(
                TUNNEL_IDLE_TIMEOUT,
                tokio::io::copy_bidirectional(&mut client, &mut upstream),
            ) => res,
        };
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(Full::new(Bytes::new()))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}

fn hop_by_hop_names(headers: &HeaderMap) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for val in headers.get_all("connection") {
        if let Ok(text) = val.to_str() {
            for token in text.split(',') {
                let t = token.trim().to_ascii_lowercase();
                if !t.is_empty() {
                    set.insert(t);
                }
            }
        }
    }
    set
}

async fn handle_plain_http(
    shared: Arc<ProxyShared>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let uri = req.uri().clone();
    let Some(raw_host) = uri.host() else {
        return text_response(StatusCode::BAD_REQUEST, "missing host in proxy request");
    };
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = uri.port_u16().unwrap_or(80);
    if port == 0 {
        return text_response(StatusCode::BAD_REQUEST, "invalid port 0");
    }
    let resolved = match authorize_and_resolve(&shared, &host, port).await {
        Ok(addr) => addr,
        Err((status, msg)) => return text_response(status, &msg),
    };

    let Ok(Ok(stream)) = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(resolved)).await
    else {
        return text_response(StatusCode::BAD_GATEWAY, "upstream connect failed");
    };
    let io = TokioIo::new(stream);
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(io).await else {
        return text_response(StatusCode::BAD_GATEWAY, "upstream handshake failed");
    };
    let mut conn_shutdown = shared.shutdown_rx.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = conn_shutdown.changed() => {}
            _ = conn => {}
        }
    });

    let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    let req_hop = hop_by_hop_names(req.headers());
    let canonical_host = if raw_host.starts_with('[') || host.contains(':') {
        if port == 80 {
            format!("[{host}]")
        } else {
            format!("[{host}]:{port}")
        }
    } else if port == 80 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };

    let mut builder = Request::builder()
        .method(req.method())
        .uri(path_and_query)
        .header("host", canonical_host);
    for (k, v) in req.headers() {
        let kl = k.as_str().to_ascii_lowercase();
        if kl != "host" && !req_hop.contains(&kl) {
            builder = builder.header(k, v);
        }
    }
    let body_bytes = match tokio::time::timeout(
        HTTP_REQUEST_TIMEOUT,
        Limited::new(req.into_body(), MAX_PROXY_BODY_BYTES).collect(),
    )
    .await
    {
        Ok(Ok(collected)) => collected.to_bytes(),
        Ok(Err(_)) => {
            return text_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body failed or exceeded 16 MiB limit",
            );
        }
        Err(_) => return text_response(StatusCode::REQUEST_TIMEOUT, "request body timed out"),
    };
    let Ok(upstream_req) = builder.body(Full::new(body_bytes)) else {
        return text_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed building upstream req",
        );
    };
    let upstream_resp =
        match tokio::time::timeout(HTTP_REQUEST_TIMEOUT, sender.send_request(upstream_req)).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => return text_response(StatusCode::BAD_GATEWAY, "upstream request failed"),
            Err(_) => {
                return text_response(StatusCode::GATEWAY_TIMEOUT, "upstream response timed out")
            }
        };
    let status = upstream_resp.status();
    let headers = upstream_resp.headers().clone();
    let resp_hop = hop_by_hop_names(&headers);
    let resp_bytes = match tokio::time::timeout(
        HTTP_REQUEST_TIMEOUT,
        Limited::new(upstream_resp.into_body(), MAX_PROXY_BODY_BYTES).collect(),
    )
    .await
    {
        Ok(Ok(c)) => c.to_bytes(),
        Ok(Err(_)) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                "upstream response body failed or exceeded 16 MiB limit",
            );
        }
        Err(_) => {
            return text_response(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream response body timed out",
            );
        }
    };
    let mut out = Response::builder().status(status);
    for (k, v) in &headers {
        let kl = k.as_str().to_ascii_lowercase();
        if !resp_hop.contains(&kl) && kl != "content-length" {
            out = out.header(k, v);
        }
    }
    out.body(Full::new(resp_bytes)).unwrap_or_else(|_| {
        text_response(StatusCode::INTERNAL_SERVER_ERROR, "response build error")
    })
}

/// Checks domain policy + resolves DNS in Core + enforces SSRF / private-IP blocking.
/// Returns the exact verified `SocketAddr` to connect to (preventing DNS rebinding between check
/// and connect).
async fn authorize_and_resolve(
    shared: &ProxyShared,
    host: &str,
    port: u16,
) -> std::result::Result<SocketAddr, (StatusCode, String)> {
    let host_lower = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let endpoint_key = format!("{host_lower}:{port}");

    let (policy, explicitly_granted_local, on_list, authorizer) = {
        let guard = shared.policy.read().await;
        let granted = guard.granted_local_endpoints.contains(&endpoint_key);
        let on_list = guard
            .allowlist
            .iter()
            .any(|pattern| host_matches_pattern(pattern, &host_lower));
        (guard.policy, granted, on_list, guard.authorizer.clone())
    };

    if policy == BrowserNetworkPolicy::ProxyAllowlist && !explicitly_granted_local && !on_list {
        let allowed = match authorizer {
            Some(auth) => auth.authorize(&host_lower, port).await,
            None => false,
        };
        if !allowed {
            return Err((
                StatusCode::FORBIDDEN,
                format!("host `{host_lower}:{port}` refused by browser egress allowlist"),
            ));
        }
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host_lower.as_str(), port))
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("DNS resolution failed for `{host_lower}`: {e}"),
            )
        })?
        .collect();
    if addrs.is_empty() {
        return Err((
            StatusCode::BAD_GATEWAY,
            format!("no addresses resolved for `{host_lower}`"),
        ));
    }

    for addr in &addrs {
        // Cloud metadata / link-local is NEVER reachable even via hostname grant.
        if is_link_local_metadata(addr.ip()) {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "blocked connection to link-local / metadata address {}",
                    addr.ip()
                ),
            ));
        }
        if is_private_or_special_ip(addr.ip()) && !explicitly_granted_local {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "blocked connection to private/local address {} (SSRF guard; grant `{host_lower}:{port}` explicitly if this is an intentional local dev server)",
                    addr.ip()
                ),
            ));
        }
    }

    Ok(addrs[0])
}

fn split_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    if authority.is_empty() || authority.contains('@') || authority.contains('/') {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let (ip, tail) = rest.split_once(']')?;
        if ip.is_empty() {
            return None;
        }
        let port = if tail.is_empty() {
            default_port
        } else {
            let port_str = tail.strip_prefix(':')?;
            let p = port_str.parse::<u16>().ok()?;
            if p == 0 {
                return None;
            }
            p
        };
        return Some((ip.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => {
            if h.is_empty() {
                return None;
            }
            let port = p.parse::<u16>().ok()?;
            if port == 0 {
                return None;
            }
            Some((h.to_owned(), port))
        }
        None => Some((authority.to_owned(), default_port)),
    }
}

fn host_matches_pattern(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => {
            suffix.contains('.')
                && host.len() > suffix.len() + 1
                && host.ends_with(suffix)
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
        }
        None => !host.is_empty() && pattern == host,
    }
}

fn text_response(status: StatusCode, msg: &str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(Full::new(Bytes::from(msg.to_owned())))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

/// Utility helper returning an error when a URL uses a disallowed scheme before navigation.
/// Only `https://`, `http://`, and literally `about:blank` are permitted (never `about:version`,
/// `about:crash`, `chrome://`, `file://`, or `javascript:`).
pub fn validate_navigation_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| BrowserError::PolicyDenied(format!("invalid URL `{raw}`: {e}")))?;
    match parsed.scheme() {
        "https" | "http" => Ok(parsed),
        "about" if parsed.as_str() == "about:blank" => Ok(parsed),
        other => Err(BrowserError::PolicyDenied(format!(
            "URL `{}` (scheme `{other}:`) is blocked in sandboxed browsers",
            parsed.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_guard_identifies_all_private_special_and_nat64_ips() {
        for blocked in [
            "0.0.0.1",
            "127.0.0.1",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.0.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::127.0.0.1",
            "::169.254.169.254",
            "fc00::1",
            "fe80::1",
            "fec0::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:0:127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b::10.0.0.1",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:db8::1",
            "2002:c000:0204::1",
        ] {
            let ip: IpAddr = blocked.parse().expect("valid ip literal");
            assert!(is_private_or_special_ip(ip), "{blocked} must be blocked");
        }
        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = allowed.parse().expect("valid ip literal");
            assert!(!is_private_or_special_ip(ip), "{allowed} must be allowed");
        }
    }

    #[test]
    fn validate_navigation_url_blocks_internal_about_urls() {
        assert!(validate_navigation_url("https://example.com").is_ok());
        assert!(validate_navigation_url("about:blank").is_ok());
        for bad in [
            "about:version",
            "about:crash",
            "about:net-export",
            "chrome://settings",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            assert!(
                validate_navigation_url(bad).is_err(),
                "{bad} must be blocked"
            );
        }
    }

    #[test]
    fn split_host_port_rejects_userinfo_and_malformed_ipv6() {
        assert_eq!(
            split_host_port("[::1]:8443", 443),
            Some(("::1".to_owned(), 8443))
        );
        assert_eq!(split_host_port("[::1]", 443), Some(("::1".to_owned(), 443)));
        assert_eq!(split_host_port("[::1]:notaport", 443), None);
        assert_eq!(split_host_port("[::1]garbage", 443), None);
        assert_eq!(split_host_port("user@example.com:443", 443), None);
        assert_eq!(split_host_port("example.com:0", 443), None);
    }

    #[tokio::test]
    async fn proxy_blocks_ungranted_loopback_and_allows_granted_local_port() -> anyhow::Result<()> {
        let local_srv = TcpListener::bind("127.0.0.1:0").await?;
        let local_port = local_srv.local_addr()?.port();
        let (_tx, rx) = watch::channel(false);

        let shared_blocked = ProxyShared {
            policy: RwLock::new(ProxyPolicyState {
                policy: BrowserNetworkPolicy::OpenPublic,
                granted_local_endpoints: BTreeSet::new(),
                allowlist: Vec::new(),
                authorizer: None,
            }),
            shutdown_rx: rx.clone(),
        };
        let denied = authorize_and_resolve(&shared_blocked, "127.0.0.1", local_port).await;
        assert!(matches!(denied, Err((StatusCode::FORBIDDEN, _))));

        let mut granted = BTreeSet::new();
        granted.insert(format!("127.0.0.1:{local_port}"));
        let shared_allowed = ProxyShared {
            policy: RwLock::new(ProxyPolicyState {
                policy: BrowserNetworkPolicy::OpenPublic,
                granted_local_endpoints: granted,
                allowlist: Vec::new(),
                authorizer: None,
            }),
            shutdown_rx: rx,
        };
        let ok = authorize_and_resolve(&shared_allowed, "127.0.0.1", local_port).await;
        assert!(ok.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn uds_proxy_with_loopback_bridge_enforces_ssrf_and_forwards_granted_http(
    ) -> anyhow::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Start a local test HTTP server.
        let target_srv = TcpListener::bind("127.0.0.1:0").await?;
        let target_port = target_srv.local_addr()?.port();
        let srv_task = tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((mut s, _)) = target_srv.accept().await {
                    let mut buf = [0u8; 512];
                    let _ = s.read(&mut buf).await;
                    let _ = s
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nBRIDGED")
                        .await;
                }
            }
        });

        let tmp = tempfile::TempDir::new()?;
        let uds_path = tmp.path().join("egress.sock");

        // Start proxy over UDS with NO local grants first -> must reject 127.0.0.1 with 403.
        let proxy =
            BrowserEgressProxy::start_with_uds(BrowserProxyConfig::default(), Some(&uds_path))
                .await?;
        let relay = crate::netns_bridge::LoopbackToUdsRelay::start(&uds_path)?;

        let mut c1 = TcpStream::connect(("127.0.0.1", relay.port())).await?;
        c1.write_all(
            format!("GET http://127.0.0.1:{target_port}/ HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut resp1 = String::new();
        c1.read_to_string(&mut resp1).await?;
        assert!(
            resp1.starts_with("HTTP/1.1 403"),
            "expected 403 via UDS bridge, got: {resp1}"
        );

        // Dynamically grant `127.0.0.1:<target_port>` -> now must return 200 BRIDGED!
        let mut granted = BTreeSet::new();
        granted.insert(format!("127.0.0.1:{target_port}"));
        proxy
            .update_policy(BrowserProxyConfig {
                policy: BrowserNetworkPolicy::OpenPublic,
                granted_local_endpoints: granted,
                allowlist: Vec::new(),
                authorizer: None,
            })
            .await;

        let mut c2 = TcpStream::connect(("127.0.0.1", relay.port())).await?;
        c2.write_all(
            format!("GET http://127.0.0.1:{target_port}/ HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).await?;
        assert!(
            resp2.starts_with("HTTP/1.1 200"),
            "expected 200 via UDS bridge, got: {resp2}"
        );
        assert!(resp2.ends_with("BRIDGED"), "unexpected body: {resp2}");

        relay.stop();
        drop(proxy);
        srv_task.abort();
        assert!(!uds_path.exists(), "Drop must remove UDS socket file");
        Ok(())
    }
}
