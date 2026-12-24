//! IPC commands of the Access & Security page of the trusted Settings window: access requests,
//! grants, the settings of the security layer, and GitHub tokens for Bots.
//!
//! **Security boundary (`SEC-U2`, `SEC-U3`, `SEC-S3`):** these commands decide what a Bot can
//! reach. Only the compiled-in Access & Security page (caller label `core-access`, see
//! [`crate::trusted_ui::caller_label`]) may call them. A GitHub token goes from the page to the
//! vault. No command returns a token.
//!
//! Each command has three layers:
//! - `*_for`: the body. It works on [`StorageDb`] alone, so tests need no window.
//! - `*_impl`: the caller check, then the body with the state of the desktop host.
//! - the Tauri command: reads the caller label of the window and calls `*_impl`.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{ensure_approval_caller, now_ms_i64};
use crate::ssh_keys_commands::{blocking, known_scope_label, ssh_key_scopes};
use crate::state::DesktopHostState;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_ACCESS};
use bs_proto::BotId;
use bs_runtime::access::{
    add_grant, load_access_view, load_settings, resolve_request, revoke_grant, save_settings,
    AccessGrantView, AccessRequestView, AccessView,
};
use bs_runtime::sandbox_policy::SandboxPolicyPaths;
use bs_runtime::security_host::{extension_secret_name, EXTENSION_SECRET_NAME_PREFIX};
use bs_runtime::ssh_broker::UserAgentKey;
use bs_security::{
    AccessRequest, ExtensionManifest, GrantScope, SecuritySettings, DEFAULT_EGRESS_ALLOWLIST,
};
use bs_storage::{BotRecord, NewAuditLog, ProjectRecord, StorageDb};
use bs_vault::{GithubTokenStore, SecretStore, SshKeyScope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{State, WebviewWindow};
use zeroize::Zeroizing;

/// Audit actor of every change made in the Access & Security window.
pub const ACCESS_ACTOR: &str = "user";
/// Audit `action_kind` for storing or replacing a GitHub token.
pub const AUDIT_GITHUB_TOKEN_SET: &str = "github_token.set";
/// Audit `action_kind` for deleting a GitHub token.
pub const AUDIT_GITHUB_TOKEN_DELETE: &str = "github_token.delete";

/// Only the Access & Security page of the Core-owned Settings window (caller label
/// `"core-access"`) may read or change access and security settings.
pub fn ensure_trusted_access_caller(window_label: &str) -> Result<()> {
    if window_label == TRUSTED_WINDOW_ACCESS {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

// --- Requests and grants ------------------------------------------------------------------

/// One Bot or project that the window offers in a select.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeOption {
    /// Bot id or project id. A grant and an override use this value.
    pub id: String,
    /// Name for the user: the display name plus the id.
    pub label: String,
}

/// Result of [`access_view`]: requests, grants, and the known Bots and projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessWindowView {
    /// `pending`, `recent` and `grants`.
    #[serde(flatten)]
    pub access: AccessView,
    /// Every known Bot. A Bot id appears once.
    pub bots: Vec<ScopeOption>,
    /// Every known project.
    pub projects: Vec<ScopeOption>,
}

/// What a grant added by hand opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantKind {
    /// A folder. `write` says whether the Bot may also change files.
    #[serde(alias = "folder")]
    Path,
    /// A network host (`example.com` or `*.example.com`). It covers every port.
    #[serde(alias = "host")]
    NetworkHost,
}

/// Input of [`access_grant_add`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantAddInput {
    pub kind: GrantKind,
    /// The folder path or the host.
    pub value: String,
    /// Folder only: also allow changes.
    #[serde(default)]
    pub write: bool,
    /// `bot`, `project` or `global`.
    pub scope: GrantScope,
    /// Bot id or project id. Not used for `global`.
    #[serde(default)]
    pub scope_id: Option<String>,
}

