//! Trust-boundary and behavior tests for the Core-owned `core-access` window (access requests,
//! grants, security settings, GitHub tokens for Bots). Headless: `TempDir`, no OS windows, no
//! real `~/.bot-swarm`.
//!
//! The command bodies (`*_for`) run against an in-memory `StorageDb`. The caller check runs
//! against a `DesktopHostState` from `init_with_deps`, which uses an in-memory secret store
//! (never the real Keychain).

use anyhow::Result;
use bs_desktop::access_commands::{
    access_grant_add_for, access_grant_add_impl, access_grant_revoke_for, access_grant_revoke_impl,
    access_resolve_for, access_resolve_impl, access_view_for, access_view_impl,
    builtin_extension_manifests, clean_host_pattern, ensure_trusted_access_caller,
    github_token_delete_impl, github_token_set_impl, github_tokens_list_impl, scope_options,
    security_settings_get_for, security_settings_get_impl, security_settings_set_for,
    security_settings_set_impl, GrantAddInput, GrantKind, PendingRequestWatcher, ScopeOption,
    ACCESS_ACTOR, AUDIT_GITHUB_TOKEN_DELETE, AUDIT_GITHUB_TOKEN_SET,
};
use bs_desktop::ipc_commands::{
    bot_save_workspace_impl, classify_ipc_caller, project_save_manifest_impl, IpcCaller,
};
use bs_desktop::state::{AckTestExecutor, DesktopHostState};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::{
    TRUSTED_WINDOW_ACCESS, TRUSTED_WINDOW_SETTINGS, TRUSTED_WINDOW_SSH_KEYS,
};
use bs_desktop::DesktopError;
use bs_proto::{BotId, BotManifest, ProjectId, ProjectManifest, SessionId};
use bs_runtime::access::{
    request_access, AccessOutcome, AccessSubject, AUDIT_ACCESS_APPROVE, AUDIT_ACCESS_DENY,
    AUDIT_ACCESS_REVOKE, AUDIT_SECURITY_SETTINGS, SOURCE_BOT,
};
use bs_runtime::sandbox_policy::SandboxPolicyPaths;
use bs_security::{
    AccessRequest, GrantScope, NetworkMode, SecuritySettings, DEFAULT_EGRESS_ALLOWLIST,
    GH_EXTENSION_ID, GIT_EXTENSION_ID, SSH_EXTENSION_ID,
};
use bs_storage::{AppPaths, BotRecord, ProjectRecord, StorageDb, StoredTrustStatus};
use bs_vault::{GithubTokenStore, SshKeyScope};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use zeroize::Zeroizing;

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

/// An in-memory database with one project, two Bots in it and one Bot without a project.
async fn seeded_db() -> Result<StorageDb> {
    let db = StorageDb::open_in_memory().await?;
    db.ensure_migrated().await?;
    db.projects()
        .upsert_project(&project_record("proj_app", "App"))
        .await?;
    for bot in [
        bot_record(Some("proj_app"), "bot_main", "Main Coordinator"),
        bot_record(Some("proj_app"), "bot_reviewer", "Code Reviewer"),
        bot_record(None, "bot_solo", "Solo"),
    ] {
        db.bots().upsert_bot(&bot).await?;
    }
    Ok(db)
}

