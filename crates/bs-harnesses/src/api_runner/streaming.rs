//! Incremental Server-Sent Events decoding and live delta emission for the Native API loop
//! (`T3.6`, `FR-S7`, `SEC-U3`).
//!
//! Provider replies arrive as `text/event-stream` chunks split at arbitrary byte offsets.
//! [`SseDecoder`] turns the chunks into complete events, a [`ProviderStream`] turns events into
//! text and thinking deltas while it assembles tool calls, and [`DeltaEmitter`] scrubs the deltas
//! before they leave as [`HarnessEvent`]s.

use crate::api_runner::{anthropic, gemini, openai_compat, ApiProviderKind, ApiProviderResponse};
use crate::error::{HarnessError, Result};
use crate::runner::{CancellationToken, HarnessEvent};
use bs_vault::{ChunkScrubber, SecretScrubber, StreamingHttpResponse};
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Largest SSE line or event the decoder buffers before it gives up.
const MAX_SSE_EVENT_BYTES: usize = 16 * 1024 * 1024;

/// One dispatched Server-Sent Event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// Value of the `event:` field, if any.
    pub event: Option<String>,
    /// `data:` lines joined with `\n`.
    pub data: String,
}

/// Incremental `text/event-stream` decoder (WHATWG SSE framing).
///
/// Bytes may be split anywhere, including inside a line or inside a multi-byte UTF-8 character:
/// the decoder only decodes complete lines.
#[derive(Debug, Default)]
pub struct SseDecoder {
    line_buf: Vec<u8>,
    event: Option<String>,
    data: String,
    has_data: bool,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `chunk` and returns the events it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>> {
        let mut out = Vec::new();
        let mut rest = chunk;
        while let Some(pos) = rest.iter().position(|&b| b == b'\n') {
            self.line_buf.extend_from_slice(&rest[..pos]);
            rest = &rest[pos + 1..];
            let mut line = std::mem::take(&mut self.line_buf);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut out)?;
        }
        self.line_buf.extend_from_slice(rest);
        if self.line_buf.len() + self.data.len() > MAX_SSE_EVENT_BYTES {
            return Err(HarnessError::Http(
                "provider stream sent an event larger than 16 MiB".to_owned(),
            ));
        }
        Ok(out)
    }

    /// Ends the stream: processes a final unterminated line and dispatches a pending event.
    pub fn finish(&mut self) -> Result<Vec<SseEvent>> {
        let mut out = Vec::new();
        if !self.line_buf.is_empty() {
            let mut line = std::mem::take(&mut self.line_buf);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut out)?;
        }
        self.dispatch(&mut out);
        Ok(out)
    }

    fn process_line(&mut self, line: &[u8], out: &mut Vec<SseEvent>) -> Result<()> {
        if line.is_empty() {
            self.dispatch(out);
            return Ok(());
        }
        let line = std::str::from_utf8(line)
            .map_err(|err| HarnessError::Http(format!("non-UTF-8 provider stream: {err}")))?;
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "event" => self.event = Some(value.to_owned()),
            _ => {}
        }
        Ok(())
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        let event = self.event.take();
        if !self.has_data {
            return;
        }
        self.has_data = false;
        out.push(SseEvent {
            event,
            data: std::mem::take(&mut self.data),
        });
    }
}

/// Text produced by a provider while it streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDelta {
    Text(String),
    Thinking(String),
}

/// Per-provider state that turns SSE events into deltas and a final [`ApiProviderResponse`].
pub enum ProviderStream {
    Anthropic(anthropic::AnthropicStream),
    OpenAi(openai_compat::OpenAiStream),
    Gemini(gemini::GeminiStream),
}

impl ProviderStream {
    pub fn for_provider(provider: &ApiProviderKind) -> Self {
        match provider {
            ApiProviderKind::Anthropic { .. } => Self::Anthropic(Default::default()),
            ApiProviderKind::OpenAi { .. }
            | ApiProviderKind::Xai { .. }
            | ApiProviderKind::Ollama { .. } => Self::OpenAi(Default::default()),
            ApiProviderKind::Gemini { .. } => Self::Gemini(Default::default()),
        }
    }

