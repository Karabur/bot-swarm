//! Trust-boundary and behavior tests for the Core-owned `core-ssh-keys` window (Bot Swarm-owned
//! SSH keys). Headless: `TempDir`, no OS windows, no real `~/.bot-swarm`.
//!
//! `init_with_deps` uses an in-memory secret store (never the real Keychain). Keys are made by
//! the system `ssh-keygen`.

use anyhow::Result;
use bs_desktop::ipc_commands::{
    bot_save_workspace_impl, classify_ipc_caller, project_save_manifest_impl, IpcCaller,
};
use bs_desktop::ssh_keys_commands::{
    build_ssh_key_rows, ssh_key_scopes, ssh_keys_delete_impl, ssh_keys_generate_impl,
    ssh_keys_list_impl, SshKeyRow, AUDIT_SSH_KEY_DELETE, AUDIT_SSH_KEY_GENERATE,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::{
    TRUSTED_WINDOW_PROVIDERS, TRUSTED_WINDOW_SETTINGS, TRUSTED_WINDOW_SSH_KEYS,
};
use bs_desktop::DesktopError;
use bs_proto::{BotId, BotManifest, ProjectId, ProjectManifest};
use bs_storage::{AppPaths, BotRecord, ProjectRecord, StoredTrustStatus};
use bs_vault::{InMemorySecretStore, SecretStore, SshKeyScope, SshKeyStore};
use std::sync::Arc;
use tempfile::TempDir;

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path().join("bshome"));
    let sdk_dir = tmp.path().join("sdk-dist");
    std::fs::create_dir_all(&sdk_dir)?;
    Ok(DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

fn is_untrusted(err: &DesktopError) -> bool {
    matches!(err, DesktopError::UntrustedWindowCaller { .. })
}

fn project_manifest(id: &str, name: &str) -> ProjectManifest {
    ProjectManifest {
        icon: None,
        project_id: ProjectId::new(id),
        name: name.to_owned(),
        bots: Vec::new(),
        context: Vec::new(),
    }
}

fn bot_manifest(name: &str) -> BotManifest {
    BotManifest {
        id: None,
        name: name.to_owned(),
        role: None,
        harness: "claude".to_owned(),
        max_concurrent_sessions: 1,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    }
}

fn project_record(id: &str, name: &str) -> ProjectRecord {
    ProjectRecord {
        project_id: ProjectId::new(id),
        name: name.to_owned(),
        anchor_path: format!("/projects/{id}"),
        repo_path: None,
        manifest: project_manifest(id, name),
        trust_status: StoredTrustStatus::Trusted,
        updated_at_ms: 0,
    }
}

fn bot_record(project: Option<&str>, id: &str, name: &str) -> BotRecord {
    BotRecord {
        scope_project_id: project.map(ProjectId::new),
        bot_id: BotId::new(id),
        workspace_path: format!("/bots/{id}"),
        manifest: bot_manifest(name),
        trust_status: StoredTrustStatus::Trusted,
        paused: false,
        updated_at_ms: 0,
    }
}

fn project_scope(id: &str) -> SshKeyScope {
    SshKeyScope::Project {
        project_id: ProjectId::new(id),
    }
}

fn bot_scope(project: Option<&str>, id: &str) -> SshKeyScope {
    SshKeyScope::Bot {
        project_id: project.map(ProjectId::new),
        bot_id: BotId::new(id),
    }
}

fn row<'a>(rows: &'a [SshKeyRow], scope: &SshKeyScope) -> Result<&'a SshKeyRow> {
    rows.iter()
        .find(|r| &r.scope == scope)
        .ok_or_else(|| anyhow::anyhow!("no row for {}", scope.label()))
}

/// A project with two Bots, and one Bot without a project.
async fn seed_workspace(state: &DesktopHostState) -> Result<()> {
    project_save_manifest_impl(state, None, project_manifest("proj_app", "App")).await?;
    for (bot_id, project_id, name) in [
        ("bot_main", Some("proj_app"), "Main Coordinator"),
        ("bot_reviewer", Some("proj_app"), "Code Reviewer"),
        ("bot_solo", None, "Solo"),
    ] {
        bot_save_workspace_impl(
            state,
            bot_id.to_owned(),
            project_id.map(ToOwned::to_owned),
            bot_manifest(name),
            "# Soul\n".to_owned(),
            "# Agents\n".to_owned(),
        )
        .await?;
    }
    Ok(())
}

