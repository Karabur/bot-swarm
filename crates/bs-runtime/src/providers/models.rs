//! Dynamic model discovery and on-disk caching for CLI and API providers.
//!
//! Queries installed agent CLIs (`claude`, `codex`, `agy`) and signed-in provider APIs using
//! Bot Swarm's own credentials and app-owned directories (never the user's personal CLI config
//! or Keychain logins). Results are cached in `<home>/models-cache.json` so startup is
//! immediate and offline runs still see the last known models, while a background refresh on
//! startup and the Settings "Refresh models" button keep the catalog current.

use super::text;
use super::{
    ProviderAuth, ProviderId, AGY_ENV_CREDENTIALS, CLAUDE_ENV_CREDENTIALS, CODEX_ENV_CREDENTIALS,
    GROK_ENV_CREDENTIALS, SECRET_AGY_API_KEY, SECRET_CLAUDE_API_KEY, SECRET_CLAUDE_OAUTH,
    SECRET_GROK_API_KEY,
};
use bs_harnesses::{
    builtin_cli_models, set_live_cli_models, validate_model_id, CliHarnessKind, CliModelEntry,
    LOW_TO_MAX,
};
use bs_proto::ReasoningEffort;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// Maximum time to wait for one CLI probe.
const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum time to wait for one API `/models` HTTP request.
const API_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum stdout captured from a CLI probe (`codex debug models` is ~1–2 MiB).
const MAX_CLI_STDOUT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum stderr captured from a CLI probe.
const MAX_CLI_STDERR_BYTES: usize = 64 * 1024;

const CLI_KINDS: [CliHarnessKind; 4] = [
    CliHarnessKind::Claude,
    CliHarnessKind::Codex,
    CliHarnessKind::Agy,
    CliHarnessKind::Grok,
];

const API_PROVIDERS: [&str; 4] = ["anthropic", "openai", "gemini", "xai"];

/// Where a provider's currently loaded model list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// Loaded from the installed CLI or provider API during this run.
    Live,
    /// Loaded from `<home>/models-cache.json` written by an earlier refresh.
    Cache,
    /// Built-in snapshot used when no live or cached list is available yet.
    Builtin,
}

