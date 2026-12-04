//! IPC commands of the SSH Keys page of the trusted Settings window (Bot Swarm-owned SSH keys).
//!
//! **Security boundary (`SEC-U3`, `SEC-S3`):** only the compiled-in SSH Keys page (caller label
//! `core-ssh-keys`, see [`crate::trusted_ui::caller_label`]) may list, create, replace or delete
//! keys. Only the public side of a key ([`SshKeyInfo`]: public
//! key line and fingerprint) reaches the window. A private key stays in the vault.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{now_ms_i64, IpcCaller};
use crate::state::DesktopHostState;
use crate::trusted_ui::{caller_label, TRUSTED_WINDOW_SSH_KEYS};
use bs_proto::ProjectId;
use bs_storage::{BotRecord, NewAuditLog, ProjectRecord, StorageDb};
use bs_vault::{SshKeyInfo, SshKeyScope, SshKeyStore};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::{State, WebviewWindow};

/// Audit `action_kind` for creating or replacing an SSH key.
pub const AUDIT_SSH_KEY_GENERATE: &str = "ssh_key.generate";
/// Audit `action_kind` for deleting an SSH key.
pub const AUDIT_SSH_KEY_DELETE: &str = "ssh_key.delete";

/// Only the SSH Keys page of the Core-owned Settings window (caller label `"core-ssh-keys"`)
/// may read or change SSH keys.
pub fn ensure_trusted_ssh_keys_caller(window_label: &str) -> Result<()> {
    if window_label == TRUSTED_WINDOW_SSH_KEYS {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

/// One line of the SSH Keys window: a scope and, when it has a key, the public side of the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshKeyRow {
    /// Owner of the key. The window sends this value back to create, replace or delete the key.
    pub scope: SshKeyScope,
    /// Name for the user: `Global`, or the display name of the project or Bot plus its id.
    pub label: String,
    /// Fingerprint (`SHA256:…`). `None` when the scope has no key.
    pub fingerprint: Option<String>,
    /// OpenSSH public key line. `None` when the scope has no key.
    pub public_key: Option<String>,
}

impl SshKeyRow {
    fn new(scope: SshKeyScope, label: String, info: Option<SshKeyInfo>) -> Self {
        let (fingerprint, public_key) = match info {
            Some(info) => (Some(info.fingerprint), Some(info.public_key)),
            None => (None, None),
        };
        Self {
            scope,
            label,
            fingerprint,
            public_key,
        }
    }
}

/// Result of [`ssh_keys_list`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshKeysView {
    /// `false` when no secret store is available. `rows` is then empty.
    pub available: bool,
    /// The global scope, then each project followed by its Bots, then the Bots without a project.
    pub rows: Vec<SshKeyRow>,
}

/// `name (id)`, or only the id when the name is empty.
fn display_label(name: &str, id: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        id.to_owned()
    } else {
        format!("{name} ({id})")
    }
}

fn bot_entry(bot: &BotRecord) -> (SshKeyScope, String) {
    (
        SshKeyScope::Bot {
            project_id: bot.scope_project_id.clone(),
            bot_id: bot.bot_id.clone(),
        },
        display_label(&bot.manifest.name, bot.bot_id.as_str()),
    )
}

/// Every scope that can own a key, with its label, in display order: the global scope, then
/// each project followed by its Bots (its own and the global Bots it attaches), then the
/// global Bots themselves.
///
/// A project that only a Bot refers to (no stored project record) still gets a project scope,
/// because that Bot can use the key of that project.
pub fn ssh_key_scopes(
    projects: &[ProjectRecord],
    bots: &[BotRecord],
) -> Vec<(SshKeyScope, String)> {
    let mut project_labels: Vec<(&ProjectId, String)> = projects
        .iter()
        .map(|p| (&p.project_id, display_label(&p.name, p.project_id.as_str())))
        .collect();
    for project_id in bots.iter().filter_map(|b| b.scope_project_id.as_ref()) {
        if !project_labels.iter().any(|(id, _)| *id == project_id) {
            project_labels.push((project_id, project_id.as_str().to_owned()));
        }
    }

    let mut scopes = vec![(SshKeyScope::Global, "Global".to_owned())];
    for (project_id, label) in project_labels {
        scopes.push((
            SshKeyScope::Project {
                project_id: project_id.clone(),
            },
            label,
        ));
        scopes.extend(
            bots.iter()
                .filter(|b| b.scope_project_id.as_ref() == Some(project_id))
                .map(bot_entry),
        );
        // A global Bot attached to this Project uses this Project's Bot key in its sessions.
        let attached = projects
            .iter()
            .find(|p| &p.project_id == project_id)
            .map(|p| p.manifest.bots.as_slice())
            .unwrap_or_default();
        scopes.extend(
            bots.iter()
                .filter(|b| b.scope_project_id.is_none() && attached.contains(&b.bot_id))
                .map(|b| {
                    (
                        SshKeyScope::Bot {
                            project_id: Some(project_id.clone()),
                            bot_id: b.bot_id.clone(),
                        },
                        display_label(&b.manifest.name, b.bot_id.as_str()),
                    )
                }),
        );
    }
    scopes.extend(
        bots.iter()
            .filter(|b| b.scope_project_id.is_none())
            .map(bot_entry),
    );
    scopes
}

