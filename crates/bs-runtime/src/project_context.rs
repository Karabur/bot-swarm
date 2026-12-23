//! Project context in the running app (`T4.4`–`T4.6`): one [`ProjectContextManager`] for all
//! trusted Projects, the `context.*` Core MCP tools on top of it, and vault-backed credentials
//! for remote mounts.
//!
//! - The mounts of a Project come from its `[[context]]` tables. Core registers them only while
//!   the Project is trusted and its `project.toml` on disk matches the pinned hash (`SEC-S2`).
//!   Every call checks this again: a changed file removes the mounts until the user approves it.
//! - Every call is scoped to the caller's own Project. The manager asks
//!   `PolicyGate::check(ContextAccess)` before each list, search, read and write (`SEC-U4`).
//! - Remote mounts (`ssh_dir`, `google_drive`, `linear`) name a vault credential. Core resolves
//!   it for one call only: a lease bound to a one-call session for HTTPS (sent through
//!   [`VaultHttpClient`]), or a private `ssh-agent` for SSH. A `SecretLeaseRequest` policy check
//!   runs first. The value never reaches a tool result, and everything returned is scrubbed
//!   (`SEC-U3`).
//!
//! Mount IDs: the built-in notes mount [`NOTES_MOUNT_ID`] (`<project anchor>/context/`), then
//! one per `[[context]]` table, named after its kind (`local_dir`, `ssh_dir`, `google_drive`,
//! `linear`). A second mount of the same kind is `<kind>_2`, and so on.
//!
//! A relative `local_dir` path is relative to the folder that holds `.bot-swarm/` (the
//! repository), or to the project's repository path for projects kept under
//! `~/.bot-swarm/projects/`. A `~` or `~/...` path expands against the OS user's home directory.
//!
//! The `credential` of a remote mount:
//! - `{{BS_SECRET:<name>}}` or `<name>`: a Bot secret (Access & Security → Bot secrets). For
//!   `google_drive` and `linear` its allowed hosts must include `www.googleapis.com` or
//!   `api.linear.app`. For `ssh_dir` it must allow use as an SSH key; its value is the private
//!   key.
//! - `ssh-key`, `ssh-key:bot`, `ssh-key:project` or `ssh-key:global` (`ssh_dir` only): a Bot
//!   Swarm-owned SSH key. `ssh-key` takes the most specific key that exists.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use bs_core::{
    ContextBoxFuture, ContextConnector, ContextError, ContextItemContent, ContextItemMeta,
    ContextMountSummary, ContextRawBytes, ContextSearchHit, GoogleDriveConnector, LinearConnector,
    LocalDirConnector, OpenSshCliTransport, ProjectContextManager, SshDirConnector, SshTarget,
    SshTransport, SyncStats,
};
use bs_mcp::{
    CallToolResult, ContextDeleteParams, ContextListMountsParams, ContextListParams,
    ContextReadParams, ContextSearchParams, McpSessionPrincipal, WriteProjectNoteParams,
};
use bs_proto::{ContextMountSpec, PolicyCheckContext, PolicyGate, ProjectId, SessionId};
use bs_storage::{
    bot_secret_vault_name, local_mount_base, resolve_local_mount_root, validate_bot_secret_name,
    ProjectRecord, StorageDb, StoredTrustStatus, VaultSecretRecord,
};
use bs_vault::{
    HttpExchangeTransport, ReqwestTransport, ScrubberSource, SecretLeaseManager, SecretScrubber,
    SshAgentBroker, SshKeyScope, VaultHttpClient,
};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::bot_secrets::check_secret_lease_for;
use crate::config_watch::{check_config_file, project_toml_path, ConfigFileTrust};
use crate::runtime::RuntimeShared;

/// Mount ID of the shared notes folder of every Project (`<anchor>/context/`).
pub const NOTES_MOUNT_ID: &str = "project_context";
/// Host of the Google Drive REST API.
pub const GOOGLE_DRIVE_HOST: &str = "www.googleapis.com";
/// Host of the Linear GraphQL API.
pub const LINEAR_HOST: &str = "api.linear.app";

/// Lifetime of the lease of one remote call. It is revoked when the call ends.
const REMOTE_LEASE_TTL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 100;
/// `AF_UNIX` socket paths must stay below this length (104 bytes on macOS).
const MAX_SOCKET_PATH: usize = 100;

tokio::task_local! {
    /// The caller of the context call in progress. Remote mounts read it to check the
    /// credential lease for the caller (the connector trait has no caller argument).
    static CALLER: PolicyCheckContext;
}

/// The mounts of a Project, as `context.list_mounts` returns them.
#[derive(Debug, Clone, Serialize)]
pub struct ContextMountsView {
    pub project_id: ProjectId,
    pub mounts: Vec<ContextMountSummary>,
    /// Mounts that could not be opened, and why.
    pub notices: Vec<String>,
}

/// One search hit, with the mount it came from.
#[derive(Debug, Clone, Serialize)]
pub struct ContextHit {
    pub mount_id: String,
    pub uri: String,
    pub title: String,
    pub snippet: String,
    pub score: usize,
}

/// Search hits across mounts, and the mounts that failed.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ContextSearchOutcome {
    pub hits: Vec<ContextHit>,
    /// `<mount_id>: <reason>` for each mount that could not be searched.
    pub errors: Vec<String>,
}

/// The content of one context item.
#[derive(Debug, Clone, Serialize)]
pub struct ContextReadOutcome {
    pub mount_id: String,
    pub uri: String,
    pub mime_type: String,
    pub content: String,
    /// The item is larger than the read limit (2 MB) and was cut.
    pub truncated: bool,
    /// Lines in the item (before `start_line` / `end_line` were applied).
    pub total_lines: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
}

/// The items of one folder, as `context.list` returns them.
#[derive(Debug, Clone, Serialize)]
pub struct ContextListOutcome {
    pub mount_id: String,
    pub items: Vec<ContextItemMeta>,
}

/// Process-wide state: the manager, what is registered, and the transports.
pub(crate) struct ProjectContextService {
    manager: ProjectContextManager,
    /// Pinned `project.toml` hash and notices of each registered Project. The lock also
    /// serializes registration.
    registered: tokio::sync::Mutex<HashMap<ProjectId, Registration>>,
    http_transport: OnceLock<Arc<dyn HttpExchangeTransport>>,
    /// Test hooks.
    http_override: Mutex<Option<Arc<dyn HttpExchangeTransport>>>,
    ssh_override: Mutex<Option<Arc<dyn SshTransport>>>,
}

struct Registration {
    sha256: String,
    notices: Vec<String>,
}

impl ProjectContextService {
    pub(crate) fn new(db: StorageDb, policy_gate: Arc<dyn PolicyGate>) -> Self {
        Self {
            manager: ProjectContextManager::new(db, policy_gate),
            registered: tokio::sync::Mutex::new(HashMap::new()),
            http_transport: OnceLock::new(),
            http_override: Mutex::new(None),
            ssh_override: Mutex::new(None),
        }
    }

    pub(crate) fn set_test_transports(
        &self,
        http: Option<Arc<dyn HttpExchangeTransport>>,
        ssh: Option<Arc<dyn SshTransport>>,
    ) {
        *self.http_override.lock().unwrap_or_else(|p| p.into_inner()) = http;
        *self.ssh_override.lock().unwrap_or_else(|p| p.into_inner()) = ssh;
    }

