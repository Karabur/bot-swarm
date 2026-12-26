//! External MCP client supporting both `stdio` and Streamable HTTP / legacy SSE transports.
//!
//! Used by Bot Swarm Core to connect to user-configured or approved external MCP servers,
//! discover their tools/resources/prompts, and execute actions on behalf of Bots without ever
//! exposing server credentials or direct network/process access to the Bot sandbox.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex, RwLock};

use crate::protocol::{
    JsonRpcResponse, McpPromptDefinition, McpResourceDefinition, McpToolDefinition,
    PromptsListResult, ResourcesListResult, ToolsListResult, MCP_PROTOCOL_VERSION,
    METHOD_INITIALIZE, METHOD_NOTIFICATIONS_INITIALIZED, METHOD_PING, METHOD_PROMPTS_GET,
    METHOD_PROMPTS_LIST, METHOD_RESOURCES_LIST, METHOD_RESOURCES_READ, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST, SERVER_VERSION,
};

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_LIST_PAGES: usize = 20;
const MAX_STDERR_TAIL_BYTES: usize = 4096;

/// Errors returned by an external MCP server client.
#[derive(Debug, Error)]
pub enum McpClientError {
    #[error("MCP server requires authorization: {message}")]
    Unauthorized {
        www_authenticate: Option<String>,
        resource_metadata_url: Option<String>,
        message: String,
    },
    #[error("MCP transport error: {0}")]
    Transport(String),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP request timed out: {0}")]
    Timeout(String),
    #[error("MCP server error ({code}): {message}")]
    ServerError { code: i64, message: String },
}

pub type ClientResult<T> = std::result::Result<T, McpClientError>;

/// Negotiated capabilities of an external MCP server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalMcpCapabilities {
    pub protocol_version: String,
    pub server_name: String,
    pub server_version: String,
    pub has_tools: bool,
    pub has_resources: bool,
    pub has_prompts: bool,
}

/// Complete list of actions exposed by an external MCP server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct McpActionsList {
    pub tools: Vec<McpToolDefinition>,
    pub resources: Vec<McpResourceDefinition>,
    pub prompts: Vec<McpPromptDefinition>,
}

/// Connection configuration for a local `stdio` MCP server.
#[derive(Debug, Clone)]
pub struct StdioClientConfig {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Merged environment variables (non-secret + Vault secrets decrypted right before spawn).
    pub env: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
}

/// Connection configuration for a remote HTTP (Streamable HTTP / legacy SSE) MCP server.
#[derive(Debug, Clone)]
pub struct HttpClientConfig {
    pub url: String,
    /// Merged HTTP headers (non-secret + decrypted Authorization / API key / secret headers).
    pub headers: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
}

/// Extracts `resource_metadata="..."` from an HTTP `WWW-Authenticate` header (RFC 9728 / MCP OAuth).
pub fn parse_www_authenticate_resource_metadata(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let idx = lower.find("resource_metadata=")?;
    let rest = &header[idx + "resource_metadata=".len()..];
    let rest = rest.trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        let end = after_quote.find('"')?;
        let val = after_quote[..end].trim();
        return (!val.is_empty()).then(|| val.to_owned());
    }
    let val = rest
        .split([',', ' ', '\t'])
        .next()
        .unwrap_or_default()
        .trim();
    (!val.is_empty()).then(|| val.to_owned())
}

/// Validates an external MCP server URL (only `http` and `https` schemes).
pub fn validate_http_mcp_url(raw: &str) -> ClientResult<url::Url> {
    let parsed = url::Url::parse(raw.trim()).map_err(|err| {
        McpClientError::Protocol(format!("invalid MCP server URL `{raw}`: {err}"))
    })?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        other => Err(McpClientError::Protocol(format!(
            "unsupported MCP server URL scheme `{other}` (use http or https)"
        ))),
    }
}

/// Connected client for an external MCP server (`stdio` or `http`).
pub enum ExternalMcpClient {
    Stdio(StdioMcpClient),
    Http(HttpMcpClient),
}

impl ExternalMcpClient {
    /// Spawns and initializes a `stdio` MCP server.
    pub async fn connect_stdio(config: StdioClientConfig) -> ClientResult<Self> {
        Ok(Self::Stdio(StdioMcpClient::connect(config).await?))
    }