/// The known Bots and projects as `(bots, projects)`, in the order of the SSH Keys window.
pub fn scope_options(
    projects: &[ProjectRecord],
    bots: &[BotRecord],
) -> (Vec<ScopeOption>, Vec<ScopeOption>) {
    let mut bot_options: Vec<ScopeOption> = Vec::new();
    let mut project_options = Vec::new();
    for (scope, label) in ssh_key_scopes(projects, bots) {
        match scope {
            SshKeyScope::Global => {}
            SshKeyScope::Project { project_id } => project_options.push(ScopeOption {
                id: project_id.as_str().to_owned(),
                label,
            }),
            // Grants and overrides name a Bot by its id alone.
            SshKeyScope::Bot { bot_id, .. } => {
                if !bot_options.iter().any(|known| known.id == bot_id.as_str()) {
                    bot_options.push(ScopeOption {
                        id: bot_id.as_str().to_owned(),
                        label,
                    });
                }
            }
        }
    }
    (bot_options, project_options)
}

async fn known_scope_options(db: &StorageDb) -> Result<(Vec<ScopeOption>, Vec<ScopeOption>)> {
    let projects = db.projects().list_projects().await?;
    let bots = db.bots().list_all_bots().await?;
    Ok(scope_options(&projects, &bots))
}

/// Cleans a host name or a host pattern (`example.com`, `*.example.com`, `*`) for a grant or
/// the allowlist. Refuses text that is not one.
///
/// A port is refused too. The gateway asks per host, so an entry with a port would never
/// match.
pub fn clean_host_pattern(raw: &str) -> Result<String> {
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
        return Err(DesktopError::InvalidArgument(format!(
            "`{}` is not a host name. Use a name such as `example.com` or `*.example.com`.",
            raw.trim()
        )));
    }
    // One colon is `host:port`. More colons are an IPv6 address.
    if name.matches(':').count() == 1 {
        return Err(DesktopError::InvalidArgument(format!(
            "`{name}` has a port. Type the host name only; it covers every port."
        )));
    }
    Ok(format!("{prefix}{name}"))
}

/// Expands a leading `~` against the user's home. Other paths stay as they are.
fn expand_home(raw: &str, policy_paths: &SandboxPolicyPaths) -> PathBuf {
    let text = raw.trim();
    match (&policy_paths.user_home, text.strip_prefix('~')) {
        (Some(home), Some("")) => home.clone(),
        (Some(home), Some(rest)) if rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(text),
    }
}

/// Everything the window shows about requests and grants, plus the known Bots and projects.
pub async fn access_view_for(db: &StorageDb) -> Result<AccessWindowView> {
    let access = load_access_view(db).await?;
    let (bots, projects) = known_scope_options(db).await?;
    Ok(AccessWindowView {
        access,
        bots,
        projects,
    })
}

/// Answers a waiting request. Audited by the access layer.
///
/// To allow a request, `scope` is needed. It must be one of the scopes that the request
/// offers, because the page shows only those.
pub async fn access_resolve_for(
    db: &StorageDb,
    request_id: &str,
    approve: bool,
    scope: Option<GrantScope>,
) -> Result<AccessRequestView> {
    let scope = if approve {
        let scope = scope.ok_or_else(|| {
            DesktopError::InvalidArgument("Choose how far the permission reaches.".to_owned())
        })?;
        let pending = load_access_view(db).await?.pending;
        // A request that no longer waits gets its message from the access layer below.
        if let Some(request) = pending.iter().find(|request| request.id == request_id) {
            if !request.scopes.contains(&scope) {
                return Err(DesktopError::InvalidArgument(format!(
                    "The scope `{}` is not possible for this request.",
                    scope.as_str()
                )));
            }
        }
        scope
    } else {
        GrantScope::Once
    };
    resolve_request(db, request_id, approve, scope, ACCESS_ACTOR)
        .await
        .map_err(DesktopError::Access)
}

