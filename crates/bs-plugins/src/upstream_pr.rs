//! Zero-Git HTTPS GitHub OAuth Device Flow & REST Git Data PR submitter (`T5.6`, `FR-S12`).

use crate::error::{PluginError, Result};
use bs_vault::{HttpExchangeTransport, ReqwestTransport, ResolvedHttpRequest};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// GitHub OAuth Device Flow initiation response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceFlowStartResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Result of polling `POST /login/oauth/access_token` during GitHub Device Flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceTokenPollResult {
    Pending,
    SlowDown,
    Authorized { access_token: String },
    Denied(String),
    Expired,
}

/// Payload describing an upstream pull request to create purely over HTTPS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamPrRequest {
    pub upstream_owner: String,
    pub upstream_repo: String,
    pub base_branch: String,
    pub branch_name: String,
    pub title: String,
    pub body: String,
    /// `(relative_path, sanitized_utf8_content)` entries to commit on `branch_name`.
    pub files: Vec<(String, String)>,
}

/// Outcome returned once the fork, blobs, tree, commit, ref, and PR are created over HTTPS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamPrResult {
    pub fork_owner: String,
    pub branch_name: String,
    pub commit_sha: String,
    pub pr_number: u64,
    pub pr_url: String,
}

/// Zero-Git HTTPS client for GitHub Device Flow authentication and REST Git Data PR creation.
#[derive(Clone)]
pub struct GitHubPrClient {
    oauth_base_url: String,
    api_base_url: String,
    transport: Arc<dyn HttpExchangeTransport>,
}

impl GitHubPrClient {
    /// Creates a production [`GitHubPrClient`] targeting `github.com` / `api.github.com`.
    pub fn new() -> Result<Self> {
        let transport = ReqwestTransport::new()?;
        Ok(Self {
            oauth_base_url: "https://github.com".to_owned(),
            api_base_url: "https://api.github.com".to_owned(),
            transport: Arc::new(transport),
        })
    }

    /// Creates a [`GitHubPrClient`] with custom OAuth/API base URLs and [`HttpExchangeTransport`]
    /// (ideal for testing with mock HTTPS/HTTP servers).
    pub fn with_base_urls_and_transport(
        oauth_base_url: impl Into<String>,
        api_base_url: impl Into<String>,
        transport: Arc<dyn HttpExchangeTransport>,
    ) -> Self {
        Self {
            oauth_base_url: oauth_base_url.into().trim_end_matches('/').to_owned(),
            api_base_url: api_base_url.into().trim_end_matches('/').to_owned(),
            transport,
        }
    }

    /// Initiates GitHub OAuth Device Flow (`POST /login/device/code`).
    pub async fn start_github_device_flow(
        &self,
        client_id: &str,
        scope: &str,
    ) -> Result<DeviceFlowStartResponse> {
        let url = format!("{}/login/device/code", self.oauth_base_url);
        let payload = serde_json::json!({
            "client_id": client_id,
            "scope": scope,
        });
        let (status, json) = self
            .send_json(Method::POST, &url, None, Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(PluginError::UpstreamPr(format!(
                "device flow start returned HTTP {status}: {json}"
            )));
        }
        Ok(serde_json::from_value(json)?)
    }

    /// Polls `POST /login/oauth/access_token` once for Device Flow authorization.
    pub async fn poll_device_token(
        &self,
        client_id: &str,
        device_code: &str,
    ) -> Result<DeviceTokenPollResult> {
        let url = format!("{}/login/oauth/access_token", self.oauth_base_url);
        let payload = serde_json::json!({
            "client_id": client_id,
            "device_code": device_code,
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
        });
        let (status, json) = self
            .send_json(Method::POST, &url, None, Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(PluginError::UpstreamPr(format!(
                "device token poll returned HTTP {status}: {json}"
            )));
        }
        if let Some(token) = json.get("access_token").and_then(serde_json::Value::as_str) {
            return Ok(DeviceTokenPollResult::Authorized {
                access_token: token.to_owned(),
            });
        }
        match json.get("error").and_then(serde_json::Value::as_str) {
            Some("authorization_pending") => Ok(DeviceTokenPollResult::Pending),
            Some("slow_down") => Ok(DeviceTokenPollResult::SlowDown),
            Some("expired_token") => Ok(DeviceTokenPollResult::Expired),
            Some("access_denied") => Ok(DeviceTokenPollResult::Denied(
                json.get("error_description")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("user denied authorization")
                    .to_owned(),
            )),
            Some(other) => Err(PluginError::UpstreamPr(format!(
                "unexpected device flow error: {other}"
            ))),
            None => Err(PluginError::UpstreamPr(format!(
                "unexpected device flow response: {json}"
            ))),
        }
    }