/// Model catalog status for one provider (shown in Settings and persisted on disk).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModelsStatus {
    /// `claude`, `codex`, `agy`, `api:anthropic`, `api:openai`, `api:gemini`.
    pub provider: String,
    pub label: String,
    pub models: Vec<CliModelEntry>,
    pub source: ModelSource,
    #[serde(default)]
    pub refreshed_at_ms: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Snapshot of the entire model catalog across all providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalogStatus {
    pub providers: Vec<ProviderModelsStatus>,
    pub refreshed_at_ms: Option<i64>,
    pub refreshing: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedCatalog {
    #[serde(default)]
    refreshed_at_ms: Option<i64>,
    #[serde(default)]
    providers: HashMap<String, PersistedProviderEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedProviderEntry {
    models: Vec<CliModelEntry>,
    #[serde(default)]
    refreshed_at_ms: Option<i64>,
}

#[derive(Debug, Default)]
struct CatalogInner {
    cli: HashMap<CliHarnessKind, ProviderModelsStatus>,
    api: HashMap<String, ProviderModelsStatus>,
    refreshed_at_ms: Option<i64>,
}

/// Live, cached model catalog shared across the desktop host and CLI runners.
pub struct ModelCatalog {
    cache_path: PathBuf,
    inner: RwLock<CatalogInner>,
    refresh_lock: tokio::sync::Mutex<()>,
    refreshing: AtomicBool,
}

impl std::fmt::Debug for ModelCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelCatalog")
            .field("cache_path", &self.cache_path)
            .field("refreshing", &self.refreshing.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

fn cli_key(kind: CliHarnessKind) -> &'static str {
    match kind {
        CliHarnessKind::Claude => "claude",
        CliHarnessKind::Codex => "codex",
        CliHarnessKind::Agy => "agy",
        CliHarnessKind::Grok => "grok",
    }
}

fn cli_label(kind: CliHarnessKind) -> &'static str {
    match kind {
        CliHarnessKind::Claude => "Claude Code (claude)",
        CliHarnessKind::Codex => "OpenAI Codex (codex)",
        CliHarnessKind::Agy => "Google Antigravity (agy)",
        CliHarnessKind::Grok => "Grok Build (grok)",
    }
}

fn api_label(provider: &str) -> String {
    match provider {
        "anthropic" => "Anthropic API".to_owned(),
        "openai" => "OpenAI API".to_owned(),
        "gemini" => "Gemini API".to_owned(),
        "xai" => "xAI API (Grok)".to_owned(),
        other => format!("{other} API"),
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn sanitize_entries(entries: Vec<CliModelEntry>) -> Vec<CliModelEntry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for mut entry in entries {
        let Ok(id) = validate_model_id(&entry.id) else {
            continue;
        };
        let id = id.to_owned();
        if !seen.insert(id.clone()) {
            continue;
        }
        entry.id = id;
        if entry.label.trim().is_empty() {
            entry.label = ensure_claude_label(&entry.id, None);
        } else {
            let trimmed = entry.label.trim().to_owned();
            entry.label = if entry.id.to_ascii_lowercase().starts_with("claude-") {
                ensure_claude_label(&entry.id, Some(&trimmed))
            } else {
                trimmed
            };
        }
        entry.efforts.sort();
        entry.efforts.dedup();
        if let Some(default) = entry.effort_in_id {
            if !entry.efforts.contains(&default) {
                entry.effort_in_id = entry
                    .efforts
                    .contains(&ReasoningEffort::Medium)
                    .then_some(ReasoningEffort::Medium)
                    .or_else(|| entry.efforts.first().copied());
            }
        }
        out.push(entry);
    }
    out
}

impl ModelCatalog {
    /// Loads cached models from `cache_path` (if present) and fills any missing CLI providers
    /// with the built-in fallback snapshot.
    pub fn load(cache_path: PathBuf) -> Self {
        let persisted = std::fs::read(&cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PersistedCatalog>(&bytes).ok());

        let mut inner = CatalogInner::default();
        if let Some(ref persisted) = persisted {
            inner.refreshed_at_ms = persisted.refreshed_at_ms;
        }

        for kind in CLI_KINDS {
            let key = cli_key(kind);
            let cached = persisted
                .as_ref()
                .and_then(|p| p.providers.get(key))
                .map(|entry| {
                    (
                        sanitize_entries(entry.models.clone()),
                        entry.refreshed_at_ms,
                    )
                })
                .filter(|(models, _)| !models.is_empty());

            let status = match cached {
                Some((models, refreshed_at_ms)) => ProviderModelsStatus {
                    provider: key.to_owned(),
                    label: cli_label(kind).to_owned(),
                    models,
                    source: ModelSource::Cache,
                    refreshed_at_ms,
                    error: None,
                },
                None => ProviderModelsStatus {
                    provider: key.to_owned(),
                    label: cli_label(kind).to_owned(),
                    models: builtin_cli_models(kind),
                    source: ModelSource::Builtin,
                    refreshed_at_ms: None,
                    error: None,
                },
            };
            inner.cli.insert(kind, status);
        }

        if let Some(persisted) = persisted {
            for api_name in API_PROVIDERS {
                let key = format!("api:{api_name}");
                if let Some(entry) = persisted.providers.get(&key) {
                    let models = sanitize_entries(entry.models.clone());
                    if !models.is_empty() {
                        inner.api.insert(
                            api_name.to_owned(),
                            ProviderModelsStatus {
                                provider: key,
                                label: api_label(api_name),
                                models,
                                source: ModelSource::Cache,
                                refreshed_at_ms: entry.refreshed_at_ms,
                                error: None,
                            },
                        );
                    }
                }
            }
        }

        Self {
            cache_path,
            inner: RwLock::new(inner),
            refresh_lock: tokio::sync::Mutex::new(()),
            refreshing: AtomicBool::new(false),
        }
    }

    /// Returns the active model list for a CLI provider.
    pub fn models_for_cli(&self, kind: CliHarnessKind) -> Vec<CliModelEntry> {
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        guard
            .cli
            .get(&kind)
            .map(|entry| entry.models.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| builtin_cli_models(kind))
    }

    /// Returns discovered models for an API provider (`"anthropic"`, `"openai"`, `"gemini"`),
    /// or empty if none were loaded.
    pub fn models_for_api(&self, provider: &str) -> Vec<CliModelEntry> {
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        guard
            .api
            .get(provider)
            .map(|entry| entry.models.clone())
            .unwrap_or_default()
    }

    /// Replaces the in-memory list for a CLI provider (useful for tests or manual overrides).
    pub fn set_cli_models(
        &self,
        kind: CliHarnessKind,
        models: Vec<CliModelEntry>,
        source: ModelSource,
        error: Option<String>,
    ) {
        let sanitized = sanitize_entries(models);
        if sanitized.is_empty() {
            return;
        }
        let now = now_ms();
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        guard.cli.insert(
            kind,
            ProviderModelsStatus {
                provider: cli_key(kind).to_owned(),
                label: cli_label(kind).to_owned(),
                models: sanitized,
                source,
                refreshed_at_ms: Some(now),
                error,
            },
        );
        guard.refreshed_at_ms = Some(now);
    }

    /// Pushes all non-builtin CLI model lists into `bs-harnesses` so CLI turns resolve defaults
    /// and reasoning levels against the live catalog.
    pub fn sync_to_harnesses(&self) {
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        for kind in CLI_KINDS {
            if let Some(entry) = guard.cli.get(&kind) {
                if entry.source != ModelSource::Builtin && !entry.models.is_empty() {
                    set_live_cli_models(kind, entry.models.clone());
                }
            }
        }
    }

    /// Snapshot of every provider's model status.
    pub fn status(&self) -> ModelCatalogStatus {
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let mut providers = Vec::with_capacity(CLI_KINDS.len() + guard.api.len());
        for kind in CLI_KINDS {
            if let Some(entry) = guard.cli.get(&kind) {
                providers.push(entry.clone());
            }
        }
        for api_name in API_PROVIDERS {
            if let Some(entry) = guard.api.get(api_name) {
                providers.push(entry.clone());
            }
        }
        ModelCatalogStatus {
            providers,
            refreshed_at_ms: guard.refreshed_at_ms,
            refreshing: self.refreshing.load(Ordering::SeqCst),
        }
    }

    /// Reloads available models from all installed agent CLIs and signed-in API providers,
    /// persists the cache to disk, and optionally syncs into `bs-harnesses`.
    pub async fn refresh_all(
        &self,
        providers: &Arc<ProviderAuth>,
        sync_global: bool,
    ) -> ModelCatalogStatus {
        let _guard = self.refresh_lock.lock().await;
        self.refreshing.store(true, Ordering::SeqCst);

        let (
            claude_res,
            codex_res,
            agy_res,
            grok_res,
            anthropic_api,
            openai_api,
            gemini_api,
            xai_api,
        ) = tokio::join!(
            discover_claude_models(providers),
            discover_codex_models(providers),
            discover_agy_models(providers),
            discover_grok_models(providers),
            discover_anthropic_api_models(providers),
            discover_openai_api_models(providers),
            discover_gemini_api_models(providers),
            discover_xai_api_models(providers),
        );

        let refreshed_at = now_ms();
        let persisted = {
            let mut inner = self.inner.write().unwrap_or_else(|p| p.into_inner());
            apply_cli_probe(&mut inner, CliHarnessKind::Claude, claude_res, refreshed_at);
            apply_cli_probe(&mut inner, CliHarnessKind::Codex, codex_res, refreshed_at);
            apply_cli_probe(&mut inner, CliHarnessKind::Agy, agy_res, refreshed_at);
            apply_cli_probe(&mut inner, CliHarnessKind::Grok, grok_res, refreshed_at);
            apply_api_probe(&mut inner, "anthropic", anthropic_api, refreshed_at);
            apply_api_probe(&mut inner, "openai", openai_api, refreshed_at);
            apply_api_probe(&mut inner, "gemini", gemini_api, refreshed_at);
            apply_api_probe(&mut inner, "xai", xai_api, refreshed_at);
            inner.refreshed_at_ms = Some(refreshed_at);
            build_persisted(&inner)
        };

        if sync_global {
            self.sync_to_harnesses();
        }
        if let Err(err) = write_cache(&self.cache_path, &persisted) {
            tracing::warn!(
                path = %self.cache_path.display(),
                error = %err,
                "could not save models cache"
            );
        }

        self.refreshing.store(false, Ordering::SeqCst);
        self.status()
    }
}

enum ProbeOutcome {
    /// Provider is not installed (CLI) or not configured (API).
    Skipped,
    /// Successfully discovered a fresh non-empty list of models.
    Models(Vec<CliModelEntry>),
    /// Probing failed or needed sign-in; keep previous models and record this note.
    Note(String),
}

fn apply_cli_probe(
    inner: &mut CatalogInner,
    kind: CliHarnessKind,
    outcome: ProbeOutcome,
    refreshed_at_ms: i64,
) {
    let entry = inner
        .cli
        .entry(kind)
        .or_insert_with(|| ProviderModelsStatus {
            provider: cli_key(kind).to_owned(),
            label: cli_label(kind).to_owned(),
            models: builtin_cli_models(kind),
            source: ModelSource::Builtin,
            refreshed_at_ms: None,
            error: None,
        });
    match outcome {
        ProbeOutcome::Skipped => {
            entry.error = None;
        }
        ProbeOutcome::Models(models) => {
            let sanitized = sanitize_entries(models);
            if !sanitized.is_empty() {
                entry.models = sanitized;
                entry.source = ModelSource::Live;
                entry.refreshed_at_ms = Some(refreshed_at_ms);
                entry.error = None;
            }
        }
        ProbeOutcome::Note(message) => {
            entry.error = Some(message);
        }
    }
}

fn apply_api_probe(
    inner: &mut CatalogInner,
    api_name: &str,
    outcome: ProbeOutcome,
    refreshed_at_ms: i64,
) {
    match outcome {
        ProbeOutcome::Skipped => {}
        ProbeOutcome::Models(models) => {
            let sanitized = sanitize_entries(models);
            if !sanitized.is_empty() {
                inner.api.insert(
                    api_name.to_owned(),
                    ProviderModelsStatus {
                        provider: format!("api:{api_name}"),
                        label: api_label(api_name),
                        models: sanitized,
                        source: ModelSource::Live,
                        refreshed_at_ms: Some(refreshed_at_ms),
                        error: None,
                    },
                );
            }
        }
        ProbeOutcome::Note(message) => {
            if let Some(existing) = inner.api.get_mut(api_name) {
                existing.error = Some(message);
            }
        }
    }
}

fn build_persisted(inner: &CatalogInner) -> PersistedCatalog {
    let mut providers = HashMap::new();
    for kind in CLI_KINDS {
        if let Some(entry) = inner.cli.get(&kind) {
            if entry.source != ModelSource::Builtin && !entry.models.is_empty() {
                providers.insert(
                    cli_key(kind).to_owned(),
                    PersistedProviderEntry {
                        models: entry.models.clone(),
                        refreshed_at_ms: entry.refreshed_at_ms,
                    },
                );
            }
        }
    }
    for (name, entry) in &inner.api {
        if !entry.models.is_empty() {
            providers.insert(
                format!("api:{name}"),
                PersistedProviderEntry {
                    models: entry.models.clone(),
                    refreshed_at_ms: entry.refreshed_at_ms,
                },
            );
        }
    }
    PersistedCatalog {
        refreshed_at_ms: inner.refreshed_at_ms,
        providers,
    }
}

fn write_cache(path: &Path, catalog: &PersistedCatalog) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(catalog).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("json.tmp.{}", ulid::Ulid::new()));
    std::fs::write(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

// ============================================================================
// CLI & API probes
// ============================================================================

async fn discover_claude_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let Some(binary) = crate::config::find_executable("claude", &providers.config().search_path)
    else {
        return ProbeOutcome::Skipped;
    };
    let _ = providers.ensure_dirs();

    // Only read Keychain/vault secrets if the user signed in to Claude in Bot Swarm.
    let (env, api_auth) = claude_probe_env(providers).await;
    let (cli_res, api_res) = tokio::join!(
        probe_claude_cli(&binary, providers.config().claude_login_home(), env),
        async {
            match api_auth {
                Some(auth) => fetch_anthropic_models(&auth).await.ok(),
                None => None,
            }
        }
    );

    let api_models = api_res.unwrap_or_default();
    match cli_res {
        Ok(cli_models) => {
            let merged = merge_claude_cli_and_api_models(cli_models, &api_models);
            if merged.is_empty() {
                ProbeOutcome::Note("Claude CLI returned no models.".to_owned())
            } else {
                ProbeOutcome::Models(merged)
            }
        }
        Err(err) => {
            if !api_models.is_empty() {
                let fallback = merge_claude_cli_and_api_models(Vec::new(), &api_models);
                if !fallback.is_empty() {
                    return ProbeOutcome::Models(fallback);
                }
            }
            tracing::debug!(error = %err, "claude model probe failed");
            ProbeOutcome::Note(err)
        }
    }
}

#[derive(Clone)]
enum AnthropicAuth {
    ApiKey(String),
    OAuthToken(String),
}

async fn claude_probe_env(
    providers: &Arc<ProviderAuth>,
) -> (HashMap<String, String>, Option<AnthropicAuth>) {
    let mut env = HashMap::new();
    env.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        providers
            .config()
            .claude_config_dir()
            .to_string_lossy()
            .into_owned(),
    );
    env.insert(
        "HOME".to_owned(),
        providers
            .config()
            .claude_login_home()
            .to_string_lossy()
            .into_owned(),
    );
    env.insert("NO_COLOR".to_owned(), "1".to_owned());

    let p = Arc::clone(providers);
    let auth = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Claude) {
            return None;
        }
        if let Ok(token) = p.store().get_secret(SECRET_CLAUDE_OAUTH) {
            return Some(AnthropicAuth::OAuthToken(token.to_string()));
        }
        if let Ok(key) = p.store().get_secret(SECRET_CLAUDE_API_KEY) {
            return Some(AnthropicAuth::ApiKey(key.to_string()));
        }
        None
    })
    .await
    .ok()
    .flatten();

    match &auth {
        Some(AnthropicAuth::OAuthToken(tok)) => {
            env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), tok.clone());
        }
        Some(AnthropicAuth::ApiKey(key)) => {
            env.insert("ANTHROPIC_API_KEY".to_owned(), key.clone());
        }
        None => {}
    }
    (env, auth)
}

