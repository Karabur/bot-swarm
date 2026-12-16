//! Verified inbound HMAC-SHA256 webhook router (`axum`) for GitHub, Slack, and Linear (`T4.3`, `SEC-U4`).

use crate::triggers::scheduler::Clock;
use crate::triggers::{IntegrationDispatcher, IntegrationEvent};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use bs_vault::SecretStore;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Default maximum allowed replay skew for Slack webhook timestamps (`300s`).
pub const DEFAULT_SLACK_REPLAY_WINDOW_SEC: i64 = 300;

/// Configuration for a single registered webhook endpoint `(connector, hook_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookHookConfig {
    /// Secret name stored in [`SecretStore`] used to verify the HMAC signature.
    pub secret_name: String,
    /// Replay timestamp tolerance in seconds (used by Slack `X-Slack-Request-Timestamp`).
    pub max_replay_skew_sec: i64,
}

impl WebhookHookConfig {
    /// Creates a [`WebhookHookConfig`] with the default `300s` replay window.
    pub fn new(secret_name: impl Into<String>) -> Self {
        Self {
            secret_name: secret_name.into(),
            max_replay_skew_sec: DEFAULT_SLACK_REPLAY_WINDOW_SEC,
        }
    }
}

/// Shared state for [`webhook_router`].
pub struct WebhookState {
    secret_store: Arc<dyn SecretStore>,
    dispatcher: Arc<IntegrationDispatcher>,
    clock: Arc<dyn Clock>,
    hooks: RwLock<HashMap<(String, String), WebhookHookConfig>>,
}

impl std::fmt::Debug for WebhookState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookState").finish_non_exhaustive()
    }
}

impl WebhookState {
    /// Creates a new [`WebhookState`] backed by `secret_store`, `dispatcher`, and `clock`.
    pub fn new(
        secret_store: Arc<dyn SecretStore>,
        dispatcher: Arc<IntegrationDispatcher>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            secret_store,
            dispatcher,
            clock,
            hooks: RwLock::new(HashMap::new()),
        }
    }

    /// Registers a secret lookup binding for `POST /webhooks/:connector/:hook_id`.
    pub fn register_hook(
        &self,
        connector: impl Into<String>,
        hook_id: impl Into<String>,
        config: WebhookHookConfig,
    ) {
        let key = (connector.into().to_ascii_lowercase(), hook_id.into());
        let mut guard = self
            .hooks
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(key, config);
    }
}

/// Builds the Axum webhook router handling `POST /webhooks/:connector/:hook_id`.
pub fn webhook_router(state: Arc<WebhookState>) -> Router {
    Router::new()
        .route("/webhooks/{connector}/{hook_id}", post(handle_webhook))
        .with_state(state)
}

