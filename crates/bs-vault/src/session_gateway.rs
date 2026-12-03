//! The session gateway: one small HTTP server per agent session, outside the sandbox.
//!
//! It is the `http_injector` broker primitive, and in proxy mode it is also the session's only
//! way to the network. It has two doors:
//!
//! - **Unix socket.** For tools that can send plain HTTP over a socket (`gh` with
//!   `http_unix_socket`). The `Host` header names the target. A host whose route adds a stored
//!   credential needs the session token here too: in `Proxy-Authorization`, or at the end of
//!   the placeholder credential that the agent sends (`gh` sends `GH_TOKEN`, which ends with
//!   the token). A socket path alone never proves which session is calling.
//! - **Loopback TCP port.** Three request forms arrive there:
//!   - `/<token>/https/<host>/<path>`: the URL form, for tools that take a base URL (git with an
//!     `insteadOf` rule). It behaves like the Unix door.
//!   - `CONNECT host:port`: an HTTPS proxy tunnel. No credential is added; TLS stays end to end.
//!   - `GET http://host/…`: a plain HTTP proxy request.
//!
//! For a routed host, the gateway removes the `Authorization` header the agent sent and adds
//! the real one. The secret value lives only in this process. A host without a route is
//! refused on the Unix door and the URL form.
//!
//! Bot secrets use placeholders instead: the agent writes `{{BS_SECRET:<name>:<token>}}` in a
//! header or the query string, and the gateway puts in the real value when the secret's sink
//! policy allows the target host (see [`GatewaySecretLeases`]). A placeholder for another host
//! is refused with 403 and is never forwarded. The answer to such a request, and to every
//! request on a route that adds a stored credential, is scrubbed, so an upstream that echoes
//! the secret does not show it to the agent. Such a request asks the upstream for an
//! uncompressed answer, and a compressed answer is refused, because compressed bytes cannot be
//! scrubbed.
//!
//! The proxy forms are open only when the session runs in proxy mode. Then every target is
//! checked with an [`EgressAuthorizer`], which may hold the connection while the user decides.
//!
//! `CONNECT` also works on the Unix door, with the session token in `Proxy-Authorization` as on
//! the TCP door. `ssh` uses it (through a small `ProxyCommand` helper), because `ssh` cannot use
//! an HTTP proxy by itself.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use http::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING,
    CONTENT_LENGTH, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TRANSFER_ENCODING,
};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyDataStream, BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::collections::HashMap;
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::http_injector::{contains_placeholder, substitute_str};
use crate::leases::SecretLeaseManager;
use crate::scrubber::{ChunkScrubber, SecretScrubber};
use crate::store::{SinkTarget, VaultError};
use bs_proto::SessionId;

/// Request bodies up to this size are read fully before they are forwarded, so that the
/// upstream gets an exact `Content-Length`. Larger bodies are streamed.
const BUFFER_LIMIT_BYTES: u64 = 8 * 1024 * 1024;
/// Time allowed to open a proxy tunnel to the target.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type GatewayBody = BoxBody<Bytes, BoxError>;
/// Boxed future returned by [`EgressAuthorizer::authorize`].
pub type EgressFuture<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// Decides whether a session in proxy mode may reach a host.
pub trait EgressAuthorizer: Send + Sync {
    /// `true` when the session may connect to `host:port`. The call may wait for the user.
    fn authorize<'a>(&'a self, host: &'a str, port: u16) -> EgressFuture<'a>;
}

/// One host that the gateway serves on the Unix door and the URL form.
pub struct GatewayRoute {
    /// Host name, or `*.suffix` for every sub-domain.
    pub host: String,
    /// Accepted HTTP methods. Empty means every method.
    pub methods: Vec<String>,
    /// Accepted path prefixes. Empty means every path.
    pub path_prefixes: Vec<String>,
    /// Full value of the `Authorization` header to add. `None` forwards without a credential.
    pub authorization: Option<Zeroizing<String>>,
    /// Replaces `https://<host>` as the upstream (tests point this at a local server).
    pub upstream_base: Option<String>,
}

impl GatewayRoute {
    /// A route to `https://<host>` that adds `authorization` (or nothing).
    pub fn new(host: impl Into<String>, authorization: Option<Zeroizing<String>>) -> Self {
        Self {
            host: host.into(),
            methods: Vec::new(),
            path_prefixes: Vec::new(),
            authorization,
            upstream_base: None,
        }
    }

    fn matches_host(&self, host: &str) -> bool {
        host_matches(&self.host, host)
    }

    fn accepts(&self, method: &Method, path: &str) -> bool {
        let method_ok = self.methods.is_empty()
            || self
                .methods
                .iter()
                .any(|m| m.eq_ignore_ascii_case(method.as_str()));
        let path_ok =
            self.path_prefixes.is_empty() || self.path_prefixes.iter().any(|p| path.starts_with(p));
        method_ok && path_ok
    }
}

/// `Authorization: Bearer <secret>`.
pub fn bearer_authorization(secret: &str) -> Zeroizing<String> {
    Zeroizing::new(format!("Bearer {secret}"))
}

/// `Authorization: token <secret>` (the GitHub API form).
pub fn token_authorization(secret: &str) -> Zeroizing<String> {
    Zeroizing::new(format!("token {secret}"))
}

/// `Authorization: Basic base64(<username>:<secret>)`.
pub fn basic_authorization(username: &str, secret: &str) -> Zeroizing<String> {
    let pair = Zeroizing::new(format!("{username}:{secret}"));
    Zeroizing::new(format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(pair.as_bytes())
    ))
}

/// Whether host pattern `pattern` (`host` or `*.suffix`) covers `host`.
fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => {
            host.len() > suffix.len() + 1
                && host.ends_with(suffix)
                && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
        }
        None => !host.is_empty() && pattern == host,
    }
}

/// The secret leases of one session, for the placeholders in its requests.
#[derive(Clone)]
pub struct GatewaySecretLeases {
    /// Lease manager that minted the session's placeholders.
    pub leases: Arc<SecretLeaseManager>,
    /// The session the leases belong to. A placeholder of another session is refused.
    pub session_id: SessionId,
}

/// Everything a gateway needs to start.
pub struct SessionGatewayConfig {
    /// Path of the Unix door. Its directory must exist and be private.
    pub unix_socket: PathBuf,
    /// Bound loopback listener of the TCP door, if the session has one.
    pub tcp_listener: Option<std::net::TcpListener>,
    /// Session token that guards the TCP door, the proxy forms on both doors, and credential
    /// routes on the Unix door.
    pub token: String,
    /// Hosts served on the Unix door and the URL form.
    pub routes: Vec<GatewayRoute>,
    /// `Some` in proxy mode: the proxy forms are open and every target is checked here.
    pub egress: Option<Arc<dyn EgressAuthorizer>>,
    /// `Some` when the session holds placeholders for Bot secrets.
    pub secret_leases: Option<GatewaySecretLeases>,
}

