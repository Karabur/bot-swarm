//! Outbound Slack Socket Mode client and envelope handler (`T4.3`, `FR-S4`).

use crate::error::{CoreError, Result};
use crate::triggers::{IntegrationDispatcher, IntegrationEvent};
use bs_proto::SessionId;
use bs_vault::{OutgoingHttpRequest, VaultHttpClient};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_tungstenite::tungstenite::Message;

/// Base URL of the Slack Web API.
pub const SLACK_API_BASE: &str = "https://slack.com";

/// Result of processing a single Slack Socket Mode text frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackFrameOutcome {
    /// Immediate JSON acknowledgment payload (`{"envelope_id": "..."}`) if an envelope_id was present.
    pub ack_json: Option<String>,
    /// Automation sessions spawned by dispatching the event (if `type == "events_api"`).
    pub spawned_sessions: Vec<SessionId>,
    /// True if Slack requested the client to disconnect and reconnect (`type == "disconnect"`).
    pub disconnect_requested: bool,
}

#[derive(Debug, Deserialize)]
struct SlackSocketEnvelope {
    #[serde(default)]
    envelope_id: Option<String>,
    #[serde(rename = "type")]
    frame_type: String,
    #[serde(default)]
    payload: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct SlackAck<'a> {
    envelope_id: &'a str,
}

/// Outbound Slack Socket Mode frame processor & stream runner (`T4.3`).
#[derive(Debug, Clone)]
pub struct SlackSocketClient {
    dispatcher: Arc<IntegrationDispatcher>,
}

impl SlackSocketClient {
    /// Creates a [`SlackSocketClient`] wired to `dispatcher`.
    pub fn new(dispatcher: Arc<IntegrationDispatcher>) -> Self {
        Self { dispatcher }
    }

    /// Requests a fresh Socket Mode WebSocket URL via Slack's `apps.connections.open` API
    /// using [`VaultHttpClient`] so the `xapp-...` token never enters agent context.
    pub async fn open_connection_url(
        http_client: &VaultHttpClient,
        session_id: &SessionId,
        app_token_placeholder: &str,
    ) -> Result<String> {
        Self::open_connection_url_at(
            http_client,
            session_id,
            app_token_placeholder,
            SLACK_API_BASE,
        )
        .await
    }

    /// Like [`Self::open_connection_url`] against another API base (tests use a local server).
    pub async fn open_connection_url_at(
        http_client: &VaultHttpClient,
        session_id: &SessionId,
        app_token_placeholder: &str,
        api_base: &str,
    ) -> Result<String> {
        let req = OutgoingHttpRequest::new(
            http::Method::POST,
            format!(
                "{}/api/apps.connections.open",
                api_base.trim_end_matches('/')
            ),
        )
        .with_header("Authorization", format!("Bearer {app_token_placeholder}"))
        .with_header("Content-Type", "application/x-www-form-urlencoded");

        let resp = http_client.send(session_id, req).await?;
        let json: serde_json::Value = serde_json::from_slice(&resp.body)?;
        if json["ok"].as_bool() != Some(true) {
            return Err(CoreError::InvalidOperation(format!(
                "slack apps.connections.open failed: {}",
                json["error"].as_str().unwrap_or("unknown_error")
            )));
        }
        json["url"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| CoreError::InvalidOperation("missing Socket Mode url".to_owned()))
    }

    /// Parses a single Slack Socket Mode JSON frame, prepares the immediate `envelope_id` ack,
    /// and dispatches `events_api` payloads to [`IntegrationDispatcher`].
    pub async fn process_text_frame(&self, raw_json: &str) -> Result<SlackFrameOutcome> {
        let envelope: SlackSocketEnvelope = serde_json::from_str(raw_json)?;
        let ack_json = envelope
            .envelope_id
            .as_deref()
            .map(|id| serde_json::to_string(&SlackAck { envelope_id: id }))
            .transpose()?;

        if envelope.frame_type == "disconnect" {
            return Ok(SlackFrameOutcome {
                ack_json,
                spawned_sessions: Vec::new(),
                disconnect_requested: true,
            });
        }

        let mut spawned_sessions = Vec::new();
        if envelope.frame_type == "events_api" {
            let inner_event = &envelope.payload["event"];
            let event_name = inner_event["type"]
                .as_str()
                .unwrap_or("events_api")
                .to_owned();
            let delivery_id = envelope.payload["event_id"]
                .as_str()
                .map(ToOwned::to_owned)
                .or(envelope.envelope_id);

            let integration_event = IntegrationEvent {
                connector: "slack".to_owned(),
                event: event_name,
                payload: envelope.payload,
                verified_signature: true,
                delivery_id,
            };
            spawned_sessions = self.dispatcher.dispatch_event(integration_event).await?;
        }

        Ok(SlackFrameOutcome {
            ack_json,
            spawned_sessions,
            disconnect_requested: false,
        })
    }

    /// Opens the Socket Mode WebSocket at `url` (from [`Self::open_connection_url`]) and runs
    /// the message loop until Slack asks for a reconnect or the socket closes. Returns the
    /// number of frames handled.
    pub async fn run_url(&self, url: &str) -> Result<usize> {
        let (socket, _) = tokio_tungstenite::connect_async(url).await.map_err(|err| {
            CoreError::InvalidOperation(format!("websocket connect failed: {err}"))
        })?;
        self.run_stream(socket).await
    }

