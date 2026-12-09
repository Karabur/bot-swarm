//! Access requests and grants: how a Bot asks for more access, and how the user answers.
//!
//! A request comes from the Bot itself (the Core MCP tool `access.request`) or from a broker
//! that acts for it (the session gateway for a new network host, the SSH agent for a new SSH
//! host). The user answers in the trusted approval panel, on the Access & Security page of Settings, or
//! with `bot-swarm-daemon access`.
//!
//! Rules that no answer can change:
//! - A request never opens an entry of the deny list. Only Settings can change that list.
//! - A session that an external trigger started gets no prompt. Its request is refused.
//! - Requests and grants live in `state.db`, which no sandboxed agent can read or write.
//!
//! Everything here works on the database alone, so the desktop app and the headless CLI can
//! call it without a running agent runtime.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bs_core::CancellationToken;
use bs_proto::{BotId, ProjectId, SessionId, TriggerProvenance};
use bs_security::{
    describe_request, grant_key, AccessRequest, Decision, Grant, GrantScope, GrantSet,
    SecurityKernel, SecuritySettings, SETTINGS_KEY,
};
use bs_storage::{
    AccessGrantRecord, AccessRequestRecord, NewAccessGrant, NewAccessRequest, NewAuditLog,
    StorageDb, StorageError, ACCESS_STATUS_APPROVED, ACCESS_STATUS_DENIED, ACCESS_STATUS_EXPIRED,
    ACCESS_STATUS_PENDING,
};
use serde::{Deserialize, Serialize};

use crate::sandbox_policy::{check_path, core_deny_entries, SandboxPolicyPaths};

/// Audit `action_kind`: a Bot or a broker asked for access.
pub const AUDIT_ACCESS_REQUEST: &str = "access.request";
/// Audit `action_kind`: the user allowed a request.
pub const AUDIT_ACCESS_APPROVE: &str = "access.approve";
/// Audit `action_kind`: the user refused a request.
pub const AUDIT_ACCESS_DENY: &str = "access.deny";
/// Audit `action_kind`: the user removed a grant.
pub const AUDIT_ACCESS_REVOKE: &str = "access.revoke";
/// Audit `action_kind`: the user changed the settings of the security layer.
pub const AUDIT_SECURITY_SETTINGS: &str = "security.settings";

/// Request source: the Bot called the MCP tool.
pub const SOURCE_BOT: &str = "bot";
/// Request source: the session gateway met a host that is not allowed.
pub const SOURCE_EGRESS_PROXY: &str = "egress_proxy";
/// Request source: the SSH agent met a host that is not approved.
pub const SOURCE_SSH_AGENT: &str = "ssh_agent";

/// How often a waiting request looks for the user's answer.
const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Who asks.
#[derive(Debug, Clone)]
pub struct AccessSubject {
    /// Session that asks.
    pub session_id: SessionId,
    /// Its Bot, if any.
    pub bot_id: Option<BotId>,
    /// Its project, if any.
    pub project_id: Option<ProjectId>,
    /// Whether a user started the session. Only then can the user be asked.
    pub interactive: bool,
    /// Cancel token of the turn that asks. When it fires, the wait for the user's answer ends
    /// and the session's open requests expire (review-3 R17).
    pub cancel: Option<CancellationToken>,
}

impl AccessSubject {
    /// Builds the subject of a session from its trigger provenance.
    pub fn new(
        session_id: SessionId,
        bot_id: Option<BotId>,
        project_id: Option<ProjectId>,
        provenance: &TriggerProvenance,
    ) -> Self {
        Self {
            session_id,
            bot_id,
            project_id,
            interactive: matches!(provenance, TriggerProvenance::UserInteractive),
            cancel: None,
        }
    }

    /// Ties the wait for the user's answer to the turn's cancel token.
    pub fn with_cancel(mut self, cancel: Option<CancellationToken>) -> Self {
        self.cancel = cancel;
        self
    }
}

/// Result of [`request_access`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AccessOutcome {
    /// The access is allowed.
    Granted {
        /// How far the grant reaches.
        scope: GrantScope,
        /// `true` when an earlier grant already covered the request.
        already_granted: bool,
    },
    /// The access is refused.
    Denied {
        /// Why, in plain words.
        reason: String,
    },
    /// The user has not answered yet. The request stays open.
    Pending {
        /// Identifier to ask about later.
        request_id: String,
    },
}

