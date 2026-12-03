//! Credential-injecting HTTP client and localhost gateway proxy (`SEC-U3`, `SEC-S1`).
//!
//! Resolves `{{BS_SECRET:<name>:<token>}}` placeholders in-memory strictly after verifying
//! `SinkTarget::HttpsDomain(host)` against the active session lease, ensuring raw secrets never
//! appear in CLI arguments, environment variables, or unredacted responses.

use crate::leases::SecretLeaseManager;
use crate::scrubber::{ChunkScrubber, SecretScrubber};
use crate::store::{SinkTarget, VaultError};
use crate::tracked::ScrubberSource;
use axum::body::{to_bytes, Body};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use bs_proto::SessionId;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use rand::rngs::OsRng;
use rand::{RngCore, TryRngCore};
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

/// Longest time [`ReqwestTransport`] waits to open a connection (TCP and TLS).
pub const DEFAULT_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Longest time [`ReqwestTransport`] waits for the next bytes of a response.
pub const DEFAULT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Longest time one [`VaultHttpClient::send`] exchange may take, body included.
pub const DEFAULT_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Largest response body [`VaultHttpClient::send`] reads by default (16 MiB). A longer body
/// fails the request instead of being buffered.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

fn response_too_large(limit: usize) -> VaultError {
    VaultError::HttpTransport(format!("the response body is larger than {limit} bytes"))
}

/// The `content-length` header of `headers`, if any.
fn declared_content_length(headers: &[(String, String)]) -> Option<u64> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse().ok())
}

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

/// Response body delivered as a stream of byte chunks.
pub type HttpByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, VaultError>> + Send>>;

/// Raw HTTP response whose body arrives as a stream ([`HttpExchangeTransport::execute_streaming`]).
pub struct RawHttpStreamResponse {
    /// HTTP response status code.
    pub status: StatusCode,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body chunks in arrival order.
    pub body: HttpByteStream,
}

/// HTTP response returned from [`VaultHttpClient::send_streaming`].
///
/// For a non-2xx status the body is read in full (up to a limit), scrubbed, and delivered as one
/// chunk. Stream errors are scrubbed. A 2xx body is scrubbed as it streams when the request
/// carried a resolved secret, and passed through unchanged otherwise.
pub struct StreamingHttpResponse {
    /// HTTP response status code.
    pub status: StatusCode,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body chunks in arrival order.
    pub body: HttpByteStream,
}

impl std::fmt::Debug for StreamingHttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingHttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

impl StreamingHttpResponse {
    /// Reads the whole body into memory.
    pub async fn collect_body(mut self) -> Result<Vec<u8>, VaultError> {
        let mut out = Vec::new();
        while let Some(chunk) = self.body.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    /// Returns the value of the first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Pluggable upstream HTTP transport used by [`VaultHttpClient`].
pub trait HttpExchangeTransport: Send + Sync {
    /// Executes `req` against the upstream server and returns the raw response.
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>>;

    /// Executes `req` and returns the body as a stream of chunks as they arrive.
    ///
    /// The default implementation buffers the whole body with [`Self::execute`] and yields it as
    /// one chunk. Transports that can stream override it.
    fn execute_streaming<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpStreamResponse, VaultError>> {
        Box::pin(async move {
            let raw = self.execute(req).await?;
            let body: HttpByteStream = Box::pin(futures_util::stream::once(async move {
                Ok(Bytes::from(raw.body))
            }));
            Ok(RawHttpStreamResponse {
                status: raw.status,
                headers: raw.headers,
                body,
            })
        })
    }
}

/// Production [`HttpExchangeTransport`] backed by `reqwest::Client`.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Builds a `ReqwestTransport` with automatic HTTP redirects disabled so credentials
    /// cannot be forwarded to an unvalidated redirect target, and with a connect timeout
    /// ([`DEFAULT_CONNECT_TIMEOUT`]) and a read timeout ([`DEFAULT_READ_TIMEOUT`]) so a hung
    /// server cannot hold a request forever.
    pub fn new() -> Result<Self, VaultError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .read_timeout(DEFAULT_READ_TIMEOUT)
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
            // Read chunk by chunk with a hard cap, never the whole body on trust.
            let limit = DEFAULT_MAX_RESPONSE_BYTES;
            if resp.content_length().is_some_and(|len| len > limit as u64) {
                return Err(response_too_large(limit));
            }
            let mut resp = resp;
            let mut body = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|err| VaultError::HttpTransport(err.to_string()))?
            {
                if body.len() + chunk.len() > limit {
                    return Err(response_too_large(limit));
                }
                body.extend_from_slice(&chunk);
            }

