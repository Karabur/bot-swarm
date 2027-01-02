//! External CLI harness runner (`claude`, `codex`, `agy`, `grok`) inside OS sandbox (`T3.7`).

pub mod agy;
pub mod claude;
pub mod codex;
pub mod grok;

use crate::api_runner::builtin_tools::ChunkStream;
use crate::error::{HarnessError, Result};
use crate::runner::{
    AgentRunner, BoxFuture, CancellationToken, HarnessEvent, TurnOutcome, TurnRequest,
};
use bs_mcp::{ENV_MCP_SOCK, ENV_MCP_TOKEN};
use bs_proto::{PolicyAction, PolicyDecision, PolicyGate, SessionState, SubagentId};
use bs_sandbox::{SandboxRunner, SandboxSpec, StreamScrubber, TextScrubber};
use bs_vault::SecretScrubber;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use ulid::Ulid;

/// How long stderr may stay open after the CLI exited (a descendant can hold the pipe).
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// The prompt of a CLI turn with its attached files listed after the user's text:
///
/// ```text
/// <the user's text, unchanged>
///
/// Attached files:
/// [image 1] /tmp/…/sessions/sess_…/attachments/att_….png (image/png, 123 KB)
/// Open it with your file-reading tool to see it.
/// ```
///
/// `attached_natively`: the CLI also received the images as image input (codex `--image`),
/// so the closing line says so instead of asking the agent to open the files.
pub fn prompt_with_attachments(
    prompt: &str,
    attachments: &[crate::runner::TurnAttachment],
    attached_natively: bool,
) -> String {
    if attachments.is_empty() {
        return prompt.to_owned();
    }
    let mut block = String::from("Attached files:\n");
    for att in attachments {
        block.push_str(&format!(
            "[{}] {} ({}, {})\n",
            att.label,
            att.path.display(),
            att.mime,
            bs_proto::human_size(att.size)
        ));
    }
    let one = attachments.len() == 1;
    block.push_str(match (attached_natively, one) {
        (true, true) => "The image is attached to this message; the file is at this path.",
        (true, false) => "The images are attached to this message; the files are at these paths.",
        (false, true) => "Open it with your file-reading tool to see it.",
        (false, false) => "Open them with your file-reading tool to see them.",
    });
    if prompt.trim().is_empty() {
        block
    } else {
        format!("{prompt}\n\n{block}")
    }
}

/// Supported external CLI harness adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CliHarnessKind {
    Claude,
    Codex,
    /// Google Antigravity CLI (`agy`).
    Agy,
    /// xAI Grok Build CLI (`grok`).
    Grok,
}

/// Parses `"cli:claude"`, `"cli:codex"`, `"cli:agy"`, `"cli:grok"` (or bare names).
pub fn parse_cli_harness_spec(spec: &str) -> Result<CliHarnessKind> {
    let normalized = spec.strip_prefix("cli:").unwrap_or(spec);
    match normalized {
        "claude" => Ok(CliHarnessKind::Claude),
        "codex" => Ok(CliHarnessKind::Codex),
        "agy" => Ok(CliHarnessKind::Agy),
        "grok" => Ok(CliHarnessKind::Grok),
        other => Err(HarnessError::InvalidHarnessSpec(format!(
            "unsupported CLI harness `{other}` in `{spec}`"
        ))),
    }
}

/// Binary paths and ephemeral MCP config directory for [`CliHarnessRunner`].
#[derive(Debug, Clone)]
pub struct CliHarnessConfig {
    pub bot_swarm_bin: PathBuf,
    pub claude_bin: PathBuf,
    pub codex_bin: PathBuf,
    pub agy_bin: PathBuf,
    pub grok_bin: PathBuf,
    pub mcp_config_dir: PathBuf,
    /// App-owned `HOME` of `agy`. The Core MCP server is registered in its global
    /// `mcp_config.json` before each agy turn (agy has no per-run MCP flag). `None` leaves agy's
    /// config alone, so a personal `~/.gemini` is never written.
    pub agy_home: Option<PathBuf>,
    /// App-owned `GROK_HOME` of `grok`. The Core MCP server is registered in its `config.toml`
    /// before each grok turn (grok has no per-run MCP flag). `None` leaves grok's config alone,
    /// so a personal `~/.grok` is never written.
    pub grok_home: Option<PathBuf>,
}

