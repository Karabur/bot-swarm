//! TOML/JSON manifest schemas for `project.toml`, `project.settings.toml` and `bot.toml`.

use crate::ids::{BotId, ProjectId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Default background worker concurrency cap per Bot (`max_concurrent_sessions`).
pub const DEFAULT_MAX_CONCURRENT_SESSIONS: usize = 4;

fn default_max_concurrent_sessions() -> usize {
    DEFAULT_MAX_CONCURRENT_SESSIONS
}

fn default_empty_toml_table() -> toml::Value {
    toml::Value::Table(toml::map::Map::new())
}

/// File name of a Project's protected config: `project_id` and `[[context]]` (hash-pinned,
/// `SEC-S2`; Bots may read it but never write it).
pub const PROJECT_TOML: &str = "project.toml";

/// File name of a Project's unprotected settings: `name`, `icon` and `bots`. Not hash-pinned:
/// a change applies at once, from the app or from a Bot of the Project.
pub const PROJECT_SETTINGS_TOML: &str = "project.settings.toml";

/// Longest Project name that `project.settings.toml` may hold, in characters.
pub const MAX_PROJECT_NAME_LEN: usize = 200;

/// A Project as Core keeps it: [`ProjectConfig`] (`project.toml`) and [`ProjectSettings`]
/// (`project.settings.toml`) together. Stored as JSON in `state.db` and sent over IPC. On disk
/// it is always two files, split with [`Self::config`] / [`Self::settings`] and joined with
/// [`Self::from_parts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectManifest {
    /// Logical project identifier shared across federated nodes.
    pub project_id: ProjectId,
    /// Human-readable project display name.
    pub name: String,
    /// The Lucide icon (<https://lucide.dev>) shown next to the Project's name, as a
    /// kebab-case name such as `rocket` or `building-2`. `None` shows the Project's initial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Global Bots attached to this Project. Bots are independent of Projects: one Bot can be
    /// attached to many Projects, and a session of a Bot in a Project needs the Bot listed
    /// here.
    #[serde(default)]
    pub bots: Vec<BotId>,
    /// Composable local, SSH, cloud, and plugin context mounts.
    #[serde(default)]
    pub context: Vec<ContextMountSpec>,
}

impl ProjectManifest {
    /// `true` when `bot_id` is listed in [`Self::bots`].
    pub fn has_bot(&self, bot_id: &BotId) -> bool {
        self.bots.iter().any(|b| b == bot_id)
    }

    /// Joins the two files of a Project.
    pub fn from_parts(config: ProjectConfig, settings: ProjectSettings) -> Self {
        Self {
            project_id: config.project_id,
            name: settings.name,
            icon: settings.icon,
            bots: settings.bots,
            context: config.context,
        }
    }

    /// The protected part (`project.toml`).
    pub fn config(&self) -> ProjectConfig {
        ProjectConfig {
            project_id: self.project_id.clone(),
            context: self.context.clone(),
        }
    }

    /// The unprotected part (`project.settings.toml`).
    pub fn settings(&self) -> ProjectSettings {
        ProjectSettings {
            name: self.name.clone(),
            icon: self.icon.clone(),
            bots: self.bots.clone(),
        }
    }

    /// This Project with `settings` in place of its name, icon and Bots.
    pub fn with_settings(self, settings: ProjectSettings) -> Self {
        Self::from_parts(self.config(), settings)
    }
}

/// The protected `project.toml` of a Project: what the Bots of the Project may reach through
/// it. Hash-pinned (`SEC-S2`): a change waits for the user unless Bot Swarm's own UI made it.
/// Other keys (the `name` and `bots` that older versions kept here) are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    /// Logical project identifier shared across federated nodes.
    pub project_id: ProjectId,
    /// Composable local, SSH, cloud, and plugin context mounts.
    #[serde(default)]
    pub context: Vec<ContextMountSpec>,
}

/// The unprotected `project.settings.toml` of a Project. Not hash-pinned: a change applies at
/// once, and the Bots of the Project may edit the file. Check it with [`Self::normalized`]
/// before use.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectSettings {
    /// Human-readable project display name.
    #[serde(default)]
    pub name: String,
    /// Lucide icon name; see [`ProjectManifest::icon`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Global Bots attached to this Project; see [`ProjectManifest::bots`].
    #[serde(default)]
    pub bots: Vec<BotId>,
}

