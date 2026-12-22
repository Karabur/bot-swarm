//! Browser Egress Proxy (`Plan 13`): loopback-only HTTP/CONNECT proxy with Core-side DNS
//! resolution, SSRF / DNS-rebinding protection (blocking RFC 1918, link-local / cloud metadata,
//! and ungranted loopback IPs), and `open_public` vs `proxy_allowlist` enforcement.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bs_proto::BrowserNetworkPolicy;
use bs_vault::EgressAuthorizer;
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::error::{BrowserError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Returns `true` if `ip` is private, loopback, link-local, cloud-metadata, CGNAT, multicast,
/// or unspecified—i.e. unsafe for an untrusted web page to reach unless explicitly granted.
pub fn is_private_or_special_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local() // 169.254.0.0/16 (includes AWS/GCP/Azure 169.254.169.254)
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_unspecified()
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // 100.64.0.0/10 CGNAT / Tailscale
        || o[0] == 0
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_private_v4(v4);
    }
    let seg0 = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 Unique Local
        || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 Link-local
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

struct ProxyState {
    policy: BrowserNetworkPolicy,
    granted_local_endpoints: BTreeSet<String>,
    allowlist: Vec<String>,
    authorizer: Option<Arc<dyn EgressAuthorizer>>,
}

/// Running loopback egress proxy owned by a sandboxed browser instance.
/// Dropping the handle aborts the listener task cleanly.
pub struct BrowserEgressProxy {
    port: u16,
    task: JoinHandle<()>,
}

impl BrowserEgressProxy {
    /// Starts the proxy on `127.0.0.1:0` and returns the bound handle.
    pub async fn start(config: BrowserProxyConfig) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let state = Arc::new(ProxyState {
            policy: config.policy,
            granted_local_endpoints: config.granted_local_endpoints,
            allowlist: config.allowlist,
            authorizer: config.authorizer,
        });
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req| {
                        let state = Arc::clone(&state);
                        async move { Ok::<_, std::convert::Infallible>(handle_req(state, req).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .preserve_header_case(true)
                        .serve_connection(io, svc)
                        .with_upgrades()
                        .await;
                });
            }
        });
        Ok(Self { port, task })
    }

    /// Loopback TCP port this proxy listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `--proxy-server` URL passed to Chromium.
    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for BrowserEgressProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_req(state: Arc<ProxyState>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    if req.method() == Method::CONNECT {
        return handle_connect(state, req).await;
    }
    handle_plain_http(state, req).await
}

async fn handle_connect(state: Arc<ProxyState>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let authority = req.uri().authority().map(|a| a.as_str()).unwrap_or_default();
    let Some((host, port)) = split_host_port(authority, 443) else {
        return text_response(StatusCode::BAD_REQUEST, "invalid CONNECT authority");
    };
    let resolved = match authorize_and_resolve(&state, &host, port).await {
        Ok(addr) => addr,
        Err((status, msg)) => return text_response(status, &msg),
    };

    tokio::spawn(async move {
        let Ok(upgraded) = hyper::upgrade::on(req).await else {
            return;
        };
        let Ok(Ok(mut upstream)) =
            tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(resolved)).await
        else {
            return;
        };
        let mut client = TokioIo::new(upgraded);
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(Full::new(Bytes::new()))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}

async fn handle_plain_http(
    state: Arc<ProxyState>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let uri = req.uri().clone();
    let Some(host) = uri.host().map(str::to_ascii_lowercase) else {
        return text_response(StatusCode::BAD_REQUEST, "missing host in proxy request");
    };
    let port = uri.port_u16().unwrap_or(80);
    let resolved = match authorize_and_resolve(&state, &host, port).await {
        Ok(addr) => addr,
        Err((status, msg)) => return text_response(status, &msg),
    };

    let Ok(Ok(stream)) =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(resolved)).await
    else {
        return text_response(StatusCode::BAD_GATEWAY, "upstream connect failed");
    };
    let io = TokioIo::new(stream);
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(io).await else {
        return text_response(StatusCode::BAD_GATEWAY, "upstream handshake failed");
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let mut builder = Request::builder().method(req.method()).uri(path_and_query);
    for (k, v) in req.headers() {
        if !k.as_str().eq_ignore_ascii_case("proxy-connection")
            && !k.as_str().eq_ignore_ascii_case("proxy-authorization")
        {
            builder = builder.header(k, v);
        }
    }
    let body_bytes = match req.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return text_response(StatusCode::BAD_REQUEST, "failed reading request body"),
    };
    let Ok(upstream_req) = builder.body(Full::new(body_bytes)) else {
        return text_response(StatusCode::INTERNAL_SERVER_ERROR, "failed building upstream req");
    };
    let Ok(upstream_resp) = sender.send_request(upstream_req).await else {
        return text_response(StatusCode::BAD_GATEWAY, "upstream request failed");
    };
    let status = upstream_resp.status();
    let headers = upstream_resp.headers().clone();
    let resp_bytes = match upstream_resp.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => return text_response(StatusCode::BAD_GATEWAY, "failed reading upstream body"),
    };
    let mut out = Response::builder().status(status);
    for (k, v) in &headers {
        out = out.header(k, v);
    }
    out.body(Full::new(resp_bytes))
        .unwrap_or_else(|_| text_response(StatusCode::INTERNAL_SERVER_ERROR, "response build error"))
}