/// Adds a grant by hand. Audited by the access layer.
///
/// The scope is `bot`, `project` or `global`. A Bot or project must be a known one. A folder on
/// the deny list is refused.
pub async fn access_grant_add_for(
    db: &StorageDb,
    policy_paths: &SandboxPolicyPaths,
    input: GrantAddInput,
) -> Result<AccessGrantView> {
    let scope_id = input.scope_id.as_deref().unwrap_or_default().trim();
    let (bots, projects) = known_scope_options(db).await?;
    let scope_id = match input.scope {
        GrantScope::Global => "",
        GrantScope::Bot if bots.iter().any(|bot| bot.id == scope_id) => scope_id,
        GrantScope::Project if projects.iter().any(|project| project.id == scope_id) => scope_id,
        GrantScope::Bot => {
            return Err(DesktopError::NotFound(format!("no such Bot: `{scope_id}`")));
        }
        GrantScope::Project => {
            return Err(DesktopError::NotFound(format!(
                "no such project: `{scope_id}`"
            )));
        }
        GrantScope::Once | GrantScope::Session => {
            return Err(DesktopError::InvalidArgument(
                "A grant that you add by hand needs the scope bot, project or global.".to_owned(),
            ));
        }
    };
    let what = match input.kind {
        GrantKind::Path => {
            if input.value.trim().is_empty() {
                return Err(DesktopError::InvalidArgument(
                    "Type the full path of the folder.".to_owned(),
                ));
            }
            AccessRequest::Path {
                path: expand_home(&input.value, policy_paths),
                write: input.write,
            }
        }
        GrantKind::NetworkHost => AccessRequest::NetworkHost {
            host: clean_host_pattern(&input.value)?,
            port: None,
        },
    };
    add_grant(db, policy_paths, what, input.scope, scope_id, ACCESS_ACTOR)
        .await
        .map_err(DesktopError::Access)
}

/// Removes a grant. Audited by the access layer. Returns `false` if it did not exist.
pub async fn access_grant_revoke_for(db: &StorageDb, grant_id: &str) -> Result<bool> {
    revoke_grant(db, grant_id, ACCESS_ACTOR)
        .await
        .map_err(DesktopError::Access)
}

/// The grants that the Bot `bot_id` has now: its own, those of its sessions, those of the
/// Projects it works in, and those of every Bot. Newest first.
pub async fn bot_grants_for(db: &StorageDb, bot_id: &BotId) -> Result<Vec<AccessGrantView>> {
    let sessions: BTreeSet<String> = db
        .sessions()
        .list_sessions(None, Some(bot_id))
        .await?
        .into_iter()
        .map(|session| session.session_id.into_inner())
        .collect();
    let mut projects = BTreeSet::new();
    for bot in db.bots().list_all_bots().await? {
        if &bot.bot_id == bot_id {
            projects.extend(bs_runtime::bots::bot_project_ids(db, &bot).await?);
        }
    }
    let applies = |grant: &AccessGrantView| match grant.scope {
        GrantScope::Global => true,
        GrantScope::Bot => grant.scope_id == bot_id.as_str(),
        GrantScope::Project => projects.iter().any(|p| p.as_str() == grant.scope_id),
        GrantScope::Session | GrantScope::Once => sessions.contains(&grant.scope_id),
    };
    let mut grants = load_access_view(db).await?.grants;
    grants.retain(applies);
    Ok(grants)
}

/// Takes back a grant of the Bot `bot_id`: its own, or one of its sessions. A grant of a Project
/// or of every Bot also concerns others; the Access & Security page removes it.
pub async fn bot_grant_take_back_for(
    db: &StorageDb,
    bot_id: &BotId,
    grant_id: &str,
) -> Result<bool> {
    let own = bot_grants_for(db, bot_id).await?.into_iter().any(|grant| {
        grant.id == grant_id && !matches!(grant.scope, GrantScope::Global | GrantScope::Project)
    });
    if !own {
        return Err(DesktopError::NotFound(format!(
            "a permission `{grant_id}` of `{bot_id}` alone"
        )));
    }
    access_grant_revoke_for(db, grant_id).await
}

// --- Settings of the security layer ---------------------------------------------------------

/// One sandbox extension as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionRow {
    pub id: String,
    /// One sentence: what the extension opens.
    pub description: String,
    /// Whether the extension is on when no setting names it.
    pub default_enabled: bool,
}

/// Result of [`security_settings_get`] and [`security_settings_set`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecuritySettingsView {
    pub settings: SecuritySettings,
    /// The registered sandbox extensions, in the order they run.
    pub extensions: Vec<ExtensionRow>,
    /// The allowlist of a new installation ("Reset to defaults").
    pub default_egress_allowlist: Vec<String>,
}