#[test]
fn rows_cover_global_projects_and_bots_with_and_without_a_key() -> Result<()> {
    let projects = vec![
        project_record("proj_app", "App"),
        project_record("proj_empty", ""),
    ];
    let bots = vec![
        bot_record(None, "bot_solo", "Solo"),
        bot_record(Some("proj_app"), "bot_main", "Main Coordinator"),
        bot_record(Some("proj_app"), "bot_reviewer", "Code Reviewer"),
        // Its project has no stored record: the Bot can still use that project's key.
        bot_record(Some("proj_gone"), "bot_orphan", "Orphan"),
    ];

    let scopes = ssh_key_scopes(&projects, &bots);
    let expected = vec![
        (SshKeyScope::Global, "Global"),
        (project_scope("proj_app"), "App (proj_app)"),
        (
            bot_scope(Some("proj_app"), "bot_main"),
            "Main Coordinator (bot_main)",
        ),
        (
            bot_scope(Some("proj_app"), "bot_reviewer"),
            "Code Reviewer (bot_reviewer)",
        ),
        (project_scope("proj_empty"), "proj_empty"),
        (project_scope("proj_gone"), "proj_gone"),
        (
            bot_scope(Some("proj_gone"), "bot_orphan"),
            "Orphan (bot_orphan)",
        ),
        (bot_scope(None, "bot_solo"), "Solo (bot_solo)"),
    ];
    assert_eq!(
        scopes,
        expected
            .into_iter()
            .map(|(scope, label)| (scope, label.to_owned()))
            .collect::<Vec<_>>(),
        "global, then each project with its Bots, then the Bots without a project"
    );

    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let keys = SshKeyStore::new(store);
    let rows = build_ssh_key_rows(&keys, &projects, &bots)?;
    assert_eq!(rows.len(), scopes.len());
    assert!(rows
        .iter()
        .all(|r| r.fingerprint.is_none() && r.public_key.is_none()));

    let project_key = keys.generate(&project_scope("proj_app"))?;
    let bot_key = keys.generate(&bot_scope(None, "bot_solo"))?;
    let rows = build_ssh_key_rows(&keys, &projects, &bots)?;
    let with_key: Vec<&SshKeyRow> = rows.iter().filter(|r| r.public_key.is_some()).collect();
    assert_eq!(with_key.len(), 2, "only the two scopes that have a key");
    let project_row = row(&rows, &project_scope("proj_app"))?;
    assert_eq!(project_row.fingerprint, Some(project_key.fingerprint));
    assert_eq!(project_row.public_key, Some(project_key.public_key));
    let bot_row = row(&rows, &bot_scope(None, "bot_solo"))?;
    assert_eq!(bot_row.fingerprint, Some(bot_key.fingerprint));
    // A Bot with the same id in a project is another scope and has no key.
    assert!(row(&rows, &bot_scope(Some("proj_app"), "bot_main"))?
        .public_key
        .is_none());

    // The shape the page reads, and sends back as `scope`.
    assert_eq!(
        serde_json::to_value(row(&rows, &bot_scope(Some("proj_app"), "bot_main"))?)?,
        serde_json::json!({
            "scope": { "scope": "bot", "project_id": "proj_app", "bot_id": "bot_main" },
            "label": "Main Coordinator (bot_main)",
            "fingerprint": null,
            "public_key": null,
        })
    );
    assert_eq!(
        serde_json::to_value(&rows[0].scope)?,
        serde_json::json!({ "scope": "global" })
    );
    Ok(())
}

#[tokio::test]
async fn only_the_core_ssh_keys_window_reads_or_changes_keys() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    assert_eq!(
        classify_ipc_caller(&state, TRUSTED_WINDOW_SSH_KEYS),
        IpcCaller::TrustedWindow {
            label: TRUSTED_WINDOW_SSH_KEYS.to_owned()
        }
    );

    for label in [
        "main-skin",
        TRUSTED_WINDOW_SETTINGS,
        TRUSTED_WINDOW_PROVIDERS,
        "core-approval",
        "popup",
    ] {
        assert!(is_untrusted(
            &ssh_keys_list_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &ssh_keys_generate_impl(&state, label, SshKeyScope::Global, true)
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &ssh_keys_delete_impl(&state, label, SshKeyScope::Global)
                .await
                .unwrap_err()
        ));
    }

    // Nothing changed through the rejected calls.
    let view = ssh_keys_list_impl(&state, TRUSTED_WINDOW_SSH_KEYS).await?;
    assert!(view.rows.iter().all(|r| r.public_key.is_none()));
    assert!(state
        .db
        .audit()
        .list_audit_logs(None, Some(AUDIT_SSH_KEY_GENERATE))
        .await?
        .is_empty());
    Ok(())
}

