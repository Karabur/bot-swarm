//! Unix domain socket MCP server (`0600`) and stream JSON-RPC 2.0 handler (`FR-S7`).

use crate::error::{McpError, Result};
use crate::protocol::{
    extract_meta_auth_token, AuthenticateParams, AuthenticateResult, CallToolParams,
    InitializeParams, InitializeResult, JsonRpcRequest, JsonRpcResponse, ToolsListResult,
    METHOD_AUTHENTICATE, METHOD_INITIALIZE, METHOD_NOTIFICATIONS_INITIALIZED, METHOD_PING,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use crate::tools::{
    dispatch_tool_call, list_tools_for_principal, CoreMcpBackend, McpSessionPrincipal,
};
use bs_proto::{PolicyGate, SessionId};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use ulid::Ulid;

/// Environment variable carrying the local Core MCP Unix domain socket path.
pub const ENV_MCP_SOCK: &str = "BS_MCP_SOCK";

/// Environment variable carrying the per-session bearer token for Core MCP auth.
pub const ENV_MCP_TOKEN: &str = "BS_MCP_TOKEN";

/// Largest JSON-RPC frame (one line) the server and the stdio bridge accept.
pub(crate) const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Default)]
struct TokenRegistry {
    token_to_principal: HashMap<String, McpSessionPrincipal>,
    session_to_tokens: HashMap<SessionId, Vec<String>>,
}

/// Embedded Core MCP server holding the backend, `PolicyGate`, and session token registry.
pub struct McpServer {
    backend: Arc<dyn CoreMcpBackend>,
    policy_gate: Arc<dyn PolicyGate>,
    tokens: RwLock<TokenRegistry>,
}

impl McpServer {
    /// Creates a new [`McpServer`] wired to `backend` and `policy_gate`.
    pub fn new(backend: Arc<dyn CoreMcpBackend>, policy_gate: Arc<dyn PolicyGate>) -> Self {
        Self {
            backend,
            policy_gate,
            tokens: RwLock::new(TokenRegistry::default()),
        }
    }

    /// Registers a fresh `BS_MCP_TOKEN` mapped to `principal`.
    pub fn register_session_token(&self, principal: McpSessionPrincipal) -> String {
        let token = generate_bearer_token();
        let session_id = principal.session_id.clone();

        let mut guard = match self.tokens.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.token_to_principal.insert(token.clone(), principal);
        guard
            .session_to_tokens
            .entry(session_id)
            .or_default()
            .push(token.clone());

        token
    }

    /// Revokes all bearer tokens previously issued for `session_id`.
    pub fn revoke_session_token(&self, session_id: &SessionId) -> bool {
        let mut guard = match self.tokens.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(tokens) = guard.session_to_tokens.remove(session_id) else {
            return false;
        };
        let mut removed = false;
        for token in tokens {
            if guard.token_to_principal.remove(&token).is_some() {
                removed = true;
            }
        }
        removed
    }

    /// Revokes one bearer token (for example the token of a finished subagent run).
    pub fn revoke_token(&self, token: &str) -> bool {
        let mut guard = match self.tokens.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(principal) = guard.token_to_principal.remove(token) else {
            return false;
        };
        if let Some(tokens) = guard.session_to_tokens.get_mut(&principal.session_id) {
            tokens.retain(|t| t != token);
            if tokens.is_empty() {
                guard.session_to_tokens.remove(&principal.session_id);
            }
        }
        true
    }

    /// Looks up the active [`McpSessionPrincipal`] for `token`, if not revoked.
    pub fn resolve_token(&self, token: &str) -> Option<McpSessionPrincipal> {
        let guard = match self.tokens.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.token_to_principal.get(token).cloned()
    }

    /// Handles a single JSON-RPC 2.0 request or notification in the context of a stream.
    pub async fn handle_request(
        &self,
        authenticated_token: &mut Option<String>,
        req: JsonRpcRequest,
    ) -> Option<JsonRpcResponse> {
        if req.jsonrpc != "2.0" {
            return req.id.map(|id| {
                JsonRpcResponse::from_mcp_error(
                    id,
                    &McpError::InvalidRequest("jsonrpc version must be \"2.0\"".to_owned()),
                )
            });
        }

        if req.method == METHOD_AUTHENTICATE {
            let outcome = self.handle_authenticate(authenticated_token, req.params);
            return req.id.map(|id| match outcome {
                Ok(value) => JsonRpcResponse::success(id, value),
                Err(err) => JsonRpcResponse::from_mcp_error(id, &err),
            });
        }

        let principal = match self.authenticate_request(authenticated_token, req.params.as_ref()) {
            Ok(principal) => principal,
            Err(err) => {
                return req.id.map(|id| JsonRpcResponse::from_mcp_error(id, &err));
            }
        };

        if req.is_notification() {
            if req.method == METHOD_NOTIFICATIONS_INITIALIZED {
                tracing::debug!(session_id = %principal.session_id, "MCP client initialized");
            }
            return None;
        }

        let id = req.id.unwrap_or(serde_json::Value::Null);
        let outcome = self
            .dispatch_authenticated(&principal, &req.method, req.params)
            .await;

        Some(match outcome {
            Ok(value) => JsonRpcResponse::success(id, value),
            Err(err) => JsonRpcResponse::from_mcp_error(id, &err),
        })
    }