fn settings_view(
    settings: SecuritySettings,
    manifests: &[ExtensionManifest],
) -> SecuritySettingsView {
    SecuritySettingsView {
        settings,
        extensions: manifests
            .iter()
            .map(|manifest| ExtensionRow {
                id: manifest.id.clone(),
                description: manifest.description.clone(),
                default_enabled: manifest.default_enabled,
            })
            .collect(),
        default_egress_allowlist: DEFAULT_EGRESS_ALLOWLIST
            .iter()
            .map(|host| (*host).to_owned())
            .collect(),
    }
}

/// The manifests of the built-in sandbox extensions. Used when no agent runtime runs.
pub fn builtin_extension_manifests() -> Vec<ExtensionManifest> {
    bs_security::extensions::builtin()
        .iter()
        .map(|extension| extension.manifest().clone())
        .collect()
}

/// The settings of the security layer and the extensions they switch.
pub async fn security_settings_get_for(
    db: &StorageDb,
    manifests: &[ExtensionManifest],
) -> SecuritySettingsView {
    settings_view(load_settings(db).await, manifests)
}

/// Stores the settings of the security layer. Audited by the access layer.
///
/// An allowlist entry that is not a host name is refused, because it would never match.
pub async fn security_settings_set_for(
    db: &StorageDb,
    manifests: &[ExtensionManifest],
    mut settings: SecuritySettings,
) -> Result<SecuritySettingsView> {
    let mut allowlist = Vec::with_capacity(settings.egress_allowlist.len());
    for entry in &settings.egress_allowlist {
        if entry.trim().is_empty() {
            continue;
        }
        let host = clean_host_pattern(entry)?;
        allowlist.push(host);
    }
    settings.egress_allowlist = allowlist;
    let saved = save_settings(db, ACCESS_ACTOR, settings).await?;
    Ok(settings_view(saved, manifests))
}

fn extension_manifests(state: &DesktopHostState) -> Vec<ExtensionManifest> {
    match &state.agent_runtime {
        Some(runtime) => runtime.security_kernel().manifests(),
        None => builtin_extension_manifests(),
    }
}

// --- GitHub tokens for Bots -------------------------------------------------------------------

/// One line of the token list: a scope and whether it has a token. Never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubTokenRow {
    /// Owner of the token. The window sends this value back to store or delete the token.
    pub scope: SshKeyScope,
    /// Name for the user: `Global`, or the display name of the project or Bot plus its id.
    pub label: String,
    pub has_token: bool,
}

/// Result of [`github_tokens_list`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubTokensView {
    /// `false` when no secret store is available. `rows` is then empty.
    pub available: bool,
    /// The global scope, then each project followed by its Bots, then the Bots without a project.
    pub rows: Vec<GithubTokenRow>,
}

/// The rows of the token list: every scope of [`ssh_key_scopes`] and whether it has a token.
///
/// Blocking (the secret store may be the Keychain): call it through
/// `tokio::task::spawn_blocking`.
pub fn build_github_token_rows(
    tokens: &GithubTokenStore,
    projects: &[ProjectRecord],
    bots: &[BotRecord],
) -> Result<Vec<GithubTokenRow>> {
    ssh_key_scopes(projects, bots)
        .into_iter()
        .map(|(scope, label)| {
            let has_token = tokens.has(&scope)?;
            Ok(GithubTokenRow {
                scope,
                label,
                has_token,
            })
        })
        .collect()
}

/// Writes the audit row of a token change. It names the scope, never the token.
async fn audit_token(
    db: &StorageDb,
    action_kind: &str,
    scope: &SshKeyScope,
    details: serde_json::Value,
) -> Result<()> {
    db.audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: now_ms_i64(),
            actor: ACCESS_ACTOR.to_owned(),
            action_kind: action_kind.to_owned(),
            target: format!("github_token:{}", scope.label()),
            decision: "applied".to_owned(),
            details,
        })
        .await?;
    Ok(())
}

