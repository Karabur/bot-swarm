//! In-app provider sign-in: Bot Swarm owns each provider credential and hands only that
//! credential to the sandboxed CLI.
//!
//! - **claude** — a long-lived subscription token from `claude setup-token` (driven in a PTY),
//!   a pasted token, or an Anthropic API key. Stored in the app [`SecretStore`] (a Bot Swarm
//!   Keychain item on macOS, the encrypted vault on headless) and injected per turn as
//!   `CLAUDE_CODE_OAUTH_TOKEN` / `ANTHROPIC_API_KEY`, with `CLAUDE_CONFIG_DIR` pointing at an
//!   app-owned directory. `claude` then needs neither `~/.claude` nor the user's Keychain.
//! - **codex** — `codex login` (browser), `codex login --device-auth`, or an API key via
//!   `codex login --with-api-key`, all with an app-owned `CODEX_HOME` and file credential
//!   storage (`cli_auth_credentials_store = "file"`).
//! - **agy** — Google sign-in with the paste-code (out-of-band) flow under an app-owned
//!   `HOME` and file token storage (`AGY_CLI_FORCE_FILE_TOKEN_STORAGE`), or a Gemini API key
//!   injected as `GEMINI_API_KEY`.
//! - **grok** — `grok login --oauth` (browser), `grok login --device-auth`, or an xAI API key
//!   injected as `XAI_API_KEY`, all with an app-owned `GROK_HOME` (`auth.json` stored on disk).
//! - **anthropic / openai / gemini / xai** — API keys for `api:*` harnesses, stored under the
//!   existing vault names `anthropic` / `openai` / `gemini` / `xai`.
//!
//! App-owned state lives in `~/.bot-swarm/providers/<provider>/`. Agents never get the user's
//! personal CLI state (`~/.claude`, `~/.codex`, `~/.gemini`, …) or the Keychain.

mod drivers;
pub mod models;
mod process;
mod text;

use bs_harnesses::CliHarnessKind;
use bs_storage::{NewAuditLog, StorageDb};
use bs_vault::{SecretStore, VaultError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

pub use drivers::looks_like_claude_auth_failure;
pub use models::{ModelCatalog, ModelCatalogStatus, ModelSource, ProviderModelsStatus};

/// Where to point users who need to sign in.
pub const SIGN_IN_HINT: &str = "Bot Swarm → Providers & Sign-in";

/// Default limit for one interactive sign-in flow.
pub const DEFAULT_FLOW_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// A provider whose credential Bot Swarm manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    /// `claude` CLI (Claude Code).
    Claude,
    /// `codex` CLI (OpenAI Codex).
    Codex,
    /// `agy` CLI (Google Antigravity).
    Agy,
    /// `grok` CLI (xAI Grok Build).
    Grok,
    /// Anthropic API key for `api:anthropic/*`.
    Anthropic,
    /// OpenAI API key for `api:openai/*`.
    Openai,
    /// Gemini API key for `api:gemini/*`.
    Gemini,
    /// xAI API key for `api:xai/*` (Grok).
    Xai,
}

impl ProviderId {
    /// Every managed provider, CLIs first.
    pub const ALL: [ProviderId; 8] = [
        ProviderId::Claude,
        ProviderId::Codex,
        ProviderId::Agy,
        ProviderId::Grok,
        ProviderId::Anthropic,
        ProviderId::Openai,
        ProviderId::Gemini,
        ProviderId::Xai,
    ];