/// A request as the trusted window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessRequestView {
    pub id: String,
    pub session_id: String,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    /// Who raised it ([`SOURCE_BOT`], [`SOURCE_EGRESS_PROXY`], [`SOURCE_SSH_AGENT`]).
    pub source: String,
    /// `path`, `network_host`, `ssh_host` or `extension`.
    pub kind: String,
    /// One plain sentence written by Core.
    pub summary: String,
    /// The Bot's own reason. Untrusted text: show it as a quote.
    pub reason: String,
    pub status: String,
    pub grant_scope: Option<String>,
    /// Scopes the user may pick for this request.
    pub scopes: Vec<GrantScope>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

/// A grant as the trusted window shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessGrantView {
    pub id: String,
    pub scope: GrantScope,
    /// Session, Bot or project id. Empty for a global grant.
    pub scope_id: String,
    pub kind: String,
    pub summary: String,
    pub created_at_ms: i64,
}

/// Everything the Access window shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessView {
    /// Requests that wait for an answer, oldest first.
    pub pending: Vec<AccessRequestView>,
    /// The last answered requests, newest first.
    pub recent: Vec<AccessRequestView>,
    /// Every stored grant, newest first.
    pub grants: Vec<AccessGrantView>,
}

fn request_kind(request: &AccessRequest) -> &'static str {
    match request {
        AccessRequest::Path { .. } => "path",
        AccessRequest::NetworkHost { .. } => "network_host",
        AccessRequest::SshHost { .. } => "ssh_host",
        AccessRequest::Extension { .. } => "extension",
    }
}

fn kind_of_json(json: &str) -> String {
    serde_json::from_str::<AccessRequest>(json)
        .map(|request| request_kind(&request).to_owned())
        .unwrap_or_else(|_| "unknown".to_owned())
}

fn scopes_for(record: &AccessRequestRecord) -> Vec<GrantScope> {
    let is_path = kind_of_json(&record.request_json) == "path";
    let mut scopes = Vec::new();
    // A folder grant takes effect only after a restart of the CLI, so "once" has no meaning.
    if !is_path {
        scopes.push(GrantScope::Once);
    }
    scopes.push(GrantScope::Session);
    if record.bot_id.is_some() {
        scopes.push(GrantScope::Bot);
    }
    if record.project_id.is_some() {
        scopes.push(GrantScope::Project);
    }
    scopes.push(GrantScope::Global);
    scopes
}

fn request_view(record: AccessRequestRecord) -> AccessRequestView {
    AccessRequestView {
        kind: kind_of_json(&record.request_json),
        scopes: scopes_for(&record),
        id: record.id,
        session_id: record.session_id,
        bot_id: record.bot_id,
        project_id: record.project_id,
        source: record.source,
        summary: record.summary,
        reason: record.reason,
        status: record.status,
        grant_scope: record.grant_scope,
        created_at_ms: record.created_at_ms,
        resolved_at_ms: record.resolved_at_ms,
    }
}

fn grant_view(record: AccessGrantRecord) -> Option<AccessGrantView> {
    Some(AccessGrantView {
        scope: GrantScope::parse(&record.scope_kind)?,
        kind: kind_of_json(&record.what_json),
        id: record.id,
        scope_id: record.scope_id,
        summary: record.summary,
        created_at_ms: record.created_at_ms,
    })
}

async fn audit(
    db: &StorageDb,
    actor: &str,
    action_kind: &str,
    target: &str,
    decision: &str,
    details: serde_json::Value,
) {
    let entry = NewAuditLog {
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
        actor: actor.to_owned(),
        action_kind: action_kind.to_owned(),
        target: target.to_owned(),
        decision: decision.to_owned(),
        details,
    };
    if let Err(err) = db.audit().insert_audit_log(&entry).await {
        tracing::warn!(error = %err, action_kind, "could not write the audit log");
    }
}