async fn probe_claude_cli(
    binary: &Path,
    cwd: PathBuf,
    env: HashMap<String, String>,
) -> Result<Vec<CliModelEntry>, String> {
    let mut cmd = Command::new(binary);
    cmd.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
        "--tools",
        "",
        "--strict-mcp-config",
        "--setting-sources",
        "",
    ])
    .current_dir(if cwd.is_dir() {
        cwd
    } else {
        std::env::temp_dir()
    })
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    for key in CLAUDE_ENV_CREDENTIALS {
        cmd.env_remove(key);
    }
    cmd.envs(&env);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not run `claude`: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let req = r#"{"type":"control_request","request_id":"bs-models","request":{"subtype":"initialize"}}"#;
        let _ = stdin.write_all(req.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        let _ = stdin.flush().await;
        drop(stdin);
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Could not read `claude` output.".to_owned())?;
    let stderr_handle = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(read_limited(stderr, MAX_CLI_STDERR_BYTES)));

    let read_fut = async {
        let mut lines = BufReader::new(stdout).lines();
        for _ in 0..256 {
            let Ok(Some(line)) = lines.next_line().await else {
                break;
            };
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if val.get("type").and_then(Value::as_str) == Some("control_response") {
                return Some(val);
            }
        }
        None
    };

    let response = tokio::time::timeout(CLI_PROBE_TIMEOUT, read_fut).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    let stderr_bytes = match stderr_handle {
        Some(handle) => handle.await.unwrap_or_default(),
        None => Vec::new(),
    };

    match response {
        Ok(Some(val)) => parse_claude_initialize_response(&val),
        Ok(None) => {
            let err_tail = text::tail_lines(
                &text::strip_ansi(&String::from_utf8_lossy(&stderr_bytes)),
                2,
                &[],
            );
            if err_tail.is_empty() {
                Err("`claude` exited without returning a model list.".to_owned())
            } else {
                Err(format!("`claude` did not return models: {err_tail}"))
            }
        }
        Err(_) => Err("Timed out waiting for `claude` to list models.".to_owned()),
    }
}

async fn discover_codex_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let Some(binary) = crate::config::find_executable("codex", &providers.config().search_path)
    else {
        return ProbeOutcome::Skipped;
    };
    let _ = providers.ensure_dirs();

    let mut env = HashMap::new();
    env.insert(
        "CODEX_HOME".to_owned(),
        providers
            .config()
            .codex_home()
            .to_string_lossy()
            .into_owned(),
    );
    env.insert("NO_COLOR".to_owned(), "1".to_owned());

    match run_cli_capture(
        &binary,
        &["debug", "models"],
        providers.config().codex_home(),
        &env,
        CODEX_ENV_CREDENTIALS,
        MAX_CLI_STDOUT_BYTES,
    )
    .await
    {
        Ok((success, stdout, stderr)) => {
            if !success {
                let tail = text::tail_lines(&text::strip_ansi(&stderr), 2, &[]);
                let msg = if tail.is_empty() {
                    "`codex debug models` failed.".to_owned()
                } else {
                    format!("`codex debug models` failed: {tail}")
                };
                return ProbeOutcome::Note(msg);
            }
            match parse_codex_models_json(&stdout) {
                Ok(models) if !models.is_empty() => ProbeOutcome::Models(models),
                Ok(_) => ProbeOutcome::Note("`codex debug models` returned no models.".to_owned()),
                Err(err) => ProbeOutcome::Note(err),
            }
        }
        Err(err) => ProbeOutcome::Note(err),
    }
}

async fn discover_agy_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let Some(binary) = crate::config::find_executable("agy", &providers.config().search_path)
    else {
        return ProbeOutcome::Skipped;
    };
    let _ = providers.ensure_dirs();

    let mut env = HashMap::new();
    env.insert(
        "HOME".to_owned(),
        providers.config().agy_home().to_string_lossy().into_owned(),
    );
    env.insert(
        "AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(),
        "1".to_owned(),
    );
    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned());
    env.insert("NO_COLOR".to_owned(), "1".to_owned());

    let p = Arc::clone(providers);
    let api_key = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Agy) {
            return None;
        }
        p.store()
            .get_secret(SECRET_AGY_API_KEY)
            .ok()
            .map(|v| v.to_string())
    })
    .await
    .ok()
    .flatten();
    if let Some(key) = api_key {
        env.insert("GEMINI_API_KEY".to_owned(), key);
    }

    match run_cli_capture(
        &binary,
        &["models"],
        providers.config().agy_home(),
        &env,
        AGY_ENV_CREDENTIALS,
        1024 * 1024,
    )
    .await
    {
        Ok((success, stdout, stderr)) => {
            let combined = format!("{stdout}\n{stderr}");
            if !success {
                if combined.to_ascii_lowercase().contains("sign in") {
                    return ProbeOutcome::Note("Sign in to load live models.".to_owned());
                }
                let tail = text::tail_lines(&text::strip_ansi(&stderr), 2, &[]);
                let msg = if tail.is_empty() {
                    "`agy models` failed.".to_owned()
                } else {
                    format!("`agy models` failed: {tail}")
                };
                return ProbeOutcome::Note(msg);
            }
            let models = parse_agy_models_output(&stdout);
            if models.is_empty() {
                if combined.to_ascii_lowercase().contains("sign in") {
                    ProbeOutcome::Note("Sign in to load live models.".to_owned())
                } else {
                    ProbeOutcome::Note("`agy models` returned no models.".to_owned())
                }
            } else {
                ProbeOutcome::Models(models)
            }
        }
        Err(err) => ProbeOutcome::Note(err),
    }
}

async fn discover_grok_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let Some(binary) = crate::config::find_executable("grok", &providers.config().search_path)
    else {
        return ProbeOutcome::Skipped;
    };
    let _ = providers.ensure_dirs();

    let mut env = HashMap::new();
    env.insert(
        "GROK_HOME".to_owned(),
        providers
            .config()
            .grok_home()
            .to_string_lossy()
            .into_owned(),
    );
    env.insert("NO_COLOR".to_owned(), "1".to_owned());

    let p = Arc::clone(providers);
    let api_key = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Grok) {
            return None;
        }
        p.store()
            .get_secret(SECRET_GROK_API_KEY)
            .ok()
            .map(|v| v.to_string())
    })
    .await
    .ok()
    .flatten();
    if let Some(key) = api_key {
        env.insert("XAI_API_KEY".to_owned(), key);
    }

    match run_cli_capture(
        &binary,
        &["models"],
        providers.config().grok_home(),
        &env,
        GROK_ENV_CREDENTIALS,
        1024 * 1024,
    )
    .await
    {
        Ok((success, stdout, stderr)) => {
            if !success {
                let tail = text::tail_lines(&text::strip_ansi(&stderr), 2, &[]);
                let msg = if tail.is_empty() {
                    "`grok models` failed.".to_owned()
                } else {
                    format!("`grok models` failed: {tail}")
                };
                return ProbeOutcome::Note(msg);
            }
            let models = parse_grok_models_output(&stdout);
            if models.is_empty() {
                ProbeOutcome::Note("`grok models` returned no models.".to_owned())
            } else {
                ProbeOutcome::Models(models)
            }
        }
        Err(err) => ProbeOutcome::Note(err),
    }
}

async fn discover_xai_api_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let p = Arc::clone(providers);
    let key = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Xai) {
            return None;
        }
        p.store().get_secret("xai").ok().map(|v| v.to_string())
    })
    .await
    .ok()
    .flatten();
    let Some(key) = key else {
        return ProbeOutcome::Skipped;
    };
    let client = match reqwest::Client::builder()
        .timeout(API_PROBE_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(err) => return ProbeOutcome::Note(format!("HTTP client error: {err}")),
    };
    let resp = match client
        .get("https://api.x.ai/v1/models")
        .bearer_auth(&key)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => return ProbeOutcome::Note(format!("Could not reach xAI API: {err}")),
    };
    if !resp.status().is_success() {
        return ProbeOutcome::Note(format!("xAI API returned HTTP {}", resp.status()));
    }
    let body = match resp.text().await {
        Ok(t) => t,
        Err(err) => return ProbeOutcome::Note(format!("Could not read xAI response: {err}")),
    };
    let models = parse_xai_api_models_json(&body);
    if models.is_empty() {
        ProbeOutcome::Skipped
    } else {
        ProbeOutcome::Models(models)
    }
}

