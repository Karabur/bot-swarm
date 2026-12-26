//! MCP OAuth 2.1 authorization flow (RFC 9728 Protected Resource Metadata, RFC 8414
//! Authorization Server Metadata, RFC 7591 Dynamic Client Registration, PKCE S256, loopback
//! redirect callback, and refresh token rotation).

use std::collections::HashMap;
use std::time::Duration;

use axum::{extract::Query, response::Html, routing::get, Router};
use base64::Engine as _;
use chrono::Utc;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use zeroize::Zeroize;

const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const OAUTH_CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// Discovered OAuth 2.1 endpoints for a remote MCP server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscoveredOAuth {
    pub resource_url: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes_supported: Vec<String>,
}

/// OAuth token payload returned by exchange or refresh (stored exclusively in `bs-vault`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenSet {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default = "default_bearer")]
    pub token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
}

fn default_bearer() -> String {
    "Bearer".to_owned()
}

impl Drop for OAuthTokenSet {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(ref mut rt) = self.refresh_token {
            rt.zeroize();
        }
        if let Some(ref mut cs) = self.client_secret {
            cs.zeroize();
        }
    }
}

/// Generates a cryptographically random URL-safe `(code_verifier, code_challenge)` pair (PKCE S256).
pub fn generate_pkce_pair() -> (String, String) {
    let mut verifier_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut verifier_bytes);
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_bytes);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

