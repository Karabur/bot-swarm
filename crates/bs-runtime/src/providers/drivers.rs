//! Per-provider sign-in drivers.
//!
//! Interactive logins are parsed tolerantly: drivers look for an `https://` URL, a
//! code/key prompt, a device code, or a token anywhere in the (ANSI-stripped) output instead
//! of relying on exact screen layouts, so minor CLI wording changes keep working.

use super::process::{LoginCommand, LoginProcess};
use super::text;
use super::{
    FlowOutcome, ProviderAuthConfig, ProviderId, SignInMethod, SignInStep, AGY_ENV_CREDENTIALS,
    CLAUDE_ENV_CREDENTIALS, CODEX_ENV_CREDENTIALS, GROK_ENV_CREDENTIALS, SECRET_AGY_API_KEY,
    SECRET_CLAUDE_API_KEY, SECRET_CLAUDE_OAUTH, SECRET_GROK_API_KEY,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use zeroize::Zeroizing;

/// PTY width: wide enough that TUIs never wrap a long OAuth URL or token.
const PTY_COLS: u16 = 2000;
const PTY_ROWS: u16 = 60;
/// Maximum raw output kept per flow.
const MAX_RAW: usize = 1024 * 1024;
/// How long a CLI may stay silent before a driver nudges it (agy `/login`).
const IDLE_NUDGE: Duration = Duration::from_secs(4);

/// Whether `(provider, method)` runs the provider's CLI.
pub(crate) fn needs_binary(provider: ProviderId, method: SignInMethod) -> bool {
    matches!(
        (provider, method),
        (ProviderId::Claude, SignInMethod::SetupToken)
            | (ProviderId::Codex, _)
            | (ProviderId::Agy, SignInMethod::GoogleOauth)
            | (
                ProviderId::Grok,
                SignInMethod::Browser | SignInMethod::DeviceCode
            )
    )
}

/// `true` when a failed `claude` turn's error text points at the credential (expired or
/// revoked token, invalid API key) rather than at the sandbox or the CLI itself.
pub fn looks_like_claude_auth_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "invalid api key",
        "invalid bearer token",
        "authentication_error",
        "oauth token has expired",
        "oauth token has been revoked",
        "please run /login",
        "invalid x-api-key",
        "401",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Interaction channel between a driver and the UI.
pub(crate) struct FlowCtx {
    emit: Arc<dyn Fn(SignInStep) + Send + Sync>,
    input_rx: mpsc::Receiver<Zeroizing<String>>,
    cancel: bs_core::CancellationToken,
    deadline: Instant,
    /// Values the user typed (codes): redacted from any output shown back.
    redact: Vec<String>,
}

impl FlowCtx {
    pub(crate) fn new(
        _provider: ProviderId,
        emit: Arc<dyn Fn(SignInStep) + Send + Sync>,
        input_rx: mpsc::Receiver<Zeroizing<String>>,
        cancel: bs_core::CancellationToken,
        timeout: Duration,
    ) -> Self {
        Self {
            emit,
            input_rx,
            cancel,
            deadline: Instant::now() + timeout,
            redact: Vec::new(),
        }
    }

    fn emit(&self, step: SignInStep) {
        (self.emit)(step);
    }

    fn progress(&self, message: impl Into<String>) {
        self.emit(SignInStep::Progress {
            message: message.into(),
        });
    }

    /// Asks the user for a value and waits for it (or cancellation / timeout).
    async fn ask(&mut self, prompt: &str, secret: bool) -> Result<Zeroizing<String>, String> {
        self.emit(SignInStep::NeedInput {
            prompt: prompt.to_owned(),
            secret,
        });
        tokio::select! {
            _ = self.cancel.cancelled() => Err("Sign-in cancelled.".to_owned()),
            _ = tokio::time::sleep_until(self.deadline) => Err(timeout_message()),
            value = self.input_rx.recv() => match value {
                Some(v) => Ok(Zeroizing::new(v.trim().to_owned())),
                None => Err("Sign-in cancelled.".to_owned()),
            },
        }
    }
}

fn timeout_message() -> String {
    "Sign-in timed out. Start it again when you are ready.".to_owned()
}

/// Runs one sign-in flow to completion.
pub(crate) async fn run(
    config: &ProviderAuthConfig,
    provider: ProviderId,
    method: SignInMethod,
    binary: Option<PathBuf>,
    mut ctx: FlowCtx,
) -> Result<FlowOutcome, String> {
    let binary = || {
        binary
            .clone()
            .ok_or_else(|| format!("The `{provider}` CLI is not installed."))
    };
    match (provider, method) {
        (ProviderId::Claude, SignInMethod::SetupToken) => {
            claude_setup_token(config, &binary()?, &mut ctx).await
        }
        (ProviderId::Claude, SignInMethod::PasteToken) => {
            let token = ctx
                .ask(
                    "Paste the token printed by `claude setup-token` (starts with sk-ant-oat)",
                    true,
                )
                .await?;
            if !token.starts_with("sk-ant-oat") || token.len() < 30 {
                return Err(
                    "That does not look like a Claude token. Tokens from `claude setup-token` \
                     start with `sk-ant-oat`."
                        .to_owned(),
                );
            }
            Ok(secret(SECRET_CLAUDE_OAUTH, token))
        }
        (ProviderId::Claude, SignInMethod::ApiKey) | (ProviderId::Anthropic, _) => {
            let key = ctx
                .ask("Paste your Anthropic API key (starts with sk-ant-)", true)
                .await?;
            if !key.starts_with("sk-ant-") || key.starts_with("sk-ant-oat") {
                return Err(
                    "That does not look like an Anthropic API key (it should start with \
                     `sk-ant-api`). For a subscription token, use the token method instead."
                        .to_owned(),
                );
            }
            let name = if provider == ProviderId::Claude {
                SECRET_CLAUDE_API_KEY
            } else {
                "anthropic"
            };
            Ok(secret(name, key))
        }
        (ProviderId::Codex, SignInMethod::Browser) => {
            codex_login(config, &binary()?, &[], false, &mut ctx).await
        }
        (ProviderId::Codex, SignInMethod::DeviceCode) => {
            codex_login(config, &binary()?, &["--device-auth"], true, &mut ctx).await
        }
        (ProviderId::Codex, SignInMethod::ApiKey) => {
            let key = ctx
                .ask("Paste your OpenAI API key (starts with sk-)", true)
                .await?;
            if !key.starts_with("sk-") {
                return Err(
                    "That does not look like an OpenAI API key (it should start with `sk-`)."
                        .to_owned(),
                );
            }
            codex_api_key(config, &binary()?, key, &mut ctx).await
        }
        (ProviderId::Agy, SignInMethod::GoogleOauth) => {
            agy_google(config, &binary()?, &mut ctx).await
        }
        (ProviderId::Agy, SignInMethod::ApiKey) | (ProviderId::Gemini, _) => {
            let key = ctx.ask("Paste your Gemini API key", true).await?;
            if key.len() < 20 || key.chars().any(char::is_whitespace) {
                return Err("That does not look like a Gemini API key.".to_owned());
            }
            let name = if provider == ProviderId::Agy {
                SECRET_AGY_API_KEY
            } else {
                "gemini"
            };
            Ok(secret(name, key))
        }
        (ProviderId::Openai, _) => {
            let key = ctx
                .ask("Paste your OpenAI API key (starts with sk-)", true)
                .await?;
            if !key.starts_with("sk-") {
                return Err(
                    "That does not look like an OpenAI API key (it should start with `sk-`)."
                        .to_owned(),
                );
            }
            Ok(secret("openai", key))
        }
        (ProviderId::Grok, SignInMethod::Browser) => {
            grok_login(config, &binary()?, &["--oauth"], false, &mut ctx).await
        }
        (ProviderId::Grok, SignInMethod::DeviceCode) => {
            grok_login(config, &binary()?, &["--device-auth"], true, &mut ctx).await
        }
        (ProviderId::Grok, SignInMethod::ApiKey) | (ProviderId::Xai, _) => {
            let key = ctx
                .ask("Paste your xAI API key (starts with xai-)", true)
                .await?;
            if !key.starts_with("xai-") || key.len() < 20 || key.chars().any(char::is_whitespace) {
                return Err(
                    "That does not look like an xAI API key (it should start with `xai-`)."
                        .to_owned(),
                );
            }
            let name = if provider == ProviderId::Grok {
                SECRET_GROK_API_KEY
            } else {
                "xai"
            };
            Ok(secret(name, key))
        }
        (provider, method) => Err(format!("`{provider}` does not support `{method}`.")),
    }
}

fn secret(secret_name: &'static str, value: Zeroizing<String>) -> FlowOutcome {
    FlowOutcome::Secret {
        secret_name,
        value,
        account: None,
    }
}

/// What woke an interactive driver up.
enum Ev {
    Output,
    Input(Zeroizing<String>),
    Exited,
    Idle,
}

/// A login process plus its accumulated (ANSI-stripped) transcript.
struct Session {
    proc: LoginProcess,
    raw: String,
    pending: Vec<u8>,
    text: String,
    exited: bool,
}

impl Session {
    fn new(proc: LoginProcess) -> Self {
        Self {
            proc,
            raw: String::new(),
            pending: Vec::new(),
            text: String::new(),
            exited: false,
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let (valid, rest) = match std::str::from_utf8(&self.pending) {
            Ok(s) => (s.to_owned(), Vec::new()),
            Err(err) if err.error_len().is_none() => {
                // An incomplete multi-byte character at the end: keep it for the next chunk.
                let cut = err.valid_up_to();
                (
                    String::from_utf8_lossy(&self.pending[..cut]).into_owned(),
                    self.pending[cut..].to_vec(),
                )
            }
            Err(_) => (
                String::from_utf8_lossy(&self.pending).into_owned(),
                Vec::new(),
            ),
        };
        self.pending = rest;
        self.raw.push_str(&valid);
        if self.raw.len() > MAX_RAW {
            let mut cut = self.raw.len() - MAX_RAW;
            while !self.raw.is_char_boundary(cut) {
                cut += 1;
            }
            self.raw.drain(..cut);
        }
        self.text = text::strip_ansi(&self.raw);
    }

    async fn send(&mut self, data: &[u8]) {
        if let Err(err) = self.proc.write(data).await {
            tracing::debug!(error = %err, "login process input write failed");
        }
    }

    /// Sends a line the way a user types it: the text, then Enter as a separate keystroke.
    async fn type_line(&mut self, line: &str) {
        self.send(line.as_bytes()).await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        self.send(b"\r").await;
    }

    async fn next_event(
        &mut self,
        ctx: &mut FlowCtx,
        want_input: bool,
        idle: Option<Duration>,
    ) -> Result<Ev, String> {
        let idle_sleep = tokio::time::sleep(idle.unwrap_or(Duration::from_secs(3600)));
        tokio::select! {
            _ = ctx.cancel.cancelled() => {
                self.proc.kill().await;
                Err("Sign-in cancelled.".to_owned())
            }
            _ = tokio::time::sleep_until(ctx.deadline) => {
                self.proc.kill().await;
                Err(timeout_message())
            }
            chunk = self.proc.next_output(), if !self.exited => match chunk {
                Some(bytes) => {
                    self.append(&bytes);
                    Ok(Ev::Output)
                }
                None => {
                    self.exited = true;
                    Ok(Ev::Exited)
                }
            },
            value = ctx.input_rx.recv(), if want_input => match value {
                Some(v) => Ok(Ev::Input(Zeroizing::new(v.trim().to_owned()))),
                None => {
                    self.proc.kill().await;
                    Err("Sign-in cancelled.".to_owned())
                }
            },
            _ = idle_sleep, if idle.is_some() => Ok(Ev::Idle),
        }
    }

    /// Waits briefly for the process to exit on its own, then kills it.
    async fn finish(&mut self) {
        if tokio::time::timeout(Duration::from_secs(3), self.proc.wait())
            .await
            .is_err()
        {
            self.proc.kill().await;
        }
    }

    fn failure(&self, what: &str, ctx: &FlowCtx) -> String {
        let tail = text::tail_lines(&self.text, 6, &ctx.redact);
        if tail.is_empty() {
            format!("{what} ended without signing in.")
        } else {
            format!("{what} ended without signing in. Last output:\n{tail}")
        }
    }
}

fn path_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLUMNS".to_owned(), PTY_COLS.to_string());
    env.insert("LINES".to_owned(), PTY_ROWS.to_string());
    env
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// `claude setup-token` in a PTY with an app-owned `HOME` and `CLAUDE_CONFIG_DIR`: surface the
/// sign-in URL, pass the pasted code, capture the printed `sk-ant-oat…` token.
async fn claude_setup_token(
    config: &ProviderAuthConfig,
    binary: &Path,
    ctx: &mut FlowCtx,
) -> Result<FlowOutcome, String> {
    let home = config.claude_login_home();
    let mut env = path_env();
    env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    env.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        config.claude_config_dir().to_string_lossy().into_owned(),
    );
    let cmd = LoginCommand {
        program: binary.to_path_buf(),
        args: vec!["setup-token".to_owned()],
        cwd: home,
        env,
        env_remove: strings(CLAUDE_ENV_CREDENTIALS),
    };
    let proc = LoginProcess::spawn_pty(&cmd, PTY_COLS, PTY_ROWS)
        .map_err(|e| format!("Could not start `claude setup-token`: {e}"))?;
    let mut s = Session::new(proc);
    ctx.progress("Started `claude setup-token`. Waiting for the sign-in link…");

    let mut url_sent = false;
    let mut url_from = 0usize;
    let mut awaiting_code = false;
    // TUIs redraw the whole screen, so the prompt text repeats: ask once per attempt.
    let mut can_prompt = true;
    let mut prompt_from = 0usize;
    let mut enter_from = 0usize;
    loop {
        if !url_sent {
            if let Some(url) = text::find_url(
                &s.text,
                url_from,
                &["claude.ai", "claude.com", "anthropic.com"],
                s.exited,
            ) {
                url_sent = true;
                ctx.emit(SignInStep::OpenUrl { url });
            }
        }
        if let Some(token) = text::find_claude_token(&s.text, s.exited) {
            // The TUI may wait for a key press before exiting.
            if !s.exited {
                s.send(b"\r").await;
                s.finish().await;
            }
            return Ok(secret(SECRET_CLAUDE_OAUTH, Zeroizing::new(token)));
        }
        if let Some(end) = text::find_any_ci(&s.text, enter_from, &["press enter to continue"]) {
            enter_from = end;
            s.send(b"\r").await;
        }
        if let Some(end) = text::find_any_ci(&s.text, enter_from, &["press enter to retry"]) {
            // The code was rejected: retrying starts a fresh sign-in with a new link.
            enter_from = end;
            url_from = end;
            prompt_from = end;
            url_sent = false;
            awaiting_code = false;
            can_prompt = true;
            ctx.progress("The code was not accepted. Starting a new sign-in…");
            s.send(b"\r").await;
        }
        if can_prompt && !awaiting_code {
            if let Some(end) = text::find_any_ci(
                &s.text,
                prompt_from,
                &["paste code", "paste the code", "authorization code"],
            ) {
                prompt_from = end;
                awaiting_code = true;
                can_prompt = false;
                ctx.emit(SignInStep::NeedInput {
                    prompt: "After you sign in, paste the code shown in your browser".to_owned(),
                    secret: true,
                });
            }
        }
        if s.exited {
            let status = s.proc.wait().await.ok();
            let what = match status.and_then(|st| st.code()) {
                Some(code) if code != 0 => format!("`claude setup-token` (exit {code})"),
                _ => "`claude setup-token`".to_owned(),
            };
            return Err(s.failure(&what, ctx));
        }
        match s.next_event(ctx, awaiting_code, None).await? {
            Ev::Output | Ev::Exited | Ev::Idle => {}
            Ev::Input(code) => {
                if code.is_empty() {
                    continue;
                }
                ctx.redact.push(code.to_string());
                // `code#state` values are long; type them like a paste.
                s.type_line(&code).await;
                awaiting_code = false;
                ctx.progress("Checking the code…");
            }
        }
    }
}

fn codex_env(config: &ProviderAuthConfig) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert(
        "CODEX_HOME".to_owned(),
        config.codex_home().to_string_lossy().into_owned(),
    );
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env
}