/// The rows of the SSH Keys window: every scope of [`ssh_key_scopes`], with the public side of
/// its key when it has one.
///
/// Blocking (the secret store may be the Keychain): call it through
/// `tokio::task::spawn_blocking`.
pub fn build_ssh_key_rows(
    keys: &SshKeyStore,
    projects: &[ProjectRecord],
    bots: &[BotRecord],
) -> Result<Vec<SshKeyRow>> {
    ssh_key_scopes(projects, bots)
        .into_iter()
        .map(|(scope, label)| {
            let info = keys.info(&scope)?;
            Ok(SshKeyRow::new(scope, label, info))
        })
        .collect()
}

fn key_store(state: &DesktopHostState) -> Result<Arc<SshKeyStore>> {
    state
        .ssh_keys
        .clone()
        .ok_or(DesktopError::SecretStoreUnavailable)
}

/// Runs a blocking key store call off the async worker threads.
pub(crate) async fn blocking<T, F>(call: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|err| DesktopError::Io(std::io::Error::other(err)))?
}

/// The label of `scope`, or `NotFound` when its project or Bot is unknown.
pub(crate) async fn known_scope_label(db: &StorageDb, scope: &SshKeyScope) -> Result<String> {
    let projects = db.projects().list_projects().await?;
    let bots = db.bots().list_all_bots().await?;
    ssh_key_scopes(&projects, &bots)
        .into_iter()
        .find(|(known, _)| known == scope)
        .map(|(_, label)| label)
        .ok_or_else(|| DesktopError::NotFound(format!("no such project or Bot: {}", scope.label())))
}

/// Writes the audit row of a key change. Holds the scope and fingerprints, never key material.
async fn audit(
    state: &DesktopHostState,
    action_kind: &str,
    scope: &SshKeyScope,
    details: serde_json::Value,
) -> Result<()> {
    state
        .db
        .audit()
        .insert_audit_log(&NewAuditLog {
            timestamp_ms: now_ms_i64(),
            actor: IpcCaller::TrustedWindow {
                label: TRUSTED_WINDOW_SSH_KEYS.to_owned(),
            }
            .audit_actor(),
            action_kind: action_kind.to_owned(),
            target: format!("ssh_key:{}", scope.label()),
            decision: "applied".to_owned(),
            details,
        })
        .await?;
    Ok(())
}

/// Lists every scope with the public side of its key. `available` is `false` (and there are no
/// rows) when no secret store is available.
pub async fn ssh_keys_list_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<SshKeysView> {
    ensure_trusted_ssh_keys_caller(caller_window_label)?;
    let Some(keys) = state.ssh_keys.clone() else {
        return Ok(SshKeysView {
            available: false,
            rows: Vec::new(),
        });
    };
    let projects = state.db.projects().list_projects().await?;
    let bots = state.db.bots().list_all_bots().await?;
    let rows = blocking(move || build_ssh_key_rows(&keys, &projects, &bots)).await?;
    Ok(SshKeysView {
        available: true,
        rows,
    })
}

/// Creates the key of `scope` and returns its row. Audited.
///
/// A scope that already has a key is replaced only when `replace` is `true`. The old public key
/// then stops working, so the window asks the user first.
pub async fn ssh_keys_generate_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    scope: SshKeyScope,
    replace: bool,
) -> Result<SshKeyRow> {
    ensure_trusted_ssh_keys_caller(caller_window_label)?;
    let keys = key_store(state)?;
    let label = known_scope_label(&state.db, &scope).await?;

    let key_scope = scope.clone();
    let (previous, info) = blocking(move || {
        let previous = keys.info(&key_scope)?;
        if previous.is_some() && !replace {
            return Err(DesktopError::InvalidArgument(format!(
                "{} already has a key; confirm that you want to replace it",
                key_scope.label()
            )));
        }
        let info = keys.generate(&key_scope)?;
        Ok((previous, info))
    })
    .await?;

    audit(
        state,
        AUDIT_SSH_KEY_GENERATE,
        &scope,
        serde_json::json!({
            "scope": &scope,
            "fingerprint": &info.fingerprint,
            "replaced_fingerprint": previous.map(|p| p.fingerprint),
        }),
    )
    .await?;
    Ok(SshKeyRow::new(scope, label, Some(info)))
}

/// Deletes the key of `scope`. Audited. Returns `false` if the scope had no key.
pub async fn ssh_keys_delete_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    scope: SshKeyScope,
) -> Result<bool> {
    ensure_trusted_ssh_keys_caller(caller_window_label)?;
    let keys = key_store(state)?;

    let key_scope = scope.clone();
    let previous = blocking(move || {
        let previous = keys.info(&key_scope)?;
        keys.delete(&key_scope)?;
        Ok(previous)
    })
    .await?;

    let Some(previous) = previous else {
        return Ok(false);
    };
    audit(
        state,
        AUDIT_SSH_KEY_DELETE,
        &scope,
        serde_json::json!({ "scope": &scope, "fingerprint": previous.fingerprint }),
    )
    .await?;
    Ok(true)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ssh_keys_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<SshKeysView> {
    ssh_keys_list_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ssh_keys_generate(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    scope: SshKeyScope,
    replace: Option<bool>,
) -> Result<SshKeyRow> {
    ssh_keys_generate_impl(
        state.inner(),
        &caller_label(&window),
        scope,
        replace.unwrap_or(false),
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ssh_keys_delete(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    scope: SshKeyScope,
) -> Result<bool> {
    ssh_keys_delete_impl(state.inner(), &caller_label(&window), scope).await
}