fn generate_state() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(OAUTH_HTTP_TIMEOUT)
        .user_agent(format!("bot-swarm/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("failed to build OAuth HTTP client: {e}"))
}

#[derive(Debug, Deserialize)]
struct ProtectedResourceMetadata {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AuthorizationServerMetadata {
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

/// Discovers OAuth 2.1 endpoints for `server_url` following the MCP Authorization specification.
pub async fn discover_oauth(
    server_url: &str,
    resource_metadata_url: Option<&str>,
) -> Result<DiscoveredOAuth, String> {
    let parsed = url::Url::parse(server_url.trim())
        .map_err(|e| format!("invalid MCP server URL `{server_url}`: {e}"))?;
    let origin = parsed.origin().ascii_serialization();
    let client = http_client()?;

    // 1. Try RFC 9728 Protected Resource Metadata (from WWW-Authenticate or well-known URL).
    let prm_candidates: Vec<String> = match resource_metadata_url {
        Some(u) if !u.trim().is_empty() => vec![u.trim().to_owned()],
        _ => {
            let mut urls = Vec::new();
            let path = parsed.path().trim_matches('/');
            if !path.is_empty() {
                urls.push(format!(
                    "{origin}/.well-known/oauth-protected-resource/{path}"
                ));
            }
            urls.push(format!("{origin}/.well-known/oauth-protected-resource"));
            urls
        }
    };

    let mut auth_server_base = origin.clone();
    let mut resource_url = server_url.trim().to_owned();
    let mut resource_scopes: Vec<String> = Vec::new();

    for candidate in prm_candidates {
        if let Ok(resp) = client.get(&candidate).send().await {
            if resp.status().is_success() {
                if let Ok(meta) = resp.json::<ProtectedResourceMetadata>().await {
                    if let Some(res) = meta.resource {
                        if !res.trim().is_empty() {
                            resource_url = res;
                        }
                    }
                    if let Some(first) = meta.authorization_servers.first() {
                        auth_server_base = first.trim_end_matches('/').to_owned();
                    }
                    if !meta.scopes_supported.is_empty() {
                        resource_scopes = meta.scopes_supported;
                    }
                    break;
                }
            }
        }
    }

    // 2. Fetch RFC 8414 Authorization Server Metadata (with OpenID Connect fallback).
    let auth_parsed = url::Url::parse(&auth_server_base)
        .map_err(|e| format!("invalid authorization server URL `{auth_server_base}`: {e}"))?;
    let auth_origin = auth_parsed.origin().ascii_serialization();
    let auth_path = auth_parsed.path().trim_matches('/');

    let mut as_candidates = Vec::new();
    if !auth_path.is_empty() {
        as_candidates.push(format!(
            "{auth_origin}/.well-known/oauth-authorization-server/{auth_path}"
        ));
        as_candidates.push(format!(
            "{auth_origin}/.well-known/openid-configuration/{auth_path}"
        ));
        as_candidates.push(format!(
            "{auth_server_base}/.well-known/openid-configuration"
        ));
    }
    as_candidates.push(format!(
        "{auth_origin}/.well-known/oauth-authorization-server"
    ));
    as_candidates.push(format!("{auth_origin}/.well-known/openid-configuration"));

    for candidate in as_candidates {
        if let Ok(resp) = client.get(&candidate).send().await {
            if resp.status().is_success() {
                if let Ok(meta) = resp.json::<AuthorizationServerMetadata>().await {
                    let scopes = if !resource_scopes.is_empty() {
                        resource_scopes
                    } else {
                        meta.scopes_supported
                    };
                    return Ok(DiscoveredOAuth {
                        resource_url,
                        authorization_endpoint: meta.authorization_endpoint,
                        token_endpoint: meta.token_endpoint,
                        registration_endpoint: meta.registration_endpoint,
                        scopes_supported: scopes,
                    });
                }
            }
        }
    }

    Err(format!(
        "could not discover OAuth 2.1 metadata for `{server_url}` (checked `/.well-known/oauth-protected-resource` and `/.well-known/oauth-authorization-server`). You can configure OAuth endpoints or a Bearer token / API key manually."
    ))
}

#[derive(Debug, Deserialize)]
struct DynamicClientRegResponse {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
}

/// Registers a public PKCE OAuth client via RFC 7591 Dynamic Client Registration.
pub async fn register_dynamic_client(
    registration_endpoint: &str,
    redirect_uri: &str,
) -> Result<(String, Option<String>), String> {
    let client = http_client()?;
    let body = serde_json::json!({
        "client_name": "Bot Swarm",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let resp = client
        .post(registration_endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("OAuth dynamic client registration failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "OAuth dynamic client registration returned HTTP {status}: {}",
            text.trim()
        ));
    }
    let reg: DynamicClientRegResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid OAuth client registration response: {e}"))?;
    Ok((reg.client_id, reg.client_secret))
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

/// Exchanges an authorization code + PKCE verifier for OAuth tokens.
pub async fn exchange_authorization_code(
    token_endpoint: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    client_id: &str,
    client_secret: Option<&str>,
    resource: Option<&str>,
) -> Result<OAuthTokenSet, String> {
    let client = http_client()?;
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("code_verifier", code_verifier.to_owned()),
        ("client_id", client_id.to_owned()),
    ];
    if let Some(secret) = client_secret {
        if !secret.is_empty() {
            form.push(("client_secret", secret.to_owned()));
        }
    }
    if let Some(res) = resource {
        if !res.is_empty() {
            form.push(("resource", res.to_owned()));
        }
    }

    let resp = client
        .post(token_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("OAuth token exchange failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "OAuth token exchange returned HTTP {status}: {}",
            text.trim()
        ));
    }
    let tok: TokenEndpointResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid OAuth token response: {e}"))?;
    let expires_at_ms = tok
        .expires_in
        .map(|secs| Utc::now().timestamp_millis() + secs.saturating_mul(1000));
    Ok(OAuthTokenSet {
        access_token: tok.access_token,
        refresh_token: tok.refresh_token,
        token_type: tok.token_type.unwrap_or_else(|| "Bearer".to_owned()),
        expires_at_ms,
        client_id: Some(client_id.to_owned()),
        client_secret: client_secret.map(ToOwned::to_owned),
    })
}

/// Refreshes an expired OAuth 2.1 access token using its refresh token.
pub async fn refresh_oauth_token(
    token_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
    resource: Option<&str>,
) -> Result<OAuthTokenSet, String> {
    let client = http_client()?;
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh_token.to_owned()),
        ("client_id", client_id.to_owned()),
    ];
    if let Some(secret) = client_secret {
        if !secret.is_empty() {
            form.push(("client_secret", secret.to_owned()));
        }
    }
    if let Some(res) = resource {
        if !res.is_empty() {
            form.push(("resource", res.to_owned()));
        }
    }

    let resp = client
        .post(token_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("OAuth token refresh failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "OAuth token refresh returned HTTP {status}: {}",
            text.trim()
        ));
    }
    let tok: TokenEndpointResponse = resp
        .json()
        .await
        .map_err(|e| format!("invalid OAuth refresh response: {e}"))?;
    let expires_at_ms = tok
        .expires_in
        .map(|secs| Utc::now().timestamp_millis() + secs.saturating_mul(1000));
    Ok(OAuthTokenSet {
        access_token: tok.access_token,
        refresh_token: tok.refresh_token.or_else(|| Some(refresh_token.to_owned())),
        token_type: tok.token_type.unwrap_or_else(|| "Bearer".to_owned()),
        expires_at_ms,
        client_id: Some(client_id.to_owned()),
        client_secret: client_secret.map(ToOwned::to_owned),
    })
}

/// Active loopback OAuth 2.1 flow waiting for the user's browser callback.
pub struct StartedOAuthFlow {
    pub authorize_url: String,
    pub redirect_uri: String,
    pub client_id: String,
    pub completion: oneshot::Receiver<Result<OAuthTokenSet, String>>,
    server_task: tokio::task::JoinHandle<()>,
}

impl StartedOAuthFlow {
    pub fn cancel(self) {
        self.server_task.abort();
    }
}