impl ProjectSettings {
    /// Trims the name and the icon, clears a blank icon, and drops repeated Bots (keeping the
    /// first). Then checks the name (1 to [`MAX_PROJECT_NAME_LEN`] characters, no control
    /// characters) and the icon ([`is_valid_icon_name`]). Core checks the Bots against the Bots
    /// of the node.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() {
            return Err("the Project name is empty".to_owned());
        }
        if self.name.chars().count() > MAX_PROJECT_NAME_LEN {
            return Err(format!(
                "the Project name is longer than {MAX_PROJECT_NAME_LEN} characters"
            ));
        }
        if self.name.chars().any(char::is_control) {
            return Err("the Project name has control characters".to_owned());
        }
        self.icon = self
            .icon
            .map(|icon| icon.trim().to_owned())
            .filter(|icon| !icon.is_empty());
        if let Some(icon) = &self.icon {
            if !is_valid_icon_name(icon) {
                return Err(format!(
                    "invalid icon name `{icon}`: use 1 to 64 characters of a-z, 0-9 and `-`, \
                     not starting or ending with `-`"
                ));
            }
        }
        let mut bots = Vec::with_capacity(self.bots.len());
        for bot in std::mem::take(&mut self.bots) {
            if !bots.contains(&bot) {
                bots.push(bot);
            }
        }
        self.bots = bots;
        Ok(self)
    }
}

/// A Lucide icon name as `project.settings.toml` stores it: 1 to 64 characters of `a-z`, `0-9`
/// and `-`, not starting or ending with `-`.
pub fn is_valid_icon_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Context mount source declared in a project's `[[context]]` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextMountSpec {
    /// Local filesystem directory mounted into the sandbox (supports git worktrees).
    LocalDir {
        path: PathBuf,
        #[serde(default)]
        label: Option<String>,
    },
    /// Remote directory accessed over Vault-backed Core SSH/SFTP MCP tools.
    SshDir {
        host: String,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        user: Option<String>,
        path: String,
        credential: String,
    },
    /// Google Drive folder exposed via Core MCP tools and optional local cache mirror.
    GoogleDrive {
        folder_id: String,
        credential: String,
        #[serde(default)]
        cache_mirror: bool,
    },
    /// Linear team/project tracker exposed via Core MCP tools and optional cache mirror.
    Linear {
        team: String,
        #[serde(default)]
        project: Option<String>,
        credential: String,
        #[serde(default)]
        cache_mirror: bool,
    },
    /// Third-party or bundled connector plugin mount.
    Plugin {
        connector_id: String,
        #[serde(default = "default_empty_toml_table")]
        config: toml::Value,
        #[serde(default)]
        credential: Option<String>,
    },
}

/// Canonical manifest stored in a Bot's `bot.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotManifest {
    /// Optional explicit Bot ID; falls back to `bot_<slug>` derived from the workspace directory.
    #[serde(default)]
    pub id: Option<BotId>,
    /// Human-readable display name.
    pub name: String,
    /// Optional role summary shown in the World Graph and system context.
    #[serde(default)]
    pub role: Option<String>,
    /// Execution harness identifier (e.g. `"claude"`, `"codex"`, `"agy"`, `"api:anthropic/claude-sonnet-4-5"`).
    pub harness: String,
    /// Maximum concurrent background `task` + `automation` sessions (`chat` stays unblocked).
    #[serde(default = "default_max_concurrent_sessions")]
    pub max_concurrent_sessions: usize,
    /// Event triggers that spawn `automation` sessions on this Bot.
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    /// Names of Vault secrets this Bot is permitted to lease via placeholders.
    #[serde(default)]
    pub allowed_secrets: Vec<String>,
    /// How this Bot's CLI harness handles its own permission prompts inside the kernel sandbox.
    /// `None` uses the node default from Settings (full access unless changed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_mode: Option<CliMode>,
    /// Model the CLI harness runs (`claude --model`, `codex -m`, `agy --model`).
    /// `None` uses the CLI's own default. An `api:` harness names its model in `harness`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort of the CLI harness. `None` uses the CLI's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    /// The swarm's coordinator (Crewmate): it may give tasks to every Bot of the node and read
    /// their sessions (`bot.delegate_task`). Only the user sets it: `bot.toml` is hash-pinned,
    /// and `bot.create` never makes a coordinator.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coordinator: bool,
}

/// How much a CLI harness reasons before it answers (`claude --effort`, codex
/// `model_reasoning_effort`, `agy --effort`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    /// Every level, lowest first.
    pub const ALL: [Self; 5] = [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max];

    /// The name used in `bot.toml`, on the IPC wire and in the CLI flags.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// Parses `low` / `medium` / `high` / `xhigh` / `max`.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str() == raw.trim())
    }
}

