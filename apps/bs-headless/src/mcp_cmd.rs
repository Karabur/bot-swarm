//! `bot-swarm-daemon mcp ...`: manage external MCP servers (`global` / `project` / `bot`),
//! inspect actions, invoke commands, and answer pending Bot MCP requests.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use bs_runtime::{McpServerManager, UpsertMcpServerInput};
use bs_storage::{
    AppPaths, McpAuthMetadata, McpTransportConfig, StorageDb, MCP_AUTH_API_KEY,
    MCP_AUTH_BEARER_TOKEN, MCP_AUTH_HEADERS, MCP_AUTH_NONE, MCP_AUTH_OAUTH2,
};
use clap::{Args, Subcommand, ValueEnum};

use crate::sandbox_cmd::HEADLESS_CLI_ACTOR;

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: McpCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpScopeArg {
    Global,
    Project,
    Bot,
}

impl McpScopeArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Bot => "bot",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpAuthArg {
    None,
    #[value(name = "bearer_token", alias = "bearer")]
    BearerToken,
    #[value(name = "api_key", alias = "api-key")]
    ApiKey,
    Headers,
    #[value(name = "oauth2", alias = "oauth")]
    OAuth2,
}

impl McpAuthArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => MCP_AUTH_NONE,
            Self::BearerToken => MCP_AUTH_BEARER_TOKEN,
            Self::ApiKey => MCP_AUTH_API_KEY,
            Self::Headers => MCP_AUTH_HEADERS,
            Self::OAuth2 => MCP_AUTH_OAUTH2,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// List configured managed MCP servers.
    List {
        #[arg(long, value_enum)]
        scope: Option<McpScopeArg>,
        #[arg(long)]
        json: bool,
    },
    /// Add a new managed MCP server (`http` or `stdio`) at `global`, `project`, or `bot` scope.
    Add {
        /// Short slug identifier (e.g. `linear`, `github`, `postgres`).
        #[arg(long)]
        name: String,
        #[arg(long)]
        display_name: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long, value_enum, default_value_t = McpScopeArg::Global)]
        scope: McpScopeArg,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        bot: Option<String>,
        /// HTTP/HTTPS endpoint URL (mutually exclusive with `--command`).
        #[arg(long, conflicts_with = "command")]
        url: Option<String>,
        /// Local executable command for a `stdio` MCP server.
        #[arg(long)]
        command: Option<String>,
        /// Arguments for a `stdio` command (repeatable).
        #[arg(long = "arg")]
        args: Vec<String>,
        /// Working directory for a `stdio` command.
        #[arg(long)]
        cwd: Option<String>,
        /// Non-secret environment variable `KEY=VALUE` for a `stdio` server (repeatable).
        #[arg(long = "env")]
        env: Vec<String>,
        #[arg(long, value_enum, default_value_t = McpAuthArg::None)]
        auth: McpAuthArg,
        /// Custom header name when `--auth api_key`.
        #[arg(long)]
        header_name: Option<String>,
    },
    /// Remove a managed MCP server by server_id or slug name.
    Remove { server: String },
    /// Enable a managed MCP server.
    Enable { server: String },
    /// Disable a managed MCP server.
    Disable { server: String },
    /// Connect to a managed MCP server and list its tools, resources, and prompts.
    Actions {
        server: String,
        #[arg(long)]
        json: bool,
    },
    /// Run a tool, resource read, or prompt get on a managed MCP server.
    Call {
        server: String,
        action: String,
        #[arg(long, default_value = "tool")]
        kind: String,
        #[arg(long, default_value = "{}")]
        args: String,
    },
    /// List pending Bot MCP management and authorization requests.
    Requests {
        #[arg(long)]
        json: bool,
    },
    /// Approve a pending Bot MCP request.
    Approve {
        request_id: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Deny a pending Bot MCP request.
    Deny {
        request_id: String,
        #[arg(long)]
        note: Option<String>,
    },
}