impl Default for CliHarnessConfig {
    fn default() -> Self {
        let bot_swarm_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bot-swarm"));
        Self {
            bot_swarm_bin,
            claude_bin: PathBuf::from("claude"),
            codex_bin: PathBuf::from("codex"),
            agy_bin: PathBuf::from("agy"),
            grok_bin: PathBuf::from("grok"),
            mcp_config_dir: std::env::temp_dir(),
            agy_home: None,
            grok_home: None,
        }
    }
}

/// Accumulated parsing state across NDJSON lines emitted by a CLI subprocess.
#[derive(Debug, Default)]
pub struct CliParseState {
    pub external_session_id: Option<String>,
    pub final_message: Option<String>,
    pub last_assistant_text: String,
    pub tool_calls_executed: usize,
    pub active_tools: HashMap<String, String>,
    pub active_subagents: HashMap<String, SubagentId>,
    /// Error reported by the CLI's own final result event (e.g. claude `is_error: true`).
    pub result_error: Option<String>,
    /// Model the CLI announced (claude `system` init event), used to label token usage.
    pub model: Option<String>,
}

/// Builds the ephemeral `mcp.json` configuration pointing at `bot-swarm internal-mcp-stdio`.
pub fn build_mcp_config_json(
    bot_swarm_bin: &Path,
    mcp_sock_path: Option<&Path>,
    mcp_token: Option<&str>,
) -> Value {
    let mut env = serde_json::Map::new();
    if let Some(sock) = mcp_sock_path {
        env.insert(
            ENV_MCP_SOCK.to_owned(),
            Value::String(sock.to_string_lossy().into_owned()),
        );
    }
    if let Some(tok) = mcp_token {
        env.insert(ENV_MCP_TOKEN.to_owned(), Value::String(tok.to_owned()));
    }

    json!({
        "mcpServers": {
            "bot-swarm": {
                "command": bot_swarm_bin.to_string_lossy(),
                "args": ["internal-mcp-stdio"],
                "env": Value::Object(env),
            }
        }
    })
}

struct EphemeralMcpConfig {
    path: PathBuf,
}

impl EphemeralMcpConfig {
    fn create(dir: &Path, session_id: &str, payload: &Value) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let unique = Ulid::new().to_string().to_lowercase();
        let path = dir.join(format!("bs-mcp-{session_id}-{unique}.json"));
        let bytes = serde_json::to_vec_pretty(payload)?;
        std::fs::write(&path, bytes)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for EphemeralMcpConfig {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Executes external CLIs (`claude`, `codex`, `agy`) inside [`SandboxRunner`] with
/// Core MCP injection, scrubbed streams, zero-hang closed stdin, and instant cancellation.
pub struct CliHarnessRunner {
    config: CliHarnessConfig,
    policy_gate: Arc<dyn PolicyGate>,
    sandbox_runner: Arc<dyn SandboxRunner>,
    scrubber: Arc<SecretScrubber>,
    extra_scrubber: Option<Arc<SecretScrubber>>,
}

/// Applies the vault scrubber and then the per-turn credential scrubber.
struct ChainedScrubber {
    base: Arc<SecretScrubber>,
    extra: Option<Arc<SecretScrubber>>,
}

impl TextScrubber for ChainedScrubber {
    fn scrub(&self, text: &str) -> String {
        let once = self.base.scrub_str(text);
        match &self.extra {
            Some(extra) => extra.scrub_str(&once),
            None => once,
        }
    }

    fn stream(&self) -> Option<Box<dyn StreamScrubber>> {
        let stages = std::iter::once(Arc::clone(&self.base)).chain(self.extra.clone());
        Some(Box::new(ChunkStream::new(stages)))
    }
}

/// Scrubs a JSON line again after decoding it: a secret the CLI wrote with JSON escapes
/// (`A`, `\/`, ...) is plain text in the decoded strings. Lines that are not JSON, or that
/// hold no secret, come back unchanged.
fn scrub_json_strings(line: &str, scrubber: &dyn TextScrubber) -> String {
    fn walk(value: &mut Value, scrubber: &dyn TextScrubber, changed: &mut bool) {
        match value {
            Value::String(text) => {
                let scrubbed = scrubber.scrub(text);
                if scrubbed != *text {
                    *text = scrubbed;
                    *changed = true;
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, scrubber, changed);
                }
            }
            Value::Object(map) => {
                let entries = std::mem::take(map);
                for (key, mut item) in entries {
                    walk(&mut item, scrubber, changed);
                    let scrubbed_key = scrubber.scrub(&key);
                    if scrubbed_key != key {
                        *changed = true;
                    }
                    map.insert(scrubbed_key, item);
                }
            }
            _ => {}
        }
    }

    let trimmed = line.trim_start();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return line.to_owned();
    }
    let Ok(mut value) = serde_json::from_str::<Value>(line) else {
        return line.to_owned();
    };
    let mut changed = false;
    walk(&mut value, scrubber, &mut changed);
    if !changed {
        return line.to_owned();
    }
    let mut out = value.to_string();
    if line.ends_with('\n') {
        out.push('\n');
    }
    out
}