async fn discover_anthropic_api_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let p = Arc::clone(providers);
    let key = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Anthropic) {
            return None;
        }
        p.store()
            .get_secret("anthropic")
            .ok()
            .map(|v| v.to_string())
    })
    .await
    .ok()
    .flatten();
    let Some(key) = key else {
        return ProbeOutcome::Skipped;
    };
    match fetch_anthropic_models(&AnthropicAuth::ApiKey(key)).await {
        Ok(models) if !models.is_empty() => ProbeOutcome::Models(
            models
                .into_iter()
                .map(|m| CliModelEntry {
                    id: m.id,
                    label: m.label,
                    efforts: Vec::new(),
                    effort_in_id: None,
                })
                .collect(),
        ),
        Ok(_) => ProbeOutcome::Skipped,
        Err(err) => ProbeOutcome::Note(err),
    }
}

async fn discover_openai_api_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let p = Arc::clone(providers);
    let key = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Openai) {
            return None;
        }
        p.store().get_secret("openai").ok().map(|v| v.to_string())
    })
    .await
    .ok()
    .flatten();
    let Some(key) = key else {
        return ProbeOutcome::Skipped;
    };
    let client = match reqwest::Client::builder()
        .timeout(API_PROBE_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(err) => return ProbeOutcome::Note(format!("HTTP client error: {err}")),
    };
    let resp = match client
        .get("https://api.openai.com/v1/models")
        .bearer_auth(&key)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => return ProbeOutcome::Note(format!("Could not reach OpenAI API: {err}")),
    };
    if !resp.status().is_success() {
        return ProbeOutcome::Note(format!("OpenAI API returned HTTP {}", resp.status()));
    }
    let body = match resp.text().await {
        Ok(t) => t,
        Err(err) => return ProbeOutcome::Note(format!("Could not read OpenAI response: {err}")),
    };
    let models = parse_openai_api_models_json(&body);
    if models.is_empty() {
        ProbeOutcome::Skipped
    } else {
        ProbeOutcome::Models(models)
    }
}

async fn discover_gemini_api_models(providers: &Arc<ProviderAuth>) -> ProbeOutcome {
    let p = Arc::clone(providers);
    let key = tokio::task::spawn_blocking(move || {
        if !p.has_signin_record(ProviderId::Gemini) {
            return None;
        }
        p.store().get_secret("gemini").ok().map(|v| v.to_string())
    })
    .await
    .ok()
    .flatten();
    let Some(key) = key else {
        return ProbeOutcome::Skipped;
    };
    let client = match reqwest::Client::builder()
        .timeout(API_PROBE_TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(err) => return ProbeOutcome::Note(format!("HTTP client error: {err}")),
    };
    let resp = match client
        .get("https://generativelanguage.googleapis.com/v1beta/models")
        .header("x-goog-api-key", &key)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => return ProbeOutcome::Note(format!("Could not reach Gemini API: {err}")),
    };
    if !resp.status().is_success() {
        return ProbeOutcome::Note(format!("Gemini API returned HTTP {}", resp.status()));
    }
    let body = match resp.text().await {
        Ok(t) => t,
        Err(err) => return ProbeOutcome::Note(format!("Could not read Gemini response: {err}")),
    };
    let models = parse_gemini_api_models_json(&body);
    if models.is_empty() {
        ProbeOutcome::Skipped
    } else {
        ProbeOutcome::Models(models)
    }
}

async fn fetch_anthropic_models(auth: &AnthropicAuth) -> Result<Vec<AnthropicApiModel>, String> {
    let client = reqwest::Client::builder()
        .timeout(API_PROBE_TIMEOUT)
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let mut req = client
        .get("https://api.anthropic.com/v1/models?limit=100")
        .header("anthropic-version", "2023-06-01");
    match auth {
        AnthropicAuth::ApiKey(key) => {
            req = req.header("x-api-key", key);
        }
        AnthropicAuth::OAuthToken(tok) => {
            req = req
                .bearer_auth(tok)
                .header("anthropic-beta", "oauth-2025-04-20");
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("Could not reach Anthropic API: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Anthropic API returned HTTP {}", resp.status()));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Could not read Anthropic response: {e}"))?;
    Ok(parse_anthropic_api_models_json(&body))
}

async fn run_cli_capture(
    binary: &Path,
    args: &[&str],
    cwd: PathBuf,
    env: &HashMap<String, String>,
    env_remove: &[&str],
    max_stdout: usize,
) -> Result<(bool, String, String), String> {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .current_dir(if cwd.is_dir() {
            cwd
        } else {
            std::env::temp_dir()
        })
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in env_remove {
        cmd.env_remove(key);
    }
    cmd.envs(env);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not run `{}`: {e}", binary.display()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let out_task = tokio::spawn(async move {
        match stdout {
            Some(r) => read_limited(r, max_stdout).await,
            None => Vec::new(),
        }
    });
    let err_task = tokio::spawn(async move {
        match stderr {
            Some(r) => read_limited(r, MAX_CLI_STDERR_BYTES).await,
            None => Vec::new(),
        }
    });

    let waited = tokio::time::timeout(CLI_PROBE_TIMEOUT, child.wait()).await;
    match waited {
        Ok(Ok(status)) => {
            let out_bytes = out_task.await.unwrap_or_default();
            let err_bytes = err_task.await.unwrap_or_default();
            Ok((
                status.success(),
                String::from_utf8_lossy(&out_bytes).into_owned(),
                String::from_utf8_lossy(&err_bytes).into_owned(),
            ))
        }
        Ok(Err(err)) => Err(format!("Failed waiting for `{}`: {err}", binary.display())),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!("Timed out running `{}`.", binary.display()))
        }
    }
}

async fn read_limited<R: AsyncRead + Unpin>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < limit {
                    let take = (limit - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    out
}

// ============================================================================
// Pure parsers (unit-tested with realistic CLI/API outputs)
// ============================================================================

fn parse_effort(raw: &str) -> Option<ReasoningEffort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low" => Some(ReasoningEffort::Low),
        "medium" | "med" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" | "extra_high" | "extra-high" => Some(ReasoningEffort::Xhigh),
        "max" => Some(ReasoningEffort::Max),
        _ => None,
    }
}

fn format_claude_family_label(family: &str, major: u32, minor: Option<u32>) -> String {
    let mut chars = family.chars();
    let title_family = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => family.to_owned(),
    };
    match minor {
        Some(min) => format!("Claude {title_family} {major}.{min}"),
        None => format!("Claude {title_family} {major}"),
    }
}

fn ensure_claude_label(id: &str, display_name: Option<&str>) -> String {
    let is_claude_id = id.to_ascii_lowercase().starts_with("claude-");
    let raw = display_name.map(str::trim).filter(|s| !s.is_empty());
    if is_claude_id {
        // When `claude` CLI runs with a fresh config dir it reports bare family names like
        // "Opus" or "Sonnet" without a version number. Always include the version from `id`.
        let has_version = raw.is_some_and(|name| name.chars().any(|c| c.is_ascii_digit()));
        if !has_version {
            if let Some((family, (major, minor), _)) = parse_claude_version(id) {
                return format_claude_family_label(&family, major, minor);
            }
        }
    }
    match raw {
        Some(name) if name.to_ascii_lowercase().starts_with("claude") => name.to_owned(),
        Some(name) if is_claude_id => format!("Claude {name}"),
        Some(name) => name.to_owned(),
        None => humanize_model_id(id),
    }
}

fn humanize_model_id(id: &str) -> String {
    id.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses the `control_response` JSON from `claude --input-format stream-json` `initialize`.
pub fn parse_claude_initialize_response(val: &Value) -> Result<Vec<CliModelEntry>, String> {
    let resp = val
        .get("response")
        .ok_or_else(|| "Missing `response` in claude initialize reply.".to_owned())?;
    if resp.get("subtype").and_then(Value::as_str) != Some("success") {
        let msg = resp
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("initialize failed");
        return Err(format!("`claude` initialize failed: {msg}"));
    }
    let models = resp
        .get("response")
        .and_then(|r| r.get("models"))
        .and_then(Value::as_array)
        .ok_or_else(|| "`claude` initialize reply had no `models` list.".to_owned())?;

    let has_primary = models
        .iter()
        .any(|m| !m.get("overflow").and_then(Value::as_bool).unwrap_or(false));

    let mut default_resolved: Option<String> = None;
    let mut default_entry: Option<CliModelEntry> = None;
    let mut entries = Vec::new();

    for item in models {
        let overflow = item
            .get("overflow")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if has_primary && overflow {
            continue;
        }
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let resolved = item
            .get("resolvedModel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let id = match resolved {
            Some(r) => r,
            None if value != "default" && !value.is_empty() => value,
            None => continue,
        };
        let Ok(id) = validate_model_id(id) else {
            continue;
        };

        let mut efforts: Vec<ReasoningEffort> = item
            .get("supportedEffortLevels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter_map(parse_effort)
                    .collect()
            })
            .unwrap_or_default();
        if efforts.is_empty()
            && item
                .get("supportsEffort")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            efforts = LOW_TO_MAX.to_vec();
        }
        efforts.sort();
        efforts.dedup();

        if value == "default" {
            default_resolved = Some(id.to_owned());
            let desc_label = item
                .get("description")
                .and_then(Value::as_str)
                .and_then(|d| d.split('·').next())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            default_entry = Some(CliModelEntry {
                id: id.to_owned(),
                label: ensure_claude_label(id, desc_label),
                efforts,
                effort_in_id: None,
            });
            continue;
        }

        let display_name = item.get("displayName").and_then(Value::as_str);
        entries.push(CliModelEntry {
            id: id.to_owned(),
            label: ensure_claude_label(id, display_name),
            efforts,
            effort_in_id: None,
        });
    }

    // Put the default model first while keeping its proper display name (not "Default").
    if let Some(default_id) = default_resolved {
        if let Some(pos) = entries.iter().position(|e| e.id == default_id) {
            if pos > 0 {
                let first = entries.remove(pos);
                entries.insert(0, first);
            }
        } else if let Some(entry) = default_entry {
            entries.insert(0, entry);
        }
    }

    Ok(sanitize_entries(entries))
}