/// The same workspace through the desktop commands, for the tests that need the host state.
async fn seed_workspace(state: &DesktopHostState) -> Result<()> {
    project_save_manifest_impl(state, None, project_manifest("proj_app", "App")).await?;
    for (bot_id, project_id, name) in [
        ("bot_main", Some("proj_app"), "Main Coordinator"),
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

fn policy_paths(tmp: &Path) -> SandboxPolicyPaths {
    SandboxPolicyPaths {
        user_home: Some(tmp.join("home")),
        bot_swarm_home: tmp.join("home").join(".bot-swarm"),
    }
}

fn subject(session: &str, bot: Option<&str>, project: Option<&str>) -> AccessSubject {
    AccessSubject {
        session_id: SessionId::new(session),
        bot_id: bot.map(BotId::new),
        project_id: project.map(ProjectId::new),
        interactive: true,
        cancel: None,
    }
}

fn host(name: &str) -> AccessRequest {
    AccessRequest::NetworkHost {
        host: name.to_owned(),
        port: None,
    }
}

/// Raises a request as a Bot does. Nobody answers, so it stays pending.
async fn ask(
    db: &StorageDb,
    policy: &SandboxPolicyPaths,
    subject: &AccessSubject,
    request: AccessRequest,
    reason: &str,
) -> Result<String> {
    match request_access(
        db,
        None,
        policy,
        subject,
        request,
        reason,
        SOURCE_BOT,
        Duration::ZERO,
    )
    .await
    {
        AccessOutcome::Pending { request_id } => Ok(request_id),
        other => anyhow::bail!("expected a pending request, got {other:?}"),
    }
}

fn grant_input(kind: GrantKind, value: &str, scope: GrantScope, id: Option<&str>) -> GrantAddInput {
    GrantAddInput {
        kind,
        value: value.to_owned(),
        write: false,
        scope,
        scope_id: id.map(ToOwned::to_owned),
    }
}

async fn audit_actors(db: &StorageDb, action_kind: &str) -> Result<Vec<String>> {
    Ok(db
        .audit()
        .list_audit_logs(None, Some(action_kind))
        .await?
        .into_iter()
        .map(|row| row.actor)
        .collect())
}

#[tokio::test]
async fn only_the_core_access_window_reads_or_changes_access_and_security() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    seed_workspace(&state).await?;
    assert_eq!(
        classify_ipc_caller(&state, TRUSTED_WINDOW_ACCESS),
        IpcCaller::TrustedWindow {
            label: TRUSTED_WINDOW_ACCESS.to_owned()
        }
    );
    assert!(ensure_trusted_access_caller(TRUSTED_WINDOW_ACCESS).is_ok());

    let policy = SandboxPolicyPaths::for_app_paths(&state.paths);
    let request_id = ask(
        &state.db,
        &policy,
        &subject("sess_1", Some("bot_main"), Some("proj_app")),
        host("example.com"),
        "",
    )
    .await?;

    for label in [
        "main-skin",
        TRUSTED_WINDOW_SETTINGS,
        TRUSTED_WINDOW_SSH_KEYS,
        "core-approval",
        "core-palette",
        "popup",
    ] {
        assert!(is_untrusted(
            &ensure_trusted_access_caller(label).unwrap_err()
        ));
        assert!(is_untrusted(
            &access_view_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &access_resolve_impl(&state, label, &request_id, true, Some(GrantScope::Global))
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &access_grant_add_impl(
                &state,
                label,
                grant_input(
                    GrantKind::NetworkHost,
                    "example.com",
                    GrantScope::Global,
                    None
                ),
            )
            .await
            .unwrap_err()
        ));
        assert!(is_untrusted(
            &access_grant_revoke_impl(&state, label, "grant_1")
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &security_settings_get_impl(&state, label).await.unwrap_err()
        ));
        let open_everything = SecuritySettings {
            egress_allowlist: vec!["*".to_owned()],
            ..SecuritySettings::default()
        };
        assert!(is_untrusted(
            &security_settings_set_impl(&state, label, open_everything)
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &github_tokens_list_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &github_token_set_impl(
                &state,
                label,
                SshKeyScope::Global,
                Zeroizing::new("ghp_stolen".to_owned()),
            )
            .await
            .unwrap_err()
        ));
        assert!(is_untrusted(
            &github_token_delete_impl(&state, label, SshKeyScope::Global)
                .await
                .unwrap_err()
        ));
    }

    // Nothing changed through the rejected calls.
    let win = TRUSTED_WINDOW_ACCESS;
    let view = access_view_impl(&state, win).await?;
    assert_eq!(view.access.pending.len(), 1, "the request still waits");
    assert!(view.access.grants.is_empty());
    assert_eq!(
        security_settings_get_impl(&state, win).await?.settings,
        SecuritySettings::default()
    );
    assert!(github_tokens_list_impl(&state, win)
        .await?
        .rows
        .iter()
        .all(|row| !row.has_token));
    for kind in [
        AUDIT_ACCESS_APPROVE,
        AUDIT_SECURITY_SETTINGS,
        AUDIT_GITHUB_TOKEN_SET,
    ] {
        assert!(audit_actors(&state.db, kind).await?.is_empty(), "{kind}");
    }

    // The trusted window can answer the request.
    let answered =
        access_resolve_impl(&state, win, &request_id, true, Some(GrantScope::Bot)).await?;
    assert_eq!(answered.status, "approved");
    Ok(())
}

#[tokio::test]
async fn the_view_lists_requests_grants_and_the_known_bots_and_projects() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = seeded_db().await?;
    let policy = policy_paths(tmp.path());

    let empty = access_view_for(&db).await?;
    assert!(empty.access.pending.is_empty() && empty.access.grants.is_empty());
    let option = |id: &str, label: &str| ScopeOption {
        id: id.to_owned(),
        label: label.to_owned(),
    };
    assert_eq!(
        empty.bots,
        vec![
            option("bot_main", "Main Coordinator (bot_main)"),
            option("bot_reviewer", "Code Reviewer (bot_reviewer)"),
            option("bot_solo", "Solo (bot_solo)"),
        ]
    );
    assert_eq!(empty.projects, vec![option("proj_app", "App (proj_app)")]);

    // A Bot id appears once, also when two projects have a Bot with that id.
    let (bots, projects) = scope_options(
        &[project_record("proj_a", "A"), project_record("proj_b", "B")],
        &[
            bot_record(Some("proj_a"), "bot_main", "Main"),
            bot_record(Some("proj_b"), "bot_main", "Main"),
        ],
    );
    assert_eq!(bots.len(), 1);
    assert_eq!(projects.len(), 2);

    let with_bot = subject("sess_1", Some("bot_main"), Some("proj_app"));
    let first = ask(
        &db,
        &policy,
        &with_bot,
        host("api.example.com"),
        "I need the <b>API</b>",
    )
    .await?;
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data)?;
    let second = ask(
        &db,
        &policy,
        &subject("sess_2", None, None),
        AccessRequest::Path {
            path: data,
            write: false,
        },
        "",
    )
    .await?;

    let view = access_view_for(&db).await?;
    let ids: Vec<&str> = view.access.pending.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec![first.as_str(), second.as_str()], "oldest first");
    let host_request = &view.access.pending[0];
    assert_eq!(host_request.summary, "Connect to api.example.com");
    assert_eq!(host_request.reason, "I need the <b>API</b>");
    assert_eq!(host_request.source, "bot");
    assert_eq!(
        host_request.scopes,
        vec![
            GrantScope::Once,
            GrantScope::Session,
            GrantScope::Bot,
            GrantScope::Project,
            GrantScope::Global
        ]
    );
    // A folder cannot be allowed once. A session without a Bot or project offers neither.
    assert_eq!(
        view.access.pending[1].scopes,
        vec![GrantScope::Session, GrantScope::Global]
    );

    // The shape the page reads.
    let json = serde_json::to_value(&view)?;
    for key in ["pending", "recent", "grants", "bots", "projects"] {
        assert!(json[key].is_array(), "{key}");
    }
    assert_eq!(json["pending"][0]["bot_id"], "bot_main");
    assert_eq!(
        json["pending"][0]["scopes"],
        serde_json::json!(["once", "session", "bot", "project", "global"])
    );
    assert_eq!(
        json["bots"][0],
        serde_json::json!({ "id": "bot_main", "label": "Main Coordinator (bot_main)" })
    );
    Ok(())
}