fn codex_args(extra: &[&str]) -> Vec<String> {
    let mut args = strings(&["login", "-c", "cli_auth_credentials_store=\"file\""]);
    args.extend(extra.iter().map(|a| (*a).to_owned()));
    args
}

/// `codex login` (browser + localhost callback) or `codex login --device-auth`.
async fn codex_login(
    config: &ProviderAuthConfig,
    binary: &Path,
    extra: &[&str],
    device: bool,
    ctx: &mut FlowCtx,
) -> Result<FlowOutcome, String> {
    let cmd = LoginCommand {
        program: binary.to_path_buf(),
        args: codex_args(extra),
        cwd: config.codex_home(),
        env: codex_env(config),
        env_remove: strings(CODEX_ENV_CREDENTIALS),
    };
    let mut proc = LoginProcess::spawn_piped(&cmd)
        .map_err(|e| format!("Could not start `codex login`: {e}"))?;
    proc.close_stdin();
    let mut s = Session::new(proc);
    ctx.progress("Started `codex login`. Waiting for the sign-in link…");
    let hosts = ["openai.com", "chatgpt.com"];
    let mut shown = false;
    loop {
        if !shown {
            if let Some(url) = text::find_url(&s.text, 0, &hosts, s.exited) {
                if device {
                    if let Some(code) = text::find_device_code(&s.text, 0) {
                        shown = true;
                        ctx.emit(SignInStep::ShowDeviceCode { code, url });
                    }
                } else {
                    shown = true;
                    ctx.emit(SignInStep::OpenUrl { url });
                }
            }
        }
        if s.exited {
            return codex_result(config, &mut s, ctx).await;
        }
        s.next_event(ctx, false, None).await?;
    }
}

