//! Integration triggers end to end (`T4.3`): a signed webhook and a Slack Socket Mode event
//! start an `automation` session for a trusted Bot; a bad signature starts nothing.

use anyhow::{anyhow, Result};
use bs_core::{
    AllowAllV1PolicyGate, BoxFuture, CancellationToken, Clock, SessionExecutor, SessionScheduler,
    SessionTurnContext, SessionTurnResult, SystemClock, TriggerScheduler, WorldHub,
};
use bs_proto::{BotId, BotManifest, NodeId, PolicyGate, TriggerProvenance};
use bs_runtime::integrations::{
    add_webhook_hook, load_integration_settings, save_integration_settings, set_slack_app_token,
    IntegrationService,
};
use bs_runtime::trigger_host::{TriggerHost, TriggerHostOptions};
use bs_storage::{BotRecord, ConfigTrustVerifier, StorageDb, StoredTrustStatus};
use bs_vault::{
    InMemorySecretStore, ReqwestTransport, SecretLeaseManager, SecretScrubber, SecretStore,
    VaultHttpClient, VaultHttpClientConfig,
};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

const BOT: &str = "bot_ops";
const BOT_TOML: &str = r#"
name = "Ops"
harness = "claude"

[[triggers]]
id = "merged"
kind = "integration"
connector = "github"
event = "pull_request.merged"
action = { session_prompt = "A pull request was merged" }

[[triggers]]
id = "mention"
kind = "integration"
connector = "slack"
event = "app_mention"
action = { session_prompt = "Someone mentioned the app in Slack" }
"#;
const HOOK_SECRET: &str = "whsec_test_0123456789";
const SLACK_TOKEN: &str = "xapp-1-TEST-0123456789";

struct RecordingExecutor {
    turns: Mutex<Vec<(String, Option<TriggerProvenance>)>>,
}

impl SessionExecutor for RecordingExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        self.turns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((ctx.input_prompt.clone(), None));
        Box::pin(async move { Ok(SessionTurnResult::completed("ok")) })
    }
}

impl RecordingExecutor {
    async fn wait_for(&self, count: usize) -> Result<Vec<String>> {
        for _ in 0..250 {
            let turns: Vec<String> = self
                .turns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|(p, _)| p.clone())
                .collect();
            if turns.len() >= count {
                return Ok(turns);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(anyhow!("expected {count} turns"))
    }

    fn count(&self) -> usize {
        self.turns.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

struct Env {
    _dir: tempfile::TempDir,
    db: StorageDb,
    store: Arc<dyn SecretStore>,
    exec: Arc<RecordingExecutor>,
    host: Arc<TriggerHost>,
}

async fn setup() -> Result<Env> {
    let dir = tempfile::tempdir()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let node_id = NodeId::new("node_test");
    let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    let gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let exec = Arc::new(RecordingExecutor {
        turns: Mutex::new(Vec::new()),
    });
    let sessions = Arc::new(SessionScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&hub),
        Arc::clone(&gate),
        Arc::clone(&exec) as Arc<dyn SessionExecutor>,
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));
    let workspace = dir.path().join("bots").join("ops");
    std::fs::create_dir_all(&workspace)?;
    let bot_toml = workspace.join("bot.toml");
    std::fs::write(&bot_toml, BOT_TOML)?;
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
    let manifest: BotManifest = toml::from_str(BOT_TOML)?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id: BotId::new(BOT),
            workspace_path: workspace.to_string_lossy().into_owned(),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    sessions.register_bot(None, BotId::new(BOT), manifest, Some(workspace));

    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let paused = Arc::new(AtomicBool::new(false));
    let timers = Arc::new(TriggerScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&sessions),
        Arc::clone(&gate),
        Arc::clone(&clock),
        Arc::clone(&paused),
    ));
    let host = TriggerHost::with_timer_scheduler(
        node_id,
        db.clone(),
        hub,
        sessions,
        gate,
        paused,
        clock,
        timers,
    );
    host.start(TriggerHostOptions {
        run_timer_loop: false,
        watch_os_events: false,
    })
    .await;
    Ok(Env {
        _dir: dir,
        db,
        store: Arc::new(InMemorySecretStore::new()),
        exec,
        host,
    })
}

fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

fn github_signature(body: &[u8]) -> Result<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(HOOK_SECRET.as_bytes())?;
    mac.update(body);
    Ok(format!(
        "sha256={}",
        hex::encode(mac.finalize().into_bytes())
    ))
}

