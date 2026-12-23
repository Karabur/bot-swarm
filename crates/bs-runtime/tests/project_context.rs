//! Project context (`T4.4`–`T4.6`) through the production Core MCP backend: `[[context]]`
//! mounts of trusted Projects, scoped to the caller's Project, policy-checked, with vault-backed
//! credentials for remote mounts and scrubbed results.

use anyhow::{anyhow, Result};
use bs_core::{MockSshTransport, RuleMockPolicyGate, WorldHub};
use bs_mcp::{dispatch_tool_call, CallToolParams, CallToolResult, McpContent, McpSessionPrincipal};
use bs_proto::{
    BotId, NodeId, PolicyAction, PolicyDecision, PolicyGate, ProjectId, ProjectManifest, SessionId,
    SessionKind, TriggerProvenance,
};
use bs_runtime::{
    AgentRuntime, ProviderAuth, ProviderAuthConfig, RuntimeConfig, RuntimeDeps, SandboxChoice,
};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{
    AppPaths, ConfigTrustVerifier, ProjectRecord, StorageDb, StoredTrustStatus, VaultSecretRecord,
};
use bs_vault::{
    HttpBoxFuture, HttpExchangeTransport, InMemorySecretStore, RawHttpResponse,
    ResolvedHttpRequest, SecretScrubber, SecretStore, VaultError,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const GDRIVE_TOKEN: &str = "ya29.gdrive_REAL_oauth_token_123456";
const LINEAR_KEY: &str = "lin_api_REAL_linear_key_987654";
const SSH_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nREALkeyMATERIAL0123456789\n";
/// Secret that the test policy refuses to lease.
const BLOCKED_SECRET: &str = "blocked_secret";

struct Env {
    tmp: tempfile::TempDir,
    db: StorageDb,
    store: Arc<dyn SecretStore>,
    policy: Arc<dyn PolicyGate>,
    runtime: AgentRuntime,
}

async fn start_env() -> Result<Env> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    // Allows everything except leasing `blocked_secret`.
    let policy: Arc<dyn PolicyGate> = Arc::new(RuleMockPolicyGate::new(db.clone()).with_rule(
        |_, action| match action {
            PolicyAction::SecretLeaseRequest { secret_name, .. }
                if secret_name == BLOCKED_SECRET =>
            {
                Some(PolicyDecision::Deny {
                    reason: "test policy".to_owned(),
                })
            }
            _ => None,
        },
    ));
    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let providers = Arc::new(ProviderAuth::new(
        ProviderAuthConfig::new(paths.home_dir(), Vec::new()),
        Arc::clone(&store),
    ));
    let config = RuntimeConfig {
        bot_swarm_home: paths.home_dir().to_path_buf(),
        user_home: Some(tmp.path().join("home")),
        mcp_socket_path: None,
        bot_swarm_bin: PathBuf::from("/bin/echo"),
        search_path: Vec::new(),
        default_harness: "cli:claude".to_owned(),
        mcp_config_dir: tmp.path().join("mcpcfg"),
        session_tmp_root: tmp.path().join("sess"),
    };
    let runtime = AgentRuntime::new(
        config,
        RuntimeDeps {
            node_id,
            db: db.clone(),
            world_hub,
            policy_gate: Arc::clone(&policy),
            // The runtime-wide scrubber knows nothing here: the mounts must scrub on their own.
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            api: None,
            runner_override: None,
            providers: Some(providers),
        },
    );
    Ok(Env {
        tmp,
        db,
        store,
        policy,
        runtime,
    })
}

/// Writes `<root>/.bot-swarm/project.toml`, trusts it, and registers the Project.
async fn add_project(env: &Env, root: &Path, id: &str, context_toml: &str) -> Result<PathBuf> {
    let anchor = root.join(".bot-swarm");
    std::fs::create_dir_all(&anchor)?;
    let raw = format!("project_id = \"{id}\"\nname = \"{id}\"\n\n{context_toml}");
    let manifest: ProjectManifest = toml::from_str(&raw)?;
    let project_toml = anchor.join("project.toml");
    std::fs::write(&project_toml, raw)?;
    ConfigTrustVerifier::trust_file(&env.db, &project_toml, "user").await?;
    env.db
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: ProjectId::new(id),
            name: id.to_owned(),
            anchor_path: anchor.to_string_lossy().into_owned(),
            repo_path: Some(root.to_string_lossy().into_owned()),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    Ok(project_toml)
}

