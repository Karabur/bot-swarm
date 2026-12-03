//! Placeholder resolution and answer scrubbing of the HTTP injector against a local mock server
//! (review-3 OPS-TESTS-B). Nothing leaves 127.0.0.1.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use bs_proto::{SecretLeaseId, SessionId};
use bs_vault::{
    CredentialGatewayServer, CredentialGatewayState, HttpBoxFuture, HttpExchangeTransport,
    InMemorySecretStore, OutgoingHttpRequest, RawHttpResponse, RawHttpStreamResponse,
    ReqwestTransport, ResolvedHttpRequest, SecretLeaseManager, SecretScrubber, SecretSinkPolicy,
    SecretStore, VaultError, VaultHttpClient, VaultHttpClientConfig, HEADER_SESSION_AUTH,
};
use http::Method;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

const SECRET: &str = "sk_live_injected_value_42";

/// What the mock server received: request line, headers (lower-case names) and body.
#[derive(Debug, Clone)]
struct Received {
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

type Log = Arc<Mutex<Vec<Received>>>;

/// A local HTTP/1.1 server that records each request and echoes its `Authorization` header and
/// body back, as a careless API would in an error message.
async fn mock_server() -> Result<(u16, Log)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let log: Log = Arc::default();
    let seen = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    let Ok(n) = stream.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or_default().to_owned();
                let headers: Vec<(String, String)> = lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
                    .collect();
                let length = headers
                    .iter()
                    .find(|(n, _)| n == "content-length")
                    .and_then(|(_, v)| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = buf[head_end + 4..].to_vec();
                while body.len() < length {
                    let Ok(n) = stream.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                let received = Received {
                    request_line,
                    headers,
                    body: String::from_utf8_lossy(&body).into_owned(),
                };
                let answer = format!(
                    "auth={}\nbody={}\n",
                    received.header("authorization").unwrap_or("-"),
                    received.body
                );
                seen.lock().map(|mut log| log.push(received)).ok();
                let response = format!(
                    "HTTP/1.1 401 Unauthorized\r\ncontent-type: text/plain\r\n\
                     x-echo: {SECRET}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((port, log))
}

struct Fixture {
    leases: Arc<SecretLeaseManager>,
    session: SessionId,
    lease: SecretLeaseId,
    scrubber: Arc<SecretScrubber>,
}

/// A vault with one secret, leased to one session for `allowed_domain`.
fn fixture(allowed_domain: &str) -> Result<Fixture> {
    let store = Arc::new(InMemorySecretStore::new());
    store.put_secret("api_key", Zeroizing::new(SECRET.to_owned()))?;
    let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);
    let leases = Arc::new(SecretLeaseManager::new(store as Arc<dyn SecretStore>));
    let session = SessionId::new("sess_http");
    let lease = leases.mint_lease(
        &session,
        "api_key",
        SecretSinkPolicy {
            allowed_domains: vec![allowed_domain.to_owned()],
            ..SecretSinkPolicy::default()
        },
        Duration::from_secs(60),
    )?;
    Ok(Fixture {
        leases,
        session,
        lease,
        scrubber,
    })
}

fn client(fx: &Fixture, transport: Arc<dyn HttpExchangeTransport>) -> VaultHttpClient {
    VaultHttpClient::with_config(
        Arc::clone(&fx.leases),
        Arc::new(SecretScrubber::empty()),
        transport,
        VaultHttpClientConfig {
            allow_insecure_localhost_for_tests: true,
            request_timeout: Duration::from_secs(10),
            ..VaultHttpClientConfig::default()
        },
    )
}

#[tokio::test]
async fn the_upstream_gets_the_secret_and_the_caller_never_sees_it() -> Result<()> {
    let (port, log) = mock_server().await?;
    let fx = fixture("127.0.0.1")?;
    // The client's own scrubber knows no secret: the answer is scrubbed for the values that
    // the request carried.
    let client = client(&fx, Arc::new(ReqwestTransport::new()?));
    let placeholder = fx.lease.as_str();
    let request = OutgoingHttpRequest::new(Method::POST, format!("http://127.0.0.1:{port}/v1"))
        .with_header("authorization", format!("Bearer {placeholder}"))
        .with_header("accept-encoding", "gzip")
        .with_body(format!(
            "{{\"key\":\"{placeholder}\",\"again\":\"{placeholder}\"}}"
        ));

    let answer = client.send(&fx.session, request).await?;
    let received = log
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .first()
        .cloned()
        .context("the mock saw no request")?;
    assert_eq!(received.request_line, "POST /v1 HTTP/1.1");
    assert_eq!(
        received.header("authorization"),
        Some(format!("Bearer {SECRET}").as_str())
    );
    assert_eq!(
        received.body,
        format!("{{\"key\":\"{SECRET}\",\"again\":\"{SECRET}\"}}")
    );
    assert_eq!(
        received.header("accept-encoding"),
        Some("identity"),
        "a scrubbed answer must come uncompressed"
    );

    let body = String::from_utf8(answer.body)?;
    assert_eq!(answer.status.as_u16(), 401);
    assert!(!body.contains(SECRET), "{body}");
    assert!(body.contains("auth=Bearer <REDACTED:api_key>"), "{body}");
    assert!(answer
        .headers
        .iter()
        .any(|(n, v)| n == "x-echo" && v == "<REDACTED:api_key>"));

    // The streaming form scrubs the same way.
    let streamed = client
        .send_streaming(
            &fx.session,
            OutgoingHttpRequest::new(Method::GET, format!("http://127.0.0.1:{port}/s"))
                .with_header("authorization", format!("Bearer {placeholder}")),
        )
        .await?
        .collect_body()
        .await?;
    let streamed = String::from_utf8(streamed)?;
    assert!(!streamed.contains(SECRET), "{streamed}");
    assert!(streamed.contains("<REDACTED:api_key>"), "{streamed}");
    Ok(())
}

#[tokio::test]
async fn a_lease_never_reaches_another_host_or_session() -> Result<()> {
    let (port, log) = mock_server().await?;
    let fx = fixture("127.0.0.1")?;
    let client = client(&fx, Arc::new(ReqwestTransport::new()?));
    let header = format!("Bearer {}", fx.lease.as_str());
    let get = |url: String| {
        OutgoingHttpRequest::new(Method::GET, url).with_header("authorization", header.clone())
    };

    // Same server, other name: the policy names hosts, not addresses.
    let err = client
        .send(&fx.session, get(format!("http://localhost:{port}/")))
        .await
        .err();
    assert!(
        matches!(err, Some(VaultError::DomainNotAllowed { .. })),
        "{err:?}"
    );
    // Plain HTTP to anything but loopback is refused before any lookup.
    let err = client
        .send(&fx.session, get("http://example.com/".to_owned()))
        .await
        .err();
    assert!(
        matches!(err, Some(VaultError::InsecureScheme(_))),
        "{err:?}"
    );
    // Another session holds no such lease.
    let err = client
        .send(
            &SessionId::new("sess_other"),
            get(format!("http://127.0.0.1:{port}/")),
        )
        .await
        .err();
    assert!(
        matches!(err, Some(VaultError::SessionMismatch(_))),
        "{err:?}"
    );
    // A revoked lease resolves nothing.
    fx.leases.revoke_lease(fx.lease.as_str());
    let err = client
        .send(&fx.session, get(format!("http://127.0.0.1:{port}/")))
        .await
        .err();
    assert!(matches!(err, Some(VaultError::LeaseNotFound)), "{err:?}");

    assert!(
        log.lock().map_err(|_| anyhow::anyhow!("lock"))?.is_empty(),
        "no refused request reached the server"
    );

    // A request without a placeholder passes through untouched.
    let plain = client
        .send(
            &fx.session,
            OutgoingHttpRequest::new(Method::GET, format!("http://127.0.0.1:{port}/plain")),
        )
        .await?;
    assert_eq!(plain.status.as_u16(), 401);
    Ok(())
}

/// Sends the gateway's `https://127.0.0.1:<port>` requests to the plain-HTTP mock server.
struct ToPlainHttp(ReqwestTransport);

impl ToPlainHttp {
    fn downgrade(mut req: ResolvedHttpRequest) -> ResolvedHttpRequest {
        if let Some(rest) = req.url.strip_prefix("https://127.0.0.1:") {
            req.url = Zeroizing::new(format!("http://127.0.0.1:{rest}"));
        }
        req
    }
}

impl HttpExchangeTransport for ToPlainHttp {
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
        self.0.execute(Self::downgrade(req))
    }
    fn execute_streaming<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpStreamResponse, VaultError>> {
        self.0.execute_streaming(Self::downgrade(req))
    }
}

/// An agent sends a placeholder to the local credential gateway: the upstream gets the secret,
/// never the session token, and the agent gets a scrubbed answer.
#[tokio::test]
async fn the_credential_gateway_injects_and_scrubs_end_to_end() -> Result<()> {
    let (port, log) = mock_server().await?;
    let fx = fixture("127.0.0.1")?;
    let client = Arc::new(client(&fx, Arc::new(ToPlainHttp(ReqwestTransport::new()?))));
    let state = CredentialGatewayState::new(client, Arc::clone(&fx.scrubber));
    let token = state.register_session_token(&fx.session)?;
    let gateway = CredentialGatewayServer::bind_ephemeral(state.clone()).await?;
    let agent = reqwest::Client::new();
    let url = format!(
        "{}/proxy/https/127.0.0.1:{port}/v1/charges?x=1",
        gateway.base_url()
    );

    let answer = agent
        .post(&url)
        .header(HEADER_SESSION_AUTH, token.as_str())
        .header("authorization", format!("Bearer {}", fx.lease.as_str()))
        .body("amount=1")
        .send()
        .await?;
    assert_eq!(answer.status().as_u16(), 401);
    let echoed = answer
        .headers()
        .get("x-echo")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = answer.text().await?;
    assert!(!body.contains(SECRET), "{body}");
    assert!(body.contains("<REDACTED:api_key>"), "{body}");
    assert_eq!(echoed.as_deref(), Some("<REDACTED:api_key>"));

    let received = log
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .first()
        .cloned()
        .context("the mock saw no request")?;
    assert_eq!(received.request_line, "POST /v1/charges?x=1 HTTP/1.1");
    assert_eq!(
        received.header("authorization"),
        Some(format!("Bearer {SECRET}").as_str())
    );
    assert_eq!(received.header(HEADER_SESSION_AUTH), None);

    // Without the session token, or after it is revoked, the gateway refuses.
    let refused = agent.get(&url).send().await?;
    assert_eq!(refused.status().as_u16(), 401);
    state.revoke_session_token(&fx.session);
    let refused = agent
        .get(&url)
        .header(HEADER_SESSION_AUTH, token.as_str())
        .send()
        .await?;
    assert_eq!(refused.status().as_u16(), 401);
    assert_eq!(log.lock().map_err(|_| anyhow::anyhow!("lock"))?.len(), 1);
    gateway.shutdown();
    Ok(())
}

/// Records the URL of each request and answers 200 without a body.
#[derive(Default)]
struct RecordingTransport(Mutex<Vec<String>>);

impl HttpExchangeTransport for RecordingTransport {
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
        Box::pin(async move {
            self.0
                .lock()
                .map_err(|_| VaultError::LockPoisoned)?
                .push(req.url.to_string());
            Ok(RawHttpResponse {
                status: http::StatusCode::OK,
                headers: Vec::new(),
                body: Vec::new(),
            })
        })
    }
    fn execute_streaming<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, Result<RawHttpStreamResponse, VaultError>> {
        Box::pin(async move {
            let raw = self.execute(req).await?;
            let body: bs_vault::HttpByteStream = Box::pin(futures_util::stream::empty());
            Ok(RawHttpStreamResponse {
                status: raw.status,
                headers: raw.headers,
                body,
            })
        })
    }
}