/// Loads the settings of the security layer. A missing or unreadable value gives the defaults
/// (and a warning), so a damaged setting cannot stop every session.
pub async fn load_settings(db: &StorageDb) -> SecuritySettings {
    let raw = match db.sandbox_policy().setting(SETTINGS_KEY).await {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!(error = %err, "could not read the security settings; using defaults");
            return SecuritySettings::default();
        }
    };
    SecuritySettings::from_json(raw.as_deref()).unwrap_or_else(|err| {
        tracing::warn!(error = %err, "the stored security settings are not valid; using defaults");
        SecuritySettings::default()
    })
}

/// Stores the settings of the security layer and writes an audit row.
pub async fn save_settings(
    db: &StorageDb,
    actor: &str,
    mut settings: SecuritySettings,
) -> Result<SecuritySettings, StorageError> {
    settings.normalize();
    let json = serde_json::to_string(&settings)?;
    let previous = db.sandbox_policy().set_setting(SETTINGS_KEY, &json).await?;
    if previous.as_deref() != Some(json.as_str()) {
        audit(
            db,
            actor,
            AUDIT_SECURITY_SETTINGS,
            SETTINGS_KEY,
            "applied",
            serde_json::json!({
                "from": previous.and_then(|p| serde_json::from_str::<serde_json::Value>(&p).ok()),
                "to": serde_json::to_value(&settings).unwrap_or_default(),
            }),
        )
        .await;
    }
    Ok(settings)
}

/// The grants that apply to one session.
pub async fn session_grants(
    db: &StorageDb,
    session_id: &SessionId,
    bot_id: Option<&BotId>,
    project_id: Option<&ProjectId>,
) -> Result<GrantSet, StorageError> {
    let records = db
        .access()
        .grants_for_session(
            session_id.as_str(),
            bot_id.map(BotId::as_str),
            project_id.map(ProjectId::as_str),
        )
        .await?;
    Ok(GrantSet::new(
        records
            .into_iter()
            .filter_map(|record| {
                Some(Grant {
                    what: serde_json::from_str(&record.what_json).ok()?,
                    scope: GrantScope::parse(&record.scope_kind)?,
                })
            })
            .collect(),
    ))
}

/// Turns `path` into the absolute folder a grant would cover. Returns the reason when the path
/// cannot be granted.
fn grantable_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "`{}` is not an absolute path. Ask with the full path.",
            path.display()
        ));
    }
    let canonical = bs_sandbox::canonicalize_best_effort(path);
    if canonical.parent().is_none() {
        return Err("The whole file system cannot be granted.".to_owned());
    }
    Ok(canonical)
}