    /// Connects to and initializes an HTTP (Streamable HTTP / SSE) MCP server.
    pub async fn connect_http(config: HttpClientConfig) -> ClientResult<Self> {
        Ok(Self::Http(HttpMcpClient::connect(config).await?))
    }

    pub fn capabilities(&self) -> &ExternalMcpCapabilities {
        match self {
            Self::Stdio(c) => &c.capabilities,
            Self::Http(c) => &c.capabilities,
        }
    }

    /// Replaces the dynamic HTTP headers on an HTTP client (e.g. after OAuth token refresh).
    pub async fn update_http_headers(&self, headers: BTreeMap<String, String>) {
        if let Self::Http(c) = self {
            *c.headers.write().await = headers;
        }
    }

    pub async fn ping(&self) -> ClientResult<()> {
        let _ = self
            .request(METHOD_PING, None, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        Ok(())
    }

    pub async fn list_tools(&self) -> ClientResult<Vec<McpToolDefinition>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let val = self
                .request(METHOD_TOOLS_LIST, params, DEFAULT_REQUEST_TIMEOUT)
                .await?;
            let page: ToolsListResult = serde_json::from_value(val).map_err(|err| {
                McpClientError::Protocol(format!("invalid tools/list payload: {err}"))
            })?;
            out.extend(page.tools);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(out)
    }

    pub async fn list_resources(&self) -> ClientResult<Vec<McpResourceDefinition>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let val = self
                .request(METHOD_RESOURCES_LIST, params, DEFAULT_REQUEST_TIMEOUT)
                .await?;
            let page: ResourcesListResult = serde_json::from_value(val).map_err(|err| {
                McpClientError::Protocol(format!("invalid resources/list payload: {err}"))
            })?;
            out.extend(page.resources);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(out)
    }

    pub async fn list_prompts(&self) -> ClientResult<Vec<McpPromptDefinition>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let val = self
                .request(METHOD_PROMPTS_LIST, params, DEFAULT_REQUEST_TIMEOUT)
                .await?;
            let page: PromptsListResult = serde_json::from_value(val).map_err(|err| {
                McpClientError::Protocol(format!("invalid prompts/list payload: {err}"))
            })?;
            out.extend(page.prompts);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        Ok(out)
    }

    /// Queries all supported action lists (`tools`, `resources`, `prompts`) advertised by the server.
    pub async fn list_all_actions(&self) -> ClientResult<McpActionsList> {
        let caps = self.capabilities().clone();
        let tools = if caps.has_tools {
            match self.list_tools().await {
                Ok(t) => t,
                Err(McpClientError::ServerError { code: -32601, .. }) => Vec::new(),
                Err(err) => return Err(err),
            }
        } else {
            Vec::new()
        };
        let resources = if caps.has_resources {
            match self.list_resources().await {
                Ok(r) => r,
                Err(McpClientError::ServerError { code: -32601, .. }) => Vec::new(),
                Err(err) => return Err(err),
            }
        } else {
            Vec::new()
        };
        let prompts = if caps.has_prompts {
            match self.list_prompts().await {
                Ok(p) => p,
                Err(McpClientError::ServerError { code: -32601, .. }) => Vec::new(),
                Err(err) => return Err(err),
            }
        } else {
            Vec::new()
        };
        Ok(McpActionsList {
            tools,
            resources,
            prompts,
        })
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> ClientResult<Value> {
        let args = if arguments.is_null() {
            json!({})
        } else {
            arguments
        };
        self.request(
            METHOD_TOOLS_CALL,
            Some(json!({ "name": name, "arguments": args })),
            DEFAULT_CALL_TIMEOUT,
        )
        .await
    }

    pub async fn read_resource(&self, uri: &str) -> ClientResult<Value> {
        self.request(
            METHOD_RESOURCES_READ,
            Some(json!({ "uri": uri })),
            DEFAULT_CALL_TIMEOUT,
        )
        .await
    }

    pub async fn get_prompt(&self, name: &str, arguments: Option<Value>) -> ClientResult<Value> {
        let mut params = json!({ "name": name });
        if let Some(args) = arguments {
            if !args.is_null() {
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("arguments".to_owned(), args);
                }
            }
        }
        self.request(METHOD_PROMPTS_GET, Some(params), DEFAULT_CALL_TIMEOUT)
            .await
    }

    pub async fn shutdown(&self) {
        match self {
            Self::Stdio(c) => c.shutdown().await,
            Self::Http(c) => c.shutdown().await,
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> ClientResult<Value> {
        match self {
            Self::Stdio(c) => c.request(method, params, timeout).await,
            Self::Http(c) => c.request(method, params, timeout).await,
        }
    }
}

fn parse_capabilities(init_result: &Value) -> ExternalMcpCapabilities {
    let protocol_version = init_result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(MCP_PROTOCOL_VERSION)
        .to_owned();
    let server_name = init_result
        .get("serverInfo")
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let server_version = init_result
        .get("serverInfo")
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let caps = init_result.get("capabilities");
    // Many servers omit capabilities.tools even when they expose tools; default tools to true if
    // capabilities object is missing or empty, otherwise follow declared keys.
    let has_tools = caps
        .map(|c| c.get("tools").is_some() || c.as_object().is_some_and(|o| o.is_empty()))
        .unwrap_or(true);
    let has_resources = caps.and_then(|c| c.get("resources")).is_some();
    let has_prompts = caps.and_then(|c| c.get("prompts")).is_some();
    ExternalMcpCapabilities {
        protocol_version,
        server_name,
        server_version,
        has_tools,
        has_resources,
        has_prompts,
    }
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": "bot-swarm",
            "version": SERVER_VERSION,
        }
    })
}