    /// Submits a pull request completely over HTTPS REST APIs (zero `git` CLI required):
    /// `GET /user` -> `POST /forks` -> `GET ref` -> `GET commit` -> `POST blobs` ->
    /// `POST tree` -> `POST commit` -> `POST ref` -> `POST pulls`.
    pub async fn submit_pr_over_https(
        &self,
        access_token: &str,
        req: &UpstreamPrRequest,
    ) -> Result<UpstreamPrResult> {
        if req.files.is_empty() {
            return Err(PluginError::UpstreamPr(
                "cannot submit empty PR with zero files".to_owned(),
            ));
        }

        // 1. Identify authenticated GitHub user (fork owner)
        let user_url = format!("{}/user", self.api_base_url);
        let (st, user_json) = self
            .send_json(Method::GET, &user_url, Some(access_token), None)
            .await?;
        ensure_ok(st, "GET /user", &user_json)?;
        let fork_owner = user_json
            .get("login")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PluginError::UpstreamPr("missing `login` in /user".to_owned()))?
            .to_owned();

        // 2. Ensure fork exists
        let forks_url = format!(
            "{}/repos/{}/{}/forks",
            self.api_base_url, req.upstream_owner, req.upstream_repo
        );
        let (st, fork_json) = self
            .send_json(
                Method::POST,
                &forks_url,
                Some(access_token),
                Some(&serde_json::json!({})),
            )
            .await?;
        ensure_ok(st, "POST /forks", &fork_json)?;

        // 3. Resolve base branch HEAD commit SHA
        let fork_ref_url = format!(
            "{}/repos/{}/{}/git/ref/heads/{}",
            self.api_base_url, fork_owner, req.upstream_repo, req.base_branch
        );
        let (st_ref, ref_json) = self
            .send_json(Method::GET, &fork_ref_url, Some(access_token), None)
            .await?;
        let base_commit_sha = if st_ref.is_success() {
            extract_sha(&ref_json, &["object", "sha"], "fork base ref")?
        } else {
            let upstream_ref_url = format!(
                "{}/repos/{}/{}/git/ref/heads/{}",
                self.api_base_url, req.upstream_owner, req.upstream_repo, req.base_branch
            );
            let (st_up, up_json) = self
                .send_json(Method::GET, &upstream_ref_url, Some(access_token), None)
                .await?;
            ensure_ok(st_up, "GET upstream git/ref", &up_json)?;
            extract_sha(&up_json, &["object", "sha"], "upstream base ref")?
        };

        // 4. Resolve base tree SHA
        let base_commit_url = format!(
            "{}/repos/{}/{}/git/commits/{}",
            self.api_base_url, fork_owner, req.upstream_repo, base_commit_sha
        );
        let (st, commit_json) = self
            .send_json(Method::GET, &base_commit_url, Some(access_token), None)
            .await?;
        ensure_ok(st, "GET git/commits/{sha}", &commit_json)?;
        let base_tree_sha = extract_sha(&commit_json, &["tree", "sha"], "base commit tree")?;

