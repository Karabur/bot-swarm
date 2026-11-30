//! Credential-injecting HTTP client and localhost gateway proxy (`SEC-U3`, `SEC-S1`).
//!
//! Resolves `{{BS_SECRET:<name>:<token>}}` placeholders in-memory strictly after verifying
//! `SinkTarget::HttpsDomain(host)` against the active session lease, ensuring raw secrets never
//! appear in CLI arguments, environment variables, or unredacted responses.

use crate::leases::SecretLeaseManager;
use crate::scrubber::SecretScrubber;
use crate::store::{SinkTarget, VaultError};
use axum::body::{to_bytes, Body};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use bs_proto::SessionId;
use rand::rngs::OsRng;
use rand::RngCore;
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;
use zeroize::Zeroizing;

/// Header carrying the per-session bearer token for the localhost credential gateway.
pub const HEADER_SESSION_AUTH: &str = "x-bs-session-auth";

const PLACEHOLDER_PREFIX: &str = "{{BS_SECRET:";
const PLACEHOLDER_SUFFIX: &str = "}}";
const MAX_GATEWAY_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Object-safe boxed future returned by [`HttpExchangeTransport::execute`].
pub type HttpBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Outbound HTTP request containing zero-trust `{{BS_SECRET:...}}` placeholders.
#[derive(Debug, Clone)]
pub struct OutgoingHttpRequest {
    /// HTTP verb (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, etc.).
    pub method: Method,
    /// Full target URL (e.g., `https://api.stripe.com/v1/charges`).
    pub url: String,
    /// Outgoing HTTP headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Optional request body bytes.
    pub body: Option<Vec<u8>>,
}

impl OutgoingHttpRequest {
    /// Creates an [`OutgoingHttpRequest`] with empty headers and no body.
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
        }
    }

    /// Appends a header pair to the request.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sets the request body bytes.
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }
}

/// Outbound HTTP request after secret placeholders have been resolved in memory.
#[derive(Debug)]
pub struct ResolvedHttpRequest {
    /// HTTP verb.
    pub method: Method,
    /// Target URL with any query/path placeholders resolved.
    pub url: Zeroizing<String>,
    /// Resolved HTTP headers (zeroized on drop).
    pub headers: Vec<(String, Zeroizing<String>)>,
    /// Resolved request body bytes (zeroized on drop).
    pub body: Option<Zeroizing<Vec<u8>>>,
}

/// Raw HTTP response returned by an [`HttpExchangeTransport`].
#[derive(Debug, Clone)]
pub struct RawHttpResponse {
    /// HTTP response status code.
    pub status: StatusCode,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

/// HTTP response returned from [`VaultHttpClient::send`] after configured scrubbing.
#[derive(Debug, Clone)]
pub struct ScrubbedHttpResponse {
    /// HTTP response status code.
    pub status: StatusCode,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

/// Pluggable upstream HTTP transport used by [`VaultHttpClient`].
pub trait HttpExchangeTransport: Send + Sync {
    /// Executes `req` against the upstream server and returns the raw response.
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>>;
}

/// Production [`HttpExchangeTransport`] backed by `reqwest::Client`.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Builds a `ReqwestTransport` with automatic HTTP redirects disabled so credentials
    /// cannot be forwarded to an unvalidated redirect target.
    pub fn new() -> Result<Self, VaultError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| VaultError::HttpTransport(err.to_string()))?;
        Ok(Self { client })
    }

    /// Wraps an existing `reqwest::Client`.
    pub fn from_client(client: reqwest::Client) -> Self {
        Self { client }
    }
}