            Ok(RawHttpResponse {
                status,
                headers,
                body,
            })
        })
    }

    fn execute_streaming<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpStreamResponse, VaultError>> {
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
            let body: HttpByteStream = Box::pin(
                resp.bytes_stream()
                    .map(|chunk| chunk.map_err(|err| VaultError::HttpTransport(err.to_string()))),
            );
            Ok(RawHttpStreamResponse {
                status,
                headers,
                body,
            })
        })
    }
}

/// Largest error body [`VaultHttpClient::send_streaming`] reads before it scrubs and returns it.
const MAX_STREAMING_ERROR_BODY_BYTES: usize = 1024 * 1024;

/// Configuration knobs for [`VaultHttpClient`].
#[derive(Debug, Clone)]
pub struct VaultHttpClientConfig {
    /// Allows `http://localhost` or `http://127.0.0.1` when substituting secrets in tests.
    pub allow_insecure_localhost_for_tests: bool,
    /// Scrubs transport error strings and non-2xx error response headers/bodies via [`SecretScrubber`].
    pub scrub_response_errors: bool,
    /// Longest time one [`VaultHttpClient::send`] exchange may take, body included, and the
    /// longest time [`VaultHttpClient::send_streaming`] waits for the response headers.
    pub request_timeout: std::time::Duration,
    /// Largest response body [`VaultHttpClient::send`] reads. The body is read as a stream
    /// and a longer one fails the request, so it is never buffered past this size.
    pub max_response_bytes: usize,
}

impl Default for VaultHttpClientConfig {
    fn default() -> Self {
        Self {
            allow_insecure_localhost_for_tests: false,
            scrub_response_errors: true,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }
}

/// HTTP client that resolves `{{BS_SECRET:...}}` leases per destination domain and scrubs errors.
pub struct VaultHttpClient {
    leases: Arc<SecretLeaseManager>,
    /// Read for every request, so secrets added after startup are scrubbed too.
    scrubber: Arc<dyn ScrubberSource>,
    transport: Arc<dyn HttpExchangeTransport>,
    config: VaultHttpClientConfig,
}

impl VaultHttpClient {
    /// Creates a [`VaultHttpClient`] with default production configuration (`HTTPS` required).
    pub fn new(
        leases: Arc<SecretLeaseManager>,
        scrubber: Arc<dyn ScrubberSource>,
        transport: Arc<dyn HttpExchangeTransport>,
    ) -> Self {
        Self::with_config(
            leases,
            scrubber,
            transport,
            VaultHttpClientConfig::default(),
        )
    }