// ============================================================================
// Stdio MCP client
// ============================================================================

type PendingMap = Arc<StdMutex<HashMap<u64, oneshot::Sender<ClientResult<Value>>>>>;

pub struct StdioMcpClient {
    stdin: Mutex<ChildStdin>,
    child: Mutex<Option<Child>>,
    pending: PendingMap,
    next_id: AtomicU64,
    stderr_tail: Arc<StdMutex<String>>,
    capabilities: ExternalMcpCapabilities,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stderr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StdioMcpClient {
    pub async fn connect(config: StdioClientConfig) -> ClientResult<Self> {
        let cmd_str = config.command.trim();
        if cmd_str.is_empty() {
            return Err(McpClientError::Transport(
                "stdio MCP command cannot be empty".to_owned(),
            ));
        }

        let mut cmd = Command::new(cmd_str);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // Never leak Bot Swarm's own internal MCP socket or bearer token into external MCP servers.
            .env_remove(crate::ENV_MCP_SOCK)
            .env_remove(crate::ENV_MCP_TOKEN);
        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|err| {
            McpClientError::Transport(format!("failed to spawn `{cmd_str}`: {err}"))
        })?;
        let stdin = child.stdin.take().ok_or_else(|| {
            McpClientError::Transport("failed to capture stdio MCP stdin".to_owned())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            McpClientError::Transport("failed to capture stdio MCP stdout".to_owned())
        })?;
        let stderr = child.stderr.take();

        let pending: PendingMap = Arc::new(StdMutex::new(HashMap::new()));
        let stderr_tail = Arc::new(StdMutex::new(String::new()));

        let stderr_task = stderr.map(|mut err_stream| {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                loop {
                    match err_stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let chunk = String::from_utf8_lossy(&buf[..n]);
                            let mut guard = tail.lock().unwrap_or_else(|p| p.into_inner());
                            guard.push_str(&chunk);
                            if guard.len() > MAX_STDERR_TAIL_BYTES {
                                let drain = guard.len() - MAX_STDERR_TAIL_BYTES;
                                let split = guard.ceil_char_boundary(drain);
                                guard.drain(..split);
                            }
                        }
                    }
                }
            })
        });

        let reader_pending = Arc::clone(&pending);
        let reader_stderr = Arc::clone(&stderr_tail);
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    tracing::debug!(line = %trimmed, "ignoring non-JSON stdout line from stdio MCP server");
                    continue;
                };
                let Some(id_num) = val.get("id").and_then(Value::as_u64) else {
                    // Server notification or request without numeric id — ignore safely.
                    continue;
                };
                let tx = reader_pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id_num);
                if let Some(tx) = tx {
                    let outcome = if let Some(err_val) = val.get("error").filter(|v| !v.is_null()) {
                        let code = err_val
                            .get("code")
                            .and_then(Value::as_i64)
                            .unwrap_or(-32603);
                        let message = err_val
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown MCP error")
                            .to_owned();
                        Err(McpClientError::ServerError { code, message })
                    } else {
                        Ok(val.get("result").cloned().unwrap_or(Value::Null))
                    };
                    let _ = tx.send(outcome);
                }
            }

            // Fail all remaining in-flight requests on EOF.
            let stderr_note = reader_stderr
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .trim()
                .to_owned();
            let msg = if stderr_note.is_empty() {
                "stdio MCP server process exited unexpectedly".to_owned()
            } else {
                format!("stdio MCP server exited: {stderr_note}")
            };
            let drained: Vec<_> = reader_pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .drain()
                .collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(McpClientError::Transport(msg.clone())));
            }
        });

        let mut client = Self {
            stdin: Mutex::new(stdin),
            child: Mutex::new(Some(child)),
            pending,
            next_id: AtomicU64::new(1),
            stderr_tail,
            capabilities: ExternalMcpCapabilities::default(),
            reader_task: Mutex::new(Some(reader_task)),
            stderr_task: Mutex::new(stderr_task),
        };

        let init_timeout = config.timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT);
        let init_res = client
            .request(METHOD_INITIALIZE, Some(initialize_params()), init_timeout)
            .await?;
        client.capabilities = parse_capabilities(&init_res);
        client
            .send_notification(METHOD_NOTIFICATIONS_INITIALIZED, None)
            .await?;
        Ok(client)
    }

    async fn send_notification(&self, method: &str, params: Option<Value>) -> ClientResult<()> {
        let mut msg = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(p) = params {
            if let Some(obj) = msg.as_object_mut() {
                obj.insert("params".to_owned(), p);
            }
        }
        let mut bytes = serde_json::to_vec(&msg)
            .map_err(|err| McpClientError::Protocol(format!("serialize notification: {err}")))?;
        bytes.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(&bytes)
            .await
            .map_err(|err| McpClientError::Transport(format!("write stdin: {err}")))?;
        stdin
            .flush()
            .await
            .map_err(|err| McpClientError::Transport(format!("flush stdin: {err}")))?;
        Ok(())
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> ClientResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            if let Some(obj) = msg.as_object_mut() {
                obj.insert("params".to_owned(), p);
            }
        }
        let mut bytes = serde_json::to_vec(&msg)
            .map_err(|err| McpClientError::Protocol(format!("serialize request: {err}")))?;
        bytes.push(b'\n');

        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, tx);

        let write_res = {
            let mut stdin = self.stdin.lock().await;
            match stdin.write_all(&bytes).await {
                Ok(()) => stdin.flush().await,
                Err(err) => Err(err),
            }
        };
        if let Err(err) = write_res {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            let stderr = self
                .stderr_tail
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .trim()
                .to_owned();
            let detail = if stderr.is_empty() {
                format!("failed to write to stdio MCP server: {err}")
            } else {
                format!("failed to write to stdio MCP server: {err} (stderr: {stderr})")
            };
            return Err(McpClientError::Transport(detail));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(McpClientError::Transport(
                "stdio MCP server closed connection before responding".to_owned(),
            )),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                Err(McpClientError::Timeout(format!(
                    "stdio MCP method `{method}` timed out after {}s",
                    timeout.as_secs()
                )))
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
        }
        if let Some(handle) = self.reader_task.lock().await.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_task.lock().await.take() {
            handle.abort();
        }
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.reader_task.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        if let Ok(mut guard) = self.stderr_task.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