        // 5. Create blobs for each modified/added file
        let blobs_url = format!(
            "{}/repos/{}/{}/git/blobs",
            self.api_base_url, fork_owner, req.upstream_repo
        );
        let mut tree_entries = Vec::with_capacity(req.files.len());
        for (path, content) in &req.files {
            let (st, blob_json) = self
                .send_json(
                    Method::POST,
                    &blobs_url,
                    Some(access_token),
                    Some(&serde_json::json!({
                        "content": content,
                        "encoding": "utf-8",
                    })),
                )
                .await?;
            ensure_ok(st, "POST git/blobs", &blob_json)?;
            let blob_sha = extract_sha(&blob_json, &["sha"], "created blob")?;
            tree_entries.push(serde_json::json!({
                "path": path,
                "mode": "100644",
                "type": "blob",
                "sha": blob_sha,
            }));
        }

        // 6. Create tree
        let trees_url = format!(
            "{}/repos/{}/{}/git/trees",
            self.api_base_url, fork_owner, req.upstream_repo
        );
        let (st, tree_json) = self
            .send_json(
                Method::POST,
                &trees_url,
                Some(access_token),
                Some(&serde_json::json!({
                    "base_tree": base_tree_sha,
                    "tree": tree_entries,
                })),
            )
            .await?;
        ensure_ok(st, "POST git/trees", &tree_json)?;
        let new_tree_sha = extract_sha(&tree_json, &["sha"], "created tree")?;

        // 7. Create commit
        let commits_url = format!(
            "{}/repos/{}/{}/git/commits",
            self.api_base_url, fork_owner, req.upstream_repo
        );
        let (st, new_commit_json) = self
            .send_json(
                Method::POST,
                &commits_url,
                Some(access_token),
                Some(&serde_json::json!({
                    "message": req.title,
                    "tree": new_tree_sha,
                    "parents": [base_commit_sha],
                })),
            )
            .await?;
        ensure_ok(st, "POST git/commits", &new_commit_json)?;
        let new_commit_sha = extract_sha(&new_commit_json, &["sha"], "created commit")?;

        // 8. Create branch ref
        let refs_url = format!(
            "{}/repos/{}/{}/git/refs",
            self.api_base_url, fork_owner, req.upstream_repo
        );
        let (st, ref_res_json) = self
            .send_json(
                Method::POST,
                &refs_url,
                Some(access_token),
                Some(&serde_json::json!({
                    "ref": format!("refs/heads/{}", req.branch_name),
                    "sha": new_commit_sha,
                })),
            )
            .await?;
        ensure_ok(st, "POST git/refs", &ref_res_json)?;

        // 9. Open Pull Request against upstream repo
        let pulls_url = format!(
            "{}/repos/{}/{}/pulls",
            self.api_base_url, req.upstream_owner, req.upstream_repo
        );
        let (st, pr_json) = self
            .send_json(
                Method::POST,
                &pulls_url,
                Some(access_token),
                Some(&serde_json::json!({
                    "title": req.title,
                    "body": req.body,
                    "head": format!("{fork_owner}:{}", req.branch_name),
                    "base": req.base_branch,
                })),
            )
            .await?;
        ensure_ok(st, "POST pulls", &pr_json)?;

        let pr_number = pr_json
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| PluginError::UpstreamPr("missing PR `number`".to_owned()))?;
        let pr_url = pr_json
            .get("html_url")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PluginError::UpstreamPr("missing PR `html_url`".to_owned()))?
            .to_owned();

        Ok(UpstreamPrResult {
            fork_owner,
            branch_name: req.branch_name.clone(),
            commit_sha: new_commit_sha,
            pr_number,
            pr_url,
        })
    }

    async fn send_json(
        &self,
        method: Method,
        url: &str,
        bearer_token: Option<&str>,
        body: Option<&serde_json::Value>,
    ) -> Result<(StatusCode, serde_json::Value)> {
        let mut headers = vec![
            ("Accept".to_owned(), "application/json".to_owned().into()),
            (
                "User-Agent".to_owned(),
                "bot-swarm-upstream-pr/0.1".to_owned().into(),
            ),
        ];
        if let Some(tok) = bearer_token {
            headers.push(("Authorization".to_owned(), format!("Bearer {tok}").into()));
        }
        let body_bytes = match body {
            Some(val) => {
                headers.push((
                    "Content-Type".to_owned(),
                    "application/json".to_owned().into(),
                ));
                Some(serde_json::to_vec(val)?.into())
            }
            None => None,
        };

        let req = ResolvedHttpRequest {
            method,
            url: url.to_owned().into(),
            headers,
            body: body_bytes,
        };
        let resp = self.transport.execute(req).await?;
        let parsed: serde_json::Value = if resp.body.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&resp.body)?
        };
        Ok((resp.status, parsed))
    }
}