/// How a CLI harness (`claude`, `codex`, `agy`) treats its own permission prompts.
///
/// The OS kernel sandbox (`nono` / Seatbelt / Landlock) is the security boundary for every CLI
/// turn. Inside it, the CLI runs with full access by default, because turns are headless and
/// cannot answer interactive permission prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliMode {
    /// Skip the CLI's own permission prompts and inner sandbox (only inside the kernel sandbox).
    #[default]
    FullAccess,
    /// Keep the CLI's default permission behavior (prompts may block or deny tool calls).
    CliDefault,
}

impl CliMode {
    /// The `snake_case` name used in `bot.toml`, `state.db`, and the Settings UI.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FullAccess => "full_access",
            Self::CliDefault => "cli_default",
        }
    }

    /// Parses `full_access` / `cli_default` (also accepts `-` instead of `_`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().replace('-', "_").as_str() {
            "full_access" => Some(Self::FullAccess),
            "cli_default" => Some(Self::CliDefault),
            _ => None,
        }
    }
}

/// Sleep/wake catch-up behavior for missed timer triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatchUpPolicy {
    /// Fire once upon wake if one or more scheduled occurrences were missed while asleep.
    #[default]
    RunOnceOnWake,
    /// Drop missed occurrences and wait for the next future occurrence.
    SkipMissed,
}

/// OS and runtime lifecycle events subscribed to by `environment` triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvEventKind {
    #[serde(alias = "app.started")]
    AppStarted,
    #[serde(alias = "screen.unlocked")]
    ScreenUnlocked,
    #[serde(alias = "screen.locked")]
    ScreenLocked,
    #[serde(alias = "node.online")]
    NodeOnline,
    #[serde(alias = "fs.changed")]
    FsChanged,
    #[serde(alias = "power.on_battery")]
    PowerOnBattery,
    #[serde(alias = "power.ac_connected")]
    PowerAcConnected,
}

/// Trigger specification declared in a Bot's `[[triggers]]` list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerSpec {
    /// Cron or fixed-interval timer trigger.
    Timer {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        cron: Option<String>,
        /// IANA time zone for `cron` (for example `"Europe/Berlin"`). Without it the cron
        /// expression runs in this machine's local time zone. Not valid with `interval_sec`.
        #[serde(default)]
        tz: Option<String>,
        #[serde(default)]
        interval_sec: Option<u64>,
        #[serde(default)]
        catch_up: CatchUpPolicy,
        action: TriggerAction,
    },
    /// OS / application lifecycle event trigger.
    Environment {
        #[serde(default)]
        id: Option<String>,
        event: EnvEventKind,
        #[serde(default)]
        cooldown_sec: Option<u64>,
        action: TriggerAction,
    },
    /// External connector event trigger (e.g. GitHub webhook, Slack socket).
    Integration {
        #[serde(default)]
        id: Option<String>,
        connector: String,
        event: String,
        #[serde(default)]
        filter: Option<serde_json::Value>,
        #[serde(default)]
        cooldown_sec: Option<u64>,
        action: TriggerAction,
    },
}

/// Action executed when a trigger fires.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TriggerAction {
    /// Start an `automation` session with the specified prompt.
    SessionPrompt { session_prompt: String },
    /// Run a deterministic workflow with optional structured parameters.
    Workflow {
        workflow: String,
        #[serde(default)]
        params: Option<serde_json::Value>,
    },
}

/// Scope of a persistent sandboxed browser profile (`Plan 13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserProfileScope {
    /// One persistent profile per Bot across Projects (default: accounts follow Bot identity).
    #[default]
    Bot,
    /// One shared persistent profile for all Bots attached to a Project.
    Project,
    /// Separate persistent profile per `(Bot, Project)` pair.
    BotProject,
    /// Clean ephemeral profile discarded when the session ends.
    Ephemeral,
}

impl BrowserProfileScope {
    /// Canonical `snake_case` name stored in SQLite and config files.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bot => "bot",
            Self::Project => "project",
            Self::BotProject => "bot_project",
            Self::Ephemeral => "ephemeral",
        }
    }

    /// Parses a stored scope name.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().replace('-', "_").as_str() {
            "bot" => Some(Self::Bot),
            "project" => Some(Self::Project),
            "bot_project" => Some(Self::BotProject),
            "ephemeral" => Some(Self::Ephemeral),
            _ => None,
        }
    }
}