    /// Runs the Socket Mode message loop over any WebSocket `Stream + Sink`
    /// (works with both `tokio_tungstenite` live sockets and in-memory `tokio::io::duplex` streams).
    pub async fn run_stream<S, E>(&self, mut stream: S) -> Result<usize>
    where
        S: Stream<Item = std::result::Result<Message, E>> + Sink<Message, Error = E> + Unpin,
        E: std::fmt::Display,
    {
        let mut processed = 0usize;
        while let Some(next_msg) = stream.next().await {
            let msg = next_msg
                .map_err(|err| CoreError::InvalidOperation(format!("websocket error: {err}")))?;
            match msg {
                Message::Text(text) => {
                    let outcome = self.process_text_frame(&text).await?;
                    if let Some(ack) = outcome.ack_json {
                        stream
                            .send(Message::Text(ack.into()))
                            .await
                            .map_err(|err| {
                                CoreError::InvalidOperation(format!(
                                    "websocket ack send failed: {err}"
                                ))
                            })?;
                    }
                    processed += 1;
                    if outcome.disconnect_requested {
                        break;
                    }
                }
                Message::Ping(payload) => {
                    stream.send(Message::Pong(payload)).await.map_err(|err| {
                        CoreError::InvalidOperation(format!("websocket pong failed: {err}"))
                    })?;
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(processed)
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
    use bs_proto::{BotId, BotManifest, NodeId, TriggerAction, TriggerSpec};
    use bs_sandbox::WorktreeManager;
    use bs_storage::StorageDb;
    use std::pin::Pin;
    use std::sync::atomic::AtomicBool;
    use std::task::{Context, Poll};
    use tempfile::TempDir;
    use tokio::sync::mpsc as tokio_mpsc;

    struct NoopExecutor;
    impl SessionExecutor for NoopExecutor {
        fn execute_turn(
            &self,
            ctx: SessionTurnContext,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(async move { Ok(SessionTurnResult::completed(ctx.title)) })
        }
    }

    struct DuplexMessageChannel {
        rx: tokio_mpsc::UnboundedReceiver<std::result::Result<Message, String>>,
        tx: tokio_mpsc::UnboundedSender<Message>,
    }

    impl Stream for DuplexMessageChannel {
        type Item = std::result::Result<Message, String>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.rx.poll_recv(cx)
        }
    }

    impl Sink<Message> for DuplexMessageChannel {
        type Error = String;

        fn poll_ready(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<std::result::Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: Message) -> std::result::Result<(), Self::Error> {
            self.tx.send(item).map_err(|e| e.to_string())
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<std::result::Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<std::result::Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn slack_socket_client_acknowledges_envelope_and_dispatches_events_api() -> Result<()> {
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

        let clock = Arc::new(ManualTestClock::new(1_767_225_600_000));
        let dispatcher = Arc::new(IntegrationDispatcher::new(
            node_id,
            db.clone(),
            sess_sched,
            gate,
            clock,
            Arc::new(AtomicBool::new(false)),
        ));

        let bot_id = BotId::new("bot_slack");
        dispatcher.register_trusted_manifest(
            None,
            bot_id.clone(),
            &BotManifest {
                id: Some(bot_id),
                name: "SlackBot".to_owned(),
                role: None,
                harness: "claude".to_owned(),
                max_concurrent_sessions: 2,
                triggers: vec![TriggerSpec::Integration {
                    id: Some("mention".to_owned()),
                    connector: "slack".to_owned(),
                    event: "app_mention".to_owned(),
                    filter: None,
                    cooldown_sec: None,
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "Reply to Slack".to_owned(),
                    },
                }],
                allowed_secrets: Vec::new(),
                cli_mode: None,
                model: None,
                effort: None,
                coordinator: false,
            },
        );

        let client = SlackSocketClient::new(dispatcher);
        let (in_tx, in_rx) = tokio_mpsc::unbounded_channel();
        let (out_tx, mut out_rx) = tokio_mpsc::unbounded_channel();
        let channel = DuplexMessageChannel {
            rx: in_rx,
            tx: out_tx,
        };

        let event_frame = serde_json::json!({
            "envelope_id": "env_001",
            "type": "events_api",
            "payload": {
                "event_id": "Ev123",
                "event": {
                    "type": "app_mention",
                    "text": "<@U123> deploy status?"
                }
            }
        })
        .to_string();
        let disconnect_frame = serde_json::json!({
            "type": "disconnect",
            "reason": "refresh_requested"
        })
        .to_string();

        in_tx.send(Ok(Message::Text(event_frame.into())))?;
        in_tx.send(Ok(Message::Text(disconnect_frame.into())))?;
        drop(in_tx);

        let count = client.run_stream(channel).await?;
        assert_eq!(count, 2);

        let ack_msg = out_rx.recv().await.expect("ack sent");
        assert_eq!(
            ack_msg,
            Message::Text("{\"envelope_id\":\"env_001\"}".into())
        );

        let sessions = db.sessions().list_sessions(None, None).await?;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].kind, bs_proto::SessionKind::Automation);
        Ok(())
    }
}