#[tokio::test]
async fn a_signed_github_webhook_starts_the_bots_automation_and_a_bad_one_does_not() -> Result<()> {
    let env = setup().await?;
    let service = IntegrationService::new(
        env.db.clone(),
        Arc::clone(&env.store),
        Arc::clone(env.host.integrations()),
        None,
    );

    // Off by default: nothing listens.
    let status = service.apply().await;
    assert!(status.webhook_listening.is_none());

    add_webhook_hook(
        &env.db,
        Arc::clone(&env.store),
        "user",
        "github",
        "main-repo",
        Zeroizing::new(HOOK_SECRET.to_owned()),
    )
    .await
    .map_err(anyhow::Error::msg)?;
    let mut settings = load_integration_settings(&env.db).await;
    settings.webhooks.enabled = true;
    settings.webhooks.port = free_port()?;
    save_integration_settings(&env.db, "user", settings)
        .await
        .map_err(anyhow::Error::msg)?;
    let status = service.apply().await;
    let base = status
        .webhook_listening
        .ok_or_else(|| anyhow!("not listening: {:?}", status.webhook_error))?;
    assert!(base.starts_with("http://127.0.0.1:"), "{base}");

    let view = service.view().await;
    assert!(view.hooks_without_secret.is_empty());
    assert!(!serde_json::to_string(&view)?.contains(HOOK_SECRET));

    let body = serde_json::to_vec(&serde_json::json!({
        "action": "closed",
        "pull_request": { "merged": true, "number": 7 }
    }))?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("{base}/webhooks/github/main-repo");

    // A tampered body and an unknown hook are refused before any Bot runs.
    let tampered = client
        .post(&url)
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", github_signature(b"{}")?)
        .body(body.clone())
        .send()
        .await?;
    assert_eq!(tampered.status(), 401);
    let unknown = client
        .post(format!("{base}/webhooks/github/other"))
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", github_signature(&body)?)
        .body(body.clone())
        .send()
        .await?;
    assert_eq!(unknown.status(), 401);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(env.exec.count(), 0);

    // The signed delivery starts the Bot's automation session.
    let accepted = client
        .post(&url)
        .header("x-github-event", "pull_request")
        .header("x-github-delivery", "d-1")
        .header("x-hub-signature-256", github_signature(&body)?)
        .body(body.clone())
        .send()
        .await?;
    assert_eq!(accepted.status(), 202);
    let turns = env.exec.wait_for(1).await?;
    assert!(turns[0].contains("A pull request was merged"), "{turns:?}");

    // Turning webhooks off closes the listener.
    let mut settings = load_integration_settings(&env.db).await;
    settings.webhooks.enabled = false;
    save_integration_settings(&env.db, "user", settings)
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(service.apply().await.webhook_listening.is_none());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = client
        .post(&url)
        .header("x-github-event", "pull_request")
        .header("x-hub-signature-256", github_signature(&body)?)
        .body(body)
        .send()
        .await;
    assert!(after.is_err(), "the listener still answers: {after:?}");
    assert_eq!(env.exec.count(), 1);
    Ok(())
}

#[tokio::test]
async fn slack_socket_mode_events_start_the_bots_automation() -> Result<()> {
    use axum::extract::ws::{Message as WsMessage, WebSocketUpgrade};
    use axum::routing::{get, post};

    let env = setup().await?;

    // A local fake of Slack: `apps.connections.open` checks the token and hands out a
    // WebSocket URL; the socket sends one `app_mention` envelope and waits for the ack.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (auth_tx, mut auth_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (ack_tx, mut ack_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let app = axum::Router::new()
        .route(
            "/api/apps.connections.open",
            post(move |headers: axum::http::HeaderMap| {
                let auth_tx = auth_tx.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    let _ = auth_tx.send(auth);
                    axum::Json(serde_json::json!({
                        "ok": true,
                        "url": format!("ws://{addr}/socket"),
                    }))
                }
            }),
        )
        .route(
            "/socket",
            get(move |ws: WebSocketUpgrade| {
                let ack_tx = ack_tx.clone();
                async move {
                    ws.on_upgrade(move |mut socket| async move {
                        let envelope = serde_json::json!({
                            "envelope_id": "env-1",
                            "type": "events_api",
                            "payload": {
                                "event_id": "Ev1",
                                "event": { "type": "app_mention", "text": "<@bot> hi" }
                            }
                        });
                        let _ = socket
                            .send(WsMessage::Text(envelope.to_string().into()))
                            .await;
                        if let Some(Ok(WsMessage::Text(ack))) = socket.next().await {
                            let _ = ack_tx.send(ack.to_string());
                        }
                        // Stay open, like Slack, until the client goes.
                        while socket.next().await.is_some() {}
                    })
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // The local fake speaks plain HTTP, so the vault client allows localhost here.
    let leases = Arc::new(SecretLeaseManager::new(Arc::clone(&env.store)));
    let http = Arc::new(VaultHttpClient::with_config(
        Arc::clone(&leases),
        Arc::new(SecretScrubber::empty()),
        Arc::new(ReqwestTransport::new()?),
        VaultHttpClientConfig {
            allow_insecure_localhost_for_tests: true,
            ..VaultHttpClientConfig::default()
        },
    ));
    let service = IntegrationService::with_slack_api_base(
        env.db.clone(),
        Arc::clone(&env.store),
        Arc::clone(env.host.integrations()),
        Some((http, leases)),
        &format!("http://{addr}"),
    );

    // A token that is not an app-level token is refused.
    assert!(set_slack_app_token(
        &env.db,
        Arc::clone(&env.store),
        "user",
        Some(Zeroizing::new("xoxb-wrong".to_owned()))
    )
    .await
    .is_err());
    set_slack_app_token(
        &env.db,
        Arc::clone(&env.store),
        "user",
        Some(Zeroizing::new(SLACK_TOKEN.to_owned())),
    )
    .await
    .map_err(anyhow::Error::msg)?;
    let mut settings = load_integration_settings(&env.db).await;
    settings.slack.enabled = true;
    save_integration_settings(&env.db, "user", settings)
        .await
        .map_err(anyhow::Error::msg)?;
    service.apply().await;

    // The token reached Slack (outside any agent), the envelope was acknowledged, and the
    // mention started the Bot's automation.
    let auth = tokio::time::timeout(Duration::from_secs(10), auth_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("Slack saw no request"))?;
    assert_eq!(auth, format!("Bearer {SLACK_TOKEN}"));
    let ack = tokio::time::timeout(Duration::from_secs(10), ack_rx.recv())
        .await?
        .ok_or_else(|| anyhow!("no ack"))?;
    assert_eq!(ack, r#"{"envelope_id":"env-1"}"#);
    let turns = env.exec.wait_for(1).await?;
    assert!(turns[0].contains("mentioned the app in Slack"), "{turns:?}");
    assert_eq!(service.status().slack, "connected");
    Ok(())
}