/// Asks for access and waits up to `wait` for the user's answer.
///
/// `kernel` routes extension requests to the extension that owns them. `policy_paths` is used
/// for the deny-list check of a folder request.
#[allow(clippy::too_many_arguments)]
pub async fn request_access(
    db: &StorageDb,
    kernel: Option<&SecurityKernel>,
    policy_paths: &SandboxPolicyPaths,
    subject: &AccessSubject,
    request: AccessRequest,
    reason: &str,
    source: &str,
    wait: Duration,
) -> AccessOutcome {
    let denied = |reason: String| AccessOutcome::Denied { reason };
    let mut summary_override: Option<String> = None;

    // --- What is asked for, in canonical form ------------------------------------------
    let request = match request {
        AccessRequest::Path { path, write } => {
            let path = match grantable_path(&path) {
                Ok(path) => path,
                Err(reason) => return denied(reason),
            };
            match check_path(db, policy_paths, &path.to_string_lossy()).await {
                Ok(check) if check.denied => {
                    return denied(format!(
                        "`{}` is on the deny list ({}). A request cannot open it; only the \
                         user can, in Settings.",
                        path.display(),
                        check.matched_entry.unwrap_or_default()
                    ));
                }
                Ok(_) => {}
                Err(err) => return denied(format!("Could not check the deny list: {err}")),
            }
            // A folder around a built-in denial (`~` holds `~/.ssh` and `~/.bot-swarm`) is
            // never applied by the security layer, so do not ask the user for it.
            if let Some(inner) = core_deny_entries(policy_paths).into_iter().find(|entry| {
                bs_sandbox::canonicalize_best_effort(Path::new(&entry.path)).starts_with(&path)
            }) {
                return denied(format!(
                    "`{}` contains the protected path {}. Ask for a folder inside it that                      does not hold protected data.",
                    path.display(),
                    inner.path
                ));
            }
            AccessRequest::Path { path, write }
        }
        AccessRequest::NetworkHost { host, port } => {
            let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
            let plain = !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'));
            if !plain {
                return denied("That is not a host name.".to_owned());
            }
            AccessRequest::NetworkHost { host, port }
        }
        AccessRequest::Extension { extension_id, what } => {
            let request = AccessRequest::Extension { extension_id, what };
            match kernel.map(|kernel| kernel.decide(&request)) {
                Some(Decision::Deny { reason }) => return denied(reason),
                Some(Decision::AskUser { prompt }) => summary_override = Some(prompt),
                Some(Decision::Allow) => {
                    return AccessOutcome::Granted {
                        scope: GrantScope::Once,
                        already_granted: false,
                    };
                }
                Some(Decision::NotMine) | None => {
                    return denied("No sandbox extension handles this request.".to_owned());
                }
            }
            request
        }
        other @ AccessRequest::SshHost { .. } => other,
    };

    // --- Already allowed? ---------------------------------------------------------------
    match session_grants(
        db,
        &subject.session_id,
        subject.bot_id.as_ref(),
        subject.project_id.as_ref(),
    )
    .await
    {
        Ok(grants) => {
            if let Some(grant) = grants
                .iter()
                .find(|grant| bs_security::covers(&grant.what, &request))
            {
                return AccessOutcome::Granted {
                    scope: grant.scope,
                    already_granted: true,
                };
            }
        }
        Err(err) => return denied(format!("Could not read the grants: {err}")),
    }

    if !subject.interactive {
        return denied(
            "This session was not started by the user, so it cannot ask. The user can add a \
             grant in the Access window."
                .to_owned(),
        );
    }

    // --- Ask the user ---------------------------------------------------------------------
    let summary = summary_override.unwrap_or_else(|| describe_request(&request));
    let request_json = match serde_json::to_string(&request) {
        Ok(json) => json,
        Err(err) => return denied(format!("Could not store the request: {err}")),
    };
    let record = match db
        .access()
        .create_request(NewAccessRequest {
            session_id: subject.session_id.as_str().to_owned(),
            bot_id: subject.bot_id.as_ref().map(|b| b.as_str().to_owned()),
            project_id: subject.project_id.as_ref().map(|p| p.as_str().to_owned()),
            source: source.to_owned(),
            request_json,
            what_key: grant_key(&request),
            summary: summary.clone(),
            // The Bot's text is untrusted. Keep it short and on one line.
            reason: reason
                .chars()
                .filter(|c| !c.is_control())
                .take(500)
                .collect(),
        })
        .await
    {
        Ok(record) => record,
        Err(err) => return denied(format!("Could not store the request: {err}")),
    };
    audit(
        db,
        subject
            .bot_id
            .as_ref()
            .map(BotId::as_str)
            .unwrap_or_else(|| subject.session_id.as_str()),
        AUDIT_ACCESS_REQUEST,
        &record.what_key,
        "pending",
        serde_json::json!({ "request_id": record.id, "source": source, "summary": summary }),
    )
    .await;

    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match db.access().get_request(&record.id).await {
            Ok(Some(current)) => match current.status.as_str() {
                ACCESS_STATUS_APPROVED => {
                    let scope = current
                        .grant_scope
                        .as_deref()
                        .and_then(GrantScope::parse)
                        .unwrap_or(GrantScope::Once);
                    return AccessOutcome::Granted {
                        scope,
                        already_granted: false,
                    };
                }
                ACCESS_STATUS_DENIED => return denied("The user refused the request.".to_owned()),
                ACCESS_STATUS_EXPIRED => {
                    return denied("The request expired without an answer.".to_owned());
                }
                _ => {}
            },
            Ok(None) => return denied("The request no longer exists.".to_owned()),
            Err(err) => return denied(format!("Could not read the request: {err}")),
        }
        if tokio::time::Instant::now() >= deadline {
            return AccessOutcome::Pending {
                request_id: record.id,
            };
        }
        let cancelled = match &subject.cancel {
            Some(cancel) => tokio::select! {
                _ = cancel.cancelled() => true,
                _ = tokio::time::sleep(POLL_INTERVAL) => false,
            },
            None => {
                tokio::time::sleep(POLL_INTERVAL).await;
                false
            }
        };
        if cancelled {
            // The turn is gone, so nothing will use an answer: the request must not be
            // approvable any more.
            if let Err(err) = db
                .access()
                .expire_pending_for_session(subject.session_id.as_str())
                .await
            {
                tracing::warn!(session_id = %subject.session_id, error = %err, "cannot expire access requests of a cancelled turn");
            }
            return denied("The turn was cancelled.".to_owned());
        }
    }
}