fn parse_kv_pairs(pairs: &[String]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for raw in pairs {
        let Some((k, v)) = raw.split_once('=') else {
            bail!("invalid KEY=VALUE pair `{raw}`");
        };
        let key = k.trim();
        if key.is_empty() {
            bail!("empty key in `{raw}`");
        }
        out.insert(key.to_owned(), v.to_owned());
    }
    Ok(out)
}

async fn resolve_server_id(db: &StorageDb, server_ref: &str) -> Result<String> {
    let all = db.mcp_servers().list_all_servers().await?;
    if let Some(exact) = all.iter().find(|s| s.server_id == server_ref) {
        return Ok(exact.server_id.clone());
    }
    let lower = server_ref.trim().to_ascii_lowercase();
    let matches: Vec<_> = all.into_iter().filter(|s| s.name == lower).collect();
    match matches.len() {
        0 => bail!("no MCP server matches `{server_ref}`"),
        1 => Ok(matches[0].server_id.clone()),
        _ => bail!(
            "multiple MCP servers are named `{server_ref}` across scopes; pass the exact server_id"
        ),
    }
}

pub async fn mcp_command_output(db: &StorageDb, command: McpCommand) -> Result<String> {
    let mgr = McpServerManager::new(db.clone(), None);
    let output = match command {
        McpCommand::List { scope, json } => {
            let mut servers = mgr.list_all_servers().await.map_err(anyhow::Error::msg)?;
            if let Some(sc) = scope {
                servers.retain(|s| s.scope == sc.as_str());
            }
            if json {
                serde_json::to_string_pretty(&servers)?
            } else if servers.is_empty() {
                "No managed MCP servers configured.".to_owned()
            } else {
                let mut out = String::new();
                for s in servers {
                    let target = match &s.transport {
                        McpTransportConfig::Http { url, .. } => format!("http:{url}"),
                        McpTransportConfig::Stdio { command, args, .. } => {
                            if args.is_empty() {
                                format!("stdio:{command}")
                            } else {
                                format!("stdio:{command} {}", args.join(" "))
                            }
                        }
                    };
                    let scope_tag = match s.scope.as_str() {
                        "project" => format!("project:{}", s.project_id.as_deref().unwrap_or("?")),
                        "bot" => format!("bot:{}", s.bot_id.as_deref().unwrap_or("?")),
                        other => other.to_owned(),
                    };
                    let state = if s.enabled { "enabled" } else { "disabled" };
                    let _ = writeln!(
                        out,
                        "{}  {}  [{}]  {}  auth={}  {}",
                        s.server_id, s.name, scope_tag, state, s.auth_status, target
                    );
                }
                out.trim_end().to_owned()
            }
        }
        McpCommand::Add {
            name,
            display_name,
            description,
            scope,
            project,
            bot,
            url,
            command,
            args,
            cwd,
            env,
            auth,
            header_name,
        } => {
            let transport = match (url, command) {
                (Some(url), None) => McpTransportConfig::Http {
                    url,
                    headers: BTreeMap::new(),
                },
                (None, Some(command)) => McpTransportConfig::Stdio {
                    command,
                    args,
                    cwd,
                    env: parse_kv_pairs(&env)?,
                    secret_env_keys: Vec::new(),
                },
                _ => bail!("specify either `--url <url>` or `--command <cmd>`"),
            };
            let created = mgr
                .upsert_server(
                    UpsertMcpServerInput {
                        server_id: None,
                        name,
                        display_name,
                        description,
                        scope: scope.as_str().to_owned(),
                        project_id: project,
                        bot_id: bot,
                        transport,
                        auth_kind: auth.as_str().to_owned(),
                        auth_metadata: McpAuthMetadata {
                            header_name,
                            ..McpAuthMetadata::default()
                        },
                        enabled: true,
                    },
                    HEADLESS_CLI_ACTOR,
                )
                .await
                .map_err(anyhow::Error::msg)?;
            format!(
                "Added MCP server `{}` ({}, scope={}).",
                created.name, created.server_id, created.scope
            )
        }
        McpCommand::Remove { server } => {
            let sid = resolve_server_id(db, &server).await?;
            mgr.delete_server(&sid, HEADLESS_CLI_ACTOR)
                .await
                .map_err(anyhow::Error::msg)?;
            format!("Removed MCP server `{sid}`.")
        }
        McpCommand::Enable { server } => {
            let sid = resolve_server_id(db, &server).await?;
            mgr.set_enabled(&sid, true, HEADLESS_CLI_ACTOR)
                .await
                .map_err(anyhow::Error::msg)?;
            format!("Enabled MCP server `{sid}`.")
        }
        McpCommand::Disable { server } => {
            let sid = resolve_server_id(db, &server).await?;
            mgr.set_enabled(&sid, false, HEADLESS_CLI_ACTOR)
                .await
                .map_err(anyhow::Error::msg)?;
            format!("Disabled MCP server `{sid}`.")
        }
        McpCommand::Actions { server, json } => {
            let sid = resolve_server_id(db, &server).await?;
            let view = mgr
                .inspect_server_actions(&sid, true)
                .await
                .map_err(anyhow::Error::msg)?;
            if json {
                serde_json::to_string_pretty(&view)?
            } else {
                let mut out = format!(
                    "Server `{}` ({}) — {} tools, {} resources, {} prompts",
                    view.name,
                    view.server_id,
                    view.actions.tools.len(),
                    view.actions.resources.len(),
                    view.actions.prompts.len()
                );
                for t in &view.actions.tools {
                    let _ = write!(out, "\n  [tool] {} — {}", t.name, t.description);
                }
                for r in &view.actions.resources {
                    let _ = write!(out, "\n  [resource] {} ({})", r.name, r.uri);
                }
                for p in &view.actions.prompts {
                    let _ = write!(
                        out,
                        "\n  [prompt] {} — {}",
                        p.name,
                        p.description.as_deref().unwrap_or("")
                    );
                }
                out
            }
        }
        McpCommand::Call {
            server,
            action,
            kind,
            args,
        } => {
            let sid = resolve_server_id(db, &server).await?;
            let rec = db
                .mcp_servers()
                .get_server(&sid)
                .await?
                .with_context(|| format!("MCP server `{sid}` not found"))?;
            let parsed_args: serde_json::Value =
                serde_json::from_str(&args).context("`--args` must be valid JSON")?;
            let res = mgr
                .execute_action(&rec, &kind, &action, parsed_args)
                .await
                .map_err(anyhow::Error::msg)?;
            serde_json::to_string_pretty(&res)?
        }
        McpCommand::Requests { json } => {
            let pending = mgr
                .list_pending_requests()
                .await
                .map_err(anyhow::Error::msg)?;
            if json {
                serde_json::to_string_pretty(&pending)?
            } else if pending.is_empty() {
                "No pending MCP requests.".to_owned()
            } else {
                let mut out = String::new();
                for r in pending {
                    let _ = writeln!(
                        out,
                        "{}  {}  {}  [{}]  reason={}",
                        r.request_id, r.kind, r.server_name, r.scope, r.reason
                    );
                }
                out.trim_end().to_owned()
            }
        }
        McpCommand::Approve { request_id, note } => {
            let view = mgr
                .approve_request(&request_id, None, note, HEADLESS_CLI_ACTOR)
                .await
                .map_err(anyhow::Error::msg)?;
            format!(
                "Approved MCP {} request `{}` for `{}`.",
                view.kind, view.request_id, view.server_name
            )
        }
        McpCommand::Deny { request_id, note } => {
            let view = mgr
                .deny_request(&request_id, note, HEADLESS_CLI_ACTOR)
                .await
                .map_err(anyhow::Error::msg)?;
            format!(
                "Denied MCP {} request `{}` for `{}`.",
                view.kind, view.request_id, view.server_name
            )
        }
    };
    mgr.shutdown_all().await;
    Ok(output)
}

pub async fn run_mcp_command(home: &Path, command: McpCommand) -> Result<()> {
    let paths = AppPaths::new(home.to_path_buf());
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let out = mcp_command_output(&db, command).await?;
    println!("{out}");
    Ok(())
}