/// Lists every scope and whether it has a token. `available` is `false` (and there are no rows)
/// when no secret store is available.
pub async fn github_tokens_list_for(
    db: &StorageDb,
    tokens: Option<Arc<GithubTokenStore>>,
) -> Result<GithubTokensView> {
    let Some(tokens) = tokens else {
        return Ok(GithubTokensView {
            available: false,
            rows: Vec::new(),
        });
    };
    let projects = db.projects().list_projects().await?;
    let bots = db.bots().list_all_bots().await?;
    let rows = blocking(move || build_github_token_rows(&tokens, &projects, &bots)).await?;
    Ok(GithubTokensView {
        available: true,
        rows,
    })
}

/// Stores `token` for `scope` and replaces any existing one. Audited. Returns the new row.
pub async fn github_token_set_for(
    db: &StorageDb,
    tokens: Option<Arc<GithubTokenStore>>,
    scope: SshKeyScope,
    token: Zeroizing<String>,
) -> Result<GithubTokenRow> {
    let tokens = tokens.ok_or(DesktopError::SecretStoreUnavailable)?;
    let label = known_scope_label(db, &scope).await?;

    let token_scope = scope.clone();
    let replaced = blocking(move || {
        let replaced = tokens.has(&token_scope)?;
        tokens.set(&token_scope, token)?;
        Ok(replaced)
    })
    .await?;

    audit_token(
        db,
        AUDIT_GITHUB_TOKEN_SET,
        &scope,
        serde_json::json!({ "scope": &scope, "replaced": replaced }),
    )
    .await?;
    Ok(GithubTokenRow {
        scope,
        label,
        has_token: true,
    })
}

/// Deletes the token of `scope`. Audited. Returns `false` if the scope had no token.
pub async fn github_token_delete_for(
    db: &StorageDb,
    tokens: Option<Arc<GithubTokenStore>>,
    scope: SshKeyScope,
) -> Result<bool> {
    let tokens = tokens.ok_or(DesktopError::SecretStoreUnavailable)?;
    let token_scope = scope.clone();
    let existed = blocking(move || Ok(tokens.delete(&token_scope)?)).await?;
    if existed {
        audit_token(
            db,
            AUDIT_GITHUB_TOKEN_DELETE,
            &scope,
            serde_json::json!({ "scope": &scope }),
        )
        .await?;
    }
    Ok(existed)
}

// --- The user's own SSH keys ---------------------------------------------------------------

/// Result of [`user_ssh_keys_list`]: the public keys in the user's own SSH agent.
///
/// The window links one of them to Bots by adding it to `linked_ssh_keys` of the settings. The
/// key itself stays in the user's agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSshKeysView {
    /// Why no key can be listed, when that is the case.
    pub note: Option<String>,
    pub keys: Vec<UserAgentKey>,
}

/// Lists the public keys of the user's own SSH agent.
pub async fn user_ssh_keys_list_impl(
    _state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<UserSshKeysView> {
    ensure_trusted_access_caller(caller_window_label)?;
    Ok(
        match blocking(|| Ok(bs_runtime::ssh_broker::user_agent_keys())).await? {
            Ok(keys) => UserSshKeysView { note: None, keys },
            Err(note) => UserSshKeysView {
                note: Some(note),
                keys: Vec::new(),
            },
        },
    )
}

// --- Secrets for package sandbox extensions --------------------------------------------------

/// Audit `action_kind` for storing a secret for package extensions.
pub const AUDIT_EXTENSION_SECRET_SET: &str = "extension_secret.set";
/// Audit `action_kind` for deleting a secret for package extensions.
pub const AUDIT_EXTENSION_SECRET_DELETE: &str = "extension_secret.delete";

/// Result of [`extension_secrets_list`]: names only, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSecretsView {
    /// `false` when no secret store is available.
    pub available: bool,
    /// Names of the stored secrets. A package extension refers to one as `vault:<name>`.
    pub names: Vec<String>,
}

fn extension_vault_name(name: &str) -> Result<String> {
    extension_secret_name(name.trim()).ok_or_else(|| {
        DesktopError::Access(
            "A secret name is one word: letters, digits, `-`, `_` and `.` only.".to_owned(),
        )
    })
}

