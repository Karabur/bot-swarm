//! Shared agent runtime composition root for `bs-desktop` and `bs-headless`.
//!
//! Lives in its own crate because it depends on both `bs-core` (scheduler, World Graph,
//! group chat, approval gate) and `bs-harnesses` (agent runners) — neither of which may
//! depend on the other without inverting the layering (`bs-harnesses` is a pure execution
//! backend; `bs-core` is the orchestrator). Both apps already depend on every crate this one
//! uses, so the crate graph stays acyclic:
//!
//! `bs-proto ← bs-storage/bs-vault/bs-sandbox/bs-mcp ← bs-harnesses ← bs-runtime → bs-core`
//!
//! It provides:
//! - [`HarnessSessionExecutor`]: the production `SessionExecutor` (CLI harnesses inside the
//!   kernel sandbox, API harnesses through the vault HTTP client, cancel + live steer,
//!   streamed World Graph deltas, honest failures).
//! - [`CoreRuntimeMcpBackend`]: the Core MCP tools mapped onto Core services, served over the
//!   embedded Unix-socket MCP server.
//! - Startup recovery of sessions interrupted by a restart ([`AgentRuntime::start`]).
//! - [`ProjectContext`]: the `[[context]]` mounts of trusted Projects behind the `context.*`
//!   tools, with vault-backed credentials for remote mounts.
//! - Deterministic workflow runs ([`workflows`]): the executor runs the workflow engine for
//!   sessions bound to a workflow, and [`start_workflow_run`] starts one.
//! - Logic plugins ([`LogicPluginHost`]): approved plugin packages run in QuickJS; their
//!   tools join the Core MCP tools for the sessions their manifest allows, and reload after
//!   an approved change.
//! - Self-update ([`self_update`]): a Bot asks Core to build and install a commit of Bot
//!   Swarm; Core builds it in a sandbox and installs it only after the user approves the diff.
//! - [`ConfigTrustMonitor`]: watches pinned `bot.toml` / `project.toml` files and moves a
//!   Bot or Project to `PendingConfigTrust` when one changes outside Bot Swarm (`SEC-S2`).

pub mod access;
pub mod boot_state;
mod bot_secrets;
pub mod bots;
pub mod browser_tools;
pub mod config;
pub mod config_watch;
pub mod executor;
pub mod fs_watch;
pub mod helper_process;
pub mod integrations;
pub mod logic_plugins;
pub mod mcp_backend;
pub mod mcp_oauth;
pub mod mcp_servers;
mod package_reviewer;
pub mod project_context;
pub mod project_settings;
pub mod providers;
pub mod runtime;
pub mod sandbox_policy;
pub mod sandbox_tree;
pub mod secret_admin;
pub mod security_host;
pub mod self_update;
mod session_security;
pub mod session_tmp;
pub mod ssh_broker;
mod subagents;
pub mod telegram;
pub mod trigger_host;
mod turn_attachments;
mod workflow_tools;
pub mod workflows;

pub use bots::{
    bot_project_ids, create_bot_for, ensure_coordinator, BotCreateError, BotHost, CreateBotRequest,
    CreatedBot,
};
pub use config::{default_search_path, find_executable, RuntimeConfig, DEFAULT_STANDALONE_HARNESS};
pub use config_watch::{
    check_config_file, list_untrusted_config_files, ConfigFileTrust, ConfigTrustChange,
    ConfigTrustMonitor, ProjectRegistrar, UntrustedConfigFile,
};
pub use executor::{HarnessSessionExecutor, HARNESS_SESSION_EVENT_ROLE};
pub use logic_plugins::{LogicPluginHost, LogicPluginInfo, LogicPluginState, MAX_BUDGET_STRIKES};
pub use mcp_backend::CoreRuntimeMcpBackend;
pub use mcp_servers::{
    McpDeleteRequestPayload, McpRequestView, McpRevokeAuthRequestPayload, McpServerActionsView,
    McpServerManager, McpServerSummary, McpSetEnabledRequestPayload, McpUpdateRequestPayload,
    OAuthStartResult, SetMcpAuthInput, UpsertMcpServerInput,
};
pub use project_context::{
    ContextHit, ContextListOutcome, ContextMountsView, ContextReadOutcome, ContextSearchOutcome,
    ProjectContext, NOTES_MOUNT_ID,
};
pub use project_settings::{
    apply_project_settings, project_settings_path, save_project_settings,
    validate_project_settings, ProjectSettingsError,
};
pub use providers::{
    CliCredential, ModelCatalog, ModelCatalogStatus, ModelSource, ProviderAuth, ProviderAuthConfig,
    ProviderError, ProviderId, ProviderModelsStatus, ProviderStatus, SignInEvent, SignInMethod,
    SignInStep, StepSink,
};
pub use runtime::{
    agent_process_journal, shutdown_agents, AgentRuntime, ApiHarnessDeps, RuntimeDeps,
    SandboxChoice, ScrubberProvider,
};
pub use telegram::{
    telegram_bot_secret_name, TelegramAdapterSettings, TelegramApiClient, TelegramBotAccountView,
    TelegramBotLiveStatus, TelegramService, TelegramSettingsView, TelegramSetupLink,
    UpsertTelegramUserInput, AUDIT_TELEGRAM, TELEGRAM_BOT_SECRET_PREFIX, TELEGRAM_SETTINGS_KEY,
};
pub use workflows::{
    list_waiting_approvals, resolve_workflow_approval, start_workflow_run, StartedWorkflowRun,
    WorkflowApprovalItem, WorkflowRunError, WorkflowRunRequest, WorkflowSessionExecutor,
};