impl HttpExchangeTransport for ReqwestTransport {
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
        Box::pin(async move {
            let mut builder = self.client.request(req.method.clone(), req.url.as_str());
            for (name, val) in &req.headers {
                builder = builder.header(name.as_str(), val.as_str());
            }
            if let Some(body) = &req.body {
                builder = builder.body(body.as_slice().to_vec());
            }

            let resp = builder
                .send()
                .await
                .map_err(|err| VaultError::HttpTransport(err.to_string()))?;

            let status = resp.status();
            let headers = resp
                .headers()
                .iter()
                .map(|(k, v)| {
                    (
                        k.as_str().to_owned(),
                        v.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            let body = resp
                .bytes()
                .await
                .map_err(|err| VaultError::HttpTransport(err.to_string()))?
                .to_vec();

            Ok(RawHttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

/// Configuration knobs for [`VaultHttpClient`].
#[derive(Debug, Clone)]
pub struct VaultHttpClientConfig {
    /// Allows `http://localhost` or `http://127.0.0.1` when substituting secrets in tests.
    pub allow_insecure_localhost_for_tests: bool,
    /// Scrubs transport error strings and non-2xx error response headers/bodies via [`SecretScrubber`].
    pub scrub_response_errors: bool,
}

impl Default for VaultHttpClientConfig {
    fn default() -> Self {
        Self {
            allow_insecure_localhost_for_tests: false,
            scrub_response_errors: true,
        }
    }
}

/// HTTP client that resolves `{{BS_SECRET:...}}` leases per destination domain and scrubs errors.
pub struct VaultHttpClient {
    leases: Arc<SecretLeaseManager>,
    scrubber: Arc<SecretScrubber>,
    transport: Arc<dyn HttpExchangeTransport>,
    config: VaultHttpClientConfig,
}

impl VaultHttpClient {
    /// Creates a [`VaultHttpClient`] with default production configuration (`HTTPS` required).
    pub fn new(
        leases: Arc<SecretLeaseManager>,
        scrubber: Arc<SecretScrubber>,
        transport: Arc<dyn HttpExchangeTransport>,
    ) -> Self {
        Self::with_config(leases, scrubber, transport, VaultHttpClientConfig::default())
    }

    /// Creates a [`VaultHttpClient`] with explicit [`VaultHttpClientConfig`].
    pub fn with_config(
        leases: Arc<SecretLeaseManager>,
        scrubber: Arc<SecretScrubber>,
        transport: Arc<dyn HttpExchangeTransport>,
        config: VaultHttpClientConfig,
    ) -> Self {
        Self {
            leases,
            scrubber,
            transport,
            config,
        }
    }

    /// Resolves placeholders in `req` for `session_id`, verifies destination domain policy,
    /// executes the upstream request, and scrubs error payloads if configured.
    pub async fn send(
        &self,
        session_id: &SessionId,
        req: OutgoingHttpRequest,
    ) -> Result<ScrubbedHttpResponse, VaultError> {
        let parsed =
            Url::parse(&req.url).map_err(|err| VaultError::InvalidHttpUrl(err.to_string()))?;
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| VaultError::InvalidHttpUrl("URL is missing a host".to_owned()))?
            .to_owned();

        let body_utf8 = req
            .body
            .as_deref()
            .map(std::str::from_utf8)
            .transpose()
            .map_err(|_| VaultError::InvalidHttpUrl("binary body check".to_owned()));

        let has_placeholders = contains_placeholder(&req.url)
            || req.headers.iter().any(|(_, v)| contains_placeholder(v))
            || match &body_utf8 {
                Ok(Some(text)) => contains_placeholder(text),
                Ok(None) => false,
                Err(_) => req
                    .body
                    .as_deref()
                    .is_some_and(contains_placeholder_bytes),
            };

        if has_placeholders {
            let scheme_ok = parsed.scheme().eq_ignore_ascii_case("https")
                || (self.config.allow_insecure_localhost_for_tests && is_localhost_host(&host));
            if !scheme_ok {
                return Err(VaultError::InsecureScheme(parsed.scheme().to_owned()));
            }
        }

        let sink = SinkTarget::HttpsDomain(host);
        let mut cache: HashMap<String, Zeroizing<String>> = HashMap::new();

        let resolved_url =
            substitute_str(&req.url, session_id, &sink, &self.leases, &mut cache)?;

        let mut resolved_headers = Vec::with_capacity(req.headers.len());
        for (name, value) in &req.headers {
            let resolved_val =
                substitute_str(value, session_id, &sink, &self.leases, &mut cache)?;
            resolved_headers.push((name.clone(), resolved_val));
        }

        let resolved_body = match req.body {
            Some(bytes) => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    if contains_placeholder(text) {
                        let replaced =
                            substitute_str(text, session_id, &sink, &self.leases, &mut cache)?;
                        Some(Zeroizing::new(replaced.as_bytes().to_vec()))
                    } else {
                        Some(Zeroizing::new(bytes))
                    }
                } else if contains_placeholder_bytes(&bytes) {
                    return Err(VaultError::InvalidHttpUrl(
                        "secret placeholders are only supported in UTF-8 request bodies".to_owned(),
                    ));
                } else {
                    Some(Zeroizing::new(bytes))
                }
            }
            None => None,
        };

        let resolved_req = ResolvedHttpRequest {
            method: req.method,
            url: resolved_url,
            headers: resolved_headers,
            body: resolved_body,
        };

        let raw_resp = match self.transport.execute(resolved_req).await {
            Ok(resp) => resp,
            Err(err) => {
                if self.config.scrub_response_errors {
                    let scrubbed_msg = self.scrubber.scrub_str(&err.to_string());
                    return Err(VaultError::HttpTransport(scrubbed_msg));
                }
                return Err(err);
            }
        };

        if self.config.scrub_response_errors && !raw_resp.status.is_success() {
            let scrubbed_headers = raw_resp
                .headers
                .into_iter()
                .map(|(k, v)| (k, self.scrubber.scrub_str(&v)))
                .collect();
            let scrubbed_body = self.scrubber.scrub_bytes(&raw_resp.body);
            return Ok(ScrubbedHttpResponse {
                status: raw_resp.status,
                headers: scrubbed_headers,
                body: scrubbed_body,
            });
        }

        Ok(ScrubbedHttpResponse {
            status: raw_resp.status,
            headers: raw_resp.headers,
            body: raw_resp.body,
        })
    }
}

fn is_localhost_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

fn contains_placeholder(input: &str) -> bool {
    let mut rest = input;
    while let Some(idx) = rest.find(PLACEHOLDER_PREFIX) {
        let after_prefix = &rest[idx + PLACEHOLDER_PREFIX.len()..];
        if let Some(end_idx) = after_prefix.find(PLACEHOLDER_SUFFIX) {
            let inner = &after_prefix[..end_idx];
            if let Some((name, token)) = inner.split_once(':') {
                if !name.is_empty() && !token.is_empty() {
                    return true;
                }
            }
        }
        rest = after_prefix;
    }
    false
}

fn contains_placeholder_bytes(input: &[u8]) -> bool {
    input
        .windows(PLACEHOLDER_PREFIX.len())
        .any(|w| w == PLACEHOLDER_PREFIX.as_bytes())
}

fn substitute_str(
    input: &str,
    session_id: &SessionId,
    sink: &SinkTarget,
    leases: &SecretLeaseManager,
    cache: &mut HashMap<String, Zeroizing<String>>,
) -> Result<Zeroizing<String>, VaultError> {
    if !contains_placeholder(input) {
        return Ok(Zeroizing::new(input.to_owned()));
    }

    let mut out = Zeroizing::new(String::with_capacity(input.len()));
    let mut rest = input;

    while let Some(idx) = rest.find(PLACEHOLDER_PREFIX) {
        out.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + PLACEHOLDER_PREFIX.len()..];
        if let Some(end_idx) = after_prefix.find(PLACEHOLDER_SUFFIX) {
            let inner = &after_prefix[..end_idx];
            if let Some((name, token)) = inner.split_once(':') {
                if !name.is_empty() && !token.is_empty() {
                    let full_len = PLACEHOLDER_PREFIX.len() + end_idx + PLACEHOLDER_SUFFIX.len();
                    let full_placeholder = &rest[idx..idx + full_len];

                    if let Some(secret) = cache.get(full_placeholder) {
                        out.push_str(secret.as_str());
                    } else {
                        let secret = leases.resolve_for_sink(full_placeholder, session_id, sink)?;
                        out.push_str(secret.as_str());
                        cache.insert(full_placeholder.to_owned(), secret);
                    }

                    rest = &after_prefix[end_idx + PLACEHOLDER_SUFFIX.len()..];
                    continue;
                }
            }
        }

        out.push_str(PLACEHOLDER_PREFIX);
        rest = after_prefix;
    }

    out.push_str(rest);
    Ok(out)
}

/// Shared state for the localhost credential-injecting HTTP gateway (`axum::Router`).
#[derive(Clone)]
pub struct CredentialGatewayState {
    http_client: Arc<VaultHttpClient>,
    scrubber: Arc<SecretScrubber>,
    sessions: Arc<RwLock<HashMap<SessionId, Zeroizing<String>>>>,
}

impl CredentialGatewayState {
    /// Creates gateway state backed by `http_client` and `scrubber`.
    pub fn new(http_client: Arc<VaultHttpClient>, scrubber: Arc<SecretScrubber>) -> Self {
        Self {
            http_client,
            scrubber,
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Generates and registers a random per-session `X-BS-Session-Auth` bearer token.
    pub fn register_session_token(
        &self,
        session_id: &SessionId,
    ) -> Result<Zeroizing<String>, VaultError> {
        let mut bytes = [0u8; 16];
        OsRng.fill_bytes(&mut bytes);
        let token = Zeroizing::new(hex::encode(bytes));
        let mut guard = self.sessions.write().map_err(|_| VaultError::LockPoisoned)?;
        guard.insert(session_id.clone(), token.clone());
        Ok(token)
    }

    /// Revokes the gateway auth token bound to `session_id`.
    pub fn revoke_session_token(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.sessions.write() {
            guard.remove(session_id);
        }
    }

    fn authenticate_token(&self, presented: &str) -> Result<Option<SessionId>, VaultError> {
        let guard = self.sessions.read().map_err(|_| VaultError::LockPoisoned)?;
        for (session_id, expected) in guard.iter() {
            if constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
                return Ok(Some(session_id.clone()));
            }
        }
        Ok(None)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Builds the Axum router handling `/proxy/https/*rest` credential injection requests.
pub fn credential_gateway_router(state: CredentialGatewayState) -> Router {
    Router::new()
        .route("/proxy/https/*rest", any(handle_proxy_https))
        .with_state(state)
}

async fn handle_proxy_https(
    State(state): State<CredentialGatewayState>,
    AxumPath(rest): AxumPath<String>,
    req: Request,
) -> Response {
    let Some(presented_auth) = req
        .headers()
        .get(HEADER_SESSION_AUTH)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
    else {
        return (StatusCode::UNAUTHORIZED, "missing X-BS-Session-Auth header").into_response();
    };

    let session_id = match state.authenticate_token(presented_auth) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return (StatusCode::UNAUTHORIZED, "invalid X-BS-Session-Auth token").into_response();
        }
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "gateway lock error").into_response();
        }
    };

    let target_url = match build_target_https_url(&rest, req.uri().query()) {
        Ok(url) => url,
        Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
    };

    let (parts, body) = req.into_parts();
    let mut forwarded_headers = Vec::new();
    for (name, value) in &parts.headers {
        let lower = name.as_str();
        if lower.eq_ignore_ascii_case(HEADER_SESSION_AUTH)
            || lower.eq_ignore_ascii_case("host")
            || lower.eq_ignore_ascii_case("connection")
            || lower.eq_ignore_ascii_case("content-length")
            || lower.eq_ignore_ascii_case("transfer-encoding")
        {
            continue;
        }
        if let Ok(val_str) = value.to_str() {
            forwarded_headers.push((lower.to_owned(), val_str.to_owned()));
        }
    }

    let body_bytes = match to_bytes(body, MAX_GATEWAY_BODY_BYTES).await {
        Ok(b) => b.to_vec(),
        Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response(),
    };

    let outgoing = OutgoingHttpRequest {
        method: parts.method,
        url: target_url,
        headers: forwarded_headers,
        body: if body_bytes.is_empty() {
            None
        } else {
            Some(body_bytes)
        },
    };

    let upstream = match state.http_client.send(&session_id, outgoing).await {
        Ok(resp) => resp,
        Err(err) => return map_vault_error_response(&state.scrubber, err),
    };

    let scrubbed_body = state.scrubber.scrub_bytes(&upstream.body);
    let mut builder = Response::builder().status(upstream.status);
    if let Some(headers_mut) = builder.headers_mut() {
        for (name, val) in upstream.headers {
            if name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("transfer-encoding")
            {
                continue;
            }
            let scrubbed_val = state.scrubber.scrub_str(&val);
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(&scrubbed_val),
            ) {
                headers_mut.append(hn, hv);
            }
        }
    }

    builder
        .body(Body::from(scrubbed_body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn build_target_https_url(rest: &str, query: Option<&str>) -> Result<String, &'static str> {
    let trimmed = rest.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err("missing target host in proxy path");
    }

    let authority = trimmed.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid target authority in proxy path");
    }

    let candidate = match query {
        Some(q) if !q.is_empty() => format!("https://{trimmed}?{q}"),
        _ => format!("https://{trimmed}"),
    };

    let parsed = Url::parse(&candidate).map_err(|_| "malformed target HTTPS URL")?;
    if !parsed.scheme().eq_ignore_ascii_case("https") || parsed.host_str().is_none() {
        return Err("proxy target must be a valid HTTPS host");
    }

    Ok(candidate)
}

fn map_vault_error_response(scrubber: &SecretScrubber, err: VaultError) -> Response {
    let status = match &err {
        VaultError::DomainNotAllowed { .. }
        | VaultError::SinkNotAllowed { .. }
        | VaultError::SessionMismatch(_)
        | VaultError::LeaseNotFound
        | VaultError::LeaseExpired => StatusCode::FORBIDDEN,
        VaultError::InvalidHttpUrl(_) | VaultError::InsecureScheme(_) => StatusCode::BAD_REQUEST,
        VaultError::HttpTransport(_) => StatusCode::BAD_GATEWAY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let msg = scrubber.scrub_str(&err.to_string());
    (status, msg).into_response()
}

/// Ephemeral localhost TCP server serving [`credential_gateway_router`] on `127.0.0.1:<port>`.
pub struct CredentialGatewayServer {
    local_addr: SocketAddr,
    task: Option<JoinHandle<()>>,
}

impl CredentialGatewayServer {
    /// Binds an ephemeral `127.0.0.1:0` listener and spawns the Axum gateway server.
    pub async fn bind_ephemeral(state: CredentialGatewayState) -> Result<Self, VaultError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|err| VaultError::HttpTransport(format!("gateway bind failed: {err}")))?;
        let local_addr = listener
            .local_addr()
            .map_err(|err| VaultError::HttpTransport(format!("gateway local_addr failed: {err}")))?;

        let app = credential_gateway_router(state);
        let task = tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, app).await {
                tracing::debug!(error = %err, "credential gateway server exited");
            }
        });

        tracing::debug!(addr = %local_addr, "started credential gateway server");
        Ok(Self {
            local_addr,
            task: Some(task),
        })
    }

    /// Returns the bound localhost socket address (`127.0.0.1:<port>`).
    pub fn addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the base HTTP URL (`http://127.0.0.1:<port>`) for local CLI requests.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    /// Stops the background gateway server task.
    pub fn shutdown(mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for CredentialGatewayServer {
    fn drop(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

/// Helper verifying [`HeaderMap`] contains no raw secrets (useful in diagnostics/tests).
pub fn header_map_has_secret_placeholder(headers: &HeaderMap) -> bool {
    headers
        .values()
        .filter_map(|v| v.to_str().ok())
        .any(contains_placeholder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{InMemorySecretStore, SecretSinkPolicy, SecretStore};
    use anyhow::Result;
    use std::sync::Mutex;
    use std::time::Duration;
    use tower::ServiceExt;

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: Method,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    }

    #[derive(Default)]
    struct MockHttpTransport {
        recorded: Mutex<Vec<RecordedRequest>>,
        echo_auth_in_body: bool,
    }

    impl MockHttpTransport {
        fn new(echo_auth_in_body: bool) -> Self {
            Self {
                recorded: Mutex::new(Vec::new()),
                echo_auth_in_body,
            }
        }

        fn calls(&self) -> Vec<RecordedRequest> {
            self.recorded
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }
    }

    impl HttpExchangeTransport for MockHttpTransport {
        fn execute<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
            let echo = self.echo_auth_in_body;
            Box::pin(async move {
                let recorded = RecordedRequest {
                    method: req.method,
                    url: req.url.as_str().to_owned(),
                    headers: req
                        .headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_str().to_owned()))
                        .collect(),
                    body: req.body.as_ref().map(|b| b.as_slice().to_vec()),
                };

                if let Ok(mut guard) = self.recorded.lock() {
                    guard.push(recorded.clone());
                }

                let body = if echo {
                    let auth = recorded
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("");
                    format!("echoed_auth={auth}").into_bytes()
                } else {
                    b"{\"ok\":true}".to_vec()
                };

                Ok(RawHttpResponse {
                    status: StatusCode::OK,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body,
                })
            })
        }
    }

    struct TestFixture {
        session_id: SessionId,
        lease_placeholder: String,
        transport: Arc<MockHttpTransport>,
        client: Arc<VaultHttpClient>,
        gateway_state: CredentialGatewayState,
        session_auth_token: Zeroizing<String>,
    }

    fn setup_fixture(echo_auth_in_body: bool) -> Result<TestFixture> {
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe", Zeroizing::new("sk_live_test123456".to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);

        let session_id = SessionId::new_ulid();
        let policy = SecretSinkPolicy {
            allowed_domains: vec!["api.stripe.com".to_owned()],
            allow_sudo_askpass: false,
            allow_ssh_key: false,
            require_per_use_approval: false,
        };
        let lease = leases.mint_lease(&session_id, "stripe", policy, Duration::from_secs(60))?;
        let transport = Arc::new(MockHttpTransport::new(echo_auth_in_body));
        let client = Arc::new(VaultHttpClient::new(
            leases,
            Arc::clone(&scrubber),
            transport.clone(),
        ));
        let gateway_state = CredentialGatewayState::new(Arc::clone(&client), scrubber);
        let session_auth_token = gateway_state.register_session_token(&session_id)?;

        Ok(TestFixture {
            session_id,
            lease_placeholder: lease.into_inner(),
            transport,
            client,
            gateway_state,
            session_auth_token,
        })
    }

    #[tokio::test]
    async fn gateway_injects_secret_for_allowed_domain_strips_auth_and_scrubs_echo() -> Result<()> {
        let fx = setup_fixture(true)?;
        let app = credential_gateway_router(fx.gateway_state);

        let req = Request::builder()
            .method(Method::POST)
            .uri("/proxy/https/api.stripe.com/v1/charges?expand=source")
            .header(HEADER_SESSION_AUTH, fx.session_auth_token.as_str())
            .header(
                "authorization",
                format!("Bearer {}", fx.lease_placeholder),
            )
            .header("x-custom-secret", fx.lease_placeholder.as_str())
            .body(Body::from(format!("token={}", fx.lease_placeholder)))?;

        let resp = app.oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::OK);

        let body_bytes = to_bytes(resp.into_body(), 1024 * 1024).await?;
        let body_str = String::from_utf8(body_bytes.to_vec())?;
        assert!(
            !body_str.contains("sk_live_test123456"),
            "echoed secret leaked in gateway response: {body_str}"
        );
        assert_eq!(body_str, "echoed_auth=Bearer <REDACTED:stripe>");

        let calls = fx.transport.calls();
        assert_eq!(calls.len(), 1);
        let recorded = &calls[0];
        assert_eq!(recorded.method, Method::POST);
        assert_eq!(
            recorded.url,
            "https://api.stripe.com/v1/charges?expand=source"
        );
        assert!(
            !recorded
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(HEADER_SESSION_AUTH)),
            "X-BS-Session-Auth must be stripped before forwarding"
        );
        assert!(recorded
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk_live_test123456"));
        assert!(recorded
            .headers
            .iter()
            .any(|(k, v)| k == "x-custom-secret" && v == "sk_live_test123456"));
        assert_eq!(
            recorded.body.as_deref(),
            Some(b"token=sk_live_test123456".as_slice())
        );

        Ok(())
    }

    #[tokio::test]
    async fn gateway_rejects_disallowed_domain_with_403_and_zero_upstream_calls() -> Result<()> {
        let fx = setup_fixture(false)?;
        let app = credential_gateway_router(fx.gateway_state);

        let req = Request::builder()
            .method(Method::GET)
            .uri("/proxy/https/evil.com/steal")
            .header(HEADER_SESSION_AUTH, fx.session_auth_token.as_str())
            .header(
                "authorization",
                format!("Bearer {}", fx.lease_placeholder),
            )
            .body(Body::empty())?;

        let resp = app.oneshot(req).await?;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(fx.transport.calls().len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn gateway_rejects_missing_or_wrong_session_auth_with_401() -> Result<()> {
        let fx = setup_fixture(false)?;
        let app = credential_gateway_router(fx.gateway_state);

        let missing_req = Request::builder()
            .method(Method::GET)
            .uri("/proxy/https/api.stripe.com/v1/charges")
            .header(
                "authorization",
                format!("Bearer {}", fx.lease_placeholder),
            )
            .body(Body::empty())?;
        let missing_resp = app.clone().oneshot(missing_req).await?;
        assert_eq!(missing_resp.status(), StatusCode::UNAUTHORIZED);

        let wrong_req = Request::builder()
            .method(Method::GET)
            .uri("/proxy/https/api.stripe.com/v1/charges")
            .header(HEADER_SESSION_AUTH, "wrong_token_value")
            .header(
                "authorization",
                format!("Bearer {}", fx.lease_placeholder),
            )
            .body(Body::empty())?;
        let wrong_resp = app.oneshot(wrong_req).await?;
        assert_eq!(wrong_resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(fx.transport.calls().len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn vault_http_client_rejects_non_https_when_substituting_secret() -> Result<()> {
        let fx = setup_fixture(false)?;

        let req = OutgoingHttpRequest::new(Method::GET, "http://api.stripe.com/v1/charges")
            .with_header("authorization", format!("Bearer {}", fx.lease_placeholder));

        let err = fx.client.send(&fx.session_id, req).await;
        assert!(
            matches!(err, Err(VaultError::InsecureScheme(ref s)) if s == "http"),
            "expected InsecureScheme(http), got {err:?}"
        );
        assert_eq!(fx.transport.calls().len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn vault_http_client_allows_non_secret_http_and_scrubs_transport_errors() -> Result<()> {
        struct FailingTransport;
        impl HttpExchangeTransport for FailingTransport {
            fn execute<'a>(
                &'a self,
                _req: ResolvedHttpRequest,
            ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
                Box::pin(async move {
                    Err(VaultError::HttpTransport(
                        "upstream failed with sk_live_test123456".to_owned(),
                    ))
                })
            }
        }

        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe", Zeroizing::new("sk_live_test123456".to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
        let session_id = SessionId::new_ulid();
        let client = VaultHttpClient::new(leases, scrubber, Arc::new(FailingTransport));

        let req = OutgoingHttpRequest::new(Method::GET, "http://example.com/health");
        let err = client.send(&session_id, req).await;
        match err {
            Err(VaultError::HttpTransport(msg)) => {
                assert!(!msg.contains("sk_live_test123456"));
                assert!(msg.contains("<REDACTED:stripe>"));
            }
            other => anyhow::bail!("expected scrubbed HttpTransport error, got {other:?}"),
        }
        Ok(())
    }
}