async fn audit_extension_secret(db: &StorageDb, action_kind: &str, name: &str) -> Result<()> {
    db.audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: now_ms_i64(),
            actor: ACCESS_ACTOR.to_owned(),
            action_kind: action_kind.to_owned(),
            target: format!("extension_secret:{name}"),
            decision: "applied".to_owned(),
            details: serde_json::json!({ "name": name }),
        })
        .await?;
    Ok(())
}

/// Lists the names of the secrets stored for package extensions.
pub async fn extension_secrets_list_for(
    store: Option<Arc<dyn SecretStore>>,
) -> Result<ExtensionSecretsView> {
    let Some(store) = store else {
        return Ok(ExtensionSecretsView {
            available: false,
            names: Vec::new(),
        });
    };
    let mut names: Vec<String> = blocking(move || Ok(store.list_secret_names()?))
        .await?
        .into_iter()
        .filter_map(|name| {
            name.strip_prefix(EXTENSION_SECRET_NAME_PREFIX)
                .map(ToOwned::to_owned)
        })
        .collect();
    names.sort();
    Ok(ExtensionSecretsView {
        available: true,
        names,
    })
}

/// Stores `value` as the extension secret `name` and replaces any existing one. Audited.
pub async fn extension_secret_set_for(
    db: &StorageDb,
    store: Option<Arc<dyn SecretStore>>,
    name: &str,
    value: Zeroizing<String>,
) -> Result<()> {
    let store = store.ok_or(DesktopError::SecretStoreUnavailable)?;
    let vault_name = extension_vault_name(name)?;
    if value.trim().is_empty() {
        return Err(DesktopError::Access("The secret is empty.".to_owned()));
    }
    blocking(move || Ok(store.put_secret(&vault_name, value)?)).await?;
    audit_extension_secret(db, AUDIT_EXTENSION_SECRET_SET, name.trim()).await
}

/// Deletes the extension secret `name`. Audited. Returns `false` if it did not exist.
pub async fn extension_secret_delete_for(
    db: &StorageDb,
    store: Option<Arc<dyn SecretStore>>,
    name: &str,
) -> Result<bool> {
    let store = store.ok_or(DesktopError::SecretStoreUnavailable)?;
    let vault_name = extension_vault_name(name)?;
    let existed = blocking(move || {
        if !store.list_secret_names()?.contains(&vault_name) {
            return Ok(false);
        }
        store.delete_secret(&vault_name)?;
        Ok(true)
    })
    .await?;
    if existed {
        audit_extension_secret(db, AUDIT_EXTENSION_SECRET_DELETE, name.trim()).await?;
    }
    Ok(existed)
}

fn secret_store_of(state: &DesktopHostState) -> Option<Arc<dyn SecretStore>> {
    Some(Arc::clone(state.providers.store()))
}

pub async fn extension_secrets_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<ExtensionSecretsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    extension_secrets_list_for(secret_store_of(state)).await
}

pub async fn extension_secret_set_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    name: &str,
    value: Zeroizing<String>,
) -> Result<()> {
    ensure_trusted_access_caller(caller_window_label)?;
    extension_secret_set_for(&state.db, secret_store_of(state), name, value).await
}

pub async fn extension_secret_delete_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    name: &str,
) -> Result<bool> {
    ensure_trusted_access_caller(caller_window_label)?;
    extension_secret_delete_for(&state.db, secret_store_of(state), name).await
}

// --- Bot secrets ----------------------------------------------------------------------------

/// Result of [`bot_secrets_list`]: names and hosts only, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSecretsView {
    /// `false` when no secret store is available.
    pub available: bool,
    pub secrets: Vec<bs_runtime::secret_admin::BotSecretView>,
}

/// A change from the Access window. `value: None` keeps the stored value.
#[derive(Debug, Clone, Deserialize)]
pub struct BotSecretSetInput {
    pub name: String,
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub require_per_use_approval: bool,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub value: Option<String>,
}