    /// Stable identifier (`claude`, `codex`, `agy`, `grok`, `anthropic`, `openai`, `gemini`, `xai`).
    pub const fn as_str(self) -> &'static str {
        match self {
            ProviderId::Claude => "claude",
            ProviderId::Codex => "codex",
            ProviderId::Agy => "agy",
            ProviderId::Grok => "grok",
            ProviderId::Anthropic => "anthropic",
            ProviderId::Openai => "openai",
            ProviderId::Gemini => "gemini",
            ProviderId::Xai => "xai",
        }
    }

    /// Parses an identifier; also accepts `cli:<name>`.
    pub fn parse(raw: &str) -> Option<Self> {
        let name = raw.trim().to_ascii_lowercase();
        let name = name.strip_prefix("cli:").unwrap_or(&name);
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }

    /// Human-readable name.
    pub const fn display_name(self) -> &'static str {
        match self {
            ProviderId::Claude => "Claude Code (claude)",
            ProviderId::Codex => "OpenAI Codex (codex)",
            ProviderId::Agy => "Google Antigravity (agy)",
            ProviderId::Grok => "Grok Build (grok)",
            ProviderId::Anthropic => "Anthropic API",
            ProviderId::Openai => "OpenAI API",
            ProviderId::Gemini => "Gemini API",
            ProviderId::Xai => "xAI API (Grok)",
        }
    }

    /// The CLI binary for CLI providers.
    pub const fn cli_binary(self) -> Option<&'static str> {
        match self {
            ProviderId::Claude => Some("claude"),
            ProviderId::Codex => Some("codex"),
            ProviderId::Agy => Some("agy"),
            ProviderId::Grok => Some("grok"),
            _ => None,
        }
    }

    /// The provider that authenticates a CLI harness.
    pub const fn for_cli(kind: CliHarnessKind) -> Self {
        match kind {
            CliHarnessKind::Claude => ProviderId::Claude,
            CliHarnessKind::Codex => ProviderId::Codex,
            CliHarnessKind::Agy => ProviderId::Agy,
            CliHarnessKind::Grok => ProviderId::Grok,
        }
    }

    /// Supported sign-in methods, preferred first.
    pub const fn methods(self) -> &'static [SignInMethod] {
        match self {
            ProviderId::Claude => &[
                SignInMethod::SetupToken,
                SignInMethod::PasteToken,
                SignInMethod::ApiKey,
            ],
            ProviderId::Codex | ProviderId::Grok => &[
                SignInMethod::Browser,
                SignInMethod::DeviceCode,
                SignInMethod::ApiKey,
            ],
            ProviderId::Agy => &[SignInMethod::GoogleOauth, SignInMethod::ApiKey],
            ProviderId::Anthropic | ProviderId::Openai | ProviderId::Gemini | ProviderId::Xai => {
                &[SignInMethod::ApiKey]
            }
        }
    }

    /// Vault secret names that hold this provider's credentials.
    const fn secret_names(self) -> &'static [&'static str] {
        match self {
            ProviderId::Claude => &[SECRET_CLAUDE_OAUTH, SECRET_CLAUDE_API_KEY],
            ProviderId::Codex => &[],
            ProviderId::Agy => &[SECRET_AGY_API_KEY],
            ProviderId::Grok => &[SECRET_GROK_API_KEY],
            ProviderId::Anthropic => &["anthropic"],
            ProviderId::Openai => &["openai"],
            ProviderId::Gemini => &["gemini"],
            ProviderId::Xai => &["xai"],
        }
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Vault secret holding the `claude setup-token` subscription token.
pub const SECRET_CLAUDE_OAUTH: &str = "cli.claude.oauth_token";
/// Vault secret holding an Anthropic API key used by the `claude` CLI.
pub const SECRET_CLAUDE_API_KEY: &str = "cli.claude.api_key";
/// Vault secret holding a Gemini API key used by the `agy` CLI.
pub const SECRET_AGY_API_KEY: &str = "cli.agy.api_key";
/// Vault secret holding an xAI API key used by the `grok` CLI.
pub const SECRET_GROK_API_KEY: &str = "cli.grok.api_key";

/// How a user signs in to a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInMethod {
    /// `claude setup-token`: browser sign-in, paste the code, Bot Swarm captures the token.
    SetupToken,
    /// Paste a token from a `claude setup-token` run by the user.
    PasteToken,
    /// Paste an API key.
    ApiKey,
    /// `codex login`: browser sign-in with a localhost callback.
    Browser,
    /// `codex login --device-auth`: enter a one-time code on another device.
    DeviceCode,
    /// `agy` Google sign-in with a pasted authorization code.
    GoogleOauth,
}

impl SignInMethod {
    /// Stable identifier (`setup_token`, `paste_token`, `api_key`, `browser`, `device_code`,
    /// `google_oauth`).
    pub const fn as_str(self) -> &'static str {
        match self {
            SignInMethod::SetupToken => "setup_token",
            SignInMethod::PasteToken => "paste_token",
            SignInMethod::ApiKey => "api_key",
            SignInMethod::Browser => "browser",
            SignInMethod::DeviceCode => "device_code",
            SignInMethod::GoogleOauth => "google_oauth",
        }
    }

    /// Parses an identifier (`-` and `_` are interchangeable).
    pub fn parse(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
        [
            SignInMethod::SetupToken,
            SignInMethod::PasteToken,
            SignInMethod::ApiKey,
            SignInMethod::Browser,
            SignInMethod::DeviceCode,
            SignInMethod::GoogleOauth,
        ]
        .into_iter()
        .find(|m| m.as_str() == norm)
    }

    /// Short label for a method picker.
    pub const fn label(self) -> &'static str {
        match self {
            SignInMethod::SetupToken => "Sign in with Claude (subscription)",
            SignInMethod::PasteToken => "Paste a token from `claude setup-token`",
            SignInMethod::ApiKey => "Paste an API key",
            SignInMethod::Browser => "Sign in with ChatGPT (browser)",
            SignInMethod::DeviceCode => "Sign in with ChatGPT (device code)",
            SignInMethod::GoogleOauth => "Sign in with Google",
        }
    }

    /// Provider-aware label for a method picker.
    pub const fn label_for(self, provider: ProviderId) -> &'static str {
        match (provider, self) {
            (ProviderId::Grok, SignInMethod::Browser) => "Sign in with xAI (browser)",
            (ProviderId::Grok, SignInMethod::DeviceCode) => "Sign in with xAI (device code)",
            _ => self.label(),
        }
    }
}