#[tokio::test]
async fn a_request_is_answered_only_with_a_scope_it_offers() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = seeded_db().await?;
    let policy = policy_paths(tmp.path());
    let with_bot = subject("sess_1", Some("bot_main"), Some("proj_app"));
    let host_request = ask(&db, &policy, &with_bot, host("api.example.com"), "").await?;
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data)?;
    let folder_request = ask(
        &db,
        &policy,
        &subject("sess_2", None, None),
        AccessRequest::Path {
            path: data,
            write: true,
        },
        "",
    )
    .await?;
    let other_host = ask(&db, &policy, &with_bot, host("tracker.example.org"), "").await?;

    // To allow, a scope is needed, and it must be one that the request offers.
    assert!(matches!(
        access_resolve_for(&db, &host_request, true, None).await,
        Err(DesktopError::InvalidArgument(_))
    ));
    for scope in [GrantScope::Once, GrantScope::Bot, GrantScope::Project] {
        assert!(
            matches!(
                access_resolve_for(&db, &folder_request, true, Some(scope)).await,
                Err(DesktopError::InvalidArgument(_))
            ),
            "{scope:?}"
        );
    }
    let view = access_view_for(&db).await?;
    assert_eq!(
        view.access.pending.len(),
        3,
        "the refused answers changed nothing"
    );
    assert!(view.access.grants.is_empty());

    // Allow for the Bot: the grant is stored for that Bot.
    let answered = access_resolve_for(&db, &host_request, true, Some(GrantScope::Bot)).await?;
    assert_eq!(answered.status, "approved");
    assert_eq!(answered.grant_scope.as_deref(), Some("bot"));
    // Allow once: nothing is stored.
    access_resolve_for(&db, &other_host, true, Some(GrantScope::Once)).await?;
    // Deny needs no scope.
    let denied = access_resolve_for(&db, &folder_request, false, None).await?;
    assert_eq!(denied.status, "denied");

    let view = access_view_for(&db).await?;
    assert!(view.access.pending.is_empty());
    assert_eq!(view.access.recent.len(), 3);
    assert_eq!(view.access.grants.len(), 1);
    let grant = &view.access.grants[0];
    assert_eq!(
        (grant.scope, grant.scope_id.as_str(), grant.kind.as_str()),
        (GrantScope::Bot, "bot_main", "network_host")
    );
    assert_eq!(grant.summary, "Connect to api.example.com");

    // A second answer is refused with a plain sentence, and so is an unknown request.
    let again = access_resolve_for(&db, &host_request, false, None)
        .await
        .unwrap_err();
    assert!(matches!(again, DesktopError::Access(_)));
    assert_eq!(again.to_string(), "This request is already approved.");
    assert!(matches!(
        access_resolve_for(&db, "no_such_request", true, Some(GrantScope::Global)).await,
        Err(DesktopError::Access(_))
    ));

    assert_eq!(
        audit_actors(&db, AUDIT_ACCESS_APPROVE).await?,
        vec![ACCESS_ACTOR, ACCESS_ACTOR]
    );
    assert_eq!(
        audit_actors(&db, AUDIT_ACCESS_DENY).await?,
        vec![ACCESS_ACTOR]
    );
    Ok(())
}