pub async fn bot_secrets_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<BotSecretsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    let Some(store) = secret_store_of(state) else {
        return Ok(BotSecretsView {
            available: false,
            secrets: Vec::new(),
        });
    };
    let secrets = bs_runtime::secret_admin::list_bot_secrets(&state.db, store)
        .await
        .map_err(DesktopError::Access)?;
    Ok(BotSecretsView {
        available: true,
        secrets,
    })
}

pub async fn bot_secret_set_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    input: BotSecretSetInput,
) -> Result<bs_runtime::secret_admin::BotSecretView> {
    ensure_trusted_access_caller(caller_window_label)?;
    let store = secret_store_of(state).ok_or(DesktopError::SecretStoreUnavailable)?;
    bs_runtime::secret_admin::set_bot_secret(
        &state.db,
        store,
        bs_runtime::secret_admin::BotSecretInput {
            name: input.name,
            allowed_domains: input.allowed_domains,
            require_per_use_approval: input.require_per_use_approval,
            note: input.note,
            value: input.value.map(Zeroizing::new),
        },
        "user",
    )
    .await
    .map_err(DesktopError::Access)
}

pub async fn bot_secret_delete_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    name: &str,
) -> Result<bool> {
    ensure_trusted_access_caller(caller_window_label)?;
    let store = secret_store_of(state).ok_or(DesktopError::SecretStoreUnavailable)?;
    bs_runtime::secret_admin::delete_bot_secret(&state.db, store, name, "user")
        .await
        .map_err(DesktopError::Access)
}

// --- Opening the window for a new request ---------------------------------------------------

// --- Caller check plus desktop state ----------------------------------------------------------

pub async fn access_view_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<AccessWindowView> {
    ensure_trusted_access_caller(caller_window_label)?;
    access_view_for(&state.db).await
}

pub async fn access_resolve_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    request_id: &str,
    approve: bool,
    scope: Option<GrantScope>,
) -> Result<AccessRequestView> {
    ensure_request_caller(caller_window_label)?;
    access_resolve_for(&state.db, request_id, approve, scope).await
}

/// The requests that wait for an answer, oldest first. Approval panel of the main skin only ([`ensure_approval_caller`]).
pub async fn access_requests_pending_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<Vec<AccessRequestView>> {
    ensure_approval_caller(caller_window_label)?;
    Ok(load_access_view(&state.db).await?.pending)
}

/// A request is answered on the Access & Security page or in the approval panel.
fn ensure_request_caller(window_label: &str) -> Result<()> {
    ensure_trusted_access_caller(window_label).or_else(|_| ensure_approval_caller(window_label))
}

pub async fn access_grant_add_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    input: GrantAddInput,
) -> Result<AccessGrantView> {
    ensure_trusted_access_caller(caller_window_label)?;
    let policy_paths = SandboxPolicyPaths::for_app_paths(&state.paths);
    access_grant_add_for(&state.db, &policy_paths, input).await
}

pub async fn access_grant_revoke_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    grant_id: &str,
) -> Result<bool> {
    ensure_trusted_access_caller(caller_window_label)?;
    access_grant_revoke_for(&state.db, grant_id).await
}

/// What the Bot may do now. Bot profile of the main skin only ([`ensure_approval_caller`]).
pub async fn bot_grants_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    bot_id: &str,
) -> Result<Vec<AccessGrantView>> {
    ensure_approval_caller(caller_window_label)?;
    bot_grants_for(&state.db, &bot_id.parse::<BotId>()?).await
}

/// "Take back" in the Bot profile of the main skin only ([`ensure_approval_caller`]). It can
/// only make a Bot's access smaller.
pub async fn bot_grant_take_back_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    bot_id: &str,
    grant_id: &str,
) -> Result<bool> {
    ensure_approval_caller(caller_window_label)?;
    bot_grant_take_back_for(&state.db, &bot_id.parse::<BotId>()?, grant_id).await
}

pub async fn security_settings_get_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<SecuritySettingsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    Ok(security_settings_get_for(&state.db, &extension_manifests(state)).await)
}

pub async fn security_settings_set_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    settings: SecuritySettings,
) -> Result<SecuritySettingsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    security_settings_set_for(&state.db, &extension_manifests(state), settings).await
}