async fn handle_webhook(
    State(state): State<Arc<WebhookState>>,
    AxumPath((connector, hook_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let norm_connector = connector.to_ascii_lowercase();
    let hook_cfg = {
        let guard = state
            .hooks
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(&(norm_connector.clone(), hook_id)).cloned()
    };

    let Some(hook_cfg) = hook_cfg else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unregistered webhook" })),
        )
            .into_response();
    };

    let Ok(secret) = state.secret_store.get_secret(&hook_cfg.secret_name) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "missing webhook secret" })),
        )
            .into_response();
    };

    let verified = match norm_connector.as_str() {
        "github" => verify_github_signature(&headers, &body, secret.as_bytes()),
        "slack" => verify_slack_signature(
            &headers,
            &body,
            secret.as_bytes(),
            state.clock.now_ms() / 1000,
            hook_cfg.max_replay_skew_sec,
        ),
        "linear" => verify_linear_signature(&headers, &body, secret.as_bytes()),
        _ => false,
    };

    if !verified {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "invalid webhook signature" })),
        )
            .into_response();
    }

    let payload: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(val) => val,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid JSON payload" })),
            )
                .into_response();
        }
    };

    let (event_name, delivery_id) = extract_event_metadata(&norm_connector, &headers, &payload);
    let integration_event = IntegrationEvent {
        connector: norm_connector,
        event: event_name,
        payload,
        verified_signature: true,
        delivery_id,
    };

    match state.dispatcher.dispatch_event(integration_event).await {
        Ok(session_ids) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "accepted": true,
                "spawned_sessions": session_ids,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn verify_github_signature(headers: &HeaderMap, body: &[u8], secret: &[u8]) -> bool {
    let Some(sig_hdr) = header_str(headers, "x-hub-signature-256") else {
        return false;
    };
    let Some(hex_sig) = sig_hdr.strip_prefix("sha256=") else {
        return false;
    };
    verify_hmac_sha256_hex(secret, body, hex_sig)
}

fn verify_linear_signature(headers: &HeaderMap, body: &[u8], secret: &[u8]) -> bool {
    let Some(hex_sig) = header_str(headers, "linear-signature") else {
        return false;
    };
    verify_hmac_sha256_hex(secret, body, hex_sig)
}

fn verify_slack_signature(
    headers: &HeaderMap,
    body: &[u8],
    secret: &[u8],
    now_sec: i64,
    max_skew_sec: i64,
) -> bool {
    let Some(ts_str) = header_str(headers, "x-slack-request-timestamp") else {
        return false;
    };
    let Ok(ts_sec) = ts_str.parse::<i64>() else {
        return false;
    };
    if (now_sec - ts_sec).abs() > max_skew_sec {
        return false;
    }

    let Some(sig_hdr) = header_str(headers, "x-slack-signature") else {
        return false;
    };
    let Some(hex_sig) = sig_hdr.strip_prefix("v0=") else {
        return false;
    };

    let Ok(body_str) = std::str::from_utf8(body) else {
        return false;
    };
    let signing_base = format!("v0:{ts_sec}:{body_str}");
    verify_hmac_sha256_hex(secret, signing_base.as_bytes(), hex_sig)
}

fn verify_hmac_sha256_hex(secret: &[u8], message: &[u8], provided_hex: &str) -> bool {
    let Ok(provided_bytes) = hex::decode(provided_hex.trim()) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return false;
    };
    mac.update(message);
    let expected = mac.finalize().into_bytes();
    expected.as_slice().ct_eq(provided_bytes.as_slice()).into()
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_event_metadata(
    connector: &str,
    headers: &HeaderMap,
    payload: &serde_json::Value,
) -> (String, Option<String>) {
    match connector {
        "github" => {
            let base = header_str(headers, "x-github-event").unwrap_or("webhook");
            let delivery = header_str(headers, "x-github-delivery").map(ToOwned::to_owned);
            let event_name = if base == "pull_request"
                && payload["action"].as_str() == Some("closed")
                && payload["pull_request"]["merged"].as_bool() == Some(true)
            {
                "pull_request.merged".to_owned()
            } else if let Some(action) = payload["action"].as_str() {
                format!("{base}.{action}")
            } else {
                base.to_owned()
            };
            (event_name, delivery)
        }
        "slack" => {
            let event_name = payload["event"]["type"]
                .as_str()
                .or_else(|| payload["type"].as_str())
                .unwrap_or("event_callback")
                .to_owned();
            let delivery = payload["event_id"].as_str().map(ToOwned::to_owned);
            (event_name, delivery)
        }
        "linear" => {
            let typ = payload["type"]
                .as_str()
                .unwrap_or("webhook")
                .to_ascii_lowercase();
            let action = payload["action"]
                .as_str()
                .map(|a| format!(".{}", a.to_ascii_lowercase()))
                .unwrap_or_default();
            let delivery = header_str(headers, "linear-delivery").map(ToOwned::to_owned);
            (format!("{typ}{action}"), delivery)
        }
        other => (other.to_owned(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::AllowAllV1PolicyGate;
    use crate::scheduler::{
        BoxFuture, CancellationToken, SessionExecutor, SessionScheduler, SessionTurnContext,
        SessionTurnResult,
    };
    use crate::triggers::scheduler::ManualTestClock;
    use crate::world_hub::WorldHub;
    use anyhow::Result;
    use axum::body::Body;
    use axum::http::Request;
    use bs_proto::{
        BotId, BotManifest, NodeId, SessionKind, TriggerAction, TriggerProvenance, TriggerSpec,
    };
    use bs_sandbox::WorktreeManager;
    use bs_storage::StorageDb;
    use bs_vault::InMemorySecretStore;
    use std::sync::atomic::AtomicBool;
    use tempfile::TempDir;
    use tower::ServiceExt;

    struct NoopExecutor;
    impl SessionExecutor for NoopExecutor {
        fn execute_turn(
            &self,
            ctx: SessionTurnContext,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(async move { Ok(SessionTurnResult::completed(format!("ok: {}", ctx.title))) })
        }
    }

    fn sign_hmac_hex(secret: &[u8], payload: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(secret).expect("valid hmac key");
        mac.update(payload);
        hex::encode(mac.finalize().into_bytes())
    }

    #[tokio::test]
    async fn github_slack_linear_webhooks_verify_hmac_and_reject_tampering_or_replay() -> Result<()>
    {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_local");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let sess_sched = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            hub,
            gate.clone(),
            Arc::new(NoopExecutor),
            Arc::new(WorktreeManager::new()),
        ));

        let clock = Arc::new(ManualTestClock::new(1_767_225_600_000)); // 1767225600s
        let paused = Arc::new(AtomicBool::new(false));
        let dispatcher = Arc::new(IntegrationDispatcher::new(
            node_id,
            db.clone(),
            sess_sched,
            gate,
            clock.clone(),
            paused,
        ));

        let bot_id = BotId::new("bot_release");
        dispatcher.register_trusted_manifest(
            None,
            bot_id.clone(),
            &BotManifest {
                id: Some(bot_id),
                name: "Release".to_owned(),
                role: None,
                harness: "claude".to_owned(),
                max_concurrent_sessions: 4,
                triggers: vec![
                    TriggerSpec::Integration {
                        id: Some("pr_merged".to_owned()),
                        connector: "github".to_owned(),
                        event: "pull_request.merged".to_owned(),
                        filter: Some(serde_json::json!({ "pull_request": { "merged": true } })),
                        cooldown_sec: None,
                        action: TriggerAction::SessionPrompt {
                            session_prompt: "Verify merged PR".to_owned(),
                        },
                    },
                    TriggerSpec::Integration {
                        id: Some("slack_mention".to_owned()),
                        connector: "slack".to_owned(),
                        event: "app_mention".to_owned(),
                        filter: None,
                        cooldown_sec: None,
                        action: TriggerAction::SessionPrompt {
                            session_prompt: "Respond to Slack mention".to_owned(),
                        },
                    },
                    TriggerSpec::Integration {
                        id: Some("linear_issue".to_owned()),
                        connector: "linear".to_owned(),
                        event: "issue.update".to_owned(),
                        filter: None,
                        cooldown_sec: None,
                        action: TriggerAction::SessionPrompt {
                            session_prompt: "Triage updated Linear issue".to_owned(),
                        },
                    },
                ],
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
        );

        let store = Arc::new(InMemorySecretStore::new());
        store.put_secret("gh_hook_sec", "gh_secret_123".to_owned().into())?;
        store.put_secret("slack_signing", "slack_secret_456".to_owned().into())?;
        store.put_secret("linear_hook", "linear_secret_789".to_owned().into())?;

        let state = Arc::new(WebhookState::new(store, dispatcher, clock));
        state.register_hook("github", "main", WebhookHookConfig::new("gh_hook_sec"));
        state.register_hook("slack", "main", WebhookHookConfig::new("slack_signing"));
        state.register_hook("linear", "main", WebhookHookConfig::new("linear_hook"));

        let app = webhook_router(state);

        // 1. Valid GitHub pull_request.merged -> 202 Accepted + Automation session with ExternalIntegration provenance.
        let gh_body = serde_json::to_vec(&serde_json::json!({
            "action": "closed",
            "pull_request": { "number": 42, "merged": true }
        }))?;
        let gh_sig = format!("sha256={}", sign_hmac_hex(b"gh_secret_123", &gh_body));
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/github/main")
                    .header("x-github-event", "pull_request")
                    .header("x-hub-signature-256", gh_sig)
                    .body(Body::from(gh_body))?,
            )
            .await?;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let resp_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64).await?;
        let resp_json: serde_json::Value = serde_json::from_slice(&resp_bytes)?;
        let spawned_id: bs_proto::SessionId =
            serde_json::from_value(resp_json["spawned_sessions"][0].clone())?;
        let sess = db
            .sessions()
            .get_session(&spawned_id)
            .await?
            .expect("session persisted");
        assert_eq!(sess.kind, SessionKind::Automation);
        assert_eq!(
            sess.trigger_provenance,
            Some(TriggerProvenance::ExternalIntegration {
                connector: "github".to_owned(),
                verified_signature: true,
            })
        );

        // 2. Tampered GitHub payload -> 401 Unauthorized & 0 extra sessions.
        let tampered_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/github/main")
                    .header("x-github-event", "pull_request")
                    .header("x-hub-signature-256", "sha256=deadbeef")
                    .body(Body::from("{\"action\":\"closed\"}"))?,
            )
            .await?;
        assert_eq!(tampered_resp.status(), StatusCode::UNAUTHORIZED);

        // 3. Stale Slack timestamp (> 300s) -> 401 Unauthorized even with valid HMAC.
        let stale_ts = 1_767_225_600i64 - 305;
        let slack_body = br#"{"type":"event_callback","event":{"type":"app_mention","text":"hi"}}"#;
        let stale_base = format!("v0:{stale_ts}:{}", std::str::from_utf8(slack_body)?);
        let stale_sig = format!(
            "v0={}",
            sign_hmac_hex(b"slack_secret_456", stale_base.as_bytes())
        );
        let stale_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/slack/main")
                    .header("x-slack-request-timestamp", stale_ts.to_string())
                    .header("x-slack-signature", stale_sig)
                    .body(Body::from(slack_body.as_slice()))?,
            )
            .await?;
        assert_eq!(stale_resp.status(), StatusCode::UNAUTHORIZED);

        // 4. Fresh Slack signature -> 202 Accepted.
        let fresh_ts = 1_767_225_600i64 - 10;
        let fresh_base = format!("v0:{fresh_ts}:{}", std::str::from_utf8(slack_body)?);
        let fresh_sig = format!(
            "v0={}",
            sign_hmac_hex(b"slack_secret_456", fresh_base.as_bytes())
        );
        let fresh_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/slack/main")
                    .header("x-slack-request-timestamp", fresh_ts.to_string())
                    .header("x-slack-signature", fresh_sig)
                    .body(Body::from(slack_body.as_slice()))?,
            )
            .await?;
        assert_eq!(fresh_resp.status(), StatusCode::ACCEPTED);

        // 5. Valid Linear signature -> 202 Accepted.
        let lin_body = br#"{"type":"Issue","action":"update","data":{"identifier":"ACME-42"}}"#;
        let lin_sig = sign_hmac_hex(b"linear_secret_789", lin_body);
        let lin_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/linear/main")
                    .header("linear-signature", lin_sig)
                    .body(Body::from(lin_body.as_slice()))?,
            )
            .await?;
        assert_eq!(lin_resp.status(), StatusCode::ACCEPTED);

        let all_sessions = db.sessions().list_sessions(None, None).await?;
        assert_eq!(all_sessions.len(), 3);
        Ok(())
    }
}