// ============================================================================
// HTTP (Streamable HTTP + legacy SSE fallback) MCP client
// ============================================================================

struct LegacySseState {
    post_endpoint: String,
    pending: PendingMap,
    task: tokio::task::JoinHandle<()>,
}

pub struct HttpMcpClient {
    client: reqwest::Client,
    url: url::Url,
    headers: RwLock<BTreeMap<String, String>>,
    session_id: RwLock<Option<String>>,
    next_id: AtomicU64,
    capabilities: ExternalMcpCapabilities,
    legacy_sse: Mutex<Option<LegacySseState>>,
}

impl HttpMcpClient {
    pub async fn connect(config: HttpClientConfig) -> ClientResult<Self> {
        let url = validate_http_mcp_url(&config.url)?;
        let timeout = config.timeout.unwrap_or(DEFAULT_CALL_TIMEOUT);
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(format!("bot-swarm/{SERVER_VERSION}"))
            .build()
            .map_err(|err| McpClientError::Transport(format!("build HTTP client: {err}")))?;

        let mut mcp = Self {
            client,
            url,
            headers: RwLock::new(config.headers),
            session_id: RwLock::new(None),
            next_id: AtomicU64::new(1),
            capabilities: ExternalMcpCapabilities::default(),
            legacy_sse: Mutex::new(None),
        };

        // Try Streamable HTTP first (MCP 2025-03-26). If the server returns 405 Method Not Allowed
        // or 404 on POST, transparently fall back to legacy HTTP+SSE (MCP 2024-11-05).
        let init_timeout = config.timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT);
        let init_res = match mcp
            .request_streamable_http(METHOD_INITIALIZE, Some(initialize_params()), init_timeout)
            .await
        {
            Ok(val) => val,
            Err(McpClientError::Transport(msg))
                if msg.contains("HTTP 405") || msg.contains("HTTP 404") =>
            {
                mcp.connect_legacy_sse(init_timeout).await?;
                mcp.request_legacy_sse(METHOD_INITIALIZE, Some(initialize_params()), init_timeout)
                    .await?
            }
            Err(err) => return Err(err),
        };
        mcp.capabilities = parse_capabilities(&init_res);
        // Best-effort initialized notification.
        let _ = mcp
            .send_notification(METHOD_NOTIFICATIONS_INITIALIZED, None)
            .await;
        Ok(mcp)
    }

    async fn apply_headers(&self, mut builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let headers = self.headers.read().await.clone();
        for (k, v) in headers {
            builder = builder.header(k, v);
        }
        if let Some(sid) = self.session_id.read().await.clone() {
            builder = builder.header("Mcp-Session-Id", sid);
        }
        builder
    }

    async fn send_notification(&self, method: &str, params: Option<Value>) -> ClientResult<()> {
        let mut msg = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(p) = params {
            if let Some(obj) = msg.as_object_mut() {
                obj.insert("params".to_owned(), p);
            }
        }
        let target_url = {
            let sse = self.legacy_sse.lock().await;
            sse.as_ref()
                .map(|s| s.post_endpoint.clone())
                .unwrap_or_else(|| self.url.to_string())
        };
        let req = self
            .apply_headers(
                self.client
                    .post(&target_url)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream"),
            )
            .await
            .json(&msg);
        let _ = req.send().await;
        Ok(())
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> ClientResult<Value> {
        let is_legacy = self.legacy_sse.lock().await.is_some();
        if is_legacy {
            self.request_legacy_sse(method, params, timeout).await
        } else {
            self.request_streamable_http(method, params, timeout).await
        }
    }

    async fn request_streamable_http(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> ClientResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            if let Some(obj) = msg.as_object_mut() {
                obj.insert("params".to_owned(), p);
            }
        }

        let builder = self
            .apply_headers(
                self.client
                    .post(self.url.clone())
                    .timeout(timeout)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream"),
            )
            .await
            .json(&msg);

        let resp = builder.send().await.map_err(|err| {
            if err.is_timeout() {
                McpClientError::Timeout(format!(
                    "HTTP MCP method `{method}` timed out after {}s",
                    timeout.as_secs()
                ))
            } else {
                McpClientError::Transport(format!("HTTP MCP request failed: {err}"))
            }
        })?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            let www_auth = resp
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            let resource_metadata_url = www_auth
                .as_deref()
                .and_then(parse_www_authenticate_resource_metadata);
            let body = resp.text().await.unwrap_or_default();
            return Err(McpClientError::Unauthorized {
                www_authenticate: www_auth,
                resource_metadata_url,
                message: if body.trim().is_empty() {
                    "HTTP 401 Unauthorized".to_owned()
                } else {
                    format!("HTTP 401 Unauthorized: {}", body.trim())
                },
            });
        }

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            if !sid.is_empty() {
                *self.session_id.write().await = Some(sid.to_owned());
            }
        }

        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(McpClientError::Transport(format!(
                "HTTP {} from MCP server: {}",
                status.as_u16(),
                body.trim()
            )));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let body = resp
            .text()
            .await
            .map_err(|err| McpClientError::Transport(format!("read HTTP response: {err}")))?;

        if content_type.contains("text/event-stream") {
            extract_jsonrpc_from_sse(&body, id)
        } else {
            extract_jsonrpc_from_body(&body, id)
        }
    }

    async fn connect_legacy_sse(&self, timeout: Duration) -> ClientResult<()> {
        let resp = self
            .apply_headers(
                self.client
                    .get(self.url.clone())
                    .header("Accept", "text/event-stream"),
            )
            .await
            .send()
            .await
            .map_err(|err| McpClientError::Transport(format!("SSE connect failed: {err}")))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            let www_auth = resp
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            let resource_metadata_url = www_auth
                .as_deref()
                .and_then(parse_www_authenticate_resource_metadata);
            return Err(McpClientError::Unauthorized {
                www_authenticate: www_auth,
                resource_metadata_url,
                message: "HTTP 401 Unauthorized on SSE stream".to_owned(),
            });
        }
        if !status.is_success() {
            return Err(McpClientError::Transport(format!(
                "HTTP {} connecting to legacy SSE endpoint",
                status.as_u16()
            )));
        }

        let pending: PendingMap = Arc::new(StdMutex::new(HashMap::new()));
        let task_pending = Arc::clone(&pending);
        let base_url = self.url.clone();
        let (ep_tx, ep_rx) = oneshot::channel::<ClientResult<String>>();

        let task = tokio::spawn(async move {
            use futures_util::StreamExt;
            let mut ep_tx = Some(ep_tx);
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            let mut event_type = String::new();
            let mut data_lines: Vec<String> = Vec::new();

            while let Some(chunk_res) = stream.next().await {
                let Ok(chunk) = chunk_res else {
                    break;
                };
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(nl) = buf.find('\n') {
                    let line = buf[..nl].trim_end_matches('\r').to_owned();
                    buf.drain(..=nl);
                    if line.is_empty() {
                        if !data_lines.is_empty() {
                            let data = data_lines.join("\n");
                            let ev = if event_type.is_empty() {
                                "message".to_owned()
                            } else {
                                event_type.clone()
                            };
                            if ev == "endpoint" {
                                if let Some(tx) = ep_tx.take() {
                                    let resolved = base_url
                                        .join(data.trim())
                                        .map(|u| u.to_string())
                                        .map_err(|e| {
                                            McpClientError::Protocol(format!(
                                                "invalid SSE endpoint `{data}`: {e}"
                                            ))
                                        });
                                    let _ = tx.send(resolved);
                                }
                            } else if let Ok(val) = serde_json::from_str::<Value>(&data) {
                                if let Some(id_num) = val.get("id").and_then(Value::as_u64) {
                                    let tx = task_pending
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .remove(&id_num);
                                    if let Some(tx) = tx {
                                        let _ = tx.send(parse_jsonrpc_value(&val));
                                    }
                                }
                            }
                            data_lines.clear();
                            event_type.clear();
                        }
                    } else if let Some(rest) = line.strip_prefix("event:") {
                        event_type = rest.trim().to_owned();
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        data_lines.push(rest.trim_start().to_owned());
                    }
                }
            }
            if let Some(tx) = ep_tx.take() {
                let _ = tx.send(Err(McpClientError::Transport(
                    "legacy SSE stream closed before sending endpoint event".to_owned(),
                )));
            }
            let drained: Vec<_> = task_pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .drain()
                .collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(McpClientError::Transport(
                    "legacy SSE stream closed".to_owned(),
                )));
            }
        });

        let post_endpoint = match tokio::time::timeout(timeout, ep_rx).await {
            Ok(Ok(Ok(ep))) => ep,
            Ok(Ok(Err(err))) => {
                task.abort();
                return Err(err);
            }
            Ok(Err(_)) => {
                task.abort();
                return Err(McpClientError::Transport(
                    "legacy SSE endpoint channel closed".to_owned(),
                ));
            }
            Err(_) => {
                task.abort();
                return Err(McpClientError::Timeout(
                    "timed out waiting for legacy SSE endpoint event".to_owned(),
                ));
            }
        };

        *self.legacy_sse.lock().await = Some(LegacySseState {
            post_endpoint,
            pending,
            task,
        });
        Ok(())
    }

    async fn request_legacy_sse(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> ClientResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            if let Some(obj) = msg.as_object_mut() {
                obj.insert("params".to_owned(), p);
            }
        }
        let (post_endpoint, pending) = {
            let guard = self.legacy_sse.lock().await;
            let state = guard.as_ref().ok_or_else(|| {
                McpClientError::Transport("legacy SSE session is not connected".to_owned())
            })?;
            (state.post_endpoint.clone(), Arc::clone(&state.pending))
        };

        let (tx, rx) = oneshot::channel();
        pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, tx);

        let resp = self
            .apply_headers(
                self.client
                    .post(&post_endpoint)
                    .timeout(timeout)
                    .header("Content-Type", "application/json"),
            )
            .await
            .json(&msg)
            .send()
            .await;

        match resp {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => {
                pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                return Err(McpClientError::Transport(format!(
                    "HTTP {} posting to legacy SSE endpoint",
                    r.status().as_u16()
                )));
            }
            Err(err) => {
                pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                return Err(McpClientError::Transport(format!(
                    "legacy SSE POST failed: {err}"
                )));
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(McpClientError::Transport(
                "legacy SSE stream closed before responding".to_owned(),
            )),
            Err(_) => {
                pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                Err(McpClientError::Timeout(format!(
                    "SSE MCP method `{method}` timed out after {}s",
                    timeout.as_secs()
                )))
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(state) = self.legacy_sse.lock().await.take() {
            state.task.abort();
        }
    }
}

impl Drop for HttpMcpClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.legacy_sse.try_lock() {
            if let Some(state) = guard.take() {
                state.task.abort();
            }
        }
    }
}