    fn handle_authenticate(
        &self,
        authenticated_token: &mut Option<String>,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params_val = params
            .ok_or_else(|| McpError::InvalidParams("missing bs/authenticate params".to_owned()))?;
        let auth_params: AuthenticateParams =
            serde_json::from_value(params_val).map_err(|err| {
                McpError::InvalidParams(format!("invalid bs/authenticate params: {err}"))
            })?;

        let Some(principal) = self.resolve_token(&auth_params.token) else {
            *authenticated_token = None;
            return Err(McpError::Unauthorized(
                "invalid or revoked BS_MCP_TOKEN".to_owned(),
            ));
        };

        *authenticated_token = Some(auth_params.token);
        let result = AuthenticateResult {
            authenticated: true,
            session_id: principal.session_id,
            session_kind: principal.session_kind,
        };
        serde_json::to_value(result)
            .map_err(|err| McpError::Internal(format!("failed to serialize auth result: {err}")))
    }

    fn authenticate_request(
        &self,
        authenticated_token: &mut Option<String>,
        params: Option<&serde_json::Value>,
    ) -> Result<McpSessionPrincipal> {
        if let Some(meta_token) = extract_meta_auth_token(params) {
            let principal = self.resolve_token(meta_token).ok_or_else(|| {
                McpError::Unauthorized("invalid or revoked _meta.auth_token".to_owned())
            })?;
            *authenticated_token = Some(meta_token.to_owned());
            return Ok(principal);
        }

        if let Some(ref token) = authenticated_token {
            return self.resolve_token(token).ok_or_else(|| {
                McpError::Unauthorized("session BS_MCP_TOKEN has been revoked".to_owned())
            });
        }

        Err(McpError::Unauthorized(
            "missing authentication; send bs/authenticate or _meta.auth_token".to_owned(),
        ))
    }

    async fn dispatch_authenticated(
        &self,
        principal: &McpSessionPrincipal,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        match method {
            METHOD_INITIALIZE => {
                if let Some(params_val) = params {
                    if !params_val.is_null() {
                        let _: InitializeParams =
                            serde_json::from_value(params_val).map_err(|err| {
                                McpError::InvalidParams(format!("invalid initialize params: {err}"))
                            })?;
                    }
                }
                serde_json::to_value(InitializeResult::core_default()).map_err(|err| {
                    McpError::Internal(format!("failed to serialize initialize result: {err}"))
                })
            }
            METHOD_NOTIFICATIONS_INITIALIZED | METHOD_PING => Ok(serde_json::json!({})),
            METHOD_TOOLS_LIST => {
                let tools = list_tools_for_principal(self.backend.as_ref(), principal);
                serde_json::to_value(ToolsListResult {
                    tools,
                    next_cursor: None,
                })
                .map_err(|err| {
                    McpError::Internal(format!("failed to serialize tools/list result: {err}"))
                })
            }
            METHOD_TOOLS_CALL => {
                let params_val = params.ok_or_else(|| {
                    McpError::InvalidParams("missing tools/call params".to_owned())
                })?;
                let call_params: CallToolParams =
                    serde_json::from_value(params_val).map_err(|err| {
                        McpError::InvalidParams(format!("invalid tools/call params: {err}"))
                    })?;
                let result = dispatch_tool_call(
                    self.backend.as_ref(),
                    self.policy_gate.as_ref(),
                    principal,
                    call_params,
                )
                .await?;
                serde_json::to_value(result).map_err(|err| {
                    McpError::Internal(format!("failed to serialize tools/call result: {err}"))
                })
            }
            other => Err(McpError::MethodNotFound(format!(
                "unknown JSON-RPC method `{other}`"
            ))),
        }
    }
}

