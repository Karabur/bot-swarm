//! Stdio-to-Unix-socket MCP relay for external CLI harnesses (`claude`, `codex`, `gemini`).

use crate::error::{McpError, Result, MCP_ERR_UNAUTHORIZED};
use crate::protocol::{AuthenticateResult, JsonRpcRequest, JsonRpcResponse, METHOD_AUTHENTICATE};
use crate::uds_server::{ENV_MCP_SOCK, ENV_MCP_TOKEN};
use std::io::{BufRead, Write};
use std::path::Path;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

const AUTH_REQUEST_ID: &str = "__bs_mcp_auth";

/// Authenticates with `token` via `bs/authenticate` and pumps newline-delimited
/// JSON-RPC 2.0 frames bidirectionally between `stdin`/`stdout` and `server_stream`.
pub async fn bridge_stdio_with_stream<StIn, StOut, Serv>(
    stdin: StIn,
    mut stdout: StOut,
    server_stream: Serv,
    token: &str,
) -> Result<()>
where
    StIn: AsyncRead + Unpin,
    StOut: AsyncWrite + Unpin,
    Serv: AsyncRead + AsyncWrite + Unpin,
{
    let (server_reader, mut server_writer) = tokio::io::split(server_stream);
    let mut server_buf = BufReader::new(server_reader);

    authenticate_stream(&mut server_buf, &mut server_writer, token).await?;

    let mut stdin_buf = BufReader::new(stdin);

    let stdin_to_server = async {
        let mut line = Vec::with_capacity(1024);
        loop {
            line.clear();
            let n = stdin_buf.read_until(b'\n', &mut line).await?;
            if n == 0 {
                break;
            }
            server_writer.write_all(&line).await?;
            if !line.ends_with(b"\n") {
                server_writer.write_all(b"\n").await?;
            }
            server_writer.flush().await?;
        }
        server_writer.shutdown().await?;
        Result::Ok(())
    };

    let server_to_stdout = async {
        let mut line = Vec::with_capacity(1024);
        loop {
            line.clear();
            let n = server_buf.read_until(b'\n', &mut line).await?;
            if n == 0 {
                break;
            }
            stdout.write_all(&line).await?;
            stdout.flush().await?;
        }
        Result::Ok(())
    };

    tokio::pin!(stdin_to_server);
    tokio::pin!(server_to_stdout);

    tokio::select! {
        res_out = &mut server_to_stdout => {
            res_out?;
        }
        res_in = &mut stdin_to_server => {
            res_in?;
            server_to_stdout.await?;
        }
    }

    Ok(())
}

async fn authenticate_stream<R, W>(
    server_buf: &mut BufReader<R>,
    server_writer: &mut W,
    token: &str,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let auth_req = JsonRpcRequest {
        jsonrpc: "2.0".to_owned(),
        id: Some(serde_json::Value::String(AUTH_REQUEST_ID.to_owned())),
        method: METHOD_AUTHENTICATE.to_owned(),
        params: Some(serde_json::json!({ "token": token })),
    };

    let mut frame = serde_json::to_vec(&auth_req)
        .map_err(|err| McpError::Internal(format!("failed to encode auth request: {err}")))?;
    frame.push(b'\n');
    server_writer.write_all(&frame).await?;
    server_writer.flush().await?;

    let mut resp_line = String::new();
    loop {
        resp_line.clear();
        let n = server_buf.read_line(&mut resp_line).await?;
        if n == 0 {
            return Err(McpError::Unauthorized(
                "MCP server closed connection during authentication".to_owned(),
            ));
        }
        if !resp_line.trim().is_empty() {
            break;
        }
    }

    let resp: JsonRpcResponse = serde_json::from_str(resp_line.trim())
        .map_err(|err| McpError::ParseError(format!("invalid auth response JSON: {err}")))?;

    if let Some(err) = resp.error {
        if err.code == MCP_ERR_UNAUTHORIZED {
            return Err(McpError::Unauthorized(err.message));
        }
        return Err(McpError::Internal(format!(
            "authentication failed ({}): {}",
            err.code, err.message
        )));
    }

    let result_val = resp.result.ok_or_else(|| {
        McpError::Unauthorized("missing result in authentication response".to_owned())
    })?;
    let auth_result: AuthenticateResult = serde_json::from_value(result_val).map_err(|err| {
        McpError::Unauthorized(format!("malformed authentication result payload: {err}"))
    })?;

    if !auth_result.authenticated {
        return Err(McpError::Unauthorized(
            "server rejected authentication".to_owned(),
        ));
    }

    Ok(())
}

/// Connects to the Unix domain socket at `sock_path`, authenticates using `token`,
/// and relays process `stdin`/`stdout` until EOF or server disconnect.
pub async fn run_stdio_to_uds_bridge(sock_path: &Path, token: &str) -> Result<()> {
    let stream = UnixStream::connect(sock_path).await?;

    let (stdin_tx, stdin_rx) = tokio::io::duplex(64 * 1024);
    let (stdout_tx, stdout_rx) = tokio::io::duplex(64 * 1024);

    let (in_chunks_tx, mut in_chunks_rx) = mpsc::channel::<Vec<u8>>(64);
    let (out_chunks_tx, mut out_chunks_rx) = mpsc::channel::<Vec<u8>>(64);

    // Blocking stdin reader thread -> mpsc -> async duplex writer.
    tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        let mut locked = std::io::BufReader::new(stdin.lock());
        let mut line = Vec::with_capacity(1024);
        loop {
            line.clear();
            match locked.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if in_chunks_tx.blocking_send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let stdin_pump = tokio::spawn(async move {
        let mut writer = stdin_tx;
        while let Some(chunk) = in_chunks_rx.recv().await {
            if writer.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    // Async duplex reader -> mpsc -> blocking stdout writer thread.
    let stdout_pump = tokio::spawn(async move {
        let mut reader = stdout_rx;
        let mut buf = vec![0u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_chunks_tx.send(buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let stdout_writer_handle = tokio::task::spawn_blocking(move || {
        let stdout = std::io::stdout();
        let mut locked = stdout.lock();
        while let Some(chunk) = out_chunks_rx.blocking_recv() {
            if locked.write_all(&chunk).is_err() || locked.flush().is_err() {
                break;
            }
        }
    });

    let bridge_result = bridge_stdio_with_stream(stdin_rx, stdout_tx, stream, token).await;

    stdin_pump.abort();
    let _ = stdout_pump.await;
    let _ = stdout_writer_handle.await;

    bridge_result
}

/// Entrypoint for `bot-swarm internal-mcp-stdio`: reads `BS_MCP_SOCK` and `BS_MCP_TOKEN`
/// from the environment and runs the stdio-to-UDS MCP bridge.
pub async fn run_stdio_to_uds_bridge_from_env() -> Result<()> {
    let sock_path = std::env::var(ENV_MCP_SOCK).map_err(|_| {
        McpError::InvalidRequest(format!("missing environment variable `{ENV_MCP_SOCK}`"))
    })?;
    if sock_path.trim().is_empty() {
        return Err(McpError::InvalidRequest(format!(
            "empty environment variable `{ENV_MCP_SOCK}`"
        )));
    }

    let token = std::env::var(ENV_MCP_TOKEN).map_err(|_| {
        McpError::Unauthorized(format!("missing environment variable `{ENV_MCP_TOKEN}`"))
    })?;
    if token.trim().is_empty() {
        return Err(McpError::Unauthorized(format!(
            "empty environment variable `{ENV_MCP_TOKEN}`"
        )));
    }

    run_stdio_to_uds_bridge(Path::new(&sock_path), &token).await
}