impl std::fmt::Display for SignInMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One entry in a provider's method picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodInfo {
    pub id: SignInMethod,
    pub label: String,
}

/// Sign-in status of one provider (never contains a credential).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub provider: ProviderId,
    pub display_name: String,
    /// `"cli"` or `"api"`.
    pub kind: String,
    /// CLI providers: the binary was found.
    pub installed: bool,
    pub binary: Option<String>,
    pub version: Option<String>,
    pub signed_in: bool,
    pub method: Option<SignInMethod>,
    pub account: Option<String>,
    pub signed_in_at_ms: Option<i64>,
    pub methods: Vec<MethodInfo>,
    /// A problem worth showing (for example a locked vault).
    pub detail: Option<String>,
}

/// One step of an interactive sign-in, pushed to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignInStep {
    /// Open this URL in a browser (the CLI may already have opened it).
    OpenUrl { url: String },
    /// Enter `code` at `url`.
    ShowDeviceCode { code: String, url: String },
    /// The flow waits for [`ProviderAuth::submit_input`].
    NeedInput { prompt: String, secret: bool },
    /// Informational progress.
    Progress { message: String },
    /// Signed in.
    Done { account: Option<String> },
    /// The flow ended without signing in.
    Failed { reason: String },
}

impl SignInStep {
    /// `true` for [`SignInStep::Done`] and [`SignInStep::Failed`].
    pub fn is_terminal(&self) -> bool {
        matches!(self, SignInStep::Done { .. } | SignInStep::Failed { .. })
    }
}

/// A [`SignInStep`] tagged with its flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInEvent {
    pub flow_id: String,
    pub provider: ProviderId,
    pub step: SignInStep,
}

/// Receives sign-in steps (the desktop emits them as Tauri events; the headless CLI prints).
pub type StepSink = Arc<dyn Fn(SignInEvent) + Send + Sync>;

/// Provider sign-in errors (never contain a credential).
#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("unknown provider `{0}`")]
    UnknownProvider(String),
    #[error("unknown sign-in method `{0}`")]
    UnknownMethod(String),
    #[error("`{provider}` does not support sign-in method `{method}`")]
    UnsupportedMethod {
        provider: ProviderId,
        method: SignInMethod,
    },
    #[error("the `{0}` CLI is not installed (not found on the search path)")]
    NotInstalled(&'static str),
    #[error("no active sign-in flow `{0}`")]
    FlowNotFound(String),
    #[error("the sign-in flow is not waiting for input")]
    NotWaitingForInput,
    #[error("credential store error: {0}")]
    Vault(#[from] VaultError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Static configuration of provider sign-in on one node.
#[derive(Debug, Clone)]
pub struct ProviderAuthConfig {
    /// `~/.bot-swarm/providers`.
    pub providers_dir: PathBuf,
    /// Directories searched for `claude` / `codex` / `agy`.
    pub search_path: Vec<PathBuf>,
    /// Limit for one interactive flow.
    pub flow_timeout: Duration,
}

impl ProviderAuthConfig {
    /// Defaults for a node whose Bot Swarm home is `bot_swarm_home`.
    pub fn new(bot_swarm_home: &Path, search_path: Vec<PathBuf>) -> Self {
        Self {
            providers_dir: bot_swarm_home.join("providers"),
            search_path,
            flow_timeout: DEFAULT_FLOW_TIMEOUT,
        }
    }

    /// App-owned state directory of `provider`.
    pub fn provider_dir(&self, provider: ProviderId) -> PathBuf {
        self.providers_dir.join(provider.as_str())
    }

    /// `CLAUDE_CONFIG_DIR` for sandboxed turns and `claude setup-token`.
    pub fn claude_config_dir(&self) -> PathBuf {
        self.provider_dir(ProviderId::Claude).join("config")
    }

    /// `HOME` for the unsandboxed `claude setup-token` process.
    pub fn claude_login_home(&self) -> PathBuf {
        self.provider_dir(ProviderId::Claude).join("login-home")
    }

    /// `CODEX_HOME` (holds `auth.json` with file credential storage).
    pub fn codex_home(&self) -> PathBuf {
        self.provider_dir(ProviderId::Codex).join("home")
    }

    /// `HOME` for `agy` (holds its file-stored token).
    pub fn agy_home(&self) -> PathBuf {
        self.provider_dir(ProviderId::Agy).join("home")
    }

    /// `GROK_HOME` for `grok` (holds `auth.json` and `config.toml`).
    pub fn grok_home(&self) -> PathBuf {
        self.provider_dir(ProviderId::Grok).join("home")
    }

    fn metadata_path(&self, provider: ProviderId) -> PathBuf {
        self.provider_dir(provider).join("signin.json")
    }
}

/// Non-secret record of how a provider was signed in (`<provider>/signin.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SignInRecord {
    method: SignInMethod,
    signed_in_at_ms: i64,
    #[serde(default)]
    account: Option<String>,
}

/// What a successful driver produced.
pub(crate) enum FlowOutcome {
    /// Store `value` under `secret_name` in the app secret store.
    Secret {
        secret_name: &'static str,
        value: Zeroizing<String>,
        account: Option<String>,
    },
    /// The CLI wrote its own credential into the app-owned directory.
    AppDirCredential { account: Option<String> },
}

/// Everything a sandboxed CLI turn needs to authenticate.
#[derive(Clone, Default)]
pub struct CliCredential {
    /// Environment for the CLI (config dirs and the credential).
    pub env: HashMap<String, String>,
    /// Inherited variables to remove (credentials of the host environment).
    pub env_remove: Vec<String>,
    /// App-owned directories the CLI may write (its config/state dir).
    pub writable: Vec<PathBuf>,
    /// App-owned directories of other providers (denied).
    pub denied: Vec<PathBuf>,
    /// `(name, value)` of credentials to scrub from the CLI's output.
    pub scrub: Vec<(String, String)>,
}

impl std::fmt::Debug for CliCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliCredential")
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("writable", &self.writable)
            .finish_non_exhaustive()
    }
}