pub async fn github_tokens_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<GithubTokensView> {
    ensure_trusted_access_caller(caller_window_label)?;
    github_tokens_list_for(&state.db, state.github_tokens.clone()).await
}

pub async fn github_token_set_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    scope: SshKeyScope,
    token: Zeroizing<String>,
) -> Result<GithubTokenRow> {
    ensure_trusted_access_caller(caller_window_label)?;
    github_token_set_for(&state.db, state.github_tokens.clone(), scope, token).await
}

pub async fn github_token_delete_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    scope: SshKeyScope,
) -> Result<bool> {
    ensure_trusted_access_caller(caller_window_label)?;
    github_token_delete_for(&state.db, state.github_tokens.clone(), scope).await
}

// --- Tauri commands ---------------------------------------------------------------------------

#[tauri::command(rename_all = "snake_case")]
pub async fn access_view(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<AccessWindowView> {
    access_view_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn access_requests_pending(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<Vec<AccessRequestView>> {
    access_requests_pending_impl(state.inner(), window.label()).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn access_resolve(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    request_id: String,
    approve: bool,
    scope: Option<GrantScope>,
) -> Result<AccessRequestView> {
    access_resolve_impl(
        state.inner(),
        &caller_label(&window),
        &request_id,
        approve,
        scope,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn access_grant_add(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    kind: GrantKind,
    value: String,
    write: Option<bool>,
    scope: GrantScope,
    scope_id: Option<String>,
) -> Result<AccessGrantView> {
    let input = GrantAddInput {
        kind,
        value,
        write: write.unwrap_or(false),
        scope,
        scope_id,
    };
    access_grant_add_impl(state.inner(), &caller_label(&window), input).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn access_grant_revoke(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    grant_id: String,
) -> Result<bool> {
    access_grant_revoke_impl(state.inner(), &caller_label(&window), &grant_id).await
}

/// What a Bot may do now; see [`bot_grants_list_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn bot_grants_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
) -> Result<Vec<AccessGrantView>> {
    bot_grants_list_impl(state.inner(), window.label(), &bot_id).await
}

/// Takes back a permission of a Bot; see [`bot_grant_take_back_impl`].
#[tauri::command(rename_all = "snake_case")]
pub async fn bot_grant_take_back(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    bot_id: String,
    grant_id: String,
) -> Result<bool> {
    bot_grant_take_back_impl(state.inner(), window.label(), &bot_id, &grant_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn security_settings_get(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<SecuritySettingsView> {
    security_settings_get_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn security_settings_set(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    settings: SecuritySettings,
) -> Result<SecuritySettingsView> {
    security_settings_set_impl(state.inner(), &caller_label(&window), settings).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn github_tokens_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<GithubTokensView> {
    github_tokens_list_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn github_token_set(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    scope: SshKeyScope,
    token: String,
) -> Result<GithubTokenRow> {
    github_token_set_impl(
        state.inner(),
        &caller_label(&window),
        scope,
        Zeroizing::new(token),
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn github_token_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    scope: SshKeyScope,
) -> Result<bool> {
    github_token_delete_impl(state.inner(), &caller_label(&window), scope).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn user_ssh_keys_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<UserSshKeysView> {
    user_ssh_keys_list_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn extension_secrets_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<ExtensionSecretsView> {
    extension_secrets_list_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn extension_secret_set(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    name: String,
    value: String,
) -> Result<()> {
    extension_secret_set_impl(
        state.inner(),
        &caller_label(&window),
        &name,
        Zeroizing::new(value),
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn extension_secret_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    name: String,
) -> Result<bool> {
    extension_secret_delete_impl(state.inner(), &caller_label(&window), &name).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn bot_secrets_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<BotSecretsView> {
    bot_secrets_list_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn bot_secret_set(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    input: BotSecretSetInput,
) -> Result<bs_runtime::secret_admin::BotSecretView> {
    bot_secret_set_impl(state.inner(), &caller_label(&window), input).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn bot_secret_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    name: String,
) -> Result<bool> {
    bot_secret_delete_impl(state.inner(), &caller_label(&window), &name).await
}