/// `codex login --with-api-key` with the key on stdin.
async fn codex_api_key(
    config: &ProviderAuthConfig,
    binary: &Path,
    key: Zeroizing<String>,
    ctx: &mut FlowCtx,
) -> Result<FlowOutcome, String> {
    let cmd = LoginCommand {
        program: binary.to_path_buf(),
        args: codex_args(&["--with-api-key"]),
        cwd: config.codex_home(),
        env: codex_env(config),
        env_remove: strings(CODEX_ENV_CREDENTIALS),
    };
    let proc = LoginProcess::spawn_piped(&cmd)
        .map_err(|e| format!("Could not start `codex login`: {e}"))?;
    let mut s = Session::new(proc);
    ctx.redact.push(key.to_string());
    let mut line = Zeroizing::new(key.to_string());
    line.push('\n');
    s.send(line.as_bytes()).await;
    s.proc.close_stdin();
    ctx.progress("Saving the API key with `codex login --with-api-key`…");
    while !s.exited {
        s.next_event(ctx, false, None).await?;
    }
    codex_result(config, &mut s, ctx).await
}

async fn codex_result(
    config: &ProviderAuthConfig,
    s: &mut Session,
    ctx: &FlowCtx,
) -> Result<FlowOutcome, String> {
    let ok = s.proc.wait().await.is_ok_and(|st| st.success());
    if ok && config.codex_home().join("auth.json").is_file() {
        return Ok(FlowOutcome::AppDirCredential { account: None });
    }
    Err(s.failure("`codex login`", ctx))
}