/// Inherited environment variables that would let a CLI use a credential other than the one
/// Bot Swarm injects.
const CLAUDE_ENV_CREDENTIALS: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CONFIG_DIR",
];
const CODEX_ENV_CREDENTIALS: &[&str] = &["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_HOME"];
const AGY_ENV_CREDENTIALS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
];
const GROK_ENV_CREDENTIALS: &[&str] = &["XAI_API_KEY", "GROK_API_KEY", "GROK_HOME"];

struct FlowHandle {
    provider: ProviderId,
    input_tx: mpsc::Sender<Zeroizing<String>>,
    cancel: bs_core::CancellationToken,
}

/// Manages provider credentials and interactive sign-in flows.
pub struct ProviderAuth {
    config: ProviderAuthConfig,
    store: Arc<dyn SecretStore>,
    db: Option<StorageDb>,
    flows: Mutex<HashMap<String, FlowHandle>>,
}

impl std::fmt::Debug for ProviderAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderAuth")
            .field("providers_dir", &self.config.providers_dir)
            .finish_non_exhaustive()
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl ProviderAuth {
    /// Creates the manager. `store` is the app secret store (Keychain / vault).
    pub fn new(config: ProviderAuthConfig, store: Arc<dyn SecretStore>) -> Self {
        Self {
            config,
            store,
            db: None,
            flows: Mutex::new(HashMap::new()),
        }
    }

    /// Records sign-in / sign-out events in `audit_logs` (no secrets).
    pub fn with_audit(mut self, db: StorageDb) -> Self {
        self.db = Some(db);
        self
    }

    /// The configuration.
    pub fn config(&self) -> &ProviderAuthConfig {
        &self.config
    }

    /// The app secret store.
    pub fn store(&self) -> &Arc<dyn SecretStore> {
        &self.store
    }

    /// Creates the app-owned provider directories (mode `0700`).
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        let dirs = [
            self.config.providers_dir.clone(),
            self.config.claude_config_dir(),
            self.config.claude_login_home(),
            self.config.codex_home(),
            self.config.agy_home(),
            self.config.grok_home(),
        ];
        for dir in dirs {
            create_private_dir(&dir)?;
        }
        // File credential storage, never the OS keyring (unreachable inside the sandbox).
        let codex_config = self.config.codex_home().join("config.toml");
        if !codex_config.exists() {
            std::fs::write(&codex_config, "cli_auth_credentials_store = \"file\"\n")?;
        }
        let grok_config = self.config.grok_home().join("config.toml");
        if !grok_config.exists() {
            std::fs::write(&grok_config, "[cli]\nauto_update = false\n")?;
        }
        Ok(())
    }

    /// Runs store / filesystem work off the async workers (Keychain calls block, and may
    /// show a system prompt).
    async fn blocking<T, F>(self: &Arc<Self>, f: F) -> Result<T, ProviderError>
    where
        T: Send + 'static,
        F: FnOnce(&ProviderAuth) -> T + Send + 'static,
    {
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || f(&this))
            .await
            .map_err(|e| ProviderError::Io(std::io::Error::other(e)))
    }

    /// Status of every provider.
    pub async fn status_all(self: &Arc<Self>) -> Vec<ProviderStatus> {
        let mut out = Vec::with_capacity(ProviderId::ALL.len());
        for provider in ProviderId::ALL {
            out.push(self.status(provider).await);
        }
        out
    }

    /// Status of one provider (runs `<cli> --version`, bounded by a short timeout).
    pub async fn status(self: &Arc<Self>, provider: ProviderId) -> ProviderStatus {
        let (record, present, locked) = self
            .blocking(move |this| {
                let record = this.read_record(provider);
                let present = this.credential_present(provider, record.as_ref());
                (record, present, this.store.is_locked())
            })
            .await
            .unwrap_or((None, None, false));
        let mut status = ProviderStatus {
            provider,
            display_name: provider.display_name().to_owned(),
            kind: if provider.cli_binary().is_some() {
                "cli".to_owned()
            } else {
                "api".to_owned()
            },
            installed: provider.cli_binary().is_none(),
            binary: None,
            version: None,
            signed_in: false,
            method: None,
            account: None,
            signed_in_at_ms: None,
            methods: provider
                .methods()
                .iter()
                .map(|m| MethodInfo {
                    id: *m,
                    label: m.label_for(provider).to_owned(),
                })
                .collect(),
            detail: None,
        };
        if let Some(name) = provider.cli_binary() {
            if let Some(binary) = crate::config::find_executable(name, &self.config.search_path) {
                status.installed = true;
                status.version = cli_version(&binary).await;
                status.binary = Some(binary.display().to_string());
            }
        }
        if locked && !provider.secret_names().is_empty() {
            status.detail =
                Some("The vault is locked; unseal it to see or use this credential.".to_owned());
        }
        if let Some(method) = present {
            status.signed_in = true;
            status.method = Some(method);
            status.account = record.as_ref().and_then(|r| r.account.clone());
            status.signed_in_at_ms = record.as_ref().map(|r| r.signed_in_at_ms);
        }
        status
    }

    fn secret_exists(&self, name: &str) -> bool {
        self.store.get_secret(name).is_ok()
    }

    /// The method whose credential is present, if any.
    ///
    /// Trusts the non-secret `signin.json` record when there is one, so a status refresh never
    /// reads secret values (on macOS, reading a Keychain item can prompt after an app
    /// rebuild). Without a record it probes the store: a missing item never prompts.
    fn credential_present(
        &self,
        provider: ProviderId,
        record: Option<&SignInRecord>,
    ) -> Option<SignInMethod> {
        if provider == ProviderId::Codex {
            return self
                .config
                .codex_home()
                .join("auth.json")
                .is_file()
                .then(|| record.map_or(SignInMethod::Browser, |r| r.method));
        }
        if provider == ProviderId::Grok {
            if let Some(record) = record.filter(|r| provider.methods().contains(&r.method)) {
                return match record.method {
                    SignInMethod::Browser | SignInMethod::DeviceCode => self
                        .config
                        .grok_home()
                        .join("auth.json")
                        .is_file()
                        .then_some(record.method),
                    SignInMethod::ApiKey => Some(SignInMethod::ApiKey),
                    _ => None,
                };
            }
            if self.config.grok_home().join("auth.json").is_file() {
                return Some(SignInMethod::Browser);
            }
            return self
                .secret_exists(SECRET_GROK_API_KEY)
                .then_some(SignInMethod::ApiKey);
        }
        if let Some(record) = record.filter(|r| provider.methods().contains(&r.method)) {
            return Some(record.method);
        }
        match provider {
            ProviderId::Claude => {
                if self.secret_exists(SECRET_CLAUDE_OAUTH) {
                    Some(SignInMethod::SetupToken)
                } else if self.secret_exists(SECRET_CLAUDE_API_KEY) {
                    Some(SignInMethod::ApiKey)
                } else {
                    None
                }
            }
            _ => provider
                .secret_names()
                .iter()
                .any(|n| self.secret_exists(n))
                .then_some(SignInMethod::ApiKey),
        }
    }

    pub(crate) fn has_signin_record(&self, provider: ProviderId) -> bool {
        self.read_record(provider).is_some()
    }

    fn read_record(&self, provider: ProviderId) -> Option<SignInRecord> {
        let raw = std::fs::read(self.config.metadata_path(provider)).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    fn write_record(&self, provider: ProviderId, record: &SignInRecord) -> std::io::Result<()> {
        let dir = self.config.provider_dir(provider);
        create_private_dir(&dir)?;
        let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
        std::fs::write(self.config.metadata_path(provider), bytes)
    }

    /// Starts an interactive sign-in; steps go to `sink`. Returns the flow ID.
    ///
    /// Starting a flow cancels any other running flow for the same provider.
    pub fn begin_sign_in(
        self: &Arc<Self>,
        provider: ProviderId,
        method: SignInMethod,
        sink: StepSink,
    ) -> Result<String, ProviderError> {
        if !provider.methods().contains(&method) {
            return Err(ProviderError::UnsupportedMethod { provider, method });
        }
        let binary = match provider.cli_binary() {
            Some(name) if drivers::needs_binary(provider, method) => Some(
                crate::config::find_executable(name, &self.config.search_path)
                    .ok_or(ProviderError::NotInstalled(name))?,
            ),
            _ => None,
        };
        self.ensure_dirs()?;

        let flow_id = format!("flow_{}", ulid::Ulid::new().to_string().to_lowercase());
        let (input_tx, input_rx) = mpsc::channel::<Zeroizing<String>>(4);
        let cancel = bs_core::CancellationToken::new();
        {
            let mut flows = self.flows.lock().unwrap_or_else(|p| p.into_inner());
            for handle in flows.values().filter(|h| h.provider == provider) {
                handle.cancel.cancel();
            }
            flows.insert(
                flow_id.clone(),
                FlowHandle {
                    provider,
                    input_tx,
                    cancel: cancel.clone(),
                },
            );
        }

        let this = Arc::clone(self);
        let id = flow_id.clone();
        tokio::spawn(async move {
            let emit = {
                let sink = Arc::clone(&sink);
                let id = id.clone();
                move |step: SignInStep| {
                    sink(SignInEvent {
                        flow_id: id.clone(),
                        provider,
                        step,
                    })
                }
            };
            let ctx = drivers::FlowCtx::new(
                provider,
                Arc::new(emit.clone()),
                input_rx,
                cancel.clone(),
                this.config.flow_timeout,
            );
            let result = drivers::run(&this.config, provider, method, binary, ctx).await;
            let final_step = match result {
                Ok(outcome) => match this
                    .blocking(move |auth| auth.persist(provider, method, outcome))
                    .await
                    .and_then(|r| r)
                {
                    Ok(account) => {
                        this.audit(provider, "provider.sign_in", "succeeded", method, None)
                            .await;
                        SignInStep::Done { account }
                    }
                    Err(err) => {
                        let reason = format!("Could not save the credential: {err}");
                        this.audit(
                            provider,
                            "provider.sign_in",
                            "failed",
                            method,
                            Some(&reason),
                        )
                        .await;
                        SignInStep::Failed { reason }
                    }
                },
                Err(reason) => {
                    this.audit(
                        provider,
                        "provider.sign_in",
                        "failed",
                        method,
                        Some(&reason),
                    )
                    .await;
                    SignInStep::Failed { reason }
                }
            };
            this.flows
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            emit(final_step);
        });
        Ok(flow_id)
    }

    /// Delivers user input (a pasted code, token, or key) to a waiting flow.
    pub async fn submit_input(
        &self,
        flow_id: &str,
        value: Zeroizing<String>,
    ) -> Result<(), ProviderError> {
        let tx = {
            let flows = self.flows.lock().unwrap_or_else(|p| p.into_inner());
            flows
                .get(flow_id)
                .map(|h| h.input_tx.clone())
                .ok_or_else(|| ProviderError::FlowNotFound(flow_id.to_owned()))?
        };
        tx.try_send(value)
            .map_err(|_| ProviderError::NotWaitingForInput)
    }

    /// Cancels a running flow (kills its login process).
    pub fn cancel(&self, flow_id: &str) -> Result<(), ProviderError> {
        let flows = self.flows.lock().unwrap_or_else(|p| p.into_inner());
        let handle = flows
            .get(flow_id)
            .ok_or_else(|| ProviderError::FlowNotFound(flow_id.to_owned()))?;
        handle.cancel.cancel();
        Ok(())
    }

    /// Removes the provider's credential (vault secrets and app-owned credential files).
    pub async fn sign_out(self: &Arc<Self>, provider: ProviderId) -> Result<(), ProviderError> {
        let method = self
            .blocking(move |this| this.sign_out_blocking(provider))
            .await??;
        self.audit_raw(provider, "provider.sign_out", "succeeded", method, None)
            .await;
        Ok(())
    }

    fn sign_out_blocking(
        &self,
        provider: ProviderId,
    ) -> Result<Option<SignInMethod>, ProviderError> {
        for name in provider.secret_names() {
            match self.store.delete_secret(name) {
                Ok(()) | Err(VaultError::SecretNotFound(_)) => {}
                Err(err) => return Err(err.into()),
            }
        }
        match provider {
            ProviderId::Codex => remove_if_exists(&self.config.codex_home().join("auth.json"))?,
            ProviderId::Agy => {
                let home = self.config.agy_home();
                if home.exists() {
                    std::fs::remove_dir_all(&home)?;
                }
                create_private_dir(&home)?;
            }
            ProviderId::Grok => remove_if_exists(&self.config.grok_home().join("auth.json"))?,
            _ => {}
        }
        let method = self.read_record(provider).map(|r| r.method);
        remove_if_exists(&self.config.metadata_path(provider))?;
        Ok(method)
    }

    /// Imports credentials captured by another process (headless `provider login` runs the
    /// flow in the CLI and hands the result to the daemon, which owns the vault).
    pub async fn import_secret(
        self: &Arc<Self>,
        provider: ProviderId,
        method: SignInMethod,
        secret_name: &str,
        value: Zeroizing<String>,
        account: Option<String>,
    ) -> Result<(), ProviderError> {
        let Some(name) = provider
            .secret_names()
            .iter()
            .copied()
            .find(|n| *n == secret_name)
        else {
            return Err(ProviderError::Vault(VaultError::InvalidSecretName(
                secret_name.to_owned(),
            )));
        };
        let outcome = FlowOutcome::Secret {
            secret_name: name,
            value,
            account,
        };
        self.blocking(move |this| this.persist(provider, method, outcome))
            .await??;
        self.audit(provider, "provider.sign_in", "succeeded", method, None)
            .await;
        Ok(())
    }

    /// Records a sign-in whose credential the CLI wrote to the app-owned directory.
    pub async fn record_app_dir_sign_in(
        self: &Arc<Self>,
        provider: ProviderId,
        method: SignInMethod,
        account: Option<String>,
    ) -> Result<(), ProviderError> {
        let outcome = FlowOutcome::AppDirCredential { account };
        self.blocking(move |this| this.persist(provider, method, outcome))
            .await??;
        self.audit(provider, "provider.sign_in", "succeeded", method, None)
            .await;
        Ok(())
    }

    /// Credentials currently held in this manager's store for `provider` (for the headless
    /// hand-off from a CLI-side flow to the daemon).
    pub fn captured_secrets(&self, provider: ProviderId) -> Vec<(String, Zeroizing<String>)> {
        provider
            .secret_names()
            .iter()
            .filter_map(|n| self.store.get_secret(n).ok().map(|v| ((*n).to_owned(), v)))
            .collect()
    }

    fn persist(
        &self,
        provider: ProviderId,
        method: SignInMethod,
        outcome: FlowOutcome,
    ) -> Result<Option<String>, ProviderError> {
        let account = match outcome {
            FlowOutcome::Secret {
                secret_name,
                value,
                account,
            } => {
                self.store.put_secret(secret_name, value)?;
                // One credential per provider: drop the other method's secret.
                for other in provider
                    .secret_names()
                    .iter()
                    .filter(|n| **n != secret_name)
                {
                    match self.store.delete_secret(other) {
                        Ok(()) | Err(VaultError::SecretNotFound(_)) => {}
                        Err(err) => {
                            tracing::warn!(%provider, error = %err, "could not remove the previous credential")
                        }
                    }
                }
                // Grok prefers `auth.json` over `XAI_API_KEY`, so clear any prior OAuth session
                // when switching to an API key.
                if provider == ProviderId::Grok {
                    let _ = remove_if_exists(&self.config.grok_home().join("auth.json"));
                }
                account
            }
            FlowOutcome::AppDirCredential { account } => {
                for other in provider.secret_names() {
                    let _ = self.store.delete_secret(other);
                }
                account
            }
        };
        self.write_record(
            provider,
            &SignInRecord {
                method,
                signed_in_at_ms: now_ms(),
                account: account.clone(),
            },
        )?;
        Ok(account)
    }

    async fn audit(
        &self,
        provider: ProviderId,
        action: &str,
        decision: &str,
        method: SignInMethod,
        reason: Option<&str>,
    ) {
        self.audit_raw(provider, action, decision, Some(method), reason)
            .await;
    }

    async fn audit_raw(
        &self,
        provider: ProviderId,
        action: &str,
        decision: &str,
        method: Option<SignInMethod>,
        reason: Option<&str>,
    ) {
        tracing::info!(%provider, action, decision, method = method.map(SignInMethod::as_str), "provider credential event");
        let Some(db) = &self.db else {
            return;
        };
        let mut details = serde_json::json!({
            "provider": provider.as_str(),
            "method": method.map(SignInMethod::as_str),
        });
        if let Some(reason) = reason {
            details["reason"] = serde_json::Value::String(text::redact(reason, &[]));
        }
        let _ = db
            .audit()
            .insert_audit_log(&NewAuditLog {
                timestamp_ms: now_ms(),
                actor: "user".to_owned(),
                action_kind: action.to_owned(),
                target: format!("provider:{}", provider.as_str()),
                decision: decision.to_owned(),
                details,
            })
            .await;
    }

    /// The credential, config dirs, and environment for a sandboxed CLI turn, or the
    /// user-facing reason the CLI cannot authenticate.
    pub fn cli_credential(&self, kind: CliHarnessKind) -> Result<CliCredential, String> {
        let provider = ProviderId::for_cli(kind);
        let not_signed_in = || {
            format!(
                "Sign in to {} in {SIGN_IN_HINT}. Bot Swarm runs `{}` with its own credential, \
                 not your personal CLI login.",
                provider.display_name(),
                provider.cli_binary().unwrap_or("the CLI"),
            )
        };
        let locked = || {
            format!(
                "The Bot Swarm vault is locked, so the {} credential is unavailable. Unseal the \
                 vault and try again.",
                provider.display_name()
            )
        };
        let read = |name: &str| -> Result<Option<Zeroizing<String>>, String> {
            match self.store.get_secret(name) {
                Ok(v) => Ok(Some(v)),
                Err(VaultError::SecretNotFound(_)) => Ok(None),
                Err(VaultError::VaultLocked) => Err(locked()),
                Err(err) => Err(format!(
                    "Could not read the {} credential: {err}",
                    provider.display_name()
                )),
            }
        };
        self.ensure_dirs()
            .map_err(|e| format!("Could not prepare the provider directories: {e}"))?;

        let mut cred = CliCredential {
            denied: ProviderId::ALL
                .into_iter()
                .filter(|p| *p != provider && p.cli_binary().is_some())
                .map(|p| self.config.provider_dir(p))
                .collect(),
            ..CliCredential::default()
        };
        match kind {
            CliHarnessKind::Claude => {
                let config_dir = self.config.claude_config_dir();
                cred.env_remove = CLAUDE_ENV_CREDENTIALS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                cred.env.insert(
                    "CLAUDE_CONFIG_DIR".to_owned(),
                    config_dir.to_string_lossy().into_owned(),
                );
                cred.writable.push(config_dir);
                if let Some(token) = read(SECRET_CLAUDE_OAUTH)? {
                    cred.env
                        .insert("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), token.to_string());
                    cred.scrub
                        .push((SECRET_CLAUDE_OAUTH.to_owned(), token.to_string()));
                } else if let Some(key) = read(SECRET_CLAUDE_API_KEY)? {
                    cred.env
                        .insert("ANTHROPIC_API_KEY".to_owned(), key.to_string());
                    cred.scrub
                        .push((SECRET_CLAUDE_API_KEY.to_owned(), key.to_string()));
                } else {
                    return Err(not_signed_in());
                }
            }
            CliHarnessKind::Codex => {
                let home = self.config.codex_home();
                if !home.join("auth.json").is_file() {
                    return Err(not_signed_in());
                }
                cred.env_remove = CODEX_ENV_CREDENTIALS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                cred.env
                    .insert("CODEX_HOME".to_owned(), home.to_string_lossy().into_owned());
                cred.writable.push(home);
            }
            CliHarnessKind::Agy => {
                let home = self.config.agy_home();
                cred.env_remove = AGY_ENV_CREDENTIALS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                cred.env
                    .insert("HOME".to_owned(), home.to_string_lossy().into_owned());
                cred.env.insert(
                    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(),
                    "1".to_owned(),
                );
                cred.writable.push(home);
                if let Some(key) = read(SECRET_AGY_API_KEY)? {
                    cred.env
                        .insert("GEMINI_API_KEY".to_owned(), key.to_string());
                    cred.scrub
                        .push((SECRET_AGY_API_KEY.to_owned(), key.to_string()));
                } else if self.read_record(ProviderId::Agy).map(|r| r.method)
                    != Some(SignInMethod::GoogleOauth)
                {
                    return Err(not_signed_in());
                }
            }
            CliHarnessKind::Grok => {
                let home = self.config.grok_home();
                cred.env_remove = GROK_ENV_CREDENTIALS
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                cred.env
                    .insert("GROK_HOME".to_owned(), home.to_string_lossy().into_owned());
                cred.writable.push(home.clone());
                if let Some(key) = read(SECRET_GROK_API_KEY)? {
                    cred.env.insert("XAI_API_KEY".to_owned(), key.to_string());
                    cred.scrub
                        .push((SECRET_GROK_API_KEY.to_owned(), key.to_string()));
                } else if !home.join("auth.json").is_file() {
                    return Err(not_signed_in());
                }
            }
        }
        Ok(cred)
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// `<binary> --version`, first line, bounded by a 5 s timeout.
async fn cli_version(binary: &Path) -> Option<String> {
    let (status, out) = process::run_quick(
        binary,
        &["--version"],
        &HashMap::new(),
        Duration::from_secs(5),
    )
    .await?;
    if !status.success() {
        return None;
    }
    text::strip_ansi(&out)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(80).collect())
}

#[cfg(test)]
mod tests;