#[tokio::test]
async fn grants_are_added_by_hand_and_removed() -> Result<()> {
    let tmp = TempDir::new()?;
    let db = seeded_db().await?;
    let policy = policy_paths(tmp.path());
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join("data"))?;
    std::fs::create_dir_all(home.join(".ssh"))?;

    // A folder below the user's home, typed with `~`.
    let folder = access_grant_add_for(
        &db,
        &policy,
        GrantAddInput {
            write: true,
            ..grant_input(
                GrantKind::Path,
                "~/data",
                GrantScope::Project,
                Some("proj_app"),
            )
        },
    )
    .await?;
    assert_eq!(folder.kind, "path");
    assert_eq!(
        (folder.scope, folder.scope_id.as_str()),
        (GrantScope::Project, "proj_app")
    );
    assert_eq!(
        folder.summary,
        format!(
            "Read and change files in {}",
            std::fs::canonicalize(home.join("data"))?.display()
        )
    );

    // A host pattern for every Bot. The name is cleaned.
    let pattern = access_grant_add_for(
        &db,
        &policy,
        grant_input(
            GrantKind::NetworkHost,
            " *.Example.com. ",
            GrantScope::Global,
            Some("ignored"),
        ),
    )
    .await?;
    assert_eq!(pattern.summary, "Connect to *.example.com");
    assert_eq!(
        (pattern.scope, pattern.scope_id.as_str()),
        (GrantScope::Global, "")
    );
    access_grant_add_for(
        &db,
        &policy,
        grant_input(
            GrantKind::NetworkHost,
            "api.internal",
            GrantScope::Bot,
            Some("bot_solo"),
        ),
    )
    .await?;

    // What the window refuses.
    let refused = [
        // Scopes that the form does not offer.
        grant_input(
            GrantKind::NetworkHost,
            "a.com",
            GrantScope::Session,
            Some("sess_1"),
        ),
        grant_input(GrantKind::NetworkHost, "a.com", GrantScope::Once, None),
        // Unknown or missing Bot and project.
        grant_input(
            GrantKind::NetworkHost,
            "a.com",
            GrantScope::Bot,
            Some("bot_nope"),
        ),
        grant_input(GrantKind::NetworkHost, "a.com", GrantScope::Bot, None),
        grant_input(
            GrantKind::NetworkHost,
            "a.com",
            GrantScope::Project,
            Some("bot_main"),
        ),
        // Not a host name, and a host with a port.
        grant_input(
            GrantKind::NetworkHost,
            "https://a.com/x",
            GrantScope::Global,
            None,
        ),
        grant_input(GrantKind::NetworkHost, "", GrantScope::Global, None),
        grant_input(
            GrantKind::NetworkHost,
            "a.com:443",
            GrantScope::Global,
            None,
        ),
        // The deny list wins. A relative path and an empty path are no folder.
        grant_input(GrantKind::Path, "~/.ssh", GrantScope::Global, None),
        grant_input(GrantKind::Path, "relative/dir", GrantScope::Global, None),
        grant_input(GrantKind::Path, "  ", GrantScope::Global, None),
    ];
    for input in refused {
        let shown = format!("{input:?}");
        assert!(
            access_grant_add_for(&db, &policy, input).await.is_err(),
            "{shown}"
        );
    }
    let deny_list = access_grant_add_for(
        &db,
        &policy,
        grant_input(GrantKind::Path, "~/.ssh", GrantScope::Global, None),
    )
    .await
    .unwrap_err();
    assert!(deny_list.to_string().contains("deny list"), "{deny_list}");

    let view = access_view_for(&db).await?;
    assert_eq!(view.access.grants.len(), 3, "refused grants are not stored");

    // The shape the page sends.
    let from_page: GrantAddInput = serde_json::from_value(serde_json::json!({
        "kind": "network_host", "value": "a.com", "scope": "global", "scope_id": null
    }))?;
    assert_eq!(
        from_page,
        grant_input(GrantKind::NetworkHost, "a.com", GrantScope::Global, None)
    );

    assert!(access_grant_revoke_for(&db, &folder.id).await?);
    assert!(!access_grant_revoke_for(&db, &folder.id).await?);
    assert_eq!(access_view_for(&db).await?.access.grants.len(), 2);
    assert_eq!(audit_actors(&db, AUDIT_ACCESS_APPROVE).await?.len(), 3);
    assert_eq!(
        audit_actors(&db, AUDIT_ACCESS_REVOKE).await?,
        vec![ACCESS_ACTOR]
    );
    Ok(())
}