fn grok_env(config: &ProviderAuthConfig) -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert(
        "GROK_HOME".to_owned(),
        config.grok_home().to_string_lossy().into_owned(),
    );
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env
}

/// `grok login --oauth` (browser + localhost callback) or `grok login --device-auth`.
async fn grok_login(
    config: &ProviderAuthConfig,
    binary: &Path,
    extra: &[&str],
    device: bool,
    ctx: &mut FlowCtx,
) -> Result<FlowOutcome, String> {
    let mut args = vec!["login".to_owned()];
    args.extend(extra.iter().map(|a| (*a).to_owned()));
    let cmd = LoginCommand {
        program: binary.to_path_buf(),
        args,
        cwd: config.grok_home(),
        env: grok_env(config),
        env_remove: strings(GROK_ENV_CREDENTIALS),
    };
    let mut proc = LoginProcess::spawn_piped(&cmd)
        .map_err(|e| format!("Could not start `grok login`: {e}"))?;
    proc.close_stdin();
    let mut s = Session::new(proc);
    ctx.progress("Started `grok login`. Waiting for the sign-in link…");
    let hosts = ["x.ai", "grok.com"];
    let mut shown = false;
    loop {
        if !shown {
            if let Some(url) = text::find_url(&s.text, 0, &hosts, s.exited) {
                if device {
                    if let Some(code) = text::find_device_code(&s.text, 0) {
                        shown = true;
                        ctx.emit(SignInStep::ShowDeviceCode { code, url });
                    }
                } else {
                    shown = true;
                    ctx.emit(SignInStep::OpenUrl { url });
                }
            }
        }
        if s.exited {
            return grok_result(config, &mut s, ctx).await;
        }
        s.next_event(ctx, false, None).await?;
    }
}