struct GatewayState {
    token: String,
    routes: Vec<GatewayRoute>,
    egress: Option<Arc<dyn EgressAuthorizer>>,
    secret_leases: Option<GatewaySecretLeases>,
    client: reqwest::Client,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Door {
    Unix,
    Tcp,
}

/// A running session gateway. Dropping it stops both doors.
pub struct SessionGateway {
    tasks: Vec<JoinHandle<()>>,
    unix_socket: PathBuf,
    tcp_addr: Option<SocketAddr>,
}

impl std::fmt::Debug for SessionGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionGateway")
            .field("unix_socket", &self.unix_socket)
            .field("tcp_addr", &self.tcp_addr)
            .finish()
    }
}

impl SessionGateway {
    /// Starts the gateway on `runtime`. The call does not block.
    pub fn start(
        runtime: &tokio::runtime::Handle,
        config: SessionGatewayConfig,
    ) -> Result<Self, VaultError> {
        let fail = |what: &str, err: &dyn std::fmt::Display| {
            VaultError::HttpTransport(format!("session gateway: {what}: {err}"))
        };
        let client = reqwest::Client::builder()
            // A redirect goes back to the agent. So a credential never follows a redirect to
            // another host.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| fail("could not build the HTTP client", &e))?;
        let state = Arc::new(GatewayState {
            token: config.token,
            routes: config.routes,
            egress: config.egress,
            secret_leases: config.secret_leases,
            client,
        });

        let _context = runtime.enter();
        let _ = std::fs::remove_file(&config.unix_socket);
        let unix = UnixListener::bind(&config.unix_socket)
            .map_err(|e| fail("could not bind the Unix socket", &e))?;
        restrict_to_owner(&config.unix_socket);
        let mut tasks = Vec::new();
        let unix_state = Arc::clone(&state);
        tasks.push(runtime.spawn(async move {
            loop {
                match unix.accept().await {
                    Ok((stream, _)) => {
                        serve(TokioIo::new(stream), Arc::clone(&unix_state), Door::Unix)
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "session gateway: Unix accept failed");
                        break;
                    }
                }
            }
        }));

        let mut tcp_addr = None;
        if let Some(listener) = config.tcp_listener {
            listener
                .set_nonblocking(true)
                .map_err(|e| fail("could not prepare the TCP listener", &e))?;
            tcp_addr = listener.local_addr().ok();
            let tcp = TcpListener::from_std(listener)
                .map_err(|e| fail("could not use the TCP listener", &e))?;
            let tcp_state = Arc::clone(&state);
            tasks.push(runtime.spawn(async move {
                loop {
                    match tcp.accept().await {
                        Ok((stream, _)) => {
                            serve(TokioIo::new(stream), Arc::clone(&tcp_state), Door::Tcp);
                        }
                        Err(err) => {
                            tracing::debug!(error = %err, "session gateway: TCP accept failed");
                            break;
                        }
                    }
                }
            }));
        }

        Ok(Self {
            tasks,
            unix_socket: config.unix_socket,
            tcp_addr,
        })
    }

    /// Path of the Unix door.
    pub fn unix_socket(&self) -> &Path {
        &self.unix_socket
    }

    /// Address of the TCP door, if it is open.
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp_addr
    }
}

impl Drop for SessionGateway {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.unix_socket);
    }
}

fn restrict_to_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

fn serve<I>(io: I, state: Arc<GatewayState>, door: Door)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let service = service_fn(move |request| {
            let state = Arc::clone(&state);
            async move { Ok::<_, std::convert::Infallible>(handle(state, door, request).await) }
        });
        let connection = hyper::server::conn::http1::Builder::new()
            .serve_connection(io, service)
            .with_upgrades();
        if let Err(err) = connection.await {
            tracing::debug!(error = %err, "session gateway: connection ended with an error");
        }
    });
}

fn text(status: StatusCode, message: impl Into<String>) -> Response<GatewayBody> {
    let mut body = message.into();
    body.push('\n');
    let mut response = Response::new(
        Full::new(Bytes::from(body))
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Splits `host[:port]`. A port other than `default_port` is returned as given.
fn split_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let authority = authority.trim();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    // `[::1]:443` form.
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None if tail.is_empty() => default_port,
            None => return None,
        };
        return Some((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => Some((host.to_owned(), port.parse().ok()?)),
        Some(_) => None,
        None => Some((authority.to_owned(), default_port)),
    }
}

async fn handle(
    state: Arc<GatewayState>,
    door: Door,
    request: Request<Incoming>,
) -> Response<GatewayBody> {
    if request.method() == Method::CONNECT {
        return proxy_connect(&state, request).await;
    }
    match door {
        Door::Unix => {
            let Some(host) = request
                .headers()
                .get(HOST)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned)
            else {
                return text(StatusCode::BAD_REQUEST, "Bot Swarm gateway: no Host header");
            };
            let path = request
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_owned())
                .unwrap_or_else(|| "/".to_owned());
            routed(&state, door, &host, &path, request).await
        }
        Door::Tcp => {
            if request.uri().scheme().is_some() {
                return proxy_http(&state, request).await;
            }
            // URL form: `/<token>/https/<host>/<path>`.
            let full = request
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str().to_owned())
                .unwrap_or_default();
            let mut parts = full.trim_start_matches('/').splitn(4, '/');
            let (token, scheme, host) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            if !constant_time_eq(token.as_bytes(), state.token.as_bytes()) || scheme != "https" {
                return text(StatusCode::NOT_FOUND, "Bot Swarm gateway: unknown path");
            }
            let path = format!("/{}", parts.next().unwrap_or_default());
            let host = host.to_owned();
            routed(&state, door, &host, &path, request).await
        }
    }
}