#[test]
fn host_names_are_cleaned_and_everything_else_is_refused() -> Result<()> {
    assert_eq!(clean_host_pattern(" GitHub.com. ")?, "github.com");
    assert_eq!(
        clean_host_pattern("*.githubusercontent.com")?,
        "*.githubusercontent.com"
    );
    assert_eq!(clean_host_pattern("*")?, "*");
    assert_eq!(clean_host_pattern("fe80::1")?, "fe80::1");
    for bad in [
        "",
        "  ",
        "*.",
        "two words",
        "https://a.com",
        "a.com/path",
        "a.com:443",
    ] {
        assert!(
            matches!(
                clean_host_pattern(bad),
                Err(DesktopError::InvalidArgument(_))
            ),
            "{bad:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn security_settings_are_read_and_stored_with_an_audit_row() -> Result<()> {
    let db = seeded_db().await?;
    let manifests = builtin_extension_manifests();

    let view = security_settings_get_for(&db, &manifests).await;
    assert_eq!(view.settings, SecuritySettings::default());
    let ids: Vec<&str> = view.extensions.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            GIT_EXTENSION_ID,
            SSH_EXTENSION_ID,
            GH_EXTENSION_ID,
            bs_security::DOCKER_EXTENSION_ID,
            bs_security::TOOLCHAIN_EXTENSION_ID,
            bs_security::SELF_DEV_EXTENSION_ID
        ]
    );
    // Every built-in extension is on by default, except Docker (it can reach the whole
    // machine), the toolchain (it opens host toolchain folders) and self-dev (the Bot can
    // propose a change to the app itself).
    let off_by_default = [
        bs_security::DOCKER_EXTENSION_ID,
        bs_security::TOOLCHAIN_EXTENSION_ID,
        bs_security::SELF_DEV_EXTENSION_ID,
    ];
    assert!(view.extensions.iter().all(|e| !e.description.is_empty()
        && e.default_enabled == !off_by_default.contains(&e.id.as_str())));
    assert_eq!(view.default_egress_allowlist, DEFAULT_EGRESS_ALLOWLIST);

    // The page changes the settings it got and sends all of them back, as JSON.
    let mut json = serde_json::to_value(&view.settings)?;
    json["network_mode"] = "proxy".into();
    json["ssh_host_approval"] = false.into();
    json["extensions"][GH_EXTENSION_ID] = false.into();
    json["egress_allowlist"] =
        serde_json::json!([" Api.Example.com ", "api.example.com", "", "*.npmjs.org"]);
    json["bots"]["bot_main"] = serde_json::json!({
        "extensions": { SSH_EXTENSION_ID: false }, "network_mode": null
    });
    json["projects"]["proj_app"] = serde_json::json!({ "extensions": {}, "network_mode": "open" });
    // A scope where everything follows is dropped.
    json["bots"]["bot_solo"] = serde_json::json!({ "extensions": {}, "network_mode": null });
    let from_page: SecuritySettings = serde_json::from_value(json)?;

    let saved = security_settings_set_for(&db, &manifests, from_page).await?;
    let settings = &saved.settings;
    assert_eq!(settings.network_mode, NetworkMode::Proxy);
    assert!(!settings.ssh_host_approval);
    assert_eq!(
        settings.egress_allowlist,
        vec!["api.example.com", "*.npmjs.org"]
    );
    assert_eq!(settings.bots.keys().collect::<Vec<_>>(), vec!["bot_main"]);
    assert!(!settings.extension_enabled(GH_EXTENSION_ID, true, Some("bot_main"), Some("proj_app")));
    assert!(!settings.extension_enabled(SSH_EXTENSION_ID, true, Some("bot_main"), None));
    assert!(settings.extension_enabled(SSH_EXTENSION_ID, true, Some("bot_solo"), None));
    assert_eq!(
        settings.network_mode_for(Some("bot_main"), Some("proj_app")),
        NetworkMode::Open
    );
    assert_eq!(saved.extensions, view.extensions);
    assert_eq!(security_settings_get_for(&db, &manifests).await, saved);
    assert_eq!(
        serde_json::to_value(&saved)?["settings"]["network_mode"],
        "proxy"
    );

    // An entry that can never match is refused, and nothing is stored.
    for bad in ["https://example.com/path", "example.com:443", "two words"] {
        let mut broken = saved.settings.clone();
        broken.egress_allowlist.push(bad.to_owned());
        assert!(
            matches!(
                security_settings_set_for(&db, &manifests, broken).await,
                Err(DesktopError::InvalidArgument(_))
            ),
            "{bad}"
        );
    }
    assert_eq!(security_settings_get_for(&db, &manifests).await, saved);

    // "Reset to defaults" sends the default list back.
    let mut reset = saved.settings.clone();
    reset.egress_allowlist = saved.default_egress_allowlist.clone();
    let reset = security_settings_set_for(&db, &manifests, reset).await?;
    assert_eq!(reset.settings.egress_allowlist, DEFAULT_EGRESS_ALLOWLIST);

    assert_eq!(
        audit_actors(&db, AUDIT_SECURITY_SETTINGS).await?,
        vec![ACCESS_ACTOR, ACCESS_ACTOR],
        "one row for each change that was stored"
    );
    Ok(())
}

