//! `bot-swarm-daemon access ...`: answer access requests and manage grants on a headless node.
//!
//! The commands work on `state.db` directly, so they need no running daemon. A waiting Bot
//! sees the answer within a second, because it reads the same database. Every change records
//! an `audit_logs` row with actor `headless_cli`.

use crate::sandbox_cmd::HEADLESS_CLI_ACTOR;
use anyhow::{anyhow, bail, Context, Result};
use bs_runtime::access::{self, AccessGrantView, AccessRequestView};
use bs_runtime::sandbox_policy::SandboxPolicyPaths;
use bs_security::{AccessRequest, GrantScope};
use bs_storage::{AppPaths, StorageDb};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct AccessArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,
    #[command(subcommand)]
    pub command: AccessCommand,
}

/// How far an approval reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ApproveScope {
    /// This time only. Nothing is stored. A folder is stored for the session.
    Once,
    /// This session.
    Session,
    /// Every session of the Bot that asked.
    Bot,
    /// Every session in the project of the Bot that asked.
    Project,
    /// Every Bot on this node.
    Global,
}

impl From<ApproveScope> for GrantScope {
    fn from(scope: ApproveScope) -> Self {
        match scope {
            ApproveScope::Once => Self::Once,
            ApproveScope::Session => Self::Session,
            ApproveScope::Bot => Self::Bot,
            ApproveScope::Project => Self::Project,
            ApproveScope::Global => Self::Global,
        }
    }
}

/// How far a grant added by hand reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StoredScope {
    /// Every session of one Bot (`--id <bot id>`).
    Bot,
    /// Every session in one project (`--id <project id>`).
    Project,
    /// Every Bot on this node.
    Global,
}

impl From<StoredScope> for GrantScope {
    fn from(scope: StoredScope) -> Self {
        match scope {
            StoredScope::Bot => Self::Bot,
            StoredScope::Project => Self::Project,
            StoredScope::Global => Self::Global,
        }
    }
}

/// What `access grant` opens, and for whom.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("what").required(true).args(["folder", "host"])))]
pub struct GrantArgs {
    /// Folder to open for reading.
    #[arg(long)]
    pub folder: Option<PathBuf>,
    /// Also allow changes in the folder.
    #[arg(long, conflicts_with = "host")]
    pub write: bool,
    /// Network host to open (`example.com` or `*.example.com`). It covers every port.
    #[arg(long)]
    pub host: Option<String>,
    /// How far the grant reaches.
    #[arg(long, value_enum)]
    pub scope: StoredScope,
    /// Bot id or project id. Needed for the scopes `bot` and `project`.
    #[arg(long)]
    pub id: Option<String>,
}

/// Access request and grant commands.
#[derive(Debug, Subcommand)]
pub enum AccessCommand {
    /// Show the requests that wait for an answer, then the stored grants.
    List {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Allow a waiting request.
    Approve {
        request_id: String,
        /// How far the permission reaches.
        #[arg(long, value_enum)]
        scope: ApproveScope,
    },
    /// Refuse a waiting request.
    Deny { request_id: String },
    /// Add a grant by hand: `--folder <path> [--write]` or `--host <host>`.
    Grant(GrantArgs),
    /// Remove a stored grant.
    Revoke { grant_id: String },
}

/// Cleans a host name or a host pattern (`example.com`, `*.example.com`, `*`). Refuses text
/// that is not one, and a host with a port: the gateway asks per host, so an entry with a port
/// would never match.
pub(crate) fn clean_host_pattern(raw: &str) -> Result<String> {
    let text = raw.trim().to_ascii_lowercase();
    if text == "*" {
        return Ok(text);
    }
    let (prefix, name) = match text.strip_prefix("*.") {
        Some(rest) => ("*.", rest),
        None => ("", text.as_str()),
    };
    let name = name.trim_end_matches('.');
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'));
    if !plain {
        bail!(
            "`{}` is not a host name. Use a name such as `example.com` or `*.example.com`.",
            raw.trim()
        );
    }
    // One colon is `host:port`. More colons are an IPv6 address.
    if name.matches(':').count() == 1 {
        bail!("`{name}` has a port. Give the host name only; it covers every port.");
    }
    Ok(format!("{prefix}{name}"))
}

fn time_text(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|time| time.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| ms.to_string())
}