/// One model entry returned by Anthropic's `/v1/models` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicApiModel {
    pub id: String,
    pub label: String,
}

/// Parses Anthropic `/v1/models` JSON response.
pub fn parse_anthropic_api_models_json(raw: &str) -> Vec<AnthropicApiModel> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(data) = val.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Ok(id) = validate_model_id(id) else {
            continue;
        };
        let label = ensure_claude_label(id, item.get("display_name").and_then(Value::as_str));
        out.push(AnthropicApiModel {
            id: id.to_owned(),
            label,
        });
    }
    out
}

/// Extracts `(family, (major, minor), is_dated)` from a Claude model ID.
///
/// Examples:
/// - `claude-opus-5-6` -> `Some(("opus", (5, Some(6)), false))`
/// - `claude-opus-5-6-20261220` -> `Some(("opus", (5, Some(6)), true))`
/// - `claude-sonnet-5` -> `Some(("sonnet", (5, None), false))`
/// - `claude-3-5-haiku-20241022` -> `Some(("haiku", (3, Some(5)), true))`
fn parse_claude_version(id: &str) -> Option<(String, (u32, Option<u32>), bool)> {
    let lower = id.to_ascii_lowercase();
    let rest = lower.strip_prefix("claude-")?;
    let mut parts: Vec<&str> = rest.split('-').collect();
    if parts.is_empty() {
        return None;
    }
    let is_dated = parts
        .last()
        .is_some_and(|p| p.len() == 8 && p.chars().all(|c| c.is_ascii_digit()));
    if is_dated {
        parts.pop();
    }
    if parts.len() < 2 {
        return None;
    }
    // Style 1: `claude-<family>-<major>[-<minor>]` (e.g. `claude-opus-5-6`)
    if parts[0].chars().all(|c| c.is_ascii_alphabetic()) {
        let family = parts[0].to_owned();
        let major = parts[1].parse::<u32>().ok()?;
        let minor = parts.get(2).and_then(|p| p.parse::<u32>().ok());
        return Some((family, (major, minor), is_dated));
    }
    // Style 2: `claude-<major>[-<minor>]-<family>` (e.g. `claude-3-5-sonnet`)
    let last = *parts.last()?;
    if last.chars().all(|c| c.is_ascii_alphabetic()) {
        let major = parts[0].parse::<u32>().ok()?;
        let minor = if parts.len() >= 3 {
            parts[1].parse::<u32>().ok()
        } else {
            None
        };
        return Some((last.to_owned(), (major, minor), is_dated));
    }
    None
}

fn claude_version_key(ver: (u32, Option<u32>)) -> (u32, u32) {
    (ver.0, ver.1.unwrap_or(0))
}

fn claude_family_rank(family: &str) -> usize {
    match family {
        "opus" => 0,
        "sonnet" => 1,
        "fable" => 2,
        "haiku" => 3,
        _ => 4,
    }
}

/// Orders Claude models cleanly: latest version of each family first (`Opus`, `Sonnet`, `Fable`,
/// `Haiku`, then any other family), followed by older versions sorted newest-first.
fn sort_claude_models(models: Vec<CliModelEntry>) -> Vec<CliModelEntry> {
    let sanitized = sanitize_entries(models);
    let mut best_per_family: HashMap<String, (u32, u32)> = HashMap::new();
    for m in &sanitized {
        if let Some((family, ver, _)) = parse_claude_version(&m.id) {
            let key = claude_version_key(ver);
            best_per_family
                .entry(family)
                .and_modify(|cur| {
                    if key > *cur {
                        *cur = key;
                    }
                })
                .or_insert(key);
        }
    }

    let mut indexed: Vec<(usize, CliModelEntry)> = sanitized.into_iter().enumerate().collect();
    indexed.sort_by_key(|(orig_idx, m)| {
        match parse_claude_version(&m.id) {
            Some((family, ver, dated)) => {
                let ver_key = claude_version_key(ver);
                let is_latest = best_per_family.get(&family) == Some(&ver_key);
                let tier: u8 = if is_latest { 0 } else { 1 };
                let rank = claude_family_rank(&family);
                // Tier 0 (latest per family): Opus, Sonnet, Fable, Haiku.
                // Tier 1 (older versions): newest version first, then family rank.
                let rev_major = if is_latest { 0 } else { u32::MAX - ver_key.0 };
                let rev_minor = if is_latest { 0 } else { u32::MAX - ver_key.1 };
                (tier, rev_major, rev_minor, rank, u8::from(dated), *orig_idx)
            }
            None => (2, 0, 0, usize::MAX, 0, *orig_idx),
        }
    });
    indexed.into_iter().map(|(_, m)| m).collect()
}

/// Merges newer family releases from Anthropic's `/v1/models` into the `claude` CLI's list so
/// a brand-new model (e.g. Opus 5.6) appears immediately even before the `claude` CLI binary
/// itself updates, without cluttering the picker with legacy dated snapshots.
pub fn merge_claude_cli_and_api_models(
    mut cli_models: Vec<CliModelEntry>,
    api_models: &[AnthropicApiModel],
) -> Vec<CliModelEntry> {
    if api_models.is_empty() {
        return sort_claude_models(cli_models);
    }

    // Highest version per family reported by Anthropic's `/v1/models` (prefer non-dated alias).
    let mut best_api: HashMap<String, ((u32, u32), bool, &AnthropicApiModel)> = HashMap::new();
    for m in api_models {
        let Some((family, ver, dated)) = parse_claude_version(&m.id) else {
            continue;
        };
        let ver_key = claude_version_key(ver);
        let replace = match best_api.get(&family) {
            None => true,
            Some((cur_ver, cur_dated, _)) => {
                ver_key > *cur_ver || (ver_key == *cur_ver && *cur_dated && !dated)
            }
        };
        if replace {
            best_api.insert(family, (ver_key, dated, m));
        }
    }

    if cli_models.is_empty() {
        let out: Vec<CliModelEntry> = best_api
            .into_values()
            .map(|(_, _, m)| CliModelEntry {
                id: m.id.clone(),
                label: m.label.clone(),
                efforts: LOW_TO_MAX.to_vec(),
                effort_in_id: None,
            })
            .collect();
        return sort_claude_models(out);
    }

    // Prefer official API display names when IDs match, and track highest version per family.
    let api_labels: HashMap<&str, &str> = api_models
        .iter()
        .map(|m| (m.id.as_str(), m.label.as_str()))
        .collect();
    let mut cli_family_ver: HashMap<String, ((u32, u32), Vec<ReasoningEffort>)> = HashMap::new();
    for m in &mut cli_models {
        if let Some(api_label) = api_labels.get(m.id.as_str()) {
            m.label = (*api_label).to_owned();
        }
        if let Some((family, ver, _)) = parse_claude_version(&m.id) {
            let ver_key = claude_version_key(ver);
            let entry = cli_family_ver
                .entry(family)
                .or_insert_with(|| (ver_key, m.efforts.clone()));
            if ver_key > entry.0 {
                entry.0 = ver_key;
                if !m.efforts.is_empty() {
                    entry.1 = m.efforts.clone();
                }
            }
        }
    }

    for (family, (api_ver, _, api_model)) in &best_api {
        if cli_models.iter().any(|m| m.id == api_model.id) {
            continue;
        }
        if let Some((cli_ver, inherited_efforts)) = cli_family_ver.get(family) {
            if api_ver > cli_ver {
                let efforts = if inherited_efforts.is_empty() {
                    LOW_TO_MAX.to_vec()
                } else {
                    inherited_efforts.clone()
                };
                cli_models.push(CliModelEntry {
                    id: api_model.id.clone(),
                    label: api_model.label.clone(),
                    efforts,
                    effort_in_id: None,
                });
            }
        }
    }

    sort_claude_models(cli_models)
}