fn ensure_ok(status: StatusCode, step: &str, body: &serde_json::Value) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    Err(PluginError::UpstreamPr(format!(
        "{step} failed with HTTP {status}: {body}"
    )))
}

fn extract_sha(val: &serde_json::Value, path: &[&str], label: &str) -> Result<String> {
    let mut cur = val;
    for seg in path {
        cur = cur.get(*seg).ok_or_else(|| {
            PluginError::UpstreamPr(format!("missing `{seg}` in {label} response: {val}"))
        })?;
    }
    cur.as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| PluginError::UpstreamPr(format!("non-string SHA in {label}: {val}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use axum::body::{to_bytes, Body};
    use axum::extract::State;
    use axum::http::Request;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use bs_vault::{HttpBoxFuture, RawHttpResponse, VaultError};
    use std::sync::Mutex;
    use tower::ServiceExt;

    #[derive(Default)]
    struct MockGhState {
        calls: Vec<String>,
        poll_count: u32,
    }

    struct AxumRouterTransport {
        router: Router,
    }

    impl HttpExchangeTransport for AxumRouterTransport {
        fn execute<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
            let router = self.router.clone();
            Box::pin(async move {
                let parsed = reqwest::Url::parse(req.url.as_str())
                    .map_err(|e| VaultError::InvalidHttpUrl(e.to_string()))?;
                let path_and_query = match parsed.query() {
                    Some(q) => format!("{}?{q}", parsed.path()),
                    None => parsed.path().to_owned(),
                };
                let mut builder = Request::builder().method(req.method).uri(path_and_query);
                for (k, v) in req.headers {
                    builder = builder.header(k, v.as_str());
                }
                let body = match req.body {
                    Some(bytes) => Body::from(bytes.to_vec()),
                    None => Body::empty(),
                };
                let http_req = builder
                    .body(body)
                    .map_err(|e| VaultError::HttpTransport(e.to_string()))?;

                let Ok(resp) = router.oneshot(http_req).await;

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
                let resp_bytes = to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .map_err(|e| VaultError::HttpTransport(e.to_string()))?
                    .to_vec();

                Ok(RawHttpResponse {
                    status,
                    headers,
                    body: resp_bytes,
                })
            })
        }
    }

    #[tokio::test]
    async fn full_device_flow_and_https_pr_creation_over_mock_github_server() -> Result<()> {
        let state = Arc::new(Mutex::new(MockGhState::default()));

        let app = Router::new()
            .route(
                "/login/device/code",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("device/code".to_owned());
                    Json(serde_json::json!({
                        "device_code": "dev_123",
                        "user_code": "ABCD-1234",
                        "verification_uri": "https://github.com/login/device",
                        "expires_in": 900,
                        "interval": 5
                    }))
                }),
            )
            .route(
                "/login/oauth/access_token",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    let mut g = st.lock().expect("lock");
                    g.calls.push("oauth/access_token".to_owned());
                    g.poll_count += 1;
                    if g.poll_count == 1 {
                        Json(serde_json::json!({ "error": "authorization_pending" }))
                    } else {
                        Json(serde_json::json!({ "access_token": "gho_test_token_ok" }))
                    }
                }),
            )
            .route(
                "/user",
                get(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock().expect("lock").calls.push("GET /user".to_owned());
                    Json(serde_json::json!({ "login": "alice" }))
                }),
            )
            .route(
                "/repos/bot-swarm/official/forks",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("POST /forks".to_owned());
                    (
                        StatusCode::ACCEPTED,
                        Json(serde_json::json!({ "full_name": "alice/official" })),
                    )
                }),
            )
            .route(
                "/repos/alice/official/git/ref/heads/main",
                get(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("GET /git/ref".to_owned());
                    Json(serde_json::json!({ "object": { "sha": "base_commit_sha_1" } }))
                }),
            )
            .route(
                "/repos/alice/official/git/commits/base_commit_sha_1",
                get(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("GET /git/commits".to_owned());
                    Json(serde_json::json!({ "tree": { "sha": "base_tree_sha_1" } }))
                }),
            )
            .route(
                "/repos/alice/official/git/blobs",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("POST /git/blobs".to_owned());
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({ "sha": "blob_sha_1" })),
                    )
                }),
            )
            .route(
                "/repos/alice/official/git/trees",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("POST /git/trees".to_owned());
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({ "sha": "tree_sha_2" })),
                    )
                }),
            )
            .route(
                "/repos/alice/official/git/commits",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("POST /git/commits".to_owned());
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({ "sha": "commit_sha_2" })),
                    )
                }),
            )
            .route(
                "/repos/alice/official/git/refs",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("POST /git/refs".to_owned());
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({ "ref": "refs/heads/fix/hud" })),
                    )
                }),
            )
            .route(
                "/repos/bot-swarm/official/pulls",
                post(|State(st): State<Arc<Mutex<MockGhState>>>| async move {
                    st.lock()
                        .expect("lock")
                        .calls
                        .push("POST /pulls".to_owned());
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({
                            "number": 42,
                            "html_url": "https://github.com/bot-swarm/official/pull/42"
                        })),
                    )
                }),
            )
            .with_state(Arc::clone(&state));

        let client = GitHubPrClient::with_base_urls_and_transport(
            "https://github.test",
            "https://api.github.test",
            Arc::new(AxumRouterTransport { router: app }),
        );

        let flow = client
            .start_github_device_flow("client_abc", "public_repo")
            .await?;
        assert_eq!(flow.user_code, "ABCD-1234");

        let poll1 = client
            .poll_device_token("client_abc", &flow.device_code)
            .await?;
        assert_eq!(poll1, DeviceTokenPollResult::Pending);

        let poll2 = client
            .poll_device_token("client_abc", &flow.device_code)
            .await?;
        let token = match poll2 {
            DeviceTokenPollResult::Authorized { access_token } => access_token,
            other => anyhow::bail!("expected Authorized, got {other:?}"),
        };

        let pr_res = client
            .submit_pr_over_https(
                &token,
                &UpstreamPrRequest {
                    upstream_owner: "bot-swarm".to_owned(),
                    upstream_repo: "official".to_owned(),
                    base_branch: "main".to_owned(),
                    branch_name: "fix/hud".to_owned(),
                    title: "Fix HUD padding".to_owned(),
                    body: "Sanitized local fix".to_owned(),
                    files: vec![(
                        "packages/bundled/skin-iron-hud/style.css".to_owned(),
                        "body { padding: 8px; }".to_owned(),
                    )],
                },
            )
            .await?;

        assert_eq!(pr_res.fork_owner, "alice");
        assert_eq!(pr_res.commit_sha, "commit_sha_2");
        assert_eq!(pr_res.pr_number, 42);
        assert_eq!(
            pr_res.pr_url,
            "https://github.com/bot-swarm/official/pull/42"
        );

        let recorded = state.lock().expect("lock").calls.clone();
        assert_eq!(
            recorded,
            vec![
                "device/code",
                "oauth/access_token",
                "oauth/access_token",
                "GET /user",
                "POST /forks",
                "GET /git/ref",
                "GET /git/commits",
                "POST /git/blobs",
                "POST /git/trees",
                "POST /git/commits",
                "POST /git/refs",
                "POST /pulls",
            ]
        );

        Ok(())
    }
}