/// Serves a request for a routed host: checks the rules, swaps the credential, forwards.
async fn routed(
    state: &GatewayState,
    door: Door,
    host_header: &str,
    path_and_query: &str,
    request: Request<Incoming>,
) -> Response<GatewayBody> {
    let Some((host, port)) = split_host_port(host_header, 443) else {
        return text(StatusCode::BAD_REQUEST, "Bot Swarm gateway: bad host");
    };
    let Some(route) = state.routes.iter().find(|route| route.matches_host(&host)) else {
        return text(
            StatusCode::FORBIDDEN,
            format!("Bot Swarm gateway: the host {host} is not available to this session"),
        );
    };
    // The URL form already carried the token. On the Unix door, a route that adds a stored
    // credential must see it too, so another session that reaches this socket gets nothing.
    if door == Door::Unix
        && route.authorization.is_some()
        && !unix_door_authorized(state, request.headers())
    {
        return text(
            StatusCode::FORBIDDEN,
            format!(
                "Bot Swarm gateway: the request for {host} does not carry this session's token"
            ),
        );
    }
    if port != 443 {
        return text(
            StatusCode::FORBIDDEN,
            format!("Bot Swarm gateway: only port 443 of {host} is available"),
        );
    }
    let raw_path = path_and_query.split('?').next().unwrap_or("/");
    let Some(path_only) = normalized_request_path(raw_path) else {
        return text(
            StatusCode::BAD_REQUEST,
            format!(
                "Bot Swarm gateway: the path {raw_path} has `.` or `..` segments or a backslash, \
                 which are not allowed"
            ),
        );
    };
    let path_only = path_only.as_str();
    if !route.accepts(request.method(), path_only) {
        return text(
            StatusCode::FORBIDDEN,
            format!(
                "Bot Swarm gateway: {} {path_only} on {host} is not allowed for this session",
                request.method()
            ),
        );
    }
    let mut request = request;
    let resolved = match resolve_placeholders(state, &host, path_and_query, &mut request) {
        Ok(resolved) => resolved,
        Err(message) => return text(StatusCode::FORBIDDEN, message),
    };
    let base = route
        .upstream_base
        .clone()
        .unwrap_or_else(|| format!("https://{host}"));
    let url = format!(
        "{}{}",
        base.trim_end_matches('/'),
        resolved.path_and_query.as_str()
    );
    // Check the path that is actually sent too: the URL parser normalizes it, and a resolved
    // placeholder in the path could change it.
    let sent_path = url::Url::parse(&url).ok().and_then(|parsed| {
        let base_path = url::Url::parse(&base)
            .map(|b| b.path().trim_end_matches('/').to_owned())
            .unwrap_or_default();
        parsed
            .path()
            .strip_prefix(base_path.as_str())
            .map(ToOwned::to_owned)
    });
    if !sent_path.is_some_and(|sent| route.accepts(request.method(), &sent)) {
        return text(
            StatusCode::FORBIDDEN,
            format!(
                "Bot Swarm gateway: {} {path_only} on {host} is not allowed for this session",
                request.method()
            ),
        );
    }
    // A route with its own credential always replaces the agent's `Authorization`. Without
    // one, the header is removed unless it carried a resolved placeholder.
    let swap_credential = route.authorization.is_some() || !resolved.authorization_resolved;
    // The answer is scrubbed of every secret the request carried: the route's own credential
    // (an upstream may echo it in an error body) and the resolved placeholders.
    let mut secrets = resolved.secrets;
    if let Some(authorization) = &route.authorization {
        secrets.extend(credential_secrets(authorization));
    }
    let scrubber = if secrets.is_empty() {
        None
    } else {
        match SecretScrubber::from_secrets(secrets.iter().map(|(n, v)| (n.as_str(), v.as_str()))) {
            Ok(scrubber) => Some(Arc::new(scrubber)),
            Err(_) => {
                return text(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Bot Swarm gateway: could not prepare the answer scrubber",
                );
            }
        }
    };
    forward(
        state,
        request,
        &url,
        swap_credential,
        route.authorization.as_ref().map(|value| value.as_str()),
        scrubber,
    )
    .await
}

/// Name in the redaction tag of a route credential.
const ROUTE_CREDENTIAL_NAME: &str = "gateway_credential";

/// The secret parts of a route's `Authorization` value: the whole value, the part after the
/// scheme, and for `Basic` the decoded `user:secret` pair and the secret alone.
fn credential_secrets(authorization: &str) -> Vec<(String, Zeroizing<String>)> {
    let entry = |value: &str| {
        (
            ROUTE_CREDENTIAL_NAME.to_owned(),
            Zeroizing::new(value.to_owned()),
        )
    };
    let mut out = vec![entry(authorization)];
    let Some((scheme, rest)) = authorization.split_once(' ') else {
        return out;
    };
    let rest = rest.trim();
    out.push(entry(rest));
    if scheme.eq_ignore_ascii_case("basic") {
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(rest) {
            let pair = Zeroizing::new(String::from_utf8_lossy(&decoded).into_owned());
            if let Some((_, secret)) = pair.split_once(':') {
                out.push(entry(secret));
            }
            out.push(entry(&pair));
        }
    }
    out
}

/// The request after its placeholders were replaced.
struct ResolvedPlaceholders {
    path_and_query: Zeroizing<String>,
    /// The agent's `Authorization` header held a placeholder that was replaced.
    authorization_resolved: bool,
    /// The secrets that were put in, by name, to scrub from the answer.
    secrets: Vec<(String, Zeroizing<String>)>,
}

/// Replaces the `{{BS_SECRET:…}}` placeholders in the headers and the query string of a request
/// to `host`. Fails, with the text for the agent, when a placeholder is unknown, expired, of
/// another session, or not allowed for `host`.
fn resolve_placeholders(
    state: &GatewayState,
    host: &str,
    path_and_query: &str,
    request: &mut Request<Incoming>,
) -> Result<ResolvedPlaceholders, String> {
    let path_and_query = decode_placeholder_braces(path_and_query);
    let header_has_placeholder = request
        .headers()
        .values()
        .any(|v| v.to_str().is_ok_and(contains_placeholder));
    if !header_has_placeholder && !contains_placeholder(&path_and_query) {
        return Ok(ResolvedPlaceholders {
            path_and_query: Zeroizing::new(path_and_query),
            authorization_resolved: false,
            secrets: Vec::new(),
        });
    }
    let Some(secrets) = &state.secret_leases else {
        return Err(
            "Bot Swarm gateway: this session has no Bot secrets; the placeholder is not known"
                .to_owned(),
        );
    };
    let sink = SinkTarget::HttpsDomain(host.to_owned());
    let mut used: HashMap<String, Zeroizing<String>> = HashMap::new();
    let refuse = |err: VaultError| match err {
        VaultError::DomainNotAllowed { secret_name, .. } => {
            format!("Bot Swarm gateway: the secret `{secret_name}` may not be sent to {host}")
        }
        VaultError::LeaseExpired => {
            "Bot Swarm gateway: the secret placeholder has expired".to_owned()
        }
        _ => "Bot Swarm gateway: the secret placeholder is not valid for this session".to_owned(),
    };

    let resolved_path = substitute_str(
        &path_and_query,
        &secrets.session_id,
        &sink,
        &secrets.leases,
        &mut used,
    )
    .map_err(refuse)?;

    let mut authorization_resolved = false;
    let names: Vec<HeaderName> = request.headers().keys().cloned().collect();
    for name in names {
        let values: Vec<HeaderValue> = request.headers().get_all(&name).iter().cloned().collect();
        if !values
            .iter()
            .any(|v| v.to_str().is_ok_and(contains_placeholder))
        {
            continue;
        }
        request.headers_mut().remove(&name);
        for value in values {
            let Ok(text) = value.to_str() else {
                request.headers_mut().append(&name, value);
                continue;
            };
            let replaced =
                substitute_str(text, &secrets.session_id, &sink, &secrets.leases, &mut used)
                    .map_err(refuse)?;
            let mut value = HeaderValue::from_str(&replaced).map_err(|_| {
                "Bot Swarm gateway: the secret is not a valid header value".to_owned()
            })?;
            value.set_sensitive(true);
            request.headers_mut().append(&name, value);
            if name == AUTHORIZATION {
                authorization_resolved = true;
            }
        }
    }

    let secrets = used
        .iter()
        .map(|(placeholder, value)| {
            let name = placeholder
                .trim_start_matches("{{BS_SECRET:")
                .split(':')
                .next()
                .unwrap_or("secret")
                .to_owned();
            (name, value.clone())
        })
        .collect();
    Ok(ResolvedPlaceholders {
        path_and_query: resolved_path,
        authorization_resolved,
        secrets,
    })
}