/// Parses `codex debug models` JSON output.
pub fn parse_codex_models_json(raw: &str) -> Result<Vec<CliModelEntry>, String> {
    let trimmed = raw.trim();
    let val = serde_json::from_str::<Value>(trimmed)
        .or_else(|_| {
            let start = trimmed
                .find('{')
                .ok_or_else(|| "No JSON object in `codex debug models` output.".to_owned())?;
            serde_json::from_str::<Value>(&trimmed[start..])
                .map_err(|e| format!("Invalid JSON from `codex debug models`: {e}"))
        })
        .map_err(|e| format!("Invalid JSON from `codex debug models`: {e}"))?;

    let models = val
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| "`codex debug models` JSON had no `models` array.".to_owned())?;

    let has_listed = models
        .iter()
        .any(|m| m.get("visibility").and_then(Value::as_str) == Some("list"));

    let mut ranked: Vec<(i64, usize, CliModelEntry)> = Vec::new();
    for (idx, item) in models.iter().enumerate() {
        if has_listed && item.get("visibility").and_then(Value::as_str) != Some("list") {
            continue;
        }
        let Some(slug) = item.get("slug").and_then(Value::as_str) else {
            continue;
        };
        let Ok(id) = validate_model_id(slug) else {
            continue;
        };
        let label = item
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| id.to_owned());
        let priority = item
            .get("priority")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        let mut efforts: Vec<ReasoningEffort> = item
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|lvl| {
                        lvl.get("effort")
                            .and_then(Value::as_str)
                            .or_else(|| lvl.as_str())
                    })
                    .filter_map(parse_effort)
                    .collect()
            })
            .unwrap_or_default();
        efforts.sort();
        efforts.dedup();
        ranked.push((
            priority,
            idx,
            CliModelEntry {
                id: id.to_owned(),
                label,
                efforts,
                effort_in_id: None,
            },
        ));
    }

    ranked.sort_by_key(|(prio, idx, _)| (*prio, *idx));
    Ok(sanitize_entries(
        ranked.into_iter().map(|(_, _, entry)| entry).collect(),
    ))
}

fn strip_effort_suffix(id: &str) -> Option<(&str, ReasoningEffort)> {
    const SUFFIXES: [(&str, ReasoningEffort); 5] = [
        ("-xhigh", ReasoningEffort::Xhigh),
        ("-medium", ReasoningEffort::Medium),
        ("-high", ReasoningEffort::High),
        ("-low", ReasoningEffort::Low),
        ("-max", ReasoningEffort::Max),
    ];
    let lower = id.to_ascii_lowercase();
    for (suffix, effort) in SUFFIXES {
        if lower.ends_with(suffix) && id.len() > suffix.len() {
            return Some((&id[..id.len() - suffix.len()], effort));
        }
    }
    None
}

fn strip_effort_from_label(label: &str) -> String {
    let trimmed = label.trim();
    for suffix in [
        "(Low)",
        "(Medium)",
        "(Med)",
        "(High)",
        "(XHigh)",
        "(Extra High)",
        "(Max)",
    ] {
        if trimmed.len() > suffix.len()
            && trimmed[trimmed.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            return trimmed[..trimmed.len() - suffix.len()].trim().to_owned();
        }
    }
    trimmed.to_owned()
}

fn clean_agy_label(raw: &str) -> String {
    let mut s = raw.trim();
    for tag in ["(default)", "[default]", "(current)", "[current]"] {
        if s.len() >= tag.len() && s[s.len() - tag.len()..].eq_ignore_ascii_case(tag) {
            s = s[..s.len() - tag.len()].trim();
        }
    }
    s.to_owned()
}

/// Parses `agy models` output (supports both tabular/line text and JSON, grouping effort-suffixed
/// entries like `gemini-4-neon-high` into a single model with `effort_in_id`).
pub fn parse_agy_models_output(raw: &str) -> Vec<CliModelEntry> {
    let stripped = text::strip_ansi(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut raw_pairs: Vec<(String, String)> = Vec::new();

    // Support JSON if a future `agy models` emits it.
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let list = val
                .as_array()
                .or_else(|| val.get("models").and_then(Value::as_array));
            if let Some(items) = list {
                for item in items {
                    if let Some(id) = item
                        .get("id")
                        .or_else(|| item.get("slug"))
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                    {
                        if let Ok(id) = validate_model_id(id) {
                            let label = item
                                .get("label")
                                .or_else(|| item.get("displayName"))
                                .or_else(|| item.get("display_name"))
                                .and_then(Value::as_str)
                                .unwrap_or(id);
                            raw_pairs.push((id.to_owned(), label.trim().to_owned()));
                        }
                    }
                }
            }
        }
    }

    if raw_pairs.is_empty() {
        for line in stripped.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            // Skip headings, dividers, error lines, and glog lines (`I1225 ...`, `E1225 ...`).
            if lower.starts_with("available models")
                || lower.starts_with("error:")
                || lower.starts_with("usage:")
                || lower.starts_with("id ")
                || lower.starts_with("model ")
                || lower.starts_with("name ")
                || line.chars().all(|c| matches!(c, '-' | '=' | '─' | ' '))
                || is_glog_line(line)
            {
                continue;
            }
            let line = line.trim_start_matches(['*', '-', '•', '▸', '→']).trim();
            if line.is_empty() {
                continue;
            }

            // Format A: `<id>  <label>` (or `<id>\t<label>` or single `<id>`)
            let mut parts = line.splitn(2, |c: char| c.is_whitespace());
            let first = parts.next().unwrap_or_default().trim();
            let rest = parts.next().unwrap_or_default().trim();

            if looks_like_model_slug(first) {
                if let Ok(id) = validate_model_id(first) {
                    let label = clean_agy_label(rest);
                    let label = if label.is_empty() {
                        humanize_model_id(id)
                    } else {
                        label
                    };
                    raw_pairs.push((id.to_owned(), label));
                    continue;
                }
            }

            // Format B: `<label> (<id>)`
            if let Some((before, after)) = line.rsplit_once('(') {
                if let Some(inside) = after.strip_suffix(')') {
                    let cand = inside.trim();
                    if looks_like_model_slug(cand) {
                        if let Ok(id) = validate_model_id(cand) {
                            let label = clean_agy_label(before);
                            let label = if label.is_empty() {
                                humanize_model_id(id)
                            } else {
                                label
                            };
                            raw_pairs.push((id.to_owned(), label));
                        }
                    }
                }
            }
        }
    }

    // Group effort-suffixed ids (`gemini-4-neon-high`) into one CliModelEntry with `effort_in_id`.
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, CliModelEntry> = HashMap::new();
    for (id, label) in raw_pairs {
        if let Some((base_id, effort)) = strip_effort_suffix(&id) {
            let base = base_id.to_owned();
            let clean_label = strip_effort_from_label(&label);
            if let Some(existing) = grouped.get_mut(&base) {
                if !existing.efforts.contains(&effort) {
                    existing.efforts.push(effort);
                }
                if existing.effort_in_id.is_none() {
                    existing.effort_in_id = Some(ReasoningEffort::Medium);
                }
            } else {
                order.push(base.clone());
                grouped.insert(
                    base.clone(),
                    CliModelEntry {
                        id: base,
                        label: if clean_label.is_empty() {
                            humanize_model_id(base_id)
                        } else {
                            clean_label
                        },
                        efforts: vec![effort],
                        effort_in_id: Some(ReasoningEffort::Medium),
                    },
                );
            }
        } else if !grouped.contains_key(&id) {
            order.push(id.clone());
            grouped.insert(
                id.clone(),
                CliModelEntry {
                    id,
                    label,
                    efforts: Vec::new(),
                    effort_in_id: None,
                },
            );
        }
    }

    let mut out = Vec::with_capacity(order.len());
    for id in order {
        if let Some(mut entry) = grouped.remove(&id) {
            entry.efforts.sort();
            entry.efforts.dedup();
            if entry.effort_in_id.is_some() {
                entry.effort_in_id = entry
                    .efforts
                    .contains(&ReasoningEffort::Medium)
                    .then_some(ReasoningEffort::Medium)
                    .or_else(|| entry.efforts.first().copied());
            }
            out.push(entry);
        }
    }
    sanitize_entries(out)
}

fn is_glog_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    bytes.len() > 6
        && matches!(bytes[0], b'I' | b'W' | b'E' | b'F')
        && bytes[1..5].iter().all(u8::is_ascii_digit)
        && bytes[5] == b' '
}

fn looks_like_model_slug(token: &str) -> bool {
    token.len() >= 3
        && token.contains('-')
        && token
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && token.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_' | ':')
        })
}