/// Checks domain policy + resolves DNS in Core + enforces SSRF / private-IP blocking.
/// Returns the exact verified `SocketAddr` to connect to (preventing DNS rebinding between check
/// and connect).
async fn authorize_and_resolve(
    state: &ProxyState,
    host: &str,
    port: u16,
) -> std::result::Result<SocketAddr, (StatusCode, String)> {
    let host_lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let endpoint_key = format!("{host_lower}:{port}");
    let explicitly_granted_local = state.granted_local_endpoints.contains(&endpoint_key);

    if state.policy == BrowserNetworkPolicy::ProxyAllowlist && !explicitly_granted_local {
        let on_list = state
            .allowlist
            .iter()
            .any(|pattern| host_matches_pattern(pattern, &host_lower));
        if !on_list {
            let allowed = match &state.authorizer {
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
    if let Some(rest) = authority.strip_prefix('[') {
        let (ip, tail) = rest.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        return Some((ip.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => Some((h.to_owned(), p.parse::<u16>().ok()?)),
        None if !authority.is_empty() => Some((authority.to_owned(), default_port)),
        None => None,
    }
}

fn host_matches_pattern(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => {
            host.len() > suffix.len() + 1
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
pub fn validate_navigation_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| BrowserError::PolicyDenied(format!("invalid URL `{raw}`: {e}")))?;
    match parsed.scheme() {
        "https" | "http" | "about" => Ok(parsed),
        other => Err(BrowserError::PolicyDenied(format!(
            "URL scheme `{other}:` is blocked in sandboxed browsers"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_guard_identifies_private_loopback_and_metadata_ips() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            let ip: IpAddr = blocked.parse().expect("valid ip literal");
            assert!(is_private_or_special_ip(ip), "{blocked} must be blocked");
        }
        for allowed in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"] {
            let ip: IpAddr = allowed.parse().expect("valid ip literal");
            assert!(!is_private_or_special_ip(ip), "{allowed} must be allowed");
        }
    }

    #[tokio::test]
    async fn proxy_blocks_ungranted_loopback_and_allows_granted_local_port() -> anyhow::Result<()> {
        let local_srv = TcpListener::bind("127.0.0.1:0").await?;
        let local_port = local_srv.local_addr()?.port();

        // 1. Ungranted loopback must be rejected with 403 even in OpenPublic mode.
        let state_blocked = ProxyState {
            policy: BrowserNetworkPolicy::OpenPublic,
            granted_local_endpoints: BTreeSet::new(),
            allowlist: Vec::new(),
            authorizer: None,
        };
        let denied = authorize_and_resolve(&state_blocked, "127.0.0.1", local_port).await;
        assert!(matches!(denied, Err((StatusCode::FORBIDDEN, _))));

        // 2. Explicitly granted `127.0.0.1:<port>` is allowed.
        let mut granted = BTreeSet::new();
        granted.insert(format!("127.0.0.1:{local_port}"));
        let state_allowed = ProxyState {
            policy: BrowserNetworkPolicy::OpenPublic,
            granted_local_endpoints: granted,
            allowlist: Vec::new(),
            authorizer: None,
        };
        let ok = authorize_and_resolve(&state_allowed, "127.0.0.1", local_port).await;
        assert!(ok.is_ok());
        Ok(())
    }
}