/// Serves newline-delimited JSON-RPC 2.0 MCP frames over any async reader/writer pair.
///
/// Used both by [`UdsMcpServer`] for Unix domain socket clients and directly over
/// `tokio::io::duplex` in sandboxed unit tests.
pub async fn serve_mcp_stream<R, W>(server: Arc<McpServer>, reader: R, mut writer: W) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf_reader = BufReader::new(reader);
    let mut line_buf = Vec::with_capacity(1024);
    let mut authenticated_token: Option<String> = None;

    loop {
        line_buf.clear();
        let bytes_read = read_limited_line(&mut buf_reader, &mut line_buf, MAX_FRAME_BYTES).await?;
        if bytes_read == 0 {
            break;
        }

        let trimmed = match std::str::from_utf8(&line_buf) {
            Ok(text) => text.trim(),
            Err(err) => {
                let resp = JsonRpcResponse::from_mcp_error(
                    serde_json::Value::Null,
                    &McpError::ParseError(format!("invalid UTF-8 frame: {err}")),
                );
                write_json_line(&mut writer, &resp).await?;
                continue;
            }
        };

        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                let resp = JsonRpcResponse::from_mcp_error(
                    serde_json::Value::Null,
                    &McpError::ParseError(format!("malformed JSON-RPC request: {err}")),
                );
                write_json_line(&mut writer, &resp).await?;
                continue;
            }
        };

        if let Some(resp) = server.handle_request(&mut authenticated_token, req).await {
            write_json_line(&mut writer, &resp).await?;
        }
    }

    Ok(())
}

pub(crate) async fn read_limited_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }

        if let Some(newline_pos) = available.iter().position(|b| *b == b'\n') {
            let take = newline_pos + 1;
            if total + take > max_bytes {
                return Err(McpError::InvalidRequest(format!(
                    "JSON-RPC frame exceeds maximum size of {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }

        let chunk_len = available.len();
        if total + chunk_len > max_bytes {
            return Err(McpError::InvalidRequest(format!(
                "JSON-RPC frame exceeds maximum size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
        total += chunk_len;
    }
}

async fn write_json_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    resp: &JsonRpcResponse,
) -> Result<()> {
    let mut encoded = serde_json::to_vec(resp).map_err(|err| {
        McpError::Internal(format!("failed to serialize JSON-RPC response: {err}"))
    })?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await?;
    writer.flush().await?;
    Ok(())
}

/// Unix domain socket listener hosting an embedded [`McpServer`] (`0600` permissions).
pub struct UdsMcpServer {
    socket_path: PathBuf,
    server: Arc<McpServer>,
    shutdown_tx: Option<watch::Sender<bool>>,
    accept_task: Option<JoinHandle<()>>,
}

impl UdsMcpServer {
    /// Binds a `0600` Unix domain socket at `socket_path` and spawns the accept loop.
    ///
    /// Must be called from within an active Tokio runtime.
    pub fn bind(socket_path: impl AsRef<Path>, server: Arc<McpServer>) -> Result<Self> {
        let socket_path = socket_path.as_ref().to_path_buf();
        if let Some(parent) = socket_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        if socket_path.exists() {
            // Only a stale socket (its server is gone) may be replaced. A live one belongs
            // to another process; unlinking it would hijack that process's agents.
            if std::os::unix::net::UnixStream::connect(&socket_path).is_ok() {
                return Err(McpError::Io(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    format!(
                        "another process is serving MCP on {}",
                        socket_path.display()
                    ),
                )));
            }
            let _ = std::fs::remove_file(&socket_path);
        }

        let listener = UnixListener::bind(&socket_path)?;
        if let Err(err) =
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
        {
            let _ = std::fs::remove_file(&socket_path);
            return Err(McpError::Io(err));
        }

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let loop_server = Arc::clone(&server);

        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _addr)) => {
                                let conn_server = Arc::clone(&loop_server);
                                tokio::spawn(async move {
                                    let (reader, writer) = tokio::io::split(stream);
                                    if let Err(err) = serve_mcp_stream(conn_server, reader, writer).await {
                                        tracing::debug!(error = %err, "MCP UDS client session ended with error");
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "MCP UnixListener accept error");
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            socket_path,
            server,
            shutdown_tx: Some(shutdown_tx),
            accept_task: Some(accept_task),
        })
    }

    /// Returns the filesystem path of the bound Unix domain socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns a handle to the underlying [`McpServer`].
    pub fn server(&self) -> &Arc<McpServer> {
        &self.server
    }

    /// Stops accepting new connections and removes the Unix socket file.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.accept_task.take() {
            let _ = task.await;
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for UdsMcpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

fn generate_bearer_token() -> String {
    let mut bytes = [0u8; 32];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        if file.read_exact(&mut bytes).is_ok() {
            let mut hex = String::with_capacity(bytes.len() * 2 + 7);
            hex.push_str("bs_mcp_");
            for byte in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{byte:02x}");
            }
            return hex;
        }
    }

    format!(
        "bs_mcp_{}{}",
        Ulid::new().to_string().to_lowercase(),
        Ulid::new().to_string().to_lowercase()
    )
}