    /// Creates a [`VaultHttpClient`] with explicit [`VaultHttpClientConfig`].
    pub fn with_config(
        leases: Arc<SecretLeaseManager>,
        scrubber: Arc<dyn ScrubberSource>,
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

    /// The scrubber for the secrets known now (the one this client uses for errors).
    pub fn current_scrubber(&self) -> Arc<SecretScrubber> {
        self.scrubber.current()
    }

    /// Resolves placeholders in `req` for `session_id`, verifies destination domain policy,
    /// executes the upstream request, and scrubs error payloads if configured.
    ///
    /// The answer to a request that carried a resolved secret is always scrubbed, 2xx included.
    /// Such a request asks for an uncompressed answer, and a compressed one fails the request.
    pub async fn send(
        &self,
        session_id: &SessionId,
        req: OutgoingHttpRequest,
    ) -> Result<ScrubbedHttpResponse, VaultError> {
        self.send_limited(session_id, req, self.config.max_response_bytes)
            .await
    }

    /// Like [`Self::send`], but reads at most `max_body_bytes` of the response body (and
    /// never more than [`VaultHttpClientConfig::max_response_bytes`]). The body is read as a
    /// stream; a longer one fails the request with [`VaultError::HttpTransport`].
    pub async fn send_limited(
        &self,
        session_id: &SessionId,
        req: OutgoingHttpRequest,
        max_body_bytes: usize,
    ) -> Result<ScrubbedHttpResponse, VaultError> {
        let (resolved_req, carried) = self.resolve(session_id, req)?;
        let limit = max_body_bytes.min(self.config.max_response_bytes);

        let exchange = async {
            let raw = self
                .transport
                .execute_streaming(resolved_req)
                .await
                .map_err(|err| self.scrub_error(err))?;
            if declared_content_length(&raw.headers).is_some_and(|len| len > limit as u64) {
                return Err(response_too_large(limit));
            }
            let mut stream = raw.body;
            let mut body = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|err| self.scrub_error(err))?;
                if body.len() + chunk.len() > limit {
                    return Err(response_too_large(limit));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(RawHttpResponse {
                status: raw.status,
                headers: raw.headers,
                body,
            })
        };
        let raw_resp = match tokio::time::timeout(self.config.request_timeout, exchange).await {
            Ok(result) => result?,
            Err(_) => return Err(self.timed_out()),
        };

        // Every answer to a request that carried a secret is scrubbed, 2xx included (S-M12): an
        // upstream may echo the credential in a success body too.
        if carried.is_some() && is_encoded(&raw_resp.headers) {
            return Err(encoded_answer());
        }
        if carried.is_some() || (self.config.scrub_response_errors && !raw_resp.status.is_success())
        {
            let scrubbers = self.answer_scrubbers(carried.as_ref());
            let scrubbed_headers = raw_resp
                .headers
                .into_iter()
                .map(|(k, v)| (k, scrub_all_str(&scrubbers, &v)))
                .collect();
            let scrubbed_body = scrub_all_bytes(&scrubbers, &raw_resp.body);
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

    /// Like [`Self::send`], but returns the response body as a stream of chunks (for example
    /// a provider's `text/event-stream` reply).
    ///
    /// Placeholders are resolved and the destination is checked exactly as in [`Self::send`].
    /// Transport and stream errors are scrubbed. For a non-2xx status the body is read (up to
    /// 1 MiB), scrubbed, and returned as one chunk. A 2xx answer to a request that carried a
    /// resolved secret is scrubbed chunk by chunk.
    pub async fn send_streaming(
        &self,
        session_id: &SessionId,
        req: OutgoingHttpRequest,
    ) -> Result<StreamingHttpResponse, VaultError> {
        let (resolved_req, carried) = self.resolve(session_id, req)?;

        let exchange = self.transport.execute_streaming(resolved_req);
        let raw_resp = match tokio::time::timeout(self.config.request_timeout, exchange).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(self.scrub_error(err)),
            Err(_) => return Err(self.timed_out()),
        };
        if carried.is_some() && is_encoded(&raw_resp.headers) {
            return Err(encoded_answer());
        }

        if !self.config.scrub_response_errors && carried.is_none() {
            return Ok(StreamingHttpResponse {
                status: raw_resp.status,
                headers: raw_resp.headers,
                body: raw_resp.body,
            });
        }

        if !raw_resp.status.is_success() {
            let mut body = raw_resp.body;
            let mut collected = Vec::new();
            while let Some(chunk) = body.next().await {
                match chunk {
                    Ok(bytes) => collected.extend_from_slice(&bytes),
                    Err(_) => break,
                }
                if collected.len() >= MAX_STREAMING_ERROR_BODY_BYTES {
                    collected.truncate(MAX_STREAMING_ERROR_BODY_BYTES);
                    break;
                }
            }
            let scrubbers = self.answer_scrubbers(carried.as_ref());
            let headers = raw_resp
                .headers
                .into_iter()
                .map(|(k, v)| (k, scrub_all_str(&scrubbers, &v)))
                .collect();
            let scrubbed = Bytes::from(scrub_all_bytes(&scrubbers, &collected));
            let body: HttpByteStream =
                Box::pin(futures_util::stream::once(async move { Ok(scrubbed) }));
            return Ok(StreamingHttpResponse {
                status: raw_resp.status,
                headers,
                body,
            });
        }

        let scrubber_source = Arc::clone(&self.scrubber);
        let scrub_errors = move |err: VaultError| {
            VaultError::HttpTransport(scrubber_source.current().scrub_str(&err.to_string()))
        };
        let Some(carried) = carried else {
            let body: HttpByteStream =
                Box::pin(raw_resp.body.map(move |chunk| chunk.map_err(&scrub_errors)));
            return Ok(StreamingHttpResponse {
                status: raw_resp.status,
                headers: raw_resp.headers,
                body,
            });
        };

        // A 2xx answer to a request that carried a secret is scrubbed as it streams (S-M12).
        let scrubbers = self.answer_scrubbers(Some(&carried));
        let headers = raw_resp
            .headers
            .into_iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("content-length"))
            .map(|(k, v)| (k, scrub_all_str(&scrubbers, &v)))
            .collect();
        let stages = Arc::new(std::sync::Mutex::new(
            scrubbers
                .into_iter()
                .map(ChunkScrubber::new)
                .collect::<Vec<_>>(),
        ));
        let tail = Arc::clone(&stages);
        let body: HttpByteStream = Box::pin(
            raw_resp
                .body
                .map(move |chunk| {
                    let chunk = chunk.map_err(&scrub_errors)?;
                    let mut stages = stages.lock().unwrap_or_else(|p| p.into_inner());
                    let mut data = chunk.to_vec();
                    for stage in stages.iter_mut() {
                        data = stage.push(&data);
                    }
                    Ok(Bytes::from(data))
                })
                .chain(futures_util::stream::once(async move {
                    let mut stages = tail.lock().unwrap_or_else(|p| p.into_inner());
                    let mut carry = Vec::new();
                    for stage in stages.iter_mut() {
                        let mut out = stage.push(&carry);
                        out.extend(stage.finish());
                        carry = out;
                    }
                    Ok(Bytes::from(carry))
                }))
                .filter(|chunk| {
                    futures_util::future::ready(!matches!(chunk, Ok(bytes) if bytes.is_empty()))
                }),
        );
        Ok(StreamingHttpResponse {
            status: raw_resp.status,
            headers,
            body,
        })
    }

    fn timed_out(&self) -> VaultError {
        VaultError::HttpTransport(format!(
            "the request took longer than {} ms",
            self.config.request_timeout.as_millis()
        ))
    }

    fn scrub_error(&self, err: VaultError) -> VaultError {
        if self.config.scrub_response_errors {
            VaultError::HttpTransport(self.scrubber.current().scrub_str(&err.to_string()))
        } else {
            err
        }
    }

    /// Resolves placeholders in `req` for `session_id` after checking the destination policy.
    /// Also returns a scrubber for the secret values that were put in, when there were any.
    fn resolve(
        &self,
        session_id: &SessionId,
        req: OutgoingHttpRequest,
    ) -> Result<(ResolvedHttpRequest, Option<Arc<SecretScrubber>>), VaultError> {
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
                Err(_) => req.body.as_deref().is_some_and(contains_placeholder_bytes),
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

        let resolved_url = substitute_str(&req.url, session_id, &sink, &self.leases, &mut cache)?;
        // The sink was checked on the URL with the placeholders. A secret value with `/`, `@`,
        // `#` or `?` could move the resolved URL to another host, so it must still name the
        // same destination.
        if !cache.is_empty() && !same_destination(&parsed, resolved_url.as_str()) {
            return Err(VaultError::InvalidHttpUrl(
                "a secret placeholder in the URL changes its destination; put it in the path, \
                 the query, a header or the body"
                    .to_owned(),
            ));
        }

        let mut resolved_headers = Vec::with_capacity(req.headers.len());
        for (name, value) in &req.headers {
            let resolved_val = substitute_str(value, session_id, &sink, &self.leases, &mut cache)?;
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

        let carried = if cache.is_empty() {
            None
        } else {
            // The answer is scrubbed, so it must come uncompressed (S-M12).
            resolved_headers.retain(|(name, _)| !name.eq_ignore_ascii_case("accept-encoding"));
            resolved_headers.push((
                "accept-encoding".to_owned(),
                Zeroizing::new("identity".to_owned()),
            ));
            let scrubber =
                SecretScrubber::from_secrets(cache.iter().map(|(placeholder, value)| {
                    let name = placeholder
                        .trim_start_matches(PLACEHOLDER_PREFIX)
                        .split(':')
                        .next()
                        .unwrap_or("secret")
                        .to_owned();
                    (name, value.clone())
                }))?;
            Some(Arc::new(scrubber))
        };

        Ok((
            ResolvedHttpRequest {
                method: req.method,
                url: resolved_url,
                headers: resolved_headers,
                body: resolved_body,
            },
            carried,
        ))
    }

    /// The scrubbers for the answer to a request: the vault's current one and, when the request
    /// carried resolved secrets, one for exactly those values (so they are redacted even if the
    /// vault scrubber does not know them).
    fn answer_scrubbers(&self, carried: Option<&Arc<SecretScrubber>>) -> Vec<Arc<SecretScrubber>> {
        std::iter::once(self.scrubber.current())
            .chain(carried.cloned())
            .collect()
    }
}

/// Scrubs `text` with every scrubber in turn.
fn scrub_all_str(scrubbers: &[Arc<SecretScrubber>], text: &str) -> String {
    scrubbers
        .iter()
        .fold(text.to_owned(), |text, scrubber| scrubber.scrub_str(&text))
}

/// Scrubs `bytes` with every scrubber in turn.
fn scrub_all_bytes(scrubbers: &[Arc<SecretScrubber>], bytes: &[u8]) -> Vec<u8> {
    scrubbers.iter().fold(bytes.to_vec(), |bytes, scrubber| {
        scrubber.scrub_bytes(&bytes)
    })
}

/// `true` when the response body is compressed (and so cannot be scrubbed).
fn is_encoded(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-encoding")
            && !value.trim().eq_ignore_ascii_case("identity")
    })
}

fn encoded_answer() -> VaultError {
    VaultError::HttpTransport(
        "the server sent a compressed answer to a request that carried a secret; it cannot be \
         checked for the secret"
            .to_owned(),
    )
}

/// `true` when `resolved` parses to the scheme, host and port of `checked`.
fn same_destination(checked: &Url, resolved: &str) -> bool {
    Url::parse(resolved).is_ok_and(|url| {
        url.scheme() == checked.scheme()
            && url.host_str() == checked.host_str()
            && url.port_or_known_default() == checked.port_or_known_default()
    })
}

fn is_localhost_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

pub(crate) fn contains_placeholder(input: &str) -> bool {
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

pub(crate) fn substitute_str(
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
        OsRng.unwrap_err().fill_bytes(&mut bytes);
        let token = Zeroizing::new(hex::encode(bytes));
        let mut guard = self
            .sessions
            .write()
            .map_err(|_| VaultError::LockPoisoned)?;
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
        .route("/proxy/https/{*rest}", any(handle_proxy_https))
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
        let local_addr = listener.local_addr().map_err(|err| {
            VaultError::HttpTransport(format!("gateway local_addr failed: {err}"))
        })?;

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
            self.recorded.lock().map(|g| g.clone()).unwrap_or_default()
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
            scrubber.clone(),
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
            .header("authorization", format!("Bearer {}", fx.lease_placeholder))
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
            .header("authorization", format!("Bearer {}", fx.lease_placeholder))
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
            .header("authorization", format!("Bearer {}", fx.lease_placeholder))
            .body(Body::empty())?;
        let missing_resp = app.clone().oneshot(missing_req).await?;
        assert_eq!(missing_resp.status(), StatusCode::UNAUTHORIZED);

        let wrong_req = Request::builder()
            .method(Method::GET)
            .uri("/proxy/https/api.stripe.com/v1/charges")
            .header(HEADER_SESSION_AUTH, "wrong_token_value")
            .header("authorization", format!("Bearer {}", fx.lease_placeholder))
            .body(Body::empty())?;
        let wrong_resp = app.oneshot(wrong_req).await?;
        assert_eq!(wrong_resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(fx.transport.calls().len(), 0);
        Ok(())
    }

    /// Streams the resolved `authorization` header back in small chunks, then fails mid-stream
    /// with an error that names the secret.
    struct ChunkedEchoTransport {
        status: StatusCode,
        seen_auth: Mutex<Vec<String>>,
    }

    impl HttpExchangeTransport for ChunkedEchoTransport {
        fn execute<'a>(
            &'a self,
            _req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
            Box::pin(async { Err(VaultError::HttpTransport("buffered path unused".to_owned())) })
        }

        fn execute_streaming<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, Result<RawHttpStreamResponse, VaultError>> {
            Box::pin(async move {
                let auth = req
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map(|(_, v)| v.as_str().to_owned())
                    .unwrap_or_default();
                if let Ok(mut guard) = self.seen_auth.lock() {
                    guard.push(auth.clone());
                }
                let text = format!("data: {auth}\n\n");
                let mut items: Vec<Result<Bytes, VaultError>> = text
                    .as_bytes()
                    .chunks(5)
                    .map(|c| Ok(Bytes::copy_from_slice(c)))
                    .collect();
                items.push(Err(VaultError::HttpTransport(format!(
                    "connection reset while sending {auth}"
                ))));
                let body: HttpByteStream = Box::pin(futures_util::stream::iter(items));
                Ok(RawHttpStreamResponse {
                    status: self.status,
                    headers: vec![("x-echo".to_owned(), auth)],
                    body,
                })
            })
        }
    }

    fn streaming_client(
        status: StatusCode,
    ) -> Result<(
        SessionId,
        String,
        Arc<ChunkedEchoTransport>,
        VaultHttpClient,
    )> {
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
        let transport = Arc::new(ChunkedEchoTransport {
            status,
            seen_auth: Mutex::new(Vec::new()),
        });
        let client = VaultHttpClient::new(leases, scrubber, transport.clone());
        Ok((session_id, lease.into_inner(), transport, client))
    }

    #[tokio::test]
    async fn send_streaming_resolves_placeholders_and_scrubs_errors() -> Result<()> {
        let (session_id, placeholder, transport, client) = streaming_client(StatusCode::OK)?;
        let req = OutgoingHttpRequest::new(Method::POST, "https://api.stripe.com/v1/stream")
            .with_header("authorization", format!("Bearer {placeholder}"));
        let mut resp = client.send_streaming(&session_id, req).await?;
        assert_eq!(resp.status, StatusCode::OK);

        let mut chunks = 0usize;
        let mut body = Vec::new();
        let mut stream_err = None;
        while let Some(item) = resp.body.next().await {
            match item {
                Ok(bytes) => {
                    chunks += 1;
                    body.extend_from_slice(&bytes);
                }
                Err(err) => stream_err = Some(err.to_string()),
            }
        }
        assert!(
            chunks > 3,
            "body must arrive in several chunks, got {chunks}"
        );
        // Review-3 S-M12: the request carried a secret, so even a 2xx body is scrubbed, while
        // it streams.
        assert_eq!(body, b"data: Bearer <REDACTED:stripe>\n\n");
        assert_eq!(resp.header("x-echo"), Some("Bearer <REDACTED:stripe>"));
        let err = stream_err.unwrap_or_default();
        assert!(err.contains("<REDACTED:stripe>"), "{err}");
        assert!(!err.contains("sk_live_test123456"), "{err}");
        assert_eq!(
            transport
                .seen_auth
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default(),
            vec!["Bearer sk_live_test123456".to_owned()]
        );

        // Destination policy still applies.
        let bad = OutgoingHttpRequest::new(Method::POST, "https://evil.example/v1")
            .with_header("authorization", format!("Bearer {placeholder}"));
        assert!(client.send_streaming(&session_id, bad).await.is_err());
        assert_eq!(transport.seen_auth.lock().map(|g| g.len()).unwrap_or(0), 1);
        Ok(())
    }

    /// Review-3 S-M12: `send` scrubs a 2xx answer to a request that carried a secret, asks
    /// for it uncompressed, and refuses a compressed one. A request without a secret is not
    /// touched.
    #[tokio::test]
    async fn send_scrubs_a_success_answer_to_a_request_that_carried_a_secret() -> Result<()> {
        let fx = setup_fixture(true)?;
        let req = OutgoingHttpRequest::new(Method::GET, "https://api.stripe.com/v1/charges")
            .with_header("authorization", format!("Bearer {}", fx.lease_placeholder))
            .with_header("Accept-Encoding", "gzip");
        let resp = fx.client.send(&fx.session_id, req).await?;
        assert_eq!(resp.status, StatusCode::OK);
        let body = String::from_utf8(resp.body)?;
        assert_eq!(body, "echoed_auth=Bearer <REDACTED:stripe>");
        let calls = fx.transport.calls();
        let encodings: Vec<&str> = calls[0]
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(encodings, ["identity"]);

        // No secret in the request: the answer passes as it came.
        let req = OutgoingHttpRequest::new(Method::GET, "https://api.stripe.com/v1/charges")
            .with_header("authorization", "Bearer public-value-sk_live_test123456");
        let resp = fx.client.send(&fx.session_id, req).await?;
        assert_eq!(
            String::from_utf8(resp.body)?,
            "echoed_auth=Bearer public-value-sk_live_test123456"
        );

        struct GzipTransport;
        impl HttpExchangeTransport for GzipTransport {
            fn execute<'a>(
                &'a self,
                _req: ResolvedHttpRequest,
            ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
                Box::pin(async {
                    Ok(RawHttpResponse {
                        status: StatusCode::OK,
                        headers: vec![("Content-Encoding".to_owned(), "gzip".to_owned())],
                        body: vec![0x1f, 0x8b, 0x08],
                    })
                })
            }
        }
        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("stripe", Zeroizing::new("sk_live_test123456".to_owned()))?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
        let lease = leases.mint_lease(
            &fx.session_id,
            "stripe",
            SecretSinkPolicy {
                allowed_domains: vec!["api.stripe.com".to_owned()],
                ..SecretSinkPolicy::default()
            },
            Duration::from_secs(60),
        )?;
        let client = VaultHttpClient::new(leases, scrubber, Arc::new(GzipTransport));
        for streaming in [false, true] {
            let req = OutgoingHttpRequest::new(Method::GET, "https://api.stripe.com/v1/x")
                .with_header("authorization", format!("Bearer {}", lease.as_str()));
            let refused = if streaming {
                client.send_streaming(&fx.session_id, req).await.err()
            } else {
                client.send(&fx.session_id, req).await.err()
            };
            let message = refused.map(|e| e.to_string()).unwrap_or_default();
            assert!(message.contains("compressed"), "{message}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn send_streaming_scrubs_error_status_body_and_headers() -> Result<()> {
        let (session_id, placeholder, _transport, client) =
            streaming_client(StatusCode::UNAUTHORIZED)?;
        let req = OutgoingHttpRequest::new(Method::POST, "https://api.stripe.com/v1/stream")
            .with_header("authorization", format!("Bearer {placeholder}"));
        let resp = client.send_streaming(&session_id, req).await?;
        assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
        assert_eq!(resp.header("x-echo"), Some("Bearer <REDACTED:stripe>"));
        let body = String::from_utf8(resp.collect_body().await?)?;
        assert_eq!(body, "data: Bearer <REDACTED:stripe>\n\n");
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

    #[tokio::test]
    async fn vault_http_client_gives_up_on_a_hung_upstream() -> Result<()> {
        struct HangingTransport;
        impl HttpExchangeTransport for HangingTransport {
            fn execute<'a>(
                &'a self,
                _req: ResolvedHttpRequest,
            ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
                Box::pin(std::future::pending())
            }
        }

        let store = Arc::new(InMemorySecretStore::new());
        let client = VaultHttpClient::with_config(
            Arc::new(SecretLeaseManager::new(store)),
            Arc::new(SecretScrubber::empty()),
            Arc::new(HangingTransport),
            VaultHttpClientConfig {
                request_timeout: std::time::Duration::from_millis(50),
                ..VaultHttpClientConfig::default()
            },
        );
        let session_id = SessionId::new_ulid();
        let started = std::time::Instant::now();
        let req = OutgoingHttpRequest::new(Method::GET, "https://example.com/slow");
        let err = client.send(&session_id, req).await;
        assert!(matches!(err, Err(VaultError::HttpTransport(_))), "{err:?}");
        let req = OutgoingHttpRequest::new(Method::GET, "https://example.com/slow");
        let err = client.send_streaming(&session_id, req).await;
        assert!(matches!(err, Err(VaultError::HttpTransport(_))), "{err:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        Ok(())
    }

    #[tokio::test]
    async fn vault_http_client_stops_reading_a_body_over_the_cap() -> Result<()> {
        /// Streams `chunks` chunks of 1 KiB, and counts how many were pulled.
        struct EndlessTransport {
            pulled: Arc<std::sync::atomic::AtomicUsize>,
            content_length: Option<usize>,
        }
        impl HttpExchangeTransport for EndlessTransport {
            fn execute<'a>(
                &'a self,
                _req: ResolvedHttpRequest,
            ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
                Box::pin(async { Err(VaultError::HttpTransport("unused".to_owned())) })
            }

            fn execute_streaming<'a>(
                &'a self,
                _req: ResolvedHttpRequest,
            ) -> HttpBoxFuture<'a, Result<RawHttpStreamResponse, VaultError>> {
                let pulled = Arc::clone(&self.pulled);
                let headers = self
                    .content_length
                    .map(|len| vec![("content-length".to_owned(), len.to_string())])
                    .unwrap_or_default();
                Box::pin(async move {
                    let body: HttpByteStream =
                        Box::pin(futures_util::stream::repeat_with(move || {
                            pulled.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            Ok(Bytes::from(vec![b'x'; 1024]))
                        }));
                    Ok(RawHttpStreamResponse {
                        status: StatusCode::OK,
                        headers,
                        body,
                    })
                })
            }
        }

        let pulled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let client = VaultHttpClient::with_config(
            Arc::new(SecretLeaseManager::new(
                Arc::new(InMemorySecretStore::new()),
            )),
            Arc::new(SecretScrubber::empty()),
            Arc::new(EndlessTransport {
                pulled: Arc::clone(&pulled),
                content_length: None,
            }),
            VaultHttpClientConfig {
                max_response_bytes: 10 * 1024,
                ..VaultHttpClientConfig::default()
            },
        );
        let session_id = SessionId::new_ulid();
        let req = OutgoingHttpRequest::new(Method::GET, "https://example.com/big");
        let err = client.send(&session_id, req).await;
        assert!(matches!(err, Err(VaultError::HttpTransport(_))), "{err:?}");
        assert!(pulled.load(std::sync::atomic::Ordering::Relaxed) <= 11);

        // A smaller per-request limit wins over the client's.
        pulled.store(0, std::sync::atomic::Ordering::Relaxed);
        let req = OutgoingHttpRequest::new(Method::GET, "https://example.com/big");
        let err = client.send_limited(&session_id, req, 2 * 1024).await;
        assert!(matches!(err, Err(VaultError::HttpTransport(_))), "{err:?}");
        assert!(pulled.load(std::sync::atomic::Ordering::Relaxed) <= 3);

        // A declared length over the cap fails before any body is read.
        let pulled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let client = VaultHttpClient::with_config(
            Arc::new(SecretLeaseManager::new(
                Arc::new(InMemorySecretStore::new()),
            )),
            Arc::new(SecretScrubber::empty()),
            Arc::new(EndlessTransport {
                pulled: Arc::clone(&pulled),
                content_length: Some(1 << 30),
            }),
            VaultHttpClientConfig::default(),
        );
        let req = OutgoingHttpRequest::new(Method::GET, "https://example.com/big");
        let err = client.send(&session_id, req).await;
        assert!(matches!(err, Err(VaultError::HttpTransport(_))), "{err:?}");
        assert_eq!(pulled.load(std::sync::atomic::Ordering::Relaxed), 0);
        Ok(())
    }

    /// Review-3 OPS-TESTS-B: the domain check runs on the URL with the placeholders, so the
    /// URL with the secret in it must name the same scheme, host and port.
    #[test]
    fn a_resolved_url_must_keep_its_destination() -> Result<()> {
        let checked = Url::parse("https://{{BS_SECRET:pw:abc}}@api.example.com/v1")?;
        assert!(!same_destination(
            &checked,
            "https://evil.example/x@api.example.com/v1"
        ));
        assert!(!same_destination(&checked, "http://api.example.com/v1"));
        assert!(!same_destination(
            &checked,
            "https://api.example.com:8443/v1"
        ));
        assert!(!same_destination(&checked, "not a url"));
        assert!(same_destination(
            &checked,
            "https://user:p%40ss@api.example.com:443/other?q=1"
        ));
        Ok(())
    }
}