    /// Applies one event; pushes any text it carried to `out`.
    pub fn on_event(&mut self, event: &SseEvent, out: &mut Vec<StreamDelta>) -> Result<()> {
        let payload = event.data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return Ok(());
        }
        match self {
            Self::Anthropic(s) => s.on_event(payload, out),
            Self::OpenAi(s) => s.on_event(payload, out),
            Self::Gemini(s) => s.on_event(payload, out),
        }
    }

    /// Ends the stream and returns the assembled response.
    pub fn finish(self) -> Result<ApiProviderResponse> {
        match self {
            Self::Anthropic(s) => s.finish(),
            Self::OpenAi(s) => s.finish(),
            Self::Gemini(s) => s.finish(),
        }
    }
}

/// Parses a whole SSE body (already in memory) with `stream`.
pub fn parse_sse_text(sse: &str, mut stream: ProviderStream) -> Result<ApiProviderResponse> {
    let mut decoder = SseDecoder::new();
    let mut events = decoder.push(sse.as_bytes())?;
    events.extend(decoder.finish()?);
    let mut sink = Vec::new();
    for event in &events {
        stream.on_event(event, &mut sink)?;
    }
    stream.finish()
}

/// Scrubs a text stream chunk by chunk and only returns complete UTF-8 characters.
struct TextChunkScrubber {
    inner: ChunkScrubber,
    pending: Vec<u8>,
}

impl TextChunkScrubber {
    fn new(scrubber: Arc<SecretScrubber>) -> Self {
        Self {
            inner: ChunkScrubber::new(scrubber),
            pending: Vec::new(),
        }
    }

    fn push(&mut self, text: &str) -> String {
        let out = self.inner.push(text.as_bytes());
        self.pending.extend_from_slice(&out);
        self.take_valid()
    }

    fn finish(&mut self) -> String {
        let out = self.inner.finish();
        self.pending.extend_from_slice(&out);
        let rest = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&rest).into_owned()
    }

    fn take_valid(&mut self) -> String {
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(_) => self.pending.len(),
            Err(err) => err.valid_up_to(),
        };
        let rest = self.pending.split_off(valid);
        let done = std::mem::replace(&mut self.pending, rest);
        String::from_utf8(done).unwrap_or_default()
    }
}

/// Scrubs streamed deltas and sends them as [`HarnessEvent::AssistantTextDelta`] and
/// [`HarnessEvent::ThinkingTextDelta`].
///
/// The scrubber holds back the last few bytes of each channel, so a secret split across two
/// deltas is still redacted. [`DeltaEmitter::flush`] sends what is held back.
pub struct DeltaEmitter<'a> {
    events_tx: &'a mpsc::Sender<HarnessEvent>,
    text: TextChunkScrubber,
    thinking: TextChunkScrubber,
}

impl<'a> DeltaEmitter<'a> {
    pub fn new(scrubber: &Arc<SecretScrubber>, events_tx: &'a mpsc::Sender<HarnessEvent>) -> Self {
        Self {
            events_tx,
            text: TextChunkScrubber::new(Arc::clone(scrubber)),
            thinking: TextChunkScrubber::new(Arc::clone(scrubber)),
        }
    }

    pub async fn emit(&mut self, deltas: Vec<StreamDelta>) {
        for delta in deltas {
            match delta {
                StreamDelta::Text(t) => {
                    let safe = self.text.push(&t);
                    self.send_text(safe).await;
                }
                StreamDelta::Thinking(t) => {
                    let safe = self.thinking.push(&t);
                    self.send_thinking(safe).await;
                }
            }
        }
    }

    pub async fn flush(&mut self) {
        let thinking = self.thinking.finish();
        self.send_thinking(thinking).await;
        let text = self.text.finish();
        self.send_text(text).await;
    }

    async fn send_text(&self, text: String) {
        if !text.is_empty() {
            let _ = self
                .events_tx
                .send(HarnessEvent::AssistantTextDelta(text))
                .await;
        }
    }

    async fn send_thinking(&self, text: String) {
        if !text.is_empty() {
            let _ = self
                .events_tx
                .send(HarnessEvent::ThinkingTextDelta(text))
                .await;
        }
    }
}