fn scope_names(scopes: &[GrantScope]) -> String {
    scopes
        .iter()
        .map(|scope| scope.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_request(out: &mut String, request: &AccessRequestView) {
    let mut who = Vec::new();
    if let Some(bot) = &request.bot_id {
        who.push(format!("Bot {bot}"));
    }
    if let Some(project) = &request.project_id {
        who.push(format!("project {project}"));
    }
    who.push(format!("session {}", request.session_id));
    let _ = writeln!(out, "  {}", request.id);
    let _ = writeln!(out, "    Asks:    {}", request.summary);
    let _ = writeln!(out, "    Who:     {}", who.join(", "));
    let _ = writeln!(out, "    Source:  {}", request.source);
    if !request.reason.is_empty() {
        // The Bot wrote this text. Core removed control characters when it stored the request.
        let _ = writeln!(
            out,
            "    Reason:  \"{}\" (the Bot's own words, not checked)",
            request.reason
        );
    }
    let _ = writeln!(out, "    Scopes:  {}", scope_names(&request.scopes));
    let _ = writeln!(out, "    Asked:   {}", time_text(request.created_at_ms));
}

fn write_grant(out: &mut String, grant: &AccessGrantView) {
    let owner = if grant.scope == GrantScope::Global {
        "global".to_owned()
    } else {
        format!("{} {}", grant.scope.as_str(), grant.scope_id)
    };
    let _ = writeln!(
        out,
        "  {}  [{owner}]  {}  (added {})",
        grant.id,
        grant.summary,
        time_text(grant.created_at_ms)
    );
}

fn text_error(message: String) -> anyhow::Error {
    anyhow!(message)
}

/// Runs an `access` subcommand on `db` and returns the text to print.
pub async fn access_command_output(
    db: &StorageDb,
    policy_paths: &SandboxPolicyPaths,
    command: AccessCommand,
) -> Result<String> {
    match command {
        AccessCommand::List { json } => {
            let view = access::load_access_view(db).await?;
            if json {
                return Ok(serde_json::to_string_pretty(&view)?);
            }
            let mut out = String::from("Requests that wait for an answer:\n");
            if view.pending.is_empty() {
                out.push_str("  (none)\n");
            }
            for request in &view.pending {
                write_request(&mut out, request);
            }
            out.push_str("\nGrants:\n");
            if view.grants.is_empty() {
                out.push_str("  (none)\n");
            }
            for grant in &view.grants {
                write_grant(&mut out, grant);
            }
            Ok(out.trim_end().to_owned())
        }
        AccessCommand::Approve { request_id, scope } => {
            let request =
                access::resolve_request(db, &request_id, true, scope.into(), HEADLESS_CLI_ACTOR)
                    .await
                    .map_err(text_error)?;
            // A folder that is allowed "once" is stored for the session, so name the real scope.
            let stored = request.grant_scope.as_deref().unwrap_or("once");
            Ok(format!("Allowed ({stored}): {}", request.summary))
        }
        AccessCommand::Deny { request_id } => {
            let request = access::resolve_request(
                db,
                &request_id,
                false,
                GrantScope::Once,
                HEADLESS_CLI_ACTOR,
            )
            .await
            .map_err(text_error)?;
            Ok(format!("Denied: {}", request.summary))
        }
        AccessCommand::Grant(args) => {
            let what = match (args.folder, args.host) {
                (Some(folder), None) => AccessRequest::Path {
                    // A relative path counts from the current directory, as in any shell command.
                    path: std::path::absolute(&folder)
                        .with_context(|| format!("cannot resolve `{}`", folder.display()))?,
                    write: args.write,
                },
                (None, Some(host)) => AccessRequest::NetworkHost {
                    host: clean_host_pattern(&host)?,
                    port: None,
                },
                _ => bail!("give either `--folder <path>` or `--host <host>`"),
            };
            let scope = GrantScope::from(args.scope);
            let scope_id = args.id.unwrap_or_default();
            if scope != GrantScope::Global && scope_id.trim().is_empty() {
                bail!(
                    "the scope `{}` needs `--id <{} id>`",
                    scope.as_str(),
                    scope.as_str()
                );
            }
            let grant =
                access::add_grant(db, policy_paths, what, scope, &scope_id, HEADLESS_CLI_ACTOR)
                    .await
                    .map_err(text_error)?;
            let mut out = String::from("Added grant:\n");
            write_grant(&mut out, &grant);
            Ok(out.trim_end().to_owned())
        }
        AccessCommand::Revoke { grant_id } => {
            if !access::revoke_grant(db, &grant_id, HEADLESS_CLI_ACTOR)
                .await
                .map_err(text_error)?
            {
                bail!("no grant has the id `{grant_id}`");
            }
            Ok(format!("Removed grant {grant_id}"))
        }
    }
}

/// Runs an `access` subcommand against the Bot Swarm home `home` and prints the result.
pub async fn run_access_command(home: &Path, command: AccessCommand) -> Result<()> {
    let paths = AppPaths::new(home);
    let db = StorageDb::open_and_migrate(paths.state_db_path())
        .await
        .with_context(|| format!("cannot open {}", paths.state_db_path().display()))?;
    let policy_paths = SandboxPolicyPaths::for_app_paths(&paths);
    println!(
        "{}",
        access_command_output(&db, &policy_paths, command).await?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{HeadlessCli, HeadlessCommand};
    use bs_proto::{BotId, ProjectId, SessionId};
    use bs_runtime::access::{
        request_access, AccessOutcome, AccessSubject, AUDIT_ACCESS_APPROVE, AUDIT_ACCESS_DENY,
        AUDIT_ACCESS_REVOKE, SOURCE_BOT,
    };
    use clap::Parser;
    use std::time::Duration;

    fn parse(args: &[&str]) -> std::result::Result<AccessCommand, clap::Error> {
        let mut argv = vec!["bot-swarm-daemon", "access"];
        argv.extend_from_slice(args);
        match HeadlessCli::try_parse_from(argv)?.command {
            HeadlessCommand::Access(access) => Ok(access.command),
            other => panic!("expected the access command, got {other:?}"),
        }
    }

    #[test]
    fn the_access_arguments_parse() -> Result<()> {
        assert!(matches!(
            parse(&["list"])?,
            AccessCommand::List { json: false }
        ));
        assert!(matches!(
            parse(&["list", "--json"])?,
            AccessCommand::List { json: true }
        ));

        for (text, scope) in [
            ("once", ApproveScope::Once),
            ("session", ApproveScope::Session),
            ("bot", ApproveScope::Bot),
            ("project", ApproveScope::Project),
            ("global", ApproveScope::Global),
        ] {
            match parse(&["approve", "req_1", "--scope", text])? {
                AccessCommand::Approve {
                    request_id,
                    scope: parsed,
                } => {
                    assert_eq!(request_id, "req_1");
                    assert_eq!(parsed, scope);
                    assert_eq!(GrantScope::from(parsed).as_str(), text);
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(parse(&["approve", "req_1"]).is_err(), "the scope is needed");
        assert!(parse(&["approve", "req_1", "--scope", "forever"]).is_err());
        assert!(parse(&["approve", "--scope", "bot"]).is_err());
        assert!(
            matches!(parse(&["deny", "req_2"])?, AccessCommand::Deny { request_id } if request_id == "req_2")
        );
        assert!(
            matches!(parse(&["revoke", "grant_3"])?, AccessCommand::Revoke { grant_id } if grant_id == "grant_3")
        );

        match parse(&[
            "grant", "--folder", "/data", "--write", "--scope", "project", "--id", "proj_app",
        ])? {
            AccessCommand::Grant(args) => {
                assert_eq!(args.folder, Some(PathBuf::from("/data")));
                assert!(args.write);
                assert_eq!(args.host, None);
                assert_eq!(args.scope, StoredScope::Project);
                assert_eq!(args.id.as_deref(), Some("proj_app"));
            }
            other => panic!("{other:?}"),
        }
        match parse(&["grant", "--host", "example.com", "--scope", "global"])? {
            AccessCommand::Grant(args) => {
                assert_eq!(args.host.as_deref(), Some("example.com"));
                assert!(!args.write);
                assert_eq!(args.scope, StoredScope::Global);
                assert_eq!(args.id, None);
            }
            other => panic!("{other:?}"),
        }
        for bad in [
            // Neither a folder nor a host, or both.
            vec!["grant", "--scope", "global"],
            vec![
                "grant", "--folder", "/data", "--host", "a.com", "--scope", "global",
            ],
            // `--write` belongs to a folder.
            vec!["grant", "--host", "a.com", "--write", "--scope", "global"],
            // A grant added by hand is never for one session, and the scope is needed.
            vec!["grant", "--host", "a.com", "--scope", "session"],
            vec!["grant", "--host", "a.com"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }

        // `--home` works after the subcommand too.
        let cli = HeadlessCli::try_parse_from([
            "bot-swarm-daemon",
            "access",
            "list",
            "--home",
            "/srv/bot-swarm",
        ])?;
        assert!(matches!(
            cli.command,
            HeadlessCommand::Access(AccessArgs { home: Some(home), .. }) if home == Path::new("/srv/bot-swarm")
        ));
        Ok(())
    }

    fn policy(tmp: &Path) -> SandboxPolicyPaths {
        SandboxPolicyPaths {
            user_home: Some(tmp.join("home")),
            bot_swarm_home: tmp.join("home").join(".bot-swarm"),
        }
    }

    /// Raises a request as a Bot does. Nobody answers, so it stays pending.
    async fn ask(db: &StorageDb, policy: &SandboxPolicyPaths, host: &str) -> Result<String> {
        let subject = AccessSubject {
            session_id: SessionId::new("sess_1"),
            bot_id: Some(BotId::new("bot_main")),
            project_id: Some(ProjectId::new("proj_app")),
            interactive: true,
            cancel: None,
        };
        let request = AccessRequest::NetworkHost {
            host: host.to_owned(),
            port: None,
        };
        match request_access(
            db,
            None,
            policy,
            &subject,
            request,
            "I need the API",
            SOURCE_BOT,
            Duration::ZERO,
        )
        .await
        {
            AccessOutcome::Pending { request_id } => Ok(request_id),
            other => bail!("expected a pending request, got {other:?}"),
        }
    }

    async fn actors(db: &StorageDb, action_kind: &str) -> Result<Vec<String>> {
        Ok(db
            .audit()
            .list_audit_logs(None, Some(action_kind))
            .await?
            .into_iter()
            .map(|row| row.actor)
            .collect())
    }

    #[tokio::test]
    async fn a_request_is_approved_against_the_database() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = StorageDb::open_in_memory().await?;
        let policy = policy(tmp.path());
        let request_id = ask(&db, &policy, "api.example.com").await?;
        let refused_id = ask(&db, &policy, "tracker.example.org").await?;

        let listed =
            access_command_output(&db, &policy, AccessCommand::List { json: false }).await?;
        for expected in [
            request_id.as_str(),
            "Asks:    Connect to api.example.com",
            "Who:     Bot bot_main, project proj_app, session sess_1",
            "Reason:  \"I need the API\" (the Bot's own words, not checked)",
            "Scopes:  once, session, bot, project, global",
            "Grants:\n  (none)",
        ] {
            assert!(listed.contains(expected), "{expected}\n---\n{listed}");
        }

        let approved = access_command_output(
            &db,
            &policy,
            AccessCommand::Approve {
                request_id: request_id.clone(),
                scope: ApproveScope::Bot,
            },
        )
        .await?;
        assert_eq!(approved, "Allowed (bot): Connect to api.example.com");
        let denied = access_command_output(
            &db,
            &policy,
            AccessCommand::Deny {
                request_id: refused_id,
            },
        )
        .await?;
        assert_eq!(denied, "Denied: Connect to tracker.example.org");

        // The grant is stored for the Bot, and the request no longer waits.
        let view = access::load_access_view(&db).await?;
        assert!(view.pending.is_empty());
        assert_eq!(view.grants.len(), 1);
        assert_eq!(
            (view.grants[0].scope, view.grants[0].scope_id.as_str()),
            (GrantScope::Bot, "bot_main")
        );
        // The Bot that waits gets the answer from the same database.
        assert_eq!(
            access::request_status(&db, &request_id)
                .await
                .map_err(text_error)?,
            AccessOutcome::Granted {
                scope: GrantScope::Bot,
                already_granted: false
            }
        );

        // A second answer and an unknown id are errors.
        let again = access_command_output(
            &db,
            &policy,
            AccessCommand::Approve {
                request_id,
                scope: ApproveScope::Global,
            },
        )
        .await;
        assert!(again.is_err());
        assert!(access_command_output(
            &db,
            &policy,
            AccessCommand::Deny {
                request_id: "no_such_request".to_owned()
            }
        )
        .await
        .is_err());

        assert_eq!(
            actors(&db, AUDIT_ACCESS_APPROVE).await?,
            vec![HEADLESS_CLI_ACTOR]
        );
        assert_eq!(
            actors(&db, AUDIT_ACCESS_DENY).await?,
            vec![HEADLESS_CLI_ACTOR]
        );
        Ok(())
    }

    #[tokio::test]
    async fn grants_are_added_listed_and_removed() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = StorageDb::open_in_memory().await?;
        let policy = policy(tmp.path());
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(tmp.path().join("home").join(".ssh"))?;
        let grant = |folder: Option<&Path>, host: Option<&str>, scope, id: Option<&str>| {
            AccessCommand::Grant(GrantArgs {
                folder: folder.map(Path::to_path_buf),
                write: folder.is_some(),
                host: host.map(ToOwned::to_owned),
                scope,
                id: id.map(ToOwned::to_owned),
            })
        };

        let added = access_command_output(
            &db,
            &policy,
            grant(Some(&data), None, StoredScope::Project, Some("proj_app")),
        )
        .await?;
        assert!(added.contains("[project proj_app]  Read and change files in "));
        let added = access_command_output(
            &db,
            &policy,
            grant(None, Some(" *.Example.com "), StoredScope::Global, None),
        )
        .await?;
        assert!(added.contains("[global]  Connect to *.example.com"));

        for refused in [
            // A Bot or project scope needs an id.
            grant(None, Some("a.com"), StoredScope::Bot, None),
            // Not a host name, and a host with a port.
            grant(None, Some("https://a.com/x"), StoredScope::Global, None),
            grant(None, Some("a.com:443"), StoredScope::Global, None),
            // The deny list wins.
            grant(
                Some(&tmp.path().join("home").join(".ssh")),
                None,
                StoredScope::Global,
                None,
            ),
        ] {
            let shown = format!("{refused:?}");
            assert!(
                access_command_output(&db, &policy, refused).await.is_err(),
                "{shown}"
            );
        }

        let view = access::load_access_view(&db).await?;
        assert_eq!(view.grants.len(), 2);
        let json = access_command_output(&db, &policy, AccessCommand::List { json: true }).await?;
        let parsed: serde_json::Value = serde_json::from_str(&json)?;
        assert_eq!(parsed["grants"].as_array().map(Vec::len), Some(2));

        let grant_id = view.grants[0].id.clone();
        let removed = access_command_output(
            &db,
            &policy,
            AccessCommand::Revoke {
                grant_id: grant_id.clone(),
            },
        )
        .await?;
        assert_eq!(removed, format!("Removed grant {grant_id}"));
        assert!(
            access_command_output(&db, &policy, AccessCommand::Revoke { grant_id })
                .await
                .is_err()
        );
        assert_eq!(
            actors(&db, AUDIT_ACCESS_REVOKE).await?,
            vec![HEADLESS_CLI_ACTOR]
        );
        Ok(())
    }
}