fn parse_jsonrpc_value(val: &Value) -> ClientResult<Value> {
    if let Some(err_val) = val.get("error").filter(|v| !v.is_null()) {
        let code = err_val
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or(-32603);
        let message = err_val
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error")
            .to_owned();
        return Err(McpClientError::ServerError { code, message });
    }
    Ok(val.get("result").cloned().unwrap_or(Value::Null))
}

fn extract_jsonrpc_from_body(body: &str, expected_id: u64) -> ClientResult<Value> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|err| {
        McpClientError::Protocol(format!("malformed JSON-RPC HTTP response: {err}"))
    })?;
    if let Some(arr) = val.as_array() {
        for item in arr {
            if item.get("id").and_then(Value::as_u64) == Some(expected_id) {
                return parse_jsonrpc_value(item);
            }
        }
        return Err(McpClientError::Protocol(format!(
            "batch HTTP response did not include id {expected_id}"
        )));
    }
    let _resp_check: std::result::Result<JsonRpcResponse, _> = serde_json::from_value(val.clone());
    parse_jsonrpc_value(&val)
}

fn extract_jsonrpc_from_sse(body: &str, expected_id: u64) -> ClientResult<Value> {
    let mut data_lines = Vec::new();
    let mut fallback: Option<Value> = None;

    let mut flush = |lines: &mut Vec<String>| -> Option<ClientResult<Value>> {
        if lines.is_empty() {
            return None;
        }
        let payload = lines.join("\n");
        lines.clear();
        let val: Value = serde_json::from_str(payload.trim()).ok()?;
        if val.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Some(parse_jsonrpc_value(&val));
        }
        if val.get("result").is_some() || val.get("error").is_some() {
            fallback = Some(val);
        }
        None
    };

    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(res) = flush(&mut data_lines) {
                return res;
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_owned());
        }
    }
    if let Some(res) = flush(&mut data_lines) {
        return res;
    }
    if let Some(val) = fallback {
        return parse_jsonrpc_value(&val);
    }
    Err(McpClientError::Protocol(format!(
        "SSE response did not contain a JSON-RPC reply for id {expected_id}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use axum::{
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::post,
        Json, Router,
    };

    #[test]
    fn parses_www_authenticate_resource_metadata() {
        let hdr = r#"Bearer realm="mcp", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource""#;
        assert_eq!(
            parse_www_authenticate_resource_metadata(hdr).as_deref(),
            Some("https://mcp.example.com/.well-known/oauth-protected-resource")
        );
        assert_eq!(parse_www_authenticate_resource_metadata("Bearer"), None);
    }

    #[tokio::test]
    async fn streamable_http_client_handles_auth_tools_and_sse_responses() -> Result<()> {
        async fn handler(headers: HeaderMap, Json(req): Json<Value>) -> impl IntoResponse {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if auth != "Bearer test-secret" {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(
                        "www-authenticate",
                        r#"Bearer resource_metadata="https://example.test/.well-known/oauth-protected-resource""#,
                    )],
                    "unauthorized",
                )
                    .into_response();
            }
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            match method {
                "initialize" => (
                    StatusCode::OK,
                    [("mcp-session-id", "sess-42")],
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                            "serverInfo": { "name": "mock-http-mcp", "version": "1.0.0" }
                        }
                    })),
                )
                    .into_response(),
                "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                "tools/list" => {
                    let sse = format!(
                        "event: message\ndata: {}\n\n",
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "echo",
                                    "description": "Echo input",
                                    "inputSchema": { "type": "object", "properties": { "msg": { "type": "string" } } }
                                }]
                            }
                        })
                    );
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        sse,
                    )
                        .into_response()
                }
                "resources/list" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "resources": [{ "uri": "demo://readme", "name": "README" }] }
                }))
                .into_response(),
                "prompts/list" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "prompts": [{ "name": "summarize", "description": "Summarize text" }] }
                }))
                .into_response(),
                "tools/call" => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("echo: {}", req["params"]["arguments"]["msg"]) }]
                    }
                }))
                .into_response(),
                _ => Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "not found" }
                }))
                .into_response(),
            }
        }

        let app = Router::new().route("/mcp", post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("http://{addr}/mcp");

        // 1. Without token -> Unauthorized with resource_metadata_url
        let unauth_err = ExternalMcpClient::connect_http(HttpClientConfig {
            url: url.clone(),
            headers: BTreeMap::new(),
            timeout: Some(Duration::from_secs(5)),
        })
        .await
        .err()
        .ok_or_else(|| anyhow::anyhow!("expected Unauthorized"))?;
        match unauth_err {
            McpClientError::Unauthorized {
                resource_metadata_url,
                ..
            } => {
                assert_eq!(
                    resource_metadata_url.as_deref(),
                    Some("https://example.test/.well-known/oauth-protected-resource")
                );
            }
            other => anyhow::bail!("expected Unauthorized, got {other:?}"),
        }

        // 2. With bearer token -> full handshake, list actions, call tool
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_owned(), "Bearer test-secret".to_owned());
        let client = ExternalMcpClient::connect_http(HttpClientConfig {
            url,
            headers,
            timeout: Some(Duration::from_secs(5)),
        })
        .await?;
        assert_eq!(client.capabilities().server_name, "mock-http-mcp");

        let actions = client.list_all_actions().await?;
        assert_eq!(actions.tools.len(), 1);
        assert_eq!(actions.tools[0].name, "echo");
        assert_eq!(actions.resources.len(), 1);
        assert_eq!(actions.prompts.len(), 1);

        let res = client.call_tool("echo", json!({ "msg": "hello" })).await?;
        assert_eq!(res["content"][0]["text"], "echo: \"hello\"");

        client.shutdown().await;
        srv.abort();
        Ok(())
    }

    #[tokio::test]
    async fn stdio_client_connects_lists_and_calls_mock_process() -> Result<()> {
        // Minimal POSIX shell mock MCP stdio server using sh + awk/cat-free read loop.
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"sh-mock","version":"0.1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping_tool","description":"Returns pong","inputSchema":{"type":"object","properties":{}}}]}}'
      ;;
    *'"tools/call"'*)
      echo '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"pong:'"$TEST_TOKEN"'"}]}}'
      ;;
  esac
done
"#;
        let mut env = BTreeMap::new();
        env.insert("TEST_TOKEN".to_owned(), "ok-42".to_owned());
        let client = ExternalMcpClient::connect_stdio(StdioClientConfig {
            command: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), script.to_owned()],
            cwd: None,
            env,
            timeout: Some(Duration::from_secs(5)),
        })
        .await?;

        assert_eq!(client.capabilities().server_name, "sh-mock");
        let tools = client.list_tools().await?;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "ping_tool");

        let call = client.call_tool("ping_tool", json!({})).await?;
        assert_eq!(call["content"][0]["text"], "pong:ok-42");

        client.shutdown().await;
        Ok(())
    }
}