#[tokio::test]
async fn github_tokens_are_stored_and_deleted_but_never_returned() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let win = TRUSTED_WINDOW_ACCESS;
    seed_workspace(&state).await?;
    let main_bot = SshKeyScope::Bot {
        project_id: Some(ProjectId::new("proj_app")),
        bot_id: BotId::new("bot_main"),
    };
    let token = "ghp_secretTokenValue123";

    let view = github_tokens_list_impl(&state, win).await?;
    assert!(view.available);
    let scopes: Vec<SshKeyScope> = view.rows.iter().map(|r| r.scope.clone()).collect();
    assert_eq!(
        scopes,
        vec![
            SshKeyScope::Global,
            SshKeyScope::Project {
                project_id: ProjectId::new("proj_app")
            },
            main_bot.clone(),
            // bot_main is a global Bot attached to proj_app: its own scope comes with the
            // other global Bots.
            SshKeyScope::Bot {
                project_id: None,
                bot_id: BotId::new("bot_main")
            },
            SshKeyScope::Bot {
                project_id: None,
                bot_id: BotId::new("bot_solo")
            },
        ]
    );
    assert!(view.rows.iter().all(|r| !r.has_token));

    let stored = github_token_set_impl(
        &state,
        win,
        main_bot.clone(),
        Zeroizing::new(token.to_owned()),
    )
    .await?;
    assert_eq!(stored.label, "Main Coordinator (bot_main)");
    assert!(stored.has_token);
    let view = github_tokens_list_impl(&state, win).await?;
    assert_eq!(view.rows.iter().filter(|r| r.has_token).count(), 1);
    assert!(view.rows.iter().any(|r| r == &stored));
    // The shape the page reads. No answer holds the token.
    assert_eq!(
        serde_json::to_value(&stored)?,
        serde_json::json!({
            "scope": { "scope": "bot", "project_id": "proj_app", "bot_id": "bot_main" },
            "label": "Main Coordinator (bot_main)",
            "has_token": true,
        })
    );
    assert!(!serde_json::to_string(&view)?.contains(token));

    // The vault holds it, for the session gateway.
    let tokens = state
        .github_tokens
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no token store"))?;
    assert_eq!(
        tokens
            .token(&GithubTokenStore::secret_name(&main_bot))?
            .as_str(),
        token
    );

    // A second token replaces the first.
    github_token_set_impl(
        &state,
        win,
        main_bot.clone(),
        Zeroizing::new("ghp_second".to_owned()),
    )
    .await?;
    assert_eq!(
        tokens
            .token(&GithubTokenStore::secret_name(&main_bot))?
            .as_str(),
        "ghp_second"
    );

    // Unknown Bots get no token. A token is one word.
    let unknown = SshKeyScope::Bot {
        project_id: None,
        bot_id: BotId::new("bot_ghost"),
    };
    assert!(matches!(
        github_token_set_impl(&state, win, unknown, Zeroizing::new(token.to_owned())).await,
        Err(DesktopError::NotFound(_))
    ));
    assert!(matches!(
        github_token_set_impl(
            &state,
            win,
            SshKeyScope::Global,
            Zeroizing::new("two words".to_owned())
        )
        .await,
        Err(DesktopError::Vault(_))
    ));

    assert!(github_token_delete_impl(&state, win, main_bot.clone()).await?);
    assert!(!github_token_delete_impl(&state, win, main_bot.clone()).await?);
    let view = github_tokens_list_impl(&state, win).await?;
    assert!(view.rows.iter().all(|r| !r.has_token));

    let set_rows = state
        .db
        .audit()
        .list_audit_logs(None, Some(AUDIT_GITHUB_TOKEN_SET))
        .await?;
    let delete_rows = state
        .db
        .audit()
        .list_audit_logs(None, Some(AUDIT_GITHUB_TOKEN_DELETE))
        .await?;
    assert_eq!(
        set_rows.len(),
        2,
        "store and replace; refused calls write no row"
    );
    assert_eq!(
        delete_rows.len(),
        1,
        "deleting a missing token writes no row"
    );
    for entry in set_rows.iter().chain(&delete_rows) {
        assert_eq!(entry.actor, ACCESS_ACTOR);
        assert_eq!(entry.target, "github_token:Bot bot_main");
        assert_eq!(entry.decision, "applied");
        assert_eq!(entry.details["scope"], serde_json::to_value(&main_bot)?);
        let details = entry.details.to_string();
        assert!(!details.contains(token) && !details.contains("ghp_"));
    }
    let replaced: Vec<bool> = set_rows
        .iter()
        .filter_map(|e| e.details["replaced"].as_bool())
        .collect();
    assert!(replaced.contains(&true) && replaced.contains(&false));
    Ok(())
}

#[tokio::test]
async fn without_a_secret_store_the_window_says_so_and_stores_no_token() -> Result<()> {
    let tmp = TempDir::new()?;
    let mut state = new_state(&tmp).await?;
    state.github_tokens = None;
    let win = TRUSTED_WINDOW_ACCESS;

    let view = github_tokens_list_impl(&state, win).await?;
    assert!(!view.available);
    assert!(view.rows.is_empty());
    assert!(matches!(
        github_token_set_impl(
            &state,
            win,
            SshKeyScope::Global,
            Zeroizing::new("ghp_x".to_owned())
        )
        .await,
        Err(DesktopError::SecretStoreUnavailable)
    ));
    assert!(matches!(
        github_token_delete_impl(&state, win, SshKeyScope::Global).await,
        Err(DesktopError::SecretStoreUnavailable)
    ));
    Ok(())
}