fn principal(project: &str) -> McpSessionPrincipal {
    McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: Some(ProjectId::new(project)),
        bot_id: Some(BotId::new("bot_main")),
        session_id: SessionId::new_ulid(),
        session_kind: SessionKind::Chat,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    }
}

async fn call(
    env: &Env,
    principal: &McpSessionPrincipal,
    tool: &str,
    args: Value,
) -> Result<CallToolResult> {
    let backend = env.runtime.mcp_backend();
    Ok(dispatch_tool_call(
        backend.as_ref(),
        env.policy.as_ref(),
        principal,
        CallToolParams {
            name: tool.to_owned(),
            arguments: args,
            meta: None,
        },
    )
    .await?)
}

fn text_of(res: &CallToolResult) -> String {
    res.content
        .iter()
        .map(|item| match item {
            McpContent::Text { text } => text.as_str(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The JSON of a successful tool result.
fn ok_json(res: &CallToolResult) -> Result<Value> {
    if res.is_error {
        return Err(anyhow!("tool failed: {}", text_of(res)));
    }
    Ok(serde_json::from_str(&text_of(res))?)
}

/// The error text of a failed tool result.
fn err_text(res: &CallToolResult) -> Result<String> {
    if !res.is_error {
        return Err(anyhow!("tool should have failed: {}", text_of(res)));
    }
    Ok(text_of(res))
}

#[tokio::test]
async fn local_dir_mount_lists_searches_reads_and_writes_notes_inside_its_project() -> Result<()> {
    let env = start_env().await?;
    let repo_a = env.tmp.path().join("repo_a");
    std::fs::create_dir_all(repo_a.join("src"))?;
    std::fs::write(
        repo_a.join("README.md"),
        "# Billing\nThe ledger uses SQLite WAL mode.\nline three\n",
    )?;
    std::fs::write(repo_a.join("src/lib.rs"), "pub fn ledger() {}\n")?;
    std::fs::write(env.tmp.path().join("outside.txt"), "OUTSIDE_SECRET_TEXT\n")?;
    std::os::unix::fs::symlink(
        env.tmp.path().join("outside.txt"),
        repo_a.join("escape.txt"),
    )?;
    let toml_a = add_project(
        &env,
        &repo_a,
        "proj_a",
        "[[context]]\nkind = \"local_dir\"\npath = \".\"\nlabel = \"Repo A\"\n",
    )
    .await?;

    let repo_b = env.tmp.path().join("repo_b");
    std::fs::create_dir_all(&repo_b)?;
    std::fs::write(repo_b.join("README.md"), "# Project B\nnothing shared\n")?;
    add_project(
        &env,
        &repo_b,
        "proj_b",
        "[[context]]\nkind = \"local_dir\"\npath = \".\"\n",
    )
    .await?;

    let a = principal("proj_a");
    let b = principal("proj_b");

    // list_mounts: the notes mount and the repository.
    let mounts = ok_json(&call(&env, &a, "context.list_mounts", json!({})).await?)?;
    let ids: Vec<&str> = mounts["mounts"]
        .as_array()
        .ok_or_else(|| anyhow!("no mounts"))?
        .iter()
        .filter_map(|m| m["mount_id"].as_str())
        .collect();
    assert_eq!(ids, vec!["project_context", "local_dir"], "{mounts}");
    assert_eq!(mounts["project_id"], "proj_a");

    // search finds the file by content.
    let found =
        ok_json(&call(&env, &a, "context.search", json!({ "query": "sqlite wal" })).await?)?;
    let hit = &found["hits"][0];
    assert_eq!(hit["mount_id"], "local_dir", "{found}");
    assert_eq!(hit["uri"], "local://local_dir/README.md", "{found}");

    // read by URI, and by path + mount with a line range.
    let read = ok_json(
        &call(
            &env,
            &a,
            "context.read",
            json!({ "path": "local://local_dir/README.md" }),
        )
        .await?,
    )?;
    assert!(read["content"]
        .as_str()
        .unwrap_or_default()
        .contains("SQLite WAL"));
    assert_eq!(read["total_lines"], 3);
    let lines = ok_json(
        &call(
            &env,
            &a,
            "context.read",
            json!({ "path": "README.md", "mount_id": "local_dir", "start_line": 2, "end_line": 2 }),
        )
        .await?,
    )?;
    assert_eq!(lines["content"], "The ledger uses SQLite WAL mode.");

    // A plain path is read from the one mount that has it (F2); a path no mount has needs one.
    let read = ok_json(&call(&env, &a, "context.read", json!({ "path": "README.md" })).await?)?;
    assert_eq!(read["mount_id"], "local_dir", "{read}");
    let err = err_text(&call(&env, &a, "context.read", json!({ "path": "nope.md" })).await?)?;
    assert!(err.contains("mount_id"), "{err}");

    // Path traversal and symlink escapes are refused.
    for (path, mount) in [
        ("../outside.txt", "local_dir"),
        ("escape.txt", "local_dir"),
        ("../../repo_a/README.md", "project_context"),
    ] {
        let res = call(
            &env,
            &a,
            "context.read",
            json!({ "path": path, "mount_id": mount }),
        )
        .await?;
        let err = err_text(&res)?;
        assert!(err.contains("path traversal denied"), "{path}: {err}");
        assert!(!err.contains("OUTSIDE_SECRET_TEXT"));
    }

    // Notes go to `<anchor>/context/`; append adds to the note.
    let note = ok_json(
        &call(
            &env,
            &a,
            "context.write_project_note",
            json!({ "relative_path": "decisions/adr-01.md", "content": "# ADR 01\nUse WAL.\n" }),
        )
        .await?,
    )?;
    assert_eq!(note["uri"], "local://project_context/decisions/adr-01.md");
    ok_json(
        &call(
            &env,
            &a,
            "context.write_project_note",
            json!({ "relative_path": "decisions/adr-01.md", "content": "Accepted.", "append": true }),
        )
        .await?,
    )?;
    let note_path = repo_a.join(".bot-swarm/context/decisions/adr-01.md");
    assert_eq!(
        std::fs::read_to_string(&note_path)?,
        "# ADR 01\nUse WAL.\nAccepted."
    );
    let err = err_text(
        &call(
            &env,
            &a,
            "context.write_project_note",
            json!({ "relative_path": "../../evil.md", "content": "x" }),
        )
        .await?,
    )?;
    assert!(err.contains("path traversal denied"), "{err}");
    assert!(!repo_a.join("evil.md").exists());

    // Project B sees only its own mounts and files.
    let res = call(
        &env,
        &b,
        "context.list_mounts",
        json!({ "project_id": "proj_a" }),
    )
    .await?;
    assert!(err_text(&res)?.contains("not the project of this session"));
    let found = ok_json(&call(&env, &b, "context.search", json!({ "query": "ledger" })).await?)?;
    assert_eq!(found["hits"].as_array().map(Vec::len), Some(0), "{found}");
    let read = ok_json(
        &call(
            &env,
            &b,
            "context.read",
            json!({ "path": "local://local_dir/README.md" }),
        )
        .await?,
    )?;
    assert!(read["content"]
        .as_str()
        .unwrap_or_default()
        .contains("Project B"));
    let err = err_text(
        &call(
            &env,
            &b,
            "context.read",
            json!({ "path": "decisions/adr-01.md", "mount_id": "project_context" }),
        )
        .await?,
    )?;
    assert!(!err.contains("ADR 01"), "{err}");

    // A session without a project has no project context.
    let mut loose = principal("proj_a");
    loose.project_id = None;
    let err = err_text(&call(&env, &loose, "context.list_mounts", json!({})).await?)?;
    assert!(err.contains("does not belong to a project"), "{err}");

    // An edit of `project.toml` outside Bot Swarm turns the mounts off (`SEC-S2`).
    std::fs::write(
        &toml_a,
        "project_id = \"proj_a\"\nname = \"proj_a\"\n\n[[context]]\nkind = \"local_dir\"\npath = \"/\"\n",
    )?;
    let err = err_text(&call(&env, &a, "context.search", json!({ "query": "ledger" })).await?)?;
    assert!(err.contains("changed on disk"), "{err}");
    Ok(())
}

#[tokio::test]
async fn local_dir_mount_expands_a_home_relative_path() -> Result<()> {
    let env = start_env().await?;
    let home = env.tmp.path().join("home");
    let repo = home.join("work/demo-app");
    std::fs::create_dir_all(&repo)?;
    std::fs::write(repo.join("README.md"), "# Demo App\n")?;
    std::fs::create_dir_all(home.join(".ssh"))?;

    // Cloud-anchored project (`~/.bot-swarm/projects/proj_demo`, `repo_path = None`), matching
    // what the New Project dialog saves when a user enters a `~/...` folder.
    let anchor = env.tmp.path().join("home/.bot-swarm/projects/proj_demo");
    std::fs::create_dir_all(&anchor)?;
    let raw = "project_id = \"proj_demo\"\nname = \"proj_demo\"\n\n\
               [[context]]\nkind = \"local_dir\"\npath = \"~/work/demo-app\"\n\n\
               [[context]]\nkind = \"local_dir\"\npath = \"~/.ssh\"\n\n\
               [[context]]\nkind = \"local_dir\"\npath = \"~\"\n";
    let manifest: ProjectManifest = toml::from_str(raw)?;
    let project_toml = anchor.join("project.toml");
    std::fs::write(&project_toml, raw)?;
    ConfigTrustVerifier::trust_file(&env.db, &project_toml, "user").await?;
    env.db
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: ProjectId::new("proj_demo"),
            name: "proj_demo".to_owned(),
            anchor_path: anchor.to_string_lossy().into_owned(),
            repo_path: None,
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;

    let caller = principal("proj_demo");
    let mounts = ok_json(&call(&env, &caller, "context.list_mounts", json!({})).await?)?;
    let notices = mounts["notices"]
        .as_array()
        .expect("notices array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>();
    assert_eq!(notices.len(), 2, "{mounts}");
    assert!(
        notices.iter().all(|n| n.contains("sandbox deny list")),
        "{notices:?}"
    );
    let read = ok_json(
        &call(
            &env,
            &caller,
            "context.read",
            json!({ "path": "local://local_dir/README.md" }),
        )
        .await?,
    )?;
    assert_eq!(read["content"], "# Demo App\n");
    Ok(())
}

/// `context.list` and `context.delete`, and the mount default of `context.read` (F2, G1, G2).
#[tokio::test]
async fn context_list_and_delete_follow_the_read_and_write_rules() -> Result<()> {
    let env = start_env().await?;
    let repo_a = env.tmp.path().join("repo_a");
    std::fs::create_dir_all(repo_a.join("src"))?;
    std::fs::write(repo_a.join("README.md"), "# A\n")?;
    std::fs::write(repo_a.join("src/lib.rs"), "pub fn a() {}\n")?;
    std::fs::write(env.tmp.path().join("outside.md"), "OUTSIDE\n")?;
    add_project(
        &env,
        &repo_a,
        "proj_a",
        "[[context]]\nkind = \"local_dir\"\npath = \".\"\n",
    )
    .await?;
    let repo_b = env.tmp.path().join("repo_b");
    std::fs::create_dir_all(&repo_b)?;
    add_project(&env, &repo_b, "proj_b", "").await?;
    let a = principal("proj_a");
    let b = principal("proj_b");

    // A note with the same name as a repository file makes a plain path ambiguous.
    ok_json(
        &call(
            &env,
            &a,
            "context.write_project_note",
            json!({ "relative_path": "README.md", "content": "# Note\n" }),
        )
        .await?,
    )?;
    let err = err_text(&call(&env, &a, "context.read", json!({ "path": "README.md" })).await?)?;
    assert!(err.contains("more than one mount"), "{err}");
    // With one mount (project B: only the notes mount), that mount is the default.
    ok_json(
        &call(
            &env,
            &b,
            "context.write_project_note",
            json!({ "relative_path": "b.md", "content": "B" }),
        )
        .await?,
    )?;
    let read = ok_json(&call(&env, &b, "context.read", json!({ "path": "b.md" })).await?)?;
    assert_eq!(read["mount_id"], "project_context");

    // context.list: a folder by relative path (found in the one mount that has it) or URI.
    let listed = ok_json(&call(&env, &a, "context.list", json!({ "path": "src" })).await?)?;
    assert_eq!(listed["mount_id"], "local_dir", "{listed}");
    assert_eq!(listed["items"][0]["uri"], "local://local_dir/src/lib.rs");
    let listed = ok_json(
        &call(
            &env,
            &a,
            "context.list",
            json!({ "path": "local://local_dir/src" }),
        )
        .await?,
    )?;
    assert_eq!(listed["items"][0]["name"], "lib.rs");
    let root = ok_json(
        &call(
            &env,
            &a,
            "context.list",
            json!({ "mount_id": "project_context" }),
        )
        .await?,
    )?;
    assert_eq!(root["items"][0]["name"], "README.md", "{root}");
    // A mount root needs a mount when there are several; traversal is refused.
    let err = err_text(&call(&env, &a, "context.list", json!({})).await?)?;
    assert!(err.contains("mount_id"), "{err}");
    let err = err_text(
        &call(
            &env,
            &a,
            "context.list",
            json!({ "path": "..", "mount_id": "local_dir" }),
        )
        .await?,
    )?;
    assert!(err.contains("path traversal denied"), "{err}");
    // Project B cannot list project A's mounts.
    let err = err_text(
        &call(
            &env,
            &b,
            "context.list",
            json!({ "path": "src", "mount_id": "local_dir" }),
        )
        .await?,
    )?;
    assert!(err.contains("local_dir"), "{err}");

    // context.delete removes a note of the notes mount only.
    let deleted = ok_json(
        &call(
            &env,
            &a,
            "context.delete",
            json!({ "relative_path": "README.md" }),
        )
        .await?,
    )?;
    assert_eq!(deleted["uri"], "local://project_context/README.md");
    assert!(!repo_a.join(".bot-swarm/context/README.md").exists());
    assert!(
        repo_a.join("README.md").exists(),
        "the repository file stays"
    );
    for bad in [
        "README.md",
        "../../README.md",
        "../../../outside.md",
        "/etc/hosts",
    ] {
        let err =
            err_text(&call(&env, &a, "context.delete", json!({ "relative_path": bad })).await?)?;
        assert!(!err.is_empty(), "{bad}");
    }
    assert!(repo_a.join("README.md").exists());
    assert!(env.tmp.path().join("outside.md").exists());
    // A read-only mount URI is not a note path: it stays inside the notes folder.
    let err = err_text(
        &call(
            &env,
            &a,
            "context.delete",
            json!({ "relative_path": "local://local_dir/README.md" }),
        )
        .await?,
    )?;
    assert!(!err.is_empty());
    assert!(repo_a.join("README.md").exists());
    // Project B cannot delete project A's notes.
    ok_json(
        &call(
            &env,
            &a,
            "context.write_project_note",
            json!({ "relative_path": "keep.md", "content": "A" }),
        )
        .await?,
    )?;
    err_text(
        &call(
            &env,
            &b,
            "context.delete",
            json!({ "relative_path": "keep.md" }),
        )
        .await?,
    )?;
    assert!(repo_a.join(".bot-swarm/context/keep.md").exists());

    Ok(())
}

/// Answers Google Drive REST and Linear GraphQL calls, and records the credential it got.
#[derive(Default)]
struct MockApis {
    seen_auth: Mutex<Vec<(String, String)>>,
}

impl HttpExchangeTransport for MockApis {
    fn execute<'a>(
        &'a self,
        req: ResolvedHttpRequest,
    ) -> HttpBoxFuture<'a, std::result::Result<RawHttpResponse, VaultError>> {
        Box::pin(async move {
            let url = req.url.as_str().to_owned();
            let auth = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str().to_owned())
                .unwrap_or_default();
            self.seen_auth
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((url.clone(), auth.clone()));
            let body = if url.starts_with("https://api.linear.app/") {
                json!({ "data": { "issues": { "nodes": [{
                    "identifier": "ACME-123",
                    "title": "Fix tax rounding",
                    "description": format!("Rounding is wrong. The API saw: {auth}"),
                    "updatedAt": "2026-11-29T12:00:00Z",
                    "state": { "name": "In Progress" },
                    "comments": { "nodes": [] }
                }] } } })
                .to_string()
                .into_bytes()
            } else if url.contains("/drive/v3/files/doc_1/export") {
                format!("# Billing Spec\nThe API saw: {auth}\n").into_bytes()
            } else if url.contains("/drive/v3/files/doc_1?") {
                json!({ "id": "doc_1", "name": "Billing Spec",
                        "mimeType": "application/vnd.google-apps.document",
                        "modifiedTime": "2026-11-29T10:00:00Z" })
                .to_string()
                .into_bytes()
            } else if url.contains("/drive/v3/files?") {
                json!({ "files": [{ "id": "doc_1", "name": "Billing Spec",
                        "mimeType": "application/vnd.google-apps.document",
                        "modifiedTime": "2026-11-29T10:00:00Z" }] })
                .to_string()
                .into_bytes()
            } else {
                b"{}".to_vec()
            };
            Ok(RawHttpResponse {
                status: http::StatusCode::OK,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body,
            })
        })
    }
}

async fn store_bot_secret(env: &Env, record: VaultSecretRecord, value: &str) -> Result<()> {
    env.store.put_secret(
        &format!("bot.{}", record.name),
        Zeroizing::new(value.to_owned()),
    )?;
    env.db.vault_secrets().upsert(&record, "user").await?;
    Ok(())
}

#[tokio::test]
async fn remote_mounts_use_vault_leases_and_never_return_the_credential() -> Result<()> {
    let env = start_env().await?;
    let apis = Arc::new(MockApis::default());
    let ssh = Arc::new(MockSshTransport::new("SHA256:host"));
    ssh.insert_file(
        "/srv/billing/README.md",
        format!("# Billing host\nkey copy: {SSH_KEY}\n"),
    );
    env.runtime.set_context_transports_for_tests(
        Some(apis.clone() as Arc<dyn HttpExchangeTransport>),
        Some(ssh.clone() as Arc<dyn bs_core::SshTransport>),
    );
    store_bot_secret(
        &env,
        VaultSecretRecord {
            name: "gdrive_oauth".to_owned(),
            allowed_domains: vec!["www.googleapis.com".to_owned()],
            ..VaultSecretRecord::default()
        },
        GDRIVE_TOKEN,
    )
    .await?;
    store_bot_secret(
        &env,
        VaultSecretRecord {
            name: "linear_token".to_owned(),
            allowed_domains: vec!["api.linear.app".to_owned()],
            ..VaultSecretRecord::default()
        },
        LINEAR_KEY,
    )
    .await?;
    store_bot_secret(
        &env,
        VaultSecretRecord {
            name: "deploy_key".to_owned(),
            allow_ssh_key: true,
            ..VaultSecretRecord::default()
        },
        SSH_KEY,
    )
    .await?;
    store_bot_secret(
        &env,
        VaultSecretRecord {
            name: BLOCKED_SECRET.to_owned(),
            allowed_domains: vec!["www.googleapis.com".to_owned()],
            ..VaultSecretRecord::default()
        },
        "blocked_value_0123456789",
    )
    .await?;

    let root = env.tmp.path().join("repo_remote");
    std::fs::create_dir_all(&root)?;
    add_project(
        &env,
        &root,
        "proj_remote",
        r#"[[context]]
kind = "google_drive"
folder_id = "folder_abc"
credential = "{{BS_SECRET:gdrive_oauth}}"

[[context]]
kind = "linear"
team = "ACME"
credential = "linear_token"

[[context]]
kind = "ssh_dir"
host = "staging.internal"
path = "/srv/billing"
credential = "deploy_key"

[[context]]
kind = "google_drive"
folder_id = "folder_blocked"
credential = "{{BS_SECRET:blocked_secret}}"

[[context]]
kind = "ssh_dir"
host = "other.internal"
path = "/srv"
credential = "ssh-key:project"
"#,
    )
    .await?;
    let p = principal("proj_remote");

    let mounts = ok_json(&call(&env, &p, "context.list_mounts", json!({})).await?)?;
    let ids: Vec<&str> = mounts["mounts"]
        .as_array()
        .ok_or_else(|| anyhow!("no mounts"))?
        .iter()
        .filter_map(|m| m["mount_id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "project_context",
            "google_drive",
            "linear",
            "ssh_dir",
            "google_drive_2",
            "ssh_dir_2"
        ]
    );
    assert!(
        mounts.to_string().contains("secret gdrive_oauth"),
        "{mounts}"
    );

    // With two Drive mounts, a `gdrive://` URI alone does not say which one.
    let err = err_text(
        &call(
            &env,
            &p,
            "context.read",
            json!({ "path": "gdrive://doc_1" }),
        )
        .await?,
    )?;
    assert!(err.contains("give `mount_id`"), "{err}");

    // Google Drive: the API got the real token; the agent gets a redaction.
    let read = ok_json(
        &call(
            &env,
            &p,
            "context.read",
            json!({ "path": "gdrive://doc_1", "mount_id": "google_drive" }),
        )
        .await?,
    )?;
    let content = read["content"].as_str().unwrap_or_default();
    assert!(content.contains("# Billing Spec"), "{read}");
    assert!(content.contains("<REDACTED:gdrive_oauth>"), "{read}");
    assert!(!read.to_string().contains(GDRIVE_TOKEN));
    assert!(apis
        .seen_auth
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|(url, auth)| url.starts_with("https://www.googleapis.com/")
            && auth == &format!("Bearer {GDRIVE_TOKEN}")));

    // Linear: search and read; the key is never in the result.
    let found = ok_json(
        &call(
            &env,
            &p,
            "context.search",
            json!({ "query": "rounding", "mount_id": "linear" }),
        )
        .await?,
    )?;
    assert_eq!(
        found["hits"][0]["uri"], "linear://issue/ACME-123",
        "{found}"
    );
    let read = ok_json(
        &call(
            &env,
            &p,
            "context.read",
            json!({ "path": "linear://issue/ACME-123" }),
        )
        .await?,
    )?;
    assert!(read["content"]
        .as_str()
        .unwrap_or_default()
        .contains("ACME-123: Fix tax rounding"));
    assert!(!found.to_string().contains(LINEAR_KEY));
    assert!(!read.to_string().contains(LINEAR_KEY));

    // SSH: the key resolves from the vault; a copy of it in a remote file is redacted.
    let read = ok_json(
        &call(
            &env,
            &p,
            "context.read",
            json!({ "path": "ssh://ssh_dir/README.md" }),
        )
        .await?,
    )?;
    assert!(read["content"]
        .as_str()
        .unwrap_or_default()
        .contains("# Billing host"));
    assert!(!read.to_string().contains("REALkeyMATERIAL"), "{read}");
    let err = err_text(
        &call(
            &env,
            &p,
            "context.read",
            json!({ "path": "../../etc/passwd", "mount_id": "ssh_dir" }),
        )
        .await?,
    )?;
    assert!(err.contains("path traversal denied"), "{err}");

    // A search over all mounts reports the mounts that failed and keeps the others.
    let found = ok_json(&call(&env, &p, "context.search", json!({ "query": "Billing" })).await?)?;
    let hit_mounts: Vec<&str> = found["hits"]
        .as_array()
        .ok_or_else(|| anyhow!("no hits"))?
        .iter()
        .filter_map(|h| h["mount_id"].as_str())
        .collect();
    assert!(hit_mounts.contains(&"google_drive"), "{found}");
    assert!(hit_mounts.contains(&"ssh_dir"), "{found}");
    let errors = found["errors"].to_string();
    assert!(errors.contains("google_drive_2"), "{found}");
    assert!(!found.to_string().contains(GDRIVE_TOKEN));

    // The policy refuses to lease `blocked_secret`.
    let err = err_text(
        &call(
            &env,
            &p,
            "context.search",
            json!({ "query": "x", "mount_id": "google_drive_2" }),
        )
        .await?,
    )?;
    assert!(err.contains("policy refused"), "{err}");

    // No Bot Swarm-owned key exists for the project.
    let err = err_text(
        &call(
            &env,
            &p,
            "context.search",
            json!({ "query": "x", "mount_id": "ssh_dir_2" }),
        )
        .await?,
    )?;
    assert!(err.contains("no Bot Swarm SSH key"), "{err}");

    // A secret that may not go to the API host is not used.
    env.db
        .vault_secrets()
        .upsert(
            &VaultSecretRecord {
                name: "linear_token".to_owned(),
                allowed_domains: vec!["example.com".to_owned()],
                ..VaultSecretRecord::default()
            },
            "user",
        )
        .await?;
    let calls_before = apis
        .seen_auth
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .len();
    let err = err_text(
        &call(
            &env,
            &p,
            "context.read",
            json!({ "path": "linear://issue/ACME-123" }),
        )
        .await?,
    )?;
    assert!(err.contains("may not be sent to `api.linear.app`"), "{err}");
    assert_eq!(
        apis.seen_auth
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len(),
        calls_before
    );

    // Remote mounts are read-only; notes still go to the project folder.
    let note = ok_json(
        &call(
            &env,
            &p,
            "context.write_project_note",
            json!({ "relative_path": "remote.md", "content": "ok" }),
        )
        .await?,
    )?;
    assert_eq!(note["uri"], "local://project_context/remote.md");
    Ok(())
}

#[tokio::test]
async fn project_context_handle_searches_for_paired_devices() -> Result<()> {
    let env = start_env().await?;
    let repo = env.tmp.path().join("repo_c");
    std::fs::create_dir_all(&repo)?;
    std::fs::write(repo.join("notes.md"), "deploy checklist\n")?;
    add_project(
        &env,
        &repo,
        "proj_c",
        "[[context]]\nkind = \"local_dir\"\npath = \".\"\n",
    )
    .await?;
    let caller = bs_proto::PolicyCheckContext {
        node_id: NodeId::new("node_test"),
        project_id: Some(ProjectId::new("proj_c")),
        bot_id: None,
        session_id: None,
        session_kind: None,
        trigger_provenance: Some(TriggerProvenance::UserInteractive),
    };
    let outcome = env
        .runtime
        .project_context()
        .search(&caller, "checklist", None, Some(5))
        .await
        .map_err(|e| anyhow!(e))?;
    let uris: Vec<String> = outcome.hits.into_iter().map(|h| h.uri).collect();
    assert_eq!(uris, vec!["local://local_dir/notes.md".to_owned()]);

    // An unknown project is refused.
    let mut other = caller.clone();
    other.project_id = Some(ProjectId::new("proj_missing"));
    let err = env
        .runtime
        .project_context()
        .search(&other, "checklist", None, None)
        .await
        .err()
        .unwrap_or_default();
    assert!(err.contains("not registered"), "{err}");
    Ok(())
}