/// The request path as the URL parser (and so the upstream request) will have it, or `None`
/// when it has a `.` or `..` segment (also percent-encoded, as `%2e`, or hidden behind an
/// encoded slash or a `;` parameter) or a backslash. Those would let a path that starts with an
/// allowed prefix reach another path once normalized (S-M7).
fn normalized_request_path(path: &str) -> Option<String> {
    if path.contains('\\') {
        return None;
    }
    for segment in path.split('/') {
        let decoded = urlencoding::decode_binary(segment.as_bytes());
        let dot_segment = decoded
            .split(|b| *b == b'/' || *b == b'\\')
            .map(|part| part.split(|b| *b == b';').next().unwrap_or_default())
            .any(|part| part == b"." || part == b"..");
        if dot_segment || decoded.contains(&b'\\') {
            return None;
        }
    }
    let parsed = url::Url::parse(&format!("https://gateway.invalid{path}")).ok()?;
    Some(parsed.path().to_owned())
}

/// Tools percent-encode `{` and `}` in a URL. Decodes them where they form a placeholder.
fn decode_placeholder_braces(path_and_query: &str) -> String {
    const ENCODED_PREFIX: &str = "%7B%7BBS_SECRET:";
    if !path_and_query.to_ascii_uppercase().contains(ENCODED_PREFIX) {
        return path_and_query.to_owned();
    }
    let mut out = String::with_capacity(path_and_query.len());
    let mut rest = path_and_query;
    while let Some(idx) = rest.to_ascii_uppercase().find(ENCODED_PREFIX) {
        out.push_str(&rest[..idx]);
        out.push_str("{{BS_SECRET:");
        let after = &rest[idx + ENCODED_PREFIX.len()..];
        match after.to_ascii_uppercase().find("%7D%7D") {
            Some(end) => {
                out.push_str(&after[..end]);
                out.push_str("}}");
                rest = &after[end + "%7D%7D".len()..];
            }
            None => rest = after,
        }
    }
    out.push_str(rest);
    out
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// Sends `request` to `url` and streams the answer back.
///
/// `swap_credential` removes the `Authorization` header the agent sent (a placeholder) and adds
/// `authorization` when there is one.
///
/// With `scrubber`, the answer's headers and body are scrubbed of the secrets it holds.
async fn forward(
    state: &GatewayState,
    request: Request<Incoming>,
    url: &str,
    swap_credential: bool,
    authorization: Option<&str>,
    scrubber: Option<Arc<SecretScrubber>>,
) -> Response<GatewayBody> {
    let (parts, body) = request.into_parts();
    let mut headers = HeaderMap::new();
    for (name, value) in &parts.headers {
        if is_hop_by_hop(name) || name == HOST || name == CONTENT_LENGTH {
            continue;
        }
        if swap_credential && name == AUTHORIZATION {
            continue;
        }
        // A compressed answer cannot be scrubbed: ask for the plain body instead.
        if scrubber.is_some() && name == ACCEPT_ENCODING {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    if scrubber.is_some() {
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    }
    if let Some(value) = authorization {
        match HeaderValue::from_str(value) {
            Ok(mut value) => {
                value.set_sensitive(true);
                headers.insert(AUTHORIZATION, value);
            }
            Err(_) => {
                return text(
                    StatusCode::BAD_GATEWAY,
                    "Bot Swarm gateway: the stored credential is not a valid header value",
                );
            }
        }
    }

    let declared_len = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let chunked = parts.headers.contains_key(TRANSFER_ENCODING);
    let mut upstream = state
        .client
        .request(parts.method.clone(), url)
        .headers(headers);
    match declared_len {
        Some(0) => {}
        None if !chunked => {}
        Some(len) if len <= BUFFER_LIMIT_BYTES => {
            match Limited::new(body, BUFFER_LIMIT_BYTES as usize)
                .collect()
                .await
            {
                Ok(collected) => upstream = upstream.body(collected.to_bytes()),
                Err(_) => {
                    return text(
                        StatusCode::BAD_REQUEST,
                        "Bot Swarm gateway: could not read the request body",
                    );
                }
            }
        }
        _ => {
            if let Some(len) = declared_len {
                upstream = upstream.header(CONTENT_LENGTH, len);
            }
            upstream = upstream.body(reqwest::Body::wrap_stream(BodyDataStream::new(body)));
        }
    }

    let answer = match upstream.send().await {
        Ok(answer) => answer,
        Err(err) => {
            // `without_url` keeps a query string with a token out of logs and replies.
            let err = err.without_url();
            tracing::debug!(error = %err, "session gateway: upstream request failed");
            return text(
                StatusCode::BAD_GATEWAY,
                format!("Bot Swarm gateway: the upstream request failed: {err}"),
            );
        }
    };
    // An upstream that compresses anyway would hide a secret from the scrubber (S-M1).
    let encoded = answer.headers().get_all(CONTENT_ENCODING).iter().any(|v| {
        !v.to_str()
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("identity"))
    });
    if scrubber.is_some() && encoded {
        return text(
            StatusCode::BAD_GATEWAY,
            "Bot Swarm gateway: the upstream sent a compressed answer, which cannot be checked \
             for secrets",
        );
    }
    let mut response = Response::new(GatewayBody::default());
    *response.status_mut() = answer.status();
    for (name, value) in answer.headers() {
        if is_hop_by_hop(name) {
            continue;
        }
        match &scrubber {
            // Scrubbing may change the length of the body.
            Some(_) if name == CONTENT_LENGTH => {}
            Some(scrubber) => {
                let Ok(text) = value.to_str() else {
                    continue;
                };
                if let Ok(clean) = HeaderValue::from_str(&scrubber.scrub_str(text)) {
                    response.headers_mut().append(name.clone(), clean);
                }
            }
            None => {
                response.headers_mut().append(name.clone(), value.clone());
            }
        }
    }
    match scrubber {
        None => {
            let stream = answer
                .bytes_stream()
                .map_ok(Frame::data)
                .map_err(|e| Box::new(e.without_url()) as BoxError);
            *response.body_mut() = BodyExt::boxed(StreamBody::new(stream));
        }
        Some(scrubber) => {
            let chunks = Arc::new(std::sync::Mutex::new(ChunkScrubber::new(scrubber)));
            let tail = Arc::clone(&chunks);
            let body = answer
                .bytes_stream()
                .map_ok(move |bytes| {
                    let clean = chunks
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(&bytes);
                    Bytes::from(clean)
                })
                .chain(futures_util::stream::once(async move {
                    let clean = tail.lock().unwrap_or_else(|p| p.into_inner()).finish();
                    Ok::<Bytes, reqwest::Error>(Bytes::from(clean))
                }))
                .map_ok(Frame::data)
                .map_err(|e| Box::new(e.without_url()) as BoxError);
            *response.body_mut() = BodyExt::boxed(StreamBody::new(body));
        }
    }
    response
}

/// Checks the session token of a proxy request (`Proxy-Authorization: Basic …`).
fn proxy_authorized(state: &GatewayState, headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(PROXY_AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let Some(encoded) = value
        .strip_prefix("Basic ")
        .or_else(|| value.strip_prefix("basic "))
    else {
        return false;
    };
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return false;
    };
    let Ok(pair) = String::from_utf8(decoded) else {
        return false;
    };
    let password = pair.split_once(':').map(|(_, p)| p).unwrap_or_default();
    constant_time_eq(password.as_bytes(), state.token.as_bytes())
}

/// The session token in a request on the Unix door: in `Proxy-Authorization`, or as the end of
/// the credential in `Authorization` (`token X`, `Bearer X`, or the password of `Basic`).
fn unix_door_authorized(state: &GatewayState, headers: &HeaderMap) -> bool {
    if proxy_authorized(state, headers) {
        return true;
    }
    let Some(value) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let (scheme, credential) = value.trim().split_once(' ').unwrap_or(("", value));
    let credential = credential.trim();
    let credential = if scheme.eq_ignore_ascii_case("basic") {
        let Some(pair) = base64::engine::general_purpose::STANDARD
            .decode(credential)
            .ok()
            .and_then(|decoded| String::from_utf8(decoded).ok())
            .map(Zeroizing::new)
        else {
            return false;
        };
        Zeroizing::new(
            pair.split_once(':')
                .map(|(_, p)| p)
                .unwrap_or_default()
                .to_owned(),
        )
    } else {
        Zeroizing::new(credential.to_owned())
    };
    let token = state.token.as_bytes();
    let bytes = credential.as_bytes();
    !token.is_empty()
        && bytes.len() >= token.len()
        && constant_time_eq(&bytes[bytes.len() - token.len()..], token)
}

fn proxy_auth_required() -> Response<GatewayBody> {
    let mut response = text(
        StatusCode::PROXY_AUTHENTICATION_REQUIRED,
        "Bot Swarm gateway: this proxy belongs to another session",
    );
    response.headers_mut().insert(
        PROXY_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"bot-swarm\""),
    );
    response
}

fn host_refused(host: &str) -> Response<GatewayBody> {
    text(
        StatusCode::FORBIDDEN,
        format!(
            "Bot Swarm gateway: the host {host} is not allowed for this session. Ask the user \
             with the `access.request` tool (kind `network_host`)."
        ),
    )
}

/// Gate of both proxy forms on both doors: proxy mode on, session token right, host allowed.
async fn proxy_gate(
    state: &GatewayState,
    headers: &HeaderMap,
    host: &str,
    port: u16,
) -> Result<(), Box<Response<GatewayBody>>> {
    let Some(egress) = &state.egress else {
        return Err(Box::new(text(
            StatusCode::FORBIDDEN,
            "Bot Swarm gateway: this session does not use a proxy",
        )));
    };
    if !proxy_authorized(state, headers) {
        return Err(Box::new(proxy_auth_required()));
    }
    if !egress.authorize(host, port).await {
        return Err(Box::new(host_refused(host)));
    }
    Ok(())
}

/// Marks a refusal of a tunnel so that the server closes the connection after it. A client
/// that only pipes bytes (the `ssh` tunnel helper) then sees the end of the stream.
fn closing(mut response: Response<GatewayBody>) -> Response<GatewayBody> {
    response
        .headers_mut()
        .insert(http::header::CONNECTION, HeaderValue::from_static("close"));
    response
}

async fn proxy_connect(state: &GatewayState, request: Request<Incoming>) -> Response<GatewayBody> {
    let authority = request
        .uri()
        .authority()
        .map(|a| a.as_str().to_owned())
        .unwrap_or_default();
    let Some((host, port)) = split_host_port(&authority, 443) else {
        return closing(text(
            StatusCode::BAD_REQUEST,
            "Bot Swarm gateway: bad CONNECT target",
        ));
    };
    if let Err(refusal) = proxy_gate(state, request.headers(), &host, port).await {
        return closing(*refusal);
    }
    let target = match tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((host.as_str(), port)),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            return closing(text(
                StatusCode::BAD_GATEWAY,
                format!("Bot Swarm gateway: could not connect to {host}:{port}: {err}"),
            ));
        }
        Err(_) => {
            return closing(text(
                StatusCode::GATEWAY_TIMEOUT,
                format!("Bot Swarm gateway: connecting to {host}:{port} timed out"),
            ));
        }
    };
    tokio::spawn(async move {
        match hyper::upgrade::on(request).await {
            Ok(upgraded) => {
                let mut client = TokioIo::new(upgraded);
                let mut target = target;
                let _ = tokio::io::copy_bidirectional(&mut client, &mut target).await;
            }
            Err(err) => tracing::debug!(error = %err, "session gateway: CONNECT upgrade failed"),
        }
    });
    Response::new(GatewayBody::default())
}