#[test]
fn the_window_opens_once_for_each_new_request() {
    // Nothing waits: nothing opens.
    let mut watcher = PendingRequestWatcher::default();
    assert!(!watcher.observe(None));
    // A new request opens the window once.
    assert!(watcher.observe(Some((1_000, "req_a"))));
    assert!(!watcher.observe(Some((1_000, "req_a"))));
    // A newer one opens it again.
    assert!(watcher.observe(Some((2_000, "req_b"))));
    assert!(!watcher.observe(Some((2_000, "req_b"))));
    // The user answers `req_b`. The older `req_a` is the newest again: no second focus.
    assert!(!watcher.observe(Some((1_000, "req_a"))));
    // Everything is answered, then a new request arrives.
    assert!(!watcher.observe(None));
    assert!(watcher.observe(Some((3_000, "req_c"))));
    // Two requests in the same millisecond: the later id is newer.
    assert!(watcher.observe(Some((3_000, "req_d"))));
    assert!(!watcher.observe(Some((3_000, "req_c"))));

    // A request that already waited when the app started does not open the window.
    let mut watcher = PendingRequestWatcher::default();
    assert!(!watcher.observe(Some((1_000, "req_old"))));
    assert!(!watcher.observe(Some((1_000, "req_old"))));
    assert!(watcher.observe(Some((2_000, "req_new"))));
}

/// Secrets for package extensions: only names come back, the vault name has the `ext.` prefix,
/// and only the Access window may call the commands.
#[tokio::test]
async fn extension_secrets_are_stored_under_their_own_prefix_and_never_returned() -> Result<()> {
    use bs_desktop::access_commands::{
        extension_secret_delete_impl, extension_secret_set_impl, extension_secrets_list_impl,
        user_ssh_keys_list_impl, AUDIT_EXTENSION_SECRET_DELETE, AUDIT_EXTENSION_SECRET_SET,
    };
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let win = TRUSTED_WINDOW_ACCESS;
    let value = "linear-secret-value-0123456789";

    for label in ["main-skin", TRUSTED_WINDOW_SETTINGS, "core-approval"] {
        assert!(is_untrusted(
            &extension_secrets_list_impl(&state, label)
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &extension_secret_set_impl(&state, label, "linear", Zeroizing::new(value.to_owned()))
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &extension_secret_delete_impl(&state, label, "linear")
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &user_ssh_keys_list_impl(&state, label).await.unwrap_err()
        ));
    }
    assert!(extension_secrets_list_impl(&state, win)
        .await?
        .names
        .is_empty());

    extension_secret_set_impl(&state, win, " linear ", Zeroizing::new(value.to_owned())).await?;
    let view = extension_secrets_list_impl(&state, win).await?;
    assert!(view.available);
    assert_eq!(view.names, vec!["linear"]);
    assert!(!serde_json::to_string(&view)?.contains(value));
    // The secret is in the vault under the prefix that package extensions may reach.
    assert_eq!(
        state.providers.store().get_secret("ext.linear")?.as_str(),
        value
    );
    // A name cannot leave the prefix or name another kind of secret.
    for bad in ["", "../provider", "a b", "x/y"] {
        assert!(
            extension_secret_set_impl(&state, win, bad, Zeroizing::new(value.to_owned()))
                .await
                .is_err(),
            "{bad}"
        );
    }
    assert!(
        extension_secret_set_impl(&state, win, "empty", Zeroizing::new("  ".to_owned()))
            .await
            .is_err()
    );

    assert!(extension_secret_delete_impl(&state, win, "linear").await?);
    assert!(!extension_secret_delete_impl(&state, win, "linear").await?);
    assert!(extension_secrets_list_impl(&state, win)
        .await?
        .names
        .is_empty());

    assert_eq!(
        audit_actors(&state.db, AUDIT_EXTENSION_SECRET_SET)
            .await?
            .len(),
        1
    );
    assert_eq!(
        audit_actors(&state.db, AUDIT_EXTENSION_SECRET_DELETE)
            .await?
            .len(),
        1
    );
    let logs = state.db.audit().list_audit_logs(None, None).await?;
    assert!(logs
        .iter()
        .all(|log| !log.details.to_string().contains(value) && !log.target.contains(value)));
    Ok(())
}