#[tokio::test]
async fn core_ssh_keys_window_creates_replaces_and_deletes_keys_with_audit() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let win = TRUSTED_WINDOW_SSH_KEYS;
    seed_workspace(&state).await?;
    let main_bot = bot_scope(Some("proj_app"), "bot_main");

    let view = ssh_keys_list_impl(&state, win).await?;
    assert!(view.available);
    let scopes: Vec<SshKeyScope> = view.rows.iter().map(|r| r.scope.clone()).collect();
    assert_eq!(
        scopes,
        vec![
            SshKeyScope::Global,
            project_scope("proj_app"),
            main_bot.clone(),
            bot_scope(Some("proj_app"), "bot_reviewer"),
            // The global Bots themselves (bot_main and bot_reviewer are attached to proj_app).
            bot_scope(None, "bot_main"),
            bot_scope(None, "bot_reviewer"),
            bot_scope(None, "bot_solo"),
        ]
    );
    assert_eq!(
        row(&view.rows, &main_bot)?.label,
        "Main Coordinator (bot_main)"
    );
    assert!(view.rows.iter().all(|r| r.public_key.is_none()));

    // Create: the returned row and the next list show the same fingerprint.
    let created = ssh_keys_generate_impl(&state, win, main_bot.clone(), false).await?;
    assert_eq!(created.label, "Main Coordinator (bot_main)");
    let fingerprint = created
        .fingerprint
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no fingerprint"))?;
    assert!(fingerprint.starts_with("SHA256:"));
    let view = ssh_keys_list_impl(&state, win).await?;
    let listed = row(&view.rows, &main_bot)?;
    assert_eq!(listed, &created);
    assert!(listed
        .public_key
        .as_deref()
        .is_some_and(|k| k.starts_with("ssh-ed25519 ")));
    assert_eq!(
        view.rows.iter().filter(|r| r.public_key.is_some()).count(),
        1,
        "the other scopes still have no key"
    );
    assert!(!serde_json::to_string(&view)?.contains("PRIVATE KEY"));

    // A key is never replaced without the confirmation flag.
    assert!(matches!(
        ssh_keys_generate_impl(&state, win, main_bot.clone(), false).await,
        Err(DesktopError::InvalidArgument(_))
    ));
    let view = ssh_keys_list_impl(&state, win).await?;
    assert_eq!(
        row(&view.rows, &main_bot)?.fingerprint,
        Some(fingerprint.clone())
    );

    let replaced = ssh_keys_generate_impl(&state, win, main_bot.clone(), true).await?;
    assert!(replaced.fingerprint.is_some());
    assert_ne!(replaced.fingerprint, Some(fingerprint.clone()));
    let view = ssh_keys_list_impl(&state, win).await?;
    assert_eq!(row(&view.rows, &main_bot)?, &replaced);

    // Unknown projects and Bots get no key.
    for unknown in [project_scope("proj_nope"), bot_scope(None, "bot_ghost")] {
        assert!(matches!(
            ssh_keys_generate_impl(&state, win, unknown, false).await,
            Err(DesktopError::NotFound(_))
        ));
    }

    assert!(ssh_keys_delete_impl(&state, win, main_bot.clone()).await?);
    assert!(!ssh_keys_delete_impl(&state, win, main_bot.clone()).await?);
    let view = ssh_keys_list_impl(&state, win).await?;
    assert!(view.rows.iter().all(|r| r.public_key.is_none()));

    let generated = state
        .db
        .audit()
        .list_audit_logs(None, Some(AUDIT_SSH_KEY_GENERATE))
        .await?;
    let deleted = state
        .db
        .audit()
        .list_audit_logs(None, Some(AUDIT_SSH_KEY_DELETE))
        .await?;
    assert_eq!(generated.len(), 2, "create and replace");
    assert_eq!(deleted.len(), 1, "deleting a missing key writes no row");
    for entry in generated.iter().chain(&deleted) {
        assert_eq!(entry.actor, "trusted_window:core-ssh-keys");
        assert_eq!(entry.target, "ssh_key:Bot bot_main");
        assert_eq!(entry.decision, "applied");
        assert_eq!(entry.details["scope"], serde_json::to_value(&main_bot)?);
        let details = entry.details.to_string();
        assert!(!details.contains("PRIVATE KEY") && !details.contains("ssh-ed25519"));
    }
    assert!(generated.iter().any(|e| {
        e.details["fingerprint"] == serde_json::json!(replaced.fingerprint)
            && e.details["replaced_fingerprint"] == serde_json::json!(fingerprint)
    }));
    assert_eq!(
        deleted[0].details["fingerprint"],
        serde_json::json!(replaced.fingerprint)
    );
    Ok(())
}

#[tokio::test]
async fn without_a_secret_store_the_window_says_so_and_changes_nothing() -> Result<()> {
    let tmp = TempDir::new()?;
    let mut state = new_state(&tmp).await?;
    state.ssh_keys = None;
    let win = TRUSTED_WINDOW_SSH_KEYS;

    let view = ssh_keys_list_impl(&state, win).await?;
    assert!(!view.available);
    assert!(view.rows.is_empty());
    assert!(matches!(
        ssh_keys_generate_impl(&state, win, SshKeyScope::Global, false).await,
        Err(DesktopError::SecretStoreUnavailable)
    ));
    assert!(matches!(
        ssh_keys_delete_impl(&state, win, SshKeyScope::Global).await,
        Err(DesktopError::SecretStoreUnavailable)
    ));
    Ok(())
}