/// Starts a local loopback OAuth 2.1 PKCE authorization flow on `127.0.0.1:0`.
#[allow(clippy::too_many_arguments)]
pub async fn start_oauth_loopback_flow(
    authorization_endpoint: &str,
    token_endpoint: &str,
    registration_endpoint: Option<&str>,
    existing_client_id: Option<&str>,
    existing_client_secret: Option<&str>,
    scopes: &[String],
    resource: Option<&str>,
) -> Result<StartedOAuthFlow, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("could not bind local OAuth callback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("could not read local OAuth callback address: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let (client_id, client_secret) = match existing_client_id.filter(|id| !id.trim().is_empty()) {
        Some(id) => (
            id.trim().to_owned(),
            existing_client_secret.map(ToOwned::to_owned),
        ),
        None => {
            let reg_ep = registration_endpoint.ok_or_else(|| {
                "OAuth server requires a `client_id` (no dynamic client registration endpoint advertised)".to_owned()
            })?;
            register_dynamic_client(reg_ep, &redirect_uri).await?
        }
    };

    let (code_verifier, code_challenge) = generate_pkce_pair();
    let expected_state = generate_state();

    let mut auth_url = url::Url::parse(authorization_endpoint)
        .map_err(|e| format!("invalid authorization_endpoint `{authorization_endpoint}`: {e}"))?;
    {
        let mut pairs = auth_url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", &client_id);
        pairs.append_pair("redirect_uri", &redirect_uri);
        pairs.append_pair("code_challenge", &code_challenge);
        pairs.append_pair("code_challenge_method", "S256");
        pairs.append_pair("state", &expected_state);
        if !scopes.is_empty() {
            pairs.append_pair("scope", &scopes.join(" "));
        }
        if let Some(res) = resource {
            if !res.trim().is_empty() {
                pairs.append_pair("resource", res.trim());
            }
        }
    }

    let (code_tx, code_rx) = oneshot::channel::<Result<String, String>>();
    let code_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(code_tx)));
    let state_for_route = expected_state.clone();

    let app = Router::new().route(
        "/callback",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let code_tx = std::sync::Arc::clone(&code_tx);
            let expected = state_for_route.clone();
            async move {
                if let Some(err) = params.get("error") {
                    let desc = params
                        .get("error_description")
                        .cloned()
                        .unwrap_or_else(|| err.clone());
                    if let Some(tx) = code_tx
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take()
                    {
                        let _ = tx.send(Err(format!("OAuth provider denied authorization: {desc}")));
                    }
                    return Html(
                        "<!doctype html><html><body style='font-family:system-ui;padding:32px'>\
                         <h2>Authorization failed</h2><p>You can close this tab and return to Bot Swarm.</p>\
                         </body></html>"
                            .to_owned(),
                    );
                }

                let got_state = params.get("state").map(String::as_str).unwrap_or("");
                let code = params.get("code").cloned();
                let outcome = if got_state != expected {
                    Err("OAuth state mismatch; possible CSRF attempt".to_owned())
                } else if let Some(code) = code.filter(|c| !c.is_empty()) {
                    Ok(code)
                } else {
                    Err("OAuth callback did not include an authorization code".to_owned())
                };
                let ok = outcome.is_ok();
                if let Some(tx) = code_tx
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                {
                    let _ = tx.send(outcome);
                }
                if ok {
                    Html(
                        "<!doctype html><html><body style='font-family:system-ui;padding:32px'>\
                         <h2>Authorized</h2><p>Bot Swarm received your authorization. You can close this tab.</p>\
                         </body></html>"
                            .to_owned(),
                    )
                } else {
                    Html(
                        "<!doctype html><html><body style='font-family:system-ui;padding:32px'>\
                         <h2>Authorization failed</h2><p>Return to Bot Swarm for details.</p>\
                         </body></html>"
                            .to_owned(),
                    )
                }
            }
        }),
    );

    let (done_tx, done_rx) = oneshot::channel();
    let token_ep = token_endpoint.to_owned();
    let redirect_clone = redirect_uri.clone();
    let client_id_clone = client_id.clone();
    let client_secret_clone = client_secret.clone();
    let resource_clone = resource.map(ToOwned::to_owned);

    let server_task = tokio::spawn(async move {
        let serve_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let outcome = match tokio::time::timeout(OAUTH_CALLBACK_TIMEOUT, code_rx).await {
            Ok(Ok(Ok(code))) => {
                exchange_authorization_code(
                    &token_ep,
                    &code,
                    &redirect_clone,
                    &code_verifier,
                    &client_id_clone,
                    client_secret_clone.as_deref(),
                    resource_clone.as_deref(),
                )
                .await
            }
            Ok(Ok(Err(err))) => Err(err),
            Ok(Err(_)) => Err("OAuth callback listener closed before completion".to_owned()),
            Err(_) => Err("OAuth sign-in timed out after 5 minutes".to_owned()),
        };

        // Give the browser a moment to finish reading the HTML confirmation page before stopping.
        tokio::time::sleep(Duration::from_millis(250)).await;
        serve_task.abort();
        let _ = done_tx.send(outcome);
    });

    Ok(StartedOAuthFlow {
        authorize_url: auth_url.to_string(),
        redirect_uri,
        client_id,
        completion: done_rx,
        server_task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_pair_is_url_safe_and_sha256_consistent() {
        let (verifier, challenge) = generate_pkce_pair();
        assert!(verifier.len() >= 43);
        assert!(!verifier.contains('='));
        assert!(!challenge.contains('='));
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }
}