    fn http_transport(&self) -> Result<Arc<dyn HttpExchangeTransport>, String> {
        if let Some(transport) = self
            .http_override
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Ok(transport);
        }
        if let Some(transport) = self.http_transport.get() {
            return Ok(Arc::clone(transport));
        }
        let transport: Arc<dyn HttpExchangeTransport> = Arc::new(
            ReqwestTransport::new().map_err(|e| format!("could not start the HTTP client: {e}"))?,
        );
        Ok(Arc::clone(self.http_transport.get_or_init(|| transport)))
    }

    fn ssh_override(&self) -> Option<Arc<dyn SshTransport>> {
        self.ssh_override
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Registers the mounts of `project_id` if it is trusted and its `project.toml` matches the
    /// pinned hash, and removes them otherwise.
    async fn ensure_project(
        &self,
        shared: &Arc<RuntimeShared>,
        project_id: &ProjectId,
    ) -> Result<(), String> {
        let mut registered = self.registered.lock().await;
        let record = match shared.db.projects().get_project(project_id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                self.forget(&mut registered, project_id);
                return Err(format!(
                    "project `{project_id}` is not registered on this node"
                ));
            }
            Err(err) => return Err(format!("could not read project `{project_id}`: {err}")),
        };
        if record.trust_status != StoredTrustStatus::Trusted {
            self.forget(&mut registered, project_id);
            return Err(format!(
                "project `{project_id}` has configuration changes that are not approved yet; \
                 its context mounts stay off until you approve its `project.toml`"
            ));
        }
        let trust = check_config_file(&shared.db, &project_toml_path(&record)).await;
        let sha256 = match &trust {
            ConfigFileTrust::Trusted { sha256 } => sha256.clone(),
            other => {
                self.forget(&mut registered, project_id);
                return Err(format!(
                    "the `project.toml` of project `{project_id}` {}; its context mounts stay \
                     off until you approve it",
                    other.describe()
                ));
            }
        };
        if registered
            .get(project_id)
            .is_some_and(|r| r.sha256 == sha256)
            && self.manager.is_registered(project_id)
        {
            return Ok(());
        }
        let denies = mount_deny_rules(shared).await;
        let (connectors, notices) = build_connectors(shared, &record, &denies);
        self.manager
            .register_trusted_project(
                project_id.clone(),
                PathBuf::from(&record.anchor_path),
                connectors,
            )
            .await
            .map_err(|e| format!("could not open the context of project `{project_id}`: {e}"))?;
        tracing::info!(project_id = %project_id, "registered project context mounts");
        registered.insert(project_id.clone(), Registration { sha256, notices });
        Ok(())
    }

    fn forget(&self, registered: &mut HashMap<ProjectId, Registration>, project_id: &ProjectId) {
        registered.remove(project_id);
        if self.manager.unregister_project(project_id) {
            tracing::info!(project_id = %project_id, "removed project context mounts (project not trusted)");
        }
    }

    async fn notices(&self, project_id: &ProjectId) -> Vec<String> {
        self.registered
            .lock()
            .await
            .get(project_id)
            .map(|r| r.notices.clone())
            .unwrap_or_default()
    }
}

/// Project context for one caller: what the `context.*` Core MCP tools and the paired-device
/// search use.
///
/// The Project is always the caller's own (`PolicyCheckContext::project_id`). Results and
/// errors are scrubbed with the runtime's current [`SecretScrubber`].
#[derive(Clone)]
pub struct ProjectContext {
    shared: Arc<RuntimeShared>,
}

impl std::fmt::Debug for ProjectContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectContext").finish_non_exhaustive()
    }
}

impl ProjectContext {
    pub(crate) fn new(shared: Arc<RuntimeShared>) -> Self {
        Self { shared }
    }

    fn service(&self) -> &ProjectContextService {
        &self.shared.context
    }

    fn scrubber(&self) -> Arc<SecretScrubber> {
        (self.shared.scrubber)()
    }

    /// Runs `body` for the caller's Project with the caller set for remote mounts, and
    /// scrubs the error text.
    async fn run<T, F>(&self, caller: &PolicyCheckContext, body: F) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, String>>,
    {
        let result = CALLER.scope(caller.clone(), body).await;
        result.map_err(|err| self.scrubber().scrub_str(&err))
    }

    fn project_of(caller: &PolicyCheckContext) -> Result<ProjectId, String> {
        caller.project_id.clone().ok_or_else(|| {
            "this session does not belong to a project, so it has no project context".to_owned()
        })
    }

    /// The mounts of the caller's Project.
    pub async fn list_mounts(
        &self,
        caller: &PolicyCheckContext,
    ) -> Result<ContextMountsView, String> {
        let shared = &self.shared;
        let service = self.service();
        let view = self
            .run(caller, async {
                let project = Self::project_of(caller)?;
                service.ensure_project(shared, &project).await?;
                let mounts = service
                    .manager
                    .list_mounts(caller, &project)
                    .map_err(|e| e.to_string())?;
                Ok(ContextMountsView {
                    notices: service.notices(&project).await,
                    project_id: project,
                    mounts,
                })
            })
            .await?;
        let scrubber = self.scrubber();
        Ok(ContextMountsView {
            project_id: view.project_id,
            mounts: view
                .mounts
                .into_iter()
                .map(|m| ContextMountSummary {
                    mount_id: m.mount_id,
                    kind: m.kind,
                    label: scrubber.scrub_str(&m.label),
                    writable: m.writable,
                    details: scrubber.scrub_str(&m.details),
                })
                .collect(),
            notices: view.notices.iter().map(|n| scrubber.scrub_str(n)).collect(),
        })
    }