#[tokio::test]
async fn bot_secrets_are_managed_only_from_the_access_window_and_never_returned() -> Result<()> {
    use bs_desktop::access_commands::{
        bot_secret_delete_impl, bot_secret_set_impl, bot_secrets_list_impl, BotSecretSetInput,
    };
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let win = TRUSTED_WINDOW_ACCESS;
    let value = "sk_live_bot_secret_0123456789";
    let input = |value: Option<&str>, hosts: &[&str]| BotSecretSetInput {
        name: "stripe".to_owned(),
        allowed_domains: hosts.iter().map(|h| (*h).to_owned()).collect(),
        require_per_use_approval: false,
        note: String::new(),
        value: value.map(ToOwned::to_owned),
    };

    for label in ["main-skin", TRUSTED_WINDOW_SETTINGS, "core-approval"] {
        assert!(is_untrusted(
            &bot_secrets_list_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &bot_secret_set_impl(&state, label, input(Some(value), &["api.stripe.com"]))
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &bot_secret_delete_impl(&state, label, "stripe")
                .await
                .unwrap_err()
        ));
    }

    // A new secret needs a value and a host.
    assert!(
        bot_secret_set_impl(&state, win, input(None, &["api.stripe.com"]))
            .await
            .is_err()
    );
    assert!(bot_secret_set_impl(&state, win, input(Some(value), &[]))
        .await
        .is_err());

    let saved = bot_secret_set_impl(&state, win, input(Some(value), &["API.stripe.com"])).await?;
    assert!(saved.stored);
    assert_eq!(saved.allowed_domains, vec!["api.stripe.com".to_owned()]);
    assert_eq!(
        state.providers.store().get_secret("bot.stripe")?.as_str(),
        value
    );
    // The stored value is scrubbed from what the app shows.
    assert_eq!(
        state.scrubber.current().scrub_str(&format!("echo {value}")),
        "echo <REDACTED:bot.stripe>"
    );

    // New hosts without a value keep the value.
    bot_secret_set_impl(
        &state,
        win,
        input(None, &["api.stripe.com", "files.stripe.com"]),
    )
    .await?;
    let view = bot_secrets_list_impl(&state, win).await?;
    assert!(view.available);
    assert_eq!(view.secrets.len(), 1);
    assert_eq!(view.secrets[0].allowed_domains.len(), 2);
    assert!(!serde_json::to_string(&view)?.contains(value));

    assert!(bot_secret_delete_impl(&state, win, "stripe").await?);
    assert!(!bot_secret_delete_impl(&state, win, "stripe").await?);
    assert!(state.providers.store().get_secret("bot.stripe").is_err());
    assert!(bot_secrets_list_impl(&state, win).await?.secrets.is_empty());
    Ok(())
}

#[tokio::test]
async fn integrations_are_managed_only_from_the_access_window_and_secrets_never_return(
) -> Result<()> {
    use bs_desktop::integration_commands::{
        integrations_hook_add_impl, integrations_hook_remove_impl, integrations_set_slack_impl,
        integrations_set_webhooks_impl, integrations_slack_token_impl, integrations_view_impl,
    };
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    let win = TRUSTED_WINDOW_ACCESS;
    let secret = "whsec_desktop_0123456789";
    let token = "xapp-1-DESKTOP-0123456789";

    for label in ["main-skin", TRUSTED_WINDOW_SETTINGS, "core-approval"] {
        assert!(is_untrusted(
            &integrations_view_impl(&state, label).await.unwrap_err()
        ));
        assert!(is_untrusted(
            &integrations_hook_add_impl(
                &state,
                label,
                "github",
                "repo",
                Zeroizing::new(secret.to_owned())
            )
            .await
            .unwrap_err()
        ));
        assert!(is_untrusted(
            &integrations_set_webhooks_impl(&state, label, true, "127.0.0.1".to_owned(), 8787)
                .await
                .unwrap_err()
        ));
        assert!(is_untrusted(
            &integrations_slack_token_impl(&state, label, Some(Zeroizing::new(token.to_owned())))
                .await
                .unwrap_err()
        ));
    }

    let view = integrations_hook_add_impl(
        &state,
        win,
        "github",
        "repo",
        Zeroizing::new(secret.to_owned()),
    )
    .await?;
    assert_eq!(view.settings.webhooks.hooks.len(), 1);
    assert!(view.hooks_without_secret.is_empty());
    assert_eq!(
        state
            .providers
            .store()
            .get_secret("integration.webhook.github.repo")?
            .as_str(),
        secret
    );
    // Bad input is refused.
    assert!(integrations_hook_add_impl(
        &state,
        win,
        "gitlab",
        "x",
        Zeroizing::new(secret.to_owned())
    )
    .await
    .is_err());
    assert!(
        integrations_set_webhooks_impl(&state, win, false, "not-an-ip".to_owned(), 8787)
            .await
            .is_err()
    );

    // The listener starts on a free port and stops again.
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let view =
        integrations_set_webhooks_impl(&state, win, true, "127.0.0.1".to_owned(), port).await?;
    assert_eq!(
        view.status.webhook_listening.as_deref(),
        Some(format!("http://127.0.0.1:{port}").as_str())
    );
    let view =
        integrations_set_webhooks_impl(&state, win, false, "127.0.0.1".to_owned(), port).await?;
    assert!(view.status.webhook_listening.is_none());

    let view =
        integrations_slack_token_impl(&state, win, Some(Zeroizing::new(token.to_owned()))).await?;
    assert!(view.slack_token_stored);
    let view = integrations_set_slack_impl(&state, win, false).await?;
    assert_eq!(view.status.slack, "off");
    let json = serde_json::to_string(&integrations_view_impl(&state, win).await?)?;
    assert!(!json.contains(secret) && !json.contains(token));

    let view = integrations_hook_remove_impl(&state, win, "github", "repo").await?;
    assert!(view.settings.webhooks.hooks.is_empty());
    assert!(state
        .providers
        .store()
        .get_secret("integration.webhook.github.repo")
        .is_err());
    Ok(())
}