/// Egress network policy for a sandboxed browser instance (`Plan 13`).
///
/// Both modes route through Core's Browser Egress Proxy, which resolves DNS in Core and
/// blocks RFC 1918, link-local / cloud metadata, and ungranted loopback addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserNetworkPolicy {
    /// Any public HTTP/HTTPS host is allowed; private/LAN/loopback hosts stay blocked unless
    /// explicitly granted (default, configurable in Settings).
    #[default]
    OpenPublic,
    /// Every host must be on the egress allowlist or explicitly approved by the user.
    ProxyAllowlist,
}

impl BrowserNetworkPolicy {
    /// Canonical `snake_case` name stored in SQLite and Settings.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenPublic => "open_public",
            Self::ProxyAllowlist => "proxy_allowlist",
        }
    }

    /// Parses a stored network policy name.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().replace('-', "_").as_str() {
            "open_public" => Some(Self::OpenPublic),
            "proxy_allowlist" => Some(Self::ProxyAllowlist),
            _ => None,
        }
    }
}

/// Which scoped browser secrets a browser instance may blindly autofill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSecretScope {
    Bot,
    Project,
    Global,
}

impl BrowserSecretScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bot => "bot",
            Self::Project => "project",
            Self::Global => "global",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "bot" => Some(Self::Bot),
            "project" => Some(Self::Project),
            "global" => Some(Self::Global),
            _ => None,
        }
    }
}

/// Effective browser configuration resolved from node Settings and optional Bot/Project overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserConfig {
    /// Whether sandboxed browser tools are enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Profile persistence scope (default: [`BrowserProfileScope::Bot`]).
    #[serde(default)]
    pub profile_scope: BrowserProfileScope,
    /// Network egress mode (default: [`BrowserNetworkPolicy::OpenPublic`]).
    #[serde(default)]
    pub network_policy: BrowserNetworkPolicy,
    /// Which secret scopes this browser may autofill.
    #[serde(default = "default_browser_secret_scopes")]
    pub secret_scopes: Vec<BrowserSecretScope>,
}

fn default_true() -> bool {
    true
}