async fn proxy_http(state: &GatewayState, request: Request<Incoming>) -> Response<GatewayBody> {
    if request.uri().scheme_str() != Some("http") {
        return text(
            StatusCode::BAD_REQUEST,
            "Bot Swarm gateway: only http:// requests and CONNECT tunnels are supported",
        );
    }
    let authority = request
        .uri()
        .authority()
        .map(|a| a.as_str().to_owned())
        .unwrap_or_default();
    let Some((host, port)) = split_host_port(&authority, 80) else {
        return text(
            StatusCode::BAD_REQUEST,
            "Bot Swarm gateway: bad proxy target",
        );
    };
    if let Err(refusal) = proxy_gate(state, request.headers(), &host, port).await {
        return *refusal;
    }
    let url = request.uri().to_string();
    forward(state, request, &url, false, None, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use axum::routing::any;
    use axum::Router;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    /// What the fake upstream saw.
    #[derive(Debug, Clone, Default)]
    struct Seen {
        method: String,
        path: String,
        authorization: Option<String>,
        body_len: usize,
    }

    /// A local HTTP server that records each request and answers `upstream-ok`.
    async fn fake_upstream() -> Result<(String, Arc<Mutex<Vec<Seen>>>)> {
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let recorder = Arc::clone(&seen);
        let app = Router::new().fallback(any(move |request: axum::extract::Request| {
            let recorder = Arc::clone(&recorder);
            async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, usize::MAX)
                    .await
                    .unwrap_or_default();
                recorder.lock().expect("lock").push(Seen {
                    method: parts.method.to_string(),
                    path: parts
                        .uri
                        .path_and_query()
                        .map(|pq| pq.as_str().to_owned())
                        .unwrap_or_default(),
                    authorization: parts
                        .headers
                        .get(AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned),
                    body_len: bytes.len(),
                });
                "upstream-ok"
            }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((base, seen))
    }

    struct AllowHosts(Vec<&'static str>);
    impl EgressAuthorizer for AllowHosts {
        fn authorize<'a>(&'a self, host: &'a str, _port: u16) -> EgressFuture<'a> {
            Box::pin(async move { self.0.contains(&host) })
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        gateway: SessionGateway,
        seen: Arc<Mutex<Vec<Seen>>>,
        upstream_base: String,
    }

    async fn start(egress: Option<Arc<dyn EgressAuthorizer>>) -> Result<Fixture> {
        let (upstream_base, seen) = fake_upstream().await?;
        let dir = tempfile::tempdir()?;
        let mut api = GatewayRoute::new("api.example.test", Some(token_authorization("REAL")));
        api.upstream_base = Some(upstream_base.clone());
        let mut limited = GatewayRoute::new("limited.example.test", None);
        limited.upstream_base = Some(upstream_base.clone());
        limited.methods = vec!["GET".to_owned()];
        limited.path_prefixes = vec!["/repos/".to_owned()];
        let gateway = SessionGateway::start(
            &tokio::runtime::Handle::current(),
            SessionGatewayConfig {
                unix_socket: dir.path().join("gw.sock"),
                tcp_listener: Some(std::net::TcpListener::bind("127.0.0.1:0")?),
                token: "sess-token".to_owned(),
                routes: vec![api, limited],
                egress,
                secret_leases: None,
            },
        )?;
        Ok(Fixture {
            _dir: dir,
            gateway,
            seen,
            upstream_base,
        })
    }

    /// Sends one raw HTTP/1.1 request and returns `(status, body)`.
    async fn exchange<S>(mut stream: S, request: &[u8]) -> Result<(u16, String)>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        stream.write_all(request).await?;
        let mut raw = Vec::new();
        // The server may keep the connection open; stop reading when it goes quiet.
        loop {
            let mut chunk = [0u8; 16 * 1024];
            match tokio::time::timeout(Duration::from_millis(1500), stream.read(&mut chunk)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(n)) => raw.extend_from_slice(&chunk[..n]),
                Ok(Err(err)) => return Err(err.into()),
            }
        }
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
        Ok((status, body))
    }

    /// An upstream that echoes the `Authorization` header and the query string it received.
    async fn echo_upstream() -> Result<(String, Arc<Mutex<Vec<String>>>)> {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorder = Arc::clone(&seen);
        let app = Router::new().fallback(any(move |request: axum::extract::Request| {
            let recorder = Arc::clone(&recorder);
            async move {
                let auth = request
                    .headers()
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                let query = request.uri().query().unwrap_or_default().to_owned();
                let echoed = format!("auth=[{auth}] query=[{query}]");
                recorder.lock().expect("lock").push(echoed.clone());
                ([("x-echo", auth)], echoed)
            }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((base, seen))
    }

    #[tokio::test]
    async fn bot_secret_placeholders_resolve_only_for_allowed_hosts_and_are_scrubbed_back(
    ) -> Result<()> {
        use crate::store::{InMemorySecretStore, SecretSinkPolicy, SecretStore};
        let (upstream_base, seen) = echo_upstream().await?;
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe", Zeroizing::new("sk_live_REALVALUE77".to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store));
        let session = SessionId::new_ulid();
        let policy = SecretSinkPolicy {
            allowed_domains: vec!["pay.example.test".to_owned()],
            ..SecretSinkPolicy::default()
        };
        let placeholder = leases
            .mint_lease(&session, "stripe", policy, Duration::from_secs(60))?
            .as_str()
            .to_owned();
        let other_session = SessionId::new_ulid();
        let foreign = leases
            .mint_lease(
                &other_session,
                "stripe",
                SecretSinkPolicy {
                    allowed_domains: vec!["pay.example.test".to_owned()],
                    ..SecretSinkPolicy::default()
                },
                Duration::from_secs(60),
            )?
            .as_str()
            .to_owned();

        let dir = tempfile::tempdir()?;
        let mut pay = GatewayRoute::new("pay.example.test", None);
        pay.upstream_base = Some(upstream_base.clone());
        let mut other = GatewayRoute::new("other.example.test", None);
        other.upstream_base = Some(upstream_base.clone());
        let gateway = SessionGateway::start(
            &tokio::runtime::Handle::current(),
            SessionGatewayConfig {
                unix_socket: dir.path().join("gw.sock"),
                tcp_listener: Some(std::net::TcpListener::bind("127.0.0.1:0")?),
                token: "sess-token".to_owned(),
                routes: vec![pay, other],
                egress: None,
                secret_leases: Some(GatewaySecretLeases {
                    leases: Arc::clone(&leases),
                    session_id: session.clone(),
                }),
            },
        )?;
        let addr = gateway.tcp_addr().expect("tcp door");
        let client = reqwest::Client::builder().no_proxy().build()?;

        // Allowed host: the header and the (percent-encoded) query get the real value, and the
        // echoed answer comes back scrubbed.
        let encoded = placeholder.replace('{', "%7B").replace('}', "%7D");
        let answer = client
            .get(format!(
                "http://{addr}/sess-token/https/pay.example.test/v1/charges?key={encoded}"
            ))
            .header("Authorization", format!("Bearer {placeholder}"))
            .send()
            .await?;
        assert_eq!(answer.status(), 200);
        let echo_header = answer
            .headers()
            .get("x-echo")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = answer.text().await?;
        assert!(!body.contains("sk_live_REALVALUE77"), "{body}");
        assert!(body.contains("<REDACTED:stripe>"), "{body}");
        assert!(
            !echo_header.contains("sk_live_REALVALUE77"),
            "{echo_header}"
        );
        {
            let seen = seen.lock().expect("lock");
            assert_eq!(seen.len(), 1);
            assert_eq!(
                seen[0],
                "auth=[Bearer sk_live_REALVALUE77] query=[key=sk_live_REALVALUE77]"
            );
        }

        // Another host, another session's placeholder, or an unknown one: 403, nothing sent.
        for (host, value) in [
            ("other.example.test", placeholder.clone()),
            ("pay.example.test", foreign),
            (
                "pay.example.test",
                "{{BS_SECRET:stripe:000000000000}}".to_owned(),
            ),
        ] {
            let answer = client
                .get(format!("http://{addr}/sess-token/https/{host}/v1"))
                .header("Authorization", format!("Bearer {value}"))
                .send()
                .await?;
            assert_eq!(answer.status(), 403, "{host} {value}");
        }
        assert_eq!(seen.lock().expect("lock").len(), 1);

        // After the leases are revoked (end of the turn) the placeholder is refused.
        leases.revoke_session_leases(&session);
        let answer = client
            .get(format!(
                "http://{addr}/sess-token/https/pay.example.test/v1"
            ))
            .header("Authorization", format!("Bearer {placeholder}"))
            .send()
            .await?;
        assert_eq!(answer.status(), 403);
        Ok(())
    }

    /// An upstream that echoes the `Authorization` it received in the body and a header, and
    /// records the `Accept-Encoding` it was sent. `/gzip` answers with `Content-Encoding: gzip`
    /// whatever was asked.
    async fn echo_credential_upstream() -> Result<(String, Arc<Mutex<Vec<String>>>)> {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorder = Arc::clone(&seen);
        let app = Router::new().fallback(any(move |request: axum::extract::Request| {
            let recorder = Arc::clone(&recorder);
            async move {
                let header = |name: http::header::HeaderName| {
                    request
                        .headers()
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned()
                };
                let auth = header(AUTHORIZATION);
                recorder.lock().expect("lock").push(header(ACCEPT_ENCODING));
                let encoding = if request.uri().path() == "/gzip" {
                    "gzip"
                } else {
                    "identity"
                };
                (
                    [
                        ("x-echo", auth.clone()),
                        ("content-encoding", encoding.to_owned()),
                    ],
                    format!("bad credential: {auth}"),
                )
            }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok((base, seen))
    }

    /// Review-3 S-M1: the answer on a credential route is scrubbed of the route's own
    /// credential (Bearer and Basic forms), the agent cannot ask for a compressed answer, and
    /// an upstream that compresses anyway is refused.
    #[tokio::test]
    async fn a_route_credential_echoed_upstream_is_scrubbed_and_compression_is_refused(
    ) -> Result<()> {
        let (upstream_base, seen) = echo_credential_upstream().await?;
        let dir = tempfile::tempdir()?;
        let mut gh = GatewayRoute::new(
            "api.github.test",
            Some(token_authorization("ghp_RealUserToken123")),
        );
        gh.upstream_base = Some(upstream_base.clone());
        let mut git = GatewayRoute::new(
            "git.example.test",
            Some(basic_authorization(
                "x-access-token",
                "gho_GitHttpsSecret456",
            )),
        );
        git.upstream_base = Some(upstream_base.clone());
        let gateway = SessionGateway::start(
            &tokio::runtime::Handle::current(),
            SessionGatewayConfig {
                unix_socket: dir.path().join("gw.sock"),
                tcp_listener: Some(std::net::TcpListener::bind("127.0.0.1:0")?),
                token: "sess-token".to_owned(),
                routes: vec![gh, git],
                egress: None,
                secret_leases: None,
            },
        )?;
        let addr = gateway.tcp_addr().expect("tcp door");
        let client = reqwest::Client::builder().no_proxy().build()?;

        for (host, secret) in [
            ("api.github.test", "ghp_RealUserToken123"),
            ("git.example.test", "gho_GitHttpsSecret456"),
        ] {
            let answer = client
                .get(format!("http://{addr}/sess-token/https/{host}/user"))
                .header("Accept-Encoding", "gzip, br")
                .send()
                .await?;
            assert_eq!(answer.status(), 200);
            let echo = answer
                .headers()
                .get("x-echo")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let body = answer.text().await?;
            assert!(!body.contains(secret), "{host}: {body}");
            assert!(body.contains("<REDACTED:gateway_credential>"), "{body}");
            assert!(!echo.contains(secret), "{host}: {echo}");
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("x-access-token:{secret}"));
            assert!(
                !body.contains(&encoded) && !echo.contains(&encoded),
                "{body}"
            );
        }
        assert_eq!(
            seen.lock().expect("lock").as_slice(),
            ["identity", "identity"],
            "the agent's Accept-Encoding must not reach the upstream"
        );

        let answer = client
            .get(format!(
                "http://{addr}/sess-token/https/api.github.test/gzip"
            ))
            .send()
            .await?;
        assert_eq!(answer.status(), 502);
        let body = answer.text().await?;
        assert!(!body.contains("ghp_RealUserToken123"), "{body}");
        Ok(())
    }

    #[tokio::test]
    async fn the_unix_door_swaps_the_placeholder_for_the_real_credential() -> Result<()> {
        let fx = start(None).await?;
        let stream = UnixStream::connect(fx.gateway.unix_socket()).await?;
        let (status, body) = exchange(
            stream,
            b"GET /user?x=1 HTTP/1.1\r\nHost: api.example.test\r\n\
              Authorization: token PLACEHOLDER-sess-token\r\nConnection: close\r\n\r\n",
        )
        .await?;
        assert_eq!(status, 200);
        assert!(body.contains("upstream-ok"), "{body}");
        let seen = fx.seen.lock().expect("lock").clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, "/user?x=1");
        assert_eq!(seen[0].authorization.as_deref(), Some("token REAL"));
        Ok(())
    }

    /// Review-3 S-H4: another session that reaches this socket must not use its credential
    /// routes or its proxy without the session token.
    #[tokio::test]
    async fn the_unix_door_needs_the_session_token_for_credentials_and_tunnels() -> Result<()> {
        let fx = start(Some(Arc::new(AllowHosts(vec!["127.0.0.1"])))).await?;
        for auth in [
            "",
            "Authorization: token PLACEHOLDER\r\n",
            "Authorization: token PLACEHOLDER-other-token\r\n",
            "Authorization: Basic eDp3cm9uZw==\r\n",
        ] {
            let stream = UnixStream::connect(fx.gateway.unix_socket()).await?;
            let (status, body) = exchange(
                stream,
                format!(
                    "GET /user HTTP/1.1\r\nHost: api.example.test\r\n{auth}Connection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
            assert_eq!(status, 403, "{auth}: {body}");
            assert!(body.contains("token"), "{body}");
        }
        assert!(
            fx.seen.lock().expect("lock").is_empty(),
            "no request without the token reaches the upstream"
        );

        // The token as the password of a Basic credential (git's form) or in
        // Proxy-Authorization is accepted.
        let basic = base64::engine::general_purpose::STANDARD.encode("x-access-token:sess-token");
        let proxy = base64::engine::general_purpose::STANDARD.encode("bot-swarm:sess-token");
        for auth in [
            format!("Authorization: Basic {basic}\r\n"),
            format!("Proxy-Authorization: Basic {proxy}\r\n"),
        ] {
            let stream = UnixStream::connect(fx.gateway.unix_socket()).await?;
            let (status, body) = exchange(
                stream,
                format!(
                    "GET /user HTTP/1.1\r\nHost: api.example.test\r\n{auth}Connection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
            assert_eq!(status, 200, "{auth}: {body}");
        }

        // A tunnel on the Unix door needs the token as on the TCP door.
        let upstream_addr = fx.upstream_base.trim_start_matches("http://").to_owned();
        let stream = UnixStream::connect(fx.gateway.unix_socket()).await?;
        let (status, _) = exchange(
            stream,
            format!("CONNECT {upstream_addr} HTTP/1.1\r\nHost: {upstream_addr}\r\n\r\n").as_bytes(),
        )
        .await?;
        assert_eq!(status, 407);
        let mut tunnel = UnixStream::connect(fx.gateway.unix_socket()).await?;
        tunnel
            .write_all(
                format!(
                    "CONNECT {upstream_addr} HTTP/1.1\r\nHost: {upstream_addr}\r\n\
                     Proxy-Authorization: Basic {proxy}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
        let mut head = [0u8; 256];
        let n = tunnel.read(&mut head).await?;
        assert!(
            String::from_utf8_lossy(&head[..n]).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&head[..n])
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_host_without_a_route_and_a_rule_miss_are_refused() -> Result<()> {
        let fx = start(None).await?;
        let stream = UnixStream::connect(fx.gateway.unix_socket()).await?;
        let (status, body) = exchange(
            stream,
            b"GET / HTTP/1.1\r\nHost: evil.example.test\r\nConnection: close\r\n\r\n",
        )
        .await?;
        assert_eq!(status, 403);
        assert!(body.contains("not available"), "{body}");

        // The route allows only GET under /repos/, and it adds no credential.
        for (request, want) in [
            (&b"GET /repos/a HTTP/1.1\r\nHost: limited.example.test\r\nAuthorization: token P\r\nConnection: close\r\n\r\n"[..], 200),
            (&b"DELETE /repos/a HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 403),
            (&b"GET /user HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 403),
            (&b"GET /repos/a HTTP/1.1\r\nHost: limited.example.test:8443\r\nConnection: close\r\n\r\n"[..], 403),
            // Review-3 S-M7: dot segments cannot climb out of the allowed prefix.
            (&b"GET /repos/x/../../admin HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 400),
            (&b"GET /repos/%2e%2e/admin HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 400),
            (&b"GET /repos/x/.%2E/%2E./admin HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 400),
            (&b"GET /repos/..%2Fadmin HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 400),
            (&b"GET /repos/..;/admin HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 400),
            (&b"GET /repos/./a HTTP/1.1\r\nHost: limited.example.test\r\nConnection: close\r\n\r\n"[..], 400),
        ] {
            let stream = UnixStream::connect(fx.gateway.unix_socket()).await?;
            let (status, _) = exchange(stream, request).await?;
            assert_eq!(status, want, "{}", String::from_utf8_lossy(request));
        }
        let seen = fx.seen.lock().expect("lock").clone();
        assert_eq!(
            seen.len(),
            1,
            "only the allowed request reaches the upstream"
        );
        assert_eq!(seen[0].authorization, None, "the placeholder is removed");
        Ok(())
    }

    #[tokio::test]
    async fn the_url_form_needs_the_session_token_and_streams_a_large_body() -> Result<()> {
        let fx = start(None).await?;
        let addr = fx.gateway.tcp_addr().expect("tcp door");
        let client = reqwest::Client::builder().no_proxy().build()?;

        let wrong = client
            .get(format!(
                "http://{addr}/other-token/https/api.example.test/user"
            ))
            .send()
            .await?;
        assert_eq!(wrong.status(), 404);
        assert!(fx.seen.lock().expect("lock").is_empty());

        // Larger than the buffer limit, so the gateway streams it.
        let big = vec![7u8; (BUFFER_LIMIT_BYTES as usize) + 1024 * 1024];
        let answer = client
            .post(format!(
                "http://{addr}/sess-token/https/api.example.test/repo.git/git-receive-pack"
            ))
            .basic_auth("x-access-token", Some("PLACEHOLDER"))
            .body(big.clone())
            .send()
            .await?;
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.text().await?, "upstream-ok");
        let seen = fx.seen.lock().expect("lock").clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/repo.git/git-receive-pack");
        assert_eq!(seen[0].body_len, big.len());
        assert_eq!(seen[0].authorization.as_deref(), Some("token REAL"));
        Ok(())
    }

    #[tokio::test]
    async fn the_proxy_forms_check_the_token_and_the_host() -> Result<()> {
        // Proxy mode off: both proxy forms are closed.
        let closed = start(None).await?;
        let addr = closed.gateway.tcp_addr().expect("tcp door");
        let (status, _) = exchange(
            TcpStream::connect(addr).await?,
            b"CONNECT localhost:1 HTTP/1.1\r\nHost: localhost:1\r\n\r\n",
        )
        .await?;
        assert_eq!(status, 403);

        let fx = start(Some(Arc::new(AllowHosts(vec!["127.0.0.1"])))).await?;
        let addr = fx.gateway.tcp_addr().expect("tcp door");
        let upstream_addr = fx.upstream_base.trim_start_matches("http://").to_owned();
        let good = base64::engine::general_purpose::STANDARD.encode("bot-swarm:sess-token");
        let bad = base64::engine::general_purpose::STANDARD.encode("bot-swarm:nope");

        // No token and a wrong token: 407.
        for auth in [
            String::new(),
            format!("Proxy-Authorization: Basic {bad}\r\n"),
        ] {
            let (status, _) = exchange(
                TcpStream::connect(addr).await?,
                format!("CONNECT {upstream_addr} HTTP/1.1\r\nHost: {upstream_addr}\r\n{auth}\r\n")
                    .as_bytes(),
            )
            .await?;
            assert_eq!(status, 407);
        }
        // A host that is not allowed: 403.
        let (status, body) = exchange(
            TcpStream::connect(addr).await?,
            format!(
                "CONNECT blocked.example.test:443 HTTP/1.1\r\nHost: blocked.example.test:443\r\n\
                 Proxy-Authorization: Basic {good}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
        assert_eq!(status, 403);
        assert!(body.contains("access.request"), "{body}");

        // An allowed host: the tunnel carries a plain HTTP exchange end to end.
        let mut tunnel = TcpStream::connect(addr).await?;
        tunnel
            .write_all(
                format!(
                    "CONNECT {upstream_addr} HTTP/1.1\r\nHost: {upstream_addr}\r\n\
                     Proxy-Authorization: Basic {good}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
        let mut head = [0u8; 256];
        let n = tunnel.read(&mut head).await?;
        assert!(
            String::from_utf8_lossy(&head[..n]).starts_with("HTTP/1.1 200"),
            "{}",
            String::from_utf8_lossy(&head[..n])
        );
        let (status, body) = exchange(
            tunnel,
            b"GET /through-tunnel HTTP/1.1\r\nHost: x\r\nAuthorization: token MINE\r\nConnection: close\r\n\r\n",
        )
        .await?;
        assert_eq!(status, 200);
        assert!(body.contains("upstream-ok"));

        // A plain HTTP proxy request to an allowed host.
        let (status, _) = exchange(
            TcpStream::connect(addr).await?,
            format!(
                "GET http://{upstream_addr}/plain HTTP/1.1\r\nHost: {upstream_addr}\r\n\
                 Proxy-Authorization: Basic {good}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
        assert_eq!(status, 200);

        let seen = fx.seen.lock().expect("lock").clone();
        let paths: Vec<&str> = seen.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, vec!["/through-tunnel", "/plain"]);
        // The proxy forms never touch a credential: the agent's own header passes unchanged.
        assert_eq!(seen[0].authorization.as_deref(), Some("token MINE"));
        Ok(())
    }

    #[test]
    fn request_paths_with_dot_segments_are_refused() {
        for bad in [
            "/repos/../admin",
            "/repos/a/..",
            "/repos/./a",
            "/repos/%2e%2E/admin",
            "/repos/%2E/a",
            "/repos/..%2fadmin",
            "/repos/..%5cadmin",
            "/repos\\..\\admin",
            "/repos/..;x=1/admin",
        ] {
            assert_eq!(normalized_request_path(bad), None, "{bad}");
        }
        assert_eq!(
            normalized_request_path("/repos/a/b.c/.../x%2Fy").as_deref(),
            Some("/repos/a/b.c/.../x%2Fy")
        );
        assert_eq!(
            normalized_request_path("/repos/a b").as_deref(),
            Some("/repos/a%20b")
        );
    }

    #[test]
    fn authorization_values_and_host_parsing() {
        assert_eq!(token_authorization("t").as_str(), "token t");
        assert_eq!(bearer_authorization("t").as_str(), "Bearer t");
        assert_eq!(basic_authorization("u", "p").as_str(), "Basic dTpw");
        assert_eq!(split_host_port("a.b:22", 443), Some(("a.b".to_owned(), 22)));
        assert_eq!(split_host_port("a.b", 443), Some(("a.b".to_owned(), 443)));
        assert_eq!(
            split_host_port("[::1]:8080", 443),
            Some(("::1".to_owned(), 8080))
        );
        assert_eq!(split_host_port("user@a.b", 443), None);
        assert!(host_matches("*.example.com", "a.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
        assert!(!host_matches("*.example.com", "badexample.com"));
    }
}