/// Parses `grok models` output (verified with `grok 1.0.70`, which prints `Default model: <id>`
/// and `Available models:\n  * <id> (default)\n  - <id>`).
pub fn parse_grok_models_output(raw: &str) -> Vec<CliModelEntry> {
    let stripped = text::strip_ansi(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut default_id: Option<String> = None;
    let mut entries: Vec<CliModelEntry> = Vec::new();

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let list = val
                .as_array()
                .or_else(|| val.get("models").and_then(Value::as_array))
                .or_else(|| val.get("data").and_then(Value::as_array));
            if let Some(items) = list {
                for item in items {
                    if let Some(id) = item
                        .get("id")
                        .or_else(|| item.get("slug"))
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                    {
                        if let Ok(id) = validate_model_id(id) {
                            let label = item
                                .get("label")
                                .or_else(|| item.get("displayName"))
                                .or_else(|| item.get("display_name"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                                .unwrap_or_else(|| humanize_model_id(id));
                            entries.push(CliModelEntry {
                                id: id.to_owned(),
                                label,
                                efforts: LOW_TO_MAX.to_vec(),
                                effort_in_id: None,
                            });
                        }
                    }
                }
            }
        }
    }

    if entries.is_empty() {
        for line in stripped.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("default model:") {
                let offset = line.len() - rest.len();
                let cand = line[offset..].trim();
                if let Ok(id) = validate_model_id(cand) {
                    default_id = Some(id.to_owned());
                }
                continue;
            }
            if lower.starts_with("available models")
                || lower.starts_with("you are not authenticated")
                || lower.starts_with("error:")
                || lower.starts_with("usage:")
            {
                continue;
            }
            let is_bullet = line.starts_with('*')
                || line.starts_with('-')
                || line.starts_with('•')
                || line.starts_with('▸')
                || line.starts_with('→');
            if !is_bullet {
                continue;
            }
            let is_star = line.starts_with('*');
            let body = line.trim_start_matches(['*', '-', '•', '▸', '→']).trim();
            if body.is_empty() {
                continue;
            }
            let mut parts = body.splitn(2, char::is_whitespace);
            let first = parts.next().unwrap_or_default().trim();
            let rest = parts.next().unwrap_or_default().trim();
            let Ok(id) = validate_model_id(first) else {
                continue;
            };
            let is_default_line = is_star || rest.to_ascii_lowercase().contains("(default)");
            if is_default_line && default_id.is_none() {
                default_id = Some(id.to_owned());
            }
            let cleaned = clean_agy_label(rest);
            let label = if cleaned.is_empty() {
                humanize_model_id(id)
            } else {
                cleaned
            };
            entries.push(CliModelEntry {
                id: id.to_owned(),
                label,
                efforts: LOW_TO_MAX.to_vec(),
                effort_in_id: None,
            });
        }
    }

    if let Some(def) = default_id {
        if let Some(pos) = entries.iter().position(|e| e.id == def) {
            if pos > 0 {
                let first = entries.remove(pos);
                entries.insert(0, first);
            }
        }
    }

    sanitize_entries(entries)
}

/// Parses xAI `/v1/models` JSON into chat-capable Grok model entries, newest first.
pub fn parse_xai_api_models_json(raw: &str) -> Vec<CliModelEntry> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(data) = val.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut ranked: Vec<(i64, CliModelEntry)> = Vec::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Ok(id) = validate_model_id(id) else {
            continue;
        };
        let lower = id.to_ascii_lowercase();
        let is_non_chat = [
            "image",
            "imagine",
            "video",
            "embedding",
            "audio",
            "tts",
            "whisper",
        ]
        .iter()
        .any(|skip| lower.contains(skip));
        if is_non_chat {
            continue;
        }
        let created = item.get("created").and_then(Value::as_i64).unwrap_or(0);
        ranked.push((
            created,
            CliModelEntry {
                id: id.to_owned(),
                label: humanize_model_id(id),
                efforts: Vec::new(),
                effort_in_id: None,
            },
        ));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    sanitize_entries(ranked.into_iter().map(|(_, e)| e).collect())
}

/// Parses OpenAI `/v1/models` JSON into chat-capable model entries, newest first.
pub fn parse_openai_api_models_json(raw: &str) -> Vec<CliModelEntry> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(data) = val.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut ranked: Vec<(i64, CliModelEntry)> = Vec::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Ok(id) = validate_model_id(id) else {
            continue;
        };
        let lower = id.to_ascii_lowercase();
        let is_chat_family = lower.starts_with("gpt-")
            || lower.starts_with("o1")
            || lower.starts_with("o3")
            || lower.starts_with("o4")
            || lower.starts_with("chatgpt-");
        let is_non_chat = [
            "audio",
            "realtime",
            "tts",
            "whisper",
            "embedding",
            "dall-e",
            "moderation",
            "transcribe",
            "image",
            "sora",
            "instruct",
        ]
        .iter()
        .any(|skip| lower.contains(skip));
        if !is_chat_family || is_non_chat {
            continue;
        }
        let created = item.get("created").and_then(Value::as_i64).unwrap_or(0);
        ranked.push((
            created,
            CliModelEntry {
                id: id.to_owned(),
                label: id.to_owned(),
                efforts: Vec::new(),
                effort_in_id: None,
            },
        ));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    sanitize_entries(ranked.into_iter().map(|(_, e)| e).collect())
}