/// The state of one request, for the agent (`access.status`).
pub async fn request_status(db: &StorageDb, request_id: &str) -> Result<AccessOutcome, String> {
    let record = db
        .access()
        .get_request(request_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("No request has the id `{request_id}`."))?;
    Ok(match record.status.as_str() {
        ACCESS_STATUS_APPROVED => AccessOutcome::Granted {
            scope: record
                .grant_scope
                .as_deref()
                .and_then(GrantScope::parse)
                .unwrap_or(GrantScope::Once),
            already_granted: false,
        },
        ACCESS_STATUS_PENDING => AccessOutcome::Pending {
            request_id: record.id,
        },
        ACCESS_STATUS_EXPIRED => AccessOutcome::Denied {
            reason: "The request expired without an answer.".to_owned(),
        },
        _ => AccessOutcome::Denied {
            reason: "The user refused the request.".to_owned(),
        },
    })
}

/// The user's answer to a request.
///
/// On approval with a scope other than [`GrantScope::Once`], the grant is stored. A folder
/// request with scope `Once` is stored for the session, because a folder takes effect only
/// after the CLI restarts. Returns the updated request.
pub async fn resolve_request(
    db: &StorageDb,
    request_id: &str,
    approve: bool,
    scope: GrantScope,
    actor: &str,
) -> Result<AccessRequestView, String> {
    let repo = db.access();
    let record = repo
        .get_request(request_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("No request has the id `{request_id}`."))?;
    if record.status != ACCESS_STATUS_PENDING {
        return Err(format!("This request is already {}.", record.status));
    }

    if !approve {
        let resolved = repo
            .resolve_request(request_id, ACCESS_STATUS_DENIED, None, actor)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "This request was answered a moment ago.".to_owned())?;
        audit(
            db,
            actor,
            AUDIT_ACCESS_DENY,
            &resolved.what_key,
            "denied",
            serde_json::json!({ "request_id": resolved.id, "summary": resolved.summary }),
        )
        .await;
        return Ok(request_view(resolved));
    }

    let is_path = kind_of_json(&record.request_json) == "path";
    let scope = if is_path && scope == GrantScope::Once {
        GrantScope::Session
    } else {
        scope
    };
    let scope_id = match scope {
        GrantScope::Once | GrantScope::Global => String::new(),
        GrantScope::Session => record.session_id.clone(),
        GrantScope::Bot => record.bot_id.clone().ok_or_else(|| {
            "This session has no Bot, so the scope `bot` is not possible.".to_owned()
        })?,
        GrantScope::Project => record.project_id.clone().ok_or_else(|| {
            "This session has no project, so the scope `project` is not possible.".to_owned()
        })?,
    };
    let resolved = repo
        .resolve_request(
            request_id,
            ACCESS_STATUS_APPROVED,
            Some(scope.as_str()),
            actor,
        )
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "This request was answered a moment ago.".to_owned())?;
    if scope != GrantScope::Once {
        repo.insert_grant(NewAccessGrant {
            scope_kind: scope.as_str().to_owned(),
            scope_id: scope_id.clone(),
            what_json: resolved.request_json.clone(),
            what_key: resolved.what_key.clone(),
            summary: resolved.summary.clone(),
            request_id: Some(resolved.id.clone()),
            created_by: actor.to_owned(),
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    audit(
        db,
        actor,
        AUDIT_ACCESS_APPROVE,
        &resolved.what_key,
        "approved",
        serde_json::json!({
            "request_id": resolved.id,
            "summary": resolved.summary,
            "scope": scope.as_str(),
            "scope_id": scope_id,
        }),
    )
    .await;
    Ok(request_view(resolved))
}

/// Adds a grant directly, without a request (the user types it in the Access window or the
/// CLI). A folder on the deny list is refused.
pub async fn add_grant(
    db: &StorageDb,
    policy_paths: &SandboxPolicyPaths,
    what: AccessRequest,
    scope: GrantScope,
    scope_id: &str,
    actor: &str,
) -> Result<AccessGrantView, String> {
    if scope == GrantScope::Once {
        return Err("A stored grant needs the scope session, bot, project or global.".to_owned());
    }
    if scope != GrantScope::Global && scope_id.trim().is_empty() {
        return Err(format!("The scope `{}` needs an id.", scope.as_str()));
    }
    let what = match what {
        AccessRequest::Path { path, write } => {
            let path = grantable_path(&path)?;
            let check = check_path(db, policy_paths, &path.to_string_lossy())
                .await
                .map_err(|e| e.to_string())?;
            if check.denied {
                return Err(format!(
                    "`{}` is on the deny list. Remove the deny entry first.",
                    path.display()
                ));
            }
            AccessRequest::Path { path, write }
        }
        other => other,
    };
    let record = db
        .access()
        .insert_grant(NewAccessGrant {
            scope_kind: scope.as_str().to_owned(),
            scope_id: if scope == GrantScope::Global {
                String::new()
            } else {
                scope_id.trim().to_owned()
            },
            what_json: serde_json::to_string(&what).map_err(|e| e.to_string())?,
            what_key: grant_key(&what),
            summary: describe_request(&what),
            request_id: None,
            created_by: actor.to_owned(),
        })
        .await
        .map_err(|e| e.to_string())?;
    audit(
        db,
        actor,
        AUDIT_ACCESS_APPROVE,
        &record.what_key,
        "approved",
        serde_json::json!({
            "summary": record.summary,
            "scope": record.scope_kind,
            "scope_id": record.scope_id,
            "direct": true,
        }),
    )
    .await;
    grant_view(record).ok_or_else(|| "The stored grant is not valid.".to_owned())
}

/// Removes a grant. Returns whether it existed.
pub async fn revoke_grant(db: &StorageDb, grant_id: &str, actor: &str) -> Result<bool, String> {
    let removed = db
        .access()
        .delete_grant(grant_id)
        .await
        .map_err(|e| e.to_string())?;
    let Some(removed) = removed else {
        return Ok(false);
    };
    audit(
        db,
        actor,
        AUDIT_ACCESS_REVOKE,
        &removed.what_key,
        "applied",
        serde_json::json!({
            "summary": removed.summary,
            "scope": removed.scope_kind,
            "scope_id": removed.scope_id,
        }),
    )
    .await;
    Ok(true)
}

/// Everything the Access window shows.
pub async fn load_access_view(db: &StorageDb) -> Result<AccessView, StorageError> {
    let repo = db.access();
    let mut pending: Vec<AccessRequestView> = repo
        .list_requests(Some(ACCESS_STATUS_PENDING), 200)
        .await?
        .into_iter()
        .map(request_view)
        .collect();
    pending.reverse();
    let recent = repo
        .list_requests(None, 60)
        .await?
        .into_iter()
        .filter(|record| record.status != ACCESS_STATUS_PENDING)
        .take(30)
        .map(request_view)
        .collect();
    let grants = repo
        .list_grants()
        .await?
        .into_iter()
        .filter_map(grant_view)
        .collect();
    Ok(AccessView {
        pending,
        recent,
        grants,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn paths(tmp: &Path) -> SandboxPolicyPaths {
        SandboxPolicyPaths {
            user_home: Some(tmp.join("home")),
            bot_swarm_home: tmp.join("home").join(".bot-swarm"),
        }
    }

    fn subject(interactive: bool) -> AccessSubject {
        AccessSubject {
            session_id: SessionId::new("sess_1"),
            bot_id: Some(BotId::new("bot_main")),
            project_id: Some(ProjectId::new("proj_app")),
            interactive,
            cancel: None,
        }
    }

    fn folder(path: &Path, write: bool) -> AccessRequest {
        AccessRequest::Path {
            path: path.to_path_buf(),
            write,
        }
    }

    /// A cancelled turn stops waiting and its request can no longer be approved (review-3 R17).
    #[tokio::test]
    async fn a_cancelled_turn_stops_the_wait_and_expires_the_request() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = StorageDb::open_in_memory().await?;
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data)?;
        let policy = paths(tmp.path());
        let cancel = CancellationToken::new();
        let waiter = {
            let (db, policy, data) = (db.clone(), policy.clone(), data.clone());
            let subject = subject(true).with_cancel(Some(cancel.clone()));
            tokio::spawn(async move {
                request_access(
                    &db,
                    None,
                    &policy,
                    &subject,
                    folder(&data, false),
                    "",
                    SOURCE_BOT,
                    Duration::from_secs(60),
                )
                .await
            })
        };
        let started = tokio::time::Instant::now();
        while load_access_view(&db).await?.pending.is_empty() {
            assert!(started.elapsed() < Duration::from_secs(5), "no request");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let request_id = load_access_view(&db).await?.pending[0].id.clone();
        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(5), waiter).await??;
        assert_eq!(
            outcome,
            AccessOutcome::Denied {
                reason: "The turn was cancelled.".to_owned()
            }
        );
        assert!(load_access_view(&db).await?.pending.is_empty());
        assert!(
            resolve_request(&db, &request_id, true, GrantScope::Bot, "user")
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_folder_request_waits_for_the_user_and_becomes_a_grant() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = StorageDb::open_in_memory().await?;
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data)?;
        let policy = paths(tmp.path());

        // Nobody answers: the request stays pending.
        let outcome = request_access(
            &db,
            None,
            &policy,
            &subject(true),
            folder(&data, true),
            "I need the data\nset",
            SOURCE_BOT,
            Duration::from_millis(50),
        )
        .await;
        let AccessOutcome::Pending { request_id } = outcome else {
            panic!("expected a pending request, got {outcome:?}");
        };
        let view = load_access_view(&db).await?;
        assert_eq!(view.pending.len(), 1);
        assert_eq!(view.pending[0].kind, "path");
        assert_eq!(view.pending[0].reason, "I need the dataset");
        assert!(view.pending[0]
            .summary
            .starts_with("Read and change files in "));
        assert!(!view.pending[0].scopes.contains(&GrantScope::Once));

        // The user allows it for the Bot. The waiting side sees the answer.
        let waiter = {
            let (db, policy, data) = (db.clone(), policy.clone(), data.clone());
            tokio::spawn(async move {
                request_access(
                    &db,
                    None,
                    &policy,
                    &subject(true),
                    folder(&data, true),
                    "",
                    SOURCE_BOT,
                    Duration::from_secs(10),
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        resolve_request(&db, &request_id, true, GrantScope::Bot, "user")
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(
            waiter.await?,
            AccessOutcome::Granted {
                scope: GrantScope::Bot,
                already_granted: false
            }
        );
        assert!(
            resolve_request(&db, &request_id, false, GrantScope::Once, "user")
                .await
                .is_err()
        );

        // A later session of the same Bot is covered, also for a sub-folder and for reading.
        let later = AccessSubject {
            session_id: SessionId::new("sess_2"),
            ..subject(false)
        };
        assert_eq!(
            request_access(
                &db,
                None,
                &policy,
                &later,
                folder(&data.join("sub"), false),
                "",
                SOURCE_BOT,
                Duration::ZERO,
            )
            .await,
            AccessOutcome::Granted {
                scope: GrantScope::Bot,
                already_granted: true
            }
        );
        let grants = session_grants(
            &db,
            &later.session_id,
            later.bot_id.as_ref(),
            later.project_id.as_ref(),
        )
        .await?;
        assert_eq!(grants.paths().len(), 1);

        // Removing the grant closes it again.
        let view = load_access_view(&db).await?;
        assert_eq!(view.grants.len(), 1);
        assert!(revoke_grant(&db, &view.grants[0].id, "user")
            .await
            .map_err(anyhow::Error::msg)?);
        let kinds: Vec<String> = db
            .audit()
            .list_audit_logs(None, None)
            .await?
            .into_iter()
            .map(|log| log.action_kind)
            .collect();
        assert!(kinds.contains(&AUDIT_ACCESS_REQUEST.to_owned()));
        assert!(kinds.contains(&AUDIT_ACCESS_APPROVE.to_owned()));
        assert!(kinds.contains(&AUDIT_ACCESS_REVOKE.to_owned()));
        Ok(())
    }

    #[tokio::test]
    async fn the_deny_list_and_external_triggers_cannot_be_asked_past() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = StorageDb::open_in_memory().await?;
        let policy = paths(tmp.path());
        let ssh = tmp.path().join("home").join(".ssh");
        std::fs::create_dir_all(&ssh)?;

        // The deny list wins, also for a direct grant.
        let outcome = request_access(
            &db,
            None,
            &policy,
            &subject(true),
            folder(&ssh, false),
            "",
            SOURCE_BOT,
            Duration::ZERO,
        )
        .await;
        assert!(
            matches!(&outcome, AccessOutcome::Denied { reason } if reason.contains("deny list")),
            "{outcome:?}"
        );
        assert!(add_grant(
            &db,
            &policy,
            folder(&ssh, false),
            GrantScope::Global,
            "",
            "user"
        )
        .await
        .is_err());

        // Review-3 S-H4: the Bot Swarm home (its run folder with the admin socket and every
        // session's brokers) cannot be asked for, nor a folder around it.
        let run = tmp.path().join("home").join(".bot-swarm").join("run");
        std::fs::create_dir_all(run.join("s").join("other"))?;
        for path in [
            run.clone(),
            run.join("s").join("other"),
            run.join("admin.sock"),
            tmp.path().join("home"),
        ] {
            let outcome = request_access(
                &db,
                None,
                &policy,
                &subject(true),
                folder(&path, true),
                "",
                SOURCE_BOT,
                Duration::ZERO,
            )
            .await;
            assert!(
                matches!(&outcome, AccessOutcome::Denied { reason }
                    if reason.contains("deny list") || reason.contains("protected path")),
                "{}: {outcome:?}",
                path.display()
            );
        }
        assert!(load_access_view(&db).await?.pending.is_empty());

        // A session that no user started gets no prompt.
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data)?;
        let outcome = request_access(
            &db,
            None,
            &policy,
            &subject(false),
            folder(&data, false),
            "",
            SOURCE_BOT,
            Duration::ZERO,
        )
        .await;
        assert!(
            matches!(outcome, AccessOutcome::Denied { .. }),
            "{outcome:?}"
        );
        assert!(load_access_view(&db).await?.pending.is_empty());

        // The user can grant it in advance; then that session is covered.
        add_grant(
            &db,
            &policy,
            folder(&data, false),
            GrantScope::Project,
            "proj_app",
            "user",
        )
        .await
        .map_err(anyhow::Error::msg)?;
        assert!(matches!(
            request_access(
                &db,
                None,
                &policy,
                &subject(false),
                folder(&data, false),
                "",
                SOURCE_BOT,
                Duration::ZERO,
            )
            .await,
            AccessOutcome::Granted { .. }
        ));
        // Relative paths and non-hosts are refused before any prompt.
        for bad in [
            folder(Path::new("relative/dir"), false),
            folder(Path::new("/"), true),
            AccessRequest::NetworkHost {
                host: "not a host".to_owned(),
                port: None,
            },
        ] {
            assert!(matches!(
                request_access(
                    &db,
                    None,
                    &policy,
                    &subject(true),
                    bad,
                    "",
                    SOURCE_BOT,
                    Duration::ZERO
                )
                .await,
                AccessOutcome::Denied { .. }
            ));
        }
        Ok(())
    }

    #[tokio::test]
    async fn settings_round_trip_with_an_audit_row() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        assert_eq!(load_settings(&db).await, SecuritySettings::default());
        let mut settings = SecuritySettings {
            network_mode: bs_security::NetworkMode::Proxy,
            ..SecuritySettings::default()
        };
        settings
            .extensions
            .insert("bundled.sandbox.docker".to_owned(), true);
        save_settings(&db, "user", settings.clone()).await?;
        assert_eq!(load_settings(&db).await, settings);
        let logs = db
            .audit()
            .list_audit_logs(None, Some(AUDIT_SECURITY_SETTINGS))
            .await?;
        assert_eq!(logs.len(), 1);
        Ok(())
    }
}