/// Whether a response carries a `text/event-stream` body.
pub fn is_event_stream(resp: &StreamingHttpResponse) -> bool {
    resp.header("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
}

/// Reads a successful provider response.
///
/// An event-stream body is decoded as it arrives; text and thinking deltas go out live through
/// `events_tx`. Any other body (a provider or proxy that ignored `stream: true`) is read whole
/// and parsed by the provider's buffered parser; its thinking goes out as whole
/// [`HarnessEvent::ThinkingDelta`]s.
pub async fn read_provider_response(
    provider: &ApiProviderKind,
    mut resp: StreamingHttpResponse,
    scrubber: &Arc<SecretScrubber>,
    events_tx: &mpsc::Sender<HarnessEvent>,
    cancel: &CancellationToken,
) -> Result<ApiProviderResponse> {
    if !is_event_stream(&resp) {
        let mut body = Vec::new();
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(HarnessError::Cancelled),
                next = resp.body.next() => next,
            };
            match next {
                Some(Ok(bytes)) => body.extend_from_slice(&bytes),
                Some(Err(err)) => return Err(HarnessError::Http(err.to_string())),
                None => break,
            }
        }
        let parsed = match provider {
            ApiProviderKind::Anthropic { .. } => anthropic::parse_response(&body)?,
            ApiProviderKind::OpenAi { .. }
            | ApiProviderKind::Xai { .. }
            | ApiProviderKind::Ollama { .. } => openai_compat::parse_response(&body)?,
            ApiProviderKind::Gemini { .. } => gemini::parse_response(&body)?,
        };
        for thought in &parsed.thinking {
            let _ = events_tx
                .send(HarnessEvent::ThinkingDelta(scrubber.scrub_str(thought)))
                .await;
        }
        return Ok(parsed);
    }

    let mut decoder = SseDecoder::new();
    let mut stream = ProviderStream::for_provider(provider);
    let mut emitter = DeltaEmitter::new(scrubber, events_tx);
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(HarnessError::Cancelled),
            next = resp.body.next() => next,
        };
        let events = match next {
            Some(Ok(bytes)) => decoder.push(&bytes)?,
            Some(Err(err)) => return Err(HarnessError::Http(err.to_string())),
            None => break,
        };
        let mut deltas = Vec::new();
        for event in &events {
            stream.on_event(event, &mut deltas)?;
        }
        emitter.emit(deltas).await;
    }
    let mut deltas = Vec::new();
    for event in &decoder.finish()? {
        stream.on_event(event, &mut deltas)?;
    }
    emitter.emit(deltas).await;
    emitter.flush().await;
    stream.finish()
}

/// Reads a JSON number field as `u64` (missing or negative values give `None`).
pub(crate) fn u64_field(value: &serde_json::Value, key: &str) -> Option<u64> {
    value.get(key).and_then(serde_json::Value::as_u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_split_lines_crlf_comments_and_multiline_data() -> Result<()> {
        let raw = "event: a\r\ndata: {\"x\":\r\ndata: 1}\r\n\r\n: keep-alive\n\ndata:é\n\nevent: tail\ndata: end";
        for split in 1..raw.len() {
            let bytes = raw.as_bytes();
            let mut dec = SseDecoder::new();
            let mut events = Vec::new();
            for chunk in bytes.chunks(split) {
                events.extend(dec.push(chunk)?);
            }
            events.extend(dec.finish()?);
            assert_eq!(
                events,
                vec![
                    SseEvent {
                        event: Some("a".to_owned()),
                        data: "{\"x\":\n1}".to_owned()
                    },
                    SseEvent {
                        event: None,
                        data: "é".to_owned()
                    },
                    SseEvent {
                        event: Some("tail".to_owned()),
                        data: "end".to_owned()
                    },
                ],
                "split size {split}"
            );
        }
        Ok(())
    }

    #[test]
    fn text_chunk_scrubber_redacts_secret_split_across_deltas_and_keeps_utf8() -> Result<()> {
        let scrubber = Arc::new(
            SecretScrubber::from_secrets([("api_key", "sk-live-0123456789abcdef")])
                .map_err(|e| HarnessError::Http(e.to_string()))?,
        );
        let mut s = TextChunkScrubber::new(scrubber);
        let mut out = String::new();
        for piece in ["héllo sk-live-01234", "56789ab", "cdef — wörld ", "ünïcode"] {
            out.push_str(&s.push(piece));
        }
        out.push_str(&s.finish());
        assert_eq!(out, "héllo <REDACTED:api_key> — wörld ünïcode");
        Ok(())
    }
}