async fn grok_result(
    config: &ProviderAuthConfig,
    s: &mut Session,
    ctx: &FlowCtx,
) -> Result<FlowOutcome, String> {
    let ok = s.proc.wait().await.is_ok_and(|st| st.success());
    if ok && config.grok_home().join("auth.json").is_file() {
        let account = text::find_email(&s.text, 0);
        return Ok(FlowOutcome::AppDirCredential { account });
    }
    Err(s.failure("`grok login`", ctx))
}

/// `agy` Google sign-in with the paste-code (out-of-band) flow, under an app-owned `HOME` and
/// file token storage.
async fn agy_google(
    config: &ProviderAuthConfig,
    binary: &Path,
    ctx: &mut FlowCtx,
) -> Result<FlowOutcome, String> {
    let home = config.agy_home();
    let mut env = path_env();
    env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    env.insert(
        "AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(),
        "1".to_owned(),
    );
    env.insert("ANTIGRAVITY_REMOTE_OOB_AUTH".to_owned(), "1".to_owned());
    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned());
    let cmd = LoginCommand {
        program: binary.to_path_buf(),
        args: Vec::new(),
        cwd: home,
        env,
        env_remove: strings(AGY_ENV_CREDENTIALS),
    };
    let proc = LoginProcess::spawn_pty(&cmd, PTY_COLS, PTY_ROWS)
        .map_err(|e| format!("Could not start `agy`: {e}"))?;
    let mut s = Session::new(proc);
    ctx.progress("Started `agy`. Waiting for the Google sign-in link…");

    let mut url_sent = false;
    let mut picked_method = false;
    let mut typed_login = false;
    let mut awaiting_code = false;
    let mut prompt_from = 0usize;
    let mut submitted_at: Option<usize> = None;
    let mut asked_once = false;
    loop {
        if !picked_method && text::find_any_ci(&s.text, 0, &["select login method"]).is_some() {
            picked_method = true;
            // The first option is Google sign-in.
            s.send(b"\r").await;
        }
        if !url_sent {
            if let Some(url) = text::find_url(&s.text, 0, &["google.com"], s.exited) {
                url_sent = true;
                ctx.emit(SignInStep::OpenUrl { url });
            }
        }
        if !awaiting_code && !asked_once {
            if let Some(end) = text::find_any_ci(&s.text, prompt_from, &["authorization code"]) {
                asked_once = true;
                prompt_from = end;
                awaiting_code = true;
                ctx.emit(SignInStep::NeedInput {
                    prompt: "After you sign in with Google, paste the authorization code"
                        .to_owned(),
                    secret: true,
                });
            }
        }
        if let Some(at) = submitted_at {
            if text::find_any_ci(
                &s.text,
                at,
                &[
                    "signed in as",
                    "logged in as",
                    "successfully logged in",
                    "successfully signed in",
                    "login successful",
                    "authentication successful",
                ],
            )
            .is_some()
            {
                let account = text::find_email(&s.text, at);
                if !s.exited {
                    s.type_line("/exit").await;
                    s.finish().await;
                }
                return Ok(FlowOutcome::AppDirCredential { account });
            }
            if let Some(end) =
                text::find_any_ci(&s.text, at, &["invalid", "failed", "error", "expired"])
            {
                // Rejected code: ask again (the redrawn prompt itself is not a signal).
                submitted_at = None;
                prompt_from = end;
                awaiting_code = true;
                ctx.emit(SignInStep::NeedInput {
                    prompt: "The code was not accepted. Sign in again and paste the new code"
                        .to_owned(),
                    secret: true,
                });
            }
        }
        if s.exited {
            return Err(s.failure("`agy` sign-in", ctx));
        }
        let idle = (!typed_login && !url_sent).then_some(IDLE_NUDGE);
        match s.next_event(ctx, awaiting_code, idle).await? {
            Ev::Output | Ev::Exited => {}
            Ev::Idle => {
                // No login screen yet: open it explicitly.
                typed_login = true;
                s.type_line("/login").await;
            }
            Ev::Input(code) => {
                if code.is_empty() {
                    continue;
                }
                ctx.redact.push(code.to_string());
                s.type_line(&code).await;
                awaiting_code = false;
                submitted_at = Some(s.text.len());
                ctx.progress("Checking the code…");
            }
        }
    }
}