/// Parses Gemini `/v1beta/models` JSON into `generateContent`-capable model entries.
pub fn parse_gemini_api_models_json(raw: &str) -> Vec<CliModelEntry> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(models) = val.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in models {
        let supports_generate = item
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|m| m.as_str() == Some("generateContent")));
        if !supports_generate {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = name.strip_prefix("models/").unwrap_or(name);
        let Ok(id) = validate_model_id(id) else {
            continue;
        };
        let label = item
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        out.push(CliModelEntry {
            id: id.to_owned(),
            label: label.to_owned(),
            efforts: Vec::new(),
            effort_in_id: None,
        });
    }
    sanitize_entries(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ReasoningEffort::{High, Low, Max, Medium, Xhigh};

    #[test]
    fn parses_claude_initialize_and_puts_default_first_without_overflow() {
        let payload = serde_json::json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "bs-models",
                "response": {
                    "models": [
                        {
                            "value": "default",
                            "resolvedModel": "claude-opus-5-6",
                            "displayName": "Default (recommended)",
                            "description": "Opus 5.6 · For complex work",
                            "supportsEffort": true,
                            "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]
                        },
                        {
                            "value": "sonnet",
                            "resolvedModel": "claude-sonnet-5-5",
                            "displayName": "Sonnet 5.5",
                            "supportsEffort": true,
                            "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]
                        },
                        {
                            "value": "opus",
                            "resolvedModel": "claude-opus-5-6",
                            "displayName": "Opus 5.6",
                            "supportsEffort": true,
                            "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]
                        },
                        {
                            "value": "haiku",
                            "resolvedModel": "claude-haiku-5-5",
                            "displayName": "Haiku 5.5",
                            "supportsEffort": false
                        },
                        {
                            "value": "claude-opus-4-6",
                            "resolvedModel": "claude-opus-4-6",
                            "displayName": "Opus 4.6",
                            "overflow": true,
                            "supportedEffortLevels": ["low", "medium", "high"]
                        }
                    ]
                }
            }
        });
        let models = parse_claude_initialize_response(&payload).expect("parsed");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["claude-opus-5-6", "claude-sonnet-5-5", "claude-haiku-5-5"]
        );
        assert_eq!(models[0].label, "Claude Opus 5.6");
        assert_eq!(models[0].efforts, vec![Low, Medium, High, Xhigh, Max]);
        assert!(models[2].efforts.is_empty());
    }

    #[test]
    fn merges_newer_anthropic_api_release_ahead_of_older_cli_version() {
        let cli = vec![
            CliModelEntry {
                id: "claude-opus-5-5".to_owned(),
                label: "Claude Opus 5.5".to_owned(),
                efforts: vec![Low, Medium, High, Xhigh, Max],
                effort_in_id: None,
            },
            CliModelEntry {
                id: "claude-sonnet-5-5".to_owned(),
                label: "Claude Sonnet 5.5".to_owned(),
                efforts: vec![Low, Medium, High, Xhigh, Max],
                effort_in_id: None,
            },
        ];
        let api = parse_anthropic_api_models_json(
            r#"{
                "data": [
                    {"id": "claude-opus-5-6-20261220", "display_name": "Claude Opus 5.6"},
                    {"id": "claude-opus-5-6", "display_name": "Claude Opus 5.6"},
                    {"id": "claude-opus-5-5", "display_name": "Claude Opus 5.5"},
                    {"id": "claude-3-5-haiku-20241022", "display_name": "Claude Haiku 3.5"}
                ]
            }"#,
        );
        let merged = merge_claude_cli_and_api_models(cli, &api);
        let ids: Vec<&str> = merged.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["claude-opus-5-6", "claude-sonnet-5-5", "claude-opus-5-5"]
        );
        assert_eq!(merged[0].label, "Claude Opus 5.6");
        assert_eq!(merged[0].efforts, vec![Low, Medium, High, Xhigh, Max]);
    }

    #[test]
    fn normalizes_versionless_claude_cli_labels_and_orders_latest_families_first() {
        let cli = vec![
            CliModelEntry {
                id: "claude-sonnet-5-5".to_owned(),
                label: "Claude Sonnet".to_owned(),
                efforts: vec![Low, Medium, High, Xhigh, Max],
                effort_in_id: None,
            },
            CliModelEntry {
                id: "claude-fable-5-2".to_owned(),
                label: "Claude Fable".to_owned(),
                efforts: vec![Low, Medium, High, Xhigh, Max],
                effort_in_id: None,
            },
            CliModelEntry {
                id: "claude-opus-5-5".to_owned(),
                label: "Claude Opus".to_owned(),
                efforts: vec![Low, Medium, High, Xhigh, Max],
                effort_in_id: None,
            },
            CliModelEntry {
                id: "claude-haiku-5-5".to_owned(),
                label: "Claude Haiku".to_owned(),
                efforts: vec![Low, Medium, High, Xhigh, Max],
                effort_in_id: None,
            },
        ];
        let api = parse_anthropic_api_models_json(
            r#"{
                "data": [
                    {"id": "claude-opus-5-6", "display_name": "Claude Opus 5.6"},
                    {"id": "claude-sonnet-5-6", "display_name": "Claude Sonnet 5.6"}
                ]
            }"#,
        );
        let merged = merge_claude_cli_and_api_models(cli, &api);
        let pairs: Vec<(&str, &str)> = merged
            .iter()
            .map(|m| (m.id.as_str(), m.label.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("claude-opus-5-6", "Claude Opus 5.6"),
                ("claude-sonnet-5-6", "Claude Sonnet 5.6"),
                ("claude-fable-5-2", "Claude Fable 5.2"),
                ("claude-haiku-5-5", "Claude Haiku 5.5"),
                ("claude-opus-5-5", "Claude Opus 5.5"),
                ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
            ]
        );
    }

    #[test]
    fn parses_codex_debug_models_filtering_hidden_and_sorting_by_priority() {
        let raw = r#"WARNING: some notice
{"models":[
  {"slug":"gpt-6.1-sol","display_name":"GPT-6.1-Sol","visibility":"list","priority":5,"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"}]},
  {"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","visibility":"list","priority":1,"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"},{"effort":"max"},{"effort":"ultra"}]},
  {"slug":"codex-auto-review","display_name":"Codex Auto Review","visibility":"hide","priority":2,"supported_reasoning_levels":[{"effort":"medium"}]}
]}"#;
        let models = parse_codex_models_json(raw).expect("parsed");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-6.3-astra", "gpt-6.1-sol"]);
        assert_eq!(models[0].label, "GPT-6.3-Astra");
        assert_eq!(models[0].efforts, vec![Low, Medium, High, Xhigh, Max]);
        assert_eq!(models[1].efforts, vec![Low, Medium, High]);
    }

    #[test]
    fn parses_agy_models_and_groups_effort_suffixes() {
        let raw = "\
Available models:
  gemini-4-neon-low       Gemini 4 Neon (Low)
  gemini-4-neon-medium    Gemini 4 Neon (Medium) (default)
  gemini-4-neon-high      Gemini 4 Neon (High)
  gemini-4-neon-xhigh     Gemini 4 Neon (XHigh)
  gemini-pro-orchestrator Orchestrator (Carbon)
  claude-opus-5-6-high    Claude Opus 5.6 (High)
  claude-opus-5-6-low     Claude Opus 5.6 (Low)
";
        let models = parse_agy_models_output(raw);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "gemini-4-neon",
                "gemini-pro-orchestrator",
                "claude-opus-5-6"
            ]
        );
        assert_eq!(models[0].label, "Gemini 4 Neon");
        assert_eq!(models[0].efforts, vec![Low, Medium, High, Xhigh]);
        assert_eq!(models[0].effort_in_id, Some(Medium));
        assert!(models[1].efforts.is_empty());
        assert_eq!(models[1].effort_in_id, None);
        assert_eq!(models[2].label, "Claude Opus 5.6");
        assert_eq!(models[2].efforts, vec![Low, High]);
        assert_eq!(models[2].effort_in_id, Some(Low));
    }

    #[test]
    fn catalog_persists_and_reloads_cache() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = dir.path().join("models-cache.json");
        let persisted = PersistedCatalog {
            refreshed_at_ms: Some(1_700_000_000_000),
            providers: HashMap::from([(
                "claude".to_owned(),
                PersistedProviderEntry {
                    models: vec![CliModelEntry {
                        id: "claude-opus-5-6".to_owned(),
                        label: "Claude Opus 5.6".to_owned(),
                        efforts: vec![Low, Medium, High, Xhigh, Max],
                        effort_in_id: None,
                    }],
                    refreshed_at_ms: Some(1_700_000_000_000),
                },
            )]),
        };
        write_cache(&cache, &persisted)?;

        let catalog = ModelCatalog::load(cache);
        let claude = catalog.models_for_cli(CliHarnessKind::Claude);
        assert_eq!(claude.len(), 1);
        assert_eq!(claude[0].id, "claude-opus-5-6");
        let status = catalog.status();
        assert_eq!(status.providers[0].source, ModelSource::Cache);
        // Providers absent from cache fall back to built-in snapshot.
        assert_eq!(status.providers[1].source, ModelSource::Builtin);
        assert!(!catalog.models_for_cli(CliHarnessKind::Codex).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn refresh_all_runs_installed_clis_and_persists_live_models() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir)?;

        let write_script = |name: &str, body: &str| -> anyhow::Result<()> {
            let path = bin_dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            Ok(())
        };

        write_script(
            "claude",
            r#"read -r _line
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"bs-models","response":{"models":[{"value":"default","resolvedModel":"claude-opus-5-6","displayName":"Default (recommended)","description":"Opus 5.6 · Latest","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},{"value":"opus","resolvedModel":"claude-opus-5-6","displayName":"Opus 5.6","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},{"value":"sonnet","resolvedModel":"claude-sonnet-5-5","displayName":"Sonnet 5.5","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]}]}}}'"#,
        )?;
        write_script(
            "codex",
            r#"printf '%s\n' '{"models":[{"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","visibility":"list","priority":1,"supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"},{"effort":"max"}]}]}'"#,
        )?;
        write_script(
            "agy",
            r#"printf 'Available models:\n  gemini-5-neon-high  Gemini 5 Neon (High)\n  gemini-5-neon-medium  Gemini 5 Neon (Medium)\n'"#,
        )?;
        write_script(
            "grok",
            r#"printf 'Default model: grok-4.7\n\nAvailable models:\n  * grok-4.7 (default)\n  - grok-4.6\n'"#,
        )?;

        let config = crate::ProviderAuthConfig::new(dir.path(), vec![bin_dir]);
        let store: Arc<dyn bs_vault::SecretStore> = Arc::new(bs_vault::InMemorySecretStore::new());
        let providers = Arc::new(ProviderAuth::new(config, store));
        let cache_path = dir.path().join("models-cache.json");
        let catalog = ModelCatalog::load(cache_path.clone());

        let status = catalog.refresh_all(&providers, false).await;
        assert!(!status.refreshing);
        assert!(status.refreshed_at_ms.is_some());

        let claude = catalog.models_for_cli(CliHarnessKind::Claude);
        assert_eq!(claude[0].id, "claude-opus-5-6");
        assert_eq!(claude[0].label, "Claude Opus 5.6");

        let codex = catalog.models_for_cli(CliHarnessKind::Codex);
        assert_eq!(codex[0].id, "gpt-6.3-astra");

        let agy = catalog.models_for_cli(CliHarnessKind::Agy);
        assert_eq!(agy[0].id, "gemini-5-neon");
        assert_eq!(agy[0].effort_in_id, Some(Medium));
        assert_eq!(agy[0].efforts, vec![Medium, High]);

        let grok = catalog.models_for_cli(CliHarnessKind::Grok);
        assert_eq!(grok[0].id, "grok-4.7");
        assert_eq!(grok[0].label, "Grok 4.7");
        assert_eq!(grok[1].id, "grok-4.6");

        // Reloading from disk cache restores the refreshed models immediately.
        let reloaded = ModelCatalog::load(cache_path);
        assert_eq!(
            reloaded.models_for_cli(CliHarnessKind::Claude)[0].id,
            "claude-opus-5-6"
        );
        assert_eq!(
            reloaded.models_for_cli(CliHarnessKind::Codex)[0].id,
            "gpt-6.3-astra"
        );
        assert_eq!(
            reloaded.models_for_cli(CliHarnessKind::Agy)[0].id,
            "gemini-5-neon"
        );
        assert_eq!(
            reloaded.models_for_cli(CliHarnessKind::Grok)[0].id,
            "grok-4.7"
        );
        Ok(())
    }

    #[test]
    fn parses_grok_cli_and_xai_api_models() {
        let cli_out = "\
You are not authenticated.

Default model: grok-4.6

Available models:
  - grok-4.5
  * grok-4.6 (default)
";
        let cli_models = parse_grok_models_output(cli_out);
        assert_eq!(
            cli_models
                .iter()
                .map(|m| (m.id.as_str(), m.label.as_str()))
                .collect::<Vec<_>>(),
            [("grok-4.6", "Grok 4.6"), ("grok-4.5", "Grok 4.5")]
        );
        assert_eq!(cli_models[0].efforts, LOW_TO_MAX);

        let api_json = r#"{
            "data": [
                {"id": "grok-4.5", "created": 1700000001},
                {"id": "grok-4.6", "created": 1700000005},
                {"id": "grok-2-image-1212", "created": 1700000009}
            ]
        }"#;
        let api_models = parse_xai_api_models_json(api_json);
        assert_eq!(
            api_models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["grok-4.6", "grok-4.5"]
        );
    }
}
