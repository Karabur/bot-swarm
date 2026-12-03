//! Stdio-to-Unix-socket MCP relay for external CLI harnesses (`claude`, `codex`, `agy`).

use crate::error::{McpError, Result, MCP_ERR_UNAUTHORIZED};
use crate::protocol::{AuthenticateResult, JsonRpcRequest, JsonRpcResponse, METHOD_AUTHENTICATE};
use crate::uds_server::{read_limited_line, ENV_MCP_SOCK, ENV_MCP_TOKEN, MAX_FRAME_BYTES};
use std::io::{BufRead, Write};
use std::path::Path;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

const AUTH_REQUEST_ID: &str = "__bs_mcp_auth";

/// Frames the server may send before the authentication response (notifications, for
/// example). They are passed on to stdout after authentication; more than this is an error.
const MAX_FRAMES_BEFORE_AUTH: usize = 64;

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

    let early_frames = authenticate_stream(&mut server_buf, &mut server_writer, token).await?;
    for frame in early_frames {
        stdout.write_all(&frame).await?;
    }
    stdout.flush().await?;

    let mut stdin_buf = BufReader::new(stdin);

    let stdin_to_server = async {
        let mut line = Vec::with_capacity(1024);
        loop {
            line.clear();
            let n = read_limited_line(&mut stdin_buf, &mut line, MAX_FRAME_BYTES).await?;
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
            let n = read_limited_line(&mut server_buf, &mut line, MAX_FRAME_BYTES).await?;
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

/// Sends `bs/authenticate` and reads frames until the response with the auth request's id.
/// Returns the other frames the server sent first (each ending in `\n`), for the caller to
/// pass on.
async fn authenticate_stream<R, W>(
    server_buf: &mut BufReader<R>,
    server_writer: &mut W,
    token: &str,
) -> Result<Vec<Vec<u8>>>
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

    let auth_id = serde_json::Value::String(AUTH_REQUEST_ID.to_owned());
    let mut early_frames = Vec::new();
    let mut line = Vec::new();
    let resp = loop {
        line.clear();
        let n = read_limited_line(server_buf, &mut line, MAX_FRAME_BYTES).await?;
        if n == 0 {
            return Err(McpError::Unauthorized(
                "MCP server closed connection during authentication".to_owned(),
            ));
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_slice(line.trim_ascii())
            .map_err(|err| McpError::ParseError(format!("invalid frame during auth: {err}")))?;
        let is_auth_response = value.get("id") == Some(&auth_id)
            && (value.get("result").is_some() || value.get("error").is_some());
        if is_auth_response {
            break serde_json::from_value::<JsonRpcResponse>(value).map_err(|err| {
                McpError::ParseError(format!("invalid auth response JSON: {err}"))
            })?;
        }
        if early_frames.len() >= MAX_FRAMES_BEFORE_AUTH {
            return Err(McpError::Unauthorized(format!(
                "no authentication response within {MAX_FRAMES_BEFORE_AUTH} frames"
            )));
        }
        let mut early = line.clone();
        if !early.ends_with(b"\n") {
            early.push(b'\n');
        }
        early_frames.push(early);
    };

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

    Ok(early_frames)
}

/// Blocking twin of [`read_limited_line`]: reads one line of at most `max_bytes` into `buf`.
fn read_limited_line_blocking<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        let (take, done) = match available.iter().position(|b| *b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        if total + take > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("JSON-RPC frame exceeds maximum size of {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if done {
            return Ok(total);
        }
    }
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
            match read_limited_line_blocking(&mut locked, &mut line, MAX_FRAME_BYTES) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    /// A notification before the auth reply is passed on, and the bridge authenticates on
    /// the reply with the matching id (review-3 F17).
    #[tokio::test]
    async fn auth_waits_for_the_matching_response_id() -> Result<()> {
        let (bridge_stream, server_stream) = tokio::io::duplex(64 * 1024);
        let (_stdin_writer, bridge_stdin) = tokio::io::duplex(1024);
        let (bridge_stdout, stdout_reader) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server_stream);
            let mut r = BufReader::new(r);
            let mut line = String::new();
            r.read_line(&mut line).await?;
            w.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/x\"}\n")
                .await?;
            w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"other\",\"result\":{}}\n")
                .await?;
            w.write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":\"__bs_mcp_auth\",\"result\":{\"authenticated\":true,\"session_id\":\"s1\",\"session_kind\":\"chat\"}}\n",
            )
            .await?;
            // Close: the bridge ends after relaying.
            Ok::<_, std::io::Error>(())
        });
        bridge_stdio_with_stream(bridge_stdin, bridge_stdout, bridge_stream, "tok").await?;
        server
            .await
            .map_err(|e| McpError::Internal(e.to_string()))??;
        let mut out = String::new();
        let mut reader = BufReader::new(stdout_reader);
        reader.read_line(&mut out).await?;
        assert!(out.contains("notifications/x"), "{out}");
        out.clear();
        reader.read_line(&mut out).await?;
        assert!(out.contains("\"other\""), "{out}");
        Ok(())
    }

    #[test]
    fn blocking_reader_caps_line_length() {
        let mut ok = std::io::Cursor::new(b"abc\ndef".to_vec());
        let mut buf = Vec::new();
        assert_eq!(
            read_limited_line_blocking(&mut ok, &mut buf, 4).ok(),
            Some(4)
        );
        let mut long = std::io::Cursor::new(vec![b'x'; 100]);
        buf.clear();
        assert!(read_limited_line_blocking(&mut long, &mut buf, 10).is_err());
    }

    #[tokio::test]
    async fn bridge_refuses_an_oversized_server_frame() {
        let mut reader = BufReader::new(std::io::Cursor::new(vec![b'x'; 100]));
        let mut buf = Vec::new();
        assert!(read_limited_line(&mut reader, &mut buf, 10).await.is_err());
    }

    /// Runs the bridge against a fake server that reads the auth request, checks it, then
    /// writes `reply` and closes. Returns the bridge result and what reached stdout.
    async fn bridge_against(reply: Vec<u8>) -> (Result<()>, String) {
        let (bridge_stream, server_stream) = tokio::io::duplex(1024 * 1024);
        let (_stdin_writer, bridge_stdin) = tokio::io::duplex(1024);
        let (bridge_stdout, mut stdout_reader) = tokio::io::duplex(1024 * 1024);
        let server = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server_stream);
            let mut r = BufReader::new(r);
            let mut line = String::new();
            r.read_line(&mut line).await?;
            let req: JsonRpcRequest = serde_json::from_str(line.trim())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            assert_eq!(req.method, METHOD_AUTHENTICATE);
            assert_eq!(req.id, Some(serde_json::json!(AUTH_REQUEST_ID)));
            assert_eq!(req.params, Some(serde_json::json!({ "token": "tok" })));
            // The bridge may hang up mid-reply (an oversized frame); that is not a failure here.
            let _ = w.write_all(&reply).await;
            let _ = w.shutdown().await;
            Ok::<_, std::io::Error>(())
        });
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            bridge_stdio_with_stream(bridge_stdin, bridge_stdout, bridge_stream, "tok"),
        )
        .await
        .unwrap_or_else(|_| Err(McpError::Internal("bridge timed out".to_owned())));
        let server_res = server.await;
        assert!(
            matches!(server_res, Ok(Ok(()))),
            "fake server failed: {server_res:?}"
        );
        let mut out = String::new();
        let _ = stdout_reader.read_to_string(&mut out).await;
        (res, out)
    }

    fn auth_ok() -> String {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":\"{AUTH_REQUEST_ID}\",\"result\":{{\"authenticated\":true,\"session_id\":\"s1\",\"session_kind\":\"chat\"}}}}\n"
        )
    }

    #[tokio::test]
    async fn auth_failures_end_the_bridge_with_the_right_error() {
        // The server closes before answering.
        let (res, out) = bridge_against(Vec::new()).await;
        assert!(matches!(res, Err(McpError::Unauthorized(_))), "{res:?}");
        assert!(out.is_empty());

        // The server refuses the token.
        let reply = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":\"{AUTH_REQUEST_ID}\",\"error\":{{\"code\":{MCP_ERR_UNAUTHORIZED},\"message\":\"bad token\"}}}}\n"
        );
        let (res, _) = bridge_against(reply.into_bytes()).await;
        assert!(
            matches!(&res, Err(McpError::Unauthorized(m)) if m == "bad token"),
            "{res:?}"
        );

        // Another error code is not reported as a token problem.
        let reply = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":\"{AUTH_REQUEST_ID}\",\"error\":{{\"code\":-32603,\"message\":\"boom\"}}}}\n"
        );
        let (res, _) = bridge_against(reply.into_bytes()).await;
        assert!(
            matches!(&res, Err(McpError::Internal(m)) if m.contains("-32603") && m.contains("boom")),
            "{res:?}"
        );

        // `authenticated: false` and a result of the wrong shape are refusals.
        for result in [
            "{\"authenticated\":false,\"session_id\":\"s1\",\"session_kind\":\"chat\"}",
            "{\"ok\":true}",
            "null",
        ] {
            let reply = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":\"{AUTH_REQUEST_ID}\",\"result\":{result}}}\n"
            );
            let (res, out) = bridge_against(reply.into_bytes()).await;
            assert!(
                matches!(res, Err(McpError::Unauthorized(_))),
                "{result}: {res:?}"
            );
            assert!(out.is_empty());
        }

        // A frame that is not JSON during the handshake.
        let (res, _) = bridge_against(b"hello\n".to_vec()).await;
        assert!(matches!(res, Err(McpError::ParseError(_))), "{res:?}");
    }

    #[tokio::test]
    async fn a_server_that_never_answers_auth_is_cut_off() {
        let mut reply = Vec::new();
        for i in 0..=MAX_FRAMES_BEFORE_AUTH {
            reply.extend_from_slice(
                format!("{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/n{i}\"}}\n").as_bytes(),
            );
        }
        reply.extend_from_slice(auth_ok().as_bytes());
        let (res, out) = bridge_against(reply).await;
        assert!(matches!(res, Err(McpError::Unauthorized(_))), "{res:?}");
        assert!(out.is_empty(), "nothing is relayed before authentication");
    }

    #[tokio::test]
    async fn early_frames_are_relayed_in_order_after_auth() {
        let mut reply = Vec::new();
        // Blank lines are dropped; a frame with the auth id but no result/error is not the reply.
        reply.extend_from_slice(b"\n");
        reply.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/a\"}\n");
        reply.extend_from_slice(
            format!("{{\"jsonrpc\":\"2.0\",\"id\":\"{AUTH_REQUEST_ID}\",\"method\":\"x\"}}\n")
                .as_bytes(),
        );
        reply.extend_from_slice(auth_ok().as_bytes());
        reply.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/after\"}\n");
        let (res, out) = bridge_against(reply).await;
        assert!(res.is_ok(), "{res:?}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert!(lines[0].contains("notifications/a"));
        assert!(lines[1].contains("\"method\":\"x\""));
        assert!(lines[2].contains("notifications/after"));
        assert!(
            !out.contains("authenticated"),
            "the auth reply is not relayed"
        );
    }

    #[tokio::test]
    async fn an_oversized_frame_during_auth_is_refused() {
        let mut reply = vec![b'x'; MAX_FRAME_BYTES + 1];
        reply.push(b'\n');
        let (res, out) = bridge_against(reply).await;
        assert!(matches!(res, Err(McpError::InvalidRequest(_))), "{res:?}");
        assert!(out.is_empty());
    }
}