    /// Searches one mount, or every mount of the caller's Project. A failing mount does not
    /// fail a search over all mounts; it is listed in `errors`.
    pub async fn search(
        &self,
        caller: &PolicyCheckContext,
        query: &str,
        mount_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ContextSearchOutcome, String> {
        let (outcome, _) = self
            .search_scoped(caller, query, mount_id, true, limit)
            .await?;
        Ok(outcome)
    }

    /// Like [`Self::search`], with `include_remote = false` restricting un-targeted searches
    /// to local mounts (`local_dir` and `project_context`). The returned boolean is `true`
    /// when remote mounts were skipped.
    pub async fn search_scoped(
        &self,
        caller: &PolicyCheckContext,
        query: &str,
        mount_id: Option<&str>,
        include_remote: bool,
        limit: Option<usize>,
    ) -> Result<(ContextSearchOutcome, bool), String> {
        let limit = limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let shared = &self.shared;
        let service = self.service();
        let (mut outcome, skipped_remote) = self
            .run(caller, async {
                if query.trim().is_empty() {
                    return Err("the search query is empty".to_owned());
                }
                let project = Self::project_of(caller)?;
                service.ensure_project(shared, &project).await?;
                let mut skipped_remote = false;
                let mounts: Vec<String> = match mount_id {
                    Some(id) => vec![id.to_owned()],
                    None => {
                        let all = service
                            .manager
                            .list_mounts(caller, &project)
                            .map_err(|e| e.to_string())?;
                        let mut picked = Vec::new();
                        for m in all {
                            if !include_remote && m.kind != "local_dir" {
                                skipped_remote = true;
                                continue;
                            }
                            picked.push(m.mount_id);
                        }
                        picked
                    }
                };
                let mut outcome = ContextSearchOutcome::default();
                for mount in mounts {
                    match service
                        .manager
                        .search_mount(caller, &project, &mount, query, limit)
                        .await
                    {
                        Ok(hits) => {
                            outcome
                                .hits
                                .extend(hits.into_iter().map(|h: ContextSearchHit| ContextHit {
                                    mount_id: mount.clone(),
                                    uri: h.uri,
                                    title: h.title,
                                    snippet: h.snippet,
                                    score: h.score,
                                }))
                        }
                        Err(err) if mount_id.is_some() => return Err(err.to_string()),
                        Err(err) => outcome.errors.push(format!("{mount}: {err}")),
                    }
                }
                Ok((outcome, skipped_remote))
            })
            .await?;
        outcome
            .hits
            .sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.uri.cmp(&b.uri)));
        outcome.hits.truncate(limit);
        let scrubber = self.scrubber();
        for hit in &mut outcome.hits {
            hit.uri = scrubber.scrub_str(&hit.uri);
            hit.title = scrubber.scrub_str(&hit.title);
            hit.snippet = scrubber.scrub_str(&hit.snippet);
        }
        for err in &mut outcome.errors {
            *err = scrubber.scrub_str(err);
        }
        Ok((outcome, skipped_remote))
    }

    /// Reads bounded raw bytes from a local mount for binary/image preview, returning `None`
    /// for remote mounts that only serve text via [`Self::read`].
    pub async fn read_raw(
        &self,
        caller: &PolicyCheckContext,
        path: &str,
        mount_id: &str,
        max_bytes: usize,
    ) -> Result<Option<ContextRawBytes>, String> {
        let shared = &self.shared;
        let service = self.service();
        self.run(caller, async {
            let project = Self::project_of(caller)?;
            service.ensure_project(shared, &project).await?;
            service
                .manager
                .read_raw_bytes(caller, &project, mount_id, path, max_bytes)
                .await
                .map_err(|e| e.to_string())
        })
        .await
    }

    /// Reads one item. `path` is an item URI from a list or search result, or a path relative
    /// to `mount_id`. `start_line` / `end_line` (1-based, inclusive) select lines.
    pub async fn read(
        &self,
        caller: &PolicyCheckContext,
        path: &str,
        mount_id: Option<&str>,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<ContextReadOutcome, String> {
        let shared = &self.shared;
        let service = self.service();
        let (mount, item) = self
            .run(caller, async {
                let project = Self::project_of(caller)?;
                service.ensure_project(shared, &project).await?;
                let mounts = service
                    .manager
                    .list_mounts(caller, &project)
                    .map_err(|e| e.to_string())?;
                let project = &project;
                let read = |mount: String| async move {
                    service
                        .manager
                        .read_item(caller, project, &mount, path)
                        .await
                };
                pick_mount(path, mount_id, &mounts, read).await
            })
            .await?;
        let item: ContextItemContent = item;
        let scrubber = self.scrubber();
        let content = scrubber.scrub_str(&item.content);
        let total_lines = content.lines().count();
        let (content, start, end) = if start_line.is_some() || end_line.is_some() {
            let start = start_line.unwrap_or(1).max(1);
            let end = end_line.unwrap_or(total_lines).min(total_lines);
            let picked = if start > end {
                String::new()
            } else {
                content
                    .lines()
                    .skip(start - 1)
                    .take(end + 1 - start)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (picked, Some(start), Some(end))
        } else {
            (content, None, None)
        };
        Ok(ContextReadOutcome {
            mount_id: mount,
            uri: scrubber.scrub_str(&item.uri),
            mime_type: item.mime_type,
            content,
            truncated: item.truncated,
            total_lines,
            start_line: start,
            end_line: end,
        })
    }

    /// Lists a folder of a mount. `path` is a folder relative to the mount or an item URI;
    /// `None` or empty lists the mount root. The mount is chosen as for [`Self::read`].
    pub async fn list(
        &self,
        caller: &PolicyCheckContext,
        path: Option<&str>,
        mount_id: Option<&str>,
    ) -> Result<ContextListOutcome, String> {
        let shared = &self.shared;
        let service = self.service();
        let path = path.map(str::trim).unwrap_or_default();
        let (mount, items) = self
            .run(caller, async {
                let project = Self::project_of(caller)?;
                service.ensure_project(shared, &project).await?;
                let mounts = service
                    .manager
                    .list_mounts(caller, &project)
                    .map_err(|e| e.to_string())?;
                let project = &project;
                let list = |mount: String| async move {
                    let sub = strip_item_uri(path, &mount);
                    let sub = (!sub.is_empty() && sub != "/").then_some(sub);
                    service
                        .manager
                        .list_items(caller, project, &mount, sub)
                        .await
                };
                if path.is_empty() || path == "/" {
                    let mount = match mount_id {
                        Some(id) => id.to_owned(),
                        None if mounts.len() == 1 => mounts[0].mount_id.clone(),
                        None => {
                            return Err(format!(
                                "give `mount_id` to list a mount root (one of: {})",
                                mount_list(&mounts)
                            ))
                        }
                    };
                    let items = list(mount.clone()).await.map_err(|e| e.to_string())?;
                    return Ok((mount, items));
                }
                pick_mount(path, mount_id, &mounts, list).await
            })
            .await?;
        let scrubber = self.scrubber();
        Ok(ContextListOutcome {
            mount_id: mount,
            items: items
                .into_iter()
                .map(|item| ContextItemMeta {
                    uri: scrubber.scrub_str(&item.uri),
                    name: scrubber.scrub_str(&item.name),
                    ..item
                })
                .collect(),
        })
    }

    /// Deletes a Markdown note from the Project's shared `context/` folder (the only writable
    /// mount), with the same checks as [`Self::write_project_note`]. Returns the note's URI.
    pub async fn delete_project_note(
        &self,
        caller: &PolicyCheckContext,
        relative_path: &str,
    ) -> Result<String, String> {
        let shared = &self.shared;
        let service = self.service();
        let uri = self
            .run(caller, async {
                let project = Self::project_of(caller)?;
                service.ensure_project(shared, &project).await?;
                service
                    .manager
                    .delete_project_note(caller, &project, relative_path)
                    .await
                    .map_err(|e| match e {
                        ContextError::Io(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            format!("no note `{relative_path}` in the project context")
                        }
                        other => other.to_string(),
                    })
            })
            .await?;
        Ok(self.scrubber().scrub_str(&uri))
    }

    /// Writes (or appends to) a Markdown note in the Project's shared `context/` folder.
    /// Returns the note's URI.
    pub async fn write_project_note(
        &self,
        caller: &PolicyCheckContext,
        relative_path: &str,
        content: &str,
        append: bool,
    ) -> Result<String, String> {
        let shared = &self.shared;
        let service = self.service();
        let uri = self
            .run(caller, async {
                let project = Self::project_of(caller)?;
                service.ensure_project(shared, &project).await?;
                let body = if append {
                    match service
                        .manager
                        .read_item(caller, &project, NOTES_MOUNT_ID, relative_path)
                        .await
                    {
                        Ok(existing) if existing.truncated => {
                            return Err(format!(
                                "`{relative_path}` is larger than 2 MB; it cannot be appended to"
                            ));
                        }
                        Ok(existing) => {
                            let mut body = existing.content;
                            if !body.is_empty() && !body.ends_with('\n') {
                                body.push('\n');
                            }
                            body.push_str(content);
                            body
                        }
                        Err(ContextError::Io(err))
                            if err.kind() == std::io::ErrorKind::NotFound =>
                        {
                            content.to_owned()
                        }
                        Err(err) => return Err(err.to_string()),
                    }
                } else {
                    content.to_owned()
                };
                service
                    .manager
                    .write_project_note(caller, &project, relative_path, &body)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await?;
        Ok(self.scrubber().scrub_str(&uri))
    }
}

/// Comma list of mount ids, for error texts.
fn mount_list(mounts: &[ContextMountSummary]) -> String {
    mounts
        .iter()
        .map(|m| m.mount_id.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `path` without the `local://<mount>/` or `ssh://<mount>/` prefix of `mount`.
fn strip_item_uri<'p>(path: &'p str, mount: &str) -> &'p str {
    for scheme in ["local://", "ssh://"] {
        if let Some(rest) = path
            .strip_prefix(scheme)
            .and_then(|rest| rest.strip_prefix(mount))
        {
            if rest.is_empty() {
                return "";
            }
            if let Some(rel) = rest.strip_prefix('/') {
                return rel;
            }
        }
    }
    path
}

/// Chooses the mount for `path` and runs `attempt` on it (F2). In order: the given
/// `mount_id`; the mount named by an item URI; the only mount of the Project; else the one
/// local mount (`local_dir`, which includes the notes mount) where `attempt` succeeds. Remote
/// mounts are never probed. Two or more matching local mounts are refused as ambiguous.
async fn pick_mount<T, F, Fut>(
    path: &str,
    mount_id: Option<&str>,
    mounts: &[ContextMountSummary],
    attempt: F,
) -> Result<(String, T), String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<T, ContextError>>,
{
    let chosen = mount_id
        .map(ToOwned::to_owned)
        .or_else(|| infer_mount(path, mounts))
        .or_else(|| (mounts.len() == 1).then(|| mounts[0].mount_id.clone()));
    if let Some(mount) = chosen {
        let value = attempt(mount.clone()).await.map_err(|e| e.to_string())?;
        return Ok((mount, value));
    }
    let mut matches = Vec::new();
    for mount in mounts.iter().filter(|m| m.kind == "local_dir") {
        if let Ok(value) = attempt(mount.mount_id.clone()).await {
            matches.push((mount.mount_id.clone(), value));
        }
    }
    match matches.len() {
        1 => Ok(matches.remove(0)),
        0 => Err(format!(
            "`{path}` was not found in a local mount; give `mount_id` (one of: {})",
            mount_list(mounts)
        )),
        _ => Err(format!(
            "`{path}` exists in more than one mount ({}); give `mount_id`",
            matches
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The mount named by an item URI (`local://<mount>/…`, `ssh://<mount>/…`), or the only mount
/// of the URI's kind (`gdrive://…`, `linear://…`).
fn infer_mount(path: &str, mounts: &[ContextMountSummary]) -> Option<String> {
    for scheme in ["local://", "ssh://"] {
        if let Some(rest) = path.strip_prefix(scheme) {
            let id = rest.split('/').next().unwrap_or_default();
            return mounts
                .iter()
                .find(|m| m.mount_id == id)
                .map(|m| m.mount_id.clone());
        }
    }
    let kind = if path.starts_with("gdrive://") {
        "google_drive"
    } else if path.starts_with("linear://") {
        "linear"
    } else {
        return None;
    };
    let mut of_kind = mounts.iter().filter(|m| m.kind == kind);
    match (of_kind.next(), of_kind.next()) {
        (Some(only), None) => Some(only.mount_id.clone()),
        _ => None,
    }
}

// --- Core MCP tools -------------------------------------------------------------------------

fn tool_json<T: Serialize>(value: &T) -> CallToolResult {
    CallToolResult::json(value).unwrap_or_else(|e| CallToolResult::error(e.to_string()))
}

/// Rejects a `project_id` argument that is not the caller's own Project.
fn check_requested_project(
    principal: &McpSessionPrincipal,
    requested: Option<&ProjectId>,
) -> Result<(), String> {
    match requested {
        Some(requested) if principal.project_id.as_ref() != Some(requested) => Err(format!(
            "project `{requested}` is not the project of this session"
        )),
        _ => Ok(()),
    }
}

/// `context.list_mounts`.
pub(crate) async fn tool_list_mounts(
    shared: Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: ContextListMountsParams,
) -> CallToolResult {
    if let Err(err) = check_requested_project(principal, params.project_id.as_ref()) {
        return CallToolResult::error(err);
    }
    match ProjectContext::new(shared)
        .list_mounts(&principal.to_policy_context())
        .await
    {
        Ok(view) => tool_json(&view),
        Err(err) => CallToolResult::error(err),
    }
}

/// `context.search`.
pub(crate) async fn tool_search(
    shared: Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: ContextSearchParams,
) -> CallToolResult {
    match ProjectContext::new(shared)
        .search(
            &principal.to_policy_context(),
            &params.query,
            params.mount_id.as_deref(),
            params.limit.map(|l| l as usize),
        )
        .await
    {
        Ok(outcome) => tool_json(&outcome),
        Err(err) => CallToolResult::error(err),
    }
}

/// `context.read`.
pub(crate) async fn tool_read(
    shared: Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: ContextReadParams,
) -> CallToolResult {
    match ProjectContext::new(shared)
        .read(
            &principal.to_policy_context(),
            &params.path,
            params.mount_id.as_deref(),
            params.start_line.map(|l| l as usize),
            params.end_line.map(|l| l as usize),
        )
        .await
    {
        Ok(outcome) => tool_json(&outcome),
        Err(err) => CallToolResult::error(err),
    }
}

/// `context.list`.
pub(crate) async fn tool_list(
    shared: Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: ContextListParams,
) -> CallToolResult {
    match ProjectContext::new(shared)
        .list(
            &principal.to_policy_context(),
            params.path.as_deref(),
            params.mount_id.as_deref(),
        )
        .await
    {
        Ok(outcome) => tool_json(&outcome),
        Err(err) => CallToolResult::error(err),
    }
}

/// `context.delete`.
pub(crate) async fn tool_delete(
    shared: Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: ContextDeleteParams,
) -> CallToolResult {
    match ProjectContext::new(shared)
        .delete_project_note(&principal.to_policy_context(), &params.relative_path)
        .await
    {
        Ok(uri) => tool_json(&serde_json::json!({ "deleted": true, "uri": uri })),
        Err(err) => CallToolResult::error(err),
    }
}

/// `context.write_project_note`.
pub(crate) async fn tool_write_project_note(
    shared: Arc<RuntimeShared>,
    principal: &McpSessionPrincipal,
    params: WriteProjectNoteParams,
) -> CallToolResult {
    match ProjectContext::new(shared)
        .write_project_note(
            &principal.to_policy_context(),
            &params.relative_path,
            &params.content,
            params.append,
        )
        .await
    {
        Ok(uri) => tool_json(&serde_json::json!({ "uri": uri })),
        Err(err) => CallToolResult::error(err),
    }
}

// --- Building the mounts --------------------------------------------------------------------

fn spec_kind(spec: &ContextMountSpec) -> &'static str {
    match spec {
        ContextMountSpec::LocalDir { .. } => "local_dir",
        ContextMountSpec::SshDir { .. } => "ssh_dir",
        ContextMountSpec::GoogleDrive { .. } => "google_drive",
        ContextMountSpec::Linear { .. } => "linear",
        ContextMountSpec::Plugin { .. } => "plugin",
    }
}

/// `<kind>` for the first mount of a kind, `<kind>_<n>` for the next ones.
fn mount_ids(specs: &[ContextMountSpec]) -> Vec<String> {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    specs
        .iter()
        .map(|spec| {
            let kind = spec_kind(spec);
            let n = counts.entry(kind).or_insert(0);
            *n += 1;
            if *n == 1 {
                kind.to_owned()
            } else {
                format!("{kind}_{n}")
            }
        })
        .collect()
}

/// A path from the sandbox deny lists, checked against `local_dir` mounts.
struct MountDenyRule {
    path: PathBuf,
    kind: MountDenyKind,
}

/// Which exception, if any, a deny rule makes for the project's own folder.
enum MountDenyKind {
    /// A core entry: no exception.
    Core,
    /// From the user's list: a project inside it still reaches its own folder.
    User,
    /// The Bot Swarm home: a cloud-anchored project workspace (a folder inside this `projects/`
    /// directory) still reaches its own folder, as the sandbox grants a session its workspace
    /// there. Nothing else in the home is reachable.
    BotSwarmHome { projects_dir: PathBuf },
}

/// The core and user deny lists, canonicalized. A `local_dir` mount serves files outside the
/// sandbox, so it must not open what no Bot may read.
async fn mount_deny_rules(shared: &RuntimeShared) -> Vec<MountDenyRule> {
    let paths = crate::sandbox_policy::SandboxPolicyPaths::from_config(&shared.config);
    let bs_home = bs_sandbox::canonicalize_best_effort(&paths.bot_swarm_home);
    let projects_dir = bs_home.join("projects");
    let mut rules: Vec<MountDenyRule> = crate::sandbox_policy::core_deny_entries(&paths)
        .into_iter()
        .map(|entry| {
            let path = bs_sandbox::canonicalize_best_effort(Path::new(&entry.path));
            // `<home>/projects` (per Project) makes the same own-folder exception as the home.
            let kind = if path == bs_home || entry.per_project {
                MountDenyKind::BotSwarmHome {
                    projects_dir: projects_dir.clone(),
                }
            } else {
                MountDenyKind::Core
            };
            MountDenyRule { path, kind }
        })
        .collect();
    match shared.db.sandbox_policy().list_denies().await {
        Ok(entries) => rules.extend(entries.into_iter().filter_map(|entry| {
            crate::sandbox_policy::expand_deny_path(&entry.path, paths.user_home.as_deref()).map(
                |path| MountDenyRule {
                    path: bs_sandbox::canonicalize_best_effort(&path),
                    kind: MountDenyKind::User,
                },
            )
        })),
        Err(err) => {
            tracing::warn!(error = %err, "could not read the user deny list for context mounts");
        }
    }
    rules
}

/// Why a `local_dir` mount at `root` must stay off, if it must.
///
/// - A mount inside a core deny entry is refused.
/// - A mount inside a user deny entry is refused, unless it is inside the project's own folder
///   `base` (the same exception the sandbox makes for a project's own workspace).
/// - A mount inside the Bot Swarm home is refused, unless it is inside the project's own folder
///   and that folder is a cloud-anchored project workspace (`<home>/projects/<id>`).
/// - A mount that contains any denied path is refused: the connector cannot hide a subfolder.
fn mount_denied(root: &Path, base: &Path, rules: &[MountDenyRule]) -> Option<String> {
    let root = bs_sandbox::canonicalize_best_effort(root);
    let base = bs_sandbox::canonicalize_best_effort(base);
    for rule in rules {
        let own_folder = root.starts_with(&base)
            && match &rule.kind {
                MountDenyKind::Core => false,
                MountDenyKind::User => true,
                MountDenyKind::BotSwarmHome { projects_dir } => {
                    base.starts_with(projects_dir) && base != *projects_dir
                }
            };
        if root.starts_with(&rule.path) && !own_folder {
            return Some(format!(
                "it is inside the denied path {}",
                rule.path.display()
            ));
        }
        if rule.path.starts_with(&root) && rule.path != root {
            return Some(format!(
                "it contains the denied path {}",
                rule.path.display()
            ));
        }
    }
    None
}

fn build_connectors(
    shared: &Arc<RuntimeShared>,
    record: &ProjectRecord,
    denies: &[MountDenyRule],
) -> (Vec<Arc<dyn ContextConnector>>, Vec<String>) {
    let mut connectors: Vec<Arc<dyn ContextConnector>> = Vec::new();
    let mut notices = Vec::new();
    let base = local_mount_base(record, shared.config.user_home.as_deref());
    for (spec, mount_id) in record
        .manifest
        .context
        .iter()
        .zip(mount_ids(&record.manifest.context))
    {
        match spec {
            ContextMountSpec::LocalDir { path, label } => {
                let root =
                    match resolve_local_mount_root(path, &base, shared.config.user_home.as_deref())
                    {
                        Ok(root) => root,
                        Err(err) => {
                            notices.push(format!(
                                "mount `{mount_id}` ({}) is not available: {err}",
                                path.display()
                            ));
                            continue;
                        }
                    };
                if let Some(reason) = mount_denied(&root, &base, denies) {
                    tracing::warn!(mount = %mount_id, root = %root.display(), %reason, "context mount refused by the deny list");
                    notices.push(format!(
                        "mount `{mount_id}` ({}) is not available: {reason}, which the sandbox \
                         deny list keeps from every Bot",
                        root.display()
                    ));
                    continue;
                }
                match LocalDirConnector::new(mount_id.clone(), &root, label.clone(), false) {
                    Ok(conn) => connectors.push(Arc::new(conn)),
                    Err(err) => notices.push(format!(
                        "mount `{mount_id}` ({}) is not available: {err}",
                        root.display()
                    )),
                }
            }
            ContextMountSpec::SshDir { .. }
            | ContextMountSpec::GoogleDrive { .. }
            | ContextMountSpec::Linear { .. } => connectors.push(Arc::new(RemoteMount {
                mount_id,
                project_id: record.project_id.clone(),
                spec: spec.clone(),
                shared: Arc::downgrade(shared),
            })),
            ContextMountSpec::Plugin { connector_id, .. } => notices.push(format!(
                "mount `{mount_id}` uses the connector plugin `{connector_id}`, which this node \
                 does not support yet"
            )),
        }
    }
    (connectors, notices)
}

// --- Remote mounts --------------------------------------------------------------------------

/// A `ssh_dir`, `google_drive` or `linear` mount. It holds no credential: each call resolves
/// the credential for the current caller, builds the connector, and drops both afterwards.
struct RemoteMount {
    mount_id: String,
    project_id: ProjectId,
    spec: ContextMountSpec,
    shared: Weak<RuntimeShared>,
}

/// A connector ready for one call, and what to clean up after it.
struct LiveRemote {
    conn: Box<dyn ContextConnector>,
    // Dropped after `conn`.
    _cleanup: Cleanup,
}

/// Revokes the call's lease, stops its ssh-agent and removes the agent's folder.
#[derive(Default)]
struct Cleanup {
    lease: Option<(Arc<SecretLeaseManager>, SessionId)>,
    agent: Option<SshAgentBroker>,
    agent_dir: Option<PathBuf>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some((leases, session)) = self.lease.take() {
            leases.revoke_session_leases(&session);
        }
        drop(self.agent.take());
        if let Some(dir) = self.agent_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// What a mount's `credential` names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Credential {
    /// A Bot secret (`vault_secrets`, value under `bot.<name>`).
    BotSecret(String),
    /// A Bot Swarm-owned SSH key. `None`: the most specific one that exists.
    OwnedSshKey(Option<OwnedKeyScope>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnedKeyScope {
    Bot,
    Project,
    Global,
}

fn parse_credential(raw: &str) -> Result<Credential, String> {
    let raw = raw.trim();
    if let Some(inner) = raw
        .strip_prefix("{{BS_SECRET:")
        .and_then(|rest| rest.strip_suffix("}}"))
    {
        let name = inner.split(':').next().unwrap_or_default().trim();
        validate_bot_secret_name(name).map_err(|e| e.to_string())?;
        return Ok(Credential::BotSecret(name.to_owned()));
    }
    match raw {
        "ssh-key" => Ok(Credential::OwnedSshKey(None)),
        "ssh-key:bot" => Ok(Credential::OwnedSshKey(Some(OwnedKeyScope::Bot))),
        "ssh-key:project" => Ok(Credential::OwnedSshKey(Some(OwnedKeyScope::Project))),
        "ssh-key:global" => Ok(Credential::OwnedSshKey(Some(OwnedKeyScope::Global))),
        other if other.starts_with("ssh-key:") => Err(format!(
            "unknown SSH key `{other}` (use ssh-key, ssh-key:bot, ssh-key:project or \
             ssh-key:global)"
        )),
        "" => Err("the mount has no `credential`".to_owned()),
        name => validate_bot_secret_name(name)
            .map(|()| Credential::BotSecret(name.to_owned()))
            .map_err(|e| e.to_string()),
    }
}

/// Short label of a credential for summaries (never the value).
fn credential_label(raw: &str) -> String {
    match parse_credential(raw) {
        Ok(Credential::BotSecret(name)) => format!("secret {name}"),
        Ok(Credential::OwnedSshKey(None)) => "Bot Swarm SSH key".to_owned(),
        Ok(Credential::OwnedSshKey(Some(scope))) => format!("Bot Swarm SSH key ({scope:?})"),
        Err(_) => "invalid credential".to_owned(),
    }
}

fn unavailable(message: impl Into<String>) -> ContextError {
    ContextError::Unavailable(message.into())
}

/// The Bot secret `name`, if it is stored, needs no per-use approval, and the policy lets the
/// caller lease it for `sink_kind`.
async fn usable_bot_secret(
    shared: &RuntimeShared,
    caller: &PolicyCheckContext,
    name: &str,
    sink_kind: &str,
) -> Result<VaultSecretRecord, ContextError> {
    let record = shared.db.vault_secrets().get(name).await?.ok_or_else(|| {
        unavailable(format!(
            "the secret `{name}` is not stored. Add it under Bot secrets in Access & Security"
        ))
    })?;
    if record.require_per_use_approval {
        return Err(unavailable(format!(
            "the secret `{name}` needs your approval for each use, and context mounts cannot \
             ask for it yet"
        )));
    }
    check_secret_lease_for(shared, caller, name, sink_kind).map_err(unavailable)?;
    Ok(record)
}

/// Runs blocking vault work (the Keychain may block) off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ContextError> + Send + 'static,
) -> Result<T, ContextError> {
    tokio::task::spawn_blocking(work).await?
}

impl RemoteMount {
    async fn open(&self) -> Result<LiveRemote, ContextError> {
        let caller = CALLER
            .try_with(Clone::clone)
            .map_err(|_| unavailable("remote mounts are used only through Core context calls"))?;
        let shared = self
            .shared
            .upgrade()
            .ok_or_else(|| unavailable("Bot Swarm is shutting down"))?;
        match &self.spec {
            ContextMountSpec::GoogleDrive {
                folder_id,
                credential,
                cache_mirror,
            } => {
                let (placeholder, session, client, scrubber, cleanup) = self
                    .open_https(&shared, &caller, credential, GOOGLE_DRIVE_HOST)
                    .await?;
                Ok(LiveRemote {
                    conn: Box::new(GoogleDriveConnector::new(
                        self.mount_id.clone(),
                        folder_id.clone(),
                        placeholder,
                        session,
                        *cache_mirror,
                        client,
                        scrubber,
                    )),
                    _cleanup: cleanup,
                })
            }
            ContextMountSpec::Linear {
                team,
                project,
                credential,
                cache_mirror,
            } => {
                let (placeholder, session, client, scrubber, cleanup) = self
                    .open_https(&shared, &caller, credential, LINEAR_HOST)
                    .await?;
                Ok(LiveRemote {
                    conn: Box::new(LinearConnector::new(
                        self.mount_id.clone(),
                        team.clone(),
                        project.clone(),
                        placeholder,
                        session,
                        *cache_mirror,
                        client,
                        scrubber,
                    )),
                    _cleanup: cleanup,
                })
            }
            ContextMountSpec::SshDir {
                host,
                port,
                user,
                path,
                credential,
            } => {
                let mut target = SshTarget::new(host.clone(), path.clone(), credential.clone());
                target.port = port.unwrap_or(22);
                target.user = user.clone();
                target.known_hosts_path = shared
                    .config
                    .user_home
                    .as_ref()
                    .map(|home| home.join(".ssh").join("known_hosts"));
                self.open_ssh(&shared, &caller, target).await
            }
            _ => Err(unavailable("this mount kind has no remote connector")),
        }
    }

    /// A lease of the mount's Bot secret for `host` only, bound to a one-call session, and a
    /// [`VaultHttpClient`] that puts the value in on the way out.
    #[allow(clippy::type_complexity)]
    async fn open_https(
        &self,
        shared: &Arc<RuntimeShared>,
        caller: &PolicyCheckContext,
        credential: &str,
        host: &'static str,
    ) -> Result<
        (
            String,
            SessionId,
            Arc<VaultHttpClient>,
            Arc<SecretScrubber>,
            Cleanup,
        ),
        ContextError,
    > {
        let name = match parse_credential(credential).map_err(unavailable)? {
            Credential::BotSecret(name) => name,
            Credential::OwnedSshKey(_) => {
                return Err(unavailable(format!(
                    "mount `{}`: an SSH key cannot be used for {host}; name a Bot secret",
                    self.mount_id
                )))
            }
        };
        let record = usable_bot_secret(shared, caller, &name, "https").await?;
        if !record
            .allowed_domains
            .iter()
            .any(|d| d.eq_ignore_ascii_case(host))
        {
            return Err(unavailable(format!(
                "the secret `{name}` may not be sent to `{host}`. Add `{host}` to its allowed \
                 hosts under Bot secrets"
            )));
        }
        let leases = shared
            .leases
            .clone()
            .ok_or_else(|| unavailable("this node has no secret store"))?;
        let store = shared
            .secret_store
            .clone()
            .ok_or_else(|| unavailable("this node has no secret store"))?;
        let transport = shared.context.http_transport().map_err(unavailable)?;

        let session = SessionId::new_ulid();
        let mut cleanup = Cleanup::default();
        cleanup.lease = Some((Arc::clone(&leases), session.clone()));
        let vault_name = bot_secret_vault_name(&name);
        let minting = Arc::clone(&leases);
        let lease_session = session.clone();
        let policy = crate::bot_secrets::https_sink_policy(&record, vec![host.to_owned()]);
        let (placeholder, scrubber) = blocking(move || {
            let lease =
                minting.mint_lease(&lease_session, &vault_name, policy, REMOTE_LEASE_TTL)?;
            // Read only to redact the value from anything the API sends back.
            let value = store.get_secret(&vault_name)?;
            let scrubber = SecretScrubber::from_secrets([(name.as_str(), value.as_str())])?;
            Ok((lease.as_str().to_owned(), Arc::new(scrubber)))
        })
        .await?;
        let client = Arc::new(VaultHttpClient::new(
            leases,
            Arc::clone(&scrubber) as Arc<dyn ScrubberSource>,
            transport,
        ));
        Ok((placeholder, session, client, scrubber, cleanup))
    }

    /// Loads the mount's SSH key into a private `ssh-agent` for this call and returns a
    /// connector that authenticates only with it.
    async fn open_ssh(
        &self,
        shared: &Arc<RuntimeShared>,
        caller: &PolicyCheckContext,
        target: SshTarget,
    ) -> Result<LiveRemote, ContextError> {
        let (label, key) = match parse_credential(&target.credential).map_err(unavailable)? {
            Credential::OwnedSshKey(scope) => self.owned_ssh_key(shared, caller, scope).await?,
            Credential::BotSecret(name) => {
                let record = usable_bot_secret(shared, caller, &name, "ssh").await?;
                if !record.allow_ssh_key {
                    return Err(unavailable(format!(
                        "the secret `{name}` may not be used as an SSH key. Allow it under Bot \
                         secrets"
                    )));
                }
                let store = shared
                    .secret_store
                    .clone()
                    .ok_or_else(|| unavailable("this node has no secret store"))?;
                let vault_name = bot_secret_vault_name(&name);
                let key = blocking(move || Ok(store.get_secret(&vault_name)?)).await?;
                (name, key)
            }
        };
        let scrubber = Arc::new(SecretScrubber::from_secrets([(
            label.as_str(),
            key.as_str(),
        )])?);
        let mut cleanup = Cleanup::default();
        let transport: Arc<dyn SshTransport> = match shared.context.ssh_override() {
            Some(transport) => transport,
            None => {
                let dir = agent_dir(&shared.config.session_tmp_root)?;
                cleanup.agent_dir = Some(dir.clone());
                let socket = dir.join("a.sock");
                let agent_socket = socket.clone();
                let agent =
                    blocking(move || Ok(SshAgentBroker::start(&agent_socket, &[key])?)).await?;
                cleanup.agent = Some(agent);
                Arc::new(
                    OpenSshCliTransport::new(Arc::clone(&scrubber)).with_identity_agent(socket),
                )
            }
        };
        Ok(LiveRemote {
            conn: Box::new(SshDirConnector::new(
                self.mount_id.clone(),
                target,
                transport,
                scrubber,
                false,
            )),
            _cleanup: cleanup,
        })
    }

    /// The private key of the Bot Swarm-owned SSH key for `scope` (or the most specific one).
    async fn owned_ssh_key(
        &self,
        shared: &Arc<RuntimeShared>,
        caller: &PolicyCheckContext,
        scope: Option<OwnedKeyScope>,
    ) -> Result<(String, Zeroizing<String>), ContextError> {
        let keys = shared
            .ssh_keys
            .clone()
            .ok_or_else(|| unavailable("Bot Swarm SSH keys need a secret store on this node"))?;
        let project = Some(self.project_id.clone());
        let scopes = match scope {
            None => SshKeyScope::for_session(project.as_ref(), caller.bot_id.as_ref()),
            Some(OwnedKeyScope::Bot) => vec![SshKeyScope::Bot {
                project_id: project,
                bot_id: caller
                    .bot_id
                    .clone()
                    .ok_or_else(|| unavailable("`ssh-key:bot` needs a Bot session"))?,
            }],
            Some(OwnedKeyScope::Project) => vec![SshKeyScope::Project {
                project_id: self.project_id.clone(),
            }],
            Some(OwnedKeyScope::Global) => vec![SshKeyScope::Global],
        };
        let labels: Vec<String> = scopes.iter().map(SshKeyScope::label).collect();
        let finder = Arc::clone(&keys);
        let found = blocking(move || {
            for scope in scopes {
                if finder.info(&scope)?.is_some() {
                    return Ok(Some(scope));
                }
            }
            Ok(None)
        })
        .await?
        .ok_or_else(|| {
            unavailable(format!(
                "there is no Bot Swarm SSH key for {}. Create one under SSH keys",
                labels.join(", ")
            ))
        })?;
        let secret_name = found.private_secret_name();
        check_secret_lease_for(shared, caller, &secret_name, "ssh").map_err(unavailable)?;
        let label = found.label();
        let key = blocking(move || Ok(keys.private_key(&secret_name)?)).await?;
        Ok((format!("ssh key {label}"), key))
    }
}

/// A new private folder for one call's agent socket, short enough for `AF_UNIX`.
fn agent_dir(session_tmp_root: &Path) -> Result<PathBuf, ContextError> {
    let id = ulid::Ulid::new().to_string().to_lowercase();
    let name = format!("ctx-{}", &id[id.len() - 10..]);
    let candidates = [
        session_tmp_root.join(&name),
        std::env::temp_dir().join(&name),
        PathBuf::from("/tmp").join(&name),
    ];
    candidates
        .into_iter()
        .find(|dir| dir.join("a.sock").as_os_str().len() < MAX_SOCKET_PATH)
        .ok_or_else(|| unavailable("no folder with a short enough path for the SSH agent socket"))
}

impl ContextConnector for RemoteMount {
    fn mount_id(&self) -> &str {
        &self.mount_id
    }

    fn kind(&self) -> &str {
        spec_kind(&self.spec)
    }

    fn describe_for_preamble(&self) -> ContextMountSummary {
        let (label, details) = match &self.spec {
            ContextMountSpec::SshDir {
                host,
                port,
                user,
                path,
                credential,
            } => (
                format!("{host}:{path}"),
                format!(
                    "host={host}, port={}, user={}, credential={}",
                    port.unwrap_or(22),
                    user.as_deref().unwrap_or("(default)"),
                    credential_label(credential)
                ),
            ),
            ContextMountSpec::GoogleDrive {
                folder_id,
                credential,
                cache_mirror,
            } => (
                format!("Google Drive folder {folder_id}"),
                format!(
                    "folder_id={folder_id}, cache_mirror={cache_mirror}, credential={}",
                    credential_label(credential)
                ),
            ),
            ContextMountSpec::Linear {
                team,
                project,
                credential,
                cache_mirror,
            } => (
                match project {
                    Some(project) => format!("Linear {team} / {project}"),
                    None => format!("Linear team {team}"),
                },
                format!(
                    "team={team}, cache_mirror={cache_mirror}, credential={}",
                    credential_label(credential)
                ),
            ),
            _ => (self.mount_id.clone(), String::new()),
        };
        ContextMountSummary {
            mount_id: self.mount_id.clone(),
            kind: spec_kind(&self.spec).to_owned(),
            label,
            writable: false,
            details,
        }
    }

    fn list_items<'a>(
        &'a self,
        subpath: Option<&'a str>,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            let live = self.open().await?;
            live.conn.list_items(subpath).await
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextSearchHit>, ContextError>> {
        Box::pin(async move {
            let live = self.open().await?;
            live.conn.search(query, limit).await
        })
    }

    fn read_item<'a>(
        &'a self,
        item_uri: &'a str,
    ) -> ContextBoxFuture<'a, Result<ContextItemContent, ContextError>> {
        Box::pin(async move {
            let live = self.open().await?;
            live.conn.read_item(item_uri).await
        })
    }

    fn write_note<'a>(
        &'a self,
        _rel_path: &'a str,
        _markdown: &'a str,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        // Notes go to the Project's own `context/` folder, never to a remote mount.
        Box::pin(async move { Err(ContextError::NotWritable(self.mount_id.clone())) })
    }

    fn sync_cache_mirror<'a>(
        &'a self,
        cache_dir: &'a Path,
    ) -> ContextBoxFuture<'a, Result<SyncStats, ContextError>> {
        Box::pin(async move {
            let live = self.open().await?;
            live.conn.sync_cache_mirror(cache_dir).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_name_bot_secrets_or_owned_ssh_keys() {
        assert_eq!(
            parse_credential("{{BS_SECRET:gdrive_oauth}}"),
            Ok(Credential::BotSecret("gdrive_oauth".to_owned()))
        );
        assert_eq!(
            parse_credential("linear_token"),
            Ok(Credential::BotSecret("linear_token".to_owned()))
        );
        assert_eq!(
            parse_credential("ssh-key"),
            Ok(Credential::OwnedSshKey(None))
        );
        assert_eq!(
            parse_credential("ssh-key:project"),
            Ok(Credential::OwnedSshKey(Some(OwnedKeyScope::Project)))
        );
        assert!(parse_credential("ssh-key:someone").is_err());
        assert!(parse_credential("{{BS_SECRET:../x}}").is_err());
        assert!(parse_credential("").is_err());
    }

    #[test]
    fn mount_ids_are_kind_names_numbered_from_the_second() {
        let local = |p: &str| ContextMountSpec::LocalDir {
            path: PathBuf::from(p),
            label: None,
        };
        let ids = mount_ids(&[
            local("."),
            ContextMountSpec::Linear {
                team: "ACME".to_owned(),
                project: None,
                credential: "x".to_owned(),
                cache_mirror: false,
            },
            local("docs"),
        ]);
        assert_eq!(ids, vec!["local_dir", "linear", "local_dir_2"]);
    }

    #[test]
    fn local_mount_roots_expand_home_and_keep_relative_paths() {
        let base = Path::new("/repo");
        let home = Path::new("/home/u");
        assert_eq!(
            resolve_local_mount_root(Path::new("~/work/demo-app"), base, Some(home)),
            Ok(home.join("work/demo-app"))
        );
        assert_eq!(
            resolve_local_mount_root(Path::new("~"), base, Some(home)),
            Ok(home.to_path_buf())
        );
        assert_eq!(
            resolve_local_mount_root(Path::new("src"), base, Some(home)),
            Ok(base.join("src"))
        );
        assert_eq!(
            resolve_local_mount_root(Path::new("/srv/data"), base, Some(home)),
            Ok(PathBuf::from("/srv/data"))
        );
        assert!(resolve_local_mount_root(Path::new("~/work"), base, None).is_err());
        assert!(resolve_local_mount_root(Path::new("~/work"), base, Some(Path::new(""))).is_err());
        assert_eq!(
            resolve_local_mount_root(Path::new("~other/work"), base, Some(home)),
            Ok(base.join("~other/work"))
        );
    }

    #[test]
    fn item_uris_name_their_mount() {
        let summary = |id: &str, kind: &str| ContextMountSummary {
            mount_id: id.to_owned(),
            kind: kind.to_owned(),
            label: String::new(),
            writable: false,
            details: String::new(),
        };
        let mounts = vec![
            summary(NOTES_MOUNT_ID, "local_dir"),
            summary("local_dir", "local_dir"),
            summary("linear", "linear"),
        ];
        assert_eq!(
            infer_mount("local://local_dir/src/a.rs", &mounts).as_deref(),
            Some("local_dir")
        );
        assert_eq!(
            infer_mount("linear://issue/ACME-1", &mounts).as_deref(),
            Some("linear")
        );
        assert_eq!(infer_mount("local://other/x", &mounts), None);
        assert_eq!(infer_mount("src/a.rs", &mounts), None);
    }

    #[test]
    fn local_mounts_respect_the_deny_lists() {
        // Rules are stored canonicalized, as `mount_deny_rules` does.
        let rule = |p: &str, user: bool| MountDenyRule {
            path: bs_sandbox::canonicalize_best_effort(Path::new(p)),
            kind: if user {
                MountDenyKind::User
            } else {
                MountDenyKind::Core
            },
        };
        let rules = [rule("/home/u/.ssh", false), rule("/home/u/Documents", true)];
        let base = Path::new("/home/u/Documents/proj");
        // Inside a core entry, or containing one: refused.
        assert!(mount_denied(Path::new("/home/u/.ssh"), base, &rules).is_some());
        assert!(mount_denied(Path::new("/home/u"), base, &rules).is_some());
        // Inside a user entry but inside the project's own folder: allowed.
        assert!(mount_denied(Path::new("/home/u/Documents/proj/src"), base, &rules).is_none());
        // Inside a user entry, outside the project: refused.
        assert!(mount_denied(Path::new("/home/u/Documents/taxes"), base, &rules).is_some());
        // Unrelated folder: allowed.
        assert!(mount_denied(Path::new("/srv/data"), base, &rules).is_none());
    }

    #[test]
    fn cloud_anchored_project_mounts_its_own_folder_in_the_bot_swarm_home() {
        let bs = bs_sandbox::canonicalize_best_effort(Path::new("/home/u/.bot-swarm"));
        let rules = [
            MountDenyRule {
                path: bs.join("vault"),
                kind: MountDenyKind::Core,
            },
            MountDenyRule {
                path: bs.clone(),
                kind: MountDenyKind::BotSwarmHome {
                    projects_dir: bs.join("projects"),
                },
            },
        ];
        let base = bs.join("projects/proj_acme");
        // The project's own workspace and its subfolders: allowed.
        assert!(mount_denied(&base, &base, &rules).is_none());
        assert!(mount_denied(&base.join("src"), &base, &rules).is_none());
        // Another project's workspace, the projects folder, or the rest of the home: refused.
        assert!(mount_denied(&bs.join("projects/other"), &base, &rules).is_some());
        assert!(mount_denied(&bs.join("projects"), &base, &rules).is_some());
        assert!(mount_denied(&bs.join("run"), &base, &rules).is_some());
        assert!(mount_denied(&bs.join("vault"), &base, &rules).is_some());
        // A project anchored at the home itself, or at its projects folder, gets no exception.
        assert!(mount_denied(&bs.join("run"), &bs, &rules).is_some());
        let projects = bs.join("projects");
        assert!(mount_denied(&projects.join("other"), &projects, &rules).is_some());
    }
}