fn default_browser_secret_scopes() -> Vec<BrowserSecretScope> {
    vec![
        BrowserSecretScope::Bot,
        BrowserSecretScope::Project,
        BrowserSecretScope::Global,
    ]
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            profile_scope: BrowserProfileScope::default(),
            network_policy: BrowserNetworkPolicy::default(),
            secret_scopes: default_browser_secret_scopes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn parse_exact_architecture_bot_toml() -> Result<()> {
        let raw = r#"
name = "Release-Guardian"
harness = "claude"                   # or "api:anthropic/claude-sonnet", "codex", etc.
max_concurrent_sessions = 4          # Caps background task + automation pool (chat stays unblocked)

[[triggers]]
kind = "timer"
cron = "0 9 * * 1-5"
action = { session_prompt = "Check overnight Linear blockers and post summary to group chat." }

[[triggers]]
kind = "environment"
event = "screen.unlocked"            # app.started | screen.unlocked | node.online | fs.changed
cooldown_sec = 1800
action = { session_prompt = "Summarize completed task and automation sessions while I was away." }

[[triggers]]
kind = "integration"
connector = "github"
event = "pull_request.merged"        # Outbound socket (Slack), HMAC webhook (Tailscale/LAN), or polling
action = { workflow = "post-merge-verify" }
"#;

        let manifest: BotManifest = toml::from_str(raw)?;
        assert_eq!(manifest.id, None);
        assert_eq!(manifest.name, "Release-Guardian");
        assert_eq!(manifest.harness, "claude");
        assert_eq!(manifest.max_concurrent_sessions, 4);
        assert_eq!(manifest.triggers.len(), 3);

        match &manifest.triggers[0] {
            TriggerSpec::Timer {
                cron,
                catch_up,
                action,
                ..
            } => {
                assert_eq!(cron.as_deref(), Some("0 9 * * 1-5"));
                assert_eq!(*catch_up, CatchUpPolicy::RunOnceOnWake);
                assert_eq!(
                    action,
                    &TriggerAction::SessionPrompt {
                        session_prompt:
                            "Check overnight Linear blockers and post summary to group chat."
                                .to_owned(),
                    }
                );
            }
            other => anyhow::bail!("expected Timer trigger, got {other:?}"),
        }

        match &manifest.triggers[1] {
            TriggerSpec::Environment {
                event,
                cooldown_sec,
                action,
                ..
            } => {
                assert_eq!(*event, EnvEventKind::ScreenUnlocked);
                assert_eq!(*cooldown_sec, Some(1800));
                assert_eq!(
                    action,
                    &TriggerAction::SessionPrompt {
                        session_prompt:
                            "Summarize completed task and automation sessions while I was away."
                                .to_owned(),
                    }
                );
            }
            other => anyhow::bail!("expected Environment trigger, got {other:?}"),
        }

        match &manifest.triggers[2] {
            TriggerSpec::Integration {
                connector,
                event,
                action,
                ..
            } => {
                assert_eq!(connector, "github");
                assert_eq!(event, "pull_request.merged");
                assert_eq!(
                    action,
                    &TriggerAction::Workflow {
                        workflow: "post-merge-verify".to_owned(),
                        params: None,
                    }
                );
            }
            other => anyhow::bail!("expected Integration trigger, got {other:?}"),
        }

        // JSON round-trip preserves structure cleanly.
        let json = serde_json::to_string(&manifest)?;
        let round_trip: BotManifest = serde_json::from_str(&json)?;
        assert_eq!(round_trip, manifest);
        Ok(())
    }

    #[test]
    fn parse_exact_architecture_project_toml() -> Result<()> {
        let raw = r#"
project_id = "proj_acme_billing"     # Shared across federated nodes participating in this project
name = "Acme Billing"                # An older key: ignored here, it lives in project.settings.toml

[[context]]
kind = "local_dir"
path = "."                           # Mounted into nono; supports per-task git worktrees

[[context]]
kind = "ssh_dir"
host = "staging.internal"
path = "/srv/billing"
credential = "{{BS_SECRET:staging_ssh}}" # Accessed via Vault-backed Core SSH/SFTP MCP tools

[[context]]
kind = "google_drive"
folder_id = "1AbCdEfGhIjKlMnOp"
credential = "{{BS_SECRET:gdrive_oauth}}" # Live Core MCP tools + optional context-cache/ mirror

[[context]]
kind = "linear"
team = "ACME"
credential = "{{BS_SECRET:linear_token}}"
"#;

        let manifest: ProjectConfig = toml::from_str(raw)?;
        assert_eq!(manifest.project_id, ProjectId::new("proj_acme_billing"));
        assert_eq!(manifest.context.len(), 4);

        assert_eq!(
            manifest.context[0],
            ContextMountSpec::LocalDir {
                path: PathBuf::from("."),
                label: None,
            }
        );
        assert_eq!(
            manifest.context[1],
            ContextMountSpec::SshDir {
                host: "staging.internal".to_owned(),
                port: None,
                user: None,
                path: "/srv/billing".to_owned(),
                credential: "{{BS_SECRET:staging_ssh}}".to_owned(),
            }
        );
        assert_eq!(
            manifest.context[2],
            ContextMountSpec::GoogleDrive {
                folder_id: "1AbCdEfGhIjKlMnOp".to_owned(),
                credential: "{{BS_SECRET:gdrive_oauth}}".to_owned(),
                cache_mirror: false,
            }
        );
        assert_eq!(
            manifest.context[3],
            ContextMountSpec::Linear {
                team: "ACME".to_owned(),
                project: None,
                credential: "{{BS_SECRET:linear_token}}".to_owned(),
                cache_mirror: false,
            }
        );

        let serialized = toml::to_string(&manifest)?;
        assert!(!serialized.contains("name"), "{serialized}");
        let reparsed: ProjectConfig = toml::from_str(&serialized)?;
        assert_eq!(reparsed, manifest);
        Ok(())
    }

    #[test]
    fn project_settings_parse_normalize_and_join_the_config() -> Result<()> {
        let raw = r#"
name = "  Acme Billing "
icon = " rocket "
bots = ["bot_main", "bot_reviewer", "bot_main"]
"#;
        let settings: ProjectSettings = toml::from_str(raw)?;
        let settings = settings.normalized().map_err(anyhow::Error::msg)?;
        assert_eq!(settings.name, "Acme Billing");
        assert_eq!(settings.icon.as_deref(), Some("rocket"));
        assert_eq!(
            settings.bots,
            vec![BotId::new("bot_main"), BotId::new("bot_reviewer")]
        );

        let config = ProjectConfig {
            project_id: ProjectId::new("proj_acme"),
            context: Vec::new(),
        };
        let manifest = ProjectManifest::from_parts(config.clone(), settings.clone());
        assert_eq!(manifest.config(), config);
        assert_eq!(manifest.settings(), settings);
        assert!(manifest.has_bot(&BotId::new("bot_reviewer")));

        let blank_icon = ProjectSettings {
            icon: Some("  ".to_owned()),
            ..settings.clone()
        };
        assert_eq!(
            blank_icon.normalized().map_err(anyhow::Error::msg)?.icon,
            None
        );
        for bad in [
            ProjectSettings::default(),
            ProjectSettings {
                name: "a\nb".to_owned(),
                ..settings.clone()
            },
            ProjectSettings {
                name: "x".repeat(MAX_PROJECT_NAME_LEN + 1),
                ..settings.clone()
            },
            ProjectSettings {
                icon: Some("Rocket".to_owned()),
                ..settings.clone()
            },
        ] {
            assert!(bad.clone().normalized().is_err(), "{bad:?}");
        }
        Ok(())
    }

    #[test]
    fn bot_manifest_defaults_and_workflow_params_work() -> Result<()> {
        let raw = r#"
name = "Builder"
harness = "api:anthropic/claude-sonnet-4-5"
allowed_secrets = ["github_token"]

[[triggers]]
kind = "environment"
event = "app.started"
action = { workflow = "boot-check", params = { strict = true, retries = 2 } }
"#;
        let manifest: BotManifest = toml::from_str(raw)?;
        assert_eq!(manifest.max_concurrent_sessions, 4);
        assert_eq!(manifest.allowed_secrets, vec!["github_token"]);

        match &manifest.triggers[0] {
            TriggerSpec::Environment { event, action, .. } => {
                assert_eq!(*event, EnvEventKind::AppStarted);
                assert_eq!(
                    action,
                    &TriggerAction::Workflow {
                        workflow: "boot-check".to_owned(),
                        params: Some(serde_json::json!({ "strict": true, "retries": 2 })),
                    }
                );
            }
            other => anyhow::bail!("expected Environment trigger, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn env_event_kind_accepts_both_dot_and_snake_case() -> Result<()> {
        let cases = [
            ("\"app.started\"", EnvEventKind::AppStarted),
            ("\"app_started\"", EnvEventKind::AppStarted),
            ("\"screen.unlocked\"", EnvEventKind::ScreenUnlocked),
            ("\"screen_unlocked\"", EnvEventKind::ScreenUnlocked),
            ("\"screen.locked\"", EnvEventKind::ScreenLocked),
            ("\"node.online\"", EnvEventKind::NodeOnline),
            ("\"fs.changed\"", EnvEventKind::FsChanged),
            ("\"power.on_battery\"", EnvEventKind::PowerOnBattery),
            ("\"power.ac_connected\"", EnvEventKind::PowerAcConnected),
        ];

        for (raw, expected) in cases {
            let parsed: EnvEventKind = serde_json::from_str(raw)?;
            assert_eq!(parsed, expected, "failed for {raw}");
        }
        Ok(())
    }

    #[test]
    fn plugin_context_mount_parses_with_default_or_custom_config() -> Result<()> {
        let raw = r#"
project_id = "proj_custom"

[[context]]
kind = "plugin"
connector_id = "notion"

[[context]]
kind = "plugin"
connector_id = "jira"
credential = "{{BS_SECRET:jira_token}}"
config = { base_url = "https://jira.example.com", max_pages = 10 }
"#;
        let manifest: ProjectConfig = toml::from_str(raw)?;
        assert_eq!(manifest.context.len(), 2);
        match &manifest.context[0] {
            ContextMountSpec::Plugin {
                connector_id,
                config,
                credential,
            } => {
                assert_eq!(connector_id, "notion");
                assert_eq!(config, &toml::Value::Table(Default::default()));
                assert_eq!(credential, &None);
            }
            other => anyhow::bail!("expected Plugin mount, got {other:?}"),
        }
        match &manifest.context[1] {
            ContextMountSpec::Plugin {
                connector_id,
                config,
                credential,
            } => {
                assert_eq!(connector_id, "jira");
                assert_eq!(credential.as_deref(), Some("{{BS_SECRET:jira_token}}"));
                assert_eq!(
                    config.get("base_url").and_then(|v| v.as_str()),
                    Some("https://jira.example.com")
                );
            }
            other => anyhow::bail!("expected Plugin mount, got {other:?}"),
        }
        Ok(())
    }
}