impl CliHarnessRunner {
    /// Creates a new [`CliHarnessRunner`] using the supplied `config`, `policy_gate`,
    /// `sandbox_runner`, and `scrubber`.
    pub fn new(
        config: CliHarnessConfig,
        policy_gate: Arc<dyn PolicyGate>,
        sandbox_runner: Arc<dyn SandboxRunner>,
        scrubber: Arc<SecretScrubber>,
    ) -> Self {
        Self {
            config,
            policy_gate,
            sandbox_runner,
            scrubber,
            extra_scrubber: None,
        }
    }

    /// Also redacts the values in `extra` (for example the provider credential injected into
    /// this turn's environment) from the CLI's stdout and stderr.
    pub fn with_extra_scrubber(mut self, extra: Arc<SecretScrubber>) -> Self {
        self.extra_scrubber = Some(extra);
        self
    }

    fn binary_for(&self, kind: CliHarnessKind) -> &Path {
        match kind {
            CliHarnessKind::Claude => &self.config.claude_bin,
            CliHarnessKind::Codex => &self.config.codex_bin,
            CliHarnessKind::Agy => &self.config.agy_bin,
            CliHarnessKind::Grok => &self.config.grok_bin,
        }
    }
}

impl AgentRunner for CliHarnessRunner {
    fn run_turn<'a>(
        &'a self,
        req: TurnRequest,
        events_tx: mpsc::Sender<HarnessEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<TurnOutcome>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HarnessError::Cancelled);
            }

            let kind = parse_cli_harness_spec(&req.harness)?;
            let binary = self.binary_for(kind).to_path_buf();

            // SEC-U4: Gate external CLI spawn through PolicyGate::check(ExecSpawn).
            let policy_ctx = req.principal.to_policy_context();
            let policy_action = PolicyAction::ExecSpawn {
                binary: binary.to_string_lossy().into_owned(),
                cwd: req.workspace_root.clone(),
            };
            match self.policy_gate.check(&policy_ctx, &policy_action) {
                PolicyDecision::Allow => {}
                PolicyDecision::Deny { reason } => return Err(HarnessError::PolicyDenied(reason)),
                PolicyDecision::RequireUserApproval { prompt } => {
                    return Err(HarnessError::PolicyDenied(format!(
                        "user approval required: {prompt}"
                    )));
                }
            }

            let mcp_json = build_mcp_config_json(
                &self.config.bot_swarm_bin,
                req.mcp_sock_path.as_deref(),
                req.mcp_token.as_deref(),
            );
            let mcp_file = EphemeralMcpConfig::create(
                &self.config.mcp_config_dir,
                req.principal.session_id.as_str(),
                &mcp_json,
            )?;

            let args = match kind {
                CliHarnessKind::Claude => claude::build_claude_args(&req, mcp_file.path()),
                CliHarnessKind::Codex => codex::build_codex_args(&req, &self.config.bot_swarm_bin),
                CliHarnessKind::Agy => agy::build_agy_args(&req, mcp_file.path()),
                CliHarnessKind::Grok => grok::build_grok_args(&req, mcp_file.path()),
            };
            if kind == CliHarnessKind::Agy {
                if let Some(home) = &self.config.agy_home {
                    let sock = req
                        .mcp_sock_path
                        .as_deref()
                        .filter(|_| req.mcp_token.is_some());
                    if let Err(err) =
                        agy::write_agy_mcp_config(home, &self.config.bot_swarm_bin, sock)
                    {
                        // The turn still runs, only without the Core MCP tools.
                        tracing::warn!(error = %err, "could not register the Core MCP server for agy");
                    }
                }
            } else if kind == CliHarnessKind::Grok {
                if let Some(home) = &self.config.grok_home {
                    let sock = req
                        .mcp_sock_path
                        .as_deref()
                        .filter(|_| req.mcp_token.is_some());
                    if let Err(err) =
                        grok::write_grok_mcp_config(home, &self.config.bot_swarm_bin, sock)
                    {
                        tracing::warn!(error = %err, "could not register the Core MCP server for grok");
                    }
                }
            }

            let mut spec = SandboxSpec::new(&req.workspace_root);
            spec.readable_paths.push(req.workspace_root.clone());
            spec.readable_paths.push(mcp_file.path().to_path_buf());
            spec.writable_paths.push(req.workspace_root.clone());
            spec.readable_paths
                .extend(req.extra_readable_paths.iter().cloned());
            spec.writable_paths
                .extend(req.extra_writable_paths.iter().cloned());
            spec.denied_paths.extend(req.denied_paths.iter().cloned());
            spec.write_denied_paths
                .extend(req.write_denied_paths.iter().cloned());
            spec.unix_socket_connect
                .extend(req.unix_socket_connect.iter().cloned());
            spec.unix_socket_dirs
                .extend(req.unix_socket_dirs.iter().cloned());
            spec.clear_env = req.clear_env;
            spec.local_network_only = req.local_network_only;
            spec.loopback_ports
                .extend(req.loopback_ports.iter().copied());
            spec.allow_network = req.allow_network_in_sandbox;
            spec.env
                .extend(req.extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
            spec.env_remove.extend(req.env_remove.iter().cloned());
            if let Some(ref sock) = req.mcp_sock_path {
                spec.env
                    .insert(ENV_MCP_SOCK.to_owned(), sock.to_string_lossy().into_owned());
            }
            if let Some(ref tok) = req.mcp_token {
                spec.env.insert(ENV_MCP_TOKEN.to_owned(), tok.clone());
            }

            let scrubber: Arc<dyn TextScrubber> = Arc::new(ChainedScrubber {
                base: Arc::clone(&self.scrubber),
                extra: self.extra_scrubber.clone(),
            });
            let mut child = self
                .sandbox_runner
                .spawn(&spec, &binary, &args, Arc::clone(&scrubber))
                .await?;

            // Zero Headless Hang Guarantee: close child stdin immediately so headless CLIs
            // never block waiting for interactive TTY input.
            drop(child.take_stdin());

            let mut stdout_reader = child.take_stdout();
            let stderr_reader = child.take_stderr();
            let stderr_task = tokio::spawn(async move {
                match stderr_reader {
                    Some(mut reader) => reader.read_all_scrubbed().await.unwrap_or_default(),
                    None => String::new(),
                }
            });

            let mut parse_state = CliParseState::default();
            let mut cancelled = false;

            if let Some(ref mut reader) = stdout_reader {
                loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            cancelled = true;
                            let _ = child.kill().await;
                            break;
                        }
                        line_res = reader.next_line_scrubbed() => {
                            let line = match line_res? {
                                Some(l) => l,
                                None => break,
                            };
                            let line = scrub_json_strings(&line, scrubber.as_ref());
                            let events = match kind {
                                CliHarnessKind::Claude => {
                                    claude::parse_ndjson_line(&line, &req, &mut parse_state)?
                                }
                                CliHarnessKind::Codex => {
                                    codex::parse_ndjson_line(&line, &mut parse_state)?
                                }
                                CliHarnessKind::Agy => {
                                    agy::parse_ndjson_line(&line, &mut parse_state)?
                                }
                                CliHarnessKind::Grok => {
                                    grok::parse_ndjson_line(&line, &req, &mut parse_state)?
                                }
                            };
                            for ev in events {
                                let _ = events_tx.send(ev).await;
                            }
                        }
                    }
                }
            }

            if cancelled {
                let _ = child.wait().await;
                stderr_task.abort();
                for (_call_id, sub_id) in parse_state.active_subagents.drain() {
                    let _ = events_tx
                        .send(HarnessEvent::SubagentFinished {
                            subagent_id: sub_id,
                            status: SessionState::Cancelled,
                        })
                        .await;
                }
                return Err(HarnessError::Cancelled);
            }

            let status = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stderr_task.abort();
                    return Err(HarnessError::Cancelled);
                }
                res = child.wait() => res?,
            };
            // A descendant that inherited stderr can keep the pipe open after the CLI exited.
            let mut stderr_task = stderr_task;
            let stderr_text =
                match tokio::time::timeout(STDERR_DRAIN_TIMEOUT, &mut stderr_task).await {
                    Ok(joined) => joined.unwrap_or_default(),
                    Err(_) => {
                        stderr_task.abort();
                        String::new()
                    }
                };

            for (_call_id, sub_id) in parse_state.active_subagents.drain() {
                let _ = events_tx
                    .send(HarnessEvent::SubagentFinished {
                        subagent_id: sub_id,
                        status: if status.success() {
                            SessionState::Completed
                        } else {
                            SessionState::Failed
                        },
                    })
                    .await;
            }

            // Never claim completion for a failed CLI run: a non-zero exit or an error result
            // event is a failure even if some assistant text was streamed before it.
            if !status.success() || parse_state.result_error.is_some() {
                let mut detail = parse_state.result_error.clone().unwrap_or_default();
                let stderr_trimmed = stderr_text.trim();
                if !stderr_trimmed.is_empty() {
                    if !detail.is_empty() {
                        detail.push('\n');
                    }
                    detail.push_str(stderr_trimmed);
                }
                if detail.is_empty() {
                    detail = "no error output".to_owned();
                }
                return Err(HarnessError::ToolExecution(format!(
                    "CLI harness `{}` exited with status {}: {}",
                    binary.display(),
                    status
                        .code()
                        .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
                    detail
                )));
            }

            let final_message = parse_state
                .final_message
                .unwrap_or(parse_state.last_assistant_text);

            Ok(TurnOutcome {
                final_message,
                external_session_id: parse_state.external_session_id,
                tool_calls_executed: parse_state.tool_calls_executed,
                cancelled: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_sandbox::ScrubbedReader;

    const PEM: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\n-----END OPENSSH PRIVATE KEY-----\n";

    fn chained() -> Result<ChainedScrubber> {
        Ok(ChainedScrubber {
            base: Arc::new(SecretScrubber::from_secrets([("ssh_key", PEM)])?),
            extra: Some(Arc::new(SecretScrubber::from_secrets([(
                "gh_token",
                "ghp_turn_credential_123",
            )])?)),
        })
    }

    /// S-M2: a multi-line key printed by the CLI is redacted even though no single line holds
    /// it, and a credential of the per-turn scrubber is redacted too.
    #[tokio::test]
    async fn cli_output_redacts_a_multi_line_key_across_lines() -> Result<()> {
        let scrubber: Arc<dyn TextScrubber> = Arc::new(chained()?);
        let output = format!("start\n{PEM}token=ghp_turn_credential_123\nend\n");
        let mut reader = ScrubbedReader::new(output.as_bytes(), scrubber);
        let out = reader.read_all_scrubbed().await?;
        assert_eq!(
            out,
            "start\n<REDACTED:ssh_key>token=<REDACTED:gh_token>\nend\n"
        );
        Ok(())
    }

    /// S-M2: JSON-escaped forms in an NDJSON line are redacted, including a form only a JSON
    /// decoder turns back into the secret (`\u` escapes).
    #[tokio::test]
    async fn cli_ndjson_redacts_json_escaped_secrets() -> Result<()> {
        let scrubber: Arc<dyn TextScrubber> = Arc::new(chained()?);
        let escaped = serde_json::to_string(PEM)?;
        let line = format!("{{\"type\":\"text\",\"text\":{escaped}}}\n");
        let mut reader = ScrubbedReader::new(line.as_bytes(), Arc::clone(&scrubber));
        let streamed = reader.read_all_scrubbed().await?;
        assert!(!streamed.contains("b3BlbnNzaC1rZXktdjEAAAAA"), "{streamed}");

        let token_u = "ghp_turn_credential_123"
            .chars()
            .map(|c| format!("\\u{:04x}", c as u32))
            .collect::<String>();
        let line = format!("{{\"type\":\"text\",\"text\":\"t={token_u}\"}}\n");
        let mut reader = ScrubbedReader::new(line.as_bytes(), Arc::clone(&scrubber));
        let streamed = reader.read_all_scrubbed().await?;
        let decoded = scrub_json_strings(&streamed, scrubber.as_ref());
        let value: Value = serde_json::from_str(&decoded)?;
        assert_eq!(value["text"], "t=<REDACTED:gh_token>");
        assert!(decoded.ends_with('\n'));

        let plain = "{\"type\":\"text\",\"text\":\"hello\"}\n";
        assert_eq!(scrub_json_strings(plain, scrubber.as_ref()), plain);
        assert_eq!(
            scrub_json_strings("not json", scrubber.as_ref()),
            "not json"
        );
        Ok(())
    }
}