/// The domain check is made on the URL with the placeholder. A secret put into the URL must
/// not move the request to another host (a value with `/`, `@`, `#` or `?` in the
/// authority would).
#[tokio::test]
async fn a_secret_in_the_url_cannot_change_the_destination() -> Result<()> {
    let store = Arc::new(InMemorySecretStore::new());
    store.put_secret("pw", Zeroizing::new("evil.example/x".to_owned()))?;
    let leases = Arc::new(SecretLeaseManager::new(store as Arc<dyn SecretStore>));
    let session = SessionId::new("sess_url");
    let lease = leases.mint_lease(
        &session,
        "pw",
        SecretSinkPolicy {
            allowed_domains: vec!["api.example.com".to_owned()],
            ..SecretSinkPolicy::default()
        },
        Duration::from_secs(60),
    )?;
    let transport = Arc::new(RecordingTransport::default());
    let client = VaultHttpClient::new(
        leases,
        Arc::new(SecretScrubber::empty()),
        Arc::clone(&transport) as Arc<dyn HttpExchangeTransport>,
    );

    // In the user part, `/` ends the authority: the host would become `evil.example`.
    let moved = format!("https://{}@api.example.com/v1", lease.as_str());
    let result = client
        .send(&session, OutgoingHttpRequest::new(Method::GET, moved))
        .await;
    let sent = transport
        .0
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .clone();
    for url in &sent {
        let host = url::Url::parse(url)?.host_str().map(str::to_owned);
        assert_eq!(host.as_deref(), Some("api.example.com"), "sent to {url}");
    }
    assert!(
        matches!(result, Err(VaultError::InvalidHttpUrl(_))),
        "{:?}",
        result.map(|r| r.status)
    );

    // In the path the same value is harmless and goes to the allowed host.
    let in_path = format!("https://api.example.com/v1/{}", lease.as_str());
    client
        .send(&session, OutgoingHttpRequest::new(Method::GET, in_path))
        .await?;
    let sent = transport
        .0
        .lock()
        .map_err(|_| anyhow::anyhow!("lock"))?
        .clone();
    assert_eq!(
        sent,
        vec!["https://api.example.com/v1/evil.example/x".to_owned()]
    );
    Ok(())
}
